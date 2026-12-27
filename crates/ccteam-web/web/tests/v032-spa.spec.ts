import { expect, test, type Page } from "@playwright/test";

// v0.8.24 Track A — browser smoke for the prototype shell:
//   `.app` = sidebar + main, four views (Home / Conversation / 工作流 / 设置),
//   Home lazy-create (session minted on the FIRST message), sidebar
//   project-grouped sessions with hover-stop, the ≤820px drawer, and the
//   token-entry gate. All backend traffic is mocked at the /api/v1 seam.

const dashboardRows = [
  {
    slug: "dev-team",
    path: "/home/u/dev-team",
    host: "local",
    host_online: true,
    team: "dev",
    kind: "workflow",
    last_event_label: "idle",
    badge_class: "badge-ok",
    badge_label: "Running",
    cost_label: "$0.42",
  },
];

const sessionRows = [
  {
    sid: "s1",
    project: "dev-team",
    role: "reviewer",
    vendor: "claude",
    permission_mode: "skip",
    current: true,
    status: "live",
    last_activity_seconds: 12,
    protocol: "stream-json",
    title: "评审登录页",
  },
];

const sessionHistory = {
  sid: "s1",
  events: [
    {
      turn_id: "t1",
      ts: "2026-06-08T00:01:00Z",
      role: "reviewer",
      user: "hello",
      assistant: "hi from history",
    },
  ],
};

/** `GET /sessions/{sid}/info` for an idle session; override what a test needs. */
function sessionInfo(over: Record<string, unknown> = {}) {
  return {
    sid: "s1",
    now: "2026-11-02T03:00:00Z",
    session: { ...sessionRows[0], host: "local", waiting_approval: false, turn_count: 7, delegation_depth: 0, residency: "resident", created_at: "2026-11-01T20:00:00Z", last_active: "2026-11-02T02:58:00Z" },
    turn: null,
    context: { used_tokens: 8000, window_tokens: 100000, pct: 8 },
    goal: null,
    stop_hook_blocks: null,
    workspace: { dir: "/repo/dev-team", git: null },
    account: null,
    tasks: null,
    environment: null,
    queue: { parked: 0, scheduled: [] },
    team: { parent: null, children: [], children_omitted: 0, descendants: 0, working: 0 },
    ...over,
  };
}

