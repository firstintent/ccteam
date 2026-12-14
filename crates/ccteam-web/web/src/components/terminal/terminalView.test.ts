// @vitest-environment jsdom
// #251 — focus routing at the terminal itself: keys typed into a terminal
// belong to the shell, so none reaches a page-level shortcut (⌘K, Escape-to-
// close, the StepInspector); Ctrl/Cmd+F opens the page's find bar instead of
// reaching the shell. (The Ghostty core itself needs a browser; only the
// element's key routing is exercised here.)

import { describe, expect, it, vi } from "vitest";

import { createTerminalView } from "./terminalView";

const noop = () => {};

describe("terminal view key routing", () => {
  it("keeps keys inside the terminal and turns Ctrl/Cmd+F into a find request", () => {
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
      const find = new KeyboardEvent("keydown", { key: "f", ctrlKey: true, bubbles: true, cancelable: true });
      input.dispatchEvent(find);
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "F", metaKey: true, bubbles: true, cancelable: true }));
      expect(onFindRequest).toHaveBeenCalledTimes(2);
      expect(find.defaultPrevented).toBe(true);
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
