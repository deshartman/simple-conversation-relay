import type { ResponseService } from '../interfaces/ResponseService.js';
import type { ServerConfig } from '../config/ServerConfig.js';
import type { ToolRegistry } from '../tools/tool-registry.js';
import type { ContextSource } from './ContextStore.js';
import { OpenAIResponseService } from './OpenAIResponseService.js';
import { AnthropicResponseService } from './AnthropicResponseService.js';
import { SimpleTacResponseService } from './SimpleTacResponseService.js';
import { HttpBotResponseService, type HttpBotOptions } from './HttpBotResponseService.js';

export function createResponseService(
    contextStore: ContextSource,
    toolRegistry: ToolRegistry,
    serverConfig: ServerConfig
): ResponseService {
    switch (serverConfig.responseService) {
        case 'openai':
            return new OpenAIResponseService(contextStore, toolRegistry, serverConfig);
        case 'anthropic':
            return new AnthropicResponseService(contextStore, toolRegistry, serverConfig);
        case 'http':
            return new HttpBotResponseService(httpBotOptions(serverConfig));
        case 'simple-tac':
            return new SimpleTacResponseService({
                baseUrl: serverConfig.simpleTacUrl,
                apiKey: serverConfig.simpleTacApiKey!,
            });
        default: {
            const unreachable: never = serverConfig.responseService;
            throw new Error(`Unknown RESPONSE_SERVICE_TYPE '${unreachable}'`);
        }
    }
}

function httpBotOptions(serverConfig: ServerConfig): HttpBotOptions {
    if (!serverConfig.httpBotUrl) {
        throw new Error('HTTP_BOT_URL is required when RESPONSE_SERVICE_TYPE=http');
    }
    return {
        url: serverConfig.httpBotUrl,
        authHeaderName: serverConfig.httpBotAuthHeader,
        authHeaderValue: serverConfig.httpBotApiKey,
        timeoutMs: serverConfig.httpBotTimeoutMs,
        errorMessage: serverConfig.httpBotErrorMessage,
    };
}