// The session info pane follows live work without a reload: a subagent, a
// workflow by phase, and the sessions this one hired — each a link to go there.
for (const width of [1360, 390]) {
  test(`session info follows running work at ${width}px`, async ({ page }, testInfo) => {
    await mockCcteamApi(page);
    await page.setViewportSize({ width, height: 1000 });
    const agent = (index: number, label: string, phase: number, state: string, extra = {}) => ({ index, label, phase, state, model: "claude-haiku-5-5", ...extra });
    const running = [
      { id: "a1", type: "subagent", agent_type: "Explore", description: "Map the session panel and everything that feeds it", background: true, owned_by_subagent: false, started_at: "2026-11-02T02:58:48Z", activity: "Running grep -rn ContextPanel", last_tool: "Bash", tokens: 48200, tool_uses: 17 },
      { id: "b1", type: "command", agent_type: "", description: "cargo test -p ccteam-harness", background: false, owned_by_subagent: true, parent_task_id: "a1", started_at: "2026-11-02T02:59:30Z" },
      { id: "w1", type: "workflow", agent_type: "", description: "Review changed files", name: "review-changes", background: true, owned_by_subagent: false, started_at: "2026-11-02T02:55:00Z", tokens: 812000, tool_uses: 96, workflow: { omitted: 0, phases: [{ index: 1, title: "Review" }, { index: 2, title: "Verify" }, { index: 3, title: "Report" }], agents: [
        agent(1, "review:bugs", 1, "done", { duration_ms: 81000, tokens: 281431, tool_uses: 53, started_at: "2026-11-02T02:55:01Z" }),
        agent(2, "review:perf", 1, "done", { duration_ms: 64000, tokens: 190000, tool_uses: 20, started_at: "2026-11-02T02:55:01Z" }),
        agent(3, "verify:bugs", 2, "progress", { tokens: 90000, tool_uses: 9, started_at: "2026-11-02T02:57:40Z", last_tool: "Read", last_tool_summary: "gateway.rs" }),
        agent(4, "verify:perf", 2, "start"),
      ] } },
    ];
    const child = (sid: string, over = {}) => ({ sid, title: "审查解析器改动", vendor: "codex", model: "gpt-6-codex", role: "", status: "working", residency: "resident", elapsed_seconds: 192, narration: "…正在核对边界条件，还剩两处", awaited: true, cost_usd: 1.42, tokens_total: 120000, last_active: "2026-11-02T02:59:00Z", ...over });
    let done = false;
    await page.route("**/api/v1/sessions/s1/context", route => route.fulfill({ json: { sid: "s1", live: false, breakdown: null } }));
    await page.route("**/api/v1/sessions/s1/info", route => route.fulfill({ json: sessionInfo({
      session: { ...sessionRows[0], host: "local", title: "重做会话信息面板", model: "claude-opus-5-6[1m]", effort: "xhigh", waiting_approval: false, status: "working", residency: "resident", turn_count: 42, cost_usd: 12.34, tokens_total: 3456000, delegation_depth: 0, created_at: "2026-11-01T20:00:00Z", last_active: "2026-11-02T02:58:00Z", resume_id: "5c364d75-d5c2-4158-93f2-495d59b302d2" },
      turn: { elapsed_seconds: 312, silent_seconds: 2, narration: "三个探针都录到了。接口定了：面板打开且有活在跑时每两秒刷新，窗口构成仍只在 turn 边界取。" },
      context: { used_tokens: 253770, window_tokens: 1000000, pct: 25.4 },
      goal: { condition: "所有门禁通过并给出截图", met: false },
      workspace: { dir: "/data/rob/tmp/ccteam-session-info", git: { branch: "session-info", ahead: 2, behind: 0, changed: 14, untracked: 4, conflicts: 0 } },
      account: { subscription: "max", five_hour_pct: 17, five_hour_resets_at: "2026-11-02T05:13:00Z", weekly_pct: 83, weekly_resets_at: "2026-11-05T03:00:00Z" },
      tasks: { running: done ? running.slice(1) : running, finished: [
        ...(done ? [{ ...running[0], outcome: "completed", ended_at: "2026-11-02T03:00:00Z", duration_ms: 74000, summary: "Found 4 call sites." }] : []),
        { id: "f1", type: "command", agent_type: "", description: "make web-check", background: true, owned_by_subagent: false, outcome: "failed", ended_at: "2026-11-02T02:50:00Z", duration_ms: 8000, summary: "exit code 1" },
      ] },
      environment: { cli_version: "2.1.358", cwd: "/data/rob/tmp/ccteam-session-info", permission_mode: "bypassPermissions", output_style: "default", fast_mode: "off", mcp_servers: [{ name: "ccteam", status: "connected" }, { name: "playwright", status: "failed" }], tools: 28, agents: 6, skills: 35, plugins: 10 },
      queue: { parked: 1, scheduled: [{ id: "d1", text: "看看 CI 跑完没有", send_at: "2026-11-02T06:00:00Z", status: "pending" }] },
      team: { parent: null, children: [child("s2"), child("s3", { title: "整理文档", vendor: "kimi", status: "idle", elapsed_seconds: null, narration: null, awaited: false, cost_usd: null }), child("s4", { title: "早先的探查", status: "idle", residency: "released", elapsed_seconds: null, narration: null, awaited: false })], children_omitted: 0, descendants: 5, working: 1, cost_usd: 18.9, tokens_total: 5200000 },
    }) }));
    await page.goto("/app/chat/s/s1");
    await page.getByTestId("ctx-toggle").click();
    const panel = page.getByTestId("context-panel");
    await expect(page.getByTestId("si-state")).toHaveText(/执行中|Working/);
    await expect(page.getByTestId("si-narration")).toContainText("三个探针");
    await expect(page.getByTestId("si-git")).toContainText("session-info");
    await expect(page.getByTestId("si-quota-week")).toContainText("83%");
    const tasks = page.getByTestId("si-tasks");
    await expect(tasks.locator('[data-testid="si-task"][data-type="subagent"]').first()).toContainText("Running grep");
    // The finished phase is folded, the one at work shows who is on it.
    await expect(tasks.getByTestId("si-phase").nth(0)).toContainText("2/2");
    await expect(tasks.getByText("verify:bugs")).toBeVisible();
    await expect(tasks.getByText("review:bugs")).toHaveCount(0);
    await expect(page.locator('[data-testid="si-mcp"][data-ok="false"]')).toContainText("playwright");
    // Nothing is wider than the pane, on a desktop split or a phone.
    expect(await panel.locator(".ctx-body").evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    await page.screenshot({ path: testInfo.outputPath(`session-info-${width}.png`) });
    // The composition sits below the live sections; its meter leads there.
    await expect(page.getByTestId("ctx-section")).not.toBeInViewport();
    await page.getByTestId("si-window").click();
    await expect(page.getByTestId("ctx-section")).toBeInViewport();
    await panel.locator(".ctx-body").evaluate(node => node.scrollTo(0, node.scrollHeight));
    await page.screenshot({ path: testInfo.outputPath(`session-info-${width}-end.png`) });
    // The poll picks up the subagent's end on its own.
    done = true;
    await expect(page.locator('[data-testid="si-finished-task"][data-outcome="completed"]')).toBeVisible({ timeout: 10_000 });
    // A child session is one click away.
    await expect(page.getByTestId("si-child")).toHaveCount(2);
    await page.getByTestId("si-child").first().getByRole("link").click();
    await expect(page).toHaveURL(/\/app\/chat\/s\/s2$/);
  });
}

for (const width of [1360, 390, 320]) {
  test(`compact header, current context and Markdown reply copy at ${width}px`, async ({ page }, testInfo) => {
    await mockCcteamApi(page);
    await page.setViewportSize({ width, height: 1000 });
    await page.addInitScript(() => {
      Object.defineProperty(navigator, "clipboard", { configurable: true, value: {
        writeText: async (value: string) => { (window as typeof window & { copiedReply?: string }).copiedReply = value; },
      } });
    });
    const raw = "## Answer\n\n**Keep Markdown** and [the link](https://example.com).\n\n```ts\nconst answer = 42;\n```\n\n| A | B |\n| - | - |\n| 1 | 2 |";
    const facts = { ...sessionRows[0], role: "", vendor: "codex", title: "一个很长的会话标题用于验证窄屏省略与工具栏布局", model: "gpt-test", host: "satellite-1", residency: "released", status: "idle", parent_sid: "s1497", delegation_depth: 2, cost_usd: 716.425, tokens_total: 9000000, last_active: "2026-11-01T22:00:00Z" };
    // The shell is deliberately stale/wrong: Context must use its own sid
    // response, including for the history-only path after a release.
    await page.route("**/api/v1/projects/dev-team/sessions", route => route.fulfill({ json: [] }));
    await page.route("**/api/v1/projects/dev-team/sessions/history", route => route.fulfill({ json: [{...facts,slug:"dev-team",host:"local",parent_sid:null,delegation_depth:0}] }));
    await page.route("**/api/v1/sessions/s1", route => route.fulfill({ json: { sid:"s1",events:[
      {turn_id:"t1",ts:"2026-11-02T01:00:00Z",role:"",user:"first",assistant:raw},
      {turn_id:"t2",ts:"2026-11-02T02:00:00Z",role:"",user:"second",assistant:"Second **response**"},
    ] } }));
    await page.route("**/api/v1/sessions/s1/status", route => route.fulfill({ json: {sid:"s1",model:"gpt-test",context:{used_tokens:8000,window_tokens:100000,pct:8},status_line:null} }));
    let reads = 0;
    await page.route("**/api/v1/sessions/s1/context", route => {
      return route.fulfill({ json: {sid:"s1",live:false,breakdown:{vendor:"codex",model:"gpt-test",captured_at:"2026-11-02T01:00:00Z",used_tokens:8000,window_tokens:100000,categories:[{id:"context_total",name:"Used context",tokens:8000,kind:"used"},{id:"free_space",name:"Free space",tokens:92000,kind:"free"}],last_request:{input_tokens:6000,cache_read_tokens:1000,cache_creation_tokens:0,output_tokens:1000,reasoning_output_tokens:200}}} });
    });
    await page.route("**/api/v1/sessions/s1/info", route => route.fulfill({ json: sessionInfo({
      session: { ...facts, project: "dev-team", waiting_approval: false, turn_count: 7, created_at: "2026-11-01T20:00:00Z", resume_id: "5c364d75-d5c2-4158-93f2-495d59b302d2", cost_usd: 716.425 + reads++ },
      team: { parent: { sid: "s1497", title: "统筹会话", vendor: "claude" }, children: [], children_omitted: 0, descendants: 0, working: 0 },
    }) }));
    await page.goto("/app/chat/s/s1");
    const head = page.locator(".conv-head");
    await expect(head.locator(".tabs")).toHaveCount(0);
    await expect(head.locator(".cost-pill")).toHaveCount(0);
    await expect(head.getByTestId("session-role")).toHaveCount(0);
    await expect(head).not.toContainText("无 role");
    await expect(page.getByTestId("ctx-toggle")).toContainText("8%");
    await expect(page.getByTestId("files-toggle")).toBeVisible();
    await expect(page.getByTestId("ctx-toggle")).toBeVisible();
    expect(await head.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    expect(await page.getByTestId("ctx-toggle").evaluate(node => node.getBoundingClientRect().height)).toBeLessThanOrEqual(44);
    if (width >= 700) {
      // Room to spare: the toggles keep their text labels.
      expect(await page.locator(".right-panel-tools").evaluate(node => node.getBoundingClientRect().width)).toBeGreaterThan(150);
    } else {
      // #246: a phone keeps the header on ONE row — the toggles go icon-only
      // (Context keeps its %) and keep their accessible names.
      const mid = async (testId: string) => {
        const box = await page.getByTestId(testId).boundingBox();
        expect(box).not.toBeNull();
        return box!.y + box!.height / 2;
      };
      expect(Math.abs((await mid("conv-title")) - (await mid("ctx-toggle")))).toBeLessThan(8);
      expect(Math.abs((await mid("conv-title")) - (await mid("files-toggle")))).toBeLessThan(8);
      await expect(page.getByTestId("files-toggle")).toHaveAccessibleName(/文件|Files/);
      await expect(page.getByTestId("ctx-toggle")).toHaveAccessibleName(/会话信息|session info/i);
    }
    const copies = page.getByTestId("reply-copy");
    await expect(copies).toHaveCount(2);
    await copies.first().click();
    expect(await page.evaluate(() => (window as typeof window & { copiedReply?: string }).copiedReply)).toBe(raw);
    await expect(page.locator(".reply-copy-feedback").first()).toHaveText(/已复制|Copied/);
    await copies.last().click();
    expect(await page.evaluate(() => (window as typeof window & { copiedReply?: string }).copiedReply)).toBe("Second **response**");
    await page.evaluate(() => {
      Object.defineProperty(navigator, "clipboard", {configurable:true,value:{writeText:async()=>{throw Error("denied");}}});
      document.execCommand = () => false;
    });
    await copies.last().click();
    await expect(page.locator(".reply-copy-feedback").last()).toHaveText(/复制失败|Copy failed/);
    await page.getByTestId("ctx-toggle").click();
    const panel = page.getByTestId("context-panel");
    await expect(page.getByTestId("si-environment")).toContainText("satellite-1");
    await expect(page.getByTestId("si-parent")).toContainText("s1497");
    await expect(page.getByTestId("si-spend")).toContainText("$71");
    await expect(page.getByTestId("si-state")).toHaveText(/已释放|Released/);
    await expect(page.getByTestId("ctx-codex-scope")).toBeVisible();
    await expect(page.getByTestId("ctx-last-request")).toContainText("200");
    const spent = await page.getByTestId("si-spend").innerText();
    await page.getByTestId("ctx-refresh").click();
    await expect(page.getByTestId("si-spend")).not.toHaveText(spent);
    // Nothing in the pane is wider than the pane.
    expect(await panel.locator(".ctx-body").evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    await page.screenshot({path:testInfo.outputPath(`context-${width}.png`),fullPage:true});
    await page.getByTestId("ctx-close").click();
    await expect(page.getByTestId("ctx-toggle")).toBeFocused();
  });
}

// #246 — on a phone the session composer must keep Send reachable whatever the
// model id: the model label ellipsizes inside its button instead of painting
// over Send, and there is no dead mic button taking the room.
for (const width of [390, 320]) {
  test(`phone composer keeps Send clear of a long model id at ${width}px`, async ({ page }) => {
    await mockCcteamApi(page);
    await page.setViewportSize({ width, height: 844 });
    await page.route("**/api/v1/sessions/s1/status", route => route.fulfill({ json: {sid:"s1",model:"claude-opus-5-5-a-very-long-model-id[1m]",context:{used_tokens:8000,window_tokens:100000,pct:8},status_line:null} }));
    await page.goto("/app/chat/s/s1");
    const model = page.getByTestId("model-btn");
    await expect(model).toContainText("claude-opus-5-5");
    await expect(page.getByRole("button", { name: "mic" })).toHaveCount(0);
    const modelBox = await model.boundingBox();
    const sendBox = await page.getByTestId("composer-send").boundingBox();
    expect(modelBox).not.toBeNull();
    expect(sendBox).not.toBeNull();
    // The model button ends before Send starts, and Send stays on screen.
    expect(modelBox!.x + modelBox!.width).toBeLessThanOrEqual(sendBox!.x);
    expect(sendBox!.x + sendBox!.width).toBeLessThanOrEqual(width);
    // The label really ellipsizes (clipped inside its own box) and still
    // carries the full id for a long-press / hover.
    const label = model.locator(".model-label");
    expect(await label.evaluate(node => node.scrollWidth > node.clientWidth)).toBe(true);
    await expect(label).toHaveAttribute("title", "claude-opus-5-5-a-very-long-model-id[1m]");
  });
}

// #247 — a turn this page did not send (IM, CLI, another device) still shows:
// the daemon's `turn_state` frame drives the cursor, the heartbeat (on the
// daemon's elapsed clock) and Stop; an idle frame takes them away again.
test("a turn the daemon reports in flight shows cursor, heartbeat and Stop without a local send", async ({ page }) => {
  const captured = await mockCcteamApi(page);
  let busy = true;
  // Each (re)connect replays the daemon's current word; the hook reconnects
  // ~1s after a body ends, so flipping `busy` reaches the page quickly.
  await page.route("**/api/v1/sessions/s1/events", route => route.fulfill({
    status: 200,
    headers: { "content-type": "text/event-stream", "cache-control": "no-cache" },
    body: `event: turn_state\ndata: ${JSON.stringify({ sid: "s1", kind: "turn_state", busy, elapsed_seconds: busy ? 65 : null, after_seq: 0 })}\n\n`,
  }));
  await page.goto("/app/chat/s/s1");
  await expect(page.getByTestId("streaming-cursor")).toBeVisible();
  await expect(page.getByTestId("busy-heartbeat")).toContainText(/1:0\d/);
  const stop = page.getByTestId("composer-stop");
  await expect(stop).toBeVisible();
  await stop.click();
  await expect.poll(() => captured.some(row => row.url.endsWith("/api/v1/sessions/s1/interrupt"))).toBe(true);
  busy = false;
  await expect(page.getByTestId("streaming-cursor")).toBeHidden({ timeout: 10_000 });
  await expect(page.getByTestId("composer-send")).toBeVisible();
});

// #246 — on a hover device the footer floats under the reply on ONE line: a
// narrow window ellipsizes the facts (full line in the title) and keeps Copy
// clear of them.
test("a narrow hover window ellipsizes the reply footer and keeps Copy clear", async ({ page }) => {
  await mockCcteamApi(page);
  await page.setViewportSize({ width: 480, height: 800 });
  const model = "claude-opus-5-5-a-very-long-model-id[1m]";
  await page.route("**/api/v1/sessions/s1", route => route.fulfill({ json: { sid:"s1",events:[
    {turn_id:"t1",ts:"2026-11-02T01:00:00Z",role:"",user:"first",assistant:"A reply.",status:{turn:12,model,context:{used_tokens:8000,window_tokens:100000}}},
  ] } }));
  await page.goto("/app/chat/s/s1");
  const reply = page.getByTestId("agent-reply").first();
  await reply.locator(".bubble").hover();
  const status = reply.locator(".reply-footer .turn-status");
  await expect(status).toHaveAttribute("title", new RegExp(`${model.replace(/[[\]]/g, "\\$&")} · turn 12`));
  // Clipped to its own box with an ellipsis — not overflowing under Copy.
  expect(await status.evaluate(node => {
    const style = getComputedStyle(node);
    return [node.scrollWidth > node.clientWidth, style.overflowX, style.textOverflow];
  })).toEqual([true, "hidden", "ellipsis"]);
  const statusBox = await status.boundingBox();
  const copyBox = await reply.getByTestId("reply-copy").boundingBox();
  expect(statusBox).not.toBeNull();
  expect(copyBox).not.toBeNull();
  expect(statusBox!.x + statusBox!.width).toBeLessThanOrEqual(copyBox!.x);
});

// #246 — the per-reply footer (time · vendor · sid · model · turn · ctx +
// Copy) is on demand: touch collapses it until the reply is tapped, a tap on a
// link inside the reply keeps its own job, and a context warning stays shown.
test.describe("reply footer on touch", () => {
  test.use({ hasTouch: true, isMobile: true });

  test("collapses until the reply is tapped; a ctx warning stays visible", async ({ page }) => {
    await mockCcteamApi(page);
    await page.setViewportSize({ width: 390, height: 844 });
    await page.route("**/api/v1/sessions/s1", route => route.fulfill({ json: { sid:"s1",events:[
      {turn_id:"t1",ts:"2026-11-02T01:00:00Z",role:"",user:"first",assistant:"See [the docs](https://example.com) for more.",status:{turn:1,model:"gpt-test",context:{used_tokens:8000,window_tokens:100000}}},
      {turn_id:"t2",ts:"2026-11-02T02:00:00Z",role:"",user:"second",assistant:"Almost out of room.",status:{turn:2,model:"gpt-test",context:{used_tokens:90000,window_tokens:100000}}},
    ] } }));
    await page.goto("/app/chat/s/s1");
    const replies = page.getByTestId("agent-reply");
    await expect(replies).toHaveCount(2);
    const first = replies.first();
    const firstFooter = first.getByTestId("reply-footer");
    await expect(firstFooter).toBeHidden();
    // A tap on the link inside the reply is the link's — no footer toggle.
    await page.context().route("https://example.com/**", route => route.fulfill({ body: "ok" }));
    await first.getByRole("link", { name: "the docs" }).evaluate(node => node.addEventListener("click", e => e.preventDefault()));
    await first.getByRole("link", { name: "the docs" }).tap();
    await expect(firstFooter).toBeHidden();
    // A tap on the reply body opens its footer; a second tap closes it.
    await first.locator(".bubble").tap({ position: { x: 4, y: 4 } });
    await expect(firstFooter).toBeVisible();
    await expect(firstFooter).toContainText("turn 1");
    await expect(first.getByTestId("reply-copy")).toBeVisible();
    await first.locator(".bubble").tap({ position: { x: 4, y: 4 } });
    await expect(firstFooter).toBeHidden();
    // 90% context is a warning: that footer is never hidden.
    const warnFooter = replies.last().getByTestId("reply-footer");
    await expect(warnFooter).toBeVisible();
    await expect(warnFooter).toContainText("ctx 90%⚠");
  });
});

const statusSnapshot = {
  daemon_healthy: true,
  sessions_live: 1,
  sessions_idle: 0,
  cost_24h_usd: 0.42,
  cost_24h_by_vendor: { claude: 0.42 },
  budget_cap_24h: 3,
  sessions: [],
};

type CapturedRequest = {
  url: string;
  method: string;
  body: unknown;
};

async function mockCcteamApi(page: Page): Promise<CapturedRequest[]> {
  const captured: CapturedRequest[] = [];

  await page.addInitScript(() => {
    class MockWebSocket extends EventTarget {
      static CONNECTING = 0;
      static OPEN = 1;
      static CLOSING = 2;
      static CLOSED = 3;

      readonly url: string;
      readonly protocol = "ccteam-pty.v1";
      binaryType: BinaryType = "arraybuffer";
      readyState = MockWebSocket.CONNECTING;
      onopen: ((event: Event) => void) | null = null;
      onclose: ((event: CloseEvent) => void) | null = null;
      onerror: ((event: Event) => void) | null = null;
      onmessage: ((event: MessageEvent) => void) | null = null;

      constructor(url: string | URL) {
        super();
        this.url = String(url);
        queueMicrotask(() => {
          this.readyState = MockWebSocket.OPEN;
          const event = new Event("open");
          this.onopen?.(event);
          this.dispatchEvent(event);
        });
      }

      send() {}

      close() {
        this.readyState = MockWebSocket.CLOSED;
        const event = new CloseEvent("close");
        this.onclose?.(event);
        this.dispatchEvent(event);
      }
    }

    (window as unknown as { WebSocket: typeof WebSocket }).WebSocket =
      MockWebSocket as unknown as typeof WebSocket;

    class MockEventSource extends EventTarget {
      static CONNECTING = 0;
      static OPEN = 1;
      static CLOSED = 2;

      readonly url: string;
      readonly withCredentials = false;
      readyState = MockEventSource.CONNECTING;
      onopen: ((event: Event) => void) | null = null;
      onmessage: ((event: MessageEvent) => void) | null = null;
      onerror: ((event: Event) => void) | null = null;

      constructor(url: string | URL) {
        super();
        this.url = String(url);
        queueMicrotask(() => {
          this.readyState = MockEventSource.OPEN;
          const event = new Event("open");
          this.onopen?.(event);
          this.dispatchEvent(event);
        });
      }

      close() {
        this.readyState = MockEventSource.CLOSED;
      }
    }

    (window as unknown as { EventSource: typeof EventSource }).EventSource =
      MockEventSource as unknown as typeof EventSource;
  });

  await page.route("**/api/**", (route) =>
    route.fulfill({
      status: 404,
      json: { error: `unmocked ${route.request().url()}` },
    }),
  );
  await page.route("**/sse/**", (route) =>
    route.fulfill({
      status: 200,
      headers: {
        "content-type": "text/event-stream",
        "cache-control": "no-cache",
      },
      body: "\n",
    }),
  );

  await page.route("**/api/v1/auth/token", (route) =>
    route.fulfill({ status: 200, json: { wire_token: null } }),
  );
  await page.route("**/api/v1/me", (route) =>
    route.fulfill({
      status: 200,
      json: { id: "admin", handle: "owner", is_admin: true },
    }),
  );
  await page.route("**/api/v1/status", (route) =>
    route.fulfill({ status: 200, json: statusSnapshot }),
  );
  await page.route("**/api/v1/hosts", (route) =>
    route.fulfill({
      status: 200,
      json: {
        hosts: [
          {
            host: "local",
            hostname: "dev01",
            is_local: true,
            agent_count: 5,
            agents_ready: 5,
          },
        ],
      },
    }),
  );
  await page.route("**/api/v1/hosts/join-token", (route) =>
    route.fulfill({
      status: 200,
      json: {
        token: "e2e-join-token",
        command:
          "ccteam host join --daemon <daemon-url> --token e2e-join-token",
      },
    }),
  );
  await page.route("**/api/v1/hosts/local*", (route) =>
    route.fulfill({
      status: 200,
      json: {
        host: "local",
        hostname: "dev01",
        is_local: true,
        os: "linux",
        arch: "x86_64",
        ccteam_version: "0.8.24",
        agents: [
          {
            vendor: "claude",
            harness_id: "claude-code",
            installed: true,
            version: "claude 2.0.35",
            bin: "~/.local/bin/claude",
            mcp_registered: true,
            tool_surface: "native_mcp_config",
            status: "ready",
            hint: null,
          },
          {
            vendor: "codex",
            harness_id: "codex",
            installed: true,
            version: "codex 0.48.0",
            bin: "codex",
            mcp_registered: true,
            tool_surface: "native_mcp_config",
            status: "ready",
            hint: null,
          },
          {
            vendor: "grok",
            harness_id: "grok",
            installed: true,
            version: "grok 0.2.93",
            bin: "grok",
            mcp_registered: false,
            tool_surface: "native_mcp_config",
            status: "ready",
            hint: null,
          },
          {
            vendor: "opencode",
            harness_id: "opencode",
            installed: true,
            version: "opencode 0.6.4",
            bin: "opencode",
            mcp_registered: false,
            tool_surface: "native_mcp_config",
            status: "ready",
            hint: null,
          },
          {
            vendor: "pi",
            harness_id: "pi",
            installed: true,
            version: "0.83.0",
            bin: "pi",
            mcp_registered: false,
            tool_surface: "managed_session_bridge",
            tool_surface_note:
              "Managed Pi sessions get the ccteam bridge; a plain `pi` started in a shell does not.",
            status: "ready",
            hint: null,
          },
        ],
      },
    }),
  );
  await page.route("**/api/v1/models", (route) =>
    route.fulfill({
      status: 200,
      json: {
        vendors: [
          {
            vendor: "pi",
            source: "Pi RPC get_available_models",
            models: [
              {
                id: "anthropic/claude-opus-4-6",
                display_name: "Claude Opus 4.6",
                efforts: ["off", "minimal", "low", "medium", "high", "xhigh"],
              },
              {
                id: "anthropic/claude-sonnet-4-6",
                display_name: "Claude Sonnet 4.6",
                efforts: [],
              },
            ],
            efforts: ["off", "minimal", "low", "medium", "high", "xhigh"],
          },
        ],
      },
    }),
  );
  await page.route("**/api/v1/projects", (route) => {
    if (route.request().method() === "POST") {
      return route.fulfill({
        status: 201,
        json: { slug: "new-proj", path: "/tmp/new-proj" },
      });
    }
    return route.fulfill({ status: 200, json: dashboardRows });
  });
  await page.route("**/api/v1/projects/dev-team/roles", (route) =>
    route.fulfill({
      status: 200,
      json: [{ role: "cto", description: "默认管家", model: "" }],
    }),
  );
  await page.route("**/api/v1/projects/dev-team/sessions", (route) => {
    if (route.request().method() === "POST") {
      captured.push({
        url: route.request().url(),
        method: "POST",
        body: route.request().postDataJSON(),
      });
      return route.fulfill({ status: 201, json: { sid: "s2" } });
    }
    return route.fulfill({ status: 200, json: sessionRows });
  });
  await page.route("**/api/v1/projects/dev-team/sessions/history", (route) =>
    route.fulfill({ status: 200, json: [] }),
  );
  await page.route("**/api/v1/sessions/s1", (route) =>
    route.fulfill({ status: 200, json: sessionHistory }),
  );
  await page.route("**/api/v1/sessions/s2", (route) =>
    route.fulfill({ status: 200, json: { sid: "s2", events: [] } }),
  );
  await page.route("**/api/v1/sessions/*/status", (route) =>
    route.fulfill({
      status: 200,
      json: {
        sid: "s1",
        model: null,
        effort: null,
        context: null,
        status_line: null,
      },
    }),
  );

  async function captureJson(
    route: Parameters<Page["route"]>[1] extends (route: infer R) => unknown
      ? R
      : never,
  ) {
    const req = route.request();
    captured.push({
      url: req.url(),
      method: req.method(),
      body: req.postDataJSON(),
    });
    await route.fulfill({ status: 200, json: { ok: true } });
  }

  await page.route("**/api/v1/sessions/s1/turn", captureJson);
  await page.route("**/api/v1/sessions/s2/turn", captureJson);
  await page.route("**/api/v1/sessions/s1/stop", captureJson);
  await page.route("**/api/v1/sessions/s1/interrupt", captureJson);

  return captured;
}

test("desktop shell: sidebar groups sessions by project and opens a sid conversation", async ({
  page,
}) => {
  await mockCcteamApi(page);
  await page.goto("/app/");

  // Prototype shell chrome: sidebar brand + 新建会话 + 工作流 + 设置, no top bar.
  await expect(page.getByTestId("sidebar")).toBeVisible();
  await expect(page.getByTestId("side-new")).toBeVisible();
  await expect(page.getByTestId("side-flow")).toBeVisible();
  await expect(page.getByTestId("side-settings")).toBeVisible();
  // Home landing is the default view.
  await expect(page.getByTestId("home-view")).toBeVisible();
  await expect(page.getByText("开工吧!")).toBeVisible();

  // The project group + its session row (title from the session-title system).
  await expect(page.getByText("dev-team").first()).toBeVisible();
  await page.getByText("评审登录页").first().click();

  await expect(page).toHaveURL(/\/app\/chat\/s\/s1$/);
  await expect(page.getByTestId("conversation-view")).toBeVisible();
  await expect(page.getByText("hi from history")).toBeVisible();
});

test("conversation posts a turn; sidebar hover-stop stops the session", async ({
  page,
}) => {
  const captured = await mockCcteamApi(page);
  await page.goto("/app/chat/s/s1");

  await page.getByTestId("composer-textarea").fill("ship gate note");
  await page.getByTestId("composer-send").click();
  await expect
    .poll(() =>
      captured.some((r) => r.url.endsWith("/api/v1/sessions/s1/turn")),
    )
    .toBe(true);

  // The sidebar row's hover stop (prototype `.srow .stop`) → POST /stop.
  await page.getByText("评审登录页").first().hover();
  await page
    .getByRole("button", { name: "停止(状态保留,可 resume) s1", exact: true })
    .click();
  await expect
    .poll(() =>
      captured.some((r) => r.url.endsWith("/api/v1/sessions/s1/stop")),
    )
    .toBe(true);

  expect(captured).toEqual(
    expect.arrayContaining([
      expect.objectContaining({
        method: "POST",
        body: { text: "ship gate note" },
      }),
      expect.objectContaining({
        method: "POST",
        body: {},
      }),
    ]),
  );
});

for (const state of ["missing", "installed"] as const) {
  test(`optional cswap account picker beside the model menu: ${state}`, async ({ page }) => {
    const captured = await mockCcteamApi(page);
    let discoveries = 0;
    const account = "a".repeat(64);
    await page.route("**/api/v1/vendors/claude/accounts", route => {
      discoveries++;
      return route.fulfill({ json: state === "installed"
        ? { available: true, accounts: [{ id: account, slot: "2", label: "work", active: false, five_hour_pct: 11, seven_day_pct: 100 }] }
        : { available: false, accounts: [] } });
    });
    await page.goto("/app/");
    await expect(page.getByTestId("home-view")).toBeVisible();
    // The account control is its own composer button, not a model-menu section.
    await page.getByTestId("model-btn").click();
    await expect(page.getByTestId("model-menu")).toBeVisible();
    await expect(page.getByTestId("model-menu")).not.toContainText("Claude 账号");
    await expect(page.getByTestId("model-menu")).not.toContainText("高级选项");
    expect(discoveries).toBe(0);
    const accountBtn = page.getByTestId("claude-account-btn");
    await expect(accountBtn).toContainText("默认登录");
    await accountBtn.click();
    await expect(page.getByTestId("model-menu")).toBeHidden();
    const menu = page.getByTestId("claude-account-menu");
    await expect(menu).toBeVisible();
    await expect.poll(() => discoveries).toBe(1);
    if (state === "installed") {
      await expect(menu.getByRole("menuitemradio", { name: /#2 work/ })).toContainText("5h:11%");
      await menu.getByRole("menuitemradio", { name: /#2 work/ }).click();
      await expect(menu).toBeHidden();
      await expect(accountBtn).toContainText("#2 work");
    } else {
      await expect(menu).toContainText("cswap 不可用");
      await expect(menu.getByRole("menuitemradio", { name: "默认登录" })).toHaveAttribute("aria-checked", "true");
      await accountBtn.click();
    }
    await page.getByTestId("composer-textarea").fill("Use the selected login");
    await page.getByTestId("home-send").click();
    await expect.poll(() => captured.some(row => row.url.endsWith("/projects/dev-team/sessions"))).toBe(true);
    const create = captured.find(row => row.url.endsWith("/projects/dev-team/sessions"));
    if (state === "installed") expect(create?.body).toHaveProperty("claude_account", account);
    else expect(create?.body).not.toHaveProperty("claude_account");
    await expect(page).toHaveURL(/\/app\/chat\/s\/s2$/);
  });
}

test("a running Claude session names its account and switches it in place (#236)", async ({ page }) => {
  const captured = await mockCcteamApi(page);
  const cloud = { id: "a".repeat(64), slot: "1", label: "cloud", active: true, seven_day_pct: 40 };
  const work = { id: "b".repeat(64), slot: "2", label: "work", active: false, five_hour_pct: 11, seven_day_pct: 100 };
  await page.route("**/api/v1/vendors/claude/accounts", route =>
    route.fulfill({ json: { available: true, accounts: [cloud, work] } }));
  await page.route("**/api/v1/sessions/s1/claude-account", route => {
    captured.push({ url: route.request().url(), method: route.request().method(), body: route.request().postDataJSON() });
    return route.fulfill({ json: { sid: "s1", claude_account: { ...work, five_hour_pct: undefined, seven_day_pct: undefined },
      changed: true, released: true } });
  });
  await page.goto("/app/chat/s/s1");
  await expect(page.getByTestId("conversation-view")).toBeVisible();
  const accountBtn = page.getByTestId("claude-account-btn");
  // A default-login session says which cswap account that login is now.
  await expect(accountBtn).toHaveText("默认 · #1 cloud");
  await expect(page.getByTestId("session-claude-account")).toHaveCount(0);
  await accountBtn.click();
  const menu = page.getByTestId("claude-account-menu");
  await expect(menu).toContainText("下一条消息在同一会话里按新账号继续");
  await menu.getByRole("menuitemradio", { name: /#2 work/ }).click();
  await expect(menu).toBeHidden();
  const put = captured.find(row => row.url.endsWith("/api/v1/sessions/s1/claude-account"));
  expect(put).toMatchObject({ method: "PUT", body: { claude_account: work.id } });
  await expect(accountBtn).toHaveText("#2 work");
  await expect(page.getByTestId("session-claude-account")).toHaveText("#2 work");
});

test("cswap account control fits the composer row on a phone", async ({ page }) => {
  await mockCcteamApi(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/app/");
  const accountBtn = page.getByTestId("claude-account-btn");
  await expect(accountBtn).toBeVisible();
  const send = await page.getByTestId("home-send").boundingBox();
  expect(send).not.toBeNull();
  expect(send!.x + send!.width).toBeLessThanOrEqual(390);
});

test("home lazy-create: first message POSTs session without a host override, then the turn", async ({
  page,
}) => {
  const captured = await mockCcteamApi(page);
  await page.goto("/app/");

  await expect(page.getByTestId("home-view")).toBeVisible();
  // Arm HITL from the composer pill.
  await page.getByTestId("hitl-toggle").click();
  await page.getByTestId("composer-textarea").fill("修复登录页布局");
  await page.getByTestId("home-send").click();

  await expect
    .poll(() =>
      captured.some(
        (r) =>
          r.url.endsWith("/api/v1/projects/dev-team/sessions") &&
          r.method === "POST",
      ),
    )
    .toBe(true);
  const create = captured.find((r) =>
    r.url.endsWith("/projects/dev-team/sessions"),
  );
  expect(create?.body).toMatchObject({
    vendor: "claude",
    protocol: "stream-json",
    permission_mode: "hitl",
    // Owner 2026-11-08: a fresh composer starts on opus at high effort.
    model: "opus",
    effort: "high",
  });
  expect(create?.body).not.toHaveProperty("host");

  // The first message rides as the new session's first turn → Conversation.
  await expect
    .poll(() =>
      captured.some((r) => r.url.endsWith("/api/v1/sessions/s2/turn")),
    )
    .toBe(true);
  const turn = captured.find((r) => r.url.endsWith("/api/v1/sessions/s2/turn"));
  expect(turn?.body).toEqual({ text: "修复登录页布局" });
  await expect(page).toHaveURL(/\/app\/chat\/s\/s2$/);
});

test("Pi picker keeps role, uses provider/model-id, and exposes strict-HITL trade-off", async ({
  page,
}) => {
  const captured = await mockCcteamApi(page);
  await page.goto("/app/");

  await page.getByTestId("ctx-role").getByRole("button").first().click();
  await page.getByRole("button", { name: /cto/ }).click();

  // Vendor and model are separate dropdowns: pick the harness, then its model.
  await page.getByTestId("vendor-btn").click();
  await page.getByTestId("vendor-menu").getByRole("menuitemradio", { name: "Pi" }).click();
  await expect(page.getByTestId("vendor-btn")).toContainText("Pi");
  await expect(page.getByTestId("vendor-menu")).toBeHidden();
  await page.getByTestId("model-btn").click();
  await expect(page.getByTestId("model-menu")).toContainText("模型(Pi)");
  await page
    .getByRole("button", { name: /anthropic\/claude-opus-4-6/ })
    .click();
  await expect(page.getByTestId("model-btn")).toContainText("anthropic/claude-opus-4-6");
  await page.getByTestId("model-btn").click();
  await page.getByRole("button", { name: "xhigh", exact: true }).click();

  await page.getByTestId("hitl-toggle").click();
  await expect(page.getByTestId("pi-hitl-tradeoff")).toContainText("用户扩展");
  await expect(page.getByTestId("pi-hitl-tradeoff")).toContainText(
    "技能、上下文文件和提示词模板不受影响",
  );

  await page.getByTestId("composer-textarea").fill("验证 Pi 配方");
  await page.getByTestId("home-send").click();
  await expect
    .poll(
      () =>
        captured.find((request) =>
          request.url.endsWith("/projects/dev-team/sessions"),
        )?.body,
    )
    .toMatchObject({
      role: "cto",
      vendor: "pi",
      protocol: "stream-json",
      model: "anthropic/claude-opus-4-6",
      effort: "xhigh",
      permission_mode: "hitl",
    });
});

test("工作流 and 设置 render as set-nav views; ops merges Status + Hosts responsively", async ({
  page,
}) => {
  await mockCcteamApi(page);
  await page.goto("/app/flow");
  await expect(page.getByTestId("workflow-view")).toBeVisible();
  await expect(page.getByTestId("workflow-tab-evolution")).toBeVisible();

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/app/settings/status");
  await expect(page).toHaveURL(/\/app\/settings\/ops$/);
  await expect(page.getByTestId("settings-view")).toBeVisible();
  await expect(page.getByTestId("ops-view")).toBeVisible();
  await expect(page.getByTestId("status-view")).toBeVisible();
  await expect(page.getByTestId("hosts-view")).toBeVisible();
  await expect(page.getByText(/1 .*live/).first()).toBeVisible();
  await expect(page.getByTestId("ops-view")).toHaveCSS(
    "flex-direction",
    "column",
  );

  // Both legacy settings and flat routes canonicalize to the merged tab.
  await page.goto("/app/settings/hosts");
  await expect(page).toHaveURL(/\/app\/settings\/ops$/);
  await page.goto("/app/status");
  await expect(page).toHaveURL(/\/app\/settings\/ops$/);
  await page.goto("/app/hosts");
  await expect(page).toHaveURL(/\/app\/settings\/ops$/);

  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.getByTestId("ops-view")).toHaveCSS(
    "flex-direction",
    "column",
  );
  await expect
    .poll(() =>
      page
        .getByTestId("ops-view")
        .evaluate((node) => node.getBoundingClientRect().right),
    )
    .toBeLessThanOrEqual(391);
});

test("mobile ≤820px: sidebar is a drawer behind the hamburger with a backdrop", async ({
  page,
}) => {
  await mockCcteamApi(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/app/");

  // Drawer closed: the fixed sidebar sits off-canvas (translateX(-100%)).
  const sidebar = page.getByTestId("sidebar");
  await expect(page.getByTestId("hamb")).toBeVisible();
  await expect(sidebar).not.toBeInViewport();

  // Hamburger slides it in + shows the backdrop.
  await page.getByTestId("hamb").click();
  await expect(sidebar).toBeInViewport();
  await expect(page.getByTestId("side-backdrop")).toBeVisible();

  // Backdrop click closes it again.
  await page
    .getByTestId("side-backdrop")
    .click({ position: { x: 350, y: 400 } });
  await expect(sidebar).not.toBeInViewport();
});

test("401 after auth-required bootstrap shows the token entry flow", async ({
  page,
}) => {
  await page.route("**/api/v1/auth/token", (route) =>
    route.fulfill({ status: 200, json: { wire_token: "ccteam:deadbeef" } }),
  );
  await page.route("**/api/v1/projects", (route) =>
    route.fulfill({ status: 401, json: { error: "auth required" } }),
  );
  await page.route("**/api/v1/me", (route) =>
    route.fulfill({ status: 401, json: { error: "auth required" } }),
  );
  await page.route("**/sse/**", (route) =>
    route.fulfill({ status: 200, body: "\n" }),
  );

  await page.goto("/app/");
  await expect(page.getByLabel("访问令牌")).toBeVisible();
  await page.getByLabel("访问令牌").fill("abc123");
  await page.getByRole("button", { name: "登录", exact: true }).click();
  await expect(page).toHaveURL(/\/\?token=ccteam%3Aabc123$/);
});

test("fresh unauthenticated load surfaces the token entry page, not a wedged shell", async ({
  page,
}) => {
  // Auth-enabled server with no session: every /api/* call 401s — INCLUDING the
  // `/api/v1/auth/token` bootstrap probe, which never reaches its handler
  // because the server's auth gate rejects it first (so no `wire_token` comes
  // back). The gate must still open on the observed 401; the regression was it
  // stayed shut because `authRequired` was derived only from `wire_token`.
  await page.route("**/api/**", (route) =>
    route.fulfill({ status: 401, body: "auth required" }),
  );
  await page.route("**/sse/**", (route) =>
    route.fulfill({ status: 200, body: "\n" }),
  );

  await page.goto("/app/");
  await expect(page.getByLabel("访问令牌")).toBeVisible();
});

test("file workspace preserves Context, refreshes paths, and previews HTML", async ({
  page,
}) => {
  await mockCcteamApi(page);
  const paths = ["index.html", "README.md", "src/", "src/lib.rs"];
  await page.route("**/api/v1/projects/dev-team/files", (route) =>
    route.fulfill({
      json: {
        root: "/repo",
        paths,
        git_status: { "README.md": "modified" },
        truncated: false,
      },
    }),
  );
  await page.route("**/api/v1/projects/dev-team/file?*", (route) => {
    const path = new URL(route.request().url()).searchParams.get("path");
    return route.fulfill({
      json: {
        path,
        content:
          path === "README.md"
            ? "# Project\nRead me"
            : "<h1>Hello preview</h1>",
        size: 30,
        binary: false,
      },
    });
  });
  await page.route("**/api/v1/projects/dev-team/files/preview", (route) =>
    route.fulfill({
      json: {
        url: "/api/v1/projects/dev-team/files/preview/test/index.html",
        expires_in: 3600,
      },
    }),
  );
  await page.route("**/files/preview/test/index.html", (route) =>
    route.fulfill({
      contentType: "text/html",
      headers: { "content-security-policy": "sandbox allow-scripts" },
      body: "<h1>Hello preview</h1><button onclick=\"this.textContent='Clicked'\">Click me</button>",
    }),
  );
  await page.route("**/api/v1/sessions/s1/context", (route) =>
    route.fulfill({ json: { sid: "s1", live: false, breakdown: null } }),
  );
  await page.goto("/app/chat/s/s1");
  await page.getByTestId("files-toggle").click();
  await expect(page.getByTestId("ctx-toggle")).toBeVisible();
  await page
    .getByTestId("project-file-tree")
    .getByRole("treeitem", { name: "index.html", exact: true })
    .click();
  await expect(
    page
      .frameLocator("iframe.files-preview")
      .getByRole("heading", { name: "Hello preview" }),
  ).toBeVisible();
  await page
    .frameLocator("iframe.files-preview")
    .getByRole("button", { name: "Click me" })
    .click();
  await expect(
    page
      .frameLocator("iframe.files-preview")
      .getByRole("button", { name: "Clicked" }),
  ).toBeVisible();
  await page.getByTestId("ctx-toggle").click();
  await expect(page.getByTestId("context-panel")).toBeVisible();
  await expect(page.getByTestId("file-workspace")).not.toBeVisible();
  await page.getByTestId("files-toggle").click();
  await expect(page.getByRole("tab", { name: "index.html" })).toBeVisible();
  await page.getByRole("button", { name: /^(源码|Source)$/ }).click();
  await expect(page.locator(".cm-content")).toContainText("Hello preview");
  paths.push("new.txt");
  await page.getByRole("button", { name: /刷新文件|Refresh files/ }).click();
  await expect(
    page
      .getByTestId("project-file-tree")
      .getByRole("treeitem", { name: "new.txt", exact: true }),
  ).toBeVisible();
  await expect(page.locator("iframe.files-preview")).toHaveCount(0);
  await expect(page.locator(".cm-content")).toContainText("Hello preview");
  await page
    .getByTestId("project-file-tree")
    .getByRole("treeitem", { name: "README.md", exact: true })
    .dblclick();
  await page.getByRole("button", { name: /^(源码|Source)$/ }).click();
  await expect(page.locator(".cm-content")).toContainText("Read me");
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("file-workspace")).not.toBeVisible();
  await expect(page.getByTestId("files-toggle")).toBeFocused();
});

test.describe("touch workspace", () => {
  test.use({ hasTouch: true, isMobile: true });

  async function openWorkspace(page: Page, width: number, height: number) {
    await mockCcteamApi(page);
    await page.setViewportSize({ width, height });
    await page.route("**/api/v1/projects/dev-team/files", route => route.fulfill({json:{root:"/repo",paths:["mobile.txt"],git_status:{},truncated:false}}));
    await page.route("**/api/v1/projects/dev-team/file?*", route => route.fulfill({json:{path:"mobile.txt",content:"Keep this reading position",size:26,binary:false}}));
    await page.route("**/api/v1/sessions/s1/context", route => route.fulfill({json:{sid:"s1",live:false,breakdown:null}}));
    await page.goto("/app/chat/s/s1");
    await page.getByTestId("files-toggle").tap();
    await expect(page.getByTestId("file-workspace")).toBeVisible();
  }

  /** #251: ≤820px of container the workspace is a full-screen overlay. */
  const isOverlay = (page: Page) =>
    page.getByTestId("workspace-host").evaluate(node => node.classList.contains("workspace-narrow"));

  async function expectTappable(page: Page, ids: string[]) {
    for (const id of ids) {
      await expect(page.getByTestId(id)).toBeInViewport();
      expect(await page.getByTestId(id).evaluate(element => {
        const bounds = element.getBoundingClientRect();
        return document.elementFromPoint(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2)?.closest("button") === element;
      }), id).toBe(true);
    }
  }

  /** The header toggles whenever they are on screen (workspace hidden, or
   *  docked beside the chat), and the workspace's own controls while open. */
  async function expectToolbarClickable(page: Page) {
    const open = await page.getByTestId("right-workspace").isVisible();
    const docked = open && !(await isOverlay(page)) &&
      await page.getByTestId("conversation-view").isVisible();
    if (!open || docked) await expectTappable(page, ["files-toggle", "ctx-toggle"]);
    if (open) await expectTappable(page, ["ws-collapse"]);
  }

  for (const [width, height] of [[320,720],[390,844],[768,1024],[820,1180],[834,1194],[1024,768],[1180,820],[1440,900]]) {
    test(`single taps open, close and switch panels at ${width}x${height}`, async ({ page }, testInfo) => {
      await openWorkspace(page, width, height);
      const overlay = await isOverlay(page);
      // A phone-narrow container: the overlay is the whole main area.
      expect(overlay).toBe(width <= 1024);
      await expectToolbarClickable(page);
      await page.getByTestId("ws-collapse").tap();
      await expect(page.getByTestId("file-workspace")).not.toBeVisible();
      await expect(page.getByTestId("files-toggle")).toBeFocused();
      await page.getByTestId("files-toggle").tap();
      await expect(page.getByTestId("file-workspace")).toBeVisible();
      await page.getByTestId("project-file-tree").getByRole("treeitem", {name:"mobile.txt",exact:true}).tap();
      await expect(page.locator(".cm-content")).toContainText("Keep this reading position");
      const before = await page.getByTestId("right-workspace").boundingBox();
      const host = await page.getByTestId("workspace-host").boundingBox();
      if (overlay) {
        await expect(page.getByTestId("ws-maximize")).toHaveCount(0);
        expect(Math.abs(before!.width - host!.width)).toBeLessThan(2);
        expect(Math.abs(before!.height - host!.height)).toBeLessThan(2);
      } else {
        await page.getByTestId("ws-maximize").tap();
        const expanded = await page.getByTestId("right-workspace").boundingBox();
        expect(expanded!.width).toBeGreaterThan(before!.width + 2);
        expect(Math.abs(expanded!.width - host!.width)).toBeLessThan(2);
        await expect(page.getByTestId("conversation-view")).not.toBeVisible();
        await expectToolbarClickable(page);
        await page.screenshot({path:testInfo.outputPath(`files-expanded-${width}x${height}.png`)});
        await page.getByRole("button", {name:/恢复并排布局|Restore split view/}).tap();
        const restored = await page.getByTestId("right-workspace").boundingBox();
        expect(Math.abs(restored!.width - before!.width)).toBeLessThan(2);
      }
      // Context from the header: straight from a docked split, via the
      // chat when the overlay covers the header.
      if (overlay) await page.getByTestId("ws-collapse").tap();
      await page.getByTestId("ctx-toggle").tap();
      await expect(page.getByTestId("context-panel")).toBeVisible();
      await expect(page.getByTestId("file-workspace")).not.toBeVisible();
      await expectToolbarClickable(page);
      await page.screenshot({path:testInfo.outputPath(`workspace-${width}x${height}.png`)});
      // Both are tabs now: back to Files keeps the reading position.
      await page.getByTestId("ws-tab-files").tap();
      await expect(page.getByTestId("context-panel")).not.toBeVisible();
      await expect(page.locator(".cm-content")).toContainText("Keep this reading position");
      await page.getByTestId("ws-tab-context").tap();
      await page.getByTestId("ctx-close").tap();
      await expect(page.getByTestId("context-panel")).toHaveCount(0);
      await expect(page.getByTestId("file-workspace")).toBeVisible();
      await page.getByRole("button", {name:/关闭文件面板|Close file panel/}).tap();
      await expect(page.getByTestId("file-workspace")).not.toBeVisible();
      await expect(page.getByTestId("right-workspace")).not.toBeVisible();
      await expect(page.getByTestId("files-toggle")).toBeFocused();
    });
  }

  test("expanded tablet workspace stays operable through rotation", async ({page}) => {
    await openWorkspace(page, 1180, 820);
    await page.getByTestId("ws-maximize").tap();
    await page.setViewportSize({width:820,height:1180});
    // Portrait: the maximized workspace becomes the full-screen overlay.
    await expect.poll(() => isOverlay(page)).toBe(true);
    await expectToolbarClickable(page);
    await page.getByTestId("ws-collapse").tap();
    await page.getByTestId("ctx-toggle").tap();
    await expect(page.getByTestId("context-panel")).toBeVisible();
    await page.setViewportSize({width:1180,height:820});
    await expect.poll(() => isOverlay(page)).toBe(false);
    await expectToolbarClickable(page);
    await page.getByTestId("files-toggle").tap();
    await expect(page.getByTestId("file-workspace")).toBeVisible();
  });

  test("saved desktop layout survives the phone overlay, back taps and rotation", async ({page}) => {
    const layout = JSON.stringify({"session-chat":60,"session-right-workspace":40});
    await page.addInitScript(value => {
      localStorage.setItem("ccteam.workspace.layout", value);
      // Files remembered open for this identity × project (#251).
      localStorage.setItem("ccteam.workspace.tabs:admin:dev-team", JSON.stringify({tabs:[{id:"files",kind:"files"}],active:"files",collapsed:false}));
    }, layout);
    // A remembered desktop panel never covers a phone's chat on load, and
    // still opens on the first tap.
    await openWorkspace(page, 390, 844);
    const savedLayout = () => page.evaluate(() => localStorage.getItem("ccteam.workspace.layout"));
    expect(await savedLayout()).toBe(layout);
    await page.getByTestId("ws-collapse").tap();
    await expect(page.getByTestId("file-workspace")).not.toBeVisible();
    await expect(page.getByTestId("files-toggle")).toBeFocused();
    await page.getByTestId("ctx-toggle").tap();
    await page.getByTestId("ws-collapse").tap();
    await expect(page.getByTestId("context-panel")).toHaveCount(0);
    await expect(page.getByTestId("ctx-toggle")).toBeFocused();
    await page.getByTestId("files-toggle").tap();
    await page.setViewportSize({width:834,height:1194});
    await expectToolbarClickable(page);
    expect(await savedLayout()).toBe(layout);
    await page.setViewportSize({width:390,height:844});
    await expectToolbarClickable(page);
    await page.getByTestId("ws-collapse").tap();
    await expect(page.getByTestId("file-workspace")).not.toBeVisible();
    expect(await savedLayout()).toBe(layout);
  });
});

test("mobile Files overlay accepts clicks and closes from its tab", async ({
  page,
}) => {
  await mockCcteamApi(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.route("**/api/v1/projects/dev-team/files", (route) =>
    route.fulfill({
      json: {
        root: "/repo",
        paths: ["mobile.txt"],
        git_status: {},
        truncated: false,
      },
    }),
  );
  await page.route("**/api/v1/projects/dev-team/file?*", (route) =>
    route.fulfill({
      json: {
        path: "mobile.txt",
        content: "Mobile source",
        size: 13,
        binary: false,
      },
    }),
  );
  await page.goto("/app/chat/s/s1");
  await page.getByTestId("files-toggle").click();
  await page
    .getByTestId("project-file-tree")
    .getByRole("treeitem", { name: "mobile.txt", exact: true })
    .click();
  await expect(page.locator(".cm-content")).toContainText("Mobile source");
  await page
    .getByRole("button", { name: /关闭文件面板|Close file panel/ })
    .last()
    .click();
  await expect(page.getByTestId("file-workspace")).not.toBeVisible();
});

test("file workspace follows repeated line links into the same file", async ({
  page,
}) => {
  await mockCcteamApi(page);
  await page.route("**/api/v1/sessions/s1", (route) =>
    route.fulfill({
      json: {
        sid: "s1",
        events: [
          {
            turn_id: "links",
            role: "reviewer",
            user: "inspect",
            assistant:
              "[Lower](/repo/src/lib.rs:130) [Upper](/repo/src/lib.rs:10)",
          },
        ],
      },
    }),
  );
  await page.route("**/api/v1/projects/dev-team/files", (route) =>
    route.fulfill({
      json: {
        root: "/repo",
        paths: ["other.txt", "src/", "src/lib.rs"],
        git_status: {},
        truncated: false,
      },
    }),
  );
  await page.route("**/api/v1/projects/dev-team/file?*", (route) => {
    const path = new URL(route.request().url()).searchParams.get("path");
    return route.fulfill({
      json: {
        path,
        content:
          path === "other.txt"
            ? "Other file"
            : Array.from({ length: 160 }, (_, i) => `// line ${i + 1}`).join(
                "\n",
              ),
        size: 2000,
        binary: false,
      },
    });
  });
  await page.goto("/app/chat/s/s1");
  await page.getByRole("link", { name: "Lower", exact: true }).click();
  await expect(page.locator(".cm-content")).toBeVisible();
  await expect(
    page
      .getByTestId("project-file-tree")
      .getByRole("treeitem", { name: "lib.rs", exact: true }),
  ).toBeVisible();
  await expect
    .poll(() => page.locator(".cm-scroller").evaluate((el) => el.scrollTop))
    .toBeGreaterThan(1000);
  await page.getByRole("link", { name: "Upper", exact: true }).click();
  await expect
    .poll(() => page.locator(".cm-scroller").evaluate((el) => el.scrollTop))
    .toBeLessThan(500);
  await expect(
    page.getByRole("tab", { name: "lib.rs", exact: true }),
  ).toHaveCount(1);
  await page.locator(".cm-scroller").hover();
  await page.mouse.wheel(0, 64);
  await expect
    .poll(() => page.locator(".cm-scroller").evaluate((el) => el.scrollTop))
    .toBeGreaterThan(20);
  const readingPosition = await page
    .locator(".cm-scroller")
    .evaluate((el) => el.scrollTop);
  await page
    .getByTestId("project-file-tree")
    .getByRole("treeitem", { name: "other.txt", exact: true })
    .click();
  await expect(page.locator(".cm-content")).toContainText("Other file");
  await page.getByRole("tab", { name: "lib.rs", exact: true }).click();
  await expect
    .poll(() => page.locator(".cm-scroller").evaluate((el) => el.scrollTop))
    .toBeGreaterThan(readingPosition - 5);
  await expect
    .poll(() => page.locator(".cm-scroller").evaluate((el) => el.scrollTop))
    .toBeLessThan(readingPosition + 5);
});

test.describe("touch workspace chat links and code copy", () => {
  test.use({ hasTouch: true });
  for (const width of [390, 1360]) {
    test(`document previews and per-block copy at ${width}px`, async ({ page }) => {
      await mockCcteamApi(page);
      await page.setViewportSize({ width, height: 1000 });
      await page.addInitScript(() => {
        Object.defineProperty(navigator, "clipboard", { configurable: true, value: {
          writeText: async (text: string) => { (window as typeof window & { copiedCode?: string }).copiedCode = text; },
        } });
      });
      const origin = new URL(page.url() === "about:blank" ? test.info().project.use.baseURL! : page.url()).origin;
      await page.route("**/api/v1/sessions/s1", route => route.fulfill({ json: {
        sid: "s1", events: [{ turn_id: "links-copy", role: "reviewer", user: "inspect", assistant:
          `[issue](/repo/docs/issue.md) [same site](${origin}/repo/docs/issue.md) [external](https://elsewhere.example/issue.md)\n\n` +
          '```ts\nconst answer = "<hello>";\n```\n\n```\nsecond block\n```',
        }],
      } }));
      await page.route("**/api/v1/projects/dev-team/files", route => route.fulfill({ json: {
        root: "/repo", paths: ["docs/", "docs/issue.md"], git_status: {}, truncated: false,
      } }));
      let minted = 0;
      await page.route("**/api/v1/projects/dev-team/files/preview", route => {
        expect(route.request().postDataJSON()).toEqual({ path: "docs/issue.md" });
        return route.fulfill({ json: {
          url: `/api/v1/projects/dev-team/files/preview/ticket-${++minted}/docs/issue.md`, expires_in: 3600,
        } });
      });
      await page.route("**/api/v1/projects/dev-team/files/share", route => {
        expect(route.request().postDataJSON()).toEqual({ path: "docs/issue.md" });
        return route.fulfill({ json: { url: "/s/k3v9x2m7q4tz/", expires_in: 86400 } });
      });
      await page.context().route("**/s/k3v9x2m7q4tz/", route => route.fulfill({
        contentType: "text/html", body: "<!doctype html><h1>Issue preview</h1>",
      }));
      await page.goto("/app/chat/s/s1");
      const expected = "/api/v1/projects/dev-team/files/preview/ticket-1/docs/issue.md";
      await expect(page.getByRole("link", { name: "issue", exact: true })).toHaveAttribute("href", expected);
      await expect(page.getByRole("link", { name: "same site", exact: true })).toHaveAttribute("href", expected);
      await expect(page.getByRole("link", { name: "external", exact: true })).toHaveAttribute("href", "https://elsewhere.example/issue.md");
      expect(minted).toBe(1);
      const popupEvent = page.waitForEvent("popup");
      await page.getByRole("link", { name: "same site", exact: true }).tap();
      const popup = await popupEvent;
      await expect(popup.getByRole("heading", { name: "Issue preview" })).toBeVisible();
      expect(popup.url()).toBe(`${origin}/s/k3v9x2m7q4tz/`);
      await popup.close();
      const buttons = page.locator("pre .code-copy");
      await expect(buttons).toHaveCount(2);
      await expect(buttons.first().locator("svg")).toBeVisible();
      await expect(buttons.first()).toHaveCSS("opacity", "1");
      await buttons.first().tap();
      await expect(buttons.first()).toHaveAttribute("aria-label", "已复制");
      expect(await page.evaluate(() => (window as typeof window & { copiedCode?: string }).copiedCode)).toBe('const answer = "<hello>";\n');
      await buttons.last().focus();
      await page.keyboard.press("Enter");
      expect(await page.evaluate(() => (window as typeof window & { copiedCode?: string }).copiedCode)).toBe("second block\n");
    });
  }
});

test("file workspace previews Markdown and opens the rendered document in a new page", async ({
  page,
}) => {
  await mockCcteamApi(page);
  await page.route("**/api/v1/projects/dev-team/files", (route) =>
    route.fulfill({
      json: {
        root: "/repo",
        paths: ["README.md"],
        git_status: {},
        truncated: false,
      },
    }),
  );
  await page.route("**/api/v1/projects/dev-team/file?*", (route) =>
    route.fulfill({
      json: {
        path: "README.md",
        content: "# Markdown document\n\n| Name | Value |",
        size: 44,
        binary: false,
      },
    }),
  );
  await page.route("**/api/v1/projects/dev-team/files/preview", (route) =>
    route.fulfill({
      json: {
        url: "/api/v1/projects/dev-team/files/preview/markdown/README.md",
        expires_in: 3600,
      },
    }),
  );
  const markdownResponse = {
    contentType: "text/html",
    headers: { "content-security-policy": "sandbox" },
    body: "<!doctype html><title>README.md</title><h1>Markdown document</h1><table><tr><td>world</td></tr></table>",
  };
  await page.route("**/files/preview/markdown/README.md", (route) => route.fulfill(markdownResponse));
  // A popup's initial navigation belongs to the context, before its Page
  // exists. Page-scoped mocks only cover the parent iframe request.
  await page.context().route("**/s/k3v9x2m7q4tz/", (route) => route.fulfill(markdownResponse));
  let shares = 0;
  await page.route("**/api/v1/projects/dev-team/files/share", (route) => {
    expect(route.request().postDataJSON()).toEqual({ path: "README.md" });
    shares += 1;
    return route.fulfill({ json: { url: "/s/k3v9x2m7q4tz/", expires_in: 86400 } });
  });
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/app/chat/s/s1");
  await page.getByTestId("files-toggle").click();
  await page
    .getByTestId("project-file-tree")
    .getByRole("treeitem", { name: "README.md", exact: true })
    .click();
  await expect(
    page
      .frameLocator("iframe.files-preview")
      .getByRole("heading", { name: "Markdown document" }),
  ).toBeVisible();
  await page.getByRole("button", { name: /^(源码|Source)$/ }).click();
  await expect(page.locator(".cm-content")).toContainText(
    "# Markdown document",
  );
  await page.getByRole("button", { name: /^(预览|Preview)$/ }).click();
  // Previewing alone creates no share link; copying and opening do.
  expect(shares).toBe(0);
  await page.getByRole("button", { name: /复制分享链接|Copy share link/ }).click();
  await expect(page.getByRole("button", { name: /^(已复制|Copied)$/ })).toBeVisible();
  const copied = await page.evaluate(() => navigator.clipboard.readText());
  expect(copied).toBe(`${new URL(page.url()).origin}/s/k3v9x2m7q4tz/`);
  const popup = page.waitForEvent("popup");
  await page
    .getByRole("link", { name: /新标签页打开|Open in new tab/ })
    .click();
  const standalone = await popup;
  await expect(
    standalone.getByRole("heading", { name: "Markdown document" }),
  ).toBeVisible();
  await expect(standalone).toHaveTitle("README.md");
  expect(standalone.url()).toBe(copied);
});

// #251 — the unified right workspace lives in the shell, above the per-sid
// conversation view: a session switch keeps Files (open file + reading
// position), tabs are remembered per identity × project, and a phone gets a
// full-screen overlay.
async function mockTwoProjectWorkspace(page: Page) {
  await mockCcteamApi(page);
  const opsRow = { ...dashboardRows[0], slug: "ops", path: "/home/u/ops" };
  await page.route("**/api/v1/projects", (route) => route.fulfill({ json: [...dashboardRows, opsRow] }));
  await page.route("**/api/v1/projects/dev-team/sessions", (route) =>
    route.fulfill({ json: [sessionRows[0], { ...sessionRows[0], sid: "s2", title: "第二个会话" }] }),
  );
  await page.route("**/api/v1/projects/ops/sessions", (route) =>
    route.fulfill({ json: [{ ...sessionRows[0], sid: "s3", project: "ops", title: "运维会话" }] }),
  );
  await page.route("**/api/v1/projects/ops/sessions/history", (route) => route.fulfill({ json: [] }));
  await page.route("**/api/v1/sessions/s3", (route) => route.fulfill({ json: { sid: "s3", events: [] } }));
  const contexts: string[] = [];
  await page.route("**/api/v1/sessions/*/context", (route) => {
    const sid = new URL(route.request().url()).pathname.split("/").at(-2)!;
    contexts.push(sid);
    return route.fulfill({ json: { sid, live: false, breakdown: null } });
  });
  for (const slug of ["dev-team", "ops"]) {
    await page.route(`**/api/v1/projects/${slug}/files`, (route) =>
      route.fulfill({ json: { root: `/repo/${slug}`, paths: ["src/", "src/lib.rs"], git_status: {}, truncated: false } }),
    );
    await page.route(`**/api/v1/projects/${slug}/file?*`, (route) =>
      route.fulfill({
        json: {
          path: "src/lib.rs",
          content: Array.from({ length: 200 }, (_, i) => `// ${slug} line ${i + 1}`).join("\n"),
          size: 4000,
          binary: false,
        },
      }),
    );
  }
  return contexts;
}

test("switching sessions keeps the open file and its reading position; Context follows the sid", async ({ page }) => {
  const contexts = await mockTwoProjectWorkspace(page);
  await page.goto("/app/chat/s/s1");
  await page.getByTestId("files-toggle").click();
  await page.getByTestId("project-file-tree").getByRole("treeitem", { name: "src", exact: true }).click();
  await page.getByTestId("project-file-tree").getByRole("treeitem", { name: "lib.rs", exact: true }).dblclick();
  await expect(page.locator(".cm-content")).toContainText("dev-team line 1");
  await page.locator(".cm-scroller").hover();
  await page.mouse.wheel(0, 900);
  await expect.poll(() => page.locator(".cm-scroller").evaluate((el) => el.scrollTop)).toBeGreaterThan(400);
  const reading = await page.locator(".cm-scroller").evaluate((el) => el.scrollTop);

  await page.getByText("第二个会话").first().click();
  await expect(page).toHaveURL(/\/app\/chat\/s\/s2$/);
  await expect(page.getByTestId("conv-title")).toHaveText("第二个会话");
  await expect(page.getByRole("tab", { name: "lib.rs", exact: true })).toBeVisible();
  await expect(page.getByTestId("files-toggle")).toHaveAttribute("aria-pressed", "true");
  await expect
    .poll(() => page.locator(".cm-scroller").evaluate((el) => el.scrollTop))
    .toBeGreaterThan(reading - 5);

  await page.getByTestId("ctx-toggle").click();
  await expect(page.getByTestId("context-panel")).toBeVisible();
  await page.getByText("评审登录页").first().click();
  await expect(page.getByTestId("context-panel")).toBeVisible();
  await expect.poll(() => contexts).toEqual(["s2", "s1"]);
  await page.getByTestId("ws-tab-files").click();
  await expect(page.getByRole("tab", { name: "lib.rs", exact: true })).toBeVisible();
});

test("workspace maximizes over the conversation and restores the previous split", async ({ page }) => {
  await mockTwoProjectWorkspace(page);
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.addInitScript(() =>
    localStorage.setItem("ccteam.workspace.layout", JSON.stringify({ "session-chat": 65, "session-right-workspace": 35 })),
  );
  await page.goto("/app/chat/s/s1");
  await page.getByTestId("files-toggle").click();
  const host = (await page.getByTestId("workspace-host").boundingBox())!;
  const docked = (await page.getByTestId("right-workspace").boundingBox())!;
  expect(Math.abs(docked.width / host.width - 0.35)).toBeLessThan(0.02);
  await page.getByTestId("ws-maximize").click();
  await expect(page.getByTestId("conversation-view")).not.toBeVisible();
  const full = (await page.getByTestId("right-workspace").boundingBox())!;
  expect(Math.abs(full.width - host.width)).toBeLessThan(2);
  await page.getByTestId("ws-maximize").click();
  await expect(page.getByTestId("conversation-view")).toBeVisible();
  const restored = (await page.getByTestId("right-workspace").boundingBox())!;
  expect(Math.abs(restored.width - docked.width)).toBeLessThan(2);
  // Collapse keeps the tab; the header button brings it back at the same width.
  await page.getByTestId("ws-collapse").click();
  await expect(page.getByTestId("right-workspace")).not.toBeVisible();
  await expect(page.getByTestId("files-toggle")).toBeFocused();
  await page.getByTestId("files-toggle").click();
  const reopened = (await page.getByTestId("right-workspace").boundingBox())!;
  expect(Math.abs(reopened.width - docked.width)).toBeLessThan(2);
  expect(JSON.parse((await page.evaluate(() => localStorage.getItem("ccteam.workspace.layout")))!)).toEqual({
    "session-chat": 65,
    "session-right-workspace": 35,
  });
});

test("only an on-screen split separator claims the resize cursor; the sidebar keeps its own", async ({ page }) => {
  await mockTwoProjectWorkspace(page);
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/app/chat/s/s1");
  // The cursor under the pointer, after the library's pointer tracking ran.
  const cursorAt = async (x: number, y: number) => {
    await page.mouse.move(x, y);
    return page.evaluate(([px, py]) => {
      const el = document.elementFromPoint(px, py);
      return el ? getComputedStyle(el).cursor : "";
    }, [x, y]);
  };
  const side = (await page.getByTestId("sidebar").boundingBox())!;
  const sidebarCursors = async () => {
    const out: string[] = [];
    for (const fx of [0.02, 0.5, 0.98]) {
      for (const fy of [0.02, 0.5, 0.95]) out.push(await cursorAt(side.x + side.width * fx, side.y + side.height * fy));
    }
    return out;
  };
  const noResize = (cursors: string[]) => cursors.filter((c) => /resize/.test(c));

  // Workspace closed: the hidden panel + separator must not turn the gap up
  // to the chat panel (= the whole sidebar) into a resize handle.
  await expect(page.getByTestId("right-workspace")).not.toBeVisible();
  expect(noResize(await sidebarCursors())).toEqual([]);

  // Docked: the separator still resizes, the sidebar still does not.
  await page.getByTestId("files-toggle").click();
  await expect(page.getByTestId("file-workspace")).toBeVisible();
  expect(noResize(await sidebarCursors())).toEqual([]);
  const sep = (await page.locator(".outer-separator").boundingBox())!;
  expect(await cursorAt(sep.x + sep.width / 2, sep.y + sep.height / 2)).toMatch(/resize/);

  // Maximized: the hidden conversation panel must not claim it either.
  await page.getByTestId("ws-maximize").click();
  await expect(page.getByTestId("conversation-view")).not.toBeVisible();
  expect(noResize(await sidebarCursors())).toEqual([]);
});

test("a pane opened before the session list arrives stays open", async ({ page }) => {
  await mockTwoProjectWorkspace(page);
  let arrived = false;
  await page.route("**/api/v1/projects/dev-team/sessions", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 1_200));
    arrived = true;
    return route.fulfill({ json: [sessionRows[0]] });
  });
  await page.goto("/app/chat/s/s1");
  await page.getByTestId("ctx-toggle").click();
  expect(arrived, "clicked while the project was still unknown").toBe(false);
  // Only once the list is on screen has the workspace learned its project.
  await expect(page.locator(".conv-head")).toContainText("评审登录页");
  await expect(page.getByTestId("files-toggle")).toBeEnabled();
  expect(arrived).toBe(true);
  await expect(page.getByTestId("context-panel")).toBeVisible();
  await expect(page.getByTestId("ctx-toggle")).toHaveAttribute("aria-pressed", "true");
});

test("workspace tabs are remembered per project and survive a reload", async ({ page }) => {
  await mockTwoProjectWorkspace(page);
  await page.goto("/app/chat/s/s1");
  await page.getByTestId("ctx-toggle").click();
  await expect(page.getByTestId("context-panel")).toBeVisible();

  // Another project: its own (empty) workspace; open Files there.
  await page.getByText("运维会话").first().click();
  await expect(page.getByTestId("conv-title")).toHaveText("运维会话");
  await expect(page.getByTestId("right-workspace")).not.toBeVisible();
  await page.getByTestId("files-toggle").click();
  await expect(page.locator(".files-project")).toHaveText("ops");
  await expect(page.getByTestId("ws-tab-context")).toHaveCount(0);

  // Back to the first project: its Context tab, not ops' Files.
  await page.getByText("第二个会话").first().click();
  await expect(page.getByTestId("context-panel")).toBeVisible();
  await expect(page.getByTestId("ws-tab-files")).toHaveCount(0);

  await page.reload();
  await expect(page.getByTestId("context-panel")).toBeVisible();
  await expect(page.getByTestId("ctx-toggle")).toHaveAttribute("aria-pressed", "true");
  expect(await page.evaluate(() => Object.keys(localStorage).filter((key) => key.startsWith("ccteam.workspace.tabs:")).sort())).toEqual([
    "ccteam.workspace.tabs:admin:dev-team",
    "ccteam.workspace.tabs:admin:ops",
  ]);
});

test("phone: the workspace is a full-screen overlay; back returns to the chat", async ({ page }) => {
  await mockTwoProjectWorkspace(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/app/chat/s/s1");
  await page.getByTestId("ctx-toggle").click();
  await expect(page.getByTestId("context-panel")).toBeVisible();
  const overlay = (await page.getByTestId("right-workspace").boundingBox())!;
  expect(overlay).toEqual({ x: 0, y: 0, width: 390, height: 844 });
  // It covers the conversation, header included; the hamburger stays reachable.
  expect(
    await page.getByTestId("conv-title").evaluate((title) => {
      const box = title.getBoundingClientRect();
      return !!document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)?.closest('[data-testid="right-workspace"]');
    }),
  ).toBe(true);
  expect(
    await page.getByTestId("hamb").evaluate((button) => {
      const box = button.getBoundingClientRect();
      return document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)?.closest("button") === button;
    }),
  ).toBe(true);
  await expect(page.getByTestId("ws-maximize")).toHaveCount(0);
  await page.getByRole("button", { name: /返回聊天|Back to chat/ }).click();
  await expect(page.getByTestId("right-workspace")).not.toBeVisible();
  await expect(page.getByTestId("ctx-toggle")).toBeFocused();
  await expect(page.getByTestId("conversation-view")).toBeVisible();
});
