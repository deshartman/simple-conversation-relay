import { describe, it, expect } from 'vitest';
import { buildRequest, parseReply } from '../../../src/services/HttpBotService.js';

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
