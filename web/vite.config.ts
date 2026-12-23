import { sveltekit } from '@sveltejs/kit/vite';
import tailwindcss from '@tailwindcss/vite';
import { defineConfig } from 'vitest/config';

export default defineConfig({
  plugins: [tailwindcss(), sveltekit()],
  server: {
    proxy: {
      '/api': { target: 'http://localhost:8080', ws: true },
      // What the phone apps use. (An object, not just the address: that keeps
      // the Host they used, which they are sent back to.)
      '^/(status\\.php|index\\.php|remote\\.php|ocs|login/v2)': { target: 'http://localhost:8080' }
    }
  },
  // Component tests mount the client build of Svelte (in jsdom).
  resolve: process.env.VITEST ? { conditions: ['browser'] } : undefined,
  test: {
    include: ['src/**/*.test.ts'],
    // The offline queue and cache hold users' data: fully covered, always.
    coverage: {
      provider: 'v8',
      // Everything is measured (and reported to Codecov as lcov); the
      // offline queue and cache must stay at 100%.
      include: ['src/**/*.{ts,svelte}'],
      exclude: ['src/**/*.test.ts', 'src/lib/openapi.d.ts', 'src/lib/testing/**'],
      reporter: ['text-summary', 'lcov'],
      thresholds: {
        'src/lib/offline/{queue,jobs,recent,lru,idb,range}.ts': { statements: 100, branches: 100, functions: 100, lines: 100 },
        'src/lib/components/files/transfer.ts': { statements: 100, branches: 100, functions: 100, lines: 100 }
      }
    }
  }
});
