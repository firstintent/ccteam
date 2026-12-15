// Project terminals (#251) — the pure half of the terminal tabs: identities,
// titles, the Ctrl+` cycle and the contract between the terminal store and
// the lazily loaded WTerm view. No React, no DOM, no network; the store
// (`terminalStore.ts`) and the vitest suite drive these directly.
//
// Everything here that reads terminal output (the OSC 7 cwd, the OSC 133
// command state) is display-only: it names a tab or draws a dot, and never
// drives any session, agent or business state.

import type { TerminalCloseReason } from "./terminalSocket";

/** A terminal's identity on the page (map key, React key, tab id). Terminal
 *  ids are random and never reused, not even across daemon restarts, so the
 *  tid alone names one shell for good. */
export function terminalKey(info: { tid: string }): string {
  return info.tid;
}

const TAB_PREFIX = "terminal:";

/** The workspace tab id of a terminal. */
export function terminalTabId(key: string): string {
  return `${TAB_PREFIX}${key}`;
}

export function terminalKeyOfTab(id: string): string | null {
  return id.startsWith(TAB_PREFIX) ? id.slice(TAB_PREFIX.length) : null;
}

/** Why a terminal can no longer be used: the server's `closed` reason, or
 *  `gone` when a reconnect found it missing from the server's list. */
export type TerminalEndReason = TerminalCloseReason | "gone";

export type ShellPhase = "unknown" | "prompt" | "input" | "running" | "complete";

export interface TerminalEntry {
  key: string;
  tid: string;
  project: string;
  /** Tab-title order within a project; a restarted terminal inherits its
   *  predecessor's, so its de-duplicated title does not move. */
  order: number;
  /** The user's title (server-saved). Wins over the derived one. */
  userTitle: string | null;
  /** Last directory name the shell reported through OSC 7. */
  cwdName: string | null;
  /** The OSC 7 path, for the tab's tooltip. */
  cwdPath: string | null;
  status: "running" | "exited";
  exitCode: number | null;
  signal: string | null;
  /** Socket state: first connect, live, lost (backing off), or over. */
  link: "connecting" | "open" | "retrying" | "ended";
  ended: TerminalEndReason | null;
  /** This page controls input and size. */
  you: boolean;
  /** Some page controls it (maybe this one). */
  held: boolean;
  /** The PTY size the server reports. */
  cols: number;
  rows: number;
  /** Output before what is on screen was dropped from the server's ring. */
  truncated: boolean;
  /** OSC 133 state, when the shell emits it. */
  phase: ShellPhase | null;
  lastExitCode: number | null;
  /** A pending OSC 52 write the user has not accepted or dismissed. */
  clipboard: string | null;
  /** When typed input was last refused (send queue full / not connected). */
  inputRejectedAt: number | null;
  /** The mobile toolbar's sticky Ctrl. */
  ctrlLatched: boolean;
  /** The view is initialised and attached to its socket. */
  viewReady: boolean;
  /** The view could not start (e.g. the terminal module failed to load). */
  error: string | null;
  /** The last restart attempt failed (shown on the tab, retryable). */
  restartError: unknown;
  /** The key this entry replaced on restart (its tab slot is reused). */
  replaces: string | null;
}

/** Basename of an OSC 7 `file://host/path` report; `null` when it carries
 *  no usable path. The URI is untrusted metadata — only ever shown. */
export function cwdFromOsc7(uri: string): { name: string; path: string } | null {
  if (!uri) return null;
  let path: string;
  try {
    const url = new URL(uri);
    if (url.protocol !== "file:" && url.protocol !== "kitty-shell-cwd:") return null;
    path = decodeURIComponent(url.pathname);
  } catch {
    return null;
  }
  if (!path) return null;
  const trimmed = path.replace(/\/+$/, "");
  if (!trimmed) return { name: "/", path: "/" };
  const name = trimmed.slice(trimmed.lastIndexOf("/") + 1);
  return name ? { name, path: trimmed } : null;
}

