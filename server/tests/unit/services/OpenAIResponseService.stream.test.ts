/**
 * OpenAIResponseService — stream handling
 *
 * Two defects observed on live outbound calls, both pre-existing since v4.12:
 *
 *   1. Double speech. `processStream()` recurses on every tool call, and each
 *      follow-up stream may emit text. When the model spoke AND called
 *      `end-call` in one response, the follow-up produced a second farewell and
 *      the caller heard the goodbye twice.
 *
 *   2. Interleaved speech. `generateResponse()` had no concurrency guard, so two
 *      prompts arriving close together started two independent streams feeding
 *      the same handler — their tokens interleaved mid-sentence on the wire.
 */

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { OpenAIResponseService } from '../../../src/services/OpenAIResponseService.js';
import { ServerConfig } from '../../../src/config/ServerConfig.js';
import { ToolRegistry } from '../../../src/tools/tool-registry.js';
import { defineTool } from '../../../src/tools/define-tool.js';
import { logOut } from '../../../src/utils/logger.js';
import { getMode, setMode, type LatencyMode } from '../../../src/latency/mode.js';

vi.mock('../../../src/utils/logger.js', async (orig) => ({ ...(await orig<any>()), logOut: vi.fn(), logError: vi.fn() }));

const { createMock, ctorMock } = vi.hoisted(() => ({ createMock: vi.fn(), ctorMock: vi.fn() }));

vi.mock('openai', () => {
    class MockOpenAI {
        responses = { create: (...args: any[]) => createMock(...args) };
        constructor(options?: unknown) {
            ctorMock(options);
        }
    }
    return { default: MockOpenAI };
});

/** Minimal async-iterable stand-in for an OpenAI streaming response. */
function fakeStream(events: any[]) {
    return {
        async *[Symbol.asyncIterator]() {
            for (const event of events) yield event;
        },
    };
}

const toolCallEvents = (name: string) => [
    {
        type: 'response.output_item.added',
        item: { type: 'function_call', id: 'fc_1', call_id: 'call_1', name, arguments: '{}' },
    },
    { type: 'response.function_call_arguments.done' },
    { type: 'response.completed' },
];

const textEvents = (...tokens: string[]) => [
    ...tokens.map(t => ({ type: 'response.output_text.delta', delta: t })),
    { type: 'response.completed' },
];

function makeService(registry: ToolRegistry) {
    const contexts = { get: async () => null, getDefault: async () => 'ctx' };
    const service = new OpenAIResponseService(contexts, registry, ServerConfig.forTesting());
    const tokens: string[] = [];
    const lastFlags: boolean[] = [];
    service.createResponseHandler({
        content: r => {
            if (r.token) tokens.push(r.token);
            lastFlags.push(r.last);
        },
        // Stands in for the transport: only endCall ends the call.
        toolResult: e => ({ applied: true, terminal: e.toolData.action?.type === 'endCall' }),
        error: () => {},
        callSid: () => {},
    });
    return { service, tokens, lastFlags };
}

const terminalTool = defineTool<any, any>({
    name: 'end-call',
    description: 'ends the call',
    parameters: { type: 'object', properties: {}, required: [] },
    handler: () => ({
        success: true,
        message: 'Call ended successfully',
        action: { type: 'endCall', handoffData: '{}' },
    }),
});

const plainTool = defineTool<any, any>({
    name: 'set-listen-mode',
    description: 'toggles listen mode',
    parameters: { type: 'object', properties: {}, required: [] },
    handler: () => ({ success: true, message: 'ok', action: { type: 'listenMode', enabled: false } }),
});

describe('OpenAIResponseService — reasoning effort', () => {
    beforeEach(() => createMock.mockReset());

    const run = async (config: ServerConfig) => {
        createMock.mockResolvedValue(fakeStream(textEvents('hi')));
        const contexts = { get: async () => null, getDefault: async () => 'ctx' };
        const service = new OpenAIResponseService(contexts, new ToolRegistry(), config);
        service.createResponseHandler({ content: () => {}, toolResult: () => {}, error: () => {}, callSid: () => {} });
        await service.handleEvent({ type: 'prompt', text: 'hello' });
        return createMock.mock.calls[0][0];
    };

    it('sends reasoning.effort when configured', async () => {
        const request = await run(ServerConfig.forTesting({ openaiEffort: 'low' }));
        expect(request.reasoning).toEqual({ effort: 'low' });
    });

    it('creates the client against the configured base URL', () => {
        ctorMock.mockReset();
        const contexts = { get: async () => null, getDefault: async () => 'ctx' };
        new OpenAIResponseService(
            contexts,
            new ToolRegistry(),
            ServerConfig.forTesting({ openaiBaseUrl: 'https://litellm.example.test/v1' })
        );
        expect(ctorMock).toHaveBeenCalledWith({ baseURL: 'https://litellm.example.test/v1' });
    });

    it('omits reasoning when unset, so non-reasoning models keep working', async () => {
        const request = await run(ServerConfig.forTesting());
        expect(request).not.toHaveProperty('reasoning');
    });
});

