/**
 * ConversationRelaySession — one WebSocket, one session.
 *
 * Replaces v4.11's `ConversationRelayService`. Owns every scrap of per-call
 * state that used to be scattered across the service + server.ts + callback
 * plumbing:
 *
 *   - callSid, from, to, startedAt, customParameters (session identity)
 *   - listenMode + suppressedCount
 *   - SilenceHandler (per-session, not a module-level timer)
 *   - pendingTerminalFrame — deferred `end` frame waiting for farewell flush
 *   - inFlightToolCalls — tool promises still resolving; sendText(last:true)
 *     awaits this set before emitting the terminal text so tools that stash
 *     terminal frames during the same turn get a chance to land first.
 *
 * The session is the SOLE writer to the WebSocket. `send` is injected as a
 * constructor callback so the class doesn't import `ws` directly (keeps it
 * test-friendly and decoupled from the transport).
 *
 * Ported from packages/conversationrelay/src/lib/conversation-relay-session.ts
 * in twilio-innovation/twilio-agent-connect-typescript PR #54.
 */

import { logOut, logError } from '../utils/logger.js';
import { SilenceHandler } from './SilenceHandler.js';
import type { SilenceDetectionConfig } from './SilenceHandler.js';
import type { ResponseService, ResponseHandler, ContentResponse, ToolResultEvent, CallAction, ActionOutcome } from '../interfaces/ResponseService.js';
import type { SessionData, IncomingMessage } from '../interfaces/ConversationRelay.js';
import {
    OutgoingFrameSchema,
    type OutgoingFrame,
} from '../types/crelay.js';

/**
 * Outgoing frame types suppressed when listen-mode is enabled.
 * `sendDigits` and `end` are deliberately excluded — DTMF navigation and
 * call termination must always work.
 */
/**
 * How long a silence reminder waits for service wording before the configured
 * wording is spoken. Enforced here, not trusted to the service: the caller is
 * already waiting, and a hung service must not swallow the reminder.
 */
const SILENCE_WORDING_TIMEOUT_MS = 1500;
/**
 * Longest the silence clock waits for the agent to stop speaking. Twilio's
 * `agentSpeaking` info frames normally say when; this covers calls that don't
 * send them (no `events="speaker-events"`) or an `off` that never arrives.
 */
const SILENCE_ARM_CAP_MS = 20_000;

const LISTEN_MODE_GATED: ReadonlySet<OutgoingFrame['type']> = new Set(['text', 'play', 'language']);

/**
 * `<Parameter>` names the TwiML author uses to tell the session which
 * `<Language>` codes and opening `ttsLanguage` the call was set up with. The
 * setup frame carries neither, so without these the session could only guess
 * from its own config — which drifts when someone else writes the TwiML.
 */
export const CALL_LANGUAGES_PARAM = 'crLanguages';
export const CALL_TTS_LANGUAGE_PARAM = 'crTtsLanguage';

/**
 * The call's declared languages and opening TTS language: from the TwiML's
 * `<Parameter>`s when present, otherwise the transport's own config.
 */
export function resolveCallLanguages(
    customParameters: Record<string, string> | undefined,
    fallback: { languages: string[]; ttsLanguage?: string }
): { languages: string[]; ttsLanguage?: string; source: 'call' | 'config' } {
    const declared = customParameters?.[CALL_LANGUAGES_PARAM]
        ?.split(',')
        .map(code => code.trim())
        .filter(Boolean);
    if (declared?.length) {
        return {
            languages: declared,
            ttsLanguage: customParameters?.[CALL_TTS_LANGUAGE_PARAM] || fallback.ttsLanguage,
            source: 'call',
        };
    }
    return { ...fallback, source: 'config' };
}

