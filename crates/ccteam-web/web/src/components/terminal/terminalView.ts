// The WTerm view of one project terminal (#251) — loaded with `import()` only
// when terminals are on AND the user opens one or already has live ones, so
// the Ghostty wasm (~600 KB) never reaches a page that does not use it.
//
// Core: `GhosttyCore` on the main thread. Measured against the built-in core
// in a worker (`WorkerCore`) on the same machine it is the only core with
// OSC 7 / 52 / 133, soft-wrap search and soft-wrap copy, and it kept up with
// floods the worker fell far behind on. Renderer: WebGL2 only when the
// browser offers a context without a major performance caveat — a software
// WebGL (SwiftShader, llvmpipe) painted 5–30× slower than the DOM renderer.
//
// The view never decides anything from what the shell prints: OSC 7 / 133 /
// 52 are handed to the store for display, WebMCP stays off, and Kitty images
// are disabled at the core (`imageStorageLimit: 0`).

import { WTerm } from "@wterm/dom";
import { GhosttyCore } from "@wterm/ghostty";
import "@wterm/dom/src/terminal.css";
import "./terminal.css";

import type { TerminalThemeColors } from "@wterm/core";

import type { CreateTerminalView, TerminalViewHandle, TerminalViewOptions } from "../../lib/terminalModel";

/**
 * The terminal's colours — the one place they are defined. They are handed to
 * WTerm explicitly with `setThemeColors()` (which also sets the `--term-*`
 * custom properties on the element) instead of being read back from CSS:
 * WTerm resolves CSS theme colours when it initialises, and a view created
 * before its element is attached resolves every colour to black, so the
 * Ghostty core painted all ANSI-coloured text (prompts, `ls`) black.
 */
export const TERMINAL_THEME: TerminalThemeColors = {
  foreground: 0xe4e4e7,
  background: 0x141416,
  cursor: 0xd97706,
  palette: [
    0x27272a, 0xf87171, 0x4ade80, 0xfacc15, 0x60a5fa, 0xc084fc, 0x22d3ee, 0xd4d4d8,
    0x71717a, 0xfca5a5, 0x86efac, 0xfde047, 0x93c5fd, 0xd8b4fe, 0x67e8f9, 0xfafafa,
  ],
};

const hex = (rgb: number) => `#${rgb.toString(16).padStart(6, "0")}`;

let renderer: "webgl" | "dom" | null = null;

function pickRenderer(): "webgl" | "dom" {
  if (renderer) return renderer;
  renderer = "dom";
  try {
    const canvas = document.createElement("canvas");
    const gl = canvas.getContext("webgl2", { failIfMajorPerformanceCaveat: true });
    if (gl) {
      renderer = "webgl";
      gl.getExtension("WEBGL_lose_context")?.loseContext();
    }
  } catch {
    // No WebGL at all: DOM.
  }
  return renderer;
}

const IS_MAC = typeof navigator !== "undefined" && /Mac|iPhone|iPad|iPod/.test(navigator.platform);

/**
 * The terminal's find shortcut: ⌘F on macOS, Ctrl+Shift+F elsewhere (as in
 * Windows Terminal / GNOME Terminal). Plain Ctrl+F stays with the shell —
 * readline uses it to move the cursor forward.
 */
export function isFindKey(event: KeyboardEvent, mac: boolean = IS_MAC): boolean {
  if (event.altKey || event.key.toLowerCase() !== "f") return false;
  return mac
    ? event.metaKey && !event.ctrlKey && !event.shiftKey
    : event.ctrlKey && event.shiftKey && !event.metaKey;
}

