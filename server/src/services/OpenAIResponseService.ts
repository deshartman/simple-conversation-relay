/**
 * OpenAIResponseService — streams responses from OpenAI's Responses API and
 * routes tool calls through a `ToolRegistry`.
 *
 * v4.12 changes:
 *  - Replaced `loadedTools: Record<string, Function>` + `manifest` with a
 *    single `ToolRegistry`. Schema and handler now co-located in tool files.
 *  - `executeToolCall()` looks up via `registry.get(name).handler(args, ctx)`.
 *    `ctx` is this service's `ToolContext` — tools never see the transport
 *    session (e.g. `change-context` calls `ctx.changeContext`).
 *  - Calls `responseHandler.toolCallStart?(promise)` so the session can
 *    track in-flight tool promises (lets `sendText(last=true)` await them
 *    before emitting the terminal text — closes the farewell/end race).
 */

import dotenv from 'dotenv';
import OpenAI from 'openai';
import type {
    ResponseInput,
    ResponseStreamEvent,
} from 'openai/resources/responses/responses.mjs';

import { logOut, logError } from '../utils/logger.js';
import { withFillerNote } from '../latency/mode.js';
import type {
    ResponseService,
    ContentResponse,
    ToolResult as IToolResult,
    ToolResultEvent,
    ResponseHandler,
    CallEvent,
    ActionOutcome,
} from '../interfaces/ResponseService.js';
import type { ServerConfig, OpenAIEffort } from '../config/ServerConfig.js';
import type { ToolRegistry } from '../tools/tool-registry.js';
import type { ToolContext } from '../tools/define-tool.js';
import { ContextNotFoundError, type ContextSource } from './ContextStore.js';

dotenv.config();

interface ResponsesAPIToolCall {
    id: string;
    type: 'function_call';
    call_id: string;
    name: string;
    arguments: string;
}

