// v0.8.7 W4 (DD.1) — per-sid transcript keying tests.
//
// THE invariant under test: two gateway sessions (`s1`, `s2`) never share a
// transcript buffer (the v0.8.3 flat-localStorage bug). Pure module → runs
// under node env (no jsdom) with an injected in-memory store.

import { describe, expect, it, vi } from "vitest";

import {
  appendEvent,
  appendRow,
  currentTurnFold,
  dropStaleTranscripts,
  eventToRow,
  foldActivity,
  emptyFold,
  FOLD_STEPS_CAP,
  historyToRows,
  leadingClosingStatus,
  loadRows,
  mergeHistory,
  recentHistoryTurns,
  renderFold,
  rowsKeyFor,
  saveRows,
  ROWS_CAP,
  type TranscriptRow,
} from "./chatTranscript";
import type { SessionActivity, SessionEvent } from "../hooks/useSessionEvents";
import type { SessionHistoryEvent } from "../lib/sessionsApi";

/** Minimal in-memory Storage for node-env tests. */
function memStore(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (k: string) => map.get(k) ?? null,
    key: (i: number) => Array.from(map.keys())[i] ?? null,
    removeItem: (k: string) => map.delete(k),
    setItem: (k: string, v: string) => void map.set(k, v),
  };
}

const row = (id: string, content: string): TranscriptRow => ({
  id,
  kind: "assistant",
  content,
});

describe("chatTranscript per-sid keying", () => {
  it("derives a distinct localStorage key per sid (no shared flat buffer)", () => {
    expect(rowsKeyFor("s1")).not.toBe(rowsKeyFor("s2"));
    // and it is NOT the old flat key that mixed sessions.
    expect(rowsKeyFor("s1")).not.toBe("ccteam.chat.rows.v1");
    expect(rowsKeyFor("s1")).toContain("s1");
  });

  it("two sids do not mix: save/load are isolated", () => {
    const store = memStore();
    saveRows("s1", [row("a", "hello from s1")], store);
    saveRows("s2", [row("b", "hello from s2")], store);

    const s1 = loadRows("s1", store);
    const s2 = loadRows("s2", store);

    expect(s1).toHaveLength(1);
    expect(s2).toHaveLength(1);
    expect(s1[0].content).toBe("hello from s1");
    expect(s2[0].content).toBe("hello from s2");
    // s1's buffer never contains s2's row and vice versa.
    expect(s1.some((r) => r.content.includes("s2"))).toBe(false);
    expect(s2.some((r) => r.content.includes("s1"))).toBe(false);
  });

  it("loadRows returns [] for an unknown sid (clean switch, nothing stale)", () => {
    const store = memStore();
    saveRows("s1", [row("a", "x")], store);
    expect(loadRows("s9", store)).toEqual([]);
  });

  it("loadRows tolerates garbage / missing storage", () => {
    const store = memStore();
    store.setItem(rowsKeyFor("s1"), "not-json");
    expect(loadRows("s1", store)).toEqual([]);
    // no store at all (node default) → []
    expect(loadRows("s1", undefined)).toEqual([]);
  });

  it("never reads rows cached in an older shape: a sliding window then cannot mis-key them", () => {
    const turns: SessionHistoryEvent[] = Array.from({ length: 101 }, (_, i) => ({
      turn_id: `t${i + 1}`,
      ts: "x",
      role: "",
      user: i < 2 ? "same" : `q${i + 1}`,
      assistant: i < 2 ? "same answer" : `a${i + 1}`,
    }));
    // What the previous page cached for turns 1–100: history rows with no
    // turn identity, under the previous version's key.
    const store = memStore();
    const cached = historyToRows(turns.slice(0, 100)).map(({ id, kind, content, ts }) => ({ id, kind, content, ts }));
    store.setItem("ccteam.chat.rows.v3.s1", JSON.stringify(cached));
    const mounted = loadRows("s1", store);
    expect(mounted).toEqual([]);
    // The reseed (turns 2–101), then "load earlier" (turn 1).
    const rows = [...historyToRows(turns.slice(0, 1)), ...mergeHistory(mounted, historyToRows(turns.slice(1)), [], 0)];
    const ids = rows.map((r) => r.id);
    expect(new Set(ids).size).toBe(202);
    // What this page saves and reloads keeps each turn's own key.
    saveRows("s1", rows.slice(2), store);
    const reloaded = mergeHistory(loadRows("s1", store), historyToRows(turns.slice(1)), [], 0);
    expect(reloaded.slice(0, 2).map((r) => r.id)).toEqual(["t2-u", "t2-a"]);
  });

  it("drops this app's transcript caches of other versions, keeps everything else, never throws", () => {
    const store = memStore();
    for (const key of ["ccteam.chat.rows.v1", "ccteam.chat.rows.v3.s1", "ccteam.chat.rows.v3.s2", "ccteam.workspace.tabs:me:alpha", "other"]) {
      store.setItem(key, "[]");
    }
    store.setItem(rowsKeyFor("s1"), "[]");
    dropStaleTranscripts(store);
    expect([...Array(store.length).keys()].map((i) => store.key(i)).sort()).toEqual(
      [rowsKeyFor("s1"), "ccteam.workspace.tabs:me:alpha", "other"].sort(),
    );
    const broken = {
      get length(): number {
        throw new Error("SecurityError");
      },
      key: () => null,
      removeItem: () => {},
    };
    expect(() => dropStaleTranscripts(broken)).not.toThrow();
    expect(() => dropStaleTranscripts(undefined)).not.toThrow();
  });

  it("the first load of a page drops stale transcript caches, once", async () => {
    vi.resetModules();
    const fresh = await import("./chatTranscript");
    const store = memStore();
    store.setItem("ccteam.chat.rows.v3.s1", "[]");
    fresh.loadRows("s1", store);
    expect(store.getItem("ccteam.chat.rows.v3.s1")).toBeNull();
    store.setItem("ccteam.chat.rows.v3.s2", "[]");
    fresh.loadRows("s2", store);
    expect(store.getItem("ccteam.chat.rows.v3.s2")).toBe("[]");
  });

  it("appendRow caps the ring buffer at ROWS_CAP (oldest drop)", () => {
    let rows: TranscriptRow[] = [];
    for (let i = 0; i < ROWS_CAP + 25; i++) {
      rows = appendRow(rows, row(`r${i}`, String(i)));
    }
    expect(rows).toHaveLength(ROWS_CAP);
    // oldest (r0..) dropped; newest kept.
    expect(rows[rows.length - 1].content).toBe(String(ROWS_CAP + 24));
    expect(rows[0].content).toBe(String(25));
  });
});

