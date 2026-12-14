// #251 — project terminal tabs against a real daemon (see daemon.setup.ts):
// real PTYs, the real `ccteam-term.v1` socket, real REST. Only the session
// layer is stubbed (no agent vendor runs in the sandbox): two sessions in
// project `ccteam`, one in `other`, so a session page — where the workspace
// lives — can be shown.

import fs from "node:fs";
import { expect, test, type BrowserContext, type Page } from "@playwright/test";

import type { TerminalE2E } from "./daemon.setup";

test.describe.configure({ mode: "serial" });

const env = (): TerminalE2E => JSON.parse(process.env.CCTEAM_TERM_E2E ?? "{}") as TerminalE2E;

const session = (sid: string, project: string) => ({
  sid,
  project,
  role: "",
  vendor: "claude",
  permission_mode: "skip",
  protocol: "stream-json",
  host: "local",
  current: false,
  status: "idle",
  residency: "resident",
  title: `title ${sid}`,
});

const SESSIONS: Record<string, unknown[]> = {
  ccteam: [session("s1", "ccteam"), session("s2", "ccteam")],
  other: [session("s3", "other")],
};

async function signIn(context: BrowserContext, baseURL: string) {
  await context.addCookies([{ name: "ccteam_token", value: env().token, url: baseURL }]);
}

async function stubSessions(page: Page) {
  await page.route(/\/api\/v1\/projects\/([^/]+)\/sessions$/, (route) => {
    const slug = /projects\/([^/]+)\/sessions$/.exec(route.request().url())![1]!;
    return route.fulfill({ json: SESSIONS[slug] ?? [] });
  });
  await page.route(/\/api\/v1\/projects\/[^/]+\/sessions\/history/, (route) => route.fulfill({ json: [] }));
  await page.route(/\/api\/v1\/sessions\/s\d+(\?.*)?$/, (route) => {
    const sid = /sessions\/(s\d+)/.exec(route.request().url())![1];
    return route.fulfill({ json: { sid, events: [] } });
  });
  await page.route(/\/api\/v1\/sessions\/s\d+\/status/, (route) =>
    route.fulfill({ json: { sid: "s1", model: null, effort: null, context: null, status_line: null } }),
  );
  await page.route(/\/api\/v1\/sessions\/s\d+\/scheduled/, (route) => route.fulfill({ json: [] }));
  await page.route(/\/api\/v1\/sessions\/s\d+\/(events|stream)/, (route) =>
    route.fulfill({ status: 200, headers: { "content-type": "text/event-stream" }, body: "\n" }),
  );
  await page.route(/\/sse\//, (route) =>
    route.fulfill({ status: 200, headers: { "content-type": "text/event-stream" }, body: "\n" }),
  );
}

async function openSession(page: Page, sid: string) {
  await stubSessions(page);
  await page.goto(`/app/chat/s/${sid}`);
  await expect(page.getByTestId("conversation-view")).toBeVisible();
}

/** Client-side switch (the page — and its terminals — stay). */
async function pickSession(page: Page, sid: string) {
  await page.locator(`.srow[title^="${sid} ·"]`).first().click();
  await expect(page.getByTestId("conv-title")).toHaveText(`title ${sid}`);
}

interface Listed {
  tid: string;
  title: string | null;
  status: string;
  connected_clients: number;
}

async function listed(page: Page): Promise<Listed[]> {
  const res = await page.request.get("/api/v1/terminals");
  expect(res.ok()).toBe(true);
  return ((await res.json()) as { terminals: Listed[] }).terminals;
}

/** The terminal pane on screen and its tid. */
async function visibleTerminal(page: Page): Promise<{ tid: string; text: () => Promise<string> }> {
  const pane = page.locator('.ws-pane-terminal:not([hidden]) [data-testid^="terminal-pane-"]');
  await expect(pane).toBeVisible();
  const tid = (await pane.getAttribute("data-testid"))!.replace("terminal-pane-", "");
  return { tid, text: () => pane.locator(".wterm .term-grid").innerText() };
}

async function shellReady(page: Page) {
  const terminal = await visibleTerminal(page);
  await expect.poll(terminal.text, { timeout: 15000 }).toMatch(/\$\s*$/m);
  return terminal;
}

async function run(page: Page, command: string) {
  await page.keyboard.type(command);
  await page.keyboard.press("Enter");
}

const terminalFocused = (page: Page) =>
  page.evaluate(() => !!document.activeElement?.closest("[data-terminal-view]"));