export interface ConversationRelaySessionOptions {
    responseService: ResponseService;
    sessionData: SessionData;
    silenceConfig: SilenceDetectionConfig;
    initialListenMode: boolean;
    /** Inject the ws.send wrapper. The session never touches `ws` directly. */
    send: (frame: OutgoingFrame) => void;
    /**
     * Language codes declared as <Language> children in the TwiML, e.g.
     * ['en-AU', 'fr-FR']. Doubles as the allow-list for automatic TTS
     * switching (a detected language with no declared entry is left alone)
     * and for `language` actions (Twilio rejects an undeclared code).
     */
    declaredLanguages?: string[];
    /** ttsLanguage the TwiML opened on, so an already-active code isn't re-sent. */
    initialTtsLanguage?: string;
}

export class ConversationRelaySession {
    private readonly responseService: ResponseService;
    private readonly sessionData: SessionData;
    private readonly send: (frame: OutgoingFrame) => void;
    private readonly silenceHandler: SilenceHandler | null;
    /** Default reminder wording; its length is the number of reminders before ending. */
    private readonly silenceMessages: string[];
    private readonly logPrefix: string;

    /** Silence clock is waiting for the agent to stop speaking before it starts. */
    private silenceArmed = false;
    private agentSpeaking = false;
    private speakerEventsSeen = false;
    private silenceCapTimer: NodeJS.Timeout | undefined;

    /** Detected primary tag (`fr`) -> declared code (`fr-FR`). First declaration wins. */
    private readonly ttsLanguageByTag: Map<string, string>;
    private readonly declaredLanguages: ReadonlySet<string>;
    private activeTtsLanguage: string | null;
    private manualLanguageOverride = false;

    private listenMode: boolean;
    private suppressedCount = 0;
    private accumulatedTokens = '';
    private pendingTerminalFrame: OutgoingFrame | null = null;
    private readonly inFlightToolCalls: Set<Promise<unknown>> = new Set();

    constructor(opts: ConversationRelaySessionOptions) {
        this.responseService = opts.responseService;
        this.sessionData = opts.sessionData;
        this.send = opts.send;
        this.listenMode = opts.initialListenMode;
        this.logPrefix = `Call SID: ${this.sessionData.setupData.callSid ?? 'unknown'}]`;

        this.declaredLanguages = new Set(opts.declaredLanguages ?? []);
        this.ttsLanguageByTag = new Map();
        for (const code of opts.declaredLanguages ?? []) {
            const tag = code.split('-')[0].toLowerCase();
            if (!this.ttsLanguageByTag.has(tag)) this.ttsLanguageByTag.set(tag, code);
        }
        this.activeTtsLanguage = opts.initialTtsLanguage ?? null;

        // Silence policy is the transport's, whatever the back end: remind once
        // per configured message, then end the call. Only the words may come
        // from the ResponseService.
        this.silenceMessages = opts.silenceConfig.messages ?? [];
        this.silenceHandler = opts.silenceConfig.enabled
            ? new SilenceHandler({
                  enabled: true,
                  secondsThreshold: opts.silenceConfig.secondsThreshold,
                  onBreach: count => {
                      this.onSilence(count).catch(err =>
                          logError('Session', `${this.logPrefix} silence handling failed: ${err.message}`)
                      );
                  },
              })
            : null;

        // BUG-2: starting in listen mode must mirror the runtime
        // `setListenMode()` path and disarm silence detection. Otherwise the
        // reminders are swallowed (they are `text` frames, which listen mode
        // gates) while the terminal `end` frame is NOT gated — so the call is
        // hung up with `reasonCode: 'unresponsive'` and no audible warning.
        if (this.listenMode) {
            this.silenceHandler?.setEnabled(false);
        }

        this.responseService.createResponseHandler(this.buildResponseHandler());

        logOut(
            'Session',
            `${this.logPrefix} constructed (listenMode=${this.listenMode}, silence=${
                this.silenceHandler?.isEnabled() ?? false
            })`
        );
    }

    // =========================================================================
    // Public accessors
    // =========================================================================

    isListenMode(): boolean {
        return this.listenMode;
    }

    getSuppressedCount(): number {
        return this.suppressedCount;
    }

