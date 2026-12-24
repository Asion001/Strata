import { defineConfig, devices } from '@playwright/test';

// End-to-end tests against a running Strata (see tests/e2e/README.md):
//   STRATA_E2E_URL=http://localhost:8080 STRATA_E2E_USER=admin STRATA_E2E_PASSWORD=... npx playwright test
export default defineConfig({
  testDir: 'tests/e2e',
  timeout: 60_000,
  fullyParallel: false,
  use: {
    baseURL: process.env.STRATA_E2E_URL ?? 'http://localhost:8080',
    trace: 'off'
  },
  projects: [
    // PW_CHANNEL=chrome uses an installed Google Chrome instead of the bundled build.
    // (Playwright's Chromium can't decode H.264: media runs in webkit-media.)
    { name: 'chromium', testIgnore: /media\.spec\.ts/, use: { ...devices['Desktop Chrome'], channel: process.env.PW_CHANNEL } },
    { name: 'firefox', testIgnore: /media\.spec\.ts|phone\.spec\.ts/, use: { ...devices['Desktop Firefox'] } },
    { name: 'webkit', testIgnore: /media\.spec\.ts|phone\.spec\.ts/, use: { ...devices['Desktop Safari'] } },
    // Media playback in WebKit (CI runs this next to the Chromium project).
    { name: 'webkit-media', testMatch: /media\.spec\.ts/, use: { ...devices['Desktop Safari'] } },
    // Offline (service worker, caches, upload queue) in WebKit too.
    { name: 'webkit-offline', testMatch: /offline\.spec\.ts/, use: { ...devices['Desktop Safari'] } },
    // Phones: Safari on an iPhone (the spec sets the device; Chromium runs it as
    // an Android; Firefox has no mobile mode).
    { name: 'webkit-phone', testMatch: /phone\.spec\.ts/, use: { ...devices['Desktop Safari'] } }
  ]
});
