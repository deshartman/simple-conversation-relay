/**
 * HttpBotResponseService Tests
 *
 * fetch is injected, so no network. The fake fetch honours the abort signal
 * like the real one, and can be held open to test timeouts and interrupts.
 */

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { HttpBotResponseService, type HttpBotOptions } from '../../../src/services/HttpBotResponseService.js';
import type { ResponseHandler } from '../../../src/interfaces/ResponseService.js';

function jsonResponse(body: unknown, init: ResponseInit = {}): Response {
    return new Response(JSON.stringify(body), {
        status: 200,
        headers: { 'content-type': 'application/json' },
        ...init,
    });
}

/** A fetch that stays pending until `resolve` is called, rejecting on abort. */
function pendingFetch() {
    let resolve!: (r: Response) => void;
    let signal!: AbortSignal;
    const fn = vi.fn((_url: any, init?: RequestInit) => {
        signal = init!.signal!;
        return new Promise<Response>((res, rej) => {
            resolve = res;
            signal.addEventListener('abort', () => rej(new DOMException('aborted', 'AbortError')));
        });
    });
    return { fn, resolve: (r: Response) => resolve(r), signal: () => signal };
}

describe('HttpBotResponseService', () => {
    let content: ReturnType<typeof vi.fn>;
    let error: ReturnType<typeof vi.fn>;
    let toolResult: ReturnType<typeof vi.fn>;
    let handler: ResponseHandler;

    const make = (fetchImpl: any, extra: Partial<HttpBotOptions> = {}) => {
        const service = new HttpBotResponseService({
            url: 'http://bot.test/chat?secret=1',
            timeoutMs: 1000,
            errorMessage: 'Sorry.',
            fetchImpl,
            ...extra,
        });
        service.createResponseHandler(handler);
        return service;
    };

    beforeEach(() => {
        content = vi.fn();
        error = vi.fn();
        toolResult = vi.fn();
        handler = { content, error, toolResult, callSid: vi.fn() } as any;
        vi.spyOn(console, 'log').mockImplementation(() => {});
        vi.spyOn(console, 'error').mockImplementation(() => {});
    });

    afterEach(() => {
        vi.useRealTimers();
        vi.restoreAllMocks();
    });

    describe('prompt', () => {
        it('POSTs {sessionId: callSid, text} and speaks the reply as one last token', async () => {
            const fetchImpl = vi.fn(async () => jsonResponse({ text: 'Your balance is 42.' }));
            const service = make(fetchImpl);

            await service.handleEvent({ type: 'setup', setup: { callSid: 'CA123' }, parameters: {} });
            await service.handleEvent({ type: 'prompt', text: 'balance?' });

            expect(fetchImpl).toHaveBeenCalledTimes(1);
            const [url, init] = fetchImpl.mock.calls[0] as any[];
            expect(url).toBe('http://bot.test/chat?secret=1');
            expect(init.method).toBe('POST');
            expect(init.headers['Content-Type']).toBe('application/json');
            expect(JSON.parse(init.body)).toEqual({ sessionId: 'CA123', text: 'balance?' });
            expect(content).toHaveBeenCalledTimes(1);
            expect(content).toHaveBeenCalledWith({ type: 'text', token: 'Your balance is 42.', last: true });
            expect(error).not.toHaveBeenCalled();
            expect(toolResult).not.toHaveBeenCalled();
        });

        it('speaks a text/plain reply verbatim', async () => {
            const service = make(vi.fn(async () =>
                new Response('plain reply', { headers: { 'content-type': 'text/plain' } })));

            await service.handleEvent({ type: 'prompt', text: 'hi' });

            expect(content).toHaveBeenCalledWith({ type: 'text', token: 'plain reply', last: true });
        });

        it('still sends last:true for an empty reply', async () => {
            const service = make(vi.fn(async () => jsonResponse({ text: '' })));

            await service.handleEvent({ type: 'prompt', text: 'hi' });

            expect(content).toHaveBeenCalledTimes(1);
            expect(content).toHaveBeenCalledWith({ type: 'text', token: '', last: true });
            expect(error).not.toHaveBeenCalled();
        });

        it('sends a configured auth header, and none otherwise', async () => {
            const withAuth = vi.fn(async () => jsonResponse({ text: 'ok' }));
            await make(withAuth, { authHeaderName: 'X-Api-Key', authHeaderValue: 'abc' })
                .handleEvent({ type: 'prompt', text: 'hi' });
            expect((withAuth.mock.calls[0] as any[])[1].headers['X-Api-Key']).toBe('abc');

            const defaultName = vi.fn(async () => jsonResponse({ text: 'ok' }));
            await make(defaultName, { authHeaderValue: 'Bearer t' })
                .handleEvent({ type: 'prompt', text: 'hi' });
            expect((defaultName.mock.calls[0] as any[])[1].headers.Authorization).toBe('Bearer t');

            const noAuth = vi.fn(async () => jsonResponse({ text: 'ok' }));
            await make(noAuth).handleEvent({ type: 'prompt', text: 'hi' });
            expect(Object.keys((noAuth.mock.calls[0] as any[])[1].headers)).not.toContain('Authorization');
        });

        it('never logs the auth value or the URL query string', async () => {
            const service = make(vi.fn(async () => new Response('nope', { status: 500 })),
                { authHeaderValue: 'Bearer supersecret' });

            await service.handleEvent({ type: 'setup', setup: { callSid: 'CA1' }, parameters: {} });
            await service.handleEvent({ type: 'prompt', text: 'hi' });

            const logged = [...(console.log as any).mock.calls, ...(console.error as any).mock.calls]
                .flat().join('\n');
            expect(logged).not.toContain('supersecret');
            expect(logged).not.toContain('secret=1');
        });
    });

    describe('other events', () => {
        it('setup, dtmf, status and context make no request and speak nothing', async () => {
            const fetchImpl = vi.fn();
            const service = make(fetchImpl);

            await service.handleEvent({ type: 'setup', setup: { callSid: 'CA1' }, parameters: {} });
            await service.handleEvent({ type: 'dtmf', digit: '1' });
            await service.handleEvent({ type: 'status', status: {} });
            await service.handleEvent({ type: 'context', key: 'other' });

            expect(fetchImpl).not.toHaveBeenCalled();
            expect(content).not.toHaveBeenCalled();
            expect(error).not.toHaveBeenCalled();
        });
    });

    describe('failures', () => {
        it('times out: aborts, speaks the fallback once, reports the error', async () => {
            vi.useFakeTimers();
            const bot = pendingFetch();
            const service = make(bot.fn, { timeoutMs: 500 });

            const p = service.handleEvent({ type: 'prompt', text: 'slow' });
            await vi.advanceTimersByTimeAsync(500);
            await p;

            expect(bot.signal().aborted).toBe(true);
            expect(content).toHaveBeenCalledTimes(1);
            expect(content).toHaveBeenCalledWith({ type: 'text', token: 'Sorry.', last: true });
            expect(error).toHaveBeenCalledTimes(1);
            expect(error.mock.calls[0][0].message).toMatch(/500ms/);
        });

        it.each([
            ['non-2xx', () => new Response('boom', { status: 503 })],
            ['malformed JSON', () => new Response('{nope', { headers: { 'content-type': 'application/json' } })],
            ['unusable content-type', () => new Response('<html/>', { headers: { 'content-type': 'text/html' } })],
            ['oversized body', () => new Response('x'.repeat(64 * 1024 + 1), { headers: { 'content-type': 'text/plain' } })],
        ])('%s speaks the fallback and reports the error without throwing', async (_name, makeRes) => {
            const service = make(vi.fn(async () => makeRes()));

            await expect(service.handleEvent({ type: 'prompt', text: 'hi' })).resolves.toBeUndefined();

            expect(content).toHaveBeenCalledWith({ type: 'text', token: 'Sorry.', last: true });
            expect(error).toHaveBeenCalledTimes(1);
        });

        it('a network error speaks the fallback', async () => {
            const service = make(vi.fn(async () => { throw new TypeError('fetch failed'); }));

            await service.handleEvent({ type: 'prompt', text: 'hi' });

            expect(content).toHaveBeenCalledWith({ type: 'text', token: 'Sorry.', last: true });
            expect(error).toHaveBeenCalledTimes(1);
        });
    });

    describe('interrupt and supersede', () => {
        it('interrupt aborts the request and emits nothing', async () => {
            const bot = pendingFetch();
            const service = make(bot.fn);

            const p = service.handleEvent({ type: 'prompt', text: 'slow' });
            await service.handleEvent({ type: 'interrupt', heard: 'par' });
            await p;

            expect(bot.signal().aborted).toBe(true);
            expect(content).not.toHaveBeenCalled();
            expect(error).not.toHaveBeenCalled();
        });

        it('retract aborts the request and emits nothing', async () => {
            const bot = pendingFetch();
            const service = make(bot.fn);

            const p = service.handleEvent({ type: 'prompt', text: 'Do you do SMS?' });
            await service.handleEvent({ type: 'retract' });
            await p;

            expect(bot.signal().aborted).toBe(true);
            expect(content).not.toHaveBeenCalled();
            expect(error).not.toHaveBeenCalled();
        });

        describe('retract then merged prompt', () => {
            const bodies = (fetchImpl: any) => fetchImpl.mock.calls.map((c: any[]) => JSON.parse(c[1].body).text);

            it('sends only the new piece', async () => {
                const first = pendingFetch();
                const fetchImpl = vi.fn((url: any, init: any) =>
                    fetchImpl.mock.calls.length === 1 ? first.fn(url, init) : Promise.resolve(jsonResponse({ text: 'ok' }))
                );
                const service = make(fetchImpl);

                const p = service.handleEvent({ type: 'prompt', text: 'Do you do SMS?' });
                await service.handleEvent({ type: 'retract' });
                await p;
                await service.handleEvent({ type: 'prompt', text: 'Do you do SMS? and voice?' });

                expect(bodies(fetchImpl)).toEqual(['Do you do SMS?', 'and voice?']);
            });

            it('sends a non-matching prompt in full, and forgets the retracted text afterwards', async () => {
                const first = pendingFetch();
                const fetchImpl = vi.fn((url: any, init: any) =>
                    fetchImpl.mock.calls.length === 1 ? first.fn(url, init) : Promise.resolve(jsonResponse({ text: 'ok' }))
                );
                const service = make(fetchImpl);

                const p = service.handleEvent({ type: 'prompt', text: 'Do you do SMS?' });
                await service.handleEvent({ type: 'retract' });
                await p;
                await service.handleEvent({ type: 'prompt', text: 'Actually, what are your hours?' });
                await service.handleEvent({ type: 'prompt', text: 'Do you do SMS? thanks' });

                expect(bodies(fetchImpl)).toEqual(['Do you do SMS?', 'Actually, what are your hours?', 'Do you do SMS? thanks']);
            });

            it('sends the full text when nothing remains after the retracted piece', async () => {
                const first = pendingFetch();
                const fetchImpl = vi.fn((url: any, init: any) =>
                    fetchImpl.mock.calls.length === 1 ? first.fn(url, init) : Promise.resolve(jsonResponse({ text: 'ok' }))
                );
                const service = make(fetchImpl);

                const p = service.handleEvent({ type: 'prompt', text: 'Hello' });
                await service.handleEvent({ type: 'retract' });
                await p;
                await service.handleEvent({ type: 'prompt', text: 'Hello' });

                expect(bodies(fetchImpl)).toEqual(['Hello', 'Hello']);
            });

            it('changes nothing when retract finds nothing in flight', async () => {
                const fetchImpl = vi.fn(async () => jsonResponse({ text: 'ok' }));
                const service = make(fetchImpl);

                await service.handleEvent({ type: 'prompt', text: 'Do you do SMS?' });
                await service.handleEvent({ type: 'retract' });
                await service.handleEvent({ type: 'prompt', text: 'Do you do SMS? and voice?' });

                expect(bodies(fetchImpl)).toEqual(['Do you do SMS?', 'Do you do SMS? and voice?']);
            });

            it('forgets the retracted text on interrupt', async () => {
                const first = pendingFetch();
                const fetchImpl = vi.fn((url: any, init: any) =>
                    fetchImpl.mock.calls.length === 1 ? first.fn(url, init) : Promise.resolve(jsonResponse({ text: 'ok' }))
                );
                const service = make(fetchImpl);

                const p = service.handleEvent({ type: 'prompt', text: 'Do you do SMS?' });
                await service.handleEvent({ type: 'retract' });
                await p;
                await service.handleEvent({ type: 'interrupt' });
                await service.handleEvent({ type: 'prompt', text: 'Do you do SMS? and voice?' });

                expect(bodies(fetchImpl)).toEqual(['Do you do SMS?', 'Do you do SMS? and voice?']);
            });
        });

        it('drops a late reply that ignores the abort', async () => {
            let resolve!: (r: Response) => void;
            const service = make(vi.fn(() => new Promise<Response>(r => { resolve = r; })));

            const p = service.handleEvent({ type: 'prompt', text: 'slow' });
            await service.handleEvent({ type: 'interrupt' });
            resolve(jsonResponse({ text: 'too late' }));
            await p;

            expect(content).not.toHaveBeenCalled();
            expect(error).not.toHaveBeenCalled();
        });

        it('only speaks the newer of two overlapping prompts', async () => {
            const replies = [pendingFetch(), pendingFetch()];
            let n = 0;
            const service = make((url: any, init: any) => replies[n++].fn(url, init));

            const first = service.handleEvent({ type: 'prompt', text: 'one' });
            const second = service.handleEvent({ type: 'prompt', text: 'two' });
            replies[1].resolve(jsonResponse({ text: 'answer two' }));
            await Promise.all([first, second]);

            expect(replies[0].signal().aborted).toBe(true);
            expect(content).toHaveBeenCalledTimes(1);
            expect(content).toHaveBeenCalledWith({ type: 'text', token: 'answer two', last: true });
            expect(error).not.toHaveBeenCalled();
        });

        it('cleanup aborts the in-flight request and drops its reply', async () => {
            const bot = pendingFetch();
            const service = make(bot.fn);

            const p = service.handleEvent({ type: 'prompt', text: 'hi' });
            service.cleanup();
            await p;

            expect(bot.signal().aborted).toBe(true);
            expect(content).not.toHaveBeenCalled();
            expect(error).not.toHaveBeenCalled();
        });
    });
});
