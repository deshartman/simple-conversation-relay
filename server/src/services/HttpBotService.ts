/**
 * HttpBotService — talks to an existing chatbot over HTTP. Used by
 * `HttpBotResponseService` (RESPONSE_SERVICE_TYPE=http) and by the
 * `ask-chatbot` tool, so both share one request, timeout and auth path.
 *
 * Default wire format (adapt `buildRequest` / `parseReply` below for a
 * different bot; nothing else knows a field name or body shape):
 *   request  POST { "sessionId": "<callSid>", "text": "<what the caller said>" }
 *   response 200  { "text": "<what to say>" }   (or a text/plain body)
 */

import { logError } from '../utils/logger.js';

/** Bot replies are spoken, so anything larger than this is not a reply. */
const MAX_BODY_BYTES = 64 * 1024;

export interface HttpBotServiceOptions {
    url: string;
    authHeaderName?: string;      // default 'Authorization'
    authHeaderValue?: string;     // e.g. 'Bearer abc'
    timeoutMs: number;
    fetchImpl?: typeof fetch;     // test seam; defaults to global fetch
}

// --- Wire format -----------------------------------------------------------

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
        logError('HttpBotService', "Bot reply has no string 'text' field; speaking nothing");
        return '';
    }

    if (type.includes('text/plain') && body.length > 0) {
        return body;
    }

    throw new Error(`Unusable bot reply (content-type '${contentType ?? ''}')`);
}

/**
 * Reads the body as text but stops, and cancels the stream, once it passes
 * MAX_BODY_BYTES, so an oversized reply is never fully buffered. Counts bytes,
 * not UTF-16 code units.
 */
async function readBoundedText(res: Response): Promise<string> {
    const declared = Number(res.headers.get('content-length'));
    if (declared > MAX_BODY_BYTES) {
        await res.body?.cancel();
        throw new Error('Bot reply too large');
    }
    if (!res.body) return '';

    const reader = res.body.getReader();
    const chunks: Uint8Array[] = [];
    let total = 0;
    for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        total += value.byteLength;
        if (total > MAX_BODY_BYTES) {
            await reader.cancel();
            throw new Error('Bot reply too large');
        }
        chunks.push(value);
    }
    return Buffer.concat(chunks).toString('utf8');
}

// --- Transport -------------------------------------------------------------

export class HttpBotService {
    constructor(private readonly options: HttpBotServiceOptions) {}

    /**
     * One round trip: returns the bot's reply text. Throws on timeout, non-2xx,
     * oversize or unusable body. Aborting `signal` rejects with the abort error.
     */
    async ask(sessionId: string, text: string, signal?: AbortSignal): Promise<string> {
        const controller = new AbortController();
        const onAbort = () => controller.abort();
        if (signal?.aborted) controller.abort();
        signal?.addEventListener('abort', onAbort, { once: true });

        let timedOut = false;
        const timer = setTimeout(() => {
            timedOut = true;
            controller.abort();
        }, this.options.timeoutMs);

        try {
            const { body, headers } = buildRequest(sessionId, text);
            if (this.options.authHeaderValue) {
                headers[this.options.authHeaderName || 'Authorization'] = this.options.authHeaderValue;
            }

            const res = await (this.options.fetchImpl ?? fetch)(this.options.url, {
                method: 'POST',
                headers,
                body,
                signal: controller.signal,
            });
            if (!res.ok) throw new Error(`Bot returned HTTP ${res.status}`);

            const raw = await readBoundedText(res);
            return parseReply(raw, res.headers.get('content-type'));
        } catch (err) {
            if (timedOut) throw new Error(`Bot did not reply within ${this.options.timeoutMs}ms`);
            throw err;
        } finally {
            clearTimeout(timer);
            signal?.removeEventListener('abort', onAbort);
        }
    }
}