describe("chatTranscript eventToRow", () => {
  it("does not render session lifecycle frames as conversation content", () => {
    expect(
      eventToRow(ev({ kind: "session_lifecycle", content: "session evicted: s4" })),
    ).toBeNull();
  });

  const ev = (e: Partial<SessionEvent>): SessionEvent => ({
    kind: "answer",
    content: "",
    ...e,
  });

  it("maps an answer with content to an assistant bubble", () => {
    const r = eventToRow(ev({ kind: "answer", content: "hi there", id: "e1" }));
    expect(r).not.toBeNull();
    expect(r!.kind).toBe("assistant");
    expect(r!.content).toBe("hi there");
    expect(r!.id).toBe("e1");
  });

  it("does not render an empty status-only answer as a bubble", () => {
    expect(
      eventToRow(
        ev({
          kind: "answer",
          content: "",
          status: { model: "m", context: null, turn: 2, cost_usd: null, tokens_total: null },
        }),
      ),
    ).toBeNull();
  });

  it("carries the server-side ts from the SSE frame onto the row (WEB-TS-1)", () => {
    const ts = "2026-08-17T01:02:03Z";
    const assistant = eventToRow(ev({ kind: "answer", content: "hi", id: "e1", ts }));
    expect(assistant!.ts).toBe(ts);
    const approval = eventToRow(
      ev({ content: "needs ok", options: [{ label: "OK", id: "allow" }], ts }),
    );
    expect(approval!.ts).toBe(ts);
    const system = eventToRow(ev({ kind: "progress", content: "turn done", done: true, ts }));
    expect(system!.ts).toBe(ts);
    // No ts on the frame ⇒ no ts on the row (old daemons stay timeless).
    expect(eventToRow(ev({ kind: "answer", content: "hi" }))!.ts).toBeUndefined();
  });

  it("appendEvent stamps a fresh fold row with the frame ts (WEB-TS-1)", () => {
    const rows = appendEvent([], {
      kind: "activity",
      content: "",
      ts: "2026-08-17T01:02:03Z",
      activity: {
        kind: "tool_call",
        name: "Bash",
        summary: "Bash(ls)",
        status: "started",
        item_id: "t1",
      },
    });
    expect(rows[0]!.ts).toBe("2026-08-17T01:02:03Z");
  });

  it("maps an event with options to an approval row carrying token + ids (R-H1)", () => {
    const r = eventToRow(
      ev({
        kind: "answer",
        content: "session s2 wants to run rm -rf",
        options: [
          { label: "✅ Approve", id: "allow" },
          { label: "⛔ Deny", id: "deny" },
        ],
        token: "pcafef00d",
      }),
    );
    expect(r).not.toBeNull();
    expect(r!.kind).toBe("approval");
    expect(r!.options).toEqual([
      { label: "✅ Approve", id: "allow" },
      { label: "⛔ Deny", id: "deny" },
    ]);
    // The token rides onto the row so the resolve POST can carry it (R-H1).
    expect(r!.token).toBe("pcafef00d");
    expect(r!.content).toContain("wants to run");
  });

  it("maps an activity event to a compact activity row carrying the payload (v0.8.19)", () => {
    const r = eventToRow(
      ev({
        kind: "activity",
        content: "Bash(ls -la)",
        id: "act1",
        activity: {
          kind: "tool_call",
          name: "Bash",
          summary: "Bash(ls -la)",
          status: "started",
          item_id: "t1",
        },
      }),
    );
    expect(r).not.toBeNull();
    expect(r!.kind).toBe("activity");
    expect(r!.content).toBe("Bash(ls -la)");
    expect(r!.id).toBe("act1");
    // The structured activity rides onto the row (so SessionView picks an icon).
    expect(r!.activity).toMatchObject({ kind: "tool_call", name: "Bash" });
  });

  it("falls back to the event content when an activity frame has no summary", () => {
    const r = eventToRow(ev({ kind: "activity", content: "$ cargo build" }));
    expect(r).not.toBeNull();
    expect(r!.kind).toBe("activity");
    expect(r!.content).toBe("$ cargo build");
  });

  it("drops an activity frame with nothing to show", () => {
    expect(eventToRow(ev({ kind: "activity", content: "" }))).toBeNull();
  });

  it("drops empty non-final progress (status churn is noise)", () => {
    expect(eventToRow(ev({ kind: "progress", content: "" }))).toBeNull();
  });

  it("surfaces a finalizing progress with text as a system note", () => {
    const r = eventToRow(ev({ kind: "progress", content: "turn done", done: true }));
    expect(r).not.toBeNull();
    expect(r!.kind).toBe("system");
  });

  it("a card sealed mid-turn reads its own text, never a hardcoded `done` (#209)", () => {
    const r = eventToRow(
      ev({ id: "gateway-progress-s9-1", kind: "progress", content: "↳ 3 tools · 1 files", done: true }),
    );
    expect(r).toMatchObject({ kind: "system", content: "↳ 3 tools · 1 files" });
  });
});