    // =========================================================================
    // Lifecycle
    // =========================================================================

    /**
     * Called from the server WS handler on first `setup` frame. Reports the
     * setup to the service, which owns what (if anything) the model is told.
     */
    async setup(): Promise<void> {
        const { parameterData, setupData } = this.sessionData;
        await this.responseService.handleEvent({
            type: 'setup',
            setup: setupData,
            parameters: parameterData,
        });

        // The welcome greeting is agent speech: the clock starts when it ends.
        this.armSilence();
        logOut('Session', `${this.logPrefix} Setup complete`);
    }

    /** Evaluated Twilio status callback for this call, reported to the service. */
    async handleStatus(status: unknown): Promise<void> {
        await this.responseService.handleEvent({ type: 'status', status });
    }

    /** Called from the server WS handler for every validated incoming frame (post-setup). */
    async handleIncoming(message: IncomingMessage): Promise<void> {
        try {
            // `info` frames carry speaker events (handled below) and never count as signs of life.
            // A prompt means the LLM/tools now work: no clock until the reply has been spoken.
            // Any other frame is a sign of life: cancel a pending arm and restart the clock.
            if (message.type === 'prompt') {
                this.cancelSilenceArm();
                this.silenceHandler?.stop();
            } else if (message.type !== 'info') {
                this.cancelSilenceArm();
                this.silenceHandler?.reset();
            }

            switch (message.type) {
                case 'setup':
                    // First setup already handled by server.ts before construction.
                    // A second setup on the same ws shouldn't happen; log and ignore.
                    logOut('Session', `${this.logPrefix} Duplicate setup ignored`);
                    break;
                case 'prompt':
                    logOut('Session', `${this.logPrefix} PROMPT: ${message.voicePrompt}`);
                    this.autoSwitchTtsLanguage(message.lang);
                    await this.responseService.handleEvent({
                        type: 'prompt',
                        text: message.voicePrompt || '',
                        lang: message.lang,
                    });
                    break;
                case 'dtmf':
                    logOut('Session', `${this.logPrefix} DTMF: ${message.digit}`);
                    await this.responseService.handleEvent({ type: 'dtmf', digit: message.digit });
                    break;
                case 'interrupt':
                    logOut(
                        'Session',
                        `${this.logPrefix} INTERRUPT: ${message.utteranceUntilInterrupt}`
                    );
                    // logOut(
                    //     'Session',
                    //     `${this.logPrefix} INTERRUPT: ${JSON.stringify(message, null, 2)}`
                    // );
                    await this.responseService.handleEvent({
                        type: 'interrupt',
                        heard: message.utteranceUntilInterrupt,
                    });
                    break;
                case 'info':
                    // Otherwise quiet — info frames are frequent.
                    if (message.name === 'agentSpeaking') {
                        this.onAgentSpeaking(message.value === 'on');
                    }
                    break;
                case 'error':
                    logError('Session', `${this.logPrefix} ERROR: ${message.description}`);
                    break;
                default:
                    logError(
                        'Session',
                        `${this.logPrefix} Unknown incoming type: ${(message as { type?: unknown }).type}`
                    );
            }
        } catch (error) {
            logError(
                'Session',
                `${this.logPrefix} handleIncoming failed: ${
                    error instanceof Error ? error.message : String(error)
                }`
            );
        }
    }

    cleanup(): void {
        this.cancelSilenceArm();
        this.silenceHandler?.stop();
        this.responseService.cleanup();
        logOut('Session', `${this.logPrefix} Cleaned up`);
    }

    // =========================================================================
    // Outgoing — the single path back to Twilio
    // =========================================================================

