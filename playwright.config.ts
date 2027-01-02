import { defineConfig } from '@playwright/test';
import fs from 'node:fs';

const RELAY_PORT = Number(process.env.E2E_RELAY_PORT || 17777);
const CONTROL_PORT = Number(process.env.E2E_CONTROL_PORT || 17778);
const WEB_PORT = Number(process.env.E2E_WEB_PORT || 14173);

const systemChrome = [
  process.env.PLAYWRIGHT_CHROME_PATH,
  '/usr/bin/google-chrome',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
].find((p) => p && fs.existsSync(p));

export default defineConfig({
  testDir: './e2e',
  testMatch: '*.spec.ts',
  fullyParallel: false,
  workers: 1,
  retries: process.env.CI ? 1 : 0,
  timeout: 45_000,
  expect: {
    timeout: 15_000,
  },
  reporter: process.env.CI ? [['github'], ['html', { open: 'never' }]] : [['list']],
  use: {
    baseURL: `http://127.0.0.1:${WEB_PORT}`,
    trace: 'on-first-retry',
    screenshot: 'only-on-failure',
    launchOptions: systemChrome
      ? { executablePath: systemChrome, args: ['--no-sandbox', '--disable-gpu'] }
      : { args: ['--no-sandbox'] },
  },
  webServer: [
    {
      command: `./target/debug/examples/e2e_relay --relay-port ${RELAY_PORT} --control-port ${CONTROL_PORT}`,
      url: `http://127.0.0.1:${CONTROL_PORT}/health`,
      reuseExistingServer: !process.env.CI,
      timeout: 30_000,
    },
    {
      command: `node e2e/static-server.mjs --port ${WEB_PORT}`,
      url: `http://127.0.0.1:${WEB_PORT}/index.html`,
      reuseExistingServer: !process.env.CI,
      timeout: 15_000,
    },
  ],
});
