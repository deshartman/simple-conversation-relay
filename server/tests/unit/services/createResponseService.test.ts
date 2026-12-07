import { describe, it, expect, vi } from 'vitest';
import { createResponseService } from '../../../src/services/createResponseService.js';
import { OpenAIResponseService } from '../../../src/services/OpenAIResponseService.js';
import { AnthropicResponseService } from '../../../src/services/AnthropicResponseService.js';
import { ServerConfig } from '../../../src/config/ServerConfig.js';
import { ToolRegistry } from '../../../src/tools/tool-registry.js';

vi.mock('openai', () => ({ default: class MockOpenAI { responses = { create: vi.fn() }; } }));
vi.mock('@anthropic-ai/sdk', () => ({
    default: class MockAnthropic {
        static APIUserAbortError = class extends Error {};
        messages = { stream: vi.fn() };
    },
}));

const contexts = { get: async () => null, getDefault: async () => 'ctx' };
const create = (responseService: ServerConfig['responseService']) =>
    createResponseService(contexts, new ToolRegistry(), ServerConfig.forTesting({ responseService }));

describe('createResponseService', () => {
    it('returns the OpenAI service for openai', () => {
        expect(create('openai')).toBeInstanceOf(OpenAIResponseService);
    });

    it('returns the Anthropic service for anthropic', () => {
        expect(create('anthropic')).toBeInstanceOf(AnthropicResponseService);
    });

    it('throws for http until it ships in this build', () => {
        expect(() => create('http')).toThrow("RESPONSE_SERVICE 'http' is not available in this build");
    });

    it('rejects an unknown kind', () => {
        expect(() => create('bogus' as any)).toThrow("Unknown RESPONSE_SERVICE 'bogus'");
    });
});
