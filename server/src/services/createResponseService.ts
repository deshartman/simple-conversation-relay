import type { ResponseService } from '../interfaces/ResponseService.js';
import type { ServerConfig } from '../config/ServerConfig.js';
import type { ContextSource } from './ContextStore.js';
import type { ToolRegistry } from '../tools/tool-registry.js';
import { OpenAIResponseService } from './OpenAIResponseService.js';
import { HttpBotResponseService, type HttpBotOptions } from './HttpBotResponseService.js';

export function createResponseService(
    contextStore: ContextSource,
    toolRegistry: ToolRegistry,
    serverConfig: ServerConfig
): ResponseService {
    switch (serverConfig.responseService) {
        case 'openai':
            return new OpenAIResponseService(contextStore, toolRegistry, serverConfig);
        case 'http':
            return new HttpBotResponseService(httpBotOptions(serverConfig));
        case 'anthropic':
            throw new Error("RESPONSE_SERVICE 'anthropic' is not available in this build");
        default: {
            const unreachable: never = serverConfig.responseService;
            throw new Error(`Unknown RESPONSE_SERVICE '${unreachable}'`);
        }
    }
}

function httpBotOptions(serverConfig: ServerConfig): HttpBotOptions {
    if (!serverConfig.httpBotUrl) {
        throw new Error('HTTP_BOT_URL is required when RESPONSE_SERVICE=http');
    }
    return {
        url: serverConfig.httpBotUrl,
        authHeaderName: serverConfig.httpBotAuthHeader,
        authHeaderValue: serverConfig.httpBotApiKey,
        timeoutMs: serverConfig.httpBotTimeoutMs,
        errorMessage: serverConfig.httpBotErrorMessage,
    };
}
