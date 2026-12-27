import { defineConfig } from '@playwright/test'
export default defineConfig({
  testDir: '.', testMatch: 'phone-ui.spec.ts', workers: 1, timeout: 30_000,
  // The first page waits for the demo to compile.
  expect: { timeout: 15_000 },
  reporter: 'list', outputDir: '../../test-results/phone-ui',
  use: { baseURL: 'http://127.0.0.1:1441', viewport: { width: 412, height: 860 }, hasTouch: true, isMobile: true, launchOptions: process.env.PLAYWRIGHT_CHROME_EXECUTABLE ? { executablePath: process.env.PLAYWRIGHT_CHROME_EXECUTABLE } : {} },
  webServer: { command: 'npm run dev --prefix website -- --host 127.0.0.1 --port 1441 --strictPort', cwd: '../..', url: 'http://127.0.0.1:1441/demo', reuseExistingServer: true },
})
