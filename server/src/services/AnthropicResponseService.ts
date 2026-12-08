/**
 * AnthropicResponseService — streams responses from Anthropic's Messages API
 * and routes tool calls through a `ToolRegistry`.
 *
 * Counterpart of `OpenAIResponseService`; the event switch, `toolContext` and
 * the outcome rewriting in `executeToolCall` are deliberately duplicated (see
 * that file) rather than shared. Differences that matter:
 *  - History is `MessageParam[]` with strictly alternating, valid roles, so
 *    assistant turns are recorded (`heard ?? spoken` when interrupted) and every
 *    `tool_use` is answered, in one user message, even if the tool failed.
 *  - One `runTurn` loop, one iteration per model request, instead of recursion.
 *  - Tool inputs are executed only after `finalMessage()`, never mid-stream.
 */

import Anthropic from '@anthropic-ai/sdk';
import type {
    MessageParam,
    ToolResultBlockParam,
    ToolUseBlock,
} from '@anthropic-ai/sdk/resources/messages';

import { logOut, logError } from '../utils/logger.js';
import type {
    ResponseService,
    ContentResponse,
    ToolResult as IToolResult,
    ToolResultEvent,
    ResponseHandler,
    CallEvent,
    ActionOutcome,
} from '../interfaces/ResponseService.js';
import type { ServerConfig } from '../config/ServerConfig.js';
import type { ToolRegistry } from '../tools/tool-registry.js';
import type { ToolContext } from '../tools/define-tool.js';
import { ContextNotFoundError, type ContextSource } from './ContextStore.js';
import { withFillerNote } from '../latency/mode.js';

type MessageStream = ReturnType<Anthropic['messages']['stream']>;

interface ExecutedTool {
    content: string;
    isError: boolean;
    outcome?: ActionOutcome;
}

class AnthropicResponseService implements ResponseService {
    protected client: Anthropic;
    protected model: string;
    protected maxTokens: number;
    protected effort: 'low' | 'medium' | 'high';
    /**
     * The base context. Null until loaded: on setup (default or contextKey), or
     * on first use. Identical across calls, so it is the cached system block.
     */
    protected instructions: string | null;
    /** Per-call text (call details, status, handoff summary): the uncached second block. */
    protected callNotes = '';
    protected isInterrupted: boolean;
    protected registry: ToolRegistry;
    protected messages: MessageParam[];
    /**
     * Monotonic id for the current generation; same purpose as in the OpenAI
     * service. A loop whose generation is no longer current stops emitting.
     */
    protected generation = 0;
    /** Bumped whenever history is cleared, so a tool that resets it is noticed. */
    private historyEpoch = 0;
    private activeStream?: MessageStream;
    /** Settles once the latest turn's tool results are recorded. */
    private toolsSettled: Promise<unknown> = Promise.resolve();
    /** Every token passed to `content()` for the stream in flight. */
    private spoken = '';
    private responseHandler!: ResponseHandler;
    /** callSid once `setup` arrives; /conversation has no setup, so start with a unique id. */
    private sessionId: string = crypto.randomUUID();

    /** Where this service reads its prompt from; nothing is loaded until needed. */
    private readonly contexts: ContextSource;
    constructor(
        contexts: ContextSource,
        registry: ToolRegistry,
        config: ServerConfig
    ) {
        this.contexts = contexts;
        this.client = new Anthropic({
            apiKey: config.anthropicApiKey,
            baseURL: config.anthropicBaseUrl,
            maxRetries: 1,
            timeout: 30_000,
        });
        this.model = config.anthropicModel;
        this.maxTokens = config.anthropicMaxTokens;
        this.effort = config.anthropicEffort;
        this.instructions = null;
        this.isInterrupted = false;
        this.registry = registry;
        this.messages = [];
    }

    createResponseHandler(handler: ResponseHandler): void {
        this.responseHandler = handler;
    }

