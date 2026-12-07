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

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { OpenAIResponseService } from '../../../src/services/OpenAIResponseService.js';
import { ServerConfig } from '../../../src/config/ServerConfig.js';
import { ToolRegistry } from '../../../src/tools/tool-registry.js';
import { defineTool } from '../../../src/tools/define-tool.js';
import { logOut } from '../../../src/utils/logger.js';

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

    describe('terminal tools do not trigger a follow-up generation', () => {
        it('does not generate again after a tool that ends the call', async () => {
            createMock.mockReturnValueOnce(fakeStream(toolCallEvents('end-call')));
            const { service } = makeService(registry);

            await service.generateResponse('user', 'goodbye');

            // One create for the original response; no follow-up.
            expect(createMock).toHaveBeenCalledTimes(1);
        });

        it('still emits a final token so the deferred end frame can flush', async () => {
            createMock.mockReturnValueOnce(fakeStream(toolCallEvents('end-call')));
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
