import { defineConfig, devices } from '@playwright/test';

/**
 * Playwright E2E test configuration for Clarity Planner.
 *
 * Runs the browser specs in ./tests against the Next.js app in
 * "../refactor code" (the PlanningCoach UI; the Dioxus UI was removed).
 * The webServer starts the app with `pnpm dev` (next dev --turbo) on
 * port 8082.
 */
export default defineConfig({
  testDir: './tests',
  fullyParallel: false,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 2 : 0,
  workers: 1,

  reporter: [
    ['html', { outputFolder: 'playwright-report' }],
    ['list'],
  ],

  use: {
    baseURL: 'http://localhost:8082',
    trace: 'on-first-retry',
    screenshot: 'only-on-failure',
    video: 'retain-on-failure',
  },

  projects: [
    {
      name: 'chromium',
      use: { ...devices['Desktop Chrome'] },
    },
  ],

  webServer: {
    command: 'cd "../refactor code" && pnpm dev -p 8082',
    url: 'http://localhost:8082',
    reuseExistingServer: !process.env.CI,
    timeout: 120 * 1000,
  },
});