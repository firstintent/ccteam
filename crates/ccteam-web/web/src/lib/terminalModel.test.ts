// #251 — the pure half of terminal tabs: identity, titles (OSC 7 / project
// dir, de-duplicated per project, user title wins), which terminal the
// header button brings up, the Ctrl+` cycle and the mobile sticky Ctrl.

import { describe, expect, it } from "vitest";

import {
  ctrlChord,
  cwdFromOsc7,
  dirName,
  endedOnServer,
  isTerminalHotkey,
  pickTerminal,
  terminalHotkeyAction,
  terminalKey,
  terminalKeyOfTab,
  terminalTabId,
  terminalTitles,
  type TerminalEntry,
} from "./terminalModel";

function entry(partial: Partial<TerminalEntry> & { key: string; project: string; order: number }): TerminalEntry {
  return {
    tid: partial.key,
    createdAt: "2026-12-14T00:00:00Z",
    userTitle: null,
    cwdName: null,
    cwdPath: null,
    status: "running",
    exitCode: null,
    signal: null,
    link: "open",
    ended: null,
    you: true,
    held: true,
    cols: 80,
    rows: 24,
    truncated: false,
    phase: null,
    lastExitCode: null,
    clipboard: null,
    inputRejectedAt: null,
    ctrlLatched: false,
    viewReady: true,
    error: null,
    replaces: null,
    ...partial,
  };
}

describe("terminal identity", () => {
  it("keys by tid and creation time (tids restart after a daemon restart)", () => {
    const key = terminalKey({ tid: "t1", created_at: "2026-12-14T01:02:03Z" });
    expect(key).toBe("t1@2026-12-14T01:02:03Z");
    expect(terminalKeyOfTab(terminalTabId(key))).toBe(key);
    expect(terminalKeyOfTab("files")).toBeNull();
  });
});

describe("terminal titles", () => {
  const dirs: Record<string, string> = { alpha: "ccteam", beta: "web" };
  const titles = (entries: TerminalEntry[]) => terminalTitles(entries, (project) => dirs[project] ?? null);

  it("default to the project root's directory name, numbered within a project", () => {
    const result = titles([
      entry({ key: "a", project: "alpha", order: 1 }),
      entry({ key: "b", project: "alpha", order: 2 }),
      entry({ key: "c", project: "beta", order: 3 }),
      entry({ key: "d", project: "alpha", order: 4 }),
    ]);
    expect([...result.entries()]).toEqual([
      ["a", "ccteam"],
      ["b", "ccteam 2"],
      ["d", "ccteam 3"],
      ["c", "web"],
    ]);
  });

  it("follow the directory the shell reports (OSC 7) until the user names the tab", () => {
    const result = titles([
      entry({ key: "a", project: "alpha", order: 1, cwdName: "src" }),
      entry({ key: "b", project: "alpha", order: 2, cwdName: "src" }),
      entry({ key: "c", project: "alpha", order: 3, cwdName: "src", userTitle: "build" }),
      entry({ key: "d", project: "alpha", order: 4, userTitle: "ccteam" }),
      entry({ key: "e", project: "alpha", order: 5 }),
    ]);
    expect(result.get("a")).toBe("src");
    expect(result.get("b")).toBe("src 2");
    // A user title wins and is never numbered; derived ones step around it.
    expect(result.get("c")).toBe("build");
    expect(result.get("d")).toBe("ccteam");
    expect(result.get("e")).toBe("ccteam 2");
  });

  it("order is the tab slot: a restarted terminal (same order) keeps its title", () => {
    const before = titles([entry({ key: "a", project: "alpha", order: 1 }), entry({ key: "b", project: "alpha", order: 2 })]);
    const after = titles([entry({ key: "b", project: "alpha", order: 2 }), entry({ key: "a2", project: "alpha", order: 1 })]);
    expect(after.get("a2")).toBe(before.get("a"));
    expect(after.get("b")).toBe(before.get("b"));
  });

  it("reads OSC 7 as display-only metadata", () => {
    expect(cwdFromOsc7("file://host/home/me/ccteam")).toEqual({ name: "ccteam", path: "/home/me/ccteam" });
    expect(cwdFromOsc7("file://host/home/me/my%20dir/")).toEqual({ name: "my dir", path: "/home/me/my dir" });
    expect(cwdFromOsc7("file://host/")).toEqual({ name: "/", path: "/" });
    expect(cwdFromOsc7("")).toBeNull();
    expect(cwdFromOsc7("https://evil.example/x")).toBeNull();
    expect(cwdFromOsc7("not a uri")).toBeNull();
    expect(dirName("/repo/ccteam/")).toBe("ccteam");
    expect(dirName(null)).toBeNull();
  });
});

