import { defineConfig } from '@playwright/test'
// Needs the built frontend and server: npm run build && cargo build -p localrouterd
export default defineConfig({
  testDir: '.', testMatch: 'browser-ui.spec.ts', testIgnore: 'unit/**', workers: 1, timeout: 90_000,
  reporter: 'list', outputDir: '../../test-results/browser-ui',
  use: { ignoreHTTPSErrors: true, viewport: { width: 1300, height: 900 }, launchOptions: process.env.PLAYWRIGHT_CHROME_EXECUTABLE ? { executablePath: process.env.PLAYWRIGHT_CHROME_EXECUTABLE } : {} },
})
