/**
 * The `/conversation` HTTP route has no call to speak a `say` action, so its
 * text goes into the reply instead. Kept out of server.ts (which starts the
 * server on import) so it can be unit-tested.
 */

import type { ActionOutcome, CallAction } from '../interfaces/ResponseService.js';

/**
 * For a non-empty `say`, the text to append to the HTTP reply (with the same
 * leading space the transport uses) and the spoken outcome. Anything else
 * returns undefined, leaving the action unhandled.
 */
export function sayForHttpReply(
    action: CallAction | undefined
): { append: string; outcome: ActionOutcome } | undefined {
    if (action?.type === 'say' && action.text.trim()) {
        return { append: ` ${action.text}`, outcome: { applied: true, terminal: false, spoken: true } };
    }
    return undefined;
}
