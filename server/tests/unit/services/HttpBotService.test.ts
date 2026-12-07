import { describe, it, expect, vi } from 'vitest';
import { HttpBotService, buildRequest, parseReply } from '../../../src/services/HttpBotService.js';

describe('HttpBotService wire format', () => {
    it('buildRequest sends {sessionId, text} as JSON', () => {
        const { body, headers } = buildRequest('CA123', 'hello');

        expect(JSON.parse(body)).toEqual({ sessionId: 'CA123', text: 'hello' });
        expect(headers['Content-Type']).toBe('application/json');
    });

    describe('parseReply', () => {
        it.each([
            ['json text', '{"text":"hi"}', 'application/json', 'hi'],
            ['json with charset and extra fields', '{"text":"hi","x":1}', 'application/json; charset=utf-8', 'hi'],
            ['json empty text', '{"text":""}', 'application/json', ''],
            ['json without text', '{"foo":"bar"}', 'application/json', ''],
            ['json non-string text', '{"text":5}', 'application/json', ''],
            ['json array', '[1,2]', 'application/json', ''],
            ['plain text', 'hello there', 'text/plain', 'hello there'],
            ['plain text with charset', 'hello', 'text/plain; charset=utf-8', 'hello'],
        ])('%s', (_name, body, type, expected) => {
            expect(parseReply(body, type)).toBe(expected);
        });

        it.each([
            ['malformed json', '{nope', 'application/json'],
            ['empty plain text', '', 'text/plain'],
            ['html', '<html/>', 'text/html'],
            ['no content-type', 'hi', null],
        ])('throws on %s', (_name, body, type) => {
            expect(() => parseReply(body, type)).toThrow();
        });
    });
});

describe('HttpBotService reply size limit', () => {
    const LIMIT = 64 * 1024;
    const ask = (res: Response) =>
        new HttpBotService({ url: 'http://bot.test', timeoutMs: 1000, fetchImpl: vi.fn(async () => res) as any })
            .ask('CA1', 'hi');
    const plain = { 'content-type': 'text/plain' };

    it('accepts a body of exactly the limit', async () => {
        await expect(ask(new Response('x'.repeat(LIMIT), { headers: plain }))).resolves.toHaveLength(LIMIT);
    });

    it('rejects a body one byte over the limit', async () => {
        await expect(ask(new Response('x'.repeat(LIMIT + 1), { headers: plain }))).rejects.toThrow('Bot reply too large');
    });

    it('measures bytes, not characters: multi-byte text under the char limit but over the byte limit', async () => {
        const body = '\u00e9'.repeat(LIMIT / 2 + 1); // 32769 chars, 65538 bytes
        await expect(ask(new Response(body, { headers: plain }))).rejects.toThrow('Bot reply too large');
    });

    it('rejects early on a too-large Content-Length without reading the body', async () => {
        let pulls = 0;
        const stream = new ReadableStream<Uint8Array>({ pull() { pulls++; } }, { highWaterMark: 0 });
        const res = new Response(stream, { headers: { ...plain, 'content-length': String(LIMIT + 1) } });
        await expect(ask(res)).rejects.toThrow('Bot reply too large');
        expect(pulls).toBe(0);
    });

    it('stops reading an unbounded stream once the limit is passed', async () => {
        let pulls = 0;
        let cancelled = false;
        const stream = new ReadableStream<Uint8Array>({
            pull(controller) {
                pulls++;
                controller.enqueue(new Uint8Array(16 * 1024).fill(120));
            },
            cancel() { cancelled = true; },
        });
        await expect(ask(new Response(stream, { headers: plain }))).rejects.toThrow('Bot reply too large');
        expect(cancelled).toBe(true);
        expect(pulls).toBeLessThan(10);
    });
});