/** The header button: this project's last-used terminal (or a new one). */
async function showTerminal(page: Page) {
  await page.getByTestId("terminal-toggle").click();
  const terminal = await shellReady(page);
  await expect.poll(() => terminalFocused(page)).toBe(true);
  // A page closed by the previous test may still hold control for a moment.
  await expect(page.getByTestId("terminal-readonly")).toHaveCount(0);
  return terminal;
}

test("the header button opens a project terminal; 你好 round-trips; Ctrl+` cycles", async ({ page, context, baseURL }) => {
  await signIn(context, baseURL!);
  await openSession(page, "s1");
  expect(await listed(page)).toEqual([]);
  const terminal = await showTerminal(page);
  // Default title: the directory the shell reports (OSC 7) — the project root.
  await expect(page.getByTestId(`ws-tab-terminal-${terminal.tid}`)).toHaveText("ccteam");

  await run(page, "echo 你好");
  await expect.poll(async () => ((await terminal.text()).match(/你好/g) ?? []).length).toBeGreaterThanOrEqual(2);

  // Focused → collapse and back to the chat composer.
  await page.keyboard.press("Control+Backquote");
  await expect(page.getByTestId("workspace-host")).toHaveClass(/workspace-closed/);
  await expect(page.getByTestId("composer-textarea")).toBeFocused();
  // Not visible → open and focus.
  await page.keyboard.press("Control+Backquote");
  await expect(page.getByTestId("workspace-host")).not.toHaveClass(/workspace-closed/);
  await expect.poll(() => terminalFocused(page)).toBe(true);
  // Visible but not focused → focus.
  await page.getByTestId("composer-textarea").focus();
  await page.keyboard.press("Control+Backquote");
  await expect(page.getByTestId("workspace-host")).not.toHaveClass(/workspace-closed/);
  await expect.poll(() => terminalFocused(page)).toBe(true);
  // Keys typed in the terminal stay there: Escape does not close the workspace.
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("workspace-host")).not.toHaveClass(/workspace-closed/);
  // (readline took that ESC as a Meta prefix: clear it for the next test.)
  await page.keyboard.press("Control+C");
});

test("ANSI colours use the terminal palette, not black", async ({ page, context, baseURL }) => {
  await signIn(context, baseURL!);
  await openSession(page, "s1");
  await showTerminal(page);
  // The command line shows `GREEN$((1+1))X`; only the output reads GREEN2X.
  await run(page, "printf '\\033[32m%s \\033[1;34m%s\\033[0m\\n' GREEN$((1+1))X BLUE$((1+1))X");
  const colourOf = (word: string) =>
    page.evaluate((needle) => {
      const grid = document.querySelector('.ws-pane-terminal:not([hidden]) .wterm .term-grid');
      if (!grid) return null;
      const walker = document.createTreeWalker(grid, NodeFilter.SHOW_TEXT);
      for (let n = walker.nextNode(); n; n = walker.nextNode()) {
        if (n.textContent?.includes(needle)) return getComputedStyle(n.parentElement!).color;
      }
      return null;
    }, word);
  // The palette set in terminalView.ts: green #4ade80, blue #60a5fa.
  await expect.poll(() => colourOf("GREEN2X"), { timeout: 15000 }).toBe("rgb(74, 222, 128)");
  await expect.poll(() => colourOf("BLUE2X")).toBe("rgb(96, 165, 250)");
  await page.keyboard.press("Control+C");
});

test("output longer than the pane scrolls without resizing the terminal", async ({ page, context, baseURL }) => {
  await page.addInitScript(() => {
    const sent: string[] = [];
    (window as unknown as { sentControl: string[] }).sentControl = sent;
    const send = WebSocket.prototype.send;
    WebSocket.prototype.send = function (this: WebSocket, data: unknown) {
      if (typeof data === "string") sent.push(data);
      return (send as (d: unknown) => void).call(this, data);
    } as typeof send;
  });
  await signIn(context, baseURL!);
  await openSession(page, "s1");
  const terminal = await showTerminal(page);
  await page.evaluate(() => {
    (window as unknown as { sentControl: string[] }).sentControl.length = 0;
  });
  // Scrollback appears: a space-taking scrollbar must not cost a column.
  await run(page, "for i in $(seq 1 200); do echo line $i; done");
  await expect.poll(terminal.text, { timeout: 15000 }).toMatch(/line 200\s*\n.*\$\s*$/s);
  await page.waitForTimeout(1500);
  const resizes = await page.evaluate(() =>
    (window as unknown as { sentControl: string[] }).sentControl.filter((s) => s.includes('"resize"')),
  );
  expect(resizes).toEqual([]);
  await page.keyboard.press("Control+C");
});

