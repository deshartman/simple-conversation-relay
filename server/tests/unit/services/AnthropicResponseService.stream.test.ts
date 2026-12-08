/**
 * AnthropicResponseService — stream handling
 *
 * Mirrors OpenAIResponseService.stream.test.ts (terminal tools, cancel-previous)
 * and adds what the Messages API demands of the history: every `tool_use` is
 * answered in one user message, assistant turns are recorded, and a barge-in
 * records what the caller heard.
 */

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { AnthropicResponseService } from '../../../src/services/AnthropicResponseService.js';
import { ServerConfig } from '../../../src/config/ServerConfig.js';
import { ToolRegistry } from '../../../src/tools/tool-registry.js';
import { defineTool } from '../../../src/tools/define-tool.js';
import type { ActionOutcome } from '../../../src/interfaces/ResponseService.js';
import { setMode } from '../../../src/latency/mode.js';

const { streamMock, MockAnthropic } = vi.hoisted(() => {
    class MockAnthropic {
        static APIUserAbortError = class extends Error {};
        static APIError = class extends Error {};
        messages = { stream: (...args: any[]) => streamMock(...args) };
    }
    return { streamMock: vi.fn(), MockAnthropic };
});

vi.mock('@anthropic-ai/sdk', () => ({ default: MockAnthropic }));

/** Request bodies as sent, snapshotted: the service mutates its history afterwards. */
let requests: any[] = [];

const textDelta = (text: string) => ({ type: 'content_block_delta', delta: { type: 'text_delta', text } });

/**
 * Stand-in for a MessageStream. `pauseAfter` holds the stream open after that
 * many events until it is aborted (or `release()` is called).
 */
function fakeStream(events: any[], final: any, opts: { pauseAfter?: number } = {}) {
    let aborted = false;
    let release!: () => void;
    const gate = new Promise<void>(r => (release = r));
    return {
        release,
        async *[Symbol.asyncIterator]() {
            let n = 0;
            for (const event of events) {
                if (aborted) return;
                yield event;
                if (opts.pauseAfter === ++n) await gate;
            }
        },
        finalMessage: async () => {
            if (aborted) throw new MockAnthropic.APIUserAbortError();
            return final;
        },
        abort: () => {
            aborted = true;
            release();
        },
    };
}

const textFinal = (text: string, stop_reason = 'end_turn') => ({
    content: [{ type: 'text', text }],
    stop_reason,
    usage: {},
});

const textTurn = (...tokens: string[]) =>
    fakeStream(tokens.map(textDelta), textFinal(tokens.join('')));

const toolUse = (name: string, id: string, input: object = {}) => ({ type: 'tool_use', id, name, input });

const toolTurn = (uses: any[], text = '') =>
    fakeStream(text ? [textDelta(text)] : [], {
        content: [...(text ? [{ type: 'text', text }] : []), ...uses],
        stop_reason: 'tool_use',
        usage: {},
    });

/** Queue streams for successive `messages.stream` calls, snapshotting each request. */
function queue(...streams: any[]) {
    const pending = [...streams];
    streamMock.mockImplementation((params: any) => {
        requests.push(JSON.parse(JSON.stringify(params)));
        const next = pending.shift();
        if (!next) throw new Error('unexpected extra stream request');
        return next;
    });
}

function makeService(
    registry: ToolRegistry,
    outcome: (e: any) => ActionOutcome = e => ({ applied: true, terminal: e.toolData.action?.type === 'endCall' })
) {
    const contexts = { get: async () => null, getDefault: async () => 'ctx' };
    const service = new AnthropicResponseService(contexts, registry, ServerConfig.forTesting());
    const tokens: string[] = [];
    const lastFlags: boolean[] = [];
    const order: string[] = [];
    const errors: Error[] = [];
    const toolCallStart = vi.fn();
    service.createResponseHandler({
        content: r => {
            if (r.token) tokens.push(r.token);
            lastFlags.push(r.last);
            if (r.last) order.push('last');
        },
        // Stands in for the transport: only endCall ends the call.
        toolResult: e => {
            order.push(`toolResult:${e.toolType}`);
            return outcome(e);
        },
        error: e => errors.push(e),
        callSid: () => {},
        toolCallStart,
    });
    return { service, tokens, lastFlags, order, errors, toolCallStart };
}

