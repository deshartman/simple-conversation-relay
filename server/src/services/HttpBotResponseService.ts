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
import { HttpBotService, type HttpBotServiceOptions } from './HttpBotService.js';
import { logOut, logError } from '../utils/logger.js';

export interface HttpBotOptions extends HttpBotServiceOptions {
    errorMessage: string;
}

export class HttpBotResponseService implements ResponseService {
    private handler?: ResponseHandler;
    /** callSid once `setup` arrives; /conversation has no setup, so start with a unique id. */
    private sessionId: string = crypto.randomUUID();
    private generation = 0;
    private inFlight?: AbortController;
    private inFlightText?: string;
    /** Text of a retracted request the bot already received; the merged prompt that follows starts with it. */
    private retractedText?: string;

    private readonly bot: HttpBotService;

    constructor(private readonly options: HttpBotOptions) {
        this.bot = new HttpBotService(options);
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
                this.retractedText = undefined;
                this.cancel();
                break;
            case 'retract':
                // The bot already has the earlier piece; we only drop its late reply.
                // The merged prompt that follows is sent as a new message.
                logOut('HttpBot', 'Retracted: dropping the pending reply');
                if (this.inFlight) this.retractedText = this.inFlightText;
                this.cancel();
                break;
            default:
                logOut('HttpBot', `Ignoring '${event.type}' event`);
        }
    }

    cleanup(): void {
        this.retractedText = undefined;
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
        this.inFlightText = text;

        // The bot already has the retracted piece: send it only what was added,
        // or the full text when it doesn't extend that piece or adds nothing.
        let outgoing = text;
        const retracted = this.retractedText;
        this.retractedText = undefined;
        if (retracted && text.startsWith(retracted)) outgoing = text.slice(retracted.length).trim() || text;

        try {
            const reply = await this.bot.ask(this.sessionId, outgoing, controller.signal);

            if (generation !== this.generation) return;
            this.handler?.content({ type: 'text', token: reply, last: true });
        } catch (err) {
            // Interrupted, superseded or cleaned up: nothing to say.
            if (generation !== this.generation) return;

            const error = err instanceof Error ? err : new Error(String(err));
            logError('HttpBot', `${this.logUrl()}: ${error.message}`);
            this.handler?.content({ type: 'text', token: this.options.errorMessage, last: true });
            this.handler?.error(error);
        } finally {
            if (this.inFlight === controller) this.inFlight = undefined;
        }
    }

    /** The bot URL without its query string (it may carry a secret). */
    private logUrl(): string {
        return this.options.url.split('?')[0];
    }
}
