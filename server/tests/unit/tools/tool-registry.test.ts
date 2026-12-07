import { describe, it, expect } from 'vitest';
import { ToolRegistry } from '../../../src/tools/tool-registry.js';
import { defineTool } from '../../../src/tools/define-tool.js';

const handler = () => ({ success: true, message: 'ok' });

describe('ToolRegistry.listForAnthropic', () => {
    it('returns [] for an empty registry', () => {
        expect(new ToolRegistry().listForAnthropic()).toEqual([]);
    });

    it('maps parameters to input_schema and sets strict only for strict tools', () => {
        const parameters = {
            type: 'object' as const,
            properties: { q: { type: 'string' } },
            required: ['q'],
            additionalProperties: false,
        };
        const registry = new ToolRegistry()
            .register(defineTool<any, any>({ name: 'loose', description: 'l', parameters, handler }))
            .register(defineTool<any, any>({ name: 'tight', description: 't', parameters, strict: true, handler }));

        expect(registry.listForAnthropic()).toEqual([
            { name: 'loose', description: 'l', input_schema: parameters },
            { name: 'tight', description: 't', input_schema: parameters, strict: true },
        ]);
    });
});
