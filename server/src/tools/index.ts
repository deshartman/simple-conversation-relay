/**
 * buildDefaultRegistry — called once at server startup to produce the
 * ToolRegistry that every OpenAIResponseService will share. Registers
 * the tools defined under `server/src/tools/`, with Phase 1 IoC factory
 * invocation for the two tools that require dependencies (`send-sms`,
 * `change-context`). `change-context` and `ask-chatbot` are conditional.
 */

import type { ServerConfig } from '../config/ServerConfig.js';
import type { ContextSource } from '../services/ContextStore.js';
import { ToolRegistry } from './tool-registry.js';
import { endCallTool } from './cr/end-call.js';
import { liveAgentHandoffTool } from './cr/live-agent-handoff.js';
import { sendDtmfTool } from './cr/send-dtmf.js';
import { playMediaTool } from './cr/play-media.js';
import { switchLanguageTool } from './cr/switch-language.js';
import { setListenModeTool } from './cr/set-listen-mode.js';
import { setSilenceDetectionTool } from './cr/set-silence-detection.js';
import { createSendSMSTool } from './llm/send-sms.js';
import { createChangeContextTool } from './llm/change-context.js';
import { createAskChatbotTool } from './llm/ask-chatbot.js';

export function buildDefaultRegistry(
    config: ServerConfig,
    contexts: ContextSource
): ToolRegistry {
    const registry = new ToolRegistry()
        .register(endCallTool)
        .register(liveAgentHandoffTool)
        .register(sendDtmfTool)
        .register(playMediaTool)
        .register(switchLanguageTool)
        .register(setListenModeTool)
        .register(setSilenceDetectionTool)
        .register(createSendSMSTool(config));

    // Offered only when there is a context besides the default to switch to.
    if ((contexts.listKeys?.().length ?? 0) > 1) {
        registry.register(createChangeContextTool(contexts));
    }

    // Offered whenever there is a bot to ask; the prompt decides when to use it.
    if (config.httpBotUrl) registry.register(createAskChatbotTool(config));
    return registry;
}

export { ToolRegistry } from './tool-registry.js';
export { defineTool } from './define-tool.js';
export type {
    ConversationRelayTool,
    ToolParameters,
    ToolResult,
    ToolHandler,
    ToolContext,
} from './define-tool.js';