    /**
     * Ship a validated OutgoingFrame. Listen-mode suppresses text/play/
     * language; sendDigits and end always go through. Parse failures throw
     * (outgoing validation errors are programmer errors, not wire events).
     */
    private sendResponse(frame: OutgoingFrame): void {
        const validated = OutgoingFrameSchema.safeParse(frame);
        if (!validated.success) {
            logError(
                'Session',
                `${this.logPrefix} Outgoing frame validation failed: ${JSON.stringify(
                    validated.error.issues
                )} — frame: ${JSON.stringify(frame)}`
            );
            throw new Error(
                `Invalid outgoing frame (type=${(frame as { type?: unknown }).type}): ${validated.error.message}`
            );
        }

        if (this.listenMode && LISTEN_MODE_GATED.has(validated.data.type)) {
            this.suppressedCount += 1;
            logOut(
                'Session',
                `${this.logPrefix} Suppressed ${validated.data.type} frame (listen mode, total=${this.suppressedCount})`
            );
            return;
        }

        this.send(validated.data);
    }

    /**
     * Send a text token. When `last` is true, await any in-flight tool calls
     * first so tool-dispatched terminal frames have a chance to land in
     * `pendingTerminalFrame`. After the text frame, flush any stashed
     * terminal frame.
     */
    async sendText(token: string, last: boolean): Promise<void> {
        if (last && this.inFlightToolCalls.size > 0) {
            await Promise.allSettled([...this.inFlightToolCalls]);
        }

        this.sendResponse({ type: 'text', token, last });

        if (last && this.pendingTerminalFrame) {
            const terminal = this.pendingTerminalFrame;
            this.pendingTerminalFrame = null;
            logOut(
                'Session',
                `${this.logPrefix} Flushing deferred terminal frame: ${JSON.stringify(terminal)}`
            );
            this.sendResponse(terminal);
        }
    }

    sendDigits(digits: string): void {
        this.sendResponse({ type: 'sendDigits', digits });
    }

    sendPlay(
        source: string,
        opts: { loop?: number; interruptible?: boolean; preemptible?: boolean } = {}
    ): void {
        const frame: OutgoingFrame = { type: 'play', source };
        if (opts.loop !== undefined) (frame as { loop?: number }).loop = opts.loop;
        if (opts.interruptible !== undefined)
            (frame as { interruptible?: boolean }).interruptible = opts.interruptible;
        if (opts.preemptible !== undefined)
            (frame as { preemptible?: boolean }).preemptible = opts.preemptible;
        this.sendResponse(frame);
    }

    /**
     * ConversationRelay reports the detected language on every prompt when
     * transcriptionLanguage is `multi`, but never acts on it — detection is a
     * read, not a write. This closes that loop: map the detected primary tag
     * (`fr`) onto a declared <Language> code (`fr-FR`) and switch TTS so the
     * reply is spoken with that language's configured voice.
     *
     * transcriptionLanguage is deliberately left on `multi`. Pinning STT to the
     * detected language would end detection for the rest of the call, so a
     * caller who switched back would be transcribed by the wrong model with
     * nothing to signal it.
     */
    private autoSwitchTtsLanguage(detected?: string): void {
        if (this.manualLanguageOverride || !detected) return;
        const code = this.ttsLanguageByTag.get(detected.split('-')[0].toLowerCase());
        if (!code || code === this.activeTtsLanguage) return;
        logOut(
            'Session',
            `${this.logPrefix} Detected '${detected}' — switching ttsLanguage to ${code}`
        );
        this.activeTtsLanguage = code;
        this.sendResponse({ type: 'language', ttsLanguage: code });
    }

    /**
     * The agent has finished a reply (or the greeting is about to play): start
     * the silence clock once it stops speaking. Twilio's TTS runs long after
     * the LLM finishes streaming, so the clock must not start on `prompt` or
     * on the last token.
     */
    private armSilence(): void {
        if (!this.silenceHandler) return;
        this.silenceArmed = true;
        clearTimeout(this.silenceCapTimer);
        this.silenceCapTimer = undefined;
        if (this.speakerEventsSeen) {
            // Speaker events work on this call. Speaking now: the `off` starts the clock, and a cap
            // would fire mid-reply (TTS runs far longer than 20s). Quiet now: start straight away.
            if (!this.agentSpeaking) this.startSilenceClock();
            return;
        }
        this.silenceCapTimer = setTimeout(() => {
            this.silenceCapTimer = undefined;
            if (this.silenceArmed) this.startSilenceClock();
        }, SILENCE_ARM_CAP_MS);
    }

