// #251 — the right workspace's tab model: open / toggle / activate / close,
// collapse, maximize / restore, and the per identity × project memory.

import { describe, expect, it } from "vitest";

import {
  CONTEXT_TAB,
  EMPTY_WORKSPACE,
  FILES_TAB,
  WORKSPACE_LAYOUT_KEY,
  activeTab,
  escapeCollapses,
  readWorkspaceLayout,
  readWorkspaceRecord,
  tabShown,
  workspaceOpen,
  workspaceRecordKey,
  workspaceReducer,
  writeWorkspaceLayout,
  writeWorkspaceRecord,
  type WorkspaceAction,
  type WorkspaceState,
} from "./workspaceState";

const run = (...actions: WorkspaceAction[]): WorkspaceState =>
  actions.reduce(workspaceReducer, { ...EMPTY_WORKSPACE, project: "alpha" });

function memoryStorage() {
  const map = new Map<string, string>();
  return {
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => void map.set(key, value),
    map,
  };
}

describe("workspace tabs", () => {
  it("starts closed; opening a tab adds, activates, shows it and asks for focus", () => {
    expect(workspaceOpen(EMPTY_WORKSPACE)).toBe(false);
    const state = run({ type: "open", tab: FILES_TAB });
    expect(state.tabs).toEqual([FILES_TAB]);
    expect(state.active).toBe("files");
    expect(workspaceOpen(state)).toBe(true);
    expect(state.focusSeq).toBe(1);
    expect(state.dirty).toBe(true);
    // Opening an open singleton never duplicates it.
    const again = workspaceReducer(state, { type: "open", tab: FILES_TAB });
    expect(again.tabs).toEqual([FILES_TAB]);
  });

  it("an open for another project's tab list is dropped (a late answer after the user moved on)", () => {
    const tab = { id: "terminal:t1", kind: "terminal" as const };
    const beta = workspaceReducer(EMPTY_WORKSPACE, { type: "restore", project: "beta", record: null, narrow: false });
    const late = workspaceReducer(beta, { type: "open", tab, project: "alpha" });
    expect(late).toBe(beta);
    const opened = run({ type: "open", tab, project: "alpha" });
    expect(opened).toMatchObject({ tabs: [tab], active: "terminal:t1", focusSeq: 1 });
  });

  it("header toggle: shows the tab, hides the workspace when that tab is on screen, switches otherwise", () => {
    const files = run({ type: "toggle", tab: FILES_TAB });
    expect(tabShown(files, "files")).toBe(true);
    const context = workspaceReducer(files, { type: "toggle", tab: CONTEXT_TAB });
    expect(context.tabs.map((tab) => tab.id)).toEqual(["files", "context"]);
    expect(tabShown(context, "context")).toBe(true);
    expect(tabShown(context, "files")).toBe(false);
    const hidden = workspaceReducer(context, { type: "toggle", tab: CONTEXT_TAB });
    expect(workspaceOpen(hidden)).toBe(false);
    // Hiding keeps every tab (and whatever its pane holds).
    expect(hidden.tabs).toEqual(context.tabs);
    expect(hidden.focusSeq).toBe(context.focusSeq);
    const back = workspaceReducer(hidden, { type: "toggle", tab: FILES_TAB });
    expect(tabShown(back, "files")).toBe(true);
    expect(back.tabs).toEqual(context.tabs);
  });

  it("closing the active tab shows its right neighbour, else its left; the last one closes the workspace", () => {
    const three = run(
      { type: "open", tab: FILES_TAB },
      { type: "open", tab: CONTEXT_TAB },
      { type: "open", tab: { id: "terminal:t1", kind: "terminal" } },
      { type: "activate", id: "context" },
    );
    const right = workspaceReducer(three, { type: "close", id: "context" });
    expect(right.active).toBe("terminal:t1");
    const left = workspaceReducer(right, { type: "close", id: "terminal:t1" });
    expect(left.active).toBe("files");
    const none = workspaceReducer(left, { type: "close", id: "files" });
    expect(none.tabs).toEqual([]);
    expect(none.active).toBeNull();
    expect(workspaceOpen(none)).toBe(false);
    // Closing an inactive tab keeps the active one.
    const keep = workspaceReducer(three, { type: "close", id: "files" });
    expect(keep.active).toBe("context");
    expect(workspaceReducer(three, { type: "close", id: "nope" })).toBe(three);
  });

  it("activate picks an open tab without asking for focus and shows a collapsed workspace", () => {
    const state = run({ type: "open", tab: FILES_TAB }, { type: "open", tab: CONTEXT_TAB }, { type: "collapse" });
    const next = workspaceReducer(state, { type: "activate", id: "files" });
    expect(next.active).toBe("files");
    expect(workspaceOpen(next)).toBe(true);
    expect(next.focusSeq).toBe(state.focusSeq);
    expect(workspaceReducer(state, { type: "activate", id: "missing" })).toBe(state);
  });

  it("maximize only applies to a showing workspace; collapse and closing the last tab end it", () => {
    expect(run({ type: "maximize", on: true }).maximized).toBe(false);
    const max = run({ type: "open", tab: FILES_TAB }, { type: "maximize", on: true });
    expect(max.maximized).toBe(true);
    expect(workspaceReducer(max, { type: "maximize", on: false }).maximized).toBe(false);
    expect(workspaceReducer(max, { type: "collapse" }).maximized).toBe(false);
    expect(workspaceReducer(max, { type: "toggle", tab: FILES_TAB }).maximized).toBe(false);
    expect(workspaceReducer(max, { type: "close", id: "files" }).maximized).toBe(false);
    // Closing one of two keeps the mode.
    const two = workspaceReducer(workspaceReducer(max, { type: "open", tab: CONTEXT_TAB }), { type: "close", id: "files" });
    expect(two.maximized).toBe(true);
  });

  it("restore swaps in a project's record, never writes it back, and a narrow screen does not auto-open", () => {
    const busy = run({ type: "open", tab: FILES_TAB }, { type: "maximize", on: true });
    const record = { tabs: [FILES_TAB, CONTEXT_TAB], active: "context", collapsed: false };
    const wide = workspaceReducer(busy, { type: "restore", project: "beta", record, narrow: false });
    expect(wide).toMatchObject({ project: "beta", active: "context", collapsed: false, maximized: false, dirty: false });
    expect(wide.focusSeq).toBe(busy.focusSeq);
    expect(workspaceOpen(wide)).toBe(true);
    const narrow = workspaceReducer(busy, { type: "restore", project: "beta", record, narrow: true });
    expect(narrow.tabs).toEqual(record.tabs);
    expect(workspaceOpen(narrow)).toBe(false);
    // An unknown active id falls back to the first tab; no record = no tabs.
    expect(workspaceReducer(busy, { type: "restore", project: "beta", record: { ...record, active: "x" }, narrow: false }).active).toBe("files");
    const empty = workspaceReducer(busy, { type: "restore", project: null, record: null, narrow: false });
    expect(empty).toMatchObject({ project: null, tabs: [], active: null });
  });

  it("a restore that arrives after the user already acted on the project merges instead of replacing", () => {
    // A click made before `/me` loaded (no memory read yet) …
    const early = run({ type: "open", tab: FILES_TAB });
    const record = { tabs: [CONTEXT_TAB], active: "context", collapsed: true };
    const kept = workspaceReducer(early, { type: "restore", project: "alpha", record, narrow: false, keep: true });
    // … stays on screen; the remembered tab joins it and the result is saved.
    expect(kept).toMatchObject({ project: "alpha", active: "files", collapsed: false, dirty: true });
    expect(kept.tabs).toEqual([FILES_TAB, CONTEXT_TAB]);
    // Without a user change (or for another project) it is a plain restore.
    const idle = workspaceReducer({ ...EMPTY_WORKSPACE, project: "alpha" }, { type: "restore", project: "alpha", record, narrow: false, keep: true });
    expect(idle).toMatchObject({ tabs: [CONTEXT_TAB], active: "context", collapsed: true, dirty: false });
    const other = workspaceReducer(early, { type: "restore", project: "beta", record, narrow: false, keep: true });
    expect(other).toMatchObject({ project: "beta", tabs: [CONTEXT_TAB], dirty: false });
  });

  it("a session coming on screen: a phone overlay steps aside, a maximize ends, nothing is written", () => {
    const open = run({ type: "open", tab: FILES_TAB });
    const phone = workspaceReducer(open, { type: "sessionShown", narrow: true });
    expect(workspaceOpen(phone)).toBe(false);
    expect(phone.tabs).toEqual([FILES_TAB]);
    expect(phone.dirty).toBe(false);
    const maxed = workspaceReducer(open, { type: "maximize", on: true });
    const desktop = workspaceReducer(maxed, { type: "sessionShown", narrow: false });
    expect(desktop).toMatchObject({ maximized: false, collapsed: false });
    expect(workspaceOpen(desktop)).toBe(true);
    // Nothing to change: the same state object (no re-render, no write).
    expect(workspaceReducer(open, { type: "sessionShown", narrow: false })).toBe(open);
  });

  it("terminal tabs follow the project's live terminals; a restarted one keeps its slot", () => {
    const term = (id: string) => ({ id: `terminal:${id}`, kind: "terminal" as const });
    const sync = (state: WorkspaceState, ids: string[], replaced: Record<string, string> = {}) =>
      workspaceReducer(state, { type: "syncTerminals", ids: ids.map((id) => `terminal:${id}`), replaced });
    // Remembered tabs: a dead terminal, files, a live one (active).
    const restored = workspaceReducer(EMPTY_WORKSPACE, {
      type: "restore",
      project: "alpha",
      record: { tabs: [term("dead"), FILES_TAB, term("a")], active: "terminal:a", collapsed: false },
      narrow: false,
    });
    const synced = sync(restored, ["a", "b"]);
    expect(synced.tabs).toEqual([FILES_TAB, term("a"), term("b")]);
    expect(synced.active).toBe("terminal:a");
    // Not a user action: nothing is written back.
    expect(synced.dirty).toBe(false);
    // Nothing changed: the very same state.
    expect(sync(synced, ["a", "b"])).toBe(synced);

    // Restart: b2 replaces a in place and stays on screen.
    const restarted = sync(synced, ["b", "b2"], { "terminal:a": "terminal:b2" });
    expect(restarted.tabs).toEqual([FILES_TAB, term("b2"), term("b")]);
    expect(restarted.active).toBe("terminal:b2");
    // …and that position is remembered (the record is written back).
    expect(restarted.dirty).toBe(true);

    // The active terminal ended elsewhere: its right neighbour shows.
    const ended = sync(restarted, ["b"]);
    expect(ended.tabs).toEqual([FILES_TAB, term("b")]);
    expect(ended.active).toBe("terminal:b");
    // The last terminal gone, nothing else open: the workspace closes.
    const only = sync(workspaceReducer(EMPTY_WORKSPACE, { type: "open", tab: term("z") }), []);
    expect(only.tabs).toEqual([]);
    expect(only.active).toBeNull();
    expect(workspaceOpen(only)).toBe(false);
  });

  it("Escape hides the workspace except over a terminal (the shell owns the key there)", () => {
    expect(escapeCollapses("files")).toBe(true);
    expect(escapeCollapses("context")).toBe(true);
    expect(escapeCollapses("terminal")).toBe(false);
    expect(activeTab(run({ type: "open", tab: CONTEXT_TAB }))).toEqual(CONTEXT_TAB);
    expect(activeTab(EMPTY_WORKSPACE)).toBeNull();
  });
});