describe('OpenAIResponseService — stream handling', () => {
    let registry: ToolRegistry;

    beforeEach(() => {
        createMock.mockReset();
        registry = new ToolRegistry();
        registry.register(terminalTool as any).register(plainTool as any);
    });

    describe('terminal tools do not trigger a follow-up generation once something was said', () => {
        it('does not generate again after a tool that ends the call, once something was said', async () => {
            createMock.mockReturnValueOnce(fakeStream([
                    { type: 'response.output_text.delta', delta: 'Goodbye.' },
                    ...toolCallEvents('end-call'),
                ]));
            const { service } = makeService(registry);

            await service.generateResponse('user', 'goodbye');

            // One create for the original response; no follow-up.
            expect(createMock).toHaveBeenCalledTimes(1);
        });

        it('still emits a final token so the deferred end frame can flush', async () => {
            createMock.mockReturnValueOnce(fakeStream([
                    { type: 'response.output_text.delta', delta: 'Goodbye.' },
                    ...toolCallEvents('end-call'),
                ]));
            const { service, lastFlags } = makeService(registry);

            await service.generateResponse('user', 'goodbye');

            // The session defers the terminal frame until the last text token —
            // without this the call would never hang up.
            expect(lastFlags).toContain(true);
        });

        it('does not speak a second farewell after the model already spoke', async () => {
            // Model speaks AND calls end-call in the same response — the exact
            // shape seen on call CA0668e8..., which produced two greetings.
            createMock.mockReturnValueOnce(
                fakeStream([
                    { type: 'response.output_text.delta', delta: 'Goodbye.' },
                    ...toolCallEvents('end-call'),
                ])
            );
            const { service, tokens } = makeService(registry);

            await service.generateResponse('user', 'bye');

            expect(tokens.filter(Boolean)).toEqual(['Goodbye.']);
            expect(createMock).toHaveBeenCalledTimes(1);
        });

        it('does not generate again after a tool whose answer was already spoken', async () => {
            createMock.mockReturnValueOnce(fakeStream(toolCallEvents('set-listen-mode')));
            const { service, lastFlags } = makeService(registry);
            (service as any).responseHandler.toolResult = () => ({ applied: true, terminal: false, spoken: true });

            await service.generateResponse('user', 'balance?');

            expect(createMock).toHaveBeenCalledTimes(1);
            expect(lastFlags).toContain(true);
            // The tool's output stays in history for the next prompt.
            const outputs = (service as any).inputMessages.filter((m: any) => m.type === 'function_call_output');
            expect(outputs).toHaveLength(1);
        });

        it('does not generate again after a spoken outcome even with nothing said before it', async () => {
            createMock.mockReturnValueOnce(fakeStream(toolCallEvents('set-listen-mode')));
            const { service, lastFlags } = makeService(registry);
            (service as any).responseHandler.toolResult = () => ({ applied: true, terminal: false, spoken: true });

            await service.generateResponse('user', 'balance?');

            expect(createMock).toHaveBeenCalledTimes(1);
            expect(lastFlags.filter(Boolean)).toHaveLength(1);
        });

        it('says a farewell after a terminal tool when nothing was said, after the tool result', async () => {
            createMock
                .mockReturnValueOnce(fakeStream(toolCallEvents('end-call')))
                .mockReturnValueOnce(fakeStream(textEvents('Transferring ', 'you now.')));
            const { service } = makeService(registry);
            const order: string[] = [];
            const handler = (service as any).responseHandler;
            const toolResult = handler.toolResult;
            const content = handler.content;
            handler.toolResult = (e: any) => {
                order.push('toolResult');
                return toolResult(e);
            };
            handler.content = (r: any) => {
                order.push(r.last ? 'last' : r.token);
                content(r);
            };

            await service.generateResponse('user', 'a human please');

            expect(createMock).toHaveBeenCalledTimes(2);
            expect(createMock.mock.calls[1][0].tool_choice).toBe('none');
            expect(createMock.mock.calls[1][0].tools).toBeDefined();
            expect(createMock.mock.calls[0][0]).not.toHaveProperty('tool_choice');
            expect(order).toEqual(['toolResult', 'Transferring ', 'you now.', 'last']);
        });

        it('says no farewell when the terminal tool follows an earlier tool round that spoke', async () => {
            createMock
                .mockReturnValueOnce(fakeStream(toolCallEvents('set-listen-mode')))
                .mockReturnValueOnce(
                    fakeStream([
                        { type: 'response.output_text.delta', delta: 'Let me transfer you.' },
                        ...toolCallEvents('end-call'),
                    ])
                );
            const { service, tokens, lastFlags } = makeService(registry);

            await service.generateResponse('user', 'a human please');

            expect(createMock).toHaveBeenCalledTimes(2);
            expect(tokens.join('')).toBe('Let me transfer you.');
            expect(lastFlags.filter(Boolean)).toHaveLength(1);
        });

        it.each([
            ['the request rejects', () => Promise.reject(new Error('boom'))],
            [
                'the stream throws',
                () =>
                    Promise.resolve({
                        async *[Symbol.asyncIterator]() {
                            yield { type: 'response.output_text.delta', delta: 'Transf' };
                            throw new Error('boom');
                        },
                    }),
            ],
        ])('still sends exactly one last:true when the farewell fails (%s)', async (_name, failure) => {
            createMock
                .mockReturnValueOnce(fakeStream(toolCallEvents('end-call')))
                .mockImplementationOnce(failure);
            const { service, lastFlags } = makeService(registry);

            await service.generateResponse('user', 'a human please');

            expect(createMock).toHaveBeenCalledTimes(2);
            expect(lastFlags.filter(Boolean)).toHaveLength(1);
        });

        it('DOES generate a follow-up after a non-terminal tool', async () => {
            createMock
                .mockReturnValueOnce(fakeStream(toolCallEvents('set-listen-mode')))
                .mockReturnValueOnce(fakeStream(textEvents('Hello ', 'there.')));
            const { service, tokens } = makeService(registry);

            await service.generateResponse('user', 'hello');

            // The follow-up is how a tool-then-speak turn produces its speech.
            expect(createMock).toHaveBeenCalledTimes(2);
            expect(tokens.join('')).toBe('Hello there.');
        });
    });

    describe('one last:true per turn', () => {
        const lastCount = (flags: boolean[]) => flags.filter(Boolean).length;

        it('sends one after a non-terminal tool and its follow-up', async () => {
            createMock
                .mockReturnValueOnce(fakeStream(toolCallEvents('set-listen-mode')))
                .mockReturnValueOnce(fakeStream(textEvents('Done.')));
            const { service, lastFlags } = makeService(registry);

            await service.generateResponse('user', 'hello');

            expect(lastCount(lastFlags)).toBe(1);
        });

        it('sends one when a follow-up calls another tool', async () => {
            createMock
                .mockReturnValueOnce(fakeStream(toolCallEvents('set-listen-mode')))
                .mockReturnValueOnce(fakeStream(toolCallEvents('set-listen-mode')))
                .mockReturnValueOnce(fakeStream(textEvents('Done.')));
            const { service, lastFlags } = makeService(registry);

            await service.generateResponse('user', 'hello');

            expect(createMock).toHaveBeenCalledTimes(3);
            expect(lastCount(lastFlags)).toBe(1);
        });

        it('sends one after a terminal tool', async () => {
            createMock.mockReturnValueOnce(fakeStream([
                    { type: 'response.output_text.delta', delta: 'Goodbye.' },
                    ...toolCallEvents('end-call'),
                ]));
            const { service, lastFlags } = makeService(registry);

            await service.generateResponse('user', 'bye');

            expect(lastCount(lastFlags)).toBe(1);
        });
    });

    describe('the model is told what the transport did', () => {
        it('reports a dropped action as a failure in the function output', async () => {
            createMock
                .mockReturnValueOnce(fakeStream(toolCallEvents('set-listen-mode')))
                .mockReturnValueOnce(fakeStream(textEvents('Sorry.')));
            const { service } = makeService(registry);
            (service as any).responseHandler.toolResult = () => ({
                applied: false,
                terminal: false,
                detail: 'This call only supports: en-AU, fr-FR',
            });

            await service.generateResponse('user', 'German please');

            const followUpInput = createMock.mock.calls[1][0].input;
            const output = followUpInput.find((m: any) => m.type === 'function_call_output');
            expect(JSON.parse(output.output)).toMatchObject({
                success: false,
                message: 'This call only supports: en-AU, fr-FR',
            });
        });
    });

    describe('cancel-previous concurrency guard', () => {
        it('abandons an in-flight stream when a newer prompt arrives', async () => {
            let release!: () => void;
            const gate = new Promise<void>(resolve => {
                release = resolve;
            });
            // Resolves once the consumer has actually handled the first token,
            // so the second prompt is issued mid-stream rather than racing a
            // fixed number of microticks.
            let firstEmitted!: () => void;
            const emitted = new Promise<void>(resolve => {
                firstEmitted = resolve;
            });

            const slowStream = {
                async *[Symbol.asyncIterator]() {
                    yield { type: 'response.output_text.delta', delta: 'stale-first' };
                    firstEmitted();
                    await gate;
                    yield { type: 'response.output_text.delta', delta: 'stale-second' };
                    yield { type: 'response.completed' };
                },
            };

            createMock
                .mockReturnValueOnce(slowStream)
                .mockReturnValueOnce(fakeStream(textEvents('fresh')));

            const { service, tokens } = makeService(registry);

            const first = service.generateResponse('user', 'first prompt');
            await emitted; // 'stale-first' has now reached the handler
            const second = service.generateResponse('user', 'second prompt');
            await second;
            release();
            await first;

            expect(tokens).toContain('stale-first'); // emitted before supersession
            expect(tokens).toContain('fresh');
            // The whole point: the stale stream must not resume mid-sentence
            // alongside the newer response.
            expect(tokens).not.toContain('stale-second');
        });

        it('lets a single stream run to completion when nothing supersedes it', async () => {
            createMock.mockReturnValueOnce(fakeStream(textEvents('one ', 'two ', 'three')));
            const { service, tokens } = makeService(registry);

            await service.generateResponse('user', 'hello');

            expect(tokens.join('')).toBe('one two three');
        });
    });

    describe('retract and interrupt', () => {
        const messages = (service: any) => service.inputMessages as any[];

        it('retract removes the last user message when it is unanswered', async () => {
            const { service } = makeService(registry);
            await service.insertMessage('user', 'first');
            await service.insertMessage('assistant', 'answer');
            await service.insertMessage('user', 'Do you do SMS?');
            await service.handleEvent({ type: 'retract' });
            expect(messages(service).map(m => m.content)).toEqual(['first', 'answer']);
            expect(vi.mocked(logOut).mock.calls.some(c => String(c[1]).includes('retracted unanswered prompt'))).toBe(true);
        });

        it('retract leaves the history alone when an assistant or tool message follows the user message', async () => {
            const { service } = makeService(registry);
            await service.insertMessage('user', 'q');
            await service.insertMessage('assistant', 'a');
            await service.handleEvent({ type: 'retract' });
            expect(messages(service)).toHaveLength(2);
            (service as any).inputMessages.push({ type: 'function_call_output', call_id: 'c', output: '{}' });
            await service.handleEvent({ type: 'retract' });
            expect(messages(service)).toHaveLength(3);
        });

        it('retract stops the old stream (superseded generation) and the merged prompt leaves one user message', async () => {
            let release!: () => void;
            const gate = new Promise<void>(r => (release = r));
            createMock.mockReturnValueOnce({
                async *[Symbol.asyncIterator]() {
                    await gate;
                    yield { type: 'response.output_text.delta', delta: 'SMS answer' };
                },
            });
            createMock.mockReturnValueOnce(fakeStream(textEvents('merged answer')));
            const { service, tokens } = makeService(registry);

            const first = service.handleEvent({ type: 'prompt', text: 'Do you do SMS?' });
            await service.handleEvent({ type: 'retract' });
            release();
            await first;
            expect(tokens).toEqual([]);

            await service.handleEvent({ type: 'prompt', text: 'Do you do SMS? and voice?' });
            expect(tokens).toEqual(['merged answer']);
            expect(messages(service).filter(m => m.role === 'user').map(m => m.content)).toEqual(['Do you do SMS? and voice?']);
        });

        it('logs when a stream is stopped by an interrupt', async () => {
            createMock.mockReturnValueOnce(fakeStream(textEvents('hello')));
            const { service, tokens } = makeService(registry);
            const run = service.handleEvent({ type: 'prompt', text: 'hi' });
            await service.handleEvent({ type: 'interrupt' });
            await run;
            expect(tokens).toEqual([]);
            expect(vi.mocked(logOut).mock.calls.some(c => String(c[1]).includes('stream stopped by interrupt (generation 1)'))).toBe(true);
        });
    });
});