    private cancelSilenceArm(): void {
        this.silenceArmed = false;
        clearTimeout(this.silenceCapTimer);
        this.silenceCapTimer = undefined;
    }

    private startSilenceClock(): void {
        this.cancelSilenceArm();
        this.silenceHandler?.reset();
        logOut('Session', `${this.logPrefix} Silence clock started`);
    }

    /** Twilio `agentSpeaking` info frame. Not armed (e.g. a reminder is playing): state only. */
    private onAgentSpeaking(on: boolean): void {
        this.agentSpeaking = on;
        this.speakerEventsSeen = true;
        if (on) {
            // An `off` is now expected, so the cap is no longer needed.
            clearTimeout(this.silenceCapTimer);
            this.silenceCapTimer = undefined;
            // The clock started before this reply's speech did (last:true beat the `on`). No reminder
            // has fired, so this is the reply, not a reminder: stop and wait for its `off`.
            if (!this.silenceArmed && this.silenceHandler?.isRunningWithoutBreach()) {
                this.silenceHandler.stop();
                this.silenceArmed = true;
            }
        } else if (this.silenceArmed) {
            this.startSilenceClock();
        }
    }

    /**
     * Breach `count` of continuous silence. Breaches 1..n speak reminder n;
     * breach n+1 ends the call. The ResponseService may reword a reminder but
     * cannot skip it or change when the call ends.
     */
    private async onSilence(count: number): Promise<void> {
        const fallback = this.silenceMessages[count - 1];
        if (fallback === undefined) {
            if (count !== this.silenceMessages.length + 1) return;
            logOut('Session', `${this.logPrefix} Silence terminal — ending call`);
            this.endCall({ reasonCode: 'unresponsive', reason: 'The caller was not speaking' });
            return;
        }

        let reminder = fallback;
        let timer: NodeJS.Timeout | undefined;
        try {
            const timeout = new Promise<null>(resolve => {
                timer = setTimeout(() => resolve(null), SILENCE_WORDING_TIMEOUT_MS);
            });
            const worded = this.responseService.silenceReminder?.(count) ?? null;
            reminder = (await Promise.race([worded, timeout])) || fallback;
        } catch (error) {
            logError(
                'Session',
                `${this.logPrefix} silenceReminder failed, using configured wording: ${
                    error instanceof Error ? error.message : String(error)
                }`
            );
        } finally {
            clearTimeout(timer);
        }
        logOut('Session', `${this.logPrefix} Silence reminder ${count}: "${reminder}"`);
        await this.sendText(reminder, true);
    }

    /**
     * End the call immediately. Bypasses listen-mode gating (always sent)
     * and the terminal-deferral path (callers invoking this directly are
     * asking for immediate hangup).
     */
    endCall(handoffData?: Record<string, unknown> | string): void {
        const frame: OutgoingFrame = { type: 'end' };
        if (handoffData !== undefined) {
            const stringified =
                typeof handoffData === 'string' ? handoffData : JSON.stringify(handoffData);
            (frame as { handoffData?: string }).handoffData = stringified;
        }
        this.sendResponse(frame);
    }

    // =========================================================================
    // State controls
    // =========================================================================

    setListenMode(enabled: boolean): void {
        this.listenMode = enabled;
        if (this.silenceHandler) {
            if (enabled) {
                this.silenceHandler.setEnabled(false);
            } else {
                this.silenceHandler.setEnabled(true);
                this.silenceHandler.reset();
            }
        }
        logOut(
            'Session',
            `${this.logPrefix} Listen-mode ${enabled ? 'enabled' : 'disabled'}`
        );
    }

