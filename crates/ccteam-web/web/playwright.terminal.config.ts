import { defineConfig } from "@playwright/test";

// #251 — project terminals end to end: a real `ccteam` daemon (CCTEAM_BIN)
// in a sandbox, the built SPA served by `vite preview` proxying to it. Kept
// out of the default config: it needs that binary and a non-loopback bind
// (see tests/terminal-e2e/daemon.setup.ts).
const previewPort = Number(process.env.CCTEAM_WEB_TEST_PORT ?? 4173);

export default defineConfig({
  testDir: "./tests/terminal-e2e",
  testMatch: ["**/*.spec.ts"],
  globalSetup: "./tests/terminal-e2e/daemon.setup.ts",
  timeout: 60000,
  workers: 1,
  fullyParallel: false,
  retries: 0,
  use: {
    baseURL: `http://127.0.0.1:${previewPort}`,
    headless: true,
    // Real (space-taking) scrollbars, as on Windows/Linux desktops: hiding
    // them (Playwright's default) masked a scrollbar-driven resize loop.
    launchOptions: { ignoreDefaultArgs: ["--hide-scrollbars"] },
    screenshot: "only-on-failure",
  },
  reporter: "list",
  projects: [{ name: "chromium", use: { browserName: "chromium" } }],
});