describe('OpenAIResponseService — assistant turns in history', () => {
    let registry: ToolRegistry;
    /** Snapshot of each request's `input`; the service mutates one array in place. */
    let inputs: any[][];

    /** Streams `tokens`, then parks until released; `paused` resolves once parked. */
    const gated = (tokens: string[], rest: any[] = [{ type: 'response.completed' }]) => {
        let release!: () => void;
        let parked!: () => void;
        const gate = new Promise<void>(resolve => (release = resolve));
        const paused = new Promise<void>(resolve => (parked = resolve));
        const stream = {
            async *[Symbol.asyncIterator]() {
                for (const t of tokens) yield { type: 'response.output_text.delta', delta: t };
                parked();
                await gate;
                yield* rest;
            },
        };
        return { stream, paused, release };
    };

    const assistantTexts = (input: any[]) =>
        input.filter(m => m.role === 'assistant').map(m => m.content);

    beforeEach(() => {
        createMock.mockReset();
        inputs = [];
        registry = new ToolRegistry();
        registry.register(terminalTool as any).register(plainTool as any);
    });

    /** Serves `streams` in order, snapshotting each request's input. */
    const setup = (...streams: any[]) => {
        createMock.mockReset();
        inputs = [];
        let i = 0;
        createMock.mockImplementation(async (req: any) => {
            inputs.push(structuredClone(req.input));
            return streams[i++];
        });
    };

    it('includes the previous reply in the next request', async () => {
        setup(fakeStream(textEvents('Hi ', 'there.')), fakeStream(textEvents('ok')));
        const { service } = makeService(registry);

        await service.generateResponse('user', 'hello');
        await service.generateResponse('user', 'again');

        expect(inputs[1]).toEqual([
            { role: 'user', content: 'hello' },
            { role: 'assistant', content: 'Hi there.' },
            { role: 'user', content: 'again' },
        ]);
    });

    it('does not record an empty reply', async () => {
        setup(fakeStream(textEvents()), fakeStream(textEvents('ok')));
        const { service } = makeService(registry);

        await service.generateResponse('user', 'hello');
        await service.generateResponse('user', 'again');

        expect(assistantTexts(inputs[1])).toEqual([]);
    });

    describe('retract', () => {
        it('keeps the earlier reply, drops the unanswered prompt and records nothing from the stale stream', async () => {
            const slow = gated([], [{ type: 'response.output_text.delta', delta: 'stale' }, { type: 'response.completed' }]);
            setup(fakeStream(textEvents('reply one')), slow.stream, fakeStream(textEvents('merged answer')));
            const { service } = makeService(registry);

            await service.generateResponse('user', 'one');
            const second = service.handleEvent({ type: 'prompt', text: 'two' });
            await slow.paused;
            await service.handleEvent({ type: 'retract' });
            slow.release();
            await second;
            await service.handleEvent({ type: 'prompt', text: 'two and three' });

            expect(inputs[2]).toEqual([
                { role: 'user', content: 'one' },
                { role: 'assistant', content: 'reply one' },
                { role: 'user', content: 'two and three' },
            ]);
        });

        it('records a partial answer that was already streamed and does not pop the prompt', async () => {
            const slow = gated(['Partial']);
            setup(slow.stream, fakeStream(textEvents('ok')));
            const { service } = makeService(registry);

            const first = service.handleEvent({ type: 'prompt', text: 'q' });
            await slow.paused;
            await service.handleEvent({ type: 'retract' });
            slow.release();
            await first;
            await service.handleEvent({ type: 'prompt', text: 'next' });

            expect(inputs[1]).toEqual([
                { role: 'user', content: 'q' },
                { role: 'assistant', content: 'Partial' },
                { role: 'user', content: 'next' },
            ]);
        });

        it('pops nothing when the last message is an assistant reply', async () => {
            setup(fakeStream(textEvents('reply one')));
            const { service } = makeService(registry);

            await service.generateResponse('user', 'one');
            await service.handleEvent({ type: 'retract' });

            expect((service as any).inputMessages).toEqual([
                { role: 'user', content: 'one' },
                { role: 'assistant', content: 'reply one' },
            ]);
        });
    });

    describe('filler note in instructions', () => {
        const NOTE = 'A brief acknowledgment may already have been spoken';
        const count = (text: string) => text.split(NOTE).length - 1;
        let savedMode: LatencyMode;
        beforeEach(() => { savedMode = getMode(); });
        afterEach(() => setMode(savedMode));

        const instructionsAfterEvents = async (mode: LatencyMode) => {
            setMode(mode);
            createMock.mockReset();
            const seen: string[] = [];
            createMock.mockImplementation(async (req: any) => {
                seen.push(req.instructions);
                return fakeStream(textEvents('ok'));
            });
            const { service } = makeService(registry);
            await service.handleEvent({ type: 'setup', setup: { callSid: 'CA1' }, parameters: {} } as any);
            await service.handleEvent({ type: 'status', status: { a: 1 } } as any);
            await service.handleEvent({ type: 'status', status: { b: 2 } } as any);
            await service.generateResponse('user', 'hi');
            return { seen, service };
        };

        it('appears once per request with a filler mode on', async () => {
            const { seen } = await instructionsAfterEvents('jev');
            expect(count(seen[0])).toBe(1);
        });

        it('is absent with mode none, and never stored in the instructions', async () => {
            const { seen, service } = await instructionsAfterEvents('jev');
            setMode('none');
            createMock.mockImplementation(async (req: any) => {
                seen.push(req.instructions);
                return fakeStream(textEvents('ok'));
            });
            await service.generateResponse('user', 'again');
            expect(count(seen[1])).toBe(0);
            expect(count((service as any).instructions)).toBe(0);
        });
    });

    describe('interrupt', () => {
        it('records only what the caller heard', async () => {
            const slow = gated(['Hello there, how are you today?']);
            setup(slow.stream, fakeStream(textEvents('ok')));
            const { service } = makeService(registry);

            const first = service.generateResponse('user', 'hi');
            await slow.paused;
            await service.handleEvent({ type: 'interrupt', heard: 'Hello there' } as any);
            slow.release();
            await first;
            await service.generateResponse('user', 'next');

            expect(inputs[1]).toEqual([
                { role: 'user', content: 'hi' },
                { role: 'assistant', content: 'Hello there' },
                { role: 'user', content: 'next' },
            ]);
        });

        it('falls back to what was streamed when heard is unknown', async () => {
            const slow = gated(['Hello ', 'there']);
            setup(slow.stream, fakeStream(textEvents('ok')));
            const { service } = makeService(registry);

            const first = service.generateResponse('user', 'hi');
            await slow.paused;
            await service.handleEvent({ type: 'interrupt' } as any);
            slow.release();
            await first;
            await service.generateResponse('user', 'next');

            expect(assistantTexts(inputs[1])).toEqual(['Hello there']);
        });

        it('does not record the interrupted turn twice or after the stream resumes', async () => {
            const slow = gated(['Hello'], textEvents(' more'));
            setup(slow.stream, fakeStream(textEvents('ok')));
            const { service } = makeService(registry);

            const first = service.generateResponse('user', 'hi');
            await slow.paused;
            service.interrupt('Hello');
            service.interrupt('Hello');
            slow.release();
            await first;
            await service.generateResponse('user', 'next');

            expect(assistantTexts(inputs[1])).toEqual(['Hello']);
        });
    });

    describe('cancel-previous', () => {
        it('records the superseded partial before the new prompt, and nothing more', async () => {
            const slow = gated(['stale-first'], textEvents('stale-second'));
            setup(slow.stream, fakeStream(textEvents('fresh')), fakeStream(textEvents('ok')));
            const { service } = makeService(registry);

            const first = service.generateResponse('user', 'first prompt');
            await slow.paused;
            await service.generateResponse('user', 'second prompt');
            slow.release();
            await first;
            await service.generateResponse('user', 'third prompt');

            expect(inputs[1]).toEqual([
                { role: 'user', content: 'first prompt' },
                { role: 'assistant', content: 'stale-first' },
                { role: 'user', content: 'second prompt' },
            ]);
            expect(inputs[2]).toEqual([
                { role: 'user', content: 'first prompt' },
                { role: 'assistant', content: 'stale-first' },
                { role: 'user', content: 'second prompt' },
                { role: 'assistant', content: 'fresh' },
                { role: 'user', content: 'third prompt' },
            ]);
        });
    });

    describe('tool calls', () => {
        it('orders user, assistant text, function_call, output, then records the follow-up', async () => {
            setup(
                fakeStream([
                    { type: 'response.output_text.delta', delta: 'One moment.' },
                    ...toolCallEvents('set-listen-mode'),
                ]),
                fakeStream(textEvents("Here's the answer.")),
                fakeStream(textEvents('ok'))
            );
            const { service } = makeService(registry);

            await service.generateResponse('user', 'check');
            await service.generateResponse('user', 'thanks');

            expect(inputs[1].map((m: any) => m.role ?? m.type)).toEqual([
                'user',
                'assistant',
                'function_call',
                'function_call_output',
            ]);
            expect(inputs[1][1].content).toBe('One moment.');
            expect(inputs[2].map((m: any) => m.role ?? m.type)).toEqual([
                'user',
                'assistant',
                'function_call',
                'function_call_output',
                'assistant',
                'user',
            ]);
            expect(inputs[2][4].content).toBe(" Here's the answer.");
        });

        it('never records or executes a partial tool call', async () => {
            const handler = vi.fn(() => ({ success: true, message: 'ok' }));
            registry.register(
                defineTool<any, any>({
                    name: 'lookup',
                    description: 'x',
                    parameters: { type: 'object', properties: {}, required: [] },
                    handler,
                }) as any
            );
            const slow = gated(['Checking.'], [
                {
                    type: 'response.output_item.added',
                    item: { type: 'function_call', id: 'fc_1', call_id: 'call_1', name: 'lookup', arguments: '{}' },
                },
                { type: 'response.function_call_arguments.done' },
                { type: 'response.completed' },
            ]);
            setup(slow.stream, fakeStream(textEvents('ok')));
            const { service } = makeService(registry);

            const first = service.generateResponse('user', 'go');
            await slow.paused;
            service.interrupt('Checking.');
            slow.release();
            await first;
            await service.generateResponse('user', 'next');

            expect(handler).not.toHaveBeenCalled();
            expect(inputs[1]).toEqual([
                { role: 'user', content: 'go' },
                { role: 'assistant', content: 'Checking.' },
                { role: 'user', content: 'next' },
            ]);
        });

        it('keeps the tool and records only the unrecorded remainder of heard after an interrupt in the follow-up', async () => {
            const followUp = gated(["Here's the ", 'answer.']);
            setup(
                fakeStream([
                    { type: 'response.output_text.delta', delta: 'One moment.' },
                    ...toolCallEvents('set-listen-mode'),
                ]),
                followUp.stream,
                fakeStream(textEvents('ok'))
            );
            const { service } = makeService(registry);

            const first = service.generateResponse('user', 'check');
            await followUp.paused;
            await service.handleEvent({ type: 'interrupt', heard: "One moment. Here's the" } as any);
            followUp.release();
            await first;
            await service.generateResponse('user', 'next');

            expect(inputs[2].map((m: any) => m.role ?? m.type)).toEqual([
                'user',
                'assistant',
                'function_call',
                'function_call_output',
                'assistant',
                'user',
            ]);
            expect(inputs[2][4].content).toBe("Here's the");
        });

        it('drops a heard that is entirely already-recorded text', async () => {
            const followUp = gated(['More.']);
            setup(
                fakeStream([
                    { type: 'response.output_text.delta', delta: 'One moment.' },
                    ...toolCallEvents('set-listen-mode'),
                ]),
                followUp.stream,
                fakeStream(textEvents('ok'))
            );
            const { service } = makeService(registry);

            const first = service.generateResponse('user', 'check');
            await followUp.paused;
            service.interrupt('One moment.');
            followUp.release();
            await first;
            await service.generateResponse('user', 'next');

            expect(assistantTexts(inputs[2])).toEqual(['One moment.']);
        });
    });

    describe('a tool that outlives its turn', () => {
        const tick = () => new Promise(r => setTimeout(r, 0));
        const roles = (input: any[]) => input.map(m => m.role ?? m.type);

        /** A tool that parks until released; `onRun` runs once it resolves. */
        const gatedTool = (onRun?: (service: any) => Promise<void>) => {
            let release!: () => void;
            const gate = new Promise<void>(r => (release = r));
            let service: any;
            const tool = defineTool<any, any>({
                name: 'slow',
                description: 'slow',
                parameters: { type: 'object', properties: {}, required: [] },
                handler: async () => {
                    await gate;
                    await onRun?.(service);
                    return { success: true, message: 'slow done' };
                },
            });
            return { tool, release, bind: (s: any) => (service = s) };
        };

        it('puts the pair before a prompt that arrived while the tool ran, with no abandoned follow-up', async () => {
            const slow = gatedTool();
            registry.register(slow.tool as any);
            setup(fakeStream(toolCallEvents('slow')), fakeStream(textEvents('Answer.')), fakeStream(textEvents('ok')));
            const { service, lastFlags } = makeService(registry);

            const p1 = service.generateResponse('user', 'one');
            await tick();
            const p2 = service.generateResponse('user', 'two');
            await tick();
            slow.release();
            await Promise.all([p1, p2]);

            // Request 0 is prompt 1, request 1 is prompt 2; the stale follow-up never ran.
            expect(createMock).toHaveBeenCalledTimes(2);
            expect(lastFlags.filter(Boolean)).toHaveLength(1);

            await service.generateResponse('user', 'three');
            const roleList = roles(inputs[2]);
            expect(roleList.slice(0, 4)).toEqual(['user', 'function_call', 'function_call_output', 'user']);
            expect(inputs[2][3].content).toBe('two');
        });

        it('records the pair but makes no follow-up after an interrupt', async () => {
            const slow = gatedTool();
            registry.register(slow.tool as any);
            setup(fakeStream(toolCallEvents('slow')), fakeStream(textEvents('Never spoken.')), fakeStream(textEvents('Next.')));
            const { service, tokens, lastFlags } = makeService(registry);

            const p1 = service.generateResponse('user', 'one');
            await tick();
            service.interrupt();
            slow.release();
            await p1;

            expect(createMock).toHaveBeenCalledTimes(1);
            expect(tokens).toEqual([]);
            expect(lastFlags).not.toContain(true);

            await service.generateResponse('user', 'again');
            expect(roles(inputs[1])).toEqual(['user', 'function_call', 'function_call_output', 'user']);
        });

        it('starts the new history with the pair when the tool reset the history', async () => {
            const slow = gatedTool(s => s.updateContext('fresh context'));
            registry.register(slow.tool as any);
            setup(fakeStream(toolCallEvents('slow')), fakeStream(textEvents('Hi.')), fakeStream(textEvents('ok')));
            const { service } = makeService(registry);
            slow.bind(service);

            const p1 = service.generateResponse('user', 'one');
            await tick();
            slow.release();
            await p1;
            await service.generateResponse('user', 'next');

            // The follow-up after the reset sees only the pair, not prompt 'one'.
            expect(roles(inputs[1])).toEqual(['function_call', 'function_call_output']);
            const last = inputs[inputs.length - 1];
            expect(roles(last)).toEqual(['function_call', 'function_call_output', 'assistant', 'user']);
            expect(last[last.length - 1]).toEqual({ role: 'user', content: 'next' });
        });
    });

    describe('filler spacing', () => {
        it('separates a follow-up from the filler that precedes it', async () => {
            setup(
                fakeStream([
                    { type: 'response.output_text.delta', delta: 'Let me check.' },
                    ...toolCallEvents('set-listen-mode'),
                ]),
                fakeStream(textEvents("Here's", ' it.'))
            );
            const { service, tokens } = makeService(registry);

            await service.generateResponse('user', 'check');

            expect(tokens.join('')).toBe("Let me check. Here's it.");
        });

        it('adds no space when the filler already ends in whitespace or the follow-up starts with one', async () => {
            setup(
                fakeStream([
                    { type: 'response.output_text.delta', delta: 'Checking. ' },
                    ...toolCallEvents('set-listen-mode'),
                ]),
                fakeStream(textEvents('Done.'))
            );
            const { service, tokens } = makeService(registry);
            await service.generateResponse('user', 'a');
            expect(tokens.join('')).toBe('Checking. Done.');

            setup(
                fakeStream([
                    { type: 'response.output_text.delta', delta: 'Checking.' },
                    ...toolCallEvents('set-listen-mode'),
                ]),
                fakeStream(textEvents(' Done.'))
            );
            tokens.length = 0;
            await service.generateResponse('user', 'b');
            expect(tokens.join('')).toBe('Checking. Done.');
        });
    });
});

