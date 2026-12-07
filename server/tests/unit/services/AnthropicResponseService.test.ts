/**
 * AnthropicResponseService Tests
 *
 * Construction, event handling and request shape. Streaming behaviour lives in
 * AnthropicResponseService.stream.test.ts. Like the OpenAI tests, these assert
 * on observable state: `tests/` is type-checked, but a `toBeDefined()`-only
 * test passes even when the call signature is wrong.
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { AnthropicResponseService } from '../../../src/services/AnthropicResponseService.js';
import { ServerConfig } from '../../../src/config/ServerConfig.js';
import { ToolRegistry } from '../../../src/tools/tool-registry.js';
import { defineTool } from '../../../src/tools/define-tool.js';
import { ContextNotFoundError } from '../../../src/services/ContextStore.js';

const { streamMock, ctorMock, MockAnthropic } = vi.hoisted(() => {
    const ctorMock = vi.fn();
    class MockAnthropic {
        static APIUserAbortError = class extends Error {};
        static APIError = class extends Error {};
        messages = { stream: (...args: any[]) => streamMock(...args) };
        constructor(options?: unknown) {
            ctorMock(options);
        }
    }
    return { streamMock: vi.fn(), ctorMock, MockAnthropic };
});

vi.mock('@anthropic-ai/sdk', () => ({ default: MockAnthropic }));

/** In-memory ContextSource: `defaultContext` plus any extra keys. */
function fakeContexts(extra: Record<string, string> = {}) {
    const all: Record<string, string> = { defaultContext: 'Test context for conversation', ...extra };
    return {
        get: vi.fn(async (key: string) => all[key] ?? null),
        getDefault: vi.fn(async () => all.defaultContext),
    };
}

/** A stream that ends the turn with plain text. */
function textStream(text: string) {
    return {
        async *[Symbol.asyncIterator]() {
            yield { type: 'content_block_delta', delta: { type: 'text_delta', text } };
        },
        finalMessage: async () => ({
            content: [{ type: 'text', text }],
            stop_reason: 'end_turn',
            usage: {},
        }),
        abort: () => {},
    };
}

function setup(registry = new ToolRegistry(), config = ServerConfig.forTesting(), extra: Record<string, string> = {}) {
    const contexts = fakeContexts(extra);
    const service = new AnthropicResponseService(contexts, registry, config);
    service.createResponseHandler({
        content: () => {},
        toolResult: () => ({ applied: true, terminal: false }),
        error: () => {},
        callSid: () => {},
    });
    return { service, contexts };
}

const system = () => streamMock.mock.calls[0][0].system[0].text as string;

