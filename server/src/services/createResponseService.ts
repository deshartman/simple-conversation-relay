import type { ResponseService } from '../interfaces/ResponseService.js';
import type { ServerConfig } from '../config/ServerConfig.js';
import type { ContextSource } from './ContextStore.js';
import type { ToolRegistry } from '../tools/tool-registry.js';
import { OpenAIResponseService } from './OpenAIResponseService.js';

export function createResponseService(
    contextStore: ContextSource,
    toolRegistry: ToolRegistry,
    serverConfig: ServerConfig
): ResponseService {
    switch (serverConfig.responseService) {
        case 'openai':
            return new OpenAIResponseService(contextStore, toolRegistry, serverConfig);
        case 'http':
            throw new Error("RESPONSE_SERVICE 'http' is not available in this build");
        case 'anthropic':
            throw new Error("RESPONSE_SERVICE 'anthropic' is not available in this build");
        default: {
            const unreachable: never = serverConfig.responseService;
            throw new Error(`Unknown RESPONSE_SERVICE '${unreachable}'`);
        }
    }
}