describe("which terminal the header button / Ctrl+` brings up", () => {
  it("the project's last used one that still works, else the last used at all, else none", () => {
    const used: Record<string, number> = { a: 5, b: 9, c: 20 };
    const entries = [
      entry({ key: "a", project: "alpha", order: 1 }),
      entry({ key: "b", project: "alpha", order: 2, ended: "grace_expired" }),
      entry({ key: "c", project: "beta", order: 3 }),
    ];
    expect(pickTerminal(entries, "alpha", (key) => used[key] ?? 0)?.key).toBe("a");
    expect(pickTerminal([entries[1]!], "alpha", (key) => used[key] ?? 0)?.key).toBe("b");
    expect(pickTerminal(entries, "gamma", () => 0)).toBeNull();
    // Never used on this page: the newest.
    expect(pickTerminal([entry({ key: "x", project: "p", order: 1 }), entry({ key: "y", project: "p", order: 2 })], "p", () => 0)?.key).toBe("y");
  });
});

describe("Ctrl+` cycle", () => {
  const key = (over: Partial<Parameters<typeof isTerminalHotkey>[0]> = {}) =>
    isTerminalHotkey({ key: "`", code: "Backquote", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, ...over });

  it("is Ctrl+` on every platform, never Cmd (macOS window cycling)", () => {
    expect(key()).toBe(true);
    expect(key({ key: "Dead", code: "Backquote" })).toBe(true); // a dead-key layout
    expect(key({ metaKey: true, ctrlKey: false })).toBe(false);
    expect(key({ ctrlKey: false })).toBe(false);
    expect(key({ shiftKey: true })).toBe(false);
    expect(key({ key: "k", code: "KeyK" })).toBe(false);
  });

  it("not visible → open; visible → focus; focused → collapse", () => {
    expect(terminalHotkeyAction({ visible: false, focused: false })).toBe("open");
    expect(terminalHotkeyAction({ visible: true, focused: false })).toBe("focus");
    expect(terminalHotkeyAction({ visible: true, focused: true })).toBe("collapse");
  });
});

describe("mobile sticky Ctrl", () => {
  it("turns the next character into its control code", () => {
    expect(ctrlChord("c")).toBe("\x03");
    expect(ctrlChord("C")).toBe("\x03");
    expect(ctrlChord("l")).toBe("\x0c");
    expect(ctrlChord("[")).toBe("\x1b");
    expect(ctrlChord(" ")).toBe("\x00");
    expect(ctrlChord("?")).toBe("\x7f");
    expect(ctrlChord("1")).toBe("1");
    expect(ctrlChord("\x1b[A")).toBe("\x1b[A");
  });
});

describe("closing an ended terminal", () => {
  it("sends no DELETE for one already gone on the server, but ends one whose sockets were cut", () => {
    expect(endedOnServer(null)).toBe(false);
    expect(endedOnServer("grace_expired")).toBe(true);
    expect(endedOnServer("gone")).toBe(true);
    expect(endedOnServer("auth_revoked")).toBe(false);
  });
});
