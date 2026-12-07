/**
 * HttpBotResponseService — a "no-LLM" ResponseService whose brain is an
 * existing chatbot reachable over HTTP.
 *
 * On each caller utterance it POSTs the text to the bot and speaks the text
 * that comes back as one `content` token. The bot owns its prompt, tools and
 * conversation state (keyed by `sessionId` = callSid), so `ToolRegistry` and
 * `ContextSource` are unused and `toolResult` is never called. The bot cannot
 * end the call or send digits.
 *
 * Failures (timeout, non-2xx, unusable body) speak `errorMessage` and call
 * `handler.error`; they never throw, so the call survives. No retries: a retry
 * doubles dead air. An interrupt aborts the in-flight request and any late
 * reply is dropped.
 */

import type {
    ResponseService,
    ResponseHandler,
    CallEvent,
} from '../interfaces/ResponseService.js';
import { buildRequest, parseReply } from './httpBot/botContract.js';
import { logOut, logError } from '../utils/logger.js';

/** Bot replies are spoken, so anything larger than this is not a reply. */
const MAX_BODY_BYTES = 64 * 1024;

export interface HttpBotOptions {
    url: string;
    authHeaderName?: string;      // default 'Authorization'
    authHeaderValue?: string;     // e.g. 'Bearer abc'
    timeoutMs: number;
    errorMessage: string;
    fetchImpl?: typeof fetch;     // test seam; defaults to global fetch
}

export class HttpBotResponseService implements ResponseService {
    private handler?: ResponseHandler;
    /** callSid once `setup` arrives; /conversation has no setup, so start with a unique id. */
    private sessionId: string = crypto.randomUUID();
    private generation = 0;
    private inFlight?: AbortController;
    private readonly fetchImpl: typeof fetch;

    constructor(private readonly options: HttpBotOptions) {
        this.fetchImpl = options.fetchImpl ?? fetch;
    }

    createResponseHandler(handler: ResponseHandler): void {
        this.handler = handler;
    }

    async handleEvent(event: CallEvent): Promise<void> {
        switch (event.type) {
            case 'setup':
                if (event.setup.callSid) this.sessionId = event.setup.callSid;
                logOut('HttpBot', `Session ${this.sessionId} -> ${this.logUrl()}`);
                break;
            case 'prompt':
                await this.ask(event.text);
                break;
            case 'interrupt':
                logOut('HttpBot', `Interrupted (heard: ${JSON.stringify(event.heard ?? '')})`);
                this.cancel();
                break;
            default:
                logOut('HttpBot', `Ignoring '${event.type}' event`);
        }
    }

    cleanup(): void {
        this.cancel();
    }

    /** Abort the in-flight request and make any late reply stale. */
    private cancel(): void {
        this.generation++;
        this.inFlight?.abort();
        this.inFlight = undefined;
    }

    private async ask(text: string): Promise<void> {
        // A newer prompt supersedes an older one: bump first so the older
        // request's catch sees it is stale.
        this.cancel();
        const generation = this.generation;
        const controller = new AbortController();
        this.inFlight = controller;

        let timedOut = false;
        const timer = setTimeout(() => {
            timedOut = true;
            controller.abort();
        }, this.options.timeoutMs);

        try {
            const { body, headers } = buildRequest(this.sessionId, text);
            if (this.options.authHeaderValue) {
                headers[this.options.authHeaderName || 'Authorization'] = this.options.authHeaderValue;
            }

            const res = await this.fetchImpl(this.options.url, {
                method: 'POST',
                headers,
                body,
                signal: controller.signal,
            });
            if (!res.ok) throw new Error(`Bot returned HTTP ${res.status}`);

            const raw = await res.text();
            if (raw.length > MAX_BODY_BYTES) throw new Error('Bot reply too large');
            const reply = parseReply(raw, res.headers.get('content-type'));

            if (generation !== this.generation) return;
            this.handler?.content({ type: 'text', token: reply, last: true });
        } catch (err) {
            // Interrupted, superseded or cleaned up: nothing to say.
            if (generation !== this.generation) return;

            const error = timedOut
                ? new Error(`Bot did not reply within ${this.options.timeoutMs}ms`)
                : err instanceof Error ? err : new Error(String(err));
            logError('HttpBot', `${this.logUrl()}: ${error.message}`);
            this.handler?.content({ type: 'text', token: this.options.errorMessage, last: true });
            this.handler?.error(error);
        } finally {
            clearTimeout(timer);
            if (this.inFlight === controller) this.inFlight = undefined;
        }
    }

    /** The bot URL without its query string (it may carry a secret). */
    private logUrl(): string {
        return this.options.url.split('?')[0];
    }
}