    setSilenceDetection(enabled: boolean): void {
        if (!this.silenceHandler) {
            logOut(
                'Session',
                `${this.logPrefix} setSilenceDetection no-op (silence disabled at session construction)`
            );
            return;
        }
        this.silenceHandler.setEnabled(enabled);
        if (enabled) {
            this.silenceHandler.reset();
        }
    }

    /** Operator request to switch this call's prompt; the service resolves `key`. */
    async switchContext(key: string): Promise<void> {
        await this.responseService.handleEvent({ type: 'context', key });
    }

    // =========================================================================
    // Internal — response handler wiring
    // =========================================================================

    /**
     * Bridge from `ResponseService` (streaming tokens, tool results) to the
     * session's outgoing methods. Applies a tool result's `action` to the call.
     */
    private buildResponseHandler(): ResponseHandler {
        return {
            content: (response: ContentResponse) => {
                // Accumulate token stream for logging; ship each token as a
                // text frame via the session's outgoing path.
                if (!response.last) {
                    this.accumulatedTokens += response.token || '';
                    logOut(
                        'Session',
                        `${this.logPrefix} Streaming response: "${response.token}"`
                    );
                } else {
                    // logOut(
                    //     'Session',
                    //     `${this.logPrefix} Complete response: "${this.accumulatedTokens}"`
                    // );
                    this.accumulatedTokens = '';
                }
                // The reply isn't finished until sendText(last) has awaited in-flight tools.
                // Armed here, not in sendText(): silence reminders also send last:true.
                this.sendText(response.token, response.last)
                    .then(() => {
                        if (response.last) this.armSilence();
                    })
                    .catch(err => logError('Session', `sendText failed: ${err.message}`));
            },

            toolResult: (event: ToolResultEvent): ActionOutcome | void => {
                const { toolType, toolData } = event;
                logOut('Session', `${this.logPrefix} Tool result: ${toolType}`);

                if (toolData?.action) {
                    return this.applyAction(toolData.action, toolType);
                }
            },

            error: (error: Error) => {
                logError('Session', `${this.logPrefix} ResponseService error: ${error.message}`);
            },

            callSid: (callSid: string, responseMessage: unknown) => {
                logOut(
                    'Session',
                    `${this.logPrefix} callSid event: ${callSid}, ${JSON.stringify(responseMessage)}`
                );
            },

            toolCallStart: (promise: Promise<unknown>) => {
                this.trackToolCall(promise);
            },
        };
    }

    /**
     * What a call action means on the wire. The only place tools' effects
     * become frames, and the only place that knows which action ends the call.
     */
    private applyAction(action: CallAction, toolType: string): ActionOutcome {
        switch (action.type) {
            case 'listenMode':
                this.setListenMode(action.enabled);
                return { applied: true, terminal: false };
            case 'silence':
                this.setSilenceDetection(action.enabled);
                return { applied: true, terminal: false };
            case 'language': {
                // Twilio rejects a code the TwiML didn't declare, so resolve
                // each one against the declared list (same lookup as the
                // auto-switch: `en-US` -> the declared `en-AU`).
                const tts = this.resolveDeclaredLanguage(action.ttsLanguage, toolType);
                const stt = this.resolveDeclaredLanguage(action.transcriptionLanguage, toolType);
                if (tts === null || stt === null) {
                    return {
                        applied: false,
                        terminal: false,
                        detail: `This call only supports: ${[...this.declaredLanguages].join(', ')}`,
                    };
                }
                const frame: CallAction = { type: 'language' };
                if (tts) frame.ttsLanguage = tts;
                if (stt) frame.transcriptionLanguage = stt;
                if (!this.applyToolFrame(frame, toolType)) return { applied: false, terminal: false };
                // An explicit switch (the caller asked) wins for the rest of
                // the call; without this, automatic detection would flip TTS
                // straight back on the next prompt.
                this.manualLanguageOverride = true;
                if (tts) this.activeTtsLanguage = tts;
                const substituted = [
                    tts !== action.ttsLanguage ? `${action.ttsLanguage} -> ${tts}` : null,
                    stt !== action.transcriptionLanguage ? `${action.transcriptionLanguage} -> ${stt}` : null,
                ].filter(Boolean);
                return substituted.length > 0
                    ? { applied: true, terminal: false, detail: `Used the call's language: ${substituted.join(', ')}` }
                    : { applied: true, terminal: false };
            }
            case 'say': {
                // Spoken as-is, not re-generated. The leading space keeps it
                // from running into the model's filler ("let me check.Here's").
                // `last: false`: the service still ends the turn with last:true.
                if (!action.text.trim()) {
                    return { applied: false, terminal: false, detail: 'There was no text to speak' };
                }
                // sendResponse drops text frames in listen mode; don't claim it was heard.
                if (this.listenMode) {
                    return { applied: false, terminal: false, detail: 'Listen mode is on, so the reply was not spoken to the caller' };
                }
                this.sendResponse({ type: 'text', token: ` ${action.text}`, last: false });
                return { applied: true, terminal: false, spoken: true };
            }
            case 'endCall':
            case 'sendDigits':
            case 'play': {
                const { type, ...fields } = action;
                const frameType = type === 'endCall' ? 'end' : type;
                const applied = this.applyToolFrame({ type: frameType, ...fields }, toolType);
                return { applied, terminal: applied && type === 'endCall' };
            }
            default:
                logError(
                    'Session',
                    `${this.logPrefix} Tool '${toolType}' requested unknown action: ${JSON.stringify(action)}`
                );
                return { applied: false, terminal: false, detail: 'Unknown action' };
        }
    }

