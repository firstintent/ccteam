// @vitest-environment jsdom
// #251 — focus routing at the terminal itself: keys typed into a terminal
// belong to the shell, so none reaches a page-level shortcut (⌘K, Escape-to-
// close, the StepInspector); the find shortcut (⌘F / Ctrl+Shift+F) opens the
// page's find bar instead of reaching the shell, while plain Ctrl+F stays with
// readline. (The Ghostty core itself needs a browser; only the
// element's key routing is exercised here.)

import { describe, expect, it, vi } from "vitest";

import { createTerminalView, isFindKey } from "./terminalView";

const noop = () => {};

describe("terminal view key routing", () => {
  it("keeps keys inside the terminal and turns the find shortcut into a find request", () => {
    const onFindRequest = vi.fn();
    const view = createTerminalView({
      cols: 80,
      rows: 24,
      paused: true,
      callbacks: {
        onData: noop,
        onBinary: noop,
        onResize: noop,
        onWorkingDirectory: noop,
        onShellIntegration: noop,
        onClipboardWrite: noop,
        onSearchChange: noop,
        onFindRequest,
      },
    });
    view.ready.catch(noop);
    document.body.appendChild(view.element);
    const input = document.createElement("textarea");
    view.element.appendChild(input);
    const page = vi.fn();
    window.addEventListener("keydown", page);
    document.addEventListener("keydown", page);
    try {
      for (const init of [{ key: "k", ctrlKey: true }, { key: "k", metaKey: true }, { key: "Escape" }, { key: "b", ctrlKey: true }]) {
        input.dispatchEvent(new KeyboardEvent("keydown", { ...init, bubbles: true, cancelable: true }));
      }
      expect(page).not.toHaveBeenCalled();
      // jsdom is not macOS: Ctrl+Shift+F finds, plain Ctrl+F is the shell's.
      const readline = new KeyboardEvent("keydown", { key: "f", ctrlKey: true, bubbles: true, cancelable: true });
      input.dispatchEvent(readline);
      expect(onFindRequest).not.toHaveBeenCalled();
      expect(readline.defaultPrevented).toBe(false);
      const find = new KeyboardEvent("keydown", { key: "F", ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true });
      input.dispatchEvent(find);
      expect(onFindRequest).toHaveBeenCalledTimes(1);
      expect(find.defaultPrevented).toBe(true);
      expect(page).not.toHaveBeenCalled();
      // Outside the terminal, the page's shortcuts work as usual.
      document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true }));
      expect(page).toHaveBeenCalled();
    } finally {
      window.removeEventListener("keydown", page);
      document.removeEventListener("keydown", page);
      view.destroy();
    }
    expect(view.element.isConnected).toBe(false);
  });
});

describe("terminal find shortcut", () => {
  const key = (init: KeyboardEventInit) => new KeyboardEvent("keydown", init);
  it("is ⌘F on macOS and never takes Ctrl+F there", () => {
    expect(isFindKey(key({ key: "f", metaKey: true }), true)).toBe(true);
    expect(isFindKey(key({ key: "f", ctrlKey: true }), true)).toBe(false);
    expect(isFindKey(key({ key: "F", metaKey: true, shiftKey: true }), true)).toBe(false);
  });
  it("is Ctrl+Shift+F elsewhere and leaves plain Ctrl+F to readline", () => {
    expect(isFindKey(key({ key: "F", ctrlKey: true, shiftKey: true }), false)).toBe(true);
    expect(isFindKey(key({ key: "f", ctrlKey: true }), false)).toBe(false);
    expect(isFindKey(key({ key: "f", metaKey: true }), false)).toBe(false);
    expect(isFindKey(key({ key: "F", ctrlKey: true, shiftKey: true, altKey: true }), false)).toBe(false);
  });
});