class OpenAIResponseService implements ResponseService {
    protected openai: OpenAI;
    protected model: string;
    /** Sent as `reasoning.effort` only when set; non-reasoning models reject it. */
    protected effort?: OpenAIEffort;
    protected currentResponseId: string | null;
    /** Null until loaded: on setup (default or contextKey), or on first use. */
    protected instructions: string | null;
    protected isInterrupted: boolean;
    protected registry: ToolRegistry;
    protected inputMessages: ResponseInput;
    /**
     * Monotonic id for the current generation. Each `generateResponse()` claims
     * the next value; a stream whose generation is no longer current stops
     * emitting. Two prompts arriving close together would otherwise start two
     * independent streams that both feed the same handler, interleaving their
     * tokens mid-sentence on the wire.
     */
    protected generation = 0;
    /**
     * Bumped wherever `inputMessages` is replaced, so a tool that outlives a
     * history reset can tell its function_call pair no longer belongs.
     */
    private historyEpoch = 0;
    /** Every token passed to `content()` for the stream in flight. */
    private spoken = '';
    /** Generation of the stream whose text is not yet recorded; null when none. */
    private streamingGeneration: number | null = null;
    /** Assistant text already recorded this turn (a turn can span several streams). */
    private recordedThisTurn = '';
    /** Everything sent to `content()` this turn, to keep streams from running together. */
    private emittedThisTurn = '';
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
        this.openai = new OpenAI({ baseURL: config.openaiBaseUrl });
        this.model = config.openaiModel;
        this.effort = config.openaiEffort;
        this.currentResponseId = null;
        this.instructions = null;
        this.isInterrupted = false;
        this.registry = registry;
        this.inputMessages = [];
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
                        logOut('OpenAIResponseService', `Using context '${contextKey}' for this call`);
                    } else {
                        logError(
                            'OpenAIResponseService',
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
                logOut('OpenAIResponseService', `DTMF '${event.digit}' ignored`);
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
     * Execute a tool call via the registry. Notifies
     * `responseHandler.toolCallStart` with the execution promise so the
     * session can track in-flight tools for terminal-text deferral.
     */
    async executeToolCall(
        tool: ResponsesAPIToolCall
    ): Promise<{ result: IToolResult; outcome?: ActionOutcome } | null> {
        try {
            const registered = this.registry.get(tool.name);
            if (!registered) {
                logError('OpenAIResponseService', `Unknown tool: ${tool.name}`);
                return null;
            }

            const toolArgs = JSON.parse(tool.arguments);
            const promise = Promise.resolve(registered.handler(toolArgs, this.toolContext));
            // Track the in-flight tool promise before awaiting so the
            // session can include it in any concurrent sendText(last=true)
            // await set.
            this.responseHandler.toolCallStart?.(promise);

            const toolResponse = (await promise) as IToolResult;
            if (!toolResponse) return null;

            const outcome =
                this.responseHandler.toolResult({
                    toolType: tool.name,
                    toolData: toolResponse,
                } as ToolResultEvent) ?? undefined;

            // The model sees what actually happened to the call, not what the
            // tool hoped would happen (e.g. an unsupported language dropped).
            if (outcome && !outcome.applied) {
                return {
                    result: { ...toolResponse, success: false, message: outcome.detail ?? 'The call could not do that' },
                    outcome,
                };
            }
            if (outcome?.detail) {
                return { result: { ...toolResponse, message: `${toolResponse.message}. ${outcome.detail}` }, outcome };
            }
            return { result: toolResponse, outcome };
        } catch (error) {
            logError(
                'OpenAIResponseService',
                `Tool call failed: ${tool.name} with arguments: ${tool.arguments} — ${error instanceof Error ? error.message : String(error)}`
            );
            return null;
        }
    }

    getCurrentResponseId(): string | null {
        return this.currentResponseId;
    }

    clearMessages(): void {
        this.currentResponseId = null;
        this.inputMessages = [];
        this.historyEpoch++;
        logOut('OpenAIResponseService', 'Cleared conversation history');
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
     * Record the partial assistant turn of the stream in flight now,
     * synchronously, so a prompt that follows cannot be pushed ahead of it.
     * The stream loop then records nothing. A partial tool call is discarded.
     */
    private abortActiveStream(heard?: string): void {
        if (this.streamingGeneration === null) return;
        this.streamingGeneration = null;
        let text = heard ?? this.spoken;
        this.spoken = '';
        // CR sends no `last: true` between pre-tool text and its follow-up, so
        // `heard` can start with text already recorded this turn.
        if (heard !== undefined && this.recordedThisTurn && text.startsWith(this.recordedThisTurn)) {
            text = text.slice(this.recordedThisTurn.length).trim();
        }
        this.recordAssistant(text);
    }

    private recordAssistant(text: string): void {
        if (!text.trim()) return;
        this.inputMessages.push({ role: 'assistant', content: text });
        this.recordedThisTurn += text;
    }

    /**
     * Take back the last user message when nothing has answered it, and stop its stream by
     * claiming a new generation. Used when the caller adds to a question before any answer.
     */
    retractUnanswered(): void {
        this.generation++;
        // Records a partial answer if one was streamed; the check below then skips.
        this.abortActiveStream();
        const last = this.inputMessages[this.inputMessages.length - 1] as { role?: string } | undefined;
        if (last?.role === 'user') {
            this.inputMessages.pop();
            logOut('OpenAIResponseService', 'retracted unanswered prompt');
        } else {
            logOut('OpenAIResponseService', 'retract skipped: last message is already answered');
        }
    }

    resetInterrupt(): void {
        this.isInterrupted = false;
    }

    async insertMessage(
        role: 'system' | 'user' | 'assistant' = 'system',
        message: string
    ): Promise<void> {
        try {
            switch (role) {
                case 'system':
                    this.instructions = `${await this.loadInstructions()}\n\n${message}`;
                    break;
                case 'user':
                case 'assistant':
                    this.inputMessages.push({ role, content: message });
                    break;
                default:
                    logError('OpenAIResponseService', `Unknown role: ${role}`);
                    break;
            }
        } catch (error) {
            logError(
                'OpenAIResponseService',
                `Error inserting message: ${error instanceof Error ? error.message : String(error)}`
            );
        }
    }

    async updateContext(context: string): Promise<void> {
        if (!context || typeof context !== 'string') {
            throw new Error('Context must be a non-empty string');
        }
        this.instructions = context;
        this.currentResponseId = null;
        this.inputMessages = [];
        this.historyEpoch++;
        logOut('OpenAIResponseService', `Updated context (${context.length} characters)`);
    }

    cleanup(): void {
        // Handler cleanup is managed by the caller (session).
    }

    private isStale(generation: number): boolean {
        return this.isInterrupted || generation !== this.generation;
    }

    private async processStream(stream: any, generation: number): Promise<void> {
        let currentToolCall: ResponsesAPIToolCall | null = null;
        // The follow-up stream sends the turn's `last: true`; this one must not.
        let followedUp = false;
        if (generation === this.generation && !this.isInterrupted) {
            this.spoken = '';
            this.streamingGeneration = generation;
        }

        // @ts-ignore — OpenAI stream's async-iterator typing lags behind.
        for await (const event of stream) {
            if (this.isInterrupted) {
                logOut('OpenAIResponseService', `stream stopped by interrupt (generation ${generation})`);
                break;
            }

            // A newer prompt has arrived; this stream's output is stale and
            // must not reach the wire alongside the newer response.
            if (generation !== this.generation) {
                logOut(
                    'OpenAIResponseService',
                    `Abandoning superseded stream (generation ${generation}, current ${this.generation})`
                );
                break;
            }

            const eventData = event as ResponseStreamEvent;

            switch (eventData.type) {
                case 'response.output_text.delta': {
                    let content = eventData.delta || '';
                    if (content) {
                        // A follow-up stream continues the filler without a
                        // space ("let me check.Here's..."); add one.
                        if (!this.spoken && /\S$/.test(this.emittedThisTurn) && /^\S/.test(content)) {
                            content = ` ${content}`;
                        }
                        this.spoken += content;
                        this.emittedThisTurn += content;
                        this.responseHandler.content({
                            type: 'text',
                            token: content,
                            last: false,
                        } as ContentResponse);
                    }
                    break;
                }

                case 'response.output_item.added':
                    if (eventData.item?.type === 'function_call') {
                        currentToolCall = {
                            id: eventData.item.id || 'unknown',
                            type: 'function_call',
                            call_id: eventData.item.call_id || eventData.item.id || 'unknown',
                            name: eventData.item.name || '',
                            arguments: eventData.item.arguments || '',
                        };
                    }
                    break;

                case 'response.function_call_arguments.delta':
                    if (currentToolCall && eventData.delta) {
                        currentToolCall.arguments += eventData.delta;
                    }
                    break;

                case 'response.function_call_arguments.done':
                    if (currentToolCall) {
                        // Text spoken before the call precedes it in history.
                        if (this.streamingGeneration === generation) {
                            this.recordAssistant(this.spoken);
                            this.spoken = '';
                        }
                        try {
                            // A newer prompt may land while the tool runs; the
                            // pair belongs here, before it.
                            const resultsAt = this.inputMessages.length;
                            const epoch = this.historyEpoch;
                            const executed = await this.executeToolCall(currentToolCall);

                            if (executed !== null) {
                                const toolResult = executed.result;
                                // A tool that reset the history (change-context)
                                // starts the new history with its pair, so the
                                // follow-up knows what just happened.
                                this.inputMessages.splice(
                                    epoch === this.historyEpoch ? resultsAt : 0,
                                    0,
                                    {
                                        type: 'function_call',
                                        id: currentToolCall.id,
                                        call_id: currentToolCall.call_id,
                                        name: currentToolCall.name,
                                        arguments: currentToolCall.arguments,
                                    },
                                    {
                                        type: 'function_call_output',
                                        call_id: currentToolCall.call_id,
                                        output: JSON.stringify(toolResult),
                                    }
                                );

                                // A tool that ends the call is terminal. If the model
                                // already spoke this turn, a follow-up would make it
                                // deliver a second farewell on top of the first, so
                                // none is generated. If nothing was said, the caller
                                // would be cut off in silence, so the follow-up is
                                // the farewell (tool_choice 'none': words only).
                                //
                                // Either way the turn sends exactly one `last: true`,
                                // because the session defers the terminal frame until
                                // it. Without a farewell, the outer `response.completed`
                                // sends it; with one, the farewell stream does, after
                                // its tokens. Skip it and the call never hangs up.
                                //
                                // Whether it ended the call is the transport's
                                // answer, not something this service works out.
                                const isSpoken = executed.outcome?.spoken === true;
                                const isTerminal = executed.outcome?.terminal === true;
                                const farewell = isTerminal && !isSpoken && this.emittedThisTurn.trim() === '';

                                if ((isTerminal || isSpoken) && !farewell) {
                                    logOut(
                                        'OpenAIResponseService',
                                        `Tool '${currentToolCall.name}' is terminal or already spoken — skipping follow-up generation`
                                    );
                                } else if (this.isStale(generation)) {
                                    // Interrupted or superseded while the tool ran:
                                    // the tool is recorded, nothing more is said.
                                    logOut(
                                        'OpenAIResponseService',
                                        `Turn superseded during tool '${currentToolCall.name}' — skipping follow-up generation`
                                    );
                                } else {
                                    if (farewell) {
                                        logOut(
                                            'OpenAIResponseService',
                                            `Tool '${currentToolCall.name}' is terminal and nothing was said — generating a farewell`
                                        );
                                    }
                                    const tools = this.registry.listForOpenAI();
                                    const instructions = await this.loadInstructions();
                                    if (this.isStale(generation)) break;
                                    const followUpStream = await this.openai.responses.create({
                                        model: this.model,
                                        input: this.inputMessages,
                                        tools:
                                            tools.length > 0 ? (tools as unknown as any) : undefined,
                                        ...(farewell ? { tool_choice: 'none' as const } : {}),
                                        stream: true,
                                        instructions: withFillerNote(instructions),
                                        ...this.reasoning(),
                                    });
                                    await this.processStream(followUpStream, generation);
                                    // Only after it finished: if it threw, it never sent
                                    // its `last: true`, so the outer completion must.
                                    followedUp = true;
                                }
                            } else {
                                logError('OpenAIResponseService', 'Tool execution returned null');
                            }
                        } catch (error) {
                            logError(
                                'OpenAIResponseService',
                                `Error executing tool ${currentToolCall.name}: ${error instanceof Error ? error.message : String(error)}`
                            );
                        }
                        currentToolCall = null;
                    }
                    break;

                case 'response.completed':
                    if (!currentToolCall && !followedUp) {
                        this.responseHandler.content({
                            type: 'text',
                            token: '',
                            last: true,
                        } as ContentResponse);
                    }
                    break;

                case 'response.created':
                case 'response.in_progress':
                case 'response.content_part.added':
                case 'response.content_part.done':
                case 'response.output_item.done':
                case 'response.output_text.done':
                    // No-op
                    break;

                default:
                    logOut('OpenAIResponseService', `Unhandled event: ${eventData.type}`);
                    break;
            }
        }

        // Ran to completion, not interrupted or superseded (those record the
        // partial turn themselves, in `abortActiveStream`).
        if (this.streamingGeneration === generation) {
            this.streamingGeneration = null;
            this.recordAssistant(this.spoken);
            this.spoken = '';
        }
    }

    /** The `reasoning` request field, or nothing when OPENAI_EFFORT is unset. */
    private reasoning(): { reasoning?: { effort: OpenAIEffort } } {
        return this.effort ? { reasoning: { effort: this.effort } } : {};
    }

    /** The stored instructions (without the filler note, which is added per request), loading the default context on first use. */
    private async loadInstructions(): Promise<string> {
        if (this.instructions === null) this.instructions = await this.contexts.getDefault();
        return this.instructions;
    }

    async generateResponse(role: 'user' | 'system' = 'user', prompt: string): Promise<void> {
        // Cancel-previous: a newer prompt supersedes whatever is in flight.
        // Claiming the next generation is what stops the older stream.
        const generation = ++this.generation;
        // The superseded stream's partial turn is recorded (as spoken) before
        // this prompt joins the history.
        this.abortActiveStream();
        this.recordedThisTurn = '';
        this.emittedThisTurn = '';
        this.isInterrupted = false;

        try {
            this.inputMessages.push({
                role: role === 'system' ? 'user' : role,
                content: role === 'system' ? `System: ${prompt}` : prompt,
            });

            const tools = this.registry.listForOpenAI();
            const stream = await this.openai.responses.create({
                model: this.model,
                input: this.inputMessages,
                stream: true,
                tools: tools.length > 0 ? (tools as unknown as any) : undefined,
                instructions: withFillerNote(await this.loadInstructions()),
                ...this.reasoning(),
            });

            await this.processStream(stream, generation);
        } catch (error) {
            this.responseHandler.error(error as Error);
            throw error;
        }
    }
}

export { OpenAIResponseService };