    /**
     * A declared code for `code`: itself if declared, else the declared code
     * with the same primary tag. `undefined` passes through; null means no
     * declared match, so the action is dropped. With no declared list, every
     * code passes.
     */
    private resolveDeclaredLanguage(code: string | undefined, toolType: string): string | undefined | null {
        if (code === undefined || code === 'multi' || this.declaredLanguages.size === 0) return code;
        if (this.declaredLanguages.has(code)) return code;
        const match = this.ttsLanguageByTag.get(code.split('-')[0].toLowerCase());
        if (match) {
            logOut('Session', `${this.logPrefix} Tool '${toolType}' asked for ${code} — using declared ${match}`);
            return match;
        }
        logError(
            'Session',
            `${this.logPrefix} Tool '${toolType}' asked for undeclared language ${code} — declared: ${[...this.declaredLanguages].join(', ')}`
        );
        return null;
    }

    /** Validates and ships (or defers) a tool's frame; false when invalid. */
    private applyToolFrame(outgoing: unknown, toolType: string): boolean {
        const parsed = OutgoingFrameSchema.safeParse(outgoing);
        if (!parsed.success) {
            logError(
                'Session',
                `${this.logPrefix} Tool '${toolType}' produced invalid frame: ${JSON.stringify(parsed.error.issues)}`
            );
            return false;
        }

        const frame = parsed.data;
        if (frame.type === 'end') {
            // Defer terminal frames until after the final text token,
            // so the LLM's farewell isn't cut off mid-sentence.
            this.pendingTerminalFrame = frame;
            logOut(
                'Session',
                `${this.logPrefix} Deferring terminal frame from '${toolType}' until farewell flush`
            );
            return true;
        }

        // Non-terminal frames ship immediately.
        this.sendResponse(frame);
        return true;
    }

    // =========================================================================
    // Tool-dispatch tracking hooks — called by OpenAIResponseService
    // =========================================================================

    /**
     * Called by the ResponseService when a tool call starts. The session
     * tracks in-flight promises so `sendText(last=true)` can await them
     * before emitting the terminal text. See `inFlightToolCalls` above.
     */
    trackToolCall(promise: Promise<unknown>): void {
        this.inFlightToolCalls.add(promise);
        promise
            .finally(() => {
                this.inFlightToolCalls.delete(promise);
            })
            .catch(() => {
                /* swallowed — original caller sees rejection elsewhere */
            });
    }
}
