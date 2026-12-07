/**
 * Interface for Response Service implementations
 * Defines the contract that all LLM services must implement for conversation handling
 */

/**
 * Handler function type for content responses from LLM services
 */
export type ContentHandler = (response: ContentResponse) => void;

/**
 * Handler function type for tool result events from LLM services
 */
export type ToolResultHandler = (toolResult: ToolResultEvent) => ActionOutcome | void;

/**
 * Handler function type for error events from LLM services
 */
export type ErrorHandler = (error: Error) => void;

/**
 * Unified response handler interface for dependency injection
 */
export interface ResponseHandler {
    content(response: ContentResponse): void;
    /**
     * Returns what the transport did with the result's `action`, so the
     * service can tell the model the truth. Handlers with no call (e.g.
     * `/conversation`) return nothing.
     */
    toolResult(toolResult: ToolResultEvent): ActionOutcome | void;
    error(error: Error): void;
    callSid(callSid: string, responseMessage: any): void;
    /**
     * Optional. Called when a tool call begins execution — before the
     * handler promise resolves. Lets the caller (typically a
     * `ConversationRelaySession`) track in-flight tool promises so
     * terminal-text flushing can await them.
     */
    toolCallStart?(promise: Promise<unknown>): void;
}

/**
 * Interface for content response chunks
 */
export interface ContentResponse {
    type: string;
    token: string;
    last: boolean;
}

/**
 * Interface for tool result events
 */
export interface ToolResultEvent {
    toolType: string;  // The tool name (e.g., "send-dtmf", "live-agent-handoff", "send-sms")
    toolData: ToolResult; // The complete tool result, incl. `action` for tools that act on the call
}

/**
 * Something a service asks the transport to do to the call. The service's
 * tools decide *when*; the transport owns *what it means* on the wire (which
 * frame, and that `endCall` waits for the farewell). Services never build CR
 * frames themselves.
 */
export type CallAction =
    | { type: 'endCall'; handoffData?: string }
    | { type: 'sendDigits'; digits: string }
    | { type: 'play'; source: string; loop?: number; interruptible?: boolean; preemptible?: boolean }
    | { type: 'language'; ttsLanguage?: string; transcriptionLanguage?: string }
    | { type: 'listenMode'; enabled: boolean }
    | { type: 'silence'; enabled: boolean }
    | { type: 'say'; text: string };

/** What the transport did with a requested action. */
export interface ActionOutcome {
    /** False when the action was dropped (e.g. an undeclared language). */
    applied: boolean;
    /** True when the action ends the call — nothing more should be said. */
    terminal: boolean;
    /**
     * True when the transport has already spoken this tool's answer to the
     * caller, so the service must not generate a follow-up (the model's filler
     * was already said).
     */
    spoken?: boolean;
    /** Why it wasn't applied, or what was substituted. */
    detail?: string;
}

/**
 * Interface for tool result from individual tool execution
 */
export interface ToolResult {
    success: boolean;
    message: string;
    /** Applied to the call by the transport. */
    action?: CallAction;
    [key: string]: any; // Allows additional properties like digits, recipient, summary, etc.
}

/**
 * Call events the transport (ConversationRelaySession) reports to the service.
 * These are SCR's own events, not raw CR frames: `info`/`error` frames are
 * transport noise, and `status` is not a CR frame at all.
 */
export type CallEvent =
    | {
          type: 'setup';
          /** The CR setup frame: callSid, from, to, direction, customParameters, … */
          setup: { callSid?: string; from?: string; customParameters?: Record<string, string>; [key: string]: any };
          /** Request data stored for SCR-originated outbound calls (callReference). */
          parameters: Record<string, any>;
      }
    | { type: 'prompt'; text: string; lang?: string }
    | {
          type: 'retract';
          /**
           * The transport is merging a newer caller prompt into the last one before any answer
           * started: drop that unanswered user message and stop its stream.
           */
      }
    | { type: 'dtmf'; digit: string }
    | {
          type: 'interrupt';
          /** CR's `utteranceUntilInterrupt` — what the caller actually heard. */
          heard?: string;
      }
    | {
          type: 'status';
          /** Evaluated Twilio status callback (see TwilioService.evaluateStatusCallback). */
          status: unknown;
      }
    | {
          type: 'context';
          /**
           * Operator request (POST /updateResponseService) to switch this call's
           * prompt. The service resolves the key; services that don't own a
           * prompt ignore it.
           */
          key: string;
      };

/**
 * Interface that all Response Service implementations must follow
 * Uses dependency injection with unified response handler for better type safety
 */
export interface ResponseService {
        /**
         * Creates and sets up the response handler for the service
         * 
         * @param handler - Unified handler for all response events
         */
        createResponseHandler(handler: ResponseHandler): void;
        /**
         * Single entry point for call events, mirroring the transport's switch
         * on CR frame type. The service decides what each event means for the
         * conversation (prompt, context, tools); the transport only reports.
         */
        handleEvent(event: CallEvent): Promise<void>;

        /**
         * Optional wording for the transport's silence reminder `count` (1-based).
         * The transport owns the policy — when to remind and when to end the
         * call — so this only supplies words. Return null (or omit the method)
         * to use the configured `SilenceDetection.messages`.
         */
        silenceReminder?(count: number): Promise<string | null>;

        /**
         * Performs cleanup of service resources
         * Clears handlers and cleans up any active connections
         */
        cleanup(): void;
    }