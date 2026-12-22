// Browser tests of the web UI against a seeded daemon (see run.sh).
import { defineConfig, devices } from '@playwright/test';

export default defineConfig({
  testDir: './specs',
  // One daemon, shared state: the files run in order, one at a time.
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 60_000,
  expect: { timeout: 15_000 },
  reporter: process.env.CI ? [['list'], ['github'], ['html', { open: 'never', outputFolder: 'report' }]] : 'list',
  outputDir: 'results',
  use: {
    baseURL: process.env.RR_UI_BASE || 'http://127.0.0.1:18480',
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    // The UI follows the browser's language; the tests read English labels.
    locale: 'en-US',
  },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'], locale: 'en-US' } }],
});