describe("chatTranscript activity fold (v0.8.21 — mirrors IM ProgressFold)", () => {
  const act = (a: Partial<SessionActivity>): SessionActivity => ({
    kind: "tool_call",
    name: "Bash",
    summary: "",
    status: "started",
    item_id: "",
    step_id: "",
    ...a,
  });
  const actEv = (a: Partial<SessionActivity>, id?: string): SessionEvent => ({
    kind: "activity",
    content: "",
    id,
    activity: act(a),
  });

  it("folds a run of tool steps into ONE counter row by category", () => {
    let rows: TranscriptRow[] = [];
    for (let i = 0; i < 40; i++)
      rows = appendEvent(rows, actEv({ name: "Bash", item_id: `b${i}` }));
    for (let i = 0; i < 15; i++)
      rows = appendEvent(rows, actEv({ name: "Read", item_id: `r${i}` }));
    for (let i = 0; i < 16; i++)
      rows = appendEvent(rows, actEv({ name: "Edit", item_id: `e${i}` }));
    // 71 activity frames → exactly ONE folded row.
    expect(rows).toHaveLength(1);
    expect(rows[0].kind).toBe("activity");
    expect(rows[0].content).toBe("⏳ working… · 🔧 bash ×40 · 📖 read ×15 · ✏️ edit ×16");
  });

  it("counts each tool ONCE across its start↔complete pair (dedup by item_id)", () => {
    let rows: TranscriptRow[] = [];
    rows = appendEvent(rows, actEv({ name: "Bash", item_id: "t1", status: "started" }));
    rows = appendEvent(rows, actEv({ name: "Bash", item_id: "t1", status: "completed" }));
    expect(rows).toHaveLength(1);
    expect(rows[0].content).toBe("⏳ working… · 🔧 bash ×1");
  });

  it("folds command_exec/file_change/web_search into bash/edit/web buckets", () => {
    let rows: TranscriptRow[] = [];
    rows = appendEvent(rows, actEv({ kind: "command_exec", name: "bash", item_id: "c1" }));
    rows = appendEvent(rows, actEv({ kind: "file_change", name: "modified", item_id: "f1" }));
    rows = appendEvent(rows, actEv({ kind: "web_search", name: "web", item_id: "w1" }));
    expect(rows[0].content).toBe("⏳ working… · 🔧 bash ×1 · ✏️ edit ×1 · 🔎 web ×1");
  });

  it("folds an unknown tool under the wrench keeping its lowercased name", () => {
    let rows: TranscriptRow[] = [];
    rows = appendEvent(rows, actEv({ name: "Agent", item_id: "a1" }));
    expect(rows[0].content).toBe("⏳ working… · 🔧 agent ×1");
  });

  it("renders 💭 thinking… when only reasoning has happened (no tool bucket)", () => {
    let rows: TranscriptRow[] = [];
    rows = appendEvent(rows, actEv({ kind: "thinking", name: "", item_id: "rz" }));
    rows = appendEvent(rows, actEv({ kind: "thinking", name: "", item_id: "rz" })); // same item → no-op
    expect(rows).toHaveLength(1);
    expect(rows[0].content).toBe("💭 thinking…");
    // a tool after thinking flips the head to ⏳ working… (thinking not counted).
    rows = appendEvent(rows, actEv({ name: "Bash", item_id: "b1" }));
    expect(rows[0].content).toBe("⏳ working… · 🔧 bash ×1");
  });

  it("a non-activity event closes the fold — the next activity starts a fresh one", () => {
    let rows: TranscriptRow[] = [];
    rows = appendEvent(rows, actEv({ name: "Bash", item_id: "b1" }));
    rows = appendEvent(rows, { kind: "answer", content: "done", id: "a1" });
    rows = appendEvent(rows, actEv({ name: "Read", item_id: "r1" }));
    expect(rows.map((r) => r.kind)).toEqual(["activity", "assistant", "activity"]);
    expect(rows[0].content).toBe("⏳ working… · 🔧 bash ×1");
    expect(rows[2].content).toBe("⏳ working… · 📖 read ×1");
  });

  it("a bare activity frame (no payload) falls back to a single content row", () => {
    const rows = appendEvent([], { kind: "activity", content: "$ cargo build" });
    expect(rows).toHaveLength(1);
    expect(rows[0].kind).toBe("activity");
    expect(rows[0].content).toBe("$ cargo build");
    expect(rows[0].fold).toBeUndefined();
  });

  it("lists every step once, marking a tool done when it completes", () => {
    let rows: TranscriptRow[] = [];
    rows = appendEvent(rows, actEv({ name: "Bash", summary: "Bash(ls)", item_id: "t1", step_id: "n-1-t1" }));
    rows = appendEvent(rows, actEv({ kind: "thinking", name: "", summary: "weighing", item_id: "r1", step_id: "n-1-r1", status: "update" }));
    rows = appendEvent(rows, actEv({ kind: "thinking", name: "", summary: "weighing", item_id: "r1", step_id: "n-1-r1", status: "update" }));
    expect(rows[0].fold?.steps?.map((s) => [s.item_id, s.done])).toEqual([
      ["t1", false],
      ["r1", true],
    ]);
    rows = appendEvent(rows, actEv({ name: "Bash", summary: "Bash(ls)", item_id: "t1", step_id: "n-1-t1", status: "completed" }));
    expect(rows).toHaveLength(1);
    expect(rows[0].fold?.steps?.[0]).toEqual({
      item_id: "t1",
      step_id: "n-1-t1",
      kind: "tool_call",
      name: "Bash",
      summary: "Bash(ls)",
      done: true,
    });
    expect(rows[0].content).toBe("⏳ working… · 🔧 bash ×1");
  });

  it("keeps only the newest FOLD_STEPS_CAP steps while counting all", () => {
    let fold = emptyFold();
    for (let i = 0; i < FOLD_STEPS_CAP + 5; i++)
      fold = foldActivity(fold, act({ name: "Read", item_id: `r${i}` }));
    expect(fold.steps).toHaveLength(FOLD_STEPS_CAP);
    expect(fold.steps?.[0]?.item_id).toBe("r5");
    expect(renderFold(fold)).toBe(`⏳ working… · 📖 read ×${FOLD_STEPS_CAP + 5}`);
  });

  it("a fold persisted before the step list existed still folds", () => {
    const legacy = { seen: ["a"], buckets: [{ emoji: "🔧", label: "bash", count: 1 }], thinking: false };
    const next = foldActivity(legacy, act({ name: "Read", item_id: "b" }));
    expect(next.steps?.map((s) => s.item_id)).toEqual(["b"]);
    expect(renderFold(next)).toBe("⏳ working… · 🔧 bash ×1 · 📖 read ×1");
  });

  it("foldActivity/renderFold are pure (no mutation of prev)", () => {
    const a = emptyFold();
    const b = foldActivity(a, act({ name: "Bash", item_id: "x" }));
    expect(a.buckets).toHaveLength(0); // prev untouched
    expect(renderFold(b)).toBe("⏳ working… · 🔧 bash ×1");
  });
});