    /**
     * The service, not the transport, decides what each call event means for
     * the conversation: which context applies, what the model is told about
     * the call, and what DTMF and status updates contribute.
     */
    async handleEvent(event: CallEvent): Promise<void> {
        switch (event.type) {
            case 'setup': {
                if (event.setup.callSid) this.sessionId = event.setup.callSid;
                // Per-call context selection. Without this the active context is
                // global, so an outbound campaign prompt would also be served to
                // inbound callers.
                const contextKey = event.setup.customParameters?.contextKey;
                if (contextKey) {
                    const override = await this.contexts.get(contextKey);
                    if (override) {
                        this.instructions = override;
                        logOut('AnthropicResponseService', `Using context '${contextKey}' for this call`);
                    } else {
                        logError(
                            'AnthropicResponseService',
                            `contextKey '${contextKey}' not found — falling back to the default context`
                        );
                    }
                }
                await this.insertMessage(
                    'system',
                    `These are all the details of the call: ${JSON.stringify(
                        event.setup,
                        null,
                        4
                    )} and the parameter data needed to complete your objective: ${JSON.stringify(
                        event.parameters,
                        null,
                        4
                    )}. Use this to complete your objective`
                );
                break;
            }
            case 'prompt':
                await this.generateResponse('user', event.text);
                break;
            case 'retract':
                this.retractUnanswered();
                break;
            case 'interrupt':
                this.interrupt(event.heard);
                break;
            case 'dtmf':
                // Unchanged behaviour: the model is not told about key presses.
                logOut('AnthropicResponseService', `DTMF '${event.digit}' ignored`);
                break;
            case 'status':
                await this.insertMessage('system', JSON.stringify(event.status));
                break;
            case 'context': {
                const context = await this.contexts.get(event.key);
                if (!context) throw new ContextNotFoundError(event.key);
                await this.updateContext(context);
                break;
            }
        }
    }

    /**
     * What tools may do to this conversation. Same object for the voice path
     * and /conversation, so a tool works identically with or without a call.
     */
    private get toolContext(): ToolContext {
        return {
            sessionId: this.sessionId,
            changeContext: async (context, handoffSummary) => {
                await this.updateContext(context);
                await this.insertMessage('system', `Context handoff summary: ${handoffSummary}`);
            },
        };
    }

    /**
     * Execute one `tool_use` block via the registry. Always yields a payload
     * for the block's `tool_result`: the API rejects the next request if any
     * `tool_use` id is left unanswered. Notifies `responseHandler.toolCallStart`
     * with the execution promise so the session can track in-flight tools for
     * terminal-text deferral.
     */
    protected async executeToolCall(block: ToolUseBlock): Promise<ExecutedTool> {
        try {
            const registered = this.registry.get(block.name);
            if (!registered) {
                logError('AnthropicResponseService', `Unknown tool: ${block.name}`);
                return { content: `Unknown tool: ${block.name}`, isError: true };
            }

            const promise = Promise.resolve(registered.handler(block.input, this.toolContext));
            // Track the in-flight tool promise before awaiting so the
            // session can include it in any concurrent sendText(last=true)
            // await set.
            this.responseHandler.toolCallStart?.(promise);

            const toolResponse = (await promise) as IToolResult;
            if (!toolResponse) return { content: 'The tool returned no result', isError: true };

            const outcome =
                this.responseHandler.toolResult({
                    toolType: block.name,
                    toolData: toolResponse,
                } as ToolResultEvent) ?? undefined;

            // The model sees what actually happened to the call, not what the
            // tool hoped would happen (e.g. an unsupported language dropped).
            if (outcome && !outcome.applied) {
                return {
                    content: JSON.stringify({
                        ...toolResponse,
                        success: false,
                        message: outcome.detail ?? 'The call could not do that',
                    }),
                    isError: false,
                    outcome,
                };
            }
            if (outcome?.detail) {
                return {
                    content: JSON.stringify({ ...toolResponse, message: `${toolResponse.message}. ${outcome.detail}` }),
                    isError: false,
                    outcome,
                };
            }
            return { content: JSON.stringify(toolResponse), isError: false, outcome };
        } catch (error) {
            const message = error instanceof Error ? error.message : String(error);
            logError(
                'AnthropicResponseService',
                `Tool call failed: ${block.name} with arguments: ${JSON.stringify(block.input)} — ${message}`
            );
            return { content: `Tool failed: ${message}`, isError: true };
        }
    }