/** Last path segment of a project root (`/repo/ccteam` → `ccteam`). */
export function dirName(path: string | null | undefined): string | null {
  if (!path) return null;
  const trimmed = path.replace(/[/\\]+$/, "");
  const name = trimmed.slice(Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\")) + 1);
  return name || null;
}

/** The title every terminal tab shows. A user title is shown as typed. The
 *  others use the shell's current directory name (OSC 7) or, until the shell
 *  reports one, the project's root directory name — de-duplicated within a
 *  project in tab order (`ccteam`, `ccteam 2`), skipping names users chose. */
export function terminalTitles(
  entries: readonly TerminalEntry[],
  projectDir: (project: string) => string | null,
): Map<string, string> {
  const titles = new Map<string, string>();
  const byProject = new Map<string, TerminalEntry[]>();
  for (const entry of entries) {
    const list = byProject.get(entry.project) ?? [];
    list.push(entry);
    byProject.set(entry.project, list);
  }
  for (const [project, list] of byProject) {
    const ordered = [...list].sort((a, b) => a.order - b.order);
    const used = new Set<string>();
    for (const entry of ordered) {
      if (entry.userTitle) {
        titles.set(entry.key, entry.userTitle);
        used.add(entry.userTitle);
      }
    }
    for (const entry of ordered) {
      if (entry.userTitle) continue;
      const base = entry.cwdName ?? projectDir(project) ?? project;
      let title = base;
      for (let n = 2; used.has(title); n++) title = `${base} ${n}`;
      used.add(title);
      titles.set(entry.key, title);
    }
  }
  return titles;
}

/** The terminal the header button / Ctrl+` brings up in a project: the one
 *  used last that can still be used, else the one used last at all. */
export function pickTerminal(
  entries: readonly TerminalEntry[],
  project: string,
  lastUsed: (key: string) => number,
): TerminalEntry | null {
  const mine = entries.filter((entry) => entry.project === project);
  const rank = (list: TerminalEntry[]) =>
    list.reduce<TerminalEntry | null>(
      (best, entry) => (!best || lastUsed(entry.key) > lastUsed(best.key) || (lastUsed(entry.key) === lastUsed(best.key) && entry.order > best.order) ? entry : best),
      null,
    );
  return rank(mine.filter((entry) => !entry.ended)) ?? rank(mine);
}

/** `Ctrl+\`` on every platform (never `Cmd`: macOS cycles windows with it). */
export function isTerminalHotkey(event: {
  key: string;
  code?: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
}): boolean {
  if (!event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return false;
  return event.code === "Backquote" || event.key === "`";
}

/** The Ctrl+` cycle: not visible → open and focus; visible but not focused →
 *  focus; focused → collapse the workspace and hand focus to the chat. */
export function terminalHotkeyAction(state: { visible: boolean; focused: boolean }): "open" | "focus" | "collapse" {
  if (state.focused) return "collapse";
  return state.visible ? "focus" : "open";
}

/** The mobile toolbar's sticky Ctrl applied to the next typed character:
 *  letters and `@[\]^_ ` become their C0 control (Ctrl+C → ETX). Anything
 *  else passes through unchanged. */
export function ctrlChord(data: string): string {
  if (data.length !== 1) return data;
  const code = data.toUpperCase().charCodeAt(0);
  if (code === 0x20) return "\x00";
  if (code >= 0x40 && code <= 0x5f) return String.fromCharCode(code & 0x1f);
  if (data === "?") return "\x7f";
  return data;
}

/** A terminal ended this way is already gone on the server; closing its tab
 *  must not send a DELETE. (`auth_revoked` only dropped the sockets — the
 *  shell still waits out its grace, so it is ended explicitly.) */
export function endedOnServer(reason: TerminalEndReason | null): boolean {
  return reason !== null && reason !== "auth_revoked";
}

// ---- the view contract (implemented by the lazily loaded WTerm module) ----

export interface TerminalSearchState {
  query: string;
  count: number;
  activeIndex: number;
  searching: boolean;
  limited: boolean;
}

export interface TerminalViewCallbacks {
  /** Typed input and host replies (UTF-8 text). */
  onData(data: string): void;
  /** Raw X10 mouse reports. */
  onBinary(data: Uint8Array): void;
  /** The grid size the view applied (fit or explicit). */
  onResize(cols: number, rows: number): void;
  onWorkingDirectory(uri: string): void;
  onShellIntegration(state: { phase: ShellPhase; exitCode: number | null }): void;
  onClipboardWrite(text: string): void;
  onSearchChange(state: TerminalSearchState): void;
  /** The find shortcut inside the terminal (⌘F / Ctrl+Shift+F). */
  onFindRequest(): void;
}

export interface TerminalViewOptions {
  cols: number;
  rows: number;
  paused: boolean;
  callbacks: TerminalViewCallbacks;
}

export interface TerminalViewHandle {
  /** The element to mount in the terminal's pane. */
  readonly element: HTMLElement;
  /** Resolves once the core is loaded and the grid initialised. */
  readonly ready: Promise<void>;
  write(data: Uint8Array | string): void;
  /** Forget everything on screen and in history (a server `reset`). */
  reset(): void;
  resize(cols: number, rows: number): void;
  /** `true`: the grid follows the pane (this page controls the size);
   *  `false`: the grid keeps the server's size and the pane scrolls. */
  setFollow(follow: boolean): void;
  /** Fit the grid to the pane now (follow mode). */
  fit(): void;
  setPaused(paused: boolean): void;
  focus(): void;
  hasFocus(): boolean;
  search(query: string): void;
  findNext(): void;
  findPrevious(): void;
  clearSearch(): void;
  /** Scroll to the previous (-1) / next (1) shell prompt (OSC 133). */
  scrollToPrompt(direction: -1 | 1): boolean;
  destroy(): void;
}

export type CreateTerminalView = (options: TerminalViewOptions) => TerminalViewHandle;