export const createTerminalView: CreateTerminalView = (options: TerminalViewOptions): TerminalViewHandle => {
  const { callbacks } = options;
  const element = document.createElement("div");
  element.className = "term-host";
  element.dataset.terminalView = "";
  element.setAttribute("aria-label", "Terminal");
  let term: WTerm | null = null;
  let core: GhosttyCore | null = null;
  let destroyed = false;
  let follow = true;
  let paused = options.paused;
  let grid = { cols: options.cols, rows: options.rows };

  // Keys typed into the terminal belong to the shell: nothing bubbles out to
  // page-level shortcuts (⌘K, Escape-to-close, …). Ctrl+` is taken earlier,
  // by the workspace's capture-phase listener on the window.
  element.addEventListener("keydown", (event) => event.stopPropagation());
  element.addEventListener(
    "keydown",
    (event) => {
      if (!isFindKey(event)) return;
      event.preventDefault();
      event.stopPropagation();
      callbacks.onFindRequest();
    },
    true,
  );

  const applyMode = () => {
    element.dataset.follow = follow ? "true" : "false";
    element.style.setProperty("--term-cols", String(grid.cols));
    element.style.setProperty("--term-rows", String(grid.rows));
  };
  applyMode();

  const ready = (async () => {
    const loaded = await GhosttyCore.load({
      imageStorageLimit: 0,
      foregroundColor: hex(TERMINAL_THEME.foreground),
      backgroundColor: hex(TERMINAL_THEME.background),
    });
    if (destroyed) {
      loaded.dispose();
      return;
    }
    core = loaded;
    const instance = new WTerm(element, {
      core: loaded,
      renderer: pickRenderer(),
      cols: options.cols,
      rows: options.rows,
      autoResize: follow,
      renderingPaused: paused,
      webmcp: false,
      onData: (data) => callbacks.onData(data),
      onBinary: (data) => callbacks.onBinary(data),
      onResize: (cols, rows) => {
        grid = { cols, rows };
        applyMode();
        callbacks.onResize(cols, rows);
      },
      onWorkingDirectory: (uri) => callbacks.onWorkingDirectory(uri),
      onShellIntegration: (state) => callbacks.onShellIntegration({ phase: state.phase, exitCode: state.exitCode }),
      onClipboardWrite: (text) => callbacks.onClipboardWrite(text),
      onSearchChange: (state) =>
        callbacks.onSearchChange({
          query: state.query,
          count: state.count,
          activeIndex: state.activeIndex,
          searching: state.searching,
          limited: state.limited,
        }),
    });
    term = instance;
    // Before init(), so the core never starts from CSS-resolved colours.
    instance.setThemeColors(TERMINAL_THEME);
    // Initialising focuses the terminal input; a terminal attached in the
    // background must not take the keyboard from the chat (the store focuses
    // it explicitly when the user asked for it).
    const focusedBefore = document.activeElement;
    await instance.init();
    if (destroyed) {
      instance.destroy();
      return;
    }
    if (element.contains(document.activeElement)) {
      if (focusedBefore instanceof HTMLElement && focusedBefore !== document.body && focusedBefore.isConnected) {
        focusedBefore.focus({ preventScroll: true });
      } else (document.activeElement as HTMLElement).blur();
    }
    grid = { cols: instance.cols, rows: instance.rows };
    instance.autoResize = follow;
    applyMode();
  })();

  return {
    element,
    ready,
    write(data) {
      term?.write(data);
    },
    reset() {
      if (!term) return;
      term.clearSearch();
      term.clearSelection();
      // RIS, then erase the screen and the history: what follows replays
      // from the server's ring start.
      term.write("\x1bc\x1b[H\x1b[2J\x1b[3J");
    },
    resize(cols, rows) {
      if (!term || (term.cols === cols && term.rows === rows)) return;
      term.resize(cols, rows);
    },
    setFollow(next) {
      follow = next;
      if (term) term.autoResize = next;
      applyMode();
      if (next) term?.fit();
    },
    fit() {
      if (follow) term?.fit();
    },
    setPaused(next) {
      paused = next;
      term?.setRenderingPaused(next);
    },
    focus() {
      term?.focus();
    },
    hasFocus() {
      return element.contains(document.activeElement);
    },
    search(query) {
      term?.search(query);
    },
    findNext() {
      term?.findNext();
    },
    findPrevious() {
      term?.findPrevious();
    },
    clearSearch() {
      term?.clearSearch();
    },
    scrollToPrompt(direction) {
      return term?.scrollToPrompt(direction) ?? false;
    },
    destroy() {
      destroyed = true;
      term?.destroy();
      term = null;
      core?.dispose();
      core = null;
      element.remove();
    },
  };
};