test("+ opens a second shell with a de-duplicated title; rename sticks; × kills", async ({ page, context, baseURL }) => {
  await signIn(context, baseURL!);
  await openSession(page, "s1");
  const first = await showTerminal(page);
  await page.getByTestId("ws-new-terminal").click();
  await expect.poll(async () => (await visibleTerminal(page)).tid).not.toBe(first.tid);
  const second = await shellReady(page);
  await expect(page.getByTestId(`ws-tab-terminal-${second.tid}`)).toHaveText("ccteam 2");

  await page.getByTestId(`ws-tab-terminal-${first.tid}`).dblclick();
  const field = page.getByRole("textbox", { name: "重命名终端" });
  await field.fill("build");
  await field.press("Enter");
  await expect(page.getByTestId(`ws-tab-terminal-${first.tid}`)).toHaveText("build");
  await expect.poll(async () => (await listed(page)).find((t) => t.tid === first.tid)?.title).toBe("build");

  await page.getByTestId(`ws-tab-terminal-${second.tid}`).click();
  await run(page, "sleep 1000");
  await page.getByTestId(`ws-close-terminal-${second.tid}`).click();
  await expect(page.getByTestId(`ws-tab-terminal-${second.tid}`)).toHaveCount(0);
  await expect.poll(async () => (await listed(page)).map((t) => t.tid)).not.toContain(second.tid);
});

test("a reload reattaches to the same shell with its output", async ({ page, context, baseURL }) => {
  await signIn(context, baseURL!);
  await openSession(page, "s1");
  const before = await showTerminal(page);
  await run(page, "echo marker-$((40+2))");
  await expect.poll(before.text).toContain("marker-42");

  await page.reload();
  await expect(page.getByTestId("conversation-view")).toBeVisible();
  const after = await visibleTerminal(page);
  expect(after.tid).toBe(before.tid);
  await expect(page.getByTestId(`ws-tab-terminal-${after.tid}`)).toHaveText("build");
  await expect.poll(after.text, { timeout: 15000 }).toContain("marker-42");
});

test("collapse, session and project switches keep the same running shell", async ({ page, context, baseURL }) => {
  await signIn(context, baseURL!);
  await openSession(page, "s1");
  const terminal = await showTerminal(page);
  await run(page, "for i in $(seq 1 100000); do echo tick-$i; sleep 0.2; done");
  const lastTick = async () => Math.max(0, ...[...(await terminal.text()).matchAll(/tick-(\d+)/g)].map((m) => Number(m[1])));
  await expect.poll(lastTick).toBeGreaterThan(2);

  await page.getByTestId("ws-collapse").click();
  await expect(page.getByTestId("workspace-host")).toHaveClass(/workspace-closed/);
  await page.getByTestId("terminal-toggle").click();
  expect((await visibleTerminal(page)).tid).toBe(terminal.tid);

  await pickSession(page, "s2");
  await expect(page.getByTestId(`ws-tab-terminal-${terminal.tid}`)).toBeVisible();

  const mark = await lastTick();
  await pickSession(page, "s3");
  await expect(page.getByTestId(`ws-tab-terminal-${terminal.tid}`)).toHaveCount(0);
  // Still attached while another project is on screen (no grace running).
  const live = (await listed(page)).find((t) => t.tid === terminal.tid)!;
  expect(live.connected_clients).toBeGreaterThanOrEqual(1);
  await page.waitForTimeout(1200);

  await pickSession(page, "s1");
  const back = await visibleTerminal(page);
  expect(back.tid).toBe(terminal.tid);
  // The loop kept running (and its output kept arriving) the whole time.
  await expect.poll(lastTick).toBeGreaterThan(mark + 5);
  await page.locator(".ws-pane-terminal:not([hidden]) .wterm").click();
  await page.keyboard.press("Control+C");
});