describe("chatTranscript interim answers and the turn boundary (#209)", () => {
  const STATUS = { model: "m", context: null, turn: 3, cost_usd: null, tokens_total: null };
  const step = (item: string, name = "Bash"): SessionEvent => ({
    kind: "activity",
    content: "",
    activity: { kind: "tool_call", name, summary: "", status: "started", item_id: item },
  });

  it("an interim answer is a live bubble; the status-only boundary footers it, no empty bubble", () => {
    let rows: TranscriptRow[] = [{ id: "u1", kind: "user", content: "go" }];
    rows = appendEvent(rows, step("b1"));
    rows = appendEvent(rows, { id: "p1", kind: "progress", content: "↳ 1 tools · 0 files", done: true });
    rows = appendEvent(rows, { id: "a1", kind: "answer", content: "checking…", interim: true });
    rows = appendEvent(rows, step("r1", "Read"));
    rows = appendEvent(rows, { id: "a2", kind: "answer", content: "found it", interim: true });
    expect(rows.map((r) => r.kind)).toEqual(["user", "activity", "system", "assistant", "activity", "assistant"]);
    expect(rows[3]!.status).toBeUndefined();
    expect(rows[5]!.status).toBeUndefined();

    rows = appendEvent(rows, { id: "st", kind: "answer", content: "", status: STATUS });
    expect(rows).toHaveLength(6); // no bubble for the closing frame
    expect(rows[5]!.status).toEqual(STATUS); // the turn's last answer carries the footer
    expect(rows[3]!.status).toBeUndefined();
  });

  it("the footer walks back over activity/system rows but never past the turn's user row", () => {
    let rows: TranscriptRow[] = [{ id: "a0", kind: "assistant", content: "earlier" }];
    rows = appendEvent(rows, { id: "a1", kind: "answer", content: "said", interim: true });
    rows = appendEvent(rows, step("b1"));
    rows = appendEvent(rows, { id: "p1", kind: "progress", content: "✅ done · 1 tools", done: true });
    rows = appendEvent(rows, { id: "st", kind: "answer", content: "", status: STATUS });
    expect(rows[1]!.status).toEqual(STATUS);

    const asked: TranscriptRow[] = [
      { id: "a0", kind: "assistant", content: "unfinished" },
      { id: "u1", kind: "user", content: "next" },
    ];
    expect(appendEvent(asked, { id: "st2", kind: "answer", content: "", status: STATUS })).toBe(asked);

    const footered: TranscriptRow[] = [{ id: "a0", kind: "assistant", content: "x", status: STATUS }];
    const later = { ...STATUS, turn: 4 };
    expect(appendEvent(footered, { id: "st3", kind: "answer", content: "", status: later })).toBe(
      footered,
    );
  });

  it("the footer skips a standalone notice and lands on the turn's last interim reply", () => {
    let rows: TranscriptRow[] = [{ id: "u1", kind: "user", content: "go" }];
    rows = appendEvent(rows, { id: "a1", kind: "answer", content: "running the suite", interim: true });
    // A watchdog heads-up / slash reply: not an interim line, no status.
    rows = appendEvent(rows, { id: "w", kind: "answer", content: "⏱️ turn went silent" });
    expect(rows[2]).toMatchObject({ kind: "assistant", standalone: true });
    rows = appendEvent(rows, { id: "st", kind: "answer", content: "", status: STATUS });
    expect(rows[1]!.status).toEqual(STATUS);
    expect(rows[2]!.status).toBeUndefined();
    // Interim lines and the final reply are the turn's own, never standalone.
    expect(eventToRow({ kind: "answer", content: "x", interim: true })!.standalone).toBeUndefined();
    expect(eventToRow({ kind: "answer", content: "x", status: STATUS })!.standalone).toBeUndefined();
  });

  it("a boundary that carries the final reply is that reply's own bubble + footer", () => {
    const rows = appendEvent([], { id: "f", kind: "answer", content: "final", status: STATUS });
    expect(rows).toEqual([
      expect.objectContaining({ kind: "assistant", content: "final", status: STATUS }),
    ]);
  });

  it("currentTurnFold counts the whole turn across interim answers; the boundary resets it", () => {
    const on = (sid: string, ev: SessionEvent) => ({ ...ev, sid });
    const events = [
      on("s1", step("b1")),
      on("s1", { kind: "answer", content: "checking…", interim: true }),
      on("s2", step("x1", "Edit")),
      on("s1", step("r1", "Read")),
    ];
    expect(renderFold(currentTurnFold(events, "s1"))).toBe("⏳ working… · 🔧 bash ×1 · 📖 read ×1");
    const ended = [...events, on("s1", { kind: "answer", content: "", status: STATUS })];
    expect(currentTurnFold(ended, "s1")).toEqual(emptyFold());
    expect(renderFold(currentTurnFold(ended, "s2"))).toBe("⏳ working… · ✏️ edit ×1");
    // A reply with no interim marker ends the turn too, status or not.
    const replied = [...events, on("s1", { kind: "answer", content: "plain reply" })];
    expect(currentTurnFold(replied, "s1")).toEqual(emptyFold());
  });
});

