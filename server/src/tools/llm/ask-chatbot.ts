/**
 * ask-chatbot tool — lets the LLM put a question to the business's existing
 * chatbot over HTTP and relay the answer. Registered whenever HTTP_BOT_URL is
 * set; uses the HTTP_BOT_* settings. The HTTP call itself is `callBot`, shared
 * with `HttpBotResponseService`.
 */

import type { ServerConfig } from '../../config/ServerConfig.js';
import { callBot } from '../../services/httpBot/callBot.js';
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

    return defineTool<AskChatbotArgs, AskChatbotResult>({
        name: 'ask-chatbot',
        description:
            "Ask the business's chatbot a question it can answer, such as account, order, product or policy questions. " +
            'Do not use it for small talk or call control. ' +
            'Say a short filler first (for example "One moment, let me check."). ' +
            "Relay the chatbot's reply faithfully: keep every number, name, date and amount, rephrasing only so it sounds natural when spoken.",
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
                const reply = await callBot(
                    {
                        url,
                        authHeaderName: config.httpBotAuthHeader,
                        authHeaderValue: config.httpBotApiKey,
                        timeoutMs: config.httpBotTimeoutMs,
                        fetchImpl,
                    },
                    ctx.sessionId,
                    args.message
                );
                return { success: true, message: reply };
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