test("a second page is read-only until it takes over", async ({ page, context, baseURL }) => {
  await signIn(context, baseURL!);
  await openSession(page, "s1");
  const mine = await showTerminal(page);
  await run(page, "clear");

  const other = await context.newPage();
  await openSession(other, "s1");
  const theirs = await visibleTerminal(other);
  expect(theirs.tid).toBe(mine.tid);
  await expect(other.getByTestId("terminal-readonly")).toBeVisible();
  await expect(page.getByTestId("terminal-readonly")).toHaveCount(0);

  await other.getByTestId("terminal-takeover").click();
  await expect(page.getByTestId("terminal-readonly")).toBeVisible();
  await expect(other.getByTestId("terminal-readonly")).toHaveCount(0);
  await other.locator(".ws-pane-terminal:not([hidden]) .wterm").click();
  await run(other, "echo from-$((1+1))-pages");
  await expect.poll(mine.text).toContain("from-2-pages");

  // The first page typing now changes nothing on the server.
  await page.locator(".ws-pane-terminal:not([hidden]) .wterm").click();
  await run(page, "echo ignored-$((3+4))");
  await page.waitForTimeout(800);
  expect(await theirs.text()).not.toContain("ignored-7");
  await page.getByTestId("terminal-takeover").click();
  await expect(page.getByTestId("terminal-readonly")).toHaveCount(0);
  await other.close();
});

test("a terminal opened on another page is attached here too (no grace while this page is open)", async ({ page, context, baseURL, browser }) => {
  await signIn(context, baseURL!);
  await openSession(page, "s1");
  const before = (await listed(page)).map((t) => t.tid);

  const elsewhere = await browser.newContext();
  await signIn(elsewhere, baseURL!);
  const other = await elsewhere.newPage();
  await openSession(other, "s1");
  await other.getByTestId("terminal-toggle").click();
  const created = await shellReady(other);
  if (before.includes(created.tid)) {
    // The header button reused an existing shell: open a fresh one.
    await other.getByTestId("ws-new-terminal").click();
  }
  let fresh: string | undefined;
  await expect
    .poll(async () => (fresh = (await listed(other)).map((t) => t.tid).find((tid) => !before.includes(tid))))
    .toBeDefined();

  // This page learns of it on its next re-list (timer / focus / shown again).
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.getByTestId(`ws-tab-terminal-${fresh}`)).toHaveCount(1);
  await elsewhere.close();
  await expect.poll(async () => (await listed(page)).find((t) => t.tid === fresh)?.connected_clients).toBe(1);
  expect((await page.request.delete(`/api/v1/projects/ccteam/terminals/${fresh}`)).ok()).toBe(true);
});

test("phone: the terminal opens as a full-screen overlay with a key strip", async ({ browser, baseURL }) => {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  await signIn(context, baseURL!);
  const page = await context.newPage();
  await openSession(page, "s1");
  await expect(page.getByTestId("workspace-host")).toHaveClass(/workspace-closed/);
  await page.getByTestId("terminal-toggle").click();
  const workspace = page.getByTestId("right-workspace");
  await expect(workspace).toBeVisible();
  const box = (await workspace.boundingBox())!;
  expect(box.width).toBeGreaterThanOrEqual(380);
  await expect(page.locator('.ws-pane-terminal:not([hidden]) [data-testid="terminal-keys"]')).toBeVisible();
  const terminal = await shellReady(page);
  await expect.poll(() => terminalFocused(page)).toBe(true);
  await run(page, "echo phone-$((5+5))");
  await expect.poll(terminal.text).toContain("phone-10");

  await page.getByTestId("ws-collapse").click();
  await expect(page.getByTestId("workspace-host")).toHaveClass(/workspace-closed/);
  await expect(page.getByTestId("composer-textarea")).toBeVisible();
  await context.close();
});

test("terminals turned off: every terminal entry disappears", async ({ page, context, baseURL }) => {
  const { configPath } = env();
  await signIn(context, baseURL!);
  // The same file holds the project catalog: flip only the terminal switch.
  const setTerminals = (on: boolean) =>
    fs.writeFileSync(configPath, fs.readFileSync(configPath, "utf8").replace(/(terminal:\n\s+enabled: )\w+/, `$1${on}`));
  setTerminals(false);
  try {
    await expect
      .poll(async () => ((await (await page.request.get("/api/v1/capabilities")).json()) as { terminal: { enabled: boolean } }).terminal.enabled, { timeout: 20000 })
      .toBe(false);
    await openSession(page, "s1");
    await expect(page.getByTestId("files-toggle")).toBeVisible();
    await expect(page.getByTestId("terminal-toggle")).toHaveCount(0);
    await page.getByTestId("files-toggle").click();
    await expect(page.getByTestId("ws-new-terminal")).toHaveCount(0);
    await expect(page.locator('[data-testid^="ws-tab-terminal-"]')).toHaveCount(0);
    await page.keyboard.press("Control+Backquote");
    await expect(page.locator(".ws-pane-terminal")).toHaveCount(0);
  } finally {
    setTerminals(true);
  }
});