    clearMessages(): void {
        this.messages = [];
        this.historyEpoch++;
        logOut('AnthropicResponseService', 'Cleared conversation history');
    }

    /**
     * `heard` is what the caller actually heard before cutting in. The partial
     * assistant turn is recorded as that (or what was streamed, if unknown),
     * never as text the caller did not hear.
     */
    interrupt(heard?: string): void {
        this.isInterrupted = true;
        this.abortActiveStream(heard);
    }

    /**
     * Take back the last user prompt when nothing has answered it, and stop its
     * turn by claiming a new generation. Used when the caller adds to a question
     * before any answer; the merged prompt follows as a normal `prompt`.
     */
    retractUnanswered(): void {
        this.generation++;
        // Records a partial answer if one was streamed; the check below then skips.
        this.abortActiveStream();
        const last = this.messages[this.messages.length - 1];
        const content = last?.role === 'user' ? last.content : undefined;
        if (typeof content === 'string') {
            this.messages.pop();
        } else if (content?.[content.length - 1]?.type === 'text') {
            // A prompt appended after `tool_result` blocks: drop only the text.
            content.pop();
        } else {
            logOut('AnthropicResponseService', 'retract skipped: last message is already answered');
            return;
        }
        logOut('AnthropicResponseService', 'retracted unanswered prompt');
    }

    resetInterrupt(): void {
        this.isInterrupted = false;
    }

    /**
     * Abort the stream in flight and record its partial assistant turn now,
     * synchronously, so a prompt that follows cannot be pushed ahead of it.
     * Partial `tool_use` blocks are discarded: they are never executed.
     */
    private abortActiveStream(heard?: string): void {
        if (!this.activeStream) return;
        this.activeStream.abort();
        this.activeStream = undefined;
        const text = heard ?? this.spoken;
        this.spoken = '';
        if (text.trim()) this.messages.push({ role: 'assistant', content: text });
    }

    async insertMessage(
        role: 'system' | 'user' | 'assistant' = 'system',
        message: string
    ): Promise<void> {
        try {
            switch (role) {
                case 'system':
                    await this.loadInstructions();
                    this.callNotes = this.callNotes ? `${this.callNotes}\n\n${message}` : message;
                    break;
                case 'user':
                case 'assistant':
                    this.messages.push({ role, content: message });
                    break;
                default:
                    logError('AnthropicResponseService', `Unknown role: ${role}`);
                    break;
            }
        } catch (error) {
            logError(
                'AnthropicResponseService',
                `Error inserting message: ${error instanceof Error ? error.message : String(error)}`
            );
        }
    }

    async updateContext(context: string): Promise<void> {
        if (!context || typeof context !== 'string') {
            throw new Error('Context must be a non-empty string');
        }
        this.instructions = context;
        this.callNotes = '';
        this.messages = [];
        this.historyEpoch++;
        logOut('AnthropicResponseService', `Updated context (${context.length} characters)`);
    }

    cleanup(): void {
        // Handler cleanup is managed by the caller (session).
    }

    /** The current instructions, loading the default context on first use. */
    private async loadInstructions(): Promise<string> {
        if (this.instructions === null) this.instructions = await this.contexts.getDefault();
        return this.instructions;
    }

    private isStale(generation: number): boolean {
        return this.isInterrupted || generation !== this.generation;
    }

