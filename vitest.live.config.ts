import { defineConfig } from 'vitest/config';

/**
 * Live tests: real network calls and a real ffmpeg. Kept out of the default
 * suite so `npm test` stays hermetic. Run with `npm run test:live`.
 */
export default defineConfig({
  test: {
    include: ['live/**/*.test.ts'],
    environment: 'node',
    testTimeout: 60_000,
    hookTimeout: 60_000,
  },
});