describe("per identity × project memory", () => {
  it("keys by identity and project, escaping separators", () => {
    expect(workspaceRecordKey("admin", "alpha")).toBe("ccteam.workspace.tabs:admin:alpha");
    expect(workspaceRecordKey("user:a", "b:c")).not.toBe(workspaceRecordKey("user", "a:b:c"));
    expect(workspaceRecordKey("admin", "alpha")).not.toBe(workspaceRecordKey("tenant", "alpha"));
  });

  it("round-trips tabs / active / collapsed and leaves maximize out", () => {
    const storage = memoryStorage();
    const key = workspaceRecordKey("admin", "alpha");
    const state = run({ type: "open", tab: FILES_TAB }, { type: "open", tab: CONTEXT_TAB }, { type: "maximize", on: true });
    writeWorkspaceRecord(storage, key, state);
    expect(JSON.parse(storage.map.get(key)!)).toEqual({ tabs: [FILES_TAB, CONTEXT_TAB], active: "context", collapsed: false });
    expect(readWorkspaceRecord(storage, key)).toEqual({ tabs: [FILES_TAB, CONTEXT_TAB], active: "context", collapsed: false });
  });

  it("drops what it cannot trust: malformed JSON, unknown or unrestorable kinds, duplicates", () => {
    const storage = memoryStorage();
    expect(readWorkspaceRecord(storage, "k")).toBeNull();
    storage.setItem("k", "{not json");
    expect(readWorkspaceRecord(storage, "k")).toBeNull();
    storage.setItem("k", JSON.stringify([1, 2]));
    expect(readWorkspaceRecord(storage, "k")).toBeNull();
    storage.setItem(
      "k",
      JSON.stringify({
        tabs: [FILES_TAB, FILES_TAB, { id: "terminal:t1", kind: "terminal" }, { id: "x", kind: "browser" }, "bad", CONTEXT_TAB],
        active: 7,
        collapsed: "yes",
      }),
    );
    // A terminal tab comes back with its place in the order; whether its
    // terminal still lives is `syncTerminals`' call (the server's list).
    expect(readWorkspaceRecord(storage, "k")).toEqual({
      tabs: [FILES_TAB, { id: "terminal:t1", kind: "terminal" }, CONTEXT_TAB],
      active: null,
      collapsed: false,
    });
  });

  it("survives a missing or throwing storage", () => {
    const broken = {
      getItem: () => {
        throw new Error("denied");
      },
      setItem: () => {
        throw new Error("denied");
      },
    };
    expect(readWorkspaceRecord(null, "k")).toBeNull();
    expect(readWorkspaceRecord(broken, "k")).toBeNull();
    expect(() => writeWorkspaceRecord(broken, "k", EMPTY_WORKSPACE)).not.toThrow();
    expect(readWorkspaceLayout(broken)).toBeUndefined();
    expect(() => writeWorkspaceLayout(broken, { a: 50 })).not.toThrow();
  });
});

describe("split width memory", () => {
  it("reads only a well-formed percent map from the shared layout key", () => {
    const storage = memoryStorage();
    expect(readWorkspaceLayout(storage)).toBeUndefined();
    writeWorkspaceLayout(storage, { "session-chat": 60, "session-right-workspace": 40 });
    expect(storage.map.get(WORKSPACE_LAYOUT_KEY)).toBe('{"session-chat":60,"session-right-workspace":40}');
    expect(readWorkspaceLayout(storage)).toEqual({ "session-chat": 60, "session-right-workspace": 40 });
    storage.setItem(WORKSPACE_LAYOUT_KEY, JSON.stringify({ "session-chat": 160 }));
    expect(readWorkspaceLayout(storage)).toBeUndefined();
    storage.setItem(WORKSPACE_LAYOUT_KEY, JSON.stringify([50, 50]));
    expect(readWorkspaceLayout(storage)).toBeUndefined();
  });
});