const history = (service: AnthropicResponseService) => (service as any).messages as any[];

const terminalTool = defineTool<any, any>({
    name: 'end-call',
    description: 'ends the call',
    parameters: { type: 'object', properties: {}, required: [] },
    handler: () => ({ success: true, message: 'Call ended successfully', action: { type: 'endCall', handoffData: '{}' } }),
});

const plainTool = defineTool<any, any>({
    name: 'set-listen-mode',
    description: 'toggles listen mode',
    parameters: { type: 'object', properties: {}, required: [] },
    handler: () => ({ success: true, message: 'ok', action: { type: 'listenMode', enabled: false } }),
});

const throwingTool = defineTool<any, any>({
    name: 'boom',
    description: 'always throws',
    parameters: { type: 'object', properties: {}, required: [] },
    handler: () => {
        throw new Error('kaboom');
    },
});

/** A tool whose handler stays pending until the test releases it. */
function gatedTool(name: string) {
    let release!: () => void;
    const gate = new Promise<void>(r => (release = r));
    const tool = defineTool<any, any>({
        name,
        description: name,
        parameters: { type: 'object', properties: {}, required: [] },
        handler: async () => {
            await gate;
            return { success: true, message: `${name} done` };
        },
    });
    return { tool, release };
}

const tick = () => new Promise(r => setTimeout(r, 0));

