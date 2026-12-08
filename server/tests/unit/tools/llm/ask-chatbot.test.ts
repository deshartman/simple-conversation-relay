/**
 * ask-chatbot Tool Tests
 *
 * The bot is mocked at the fetch seam; the tool must never throw.
 */

import { describe, it, expect, vi } from 'vitest';
import { createAskChatbotTool } from '../../../../src/tools/llm/ask-chatbot.js';
import { ServerConfig } from '../../../../src/config/ServerConfig.js';
import { buildDefaultRegistry } from '../../../../src/tools/index.js';

const contexts = { get: async () => null, getDefault: async () => 'ctx' };
const ctx = { sessionId: 'CA123', changeContext: vi.fn() };
const config = (over: Partial<ServerConfig> = {}) =>
    ServerConfig.forTesting({ httpBotUrl: 'http://bot.test/chat', ...over });

const jsonReply = (body: unknown, status = 200) =>
    new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

describe('ask-chatbot Tool', () => {
    it('has the expected name and requires message', () => {
        const tool = createAskChatbotTool(config());

        expect(tool.name).toBe('ask-chatbot');
        expect(tool.parameters.required).toEqual(['message']);
    });

    it('refuses to be built without HTTP_BOT_URL', () => {
        expect(() => createAskChatbotTool(config({ httpBotUrl: undefined }))).toThrow(/HTTP_BOT_URL/);
    });

    it('returns the reply as a say action, spoken verbatim by the transport', async () => {
        const fetchMock = vi.fn(async () => jsonReply({ text: 'Your balance is $42.10' }));
        const tool = createAskChatbotTool(config(), fetchMock as any);

        const result = await tool.handler({ message: 'balance?' }, ctx);

        expect(result.success).toBe(true);
        expect(result.action).toEqual({ type: 'say', text: 'Your balance is $42.10' });
        expect(result.message).toContain('already spoken');
        expect(result.message).toContain('Your balance is $42.10');
    });

    it('sends the sessionId and message to the bot', async () => {
        const fetchMock = vi.fn(async () => jsonReply({ text: 'ok' }));
        await createAskChatbotTool(config(), fetchMock as any).handler({ message: 'hi there' }, ctx);

        const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
        expect(url).toBe('http://bot.test/chat');
        expect(init.method).toBe('POST');
        expect(JSON.parse(init.body as string)).toEqual({ sessionId: 'CA123', text: 'hi there' });
    });

    it('sends the configured auth header', async () => {
        const fetchMock = vi.fn(async () => jsonReply({ text: 'ok' }));
        const cfg = config({ httpBotAuthHeader: 'X-Api-Key', httpBotApiKey: 'secret' });
        await createAskChatbotTool(cfg, fetchMock as any).handler({ message: 'hi' }, ctx);

        const init = (fetchMock.mock.calls[0] as unknown as [string, RequestInit])[1];
        expect((init.headers as Record<string, string>)['X-Api-Key']).toBe('secret');
    });

    const FAILURE = {
        success: false,
        message:
            'The chatbot could not answer right now. Apologise briefly and offer to transfer the caller to a person.',
    };

    it('returns the failure message on a non-2xx reply', async () => {
        const fetchMock = vi.fn(async () => jsonReply({ error: 'boom' }, 500));
        const result = await createAskChatbotTool(config(), fetchMock as any).handler({ message: 'hi' }, ctx);

        expect(result).toEqual(FAILURE);
    });

    it('returns the failure message on an unusable body', async () => {
        const fetchMock = vi.fn(async () => new Response('<html>', { headers: { 'content-type': 'text/html' } }));
        const result = await createAskChatbotTool(config(), fetchMock as any).handler({ message: 'hi' }, ctx);

        expect(result).toEqual(FAILURE);
    });

    it('returns the failure message on a timeout', async () => {
        const fetchMock = vi.fn(
            (_url: string, init: RequestInit) =>
                new Promise<Response>((_, reject) =>
                    init.signal!.addEventListener('abort', () => reject(new Error('aborted')))
                )
        );
        const result = await createAskChatbotTool(config({ httpBotTimeoutMs: 20 }), fetchMock as any).handler(
            { message: 'hi' },
            ctx
        );

        expect(result).toEqual(FAILURE);
    });

    it('never throws, even when fetch rejects', async () => {
        const fetchMock = vi.fn(async () => {
            throw new Error('network down');
        });
        const tool = createAskChatbotTool(config(), fetchMock as any);

        await expect(tool.handler({ message: 'hi' }, ctx)).resolves.toEqual(FAILURE);
    });
});

describe('buildDefaultRegistry and ask-chatbot', () => {

    it('omits the tool when HTTP_BOT_URL is unset', () => {
        const registry = buildDefaultRegistry(ServerConfig.forTesting(), contexts);

        expect(registry.get('ask-chatbot')).toBeUndefined();
    });

    it('registers the tool when HTTP_BOT_URL is set', () => {
        const registry = buildDefaultRegistry(config(), contexts);

        expect(registry.get('ask-chatbot')).toBeDefined();
    });
});

describe('buildDefaultRegistry and change-context', () => {
    const source = (keys: string[]) => ({
        get: async () => null,
        getDefault: async () => 'ctx',
        listKeys: () => keys,
    });

    it('omits the tool when only the default context exists', () => {
        const registry = buildDefaultRegistry(ServerConfig.forTesting(), source(['defaultContext']));

        expect(registry.get('change-context')).toBeUndefined();
    });

    it('omits the tool when the source cannot list contexts', () => {
        const registry = buildDefaultRegistry(ServerConfig.forTesting(), contexts);

        expect(registry.get('change-context')).toBeUndefined();
    });

    it('registers the tool when another context exists', () => {
        const registry = buildDefaultRegistry(
            ServerConfig.forTesting(),
            source(['defaultContext', 'sales'])
        );

        expect(registry.get('change-context')).toBeDefined();
    });
});