describe("chatTranscript historyToRows", () => {
  it("expands mirrored turns into user+assistant rows", () => {
    const events: SessionHistoryEvent[] = [
      { turn_id: "t1", ts: "2026-06-06T00:00:00Z", role: "cto", user: "hi", assistant: "hello" },
      { turn_id: "t2", ts: "2026-06-06T00:01:00Z", role: "cto", user: "", assistant: "just a reply" },
    ];
    const rows = historyToRows(events);
    expect(rows).toHaveLength(3);
    expect(rows[0]).toMatchObject({ kind: "user", content: "hi" });
    expect(rows[1]).toMatchObject({ kind: "assistant", content: "hello" });
    expect(rows[2]).toMatchObject({ kind: "assistant", content: "just a reply" });
  });

  it("flows the turn ts onto both rows of the turn (WEB-TS-1)", () => {
    const events: SessionHistoryEvent[] = [
      { turn_id: "t1", ts: "2026-06-06T00:00:00Z", role: "cto", user: "hi", assistant: "hello" },
    ];
    const rows = historyToRows(events);
    expect(rows.map((r) => r.ts)).toEqual(["2026-06-06T00:00:00Z", "2026-06-06T00:00:00Z"]);
  });

  it("a status-only closing row is no bubble; its status footers the turn's last answer (#209)", () => {
    const status = { model: "m", context: null, turn: 7, cost_usd: null, tokens_total: null };
    const events: SessionHistoryEvent[] = [
      { turn_id: "t1", ts: "2026-09-25T00:00:00Z", role: "", user: "go", assistant: "" },
      { turn_id: "t2", ts: "2026-09-25T00:01:00Z", role: "", user: "", assistant: "checking…" },
      { turn_id: "t3", ts: "2026-09-25T00:09:00Z", role: "", user: "", assistant: "all green" },
      { turn_id: "t4", ts: "2026-09-25T00:09:01Z", role: "", user: "", assistant: "", status },
    ];
    const rows = historyToRows(events);
    expect(rows.map((r) => [r.kind, r.content])).toEqual([
      ["user", "go"],
      ["assistant", "checking…"],
      ["assistant", "all green"],
    ]);
    expect(rows[1]!.status).toBeUndefined(); // interim stays footer-less
    expect(rows[2]!.status).toEqual(status);
  });

  it("a closing row never footers another turn's answer", () => {
    const prev = { model: "m", context: null, turn: 1, cost_usd: null, tokens_total: null };
    const next = { ...prev, turn: 2 };
    const rows = historyToRows([
      { turn_id: "t1", ts: "a", role: "", user: "", assistant: "earlier", status: prev },
      { turn_id: "t2", ts: "b", role: "", user: "", assistant: "", status: next },
      { turn_id: "t3", ts: "c", role: "", user: "", assistant: "unfinished" },
      { turn_id: "t4", ts: "d", role: "", user: "new question", assistant: "" },
      { turn_id: "t5", ts: "e", role: "", user: "", assistant: "", status: next },
    ]);
    expect(rows.map((r) => r.content)).toEqual(["earlier", "unfinished", "new question"]);
    expect(rows[0]!.status).toEqual(prev); // already footered: kept
    expect(rows[1]!.status).toBeUndefined(); // behind the new turn's user row
  });

  it("a closing row that starts a page footers the earlier page's last reply on load-earlier", () => {
    const status = { model: "m", context: null, turn: 9, cost_usd: null, tokens_total: null };
    const newer: SessionHistoryEvent[] = [
      { turn_id: "t4", ts: "d", role: "", user: "", assistant: "", status },
      { turn_id: "t5", ts: "e", role: "", user: "next", assistant: "" },
    ];
    const older: SessionHistoryEvent[] = [
      { turn_id: "t2", ts: "b", role: "", user: "go", assistant: "" },
      { turn_id: "t3", ts: "c", role: "", user: "", assistant: "long answer" },
    ];
    expect(historyToRows(newer).map((r) => r.content)).toEqual(["next"]);
    const carried = leadingClosingStatus(newer);
    expect(carried).toEqual(status);
    const earlier = historyToRows(older, carried);
    expect(earlier[1]).toMatchObject({ content: "long answer", status });
    // A page whose closing row follows its own reply carries nothing over.
    expect(leadingClosingStatus([...older, newer[0]!])).toBeUndefined();
    expect(leadingClosingStatus(older)).toBeUndefined();
  });

  it("recentHistoryTurns skips closing rows (nothing to show) when picking the last N", () => {
    const status = { model: "m", context: null, turn: 2, cost_usd: null, tokens_total: null };
    const events: SessionHistoryEvent[] = [
      { turn_id: "t1", ts: "a", role: "", user: "go", assistant: "" },
      { turn_id: "t2", ts: "b", role: "", user: "", assistant: "one" },
      { turn_id: "t3", ts: "c", role: "", user: "", assistant: "two" },
      { turn_id: "t4", ts: "d", role: "", user: "", assistant: "", status },
    ];
    expect(recentHistoryTurns(events, 3).map((ev) => ev.turn_id)).toEqual(["t1", "t2", "t3"]);
  });

  it("renders an attachment-only mirrored turn after reload", () => {
    const events: SessionHistoryEvent[] = [
      {
        turn_id: "t-file",
        ts: "2026-08-02T00:00:00Z",
        role: "cto",
        user: "",
        assistant: "",
        attachments: [
          { id: "1780000000000-chart.png", name: "chart.png", kind: "image", size: 42 },
        ],
      },
    ];
    expect(historyToRows(events)).toEqual([
      {
        id: "t-file-a",
        historyId: "t-file-a",
        kind: "assistant",
        content: "",
        ts: "2026-08-02T00:00:00Z",
        attachments: [
          { id: "1780000000000-chart.png", name: "chart.png", kind: "image", size: 42 },
        ],
      },
    ]);
  });
});

