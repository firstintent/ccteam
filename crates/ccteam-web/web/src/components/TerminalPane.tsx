// One project terminal's pane in the right workspace (#251): the WTerm view
// (owned by the terminal store, mounted here) plus the chrome a shell tab
// needs — who controls it (takeover), why it ended or exited (restart),
// reconnect / truncation / refused-input notices, an application's
// clipboard request (copied only on the user's click), find, prompt jumps
// and, on touch devices, the key strip.
//
// Everything shown from the terminal itself (the OSC 7 directory, the OSC 133
// command state) is display-only.

import { useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { ChevronDown, ChevronUp, RotateCcw, Search, X } from "lucide-react";

import { copyText } from "../lib/clipboard";
import { makeT, type Lang } from "../lib/i18n";
import { terminalErrorText } from "../lib/terminalApi";
import type { TerminalEndReason, TerminalEntry } from "../lib/terminalModel";
import type { TerminalStore } from "../lib/terminalStore";
import { toastBus } from "../lib/toastBus";
import { MobileTerminalToolbar } from "./MobileTerminalToolbar";

const END_TEXT: Record<TerminalEndReason, string> = {
  user_closed: "termEndedUserClosed",
  grace_expired: "termEndedGraceExpired",
  disabled: "termEndedDisabled",
  auth_revoked: "termEndedAuthRevoked",
  daemon_shutdown: "termEndedDaemonShutdown",
  project_removed: "termEndedProjectRemoved",
  gone: "termEndedGone",
};

/** How long "input not accepted" stays up. */
const REJECTED_NOTICE_MS = 4000;

/** Clipboard previews longer than this are cut (the copy is complete). */
const CLIPBOARD_PREVIEW_CHARS = 400;

export function TerminalPane({
  entry,
  store,
  lang,
  touch,
  keyboardHeight,
  onRestart,
}: {
  entry: TerminalEntry;
  store: TerminalStore;
  lang: Lang;
  /** A touch-primary device: show the key strip. */
  touch: boolean;
  /** Soft-keyboard occlusion the key strip lifts itself above. */
  keyboardHeight: number;
  onRestart: (key: string) => void;
}) {
  const t = makeT(lang);
  const { key } = entry;
  const viewport = useRef<HTMLDivElement | null>(null);

  // The view lives in the store (it outlives any re-render); mount its
  // element here once it is ready.
  useLayoutEffect(() => {
    const view = store.view(key);
    const host = viewport.current;
    if (!entry.viewReady || !view || !host) return;
    if (view.element.parentElement !== host) host.appendChild(view.element);
    if (store.isVisible(key)) view.fit();
    store.mounted(key);
  }, [store, key, entry.viewReady]);

  const subscribe = useCallback((listener: () => void) => store.subscribePane(key, listener), [store, key]);
  const getPane = useCallback(() => store.paneState(key), [store, key]);
  const pane = useSyncExternalStore(subscribe, getPane, getPane);

  // ---- find ------------------------------------------------------------------
  // Open while a find shortcut (counted by the store) or the button is newer
  // than the last close.
  const [closedAtFind, setClosedAtFind] = useState(pane.findRequests);
  const [buttonOpen, setButtonOpen] = useState(false);
  const [query, setQuery] = useState("");
  const searchOpen = buttonOpen || pane.findRequests !== closedAtFind;
  const closeSearch = () => {
    setClosedAtFind(pane.findRequests);
    setButtonOpen(false);
    setQuery("");
    store.view(key)?.clearSearch();
    store.focus(key);
  };
  const search = pane.search;
  const searchCount =
    search && query && search.query === query
      ? search.count > 0
        ? `${search.activeIndex + 1}/${search.count}${search.limited ? "+" : ""}`
        : search.searching
          ? "…"
          : t("termSearchNone")
      : "";

  // ---- notices -----------------------------------------------------------------
  const rejectedAt = entry.inputRejectedAt;
  useEffect(() => {
    if (rejectedAt === null) return;
    const timer = setTimeout(() => store.clearInputRejected(key), REJECTED_NOTICE_MS);
    return () => clearTimeout(timer);
  }, [store, key, rejectedAt]);

  const running = entry.status === "running" && !entry.ended;
  const readOnly = running && !entry.you && entry.held;
  // Not after the project is gone, terminals are off, or the credentials
  // were revoked: a new shell could not open there.
  const canRestart =
    entry.status === "exited" ||
    (entry.ended !== null && !["disabled", "auth_revoked", "project_removed"].includes(entry.ended));
  const exitText =
    entry.status === "exited"
      ? entry.signal
        ? t("termExitedSignal").replace("{signal}", entry.signal)
        : t("termExitedCode").replace("{code}", entry.exitCode === null ? "?" : String(entry.exitCode))
      : null;

  const clipboard = entry.clipboard;
  const copyClipboard = async () => {
    if (clipboard === null) return;
    const ok = await copyText(clipboard);
    if (ok) toastBus.handler?.info(t("termClipboardCopied"));
    else toastBus.handler?.error(t("termClipboardFailed"));
    store.resolveClipboard(key);
  };

  const phaseTitle =
    entry.phase === "running"
      ? t("termRunning")
      : entry.phase === "complete" && entry.lastExitCode !== null && entry.lastExitCode !== 0
        ? t("termLastFailed").replace("{code}", String(entry.lastExitCode))
        : null;

  return (
    <div className="term-pane" data-testid={`terminal-pane-${entry.tid}`} data-terminal-key={key}>
      <div className="term-bar">
        <span className="term-cwd" title={entry.cwdPath ?? undefined} data-testid="terminal-cwd">
          {entry.cwdPath ?? ""}
        </span>
        {phaseTitle ? (
          <span
            className={`term-phase ${entry.phase === "running" ? "running" : "failed"}`}
            title={phaseTitle}
            aria-label={phaseTitle}
            role="img"
          />
        ) : null}
        {entry.phase !== null ? (
          <>
            <button
              type="button"
              className="icon-btn sm"
              aria-label={t("termPromptPrev")}
              title={t("termPromptPrev")}
              onClick={() => store.view(key)?.scrollToPrompt(-1)}
            >
              <ChevronUp />
            </button>
            <button
              type="button"
              className="icon-btn sm"
              aria-label={t("termPromptNext")}
              title={t("termPromptNext")}
              onClick={() => store.view(key)?.scrollToPrompt(1)}
            >
              <ChevronDown />
            </button>
          </>
        ) : null}
        <button
          type="button"
          className="icon-btn sm"
          aria-label={t("termSearch")}
          title={t("termSearch")}
          data-testid="terminal-search-toggle"
          onClick={() => (searchOpen ? closeSearch() : setButtonOpen(true))}
        >
          <Search />
        </button>
      </div>

      <div className="term-notices" aria-live="polite">
        {entry.error ? (
          <div className="term-notice error" role="alert">
            {t("termStartFailed")}: {entry.error}
          </div>
        ) : null}
        {entry.restartError ? (
          <div className="term-notice error" role="alert" data-testid="terminal-restart-error">
            {terminalErrorText(lang, entry.restartError)}
          </div>
        ) : null}
        {entry.ended ? (
          <div className="term-notice ended" data-testid="terminal-ended" data-reason={entry.ended}>
            <span>{t(END_TEXT[entry.ended])}</span>
            {canRestart ? (
              <button type="button" className="term-notice-action" onClick={() => onRestart(key)}>
                <RotateCcw aria-hidden />
                {t("termRestart")}
              </button>
            ) : null}
          </div>
        ) : exitText ? (
          <div className="term-notice exited" data-testid="terminal-exited">
            <span>{exitText}</span>
            <button
              type="button"
              className="term-notice-action"
              data-testid="terminal-restart"
              onClick={() => onRestart(key)}
            >
              <RotateCcw aria-hidden />
              {t("termRestart")}
            </button>
          </div>
        ) : null}
        {readOnly ? (
          <div className="term-notice control" data-testid="terminal-readonly">
            <span>{t("termReadOnly")}</span>
            <span aria-hidden>·</span>
            <button
              type="button"
              className="term-notice-action"
              data-testid="terminal-takeover"
              onClick={() => store.takeover(key)}
            >
              {t("termTakeover")}
            </button>
          </div>
        ) : null}
        {!entry.ended && entry.link === "retrying" ? (
          <div className="term-notice" data-testid="terminal-reconnecting">
            {t("termReconnecting")}
          </div>
        ) : null}
        {entry.truncated ? (
          <div className="term-notice" data-testid="terminal-truncated">
            <span>{t("termTruncated")}</span>
            <button
              type="button"
              className="term-notice-close"
              aria-label={t("termDismiss")}
              onClick={() => store.dismissTruncated(key)}
            >
              <X aria-hidden />
            </button>
          </div>
        ) : null}
        {rejectedAt !== null ? (
          <div className="term-notice error" role="alert" data-testid="terminal-input-rejected">
            {t("termInputRejected")}
          </div>
        ) : null}
        {clipboard !== null ? (
          <div className="term-notice clipboard" data-testid="terminal-clipboard">
            <span>{t("termClipboardAsk")}</span>
            <code className="term-clipboard-preview">
              {clipboard.length > CLIPBOARD_PREVIEW_CHARS ? `${clipboard.slice(0, CLIPBOARD_PREVIEW_CHARS)}…` : clipboard}
            </code>
            <span className="term-notice-buttons">
              <button type="button" className="term-notice-action" onClick={() => void copyClipboard()}>
                {t("termClipboardCopy")}
              </button>
              <button type="button" className="term-notice-action" onClick={() => store.resolveClipboard(key)}>
                {t("termClipboardIgnore")}
              </button>
            </span>
          </div>
        ) : null}
      </div>

      <div className="term-stage">
        <div className="term-viewport" ref={viewport} data-testid="terminal-viewport" />
        {!entry.viewReady && !entry.error ? <div className="term-loading">{t("termConnecting")}</div> : null}
        {searchOpen ? (
          <div className="term-find" role="search" data-testid="terminal-find">
            <input
              key={pane.findRequests}
              // A fresh find shortcut remounts the field so it takes focus again.
              autoFocus
              type="text"
              value={query}
              placeholder={t("termSearchPh")}
              aria-label={t("termSearchPh")}
              onChange={(event) => {
                setQuery(event.target.value);
                store.view(key)?.search(event.target.value);
              }}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  if (event.shiftKey) store.view(key)?.findPrevious();
                  else store.view(key)?.findNext();
                } else if (event.key === "Escape") {
                  event.preventDefault();
                  event.stopPropagation();
                  closeSearch();
                }
              }}
            />
            <span className="term-find-count" data-testid="terminal-find-count">
              {searchCount}
            </span>
            <button
              type="button"
              className="icon-btn sm"
              aria-label={t("termSearchPrev")}
              title={t("termSearchPrev")}
              onClick={() => store.view(key)?.findPrevious()}
            >
              <ChevronUp />
            </button>
            <button
              type="button"
              className="icon-btn sm"
              aria-label={t("termSearchNext")}
              title={t("termSearchNext")}
              onClick={() => store.view(key)?.findNext()}
            >
              <ChevronDown />
            </button>
            <button
              type="button"
              className="icon-btn sm"
              aria-label={t("termSearchClose")}
              title={t("termSearchClose")}
              onClick={closeSearch}
            >
              <X />
            </button>
          </div>
        ) : null}
      </div>

      {touch && running ? (
        <MobileTerminalToolbar
          lang={lang}
          sendData={(data) => store.input(key, data)}
          focusTerminal={() => store.focus(key)}
          terminalInput={() => store.view(key)?.element.querySelector("textarea") ?? null}
          keyboardHeight={keyboardHeight}
          ctrlActive={entry.ctrlLatched}
          onCtrlToggle={() => store.toggleCtrl(key)}
        />
      ) : null}
    </div>
  );
}