describe('AnthropicResponseService', () => {
    let registry: ToolRegistry;

    beforeEach(() => {
        streamMock.mockReset();
        streamMock.mockImplementation(() => textStream('ok'));
        registry = new ToolRegistry();
    });

    describe('constructor', () => {
        it('takes model, max tokens and effort from config', () => {
            const { service } = setup(
                registry,
                ServerConfig.forTesting({
                    anthropicModel: 'claude-haiku-5-5',
                    anthropicMaxTokens: 400,
                    anthropicEffort: 'medium',
                })
            );
            expect((service as any).model).toBe('claude-haiku-5-5');
            expect((service as any).maxTokens).toBe(400);
            expect((service as any).effort).toBe('medium');
        });

        it('creates the client against the configured base URL', () => {
            ctorMock.mockReset();
            setup(registry, ServerConfig.forTesting({ anthropicBaseUrl: 'https://litellm.example.test' }));
            expect(ctorMock).toHaveBeenCalledWith(
                expect.objectContaining({ baseURL: 'https://litellm.example.test' })
            );
        });

        it('loads no context until needed and retains the registry', () => {
            const { service, contexts } = setup(registry);
            expect((service as any).instructions).toBeNull();
            expect((service as any).registry).toBe(registry);
            expect(contexts.getDefault).not.toHaveBeenCalled();
        });
    });

    describe('handleEvent', () => {
        it('setup appends the call details to the instructions', async () => {
            const { service } = setup(registry);
            await service.handleEvent({
                type: 'setup',
                setup: { callSid: 'CA1', from: '+1555' },
                parameters: { foo: 'bar' },
            });
            expect((service as any).instructions).toBe('Test context for conversation');
            const notes = (service as any).callNotes as string;
            expect(notes).toContain('CA1');
            expect(notes).toContain('"foo": "bar"');
        });

        it('setup swaps in the contextKey override', async () => {
            const { service } = setup(registry, ServerConfig.forTesting(), { sales: 'Sales prompt' });
            await service.handleEvent({
                type: 'setup',
                setup: { customParameters: { contextKey: 'sales' } },
                parameters: {},
            });
            expect((service as any).instructions).toMatch(/^Sales prompt/);
        });

        it('setup falls back to the default context on an unknown key', async () => {
            const { service } = setup(registry);
            await service.handleEvent({
                type: 'setup',
                setup: { customParameters: { contextKey: 'nope' } },
                parameters: {},
            });
            expect((service as any).instructions).toMatch(/^Test context for conversation/);
        });

        it('status appends to the call notes, not the base', async () => {
            const { service } = setup(registry);
            await service.handleEvent({ type: 'status', status: { callStatus: 'ringing' } });
            expect((service as any).callNotes).toContain('ringing');
            expect((service as any).instructions).not.toContain('ringing');
        });

        it('prompt generates a response and records the user turn', async () => {
            const { service } = setup(registry);
            await service.handleEvent({ type: 'prompt', text: 'hello' });
            expect(streamMock).toHaveBeenCalledTimes(1);
            expect((service as any).messages[0]).toEqual({ role: 'user', content: 'hello' });
        });

        it('interrupt sets the flag', async () => {
            const { service } = setup(registry);
            await service.handleEvent({ type: 'interrupt' });
            expect((service as any).isInterrupted).toBe(true);
        });

        it('dtmf is ignored', async () => {
            const { service } = setup(registry);
            await service.handleEvent({ type: 'dtmf', digit: '5' });
            expect((service as any).messages).toEqual([]);
            expect((service as any).instructions).toBeNull();
        });

        it('loads the default context once, on first use', async () => {
            const { service, contexts } = setup(registry);
            await service.handleEvent({ type: 'prompt', text: 'a' });
            await service.handleEvent({ type: 'prompt', text: 'b' });
            expect(contexts.getDefault).toHaveBeenCalledTimes(1);
        });

        it('context swaps the prompt and clears the history', async () => {
            const { service } = setup(registry, ServerConfig.forTesting(), { support: 'Support prompt' });
            await service.handleEvent({ type: 'prompt', text: 'hi' });
            await service.handleEvent({ type: 'context', key: 'support' });
            expect((service as any).instructions).toBe('Support prompt');
            expect((service as any).messages).toEqual([]);
        });

        it('context with an unknown key rejects with ContextNotFoundError', async () => {
            const { service } = setup(registry);
            await expect(service.handleEvent({ type: 'context', key: 'nope' })).rejects.toBeInstanceOf(
                ContextNotFoundError
            );
        });

        it('supplies no silence reminder (configured wording is spoken)', () => {
            const { service } = setup(registry);
            expect((service as any).silenceReminder).toBeUndefined();
        });
    });

    describe('tool context', () => {
        it('exposes the callSid from setup as sessionId', async () => {
            const { service } = setup(registry);
            await service.handleEvent({ type: 'setup', setup: { callSid: 'CA42' }, parameters: { requestData: {} } });
            expect((service as any).toolContext.sessionId).toBe('CA42');
        });

        it('falls back to a UUID when there is no setup', () => {
            const { service } = setup(registry);
            const id = (service as any).toolContext.sessionId;
            expect(id).toMatch(/^[0-9a-f-]{36}$/);
            expect((service as any).toolContext.sessionId).toBe(id);
        });

        it('changeContext swaps the prompt and keeps the handoff summary', async () => {
            const { service } = setup(registry);
            await (service as any).toolContext.changeContext('New prompt', 'caller wants billing');
            expect((service as any).instructions).toBe('New prompt');
            expect((service as any).callNotes).toBe('Context handoff summary: caller wants billing');
        });
    });

    describe('request shape', () => {
        it('puts the system prompt in a cached block and caps tokens from config', async () => {
            const { service } = setup(registry, ServerConfig.forTesting({ anthropicMaxTokens: 512 }));
            await service.generateResponse('user', 'hi');
            const params = streamMock.mock.calls[0][0];
            expect(params.model).toBe('claude-sonnet-5-5');
            expect(params.max_tokens).toBe(512);
            expect(params.system).toEqual([
                { type: 'text', text: system(), cache_control: { type: 'ephemeral' } },
            ]);
            expect(params.system).toHaveLength(1);
            expect(params.output_config).toEqual({ effort: 'low' });
            expect(params).not.toHaveProperty('temperature');
        });

        it('sends tools as {name, description, input_schema}', async () => {
            registry.register(
                defineTool<any, any>({
                    name: 'lookup',
                    description: 'looks things up',
                    parameters: { type: 'object', properties: { q: { type: 'string' } }, required: ['q'] },
                    handler: () => ({ success: true, message: 'ok' }),
                }) as any
            );
            const { service } = setup(registry);
            await service.generateResponse('user', 'hi');
            expect(streamMock.mock.calls[0][0].tools).toEqual([
                {
                    name: 'lookup',
                    description: 'looks things up',
                    input_schema: { type: 'object', properties: { q: { type: 'string' } }, required: ['q'] },
                },
            ]);
        });

        it('omits tools when the registry is empty', async () => {
            const { service } = setup(registry);
            await service.generateResponse('user', 'hi');
            expect(streamMock.mock.calls[0][0]).not.toHaveProperty('tools');
        });

        it('turns a system-role prompt into a prefixed user message', async () => {
            const { service } = setup(registry);
            await service.generateResponse('system', 'note');
            expect((service as any).messages[0]).toEqual({ role: 'user', content: 'System: note' });
        });
    });

    describe('system blocks and prompt caching', () => {
        const blocks = (call: number) => streamMock.mock.calls[call][0].system as any[];

        it('sends an identical cached first block for two calls; call details go in an uncached second', async () => {
            const a = setup(registry).service;
            const b = setup(registry).service;
            await a.handleEvent({ type: 'setup', setup: { callSid: 'CA1' }, parameters: { n: 1 } });
            await b.handleEvent({ type: 'setup', setup: { callSid: 'CA2' }, parameters: { n: 2 } });
            await a.generateResponse('user', 'hi');
            await b.generateResponse('user', 'hi');

            expect(blocks(0)[0]).toEqual({
                type: 'text',
                text: 'Test context for conversation',
                cache_control: { type: 'ephemeral' },
            });
            expect(blocks(1)[0]).toEqual(blocks(0)[0]);
            expect(blocks(0)).toHaveLength(2);
            expect(blocks(0)[1]).not.toHaveProperty('cache_control');
            expect(blocks(0)[1].text).toContain('CA1');
            expect(blocks(1)[1].text).toContain('CA2');
        });

        it('sends one block when nothing per-call was added', async () => {
            const { service } = setup(registry);
            await service.generateResponse('user', 'hi');
            expect(blocks(0)).toHaveLength(1);
        });

        it('puts status events and handoff summaries in the second block', async () => {
            const { service } = setup(registry);
            await service.handleEvent({ type: 'status', status: { callStatus: 'ringing' } });
            await (service as any).toolContext.changeContext('New prompt', 'caller wants billing');
            await service.generateResponse('user', 'hi');
            expect(blocks(0)[0].text).toBe('New prompt');
            expect(blocks(0)[1].text).toBe('Context handoff summary: caller wants billing');
            expect(blocks(0)[1]).not.toHaveProperty('cache_control');
        });

        it('joins several per-call additions with a blank line', async () => {
            const { service } = setup(registry);
            await service.handleEvent({ type: 'status', status: { callStatus: 'ringing' } });
            await service.handleEvent({ type: 'status', status: { callStatus: 'answered' } });
            await service.generateResponse('user', 'hi');
            expect(blocks(0)[1].text).toBe('{"callStatus":"ringing"}\n\n{"callStatus":"answered"}');
        });

        it('updateContext clears the per-call block', async () => {
            const { service } = setup(registry, ServerConfig.forTesting(), { support: 'Support prompt' });
            await service.handleEvent({ type: 'status', status: { callStatus: 'ringing' } });
            await service.handleEvent({ type: 'context', key: 'support' });
            await service.generateResponse('user', 'hi');
            expect(blocks(0)).toHaveLength(1);
            expect(blocks(0)[0].text).toBe('Support prompt');
        });
    });
});
