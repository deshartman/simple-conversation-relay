/**
 * callBot — one HTTP round trip to the chatbot: build the request, send it
 * with auth and a timeout, check status and size, parse the reply. Shared by
 * `HttpBotResponseService` (RESPONSE_SERVICE_TYPE=http) and the `ask-chatbot` tool.
 * The wire format itself stays in `botContract.ts`.
 */

import { buildRequest, parseReply } from './botContract.js';

/** Bot replies are spoken, so anything larger than this is not a reply. */
const MAX_BODY_BYTES = 64 * 1024;

export interface CallBotOptions {
    url: string;
    authHeaderName?: string;      // default 'Authorization'
    authHeaderValue?: string;     // e.g. 'Bearer abc'
    timeoutMs: number;
    fetchImpl?: typeof fetch;     // test seam; defaults to global fetch
}

/**
 * Returns the bot's reply text. Throws on timeout, non-2xx, oversize or
 * unusable body. Aborting `signal` rejects with the abort error.
 */
export async function callBot(
    options: CallBotOptions,
    sessionId: string,
    text: string,
    signal?: AbortSignal
): Promise<string> {
    const controller = new AbortController();
    const onAbort = () => controller.abort();
    if (signal?.aborted) controller.abort();
    signal?.addEventListener('abort', onAbort, { once: true });

    let timedOut = false;
    const timer = setTimeout(() => {
        timedOut = true;
        controller.abort();
    }, options.timeoutMs);

    try {
        const { body, headers } = buildRequest(sessionId, text);
        if (options.authHeaderValue) {
            headers[options.authHeaderName || 'Authorization'] = options.authHeaderValue;
        }

        const res = await (options.fetchImpl ?? fetch)(options.url, {
            method: 'POST',
            headers,
            body,
            signal: controller.signal,
        });
        if (!res.ok) throw new Error(`Bot returned HTTP ${res.status}`);

        const raw = await res.text();
        if (raw.length > MAX_BODY_BYTES) throw new Error('Bot reply too large');
        return parseReply(raw, res.headers.get('content-type'));
    } catch (err) {
        if (timedOut) throw new Error(`Bot did not reply within ${options.timeoutMs}ms`);
        throw err;
    } finally {
        clearTimeout(timer);
        signal?.removeEventListener('abort', onAbort);
    }
}