describe('AnthropicResponseService — stream handling', () => {
    let registry: ToolRegistry;

    beforeEach(() => {
        streamMock.mockReset();
        requests = [];
        registry = new ToolRegistry();
        registry.register(terminalTool as any).register(plainTool as any).register(throwingTool as any);
    });

    describe('plain text', () => {
        it('streams tokens, ends with exactly one last:true, and records the assistant turn', async () => {
            queue(textTurn('Hello', ' there'));
            const { service, tokens, lastFlags } = makeService(registry);

            await service.generateResponse('user', 'hi');

            expect(tokens).toEqual(['Hello', ' there']);
            expect(lastFlags).toEqual([false, false, true]);
            expect(history(service)).toEqual([
                { role: 'user', content: 'hi' },
                { role: 'assistant', content: [{ type: 'text', text: 'Hello there' }] },
            ]);
        });

        it('sends earlier assistant turns on the next request', async () => {
            queue(textTurn('First.'), textTurn('Second.'));
            const { service } = makeService(registry);

            await service.generateResponse('user', 'one');
            await service.generateResponse('user', 'two');

            expect(requests[1].messages.map((m: any) => m.role)).toEqual(['user', 'assistant', 'user']);
        });

        it.each(['max_tokens', 'refusal'])('ends the turn cleanly on stop_reason %s', async reason => {
            queue(fakeStream([textDelta('Part')], textFinal('Part', reason)));
            const { service, lastFlags, errors } = makeService(registry);

            await service.generateResponse('user', 'hi');

            expect(lastFlags[lastFlags.length - 1]).toBe(true);
            expect(errors).toEqual([]);
            expect(streamMock).toHaveBeenCalledTimes(1);
        });
    });

    describe('terminal tools do not trigger a follow-up generation', () => {
        it('makes one request, and emits last:true only AFTER toolResult', async () => {
            queue(toolTurn([toolUse('end-call', 'tu_1')], 'Goodbye.'));
            const { service, order, tokens } = makeService(registry);

            await service.generateResponse('user', 'bye');

            expect(streamMock).toHaveBeenCalledTimes(1);
            // The session flushes the deferred end frame inside last:true, so
            // toolResult must already have run.
            expect(order).toEqual(['toolResult:end-call', 'last']);
            expect(tokens).toEqual(['Goodbye.']);
        });
    });

    describe('spoken tools do not trigger a follow-up generation', () => {
        it('makes one request, emits last:true, and keeps the tool_result in history', async () => {
            queue(toolTurn([toolUse('set-listen-mode', 'tu_1')]));
            const { service, order } = makeService(registry, () => ({ applied: true, terminal: false, spoken: true }));

            await service.generateResponse('user', 'balance?');

            expect(streamMock).toHaveBeenCalledTimes(1);
            expect(order).toEqual(['toolResult:set-listen-mode', 'last']);
            const last = history(service)[history(service).length - 1];
            expect(last.role).toBe('user');
            expect(last.content[0]).toMatchObject({ type: 'tool_result', tool_use_id: 'tu_1' });
        });
    });

    describe('non-terminal tools', () => {
        it('makes a follow-up request with matching tool_use / tool_result ids', async () => {
            queue(toolTurn([toolUse('set-listen-mode', 'tu_1', { enabled: false })]), textTurn('Done.'));
            const { service, order } = makeService(registry);

            await service.generateResponse('user', 'mute');

            expect(streamMock).toHaveBeenCalledTimes(2);
            const [user, assistant, results] = requests[1].messages;
            expect(user).toEqual({ role: 'user', content: 'mute' });
            expect(assistant.content[0]).toMatchObject({ type: 'tool_use', id: 'tu_1' });
            expect(results.role).toBe('user');
            expect(results.content).toHaveLength(1);
            expect(results.content[0]).toMatchObject({ type: 'tool_result', tool_use_id: 'tu_1' });
            expect(JSON.parse(results.content[0].content)).toMatchObject({ success: true, message: 'ok' });
            expect(order).toEqual(['toolResult:set-listen-mode', 'last']);
        });

        it('tells the model the truth when the transport dropped the action', async () => {
            queue(toolTurn([toolUse('set-listen-mode', 'tu_1')]), textTurn('Ok.'));
            const { service } = makeService(registry, () => ({
                applied: false,
                terminal: false,
                detail: 'Language not declared',
            }));

            await service.generateResponse('user', 'x');

            const result = JSON.parse(requests[1].messages[2].content[0].content);
            expect(result.success).toBe(false);
            expect(result.message).toBe('Language not declared');
        });

        it('appends the transport detail when the action was applied', async () => {
            queue(toolTurn([toolUse('set-listen-mode', 'tu_1')]), textTurn('Ok.'));
            const { service } = makeService(registry, () => ({ applied: true, terminal: false, detail: 'used en-AU' }));

            await service.generateResponse('user', 'x');

            const result = JSON.parse(requests[1].messages[2].content[0].content);
            expect(result.message).toBe('ok. used en-AU');
        });

        it('answers an unknown tool and a throwing handler with is_error, keeping the history valid', async () => {
            queue(
                toolTurn([toolUse('nope', 'tu_1'), toolUse('boom', 'tu_2')]),
                textTurn('Sorry.')
            );
            const { service } = makeService(registry);

            await service.generateResponse('user', 'x');

            const results = requests[1].messages[2].content;
            expect(results.map((r: any) => r.tool_use_id)).toEqual(['tu_1', 'tu_2']);
            expect(results[0]).toMatchObject({ is_error: true, content: 'Unknown tool: nope' });
            expect(results[1]).toMatchObject({ is_error: true });
            expect(results[1].content).toContain('kaboom');
        });

        it('runs parallel tool_use blocks together and answers them in ONE user message', async () => {
            const a = gatedTool('tool-a');
            const b = gatedTool('tool-b');
            registry.register(a.tool as any).register(b.tool as any);
            queue(toolTurn([toolUse('tool-a', 'tu_a'), toolUse('tool-b', 'tu_b')]), textTurn('Both.'));
            const { service, toolCallStart } = makeService(registry);

            const done = service.generateResponse('user', 'x');
            await tick();
            // Both promises are tracked before either resolves.
            expect(toolCallStart).toHaveBeenCalledTimes(2);
            a.release();
            b.release();
            await done;

            const messages = requests[1].messages;
            expect(messages.map((m: any) => m.role)).toEqual(['user', 'assistant', 'user']);
            expect(messages[2].content.map((r: any) => r.tool_use_id)).toEqual(['tu_a', 'tu_b']);
        });
    });

    describe('one last:true per turn', () => {
        /** A stream that fails as soon as it is read. */
        const failingStream = () => ({
            async *[Symbol.asyncIterator]() {
                throw new Error('overloaded');
            },
            finalMessage: async () => ({}),
            abort: () => {},
        });

        it('sends a single last:true after the follow-up tokens, not one after the tools too', async () => {
            queue(toolTurn([toolUse('set-listen-mode', 'tu_1')]), textTurn('Done.'));
            const { service, lastFlags, tokens } = makeService(registry);

            await service.generateResponse('user', 'mute');

            expect(tokens).toEqual(['Done.']);
            expect(lastFlags).toEqual([false, true]);
        });

        it('still sends one last:true across chained tool rounds', async () => {
            queue(
                toolTurn([toolUse('set-listen-mode', 'tu_1')]),
                toolTurn([toolUse('set-listen-mode', 'tu_2')]),
                textTurn('All done.')
            );
            const { service, lastFlags, order } = makeService(registry);

            await service.generateResponse('user', 'x');

            expect(streamMock).toHaveBeenCalledTimes(3);
            expect(lastFlags).toEqual([false, true]);
            expect(order).toEqual(['toolResult:set-listen-mode', 'toolResult:set-listen-mode', 'last']);
        });

        it('sends one last:true when a non-terminal follow-up request throws', async () => {
            queue(toolTurn([toolUse('set-listen-mode', 'tu_1')]), failingStream());
            const { service, lastFlags, order, errors } = makeService(registry);

            await expect(service.generateResponse('user', 'x')).rejects.toThrow('overloaded');

            expect(lastFlags.filter(Boolean)).toHaveLength(1);
            expect(order).toEqual(['toolResult:set-listen-mode', 'last']);
            expect(errors.map(e => e.message)).toEqual(['overloaded']);
        });

        describe('farewell after a terminal tool', () => {
            it('asks for a farewell with tools disabled when nothing was said, and ends after it', async () => {
                queue(toolTurn([toolUse('end-call', 'tu_1')]), textTurn('Transferring you now.'));
                let tokensAtResult = -1;
                const ctx = makeService(registry, e => {
                    tokensAtResult = ctx.tokens.length;
                    return { applied: true, terminal: e.toolData.action?.type === 'endCall' };
                });

                await ctx.service.generateResponse('user', 'get me a human');

                expect(streamMock).toHaveBeenCalledTimes(2);
                expect(requests[0].tool_choice).toBeUndefined();
                expect(requests[1].tool_choice).toEqual({ type: 'none' });
                expect(requests[1].tools.length).toBeGreaterThan(0);
                const [, assistant, results] = requests[1].messages;
                expect(assistant.content[0]).toMatchObject({ type: 'tool_use', id: 'tu_1' });
                expect(results.content[0]).toMatchObject({ type: 'tool_result', tool_use_id: 'tu_1' });
                // The terminal outcome is recorded before the farewell is spoken.
                expect(tokensAtResult).toBe(0);
                expect(ctx.tokens).toEqual(['Transferring you now.']);
                expect(ctx.lastFlags).toEqual([false, true]);
                expect(ctx.order).toEqual(['toolResult:end-call', 'last']);
            });

            it('makes no farewell request when the model spoke before the tool', async () => {
                queue(toolTurn([toolUse('end-call', 'tu_1')], 'Goodbye.'), textTurn('Never requested'));
                const { service, lastFlags } = makeService(registry);

                await service.generateResponse('user', 'bye');

                expect(streamMock).toHaveBeenCalledTimes(1);
                expect(lastFlags).toEqual([false, true]);
            });

            it('makes no farewell request when an earlier round of the turn already spoke', async () => {
                queue(
                    toolTurn([toolUse('set-listen-mode', 'tu_1')]),
                    toolTurn([toolUse('end-call', 'tu_2')], 'Goodbye.'),
                    textTurn('Never requested')
                );
                const { service, lastFlags, order } = makeService(registry);

                await service.generateResponse('user', 'bye');

                expect(streamMock).toHaveBeenCalledTimes(2);
                expect(lastFlags).toEqual([false, true]);
                expect(order).toEqual(['toolResult:set-listen-mode', 'toolResult:end-call', 'last']);
            });

            it('makes no follow-up for a spoken outcome even when nothing was said', async () => {
                queue(toolTurn([toolUse('set-listen-mode', 'tu_1')]), textTurn('Never requested'));
                const { service, lastFlags } = makeService(registry, () => ({
                    applied: true,
                    terminal: false,
                    spoken: true,
                }));

                await service.generateResponse('user', 'balance?');

                expect(streamMock).toHaveBeenCalledTimes(1);
                expect(lastFlags).toEqual([true]);
            });

            it('sends one last:true when the farewell request throws', async () => {
                queue(toolTurn([toolUse('end-call', 'tu_1')]), failingStream());
                const { service, lastFlags, order, errors } = makeService(registry);

                await expect(service.generateResponse('user', 'bye')).rejects.toThrow('overloaded');

                expect(lastFlags).toEqual([true]);
                expect(order).toEqual(['toolResult:end-call', 'last']);
                expect(errors.map(e => e.message)).toEqual(['overloaded']);
            });

            it('ends the turn after the farewell even if it returns tool_use', async () => {
                queue(toolTurn([toolUse('end-call', 'tu_1')]), toolTurn([toolUse('end-call', 'tu_2')], 'Bye.'));
                const { service, lastFlags } = makeService(registry);

                await service.generateResponse('user', 'bye');

                expect(streamMock).toHaveBeenCalledTimes(2);
                expect(lastFlags).toEqual([false, true]);
            });
        });
    });

    describe('cancel-previous', () => {
        it('aborts the first stream, records what it spoke, then the new prompt', async () => {
            const first = fakeStream([textDelta('Old '), textDelta('reply')], textFinal('Old reply'), { pauseAfter: 1 });
            queue(first, textTurn('New reply'));
            const { service, tokens, lastFlags } = makeService(registry);

            const p1 = service.generateResponse('user', 'one');
            await tick();
            const p2 = service.generateResponse('user', 'two');
            await Promise.all([p1, p2]);

            // No interleaving: only the first token of the old stream got out.
            expect(tokens).toEqual(['Old ', 'New reply']);
            expect(lastFlags.filter(Boolean)).toHaveLength(1);
            expect(history(service)).toEqual([
                { role: 'user', content: 'one' },
                { role: 'assistant', content: 'Old ' },
                { role: 'user', content: 'two' },
                { role: 'assistant', content: [{ type: 'text', text: 'New reply' }] },
            ]);
        });

        it('does not request while an earlier turn\'s tools are running, and merges the new prompt after the results', async () => {
            const slow = gatedTool('slow');
            registry.register(slow.tool as any);
            queue(toolTurn([toolUse('slow', 'tu_1')]), textTurn('Answer.'));
            const { service, lastFlags } = makeService(registry);

            const p1 = service.generateResponse('user', 'one');
            await tick();
            const p2 = service.generateResponse('user', 'two');
            await tick();
            // The new prompt waits: `tu_1` is unanswered until the tool finishes.
            expect(streamMock).toHaveBeenCalledTimes(1);
            slow.release();
            await Promise.all([p1, p2]);

            expect(streamMock).toHaveBeenCalledTimes(2);
            const messages = requests[1].messages;
            expect(messages.map((m: any) => m.role)).toEqual(['user', 'assistant', 'user']);
            expect(messages[2].content[0]).toMatchObject({ type: 'tool_result', tool_use_id: 'tu_1' });
            expect(messages[2].content[1]).toEqual({ type: 'text', text: 'two' });
            // The superseded turn does not send a last:true of its own.
            expect(lastFlags.filter(Boolean)).toHaveLength(1);
        });
    });

    describe('retract', () => {
        it('takes back a prompt before its stream opens, and the merged prompt leaves one user message', async () => {
            queue(textTurn('Merged answer'));
            const { service, tokens } = makeService(registry);

            const first = service.handleEvent({ type: 'prompt', text: 'Do you do SMS?' });
            await service.handleEvent({ type: 'retract' });
            await first;
            await service.handleEvent({ type: 'prompt', text: 'Do you do SMS? and voice?' });

            expect(streamMock).toHaveBeenCalledTimes(1);
            expect(tokens).toEqual(['Merged answer']);
            expect(requests[0].messages).toEqual([{ role: 'user', content: 'Do you do SMS? and voice?' }]);
        });

        it('aborts an open stream that has spoken nothing and speaks nothing from it', async () => {
            const silent = fakeStream([{ type: 'message_start' }, textDelta('SMS answer')], textFinal('SMS answer'), {
                pauseAfter: 1,
            });
            queue(silent, textTurn('Merged answer'));
            const { service, tokens, lastFlags } = makeService(registry);

            const first = service.handleEvent({ type: 'prompt', text: 'Do you do SMS?' });
            await tick();
            await service.handleEvent({ type: 'retract' });
            await first;
            await service.handleEvent({ type: 'prompt', text: 'Do you do SMS? and voice?' });

            expect(tokens).toEqual(['Merged answer']);
            expect(lastFlags.filter(Boolean)).toHaveLength(1);
            expect(requests[1].messages).toEqual([{ role: 'user', content: 'Do you do SMS? and voice?' }]);
        });

        it('leaves the history alone when the prompt is already answered', async () => {
            const { service } = makeService(registry);
            history(service).push({ role: 'user', content: 'q' }, { role: 'assistant', content: 'a' });

            await service.handleEvent({ type: 'retract' });

            expect(history(service)).toHaveLength(2);
        });

        it('drops only the text appended after tool results', async () => {
            const { service } = makeService(registry);
            const results = { type: 'tool_result', tool_use_id: 'tu_1', content: '{}' };
            history(service).push({ role: 'user', content: [results, { type: 'text', text: 'and voice?' }] });

            await service.handleEvent({ type: 'retract' });
            expect(history(service)).toEqual([{ role: 'user', content: [results] }]);

            // Nothing left to take back: the tool results stay.
            await service.handleEvent({ type: 'retract' });
            expect(history(service)).toEqual([{ role: 'user', content: [results] }]);
        });
    });

    describe('filler note', () => {
        afterEach(() => setMode('none'));

        it('is added to the system prompt only when a latency mode is on', async () => {
            queue(textTurn('a'), textTurn('b'));
            const { service } = makeService(registry);

            await service.generateResponse('user', 'one');
            setMode('embedding');
            await service.generateResponse('user', 'two');

            expect(requests[0].system[0].text).toBe('ctx');
            expect(requests[1].system[0].text).toMatch(/^ctx\n\nA brief acknowledgment may already have been spoken/);
        });
    });

    describe('interrupt', () => {
        const interruptMidStream = async (heard?: string) => {
            const stream = fakeStream([textDelta('Hello '), textDelta('world')], textFinal('Hello world'), {
                pauseAfter: 1,
            });
            queue(stream);
            const ctx = makeService(registry);
            const done = ctx.service.generateResponse('user', 'hi');
            await tick();
            ctx.service.interrupt(heard);
            await done;
            return ctx;
        };

        it('records what the caller heard, not what was streamed', async () => {
            const { service, tokens } = await interruptMidStream('Hel');
            expect(tokens).toEqual(['Hello ']);
            expect(history(service)).toEqual([
                { role: 'user', content: 'hi' },
                { role: 'assistant', content: 'Hel' },
            ]);
        });

        it('records no assistant turn when the caller heard nothing', async () => {
            const { service } = await interruptMidStream('');
            expect(history(service)).toEqual([{ role: 'user', content: 'hi' }]);
        });

        it('falls back to what was streamed when heard is unknown', async () => {
            const { service } = await interruptMidStream(undefined);
            expect(history(service)[1]).toEqual({ role: 'assistant', content: 'Hello ' });
        });

        it('sends no last:true for an interrupted turn', async () => {
            const { lastFlags } = await interruptMidStream('Hel');
            expect(lastFlags).not.toContain(true);
        });

        it('lets a barge-in during a tool finish and record it, skipping the follow-up', async () => {
            const slow = gatedTool('slow');
            registry.register(slow.tool as any);
            queue(toolTurn([toolUse('slow', 'tu_1')], 'One moment.'), textTurn('Never spoken'), textTurn('Next.'));
            const { service, tokens, order } = makeService(registry);

            const p1 = service.generateResponse('user', 'one');
            await tick();
            service.interrupt('One');
            slow.release();
            await p1;

            expect(streamMock).toHaveBeenCalledTimes(1);
            expect(order).toContain('toolResult:slow');
            expect(tokens).toEqual(['One moment.']);
            const h = history(service);
            expect(h.map((m: any) => m.role)).toEqual(['user', 'assistant', 'user']);
            expect(h[2].content[0]).toMatchObject({ type: 'tool_result', tool_use_id: 'tu_1' });

            // The next prompt joins that user message, after the tool_result.
            await service.generateResponse('user', 'again');
            const next = requests[1].messages;
            expect(next.map((m: any) => m.role)).toEqual(['user', 'assistant', 'user']);
            expect(next[2].content.map((b: any) => b.type)).toEqual(['tool_result', 'text']);
        });

        it('does not request at all when interrupted between turns', async () => {
            const slow = gatedTool('slow');
            registry.register(slow.tool as any);
            queue(toolTurn([toolUse('slow', 'tu_1')]), textTurn('Never spoken'));
            const { service } = makeService(registry);

            const p = service.generateResponse('user', 'x');
            await tick();
            service.interrupt();
            slow.release();
            await p;

            expect(streamMock).toHaveBeenCalledTimes(1);
        });
    });

    describe('context reset by a tool', () => {
        it('keeps the history valid when the tool clears it', async () => {
            const reset = defineTool<any, any>({
                name: 'change-context',
                description: 'switch context',
                parameters: { type: 'object', properties: {}, required: [] },
                handler: async (_args: any, ctx: any) => {
                    await ctx.changeContext('New prompt', 'summary');
                    return { success: true, message: 'switched' };
                },
            });
            registry.register(reset as any);
            queue(toolTurn([toolUse('change-context', 'tu_1')]), textTurn('Hello again.'));
            const { service } = makeService(registry);

            await service.generateResponse('user', 'x');

            const messages = requests[1].messages;
            expect(messages).toHaveLength(1);
            expect(messages[0].role).toBe('user');
            expect(typeof messages[0].content).toBe('string');
            expect(requests[1].system[0].text).toBe('New prompt');
            expect(requests[1].system[1].text).toContain('Context handoff summary: summary');
        });
    });

    describe('filler spacing across requests', () => {
        const noop = defineTool<any, any>({
            name: 'noop',
            description: 'does nothing',
            parameters: { type: 'object', properties: {}, required: [] },
            handler: async () => ({ success: true, message: 'ok' }),
        });

        it('adds a space between a filler and the follow-up reply', async () => {
            registry.register(noop as any);
            queue(toolTurn([toolUse('noop', 'tu_1')], 'One moment, let me check.'), textTurn("Here's", ' the answer.'));
            const { service, tokens } = makeService(registry);

            await service.generateResponse('user', 'x');

            expect(tokens.join('')).toBe("One moment, let me check. Here's the answer.");
            expect(tokens[1]).toBe(" Here's");
        });

        it('adds nothing when the filler ends in whitespace or the reply starts with it', async () => {
            registry.register(noop as any);
            queue(
                toolTurn([toolUse('noop', 'tu_1')], 'Checking. '),
                toolTurn([toolUse('noop', 'tu_2')], 'Still checking.'),
                textTurn(' Done.')
            );
            const { service, tokens } = makeService(registry);

            await service.generateResponse('user', 'x');

            expect(tokens.join('')).toBe('Checking. Still checking. Done.');
        });

        it('leaves the first request of a generation alone', async () => {
            queue(textTurn('Hello.'));
            const { service, tokens } = makeService(registry);
            await service.generateResponse('user', 'a');
            queue(textTurn('Again.'));
            await service.generateResponse('user', 'b');
            expect(tokens).toEqual(['Hello.', 'Again.']);
        });

        it('records the spaced token in the interrupted partial turn', async () => {
            registry.register(noop as any);
            queue(
                toolTurn([toolUse('noop', 'tu_1')], 'One moment.'),
                fakeStream([textDelta('Found')], textFinal('Found'), { pauseAfter: 1 })
            );
            const { service } = makeService(registry);
            const p = service.generateResponse('user', 'x');
            await vi.waitFor(() => expect((service as any).spoken).toBe(' Found'));
            service.interrupt();
            await p;
        });
    });

    describe('errors', () => {
        it('reports a stream error to the handler and rethrows', async () => {
            streamMock.mockImplementation(() => ({
                async *[Symbol.asyncIterator]() {
                    throw new Error('overloaded');
                },
                finalMessage: async () => ({}),
                abort: () => {},
            }));
            const { service, errors } = makeService(registry);

            await expect(service.generateResponse('user', 'x')).rejects.toThrow('overloaded');
            expect(errors.map(e => e.message)).toEqual(['overloaded']);
        });

        it('swallows an abort error', async () => {
            streamMock.mockImplementation(() => ({
                async *[Symbol.asyncIterator]() {},
                finalMessage: async () => {
                    throw new MockAnthropic.APIUserAbortError();
                },
                abort: () => {},
            }));
            const { service, errors } = makeService(registry);

            await expect(service.generateResponse('user', 'x')).resolves.toBeUndefined();
            expect(errors).toEqual([]);
        });
    });
});
