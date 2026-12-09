/**
 * connectConversationRelay TwiML — uses the real SDK builder (unlike
 * TwilioService.test.ts, which mocks `twilio` wholesale).
 */

import { describe, it, expect } from 'vitest';
import { TwilioService } from '../../../src/services/TwilioService.js';
import { ServerConfig } from '../../../src/config/ServerConfig.js';

const SILENCE_OFF = { enabled: false, secondsThreshold: 0, messages: [] };
const SILENCE_ON = { enabled: true, secondsThreshold: 20, messages: ['Still there?'] };

function fakeAssets(config: Record<string, unknown>, languages: Record<string, unknown>, silenceDetection = SILENCE_OFF) {
    return {
        getConversationRelayConfig: () => config,
        getLanguages: () => languages,
        getActiveAssets: () => ({ silenceDetection, listenMode: { enabled: false } }),
    } as any;
}

describe('TwilioService.connectConversationRelay', () => {
    // The real SDK validates the SID shape at construction; no request is made.
    const service = new TwilioService(ServerConfig.forTesting({ twilioAccountSid: 'AC' + '0'.repeat(32) }));

    it("advertises its declared languages and opening ttsLanguage as <Parameter>s", async () => {
        const twiml = await service.connectConversationRelay(
            'example.ngrok.dev',
            fakeAssets(
                { ttsLanguage: 'multi', ttsProvider: 'ElevenLabs', voice: 'v1' },
                { 'en-AU': { voice: 'v1' }, 'fr-FR': { voice: 'v2' } }
            ),
            { callReference: 'ref1' }
        );
        const xml = twiml!.toString();

        expect(xml).toContain('<Parameter name="crLanguages" value="en-AU,fr-FR"/>');
        expect(xml).toContain('<Parameter name="crTtsLanguage" value="multi"/>');
        // Caller-supplied parameters are still emitted alongside.
        expect(xml).toContain('<Parameter name="callReference" value="ref1"/>');
    });

    it('omits the language parameters when none are configured', async () => {
        const twiml = await service.connectConversationRelay('example.ngrok.dev', fakeAssets({ voice: 'v1' }, {}));
        const xml = twiml!.toString();

        expect(xml).not.toContain('crLanguages');
        expect(xml).not.toContain('crTtsLanguage');
    });

    describe('speaker events follow silence detection', () => {
        const eventsOf = async (config: Record<string, unknown>, silence: typeof SILENCE_ON) => {
            const twiml = await service.connectConversationRelay('example.ngrok.dev', fakeAssets(config, {}, silence));
            return twiml!.toString().match(/ events="([^"]*)"/)?.[1];
        };

        it('adds speaker-events when silence detection is on and events is missing', async () => {
            expect(await eventsOf({ voice: 'v1' }, SILENCE_ON)).toBe('speaker-events');
        });

        it('keeps the configured events and adds speaker-events to them', async () => {
            expect(await eventsOf({ events: 'tokens-played' }, SILENCE_ON)).toBe('tokens-played speaker-events');
        });

        it('does not repeat speaker-events already in the config', async () => {
            expect(await eventsOf({ events: 'speaker-events tokens-played' }, SILENCE_ON)).toBe('speaker-events tokens-played');
        });

        it('leaves events as configured when silence detection is off', async () => {
            expect(await eventsOf({ voice: 'v1' }, SILENCE_OFF)).toBeUndefined();
            expect(await eventsOf({ events: 'tokens-played' }, SILENCE_OFF)).toBe('tokens-played');
        });

        it('treats enabled without a positive secondsThreshold as off', async () => {
            expect(await eventsOf({ voice: 'v1' }, { ...SILENCE_ON, secondsThreshold: 0 })).toBeUndefined();
        });
    });

    describe('config parameters', () => {
        const count = (xml: string, name: string) => xml.split(`<Parameter name="${name}"`).length - 1;

        it('emits config parameters as <Parameter>s', async () => {
            const twiml = await service.connectConversationRelay(
                'example.ngrok.dev',
                fakeAssets({ voice: 'v1', parameters: [{ name: 'contextKey', value: 'sales' }] }, {})
            );
            expect(twiml!.toString()).toContain('<Parameter name="contextKey" value="sales"/>');
        });

        it('lets per-call parameters override config ones, emitting each name once', async () => {
            const twiml = await service.connectConversationRelay(
                'example.ngrok.dev',
                fakeAssets({ voice: 'v1', parameters: [{ name: 'contextKey', value: 'sales' }, { name: 'other', value: 'x' }] }, {}),
                { contextKey: 'support' }
            );
            const xml = twiml!.toString();
            expect(count(xml, 'contextKey')).toBe(1);
            expect(xml).toContain('<Parameter name="contextKey" value="support"/>');
            expect(xml).toContain('<Parameter name="other" value="x"/>');
        });

        it('skips config entries with an empty name or value', async () => {
            const twiml = await service.connectConversationRelay(
                'example.ngrok.dev',
                fakeAssets({ voice: 'v1', parameters: [
                    { name: 'callReference', value: '' },
                    { name: 'a', value: null },
                    { name: 'b' },
                    { name: '', value: 'v' },
                ] }, {})
            );
            expect(twiml!.toString()).not.toContain('<Parameter');
        });

        it('emits no <Parameter> when there are no parameters at all', async () => {
            const twiml = await service.connectConversationRelay('example.ngrok.dev', fakeAssets({ voice: 'v1' }, {}));
            expect(twiml!.toString()).not.toContain('<Parameter');
        });

        it('tolerates a config parameters value that is not an array', async () => {
            const twiml = await service.connectConversationRelay(
                'example.ngrok.dev',
                fakeAssets({ voice: 'v1', parameters: { contextKey: 'sales' } }, {}),
                { callReference: 'r' }
            );
            const xml = twiml!.toString();
            expect(xml).toContain('<Parameter name="callReference" value="r"/>');
            expect(xml).not.toContain('contextKey');
        });
    });
});
