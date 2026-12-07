import { config as loadDotenv } from 'dotenv';
import { logOut } from '../utils/logger.js';

export type ResponseServiceKind = 'openai' | 'anthropic' | 'http' | 'simple-tac';

const RESPONSE_SERVICE_KINDS: readonly ResponseServiceKind[] = ['openai', 'anthropic', 'http', 'simple-tac'];

/** Throws on an unknown value, so a typo fails at startup rather than per call. */
export function parseResponseServiceKind(raw: string | undefined): ResponseServiceKind {
    const kind = (raw?.trim().toLowerCase() || 'openai') as ResponseServiceKind;
    if (!RESPONSE_SERVICE_KINDS.includes(kind)) {
        throw new Error(`Unknown RESPONSE_SERVICE_TYPE '${raw}'. Expected one of: ${RESPONSE_SERVICE_KINDS.join(', ')}`);
    }
    return kind;
}

/** Env vars that must be set for the chosen service. */
export const REQUIRED_ENV_BY_SERVICE: Record<ResponseServiceKind, string[]> = {
    openai: ['OPENAI_API_KEY'],
    anthropic: ['ANTHROPIC_API_KEY'],
    http: ['HTTP_BOT_URL'],
    'simple-tac': ['SIMPLE_TAC_API_KEY'],
};

function parseEffort(raw: string | undefined): 'low' | 'medium' | 'high' {
    const effort = raw || 'low';
    if (effort === 'low' || effort === 'medium' || effort === 'high') return effort;
    throw new Error(`Unknown ANTHROPIC_EFFORT '${raw}' (valid: low, medium, high)`);
}

/** Unset means the default; anything but a positive integer throws, naming the setting. */
function parsePositiveInt(name: string, raw: string | undefined, fallback: number, max?: number): number {
    if (raw === undefined || raw === '') return fallback;
    const value = Number(raw);
    if (!Number.isInteger(value) || value <= 0 || (max !== undefined && value > max)) {
        throw new Error(`Invalid ${name} '${raw}'. Expected a positive integer${max !== undefined ? ` up to ${max}` : ''}`);
    }
    return value;
}

export const DEFAULT_OPENAI_BASE_URL = 'https://api.openai.com/v1';
export const DEFAULT_ANTHROPIC_BASE_URL = 'https://api.anthropic.com';

/** `reasoning.effort` values accepted by the OpenAI Responses API. */
const OPENAI_EFFORTS = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh'] as const;
export type OpenAIEffort = (typeof OPENAI_EFFORTS)[number];

/** Unset means "don't send it" (non-reasoning models reject the parameter). */
function parseOpenAIEffort(raw: string | undefined): OpenAIEffort | undefined {
    if (!raw) return undefined;
    if (!(OPENAI_EFFORTS as readonly string[]).includes(raw)) {
        throw new Error(`Unknown OPENAI_EFFORT '${raw}'. Expected one of: ${OPENAI_EFFORTS.join(', ')}`);
    }
    return raw as OpenAIEffort;
}

/**
 * Centralized server configuration
 * Loads and validates all environment variables at startup
 *
 * Provides two static factory methods:
 * - fromEnv(): Loads from environment variables with validation
 * - forTesting(): Creates test configuration with safe defaults
 */
export class ServerConfig {
    // Server
    public readonly port: number;
    public readonly serverBaseUrl: string;
    public readonly nodeEnv: string;

    // Response service
    public readonly responseService: ResponseServiceKind;

    // OpenAI
    public readonly openaiApiKey: string;
    public readonly openaiModel: string;
    public readonly openaiEffort?: OpenAIEffort;
    /** OpenAI-compatible endpoint; point at a proxy (e.g. LiteLLM) to use its virtual keys. */
    public readonly openaiBaseUrl: string;

    // Anthropic
    public readonly anthropicApiKey?: string;
    public readonly anthropicModel: string;
    public readonly anthropicMaxTokens: number;
    public readonly anthropicEffort: 'low' | 'medium' | 'high';
    /** Anthropic-compatible endpoint; point at a proxy (e.g. LiteLLM) to use its virtual keys. */
    public readonly anthropicBaseUrl: string;

    // HTTP bot (RESPONSE_SERVICE_TYPE=http)
    public readonly httpBotUrl?: string;
    public readonly httpBotAuthHeader?: string;
    public readonly httpBotApiKey?: string;
    public readonly httpBotTimeoutMs: number;
    public readonly httpBotErrorMessage: string;


    // Twilio
    public readonly twilioAccountSid: string;
    public readonly twilioAuthToken: string;
    public readonly twilioFromNumber: string;
    public readonly twilioEdge?: string;
    public readonly twilioRegion?: string;

    // Asset Loader
    public readonly assetLoaderType: string;

    /**
     * Whether to verify the X-Twilio-Signature header on endpoints Twilio calls
     * (`/handoff`, `/twilioStatusCallback`, `/connectConversationRelay`).
     * Defaults to on. Set TWILIO_VALIDATE_WEBHOOKS=false to disable — useful if
     * a tunnel rewrites the URL in a way that breaks signature matching.
     */
    public readonly validateTwilioWebhooks: boolean;

