/**
 * Global test setup file
 * Runs before all tests
 */

import { beforeEach, afterEach, vi } from 'vitest';
import path from 'node:path';

// ServerConfig.fromEnv() loads `.env.<NODE_ENV>` by relative path, and several
// tests leave NODE_ENV unset or 'dev', so they would read the developer's real
// server/.env.dev. Skip those relative env-file loads; absolute paths (the
// fixtures) still load.
vi.mock('dotenv', async (importOriginal) => {
    const actual = await importOriginal<typeof import('dotenv')>();
    const config: typeof actual.config = (options) =>
        options?.path && !path.isAbsolute(String(options.path))
            ? { parsed: {} }
            : actual.config(options);
    return { ...actual, default: { ...actual, config }, config };
});

// Store original environment variables
const originalEnv = { ...process.env };

// Reset environment variables before each test
beforeEach(() => {
    // Restore original env vars
    process.env = { ...originalEnv };
});

// Clean up after each test
afterEach(() => {
    // Restore original env vars
    process.env = { ...originalEnv };
});
