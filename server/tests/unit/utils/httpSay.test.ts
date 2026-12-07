import { describe, it, expect } from 'vitest';
import { sayForHttpReply } from '../../../src/utils/httpSay.js';

describe('sayForHttpReply', () => {
    it('appends a non-empty say with a leading space and reports it spoken', () => {
        expect(sayForHttpReply({ type: 'say', text: "Here's your balance." })).toEqual({
            append: " Here's your balance.",
            outcome: { applied: true, terminal: false, spoken: true },
        });
    });

    it('leaves an empty or whitespace-only say unhandled', () => {
        expect(sayForHttpReply({ type: 'say', text: '' })).toBeUndefined();
        expect(sayForHttpReply({ type: 'say', text: '  ' })).toBeUndefined();
    });

    it('leaves other actions and a missing action unhandled', () => {
        expect(sayForHttpReply({ type: 'endCall' })).toBeUndefined();
        expect(sayForHttpReply(undefined)).toBeUndefined();
    });
});
