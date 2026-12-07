/**
 * The HTTP bot's wire format. Everything that knows a field name or a body
 * shape lives here, so adapting to the real bot is a one-file edit.
 *
 * Default contract:
 *   request  POST { "sessionId": "<callSid>", "text": "<what the caller said>" }
 *   response 200  { "text": "<what to say>" }   (or a text/plain body)
 */

import { logError } from '../../utils/logger.js';

export function buildRequest(
    sessionId: string,
    text: string
): { body: string; headers: Record<string, string> } {
    return {
        body: JSON.stringify({ sessionId, text }),
        headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
    };
}

/** Returns the text to speak; throws on an unusable body. */
export function parseReply(body: string, contentType: string | null): string {
    const type = (contentType ?? '').toLowerCase();

    if (type.includes('application/json')) {
        const parsed = JSON.parse(body);
        if (parsed !== null && typeof parsed === 'object' && typeof parsed.text === 'string') {
            return parsed.text;
        }
        logError('BotContract', "Bot reply has no string 'text' field; speaking nothing");
        return '';
    }

    if (type.includes('text/plain') && body.length > 0) {
        return body;
    }

    throw new Error(`Unusable bot reply (content-type '${contentType ?? ''}')`);
}