    /**
     * Bearer token required by `POST /outboundCall`. Twilio never calls that
     * endpoint, so signature validation cannot protect it. Unset means the
     * route refuses service (503) rather than running unauthenticated.
     */
    public readonly outboundApiKey?: string;

    /** Rolling-minute cap on outbound calls. Bounds spend if the token leaks. */
    public readonly outboundRateLimitPerMinute: number;

    /**
     * Whether to verify X-Twilio-Signature on the /conversation-relay upgrade.
     * Defaults to on; VALIDATE_WS_SIGNATURE=false disables it.
     */
    public readonly validateWsSignature: boolean;
    /**
     * Token for the account whose TwiML opens the WebSocket. That can be another
     * account (SIMPLE-TAC's), so CR_SIGNING_AUTH_TOKEN overrides AUTH_TOKEN.
     */
    public readonly crSigningAuthToken: string;

    public readonly simpleTacUrl: string;
    public readonly simpleTacApiKey?: string;

    constructor(data: {
        port: number;
        serverBaseUrl: string;
        nodeEnv: string;
        responseService: ResponseServiceKind;
        openaiApiKey: string;
        openaiModel: string;
        anthropicApiKey?: string;
        anthropicModel: string;
        anthropicMaxTokens: number;
        anthropicEffort: 'low' | 'medium' | 'high';
        anthropicBaseUrl: string;
        httpBotUrl?: string;
        httpBotAuthHeader?: string;
        httpBotApiKey?: string;
        httpBotTimeoutMs: number;
        httpBotErrorMessage: string;
        openaiEffort?: OpenAIEffort;
        openaiBaseUrl: string;
        twilioAccountSid: string;
        twilioAuthToken: string;
        twilioFromNumber: string;
        twilioEdge?: string;
        twilioRegion?: string;
        assetLoaderType: string;
        validateTwilioWebhooks: boolean;
        outboundApiKey?: string;
        outboundRateLimitPerMinute: number;
        validateWsSignature: boolean;
        crSigningAuthToken: string;
        simpleTacUrl: string;
        simpleTacApiKey?: string;
    }) {
        this.port = data.port;
        this.serverBaseUrl = data.serverBaseUrl;
        this.nodeEnv = data.nodeEnv;
        this.responseService = data.responseService;
        this.openaiApiKey = data.openaiApiKey;
        this.openaiModel = data.openaiModel;
        this.anthropicApiKey = data.anthropicApiKey;
        this.anthropicModel = data.anthropicModel;
        this.anthropicMaxTokens = data.anthropicMaxTokens;
        this.anthropicEffort = data.anthropicEffort;
        this.anthropicBaseUrl = data.anthropicBaseUrl;
        this.httpBotUrl = data.httpBotUrl;
        this.httpBotAuthHeader = data.httpBotAuthHeader;
        this.httpBotApiKey = data.httpBotApiKey;
        this.httpBotTimeoutMs = data.httpBotTimeoutMs;
        this.httpBotErrorMessage = data.httpBotErrorMessage;
        this.openaiEffort = data.openaiEffort;
        this.openaiBaseUrl = data.openaiBaseUrl;
        this.twilioAccountSid = data.twilioAccountSid;
        this.twilioAuthToken = data.twilioAuthToken;
        this.twilioFromNumber = data.twilioFromNumber;
        this.twilioEdge = data.twilioEdge;
        this.twilioRegion = data.twilioRegion;
        this.assetLoaderType = data.assetLoaderType;
        this.validateTwilioWebhooks = data.validateTwilioWebhooks;
        this.outboundApiKey = data.outboundApiKey;
        this.outboundRateLimitPerMinute = data.outboundRateLimitPerMinute;
        this.validateWsSignature = data.validateWsSignature;
        this.crSigningAuthToken = data.crSigningAuthToken;
        this.simpleTacUrl = data.simpleTacUrl;
        this.simpleTacApiKey = data.simpleTacApiKey;
    }

