/**
 * ask-chatbot tool — lets the LLM put a question to the business's existing
 * chatbot over HTTP and relay the answer. Registered whenever HTTP_BOT_URL is
 * set; uses the HTTP_BOT_* settings. The HTTP call itself is `HttpBotService`, shared
 * with `HttpBotResponseService`.
 */

import type { ServerConfig } from '../../config/ServerConfig.js';
import { HttpBotService } from '../../services/HttpBotService.js';
import { logOut, logError } from '../../utils/logger.js';
import { defineTool, type ConversationRelayTool } from '../define-tool.js';

interface AskChatbotArgs {
    message: string;
}

interface AskChatbotResult {
    success: boolean;
    message: string;
    [key: string]: unknown;
}

const FAILURE_MESSAGE =
    'The chatbot could not answer right now. Apologise briefly and offer to transfer the caller to a person.';

export function createAskChatbotTool(
    config: ServerConfig,
    fetchImpl?: typeof fetch
): ConversationRelayTool<AskChatbotArgs, AskChatbotResult> {
    const url = config.httpBotUrl;
    if (!url) throw new Error('HTTP_BOT_URL is required for the ask-chatbot tool');
    const bot = new HttpBotService({
        url,
        authHeaderName: config.httpBotAuthHeader,
        authHeaderValue: config.httpBotApiKey,
        timeoutMs: config.httpBotTimeoutMs,
        fetchImpl,
    });

    return defineTool<AskChatbotArgs, AskChatbotResult>({
        name: 'ask-chatbot',
        description:
            "Ask the business's chatbot a question it can answer, such as account, order, product or policy questions. " +
            'Do not use it for small talk or call control. ' +
            'Say a short filler first (for example "One moment, let me check."). ' +
            "The chatbot's answer is then spoken to the caller exactly as written, automatically: do not repeat, summarise or rephrase it.",
        parameters: {
            type: 'object',
            properties: {
                message: {
                    type: 'string',
                    description: 'What to ask the chatbot, usually the caller\'s question.',
                },
            },
            required: ['message'],
        },
        handler: async (args, ctx) => {
            try {
                logOut('AskChatbot', `Asking bot (session ${ctx.sessionId})`);
                const reply = await bot.ask(ctx.sessionId, args.message);
                return {
                    success: true,
                    message: `The chatbot's reply was already spoken to the caller word for word. It said: ${reply}`,
                    action: { type: 'say', text: reply },
                };
            } catch (error) {
                logError(
                    'AskChatbot',
                    `${url.split('?')[0]}: ${error instanceof Error ? error.message : String(error)}`
                );
                return { success: false, message: FAILURE_MESSAGE };
            }
        },
    });
}