describe("chatTranscript mergeHistory (GitHub #186 A)", () => {
  const page = (assistant: string): SessionHistoryEvent[] => [
    { turn_id: "t1", ts: "2026-08-19T10:00:00Z", role: "cto", user: "q", assistant },
  ];
  const answer = (id: string, content: string): SessionEvent => ({ id, kind: "answer", content });
  const approval = (id: string): SessionEvent => ({
    id,
    kind: "answer",
    content: "run it?",
    options: [{ label: "Allow", id: "allow" }],
    token: "tok",
  });

  it("keeps the on-screen identity of rows a reseed re-derives (no remount on reconnect)", () => {
    // On screen: the composer's user row and the live reply (frame id). The
    // reseed after a reconnect derives the same two messages from history.
    const current = [
      { id: "user-7", kind: "user" as const, content: "q" },
      { id: "e1", kind: "assistant" as const, content: "[s1 ccteam claude] the answer" },
    ];
    const seeded = historyToRows(page("the answer"));
    const rows = mergeHistory(current, seeded, [], 0);
    expect(rows.map((r) => [r.id, r.content])).toEqual([
      ["user-7", "q"],
      ["e1", "the answer"],
    ]);
    // A message that is really new keeps its history key.
    const more = historyToRows([
      { turn_id: "t1", ts: "x", role: "", user: "q", assistant: "the answer" },
      { turn_id: "t2", ts: "x", role: "", user: "next", assistant: "" },
    ]);
    expect(mergeHistory(rows, more, [], 0).map((r) => r.id)).toEqual(["user-7", "e1", "t2-u"]);
  });

  it("a sliding history window with repeated text never gives two turns one key, load-earlier included", () => {
    // Turns 1 and 2 say the same thing; the page shows the default 100.
    const turns: SessionHistoryEvent[] = Array.from({ length: 101 }, (_, i) => ({
      turn_id: `t${i + 1}`,
      ts: "x",
      role: "",
      user: i < 2 ? "same" : `q${i + 1}`,
      assistant: i < 2 ? "same answer" : `a${i + 1}`,
    }));
    const onScreen = historyToRows(turns.slice(0, 100));
    // A reconnect reseeds the newest page, now turns 2–101.
    const reseeded = mergeHistory(onScreen, historyToRows(turns.slice(1)), [], 0);
    // Each turn keeps its own key (no remount); turn 1's is nobody's.
    expect(reseeded.slice(0, 2).map((r) => r.id)).toEqual(["t2-u", "t2-a"]);
    // "Load earlier" brings turn 1 back.
    const rows = [...historyToRows(turns.slice(0, 1)), ...reseeded];
    const ids = rows.map((r) => r.id);
    expect(rows).toHaveLength(202);
    expect(new Set(ids).size).toBe(202);
    expect(ids.slice(0, 4)).toEqual(["t1-u", "t1-a", "t2-u", "t2-a"]);
  });

  it("matches by text only rows still without a history identity (live, local), each once, in order", () => {
    // On screen: turn 1 from history, then the same words typed again and
    // answered live. The window then slides past turn 1.
    const current: TranscriptRow[] = [
      ...historyToRows([{ turn_id: "t1", ts: "x", role: "", user: "go", assistant: "ok" }]),
      { id: "user-9", kind: "user", content: "go" },
      { id: "e5", kind: "assistant", content: "ok" },
    ];
    const seeded = historyToRows([{ turn_id: "t2", ts: "x", role: "", user: "go", assistant: "ok" }]);
    const rows = mergeHistory(current, seeded, [], 0);
    expect(rows.map((r) => r.id)).toEqual(["user-9", "e5"]);
    // The next reseed finds them by their turn, not their text.
    const both = historyToRows([
      { turn_id: "t2", ts: "x", role: "", user: "go", assistant: "ok" },
      { turn_id: "t3", ts: "x", role: "", user: "go", assistant: "ok" },
    ]);
    expect(mergeHistory(rows, both, [], 0).map((r) => r.id)).toEqual(["user-9", "e5", "t3-u", "t3-a"]);
  });

  it("a reply is the same message only with the same attachments", () => {
    const image = (id: string) => ({ id, name: id, kind: "image" as const, size: 1 });
    const current: TranscriptRow[] = [{ id: "e1", kind: "assistant", content: "here", attachments: [image("a.png")] }];
    const other = historyToRows([
      { turn_id: "t1", ts: "x", role: "", user: "", assistant: "here", attachments: [image("b.png")] },
    ]);
    expect(mergeHistory(current, other, [], 0).map((r) => r.id)).toEqual(["t1-a"]);
    const same = historyToRows([
      { turn_id: "t1", ts: "x", role: "", user: "", assistant: "here", attachments: [image("a.png")] },
    ]);
    expect(mergeHistory(current, same, [], 0).map((r) => r.id)).toEqual(["e1"]);
  });

  it("a live frame re-applied after the page keeps its key; no history row borrows it", () => {
    // "x" (e4) arrived before the request and is turn t3 in the page; "x"
    // again (e5) arrived after it — a new line. Only e5 is on screen.
    const current: TranscriptRow[] = [{ id: "e5", kind: "assistant", content: "x" }];
    const seeded = historyToRows([{ turn_id: "t3", ts: "x", role: "", user: "", assistant: "x" }]);
    const rows = mergeHistory(current, seeded, [answer("e4", "x"), answer("e5", "x")], 1);
    expect(rows.map((r) => r.id)).toEqual(["t3-a", "e5"]);
  });

  it("re-applies a reply that raced the history fetch, exactly once", () => {
    const seeded = historyToRows(page(""));
    const rows = mergeHistory([], seeded, [answer("e1", "late")], 0);
    expect(rows.map((r) => r.content)).toEqual(["q", "late"]);
  });

  it("skips a late reply the page already mirrors (no double bubble)", () => {
    const seeded = historyToRows(page("late"));
    const rows = mergeHistory([], seeded, [answer("e1", "late")], 0);
    expect(rows.filter((r) => r.content === "late")).toHaveLength(1);
  });

  it("keeps a live interim line that repeats an OLDER mirrored line (#209)", () => {
    // The session said "checking…" earlier in the page, then finished; mid
    // the next turn it says "checking…" again while the reseed is in flight.
    const seeded = historyToRows([
      { turn_id: "t1", ts: "x", role: "", user: "q", assistant: "" },
      { turn_id: "t2", ts: "x", role: "", user: "", assistant: "checking…" },
      { turn_id: "t3", ts: "x", role: "", user: "", assistant: "done" },
    ]);
    const rows = mergeHistory([], seeded, [answer("e9", "checking…")], 0);
    expect(rows.map((r) => r.content)).toEqual(["q", "checking…", "done", "checking…"]);
  });

  it("dedups only the page's tail, in order", () => {
    const seeded = historyToRows([
      { turn_id: "t1", ts: "x", role: "", user: "q", assistant: "" },
      { turn_id: "t2", ts: "x", role: "", user: "", assistant: "a1" },
      { turn_id: "t3", ts: "x", role: "", user: "", assistant: "a2" },
    ]);
    // a2 was mirrored before the server read the page; a3 after it.
    const rows = mergeHistory([], seeded, [answer("e2", "a2"), answer("e3", "a3")], 0);
    expect(rows.map((r) => r.content)).toEqual(["q", "a1", "a2", "a3"]);
  });

  it("a late reply the page never stores does not break the dedup of the rest (#209)", () => {
    // The ⏱️ heads-up went out between A and B but is not in turns.jsonl.
    const seeded = historyToRows([
      { turn_id: "t1", ts: "x", role: "", user: "go", assistant: "" },
      { turn_id: "t2", ts: "x", role: "", user: "", assistant: "A" },
      { turn_id: "t3", ts: "x", role: "", user: "", assistant: "B" },
    ]);
    const late = [answer("e1", "A"), answer("w", "⏱️ turn went silent"), answer("e2", "B")];
    const rows = mergeHistory([], seeded, late, 0);
    expect(rows.map((r) => r.content)).toEqual(["go", "A", "B", "⏱️ turn went silent"]);
  });

  it("anchors on what arrived before the request: an earlier-read tail is not re-added", () => {
    const seeded = historyToRows([
      { turn_id: "t0", ts: "x", role: "", user: "", assistant: "Z" },
      { turn_id: "t1", ts: "x", role: "", user: "", assistant: "A" },
      { turn_id: "t2", ts: "x", role: "", user: "", assistant: "B" },
    ]);
    const events = [answer("e0", "Z"), answer("e1", "A"), answer("w", "⏱️"), answer("e2", "B")];
    const rows = mergeHistory([], seeded, events, 1);
    expect(rows.map((r) => r.content)).toEqual(["Z", "A", "B", "⏱️"]);
  });

  it("keeps a new line identical to the page's last reply when that one arrived before the request", () => {
    const seeded = historyToRows([
      { turn_id: "t1", ts: "x", role: "", user: "q", assistant: "" },
      { turn_id: "t2", ts: "x", role: "", user: "", assistant: "W" },
      { turn_id: "t3", ts: "x", role: "", user: "", assistant: "checking…" },
    ]);
    // "checking…" #1 was delivered BEFORE the request left (the page holds
    // it); #2 arrived after — a new line, said again.
    const events = [answer("e1", "W"), answer("e2", "checking…"), answer("e3", "checking…")];
    const rows = mergeHistory([], seeded, events, 2);
    expect(rows.map((r) => r.content)).toEqual(["q", "W", "checking…", "checking…"]);
  });

  it("recognizes a late reply the IM leg decorated (context tag, status line)", () => {
    const seeded = historyToRows([
      { turn_id: "t1", ts: "x", role: "", user: "go", assistant: "" },
      { turn_id: "t2", ts: "x", role: "", user: "", assistant: "A" },
      { turn_id: "t3", ts: "x", role: "", user: "", assistant: "all green" },
    ]);
    const late = [
      answer("e1", "[s9 demo claude ] A"),
      answer("e2", "all green\n\n✅ demo/s9 · claude · turn 3"),
    ];
    const rows = mergeHistory([], seeded, late, 0);
    expect(rows.map((r) => r.content)).toEqual(["go", "A", "all green"]);
  });

  it("a late status-only boundary footers the page's last answer, once", () => {
    const status = { model: "m", context: null, turn: 5, cost_usd: null, tokens_total: null };
    const seeded = historyToRows(page("working on it"));
    const boundary: SessionEvent = { id: "st", kind: "answer", content: "", status };
    const rows = mergeHistory([], seeded, [boundary], 0);
    expect(rows.map((r) => r.content)).toEqual(["q", "working on it"]);
    expect(rows[1]!.status).toEqual(status);
  });

  it("treats frames delivered before the request as mirrored by the page", () => {
    const seeded = historyToRows(page(""));
    // barrier=1: the reply was buffered BEFORE the request left → the page
    // is authoritative for it (here: intentionally absent = not re-added).
    const rows = mergeHistory([], seeded, [answer("e1", "old")], 1);
    expect(rows.map((r) => r.content)).toEqual(["q"]);
  });

  it("carries an unresolved approval delivered on this stream across a reseed", () => {
    const current = appendEvent([], approval("ap1"));
    const seeded = historyToRows(page("earlier"));
    const rows = mergeHistory(current, seeded, [approval("ap1")], 1);
    expect(rows.map((r) => r.kind)).toEqual(["user", "assistant", "approval"]);
    expect(rows[2]!.id).toBe("ap1");
  });

  it("drops a resolved approval and a stale one the stream never delivered", () => {
    const resolved: TranscriptRow = { ...appendEvent([], approval("ap1"))[0]!, resolved: true };
    const stale = appendEvent([], approval("ap-old"))[0]!;
    const seeded = historyToRows(page("earlier"));
    const rows = mergeHistory([resolved, stale], seeded, [approval("ap1")], 1);
    expect(rows.some((r) => r.kind === "approval")).toBe(false);
  });

  it("applies a late approval / finalizing progress after the page", () => {
    const seeded = historyToRows(page("earlier"));
    const rows = mergeHistory(
      [],
      seeded,
      [approval("ap2"), { kind: "progress", content: "✅ done", done: true }],
      0,
    );
    expect(rows.map((r) => r.kind)).toEqual(["user", "assistant", "approval", "system"]);
  });
});

describe("chatTranscript fold row time (GitHub #186 B)", () => {
  const step = (item: string, ts: string): SessionEvent => ({
    kind: "activity",
    content: "",
    ts,
    activity: { kind: "tool_call", name: "Bash", summary: `Bash(${item})`, status: "started", item_id: item },
  });

  it("advances the folded row's ts to the latest step", () => {
    let rows = appendEvent([], step("a", "2026-08-19T10:00:00Z"));
    rows = appendEvent(rows, step("b", "2026-08-19T10:19:00Z"));
    expect(rows).toHaveLength(1);
    expect(rows[0]!.ts).toBe("2026-08-19T10:19:00Z");
    expect(rows[0]!.content).toContain("×2");
  });
});
