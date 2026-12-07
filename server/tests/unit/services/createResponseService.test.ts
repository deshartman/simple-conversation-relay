/**
 * createResponseService Tests
 *
 * The factory is the only place that maps RESPONSE_SERVICE to a class.
 */

import { describe, it, expect, vi } from 'vitest';
import { createResponseService } from '../../../src/services/createResponseService.js';
import { HttpBotResponseService } from '../../../src/services/HttpBotResponseService.js';
import { OpenAIResponseService } from '../../../src/services/OpenAIResponseService.js';
import { ServerConfig } from '../../../src/config/ServerConfig.js';
import { ToolRegistry } from '../../../src/tools/tool-registry.js';

vi.mock('openai', () => {
    class MockOpenAI {
        responses = { create: vi.fn() };
    }
    return { default: MockOpenAI };
});

const contexts = {
    get: vi.fn(async () => null),
    getDefault: vi.fn(async () => 'ctx'),
};

describe('createResponseService', () => {
    it('builds an OpenAIResponseService for openai', () => {
        const service = createResponseService(contexts, new ToolRegistry(), ServerConfig.forTesting());

        expect(service).toBeInstanceOf(OpenAIResponseService);
    });

    it('builds an HttpBotResponseService for http', () => {
        const config = ServerConfig.forTesting({ responseService: 'http', httpBotUrl: 'http://bot.test/chat' });
        const service = createResponseService(contexts, new ToolRegistry(), config);

        expect(service).toBeInstanceOf(HttpBotResponseService);
    });

    it('rejects http without HTTP_BOT_URL', () => {
        const config = ServerConfig.forTesting({ responseService: 'http' });

        expect(() => createResponseService(contexts, new ToolRegistry(), config)).toThrow(/HTTP_BOT_URL/);
    });

    it("reports 'anthropic' as unavailable in this build", () => {
        const config = ServerConfig.forTesting({ responseService: 'anthropic' });

        expect(() => createResponseService(contexts, new ToolRegistry(), config)).toThrow(/not available/);
    });

    it('throws for an unknown kind', () => {
        const config = ServerConfig.forTesting({ responseService: 'bogus' as any });

        expect(() => createResponseService(contexts, new ToolRegistry(), config)).toThrow(/bogus/);
    });
});