    /**
     * Execute the turn's tool calls together and record their results. Parallel
     * calls share one user message, which must follow the `tool_use` message.
     */
    private async runTools(uses: ToolUseBlock[], resultsAt: number): Promise<ExecutedTool[]> {
        const epoch = this.historyEpoch;
        const executed = await Promise.all(uses.map(use => this.executeToolCall(use)));

        // A tool may reset the history (change-context). The stale `tool_use`
        // would then be unanswered; carry the results as plain text.
        if (epoch !== this.historyEpoch) {
            this.messages = [
                { role: 'user', content: `Tool results: ${executed.map(e => e.content).join(' ')}` },
            ];
            return executed;
        }

        const results: ToolResultBlockParam[] = uses.map((use, i) => ({
            type: 'tool_result',
            tool_use_id: use.id,
            content: executed[i].content,
            ...(executed[i].isError ? { is_error: true } : {}),
        }));
        // A newer prompt may have landed while the tools ran; the results must
        // come first in the user message that follows the `tool_use`.
        const next = this.messages[resultsAt];
        if (next?.role === 'user') {
            next.content = [
                ...results,
                ...(typeof next.content === 'string'
                    ? [{ type: 'text' as const, text: next.content }]
                    : next.content),
            ];
        } else {
            this.messages.push({ role: 'user', content: results });
        }
        return executed;
    }

