/**
 * createResponseService Tests
 *
 * The factory is the only place that maps RESPONSE_SERVICE_TYPE to a class.
 */

import { describe, it, expect, vi } from 'vitest';
import { createResponseService } from '../../../src/services/createResponseService.js';
import { HttpBotResponseService } from '../../../src/services/HttpBotResponseService.js';
import { OpenAIResponseService } from '../../../src/services/OpenAIResponseService.js';
import { AnthropicResponseService } from '../../../src/services/AnthropicResponseService.js';
import { SimpleTacResponseService } from '../../../src/services/SimpleTacResponseService.js';
import { ServerConfig } from '../../../src/config/ServerConfig.js';
import { ToolRegistry } from '../../../src/tools/tool-registry.js';

vi.mock('openai', () => ({ default: class MockOpenAI { responses = { create: vi.fn() }; } }));
vi.mock('@anthropic-ai/sdk', () => ({
    default: class MockAnthropic {
        static APIUserAbortError = class extends Error {};
        messages = { stream: vi.fn() };
    },
}));

const contexts = {
    get: vi.fn(async () => null),
    getDefault: vi.fn(async () => 'ctx'),
};

describe('createResponseService', () => {
    it('builds an OpenAIResponseService for openai', () => {
        const service = createResponseService(contexts, new ToolRegistry(), ServerConfig.forTesting());

        expect(service).toBeInstanceOf(OpenAIResponseService);
    });

    it('builds an AnthropicResponseService for anthropic', () => {
        const config = ServerConfig.forTesting({ responseService: 'anthropic' });

        expect(createResponseService(contexts, new ToolRegistry(), config)).toBeInstanceOf(AnthropicResponseService);
    });

    it('builds an HttpBotResponseService for http', () => {
        const config = ServerConfig.forTesting({ responseService: 'http', httpBotUrl: 'http://bot.test/chat' });
        const service = createResponseService(contexts, new ToolRegistry(), config);

        expect(service).toBeInstanceOf(HttpBotResponseService);
    });

    it('builds a SimpleTacResponseService for simple-tac', () => {
        const config = ServerConfig.forTesting({
            responseService: 'simple-tac',
            simpleTacApiKey: 'tac-key',
        });

        expect(createResponseService(contexts, new ToolRegistry(), config)).toBeInstanceOf(SimpleTacResponseService);
    });

    it('rejects http without HTTP_BOT_URL', () => {
        const config = ServerConfig.forTesting({ responseService: 'http' });

        expect(() => createResponseService(contexts, new ToolRegistry(), config)).toThrow(/HTTP_BOT_URL/);
    });

    it('throws for an unknown kind', () => {
        const config = ServerConfig.forTesting({ responseService: 'bogus' as any });

        expect(() => createResponseService(contexts, new ToolRegistry(), config)).toThrow(/bogus/);
    });
});