    /**
     * Load configuration from environment variables
     * Validates required variables and fails fast at startup
     *
     * Environment file selection:
     * - production: .env.prod
     * - development: .env.dev
     * - default: .env
     */
    static fromEnv(): ServerConfig {
        // Determine which .env file to load
        const nodeEnv = process.env.NODE_ENV || 'development';
        const envFile = nodeEnv === 'production' || nodeEnv === 'prod' ? '.env.prod' :
                       nodeEnv === 'development' || nodeEnv === 'dev' ? '.env.dev' : '.env';

        // Load environment variables
        loadDotenv({ path: envFile });
        logOut('ServerConfig', `Loading configuration from ${envFile} (NODE_ENV=${nodeEnv})`);

        // Validate required variables
        const responseService = parseResponseServiceKind(process.env.RESPONSE_SERVICE_TYPE);
        const required = [
            'SERVER_BASE_URL',
            'ACCOUNT_SID',
            'AUTH_TOKEN',
            'FROM_NUMBER',
            ...REQUIRED_ENV_BY_SERVICE[responseService]
        ];

        const missing = required.filter(key => !process.env[key]);
        if (missing.length > 0) {
            throw new Error(`Missing required environment variables: ${missing.join(', ')}`);
        }

        // Create config object
        return new ServerConfig({
            port: parsePositiveInt('PORT', process.env.PORT, 3000, 65535),
            serverBaseUrl: process.env.SERVER_BASE_URL!,
            nodeEnv,
            responseService,
            openaiApiKey: process.env.OPENAI_API_KEY ?? '',
            openaiModel: process.env.OPENAI_MODEL || 'gpt-4o',
            anthropicApiKey: process.env.ANTHROPIC_API_KEY,
            anthropicModel: process.env.ANTHROPIC_MODEL || 'claude-sonnet-5-5',
            anthropicMaxTokens: parsePositiveInt('ANTHROPIC_MAX_TOKENS', process.env.ANTHROPIC_MAX_TOKENS, 1024),
            anthropicEffort: parseEffort(process.env.ANTHROPIC_EFFORT),
            anthropicBaseUrl: process.env.ANTHROPIC_BASE_URL || DEFAULT_ANTHROPIC_BASE_URL,
            httpBotUrl: process.env.HTTP_BOT_URL,
            httpBotAuthHeader: process.env.HTTP_BOT_AUTH_HEADER || 'Authorization',
            httpBotApiKey: process.env.HTTP_BOT_API_KEY,
            httpBotTimeoutMs: parsePositiveInt('HTTP_BOT_TIMEOUT_MS', process.env.HTTP_BOT_TIMEOUT_MS, 8000),
            httpBotErrorMessage:
                process.env.HTTP_BOT_ERROR_MESSAGE || "Sorry, I'm having trouble right now. Please try again.",
            openaiEffort: parseOpenAIEffort(process.env.OPENAI_EFFORT),
            openaiBaseUrl: process.env.OPENAI_BASE_URL || DEFAULT_OPENAI_BASE_URL,
            twilioAccountSid: process.env.ACCOUNT_SID!,
            twilioAuthToken: process.env.AUTH_TOKEN!,
            twilioFromNumber: process.env.FROM_NUMBER!,
            twilioEdge: process.env.TWILIO_EDGE,
            twilioRegion: process.env.TWILIO_REGION,
            assetLoaderType: process.env.ASSET_LOADER_TYPE || 'file',
            // Opt-out rather than opt-in: signature checking should be the default.
            validateTwilioWebhooks: process.env.TWILIO_VALIDATE_WEBHOOKS !== 'false',
            // Deliberately no default: an absent key must disable the route,
            // not fall back to something guessable.
            outboundApiKey: process.env.OUTBOUND_API_KEY,
            outboundRateLimitPerMinute: parsePositiveInt(
                'OUTBOUND_RATE_LIMIT_PER_MINUTE',
                process.env.OUTBOUND_RATE_LIMIT_PER_MINUTE,
                30
            ),
            validateWsSignature: process.env.VALIDATE_WS_SIGNATURE !== 'false',
            crSigningAuthToken: process.env.CR_SIGNING_AUTH_TOKEN || process.env.AUTH_TOKEN!,
            simpleTacUrl: process.env.SIMPLE_TAC_URL || 'http://localhost:8000',
            simpleTacApiKey: process.env.SIMPLE_TAC_API_KEY
        });
    }

    /**
     * Create configuration for testing with safe defaults
     * Allows partial overrides for specific test scenarios
     */
    static forTesting(overrides: Partial<ServerConfig> = {}): ServerConfig {
        return new ServerConfig({
            port: 3000,
            serverBaseUrl: 'http://localhost:3000',
            nodeEnv: 'test',
            responseService: 'openai',
            openaiApiKey: 'test-openai-key',
            openaiModel: 'gpt-4o',
            anthropicApiKey: 'test-anthropic-key',
            anthropicModel: 'claude-sonnet-5-5',
            anthropicMaxTokens: 1024,
            anthropicEffort: 'low',
            anthropicBaseUrl: DEFAULT_ANTHROPIC_BASE_URL,
            openaiBaseUrl: DEFAULT_OPENAI_BASE_URL,
            httpBotTimeoutMs: 8000,
            httpBotErrorMessage: "Sorry, I'm having trouble right now. Please try again.",
            twilioAccountSid: 'test-twilio-sid',
            twilioAuthToken: 'test-twilio-token',
            twilioFromNumber: '+15555555555',
            assetLoaderType: 'file',
            validateTwilioWebhooks: false,
            outboundRateLimitPerMinute: 30,
            validateWsSignature: false,
            crSigningAuthToken: 'test-twilio-token',
            simpleTacUrl: 'http://localhost:8000',
            ...overrides as any
        });
    }
}