    /** One iteration per model request; ends when the model stops calling tools. */
    private async runTurn(generation: number): Promise<void> {
        /** Text emitted across every request of this generation. */
        let spokenInGeneration = '';
        /** True once this turn has sent its single `last: true`. */
        let lastSent = false;
        /** True once a tool round has run: a deferred `end` frame may be waiting for `last: true`. */
        let toolsRan = false;
        /** The next request is a farewell (tools may not be called) after a terminal tool. */
        let farewell = false;
        // One `last: true` per turn. A superseded turn leaves it to the newer one.
        const endTurn = () => {
            if (lastSent || generation !== this.generation) return;
            lastSent = true;
            this.responseHandler.content({ type: 'text', token: '', last: true } as ContentResponse);
        };
        try {
            while (true) {
                // A newer prompt must not request while an earlier turn's tools are
                // still running: their `tool_use` ids are unanswered until then.
                await this.toolsSettled;
                const system = withFillerNote(await this.loadInstructions());
                // Between-turn check: a barge-in or newer prompt may land while a
                // tool ran or the instructions loaded.
                if (this.isStale(generation)) {
                    if (farewell) endTurn();
                    return;
                }

                const tools = this.registry.listForAnthropic();
                const stream = this.client.messages.stream({
                    model: this.model,
                    max_tokens: this.maxTokens,
                    // Per-call text goes in a second, uncached block so the base stays cacheable across calls.
                    system: [
                        { type: 'text', text: system, cache_control: { type: 'ephemeral' } },
                        ...(this.callNotes ? [{ type: 'text' as const, text: this.callNotes }] : []),
                    ],
                    messages: this.messages,
                    ...(tools.length > 0 ? { tools } : {}),
                    // Tools stay defined (the history holds tool_use blocks) but may not be called.
                    ...(farewell && tools.length > 0 ? { tool_choice: { type: 'none' as const } } : {}),
                    output_config: { effort: this.effort },
                });
                this.activeStream = stream;
                this.spoken = '';
                // A follow-up request continues the same spoken reply: keep a space
                // between the filler and what follows.
                let needsSpace = spokenInGeneration !== '' && !/\s$/.test(spokenInGeneration);

                let final;
                try {
                    for await (const event of stream) {
                        if (this.isStale(generation)) {
                            // Abandon: a barge-in or a newer prompt. Both record the
                            // partial turn themselves, in `abortActiveStream`.
                            stream.abort();
                            break;
                        }
                        if (event.type === 'content_block_delta' && event.delta.type === 'text_delta') {
                            let token: string = event.delta.text;
                            if (needsSpace && token) {
                                if (!/^\s/.test(token)) token = ` ${token}`;
                                needsSpace = false;
                            }
                            this.spoken += token;
                            spokenInGeneration += token;
                            this.responseHandler.content({
                                type: 'text',
                                token,
                                last: false,
                            } as ContentResponse);
                        }
                    }
                    final = await stream.finalMessage();
                } catch (error) {
                    if (error instanceof Anthropic.APIUserAbortError) {
                        // A barge-in during the farewell must still flush the deferred `end`.
                        if (farewell) endTurn();
                        return;
                    }
                    throw error;
                }
                if (this.activeStream !== stream) {
                    // Aborted by a barge-in: a farewell must still flush the deferred `end`.
                    if (farewell) endTurn();
                    return;
                }
                this.activeStream = undefined;
                this.spoken = '';

                logOut(
                    'AnthropicResponseService',
                    `stop_reason=${final.stop_reason} cache_read=${final.usage?.cache_read_input_tokens ?? 0}`
                );

                // Pushed unchanged: thinking blocks, if any, must round-trip with tool use.
                if (final.content.length > 0) this.messages.push({ role: 'assistant', content: final.content });
                const resultsAt = this.messages.length;

                // A farewell never runs tools: whatever it returns, the turn is over.
                if (final.stop_reason !== 'tool_use' || farewell) {
                    if (final.stop_reason === 'max_tokens' || final.stop_reason === 'refusal') {
                        logError('AnthropicResponseService', `Turn ended with stop_reason=${final.stop_reason}`);
                    }
                    lastSent = true;
                    this.responseHandler.content({ type: 'text', token: '', last: true } as ContentResponse);
                    return;
                }

                const uses = final.content.filter((b): b is ToolUseBlock => b.type === 'tool_use');
                const toolRun = this.runTools(uses, resultsAt);
                this.toolsSettled = toolRun;
                const executed = await toolRun;

                toolsRan = true;

                // `last: true` goes out only after `toolResult` has run. The session
                // stashes a terminal tool's `end` frame in `toolResult` and flushes
                // it inside `sendText(last: true)`; emitting it before the tool ran
                // would strand the frame and the call would never hang up.
                //
                // Exactly one `last: true` per turn. When a follow-up request will
                // follow, it owns the turn's `last: true`; otherwise it goes out here.
                //  - A `spoken` outcome (the transport already said the answer) never
                //    gets a follow-up.
                //  - A terminal tool after the model spoke has nothing left to say: a
                //    follow-up would speak a second farewell.
                //  - A terminal tool when nothing was said would hang up in silence
                //    (e.g. a handoff with no text first), so one more request, with
                //    tools disabled, speaks a farewell and its `last: true` flushes `end`.
                //  - A barge-in during the tool lets it finish and be recorded (it has
                //    side effects) but nothing more is requested or spoken.
                const spokenOutcome = executed.some(e => e.outcome?.spoken === true);
                const terminal = executed.find(e => e.outcome?.terminal === true);
                if (spokenOutcome || (terminal && (spokenInGeneration.trim() !== '' || this.isStale(generation)))) {
                    logOut('AnthropicResponseService', 'Terminal or spoken tool — skipping follow-up generation');
                    endTurn();
                    return;
                }
                if (terminal) {
                    const name = uses[executed.indexOf(terminal)].name;
                    logOut('AnthropicResponseService', `Tool '${name}' is terminal and nothing was said — generating a farewell`);
                    farewell = true;
                    continue;
                }
                if (this.isStale(generation)) {
                    endTurn();
                    return;
                }
            }
        } catch (error) {
            // A follow-up that failed must not strand a deferred `end` frame.
            if (toolsRan) endTurn();
            throw error;
        }
    }

    async generateResponse(role: 'user' | 'system' = 'user', prompt: string): Promise<void> {
        // Cancel-previous: a newer prompt supersedes whatever is in flight.
        // Claiming the next generation is what stops the older loop. Its partial
        // turn is recorded (as spoken) before this prompt joins the history.
        const generation = ++this.generation;
        this.abortActiveStream();
        this.isInterrupted = false;

        try {
            const text = role === 'system' ? `System: ${prompt}` : prompt;
            const last = this.messages[this.messages.length - 1];
            if (last?.role === 'user' && Array.isArray(last.content)) {
                // After a barge-in during a tool: `tool_result` blocks come
                // first, the new text follows in the same user message.
                last.content.push({ type: 'text', text });
            } else {
                this.messages.push({ role: 'user', content: text });
            }

            await this.runTurn(generation);
        } catch (error) {
            this.responseHandler.error(error as Error);
            throw error;
        }
    }
}

export { AnthropicResponseService };
