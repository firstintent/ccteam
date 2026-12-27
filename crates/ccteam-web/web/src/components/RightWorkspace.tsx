// The unified right workspace frame: ChatConsole wraps its view switch in
// `WorkspaceLayout`, which owns the `[main view | workspace]` split (width
// remembered in `ccteam.workspace.layout`), the tab bar and maximize /
// restore / collapse. Shown on session pages only; elsewhere it is hidden but
// stays mounted, so what it hosts survives navigation (the DshFrameHost
// keep-alive idea). ≤820px of container it is a full-screen overlay.
//
// Panes, by owner (see `hooks/useWorkspace.ts`):
//   · files   — FileWorkspace, mounted here per project on first visit and
//               kept while hidden (file tabs / reading position survive
//               session switches inside the project);
//   · context — the session info pane: an empty slot SessionView portals its
//               per-sid SessionInfoPanel into;
//   · terminal — one pane per live terminal of the identity (any project),
//               each hosting the WTerm view its store owns; only the one on
//               screen paints. Tabs: `+` opens a shell, × ends it, a
//               double-click renames it.
// The frame itself never unmounts, so neither does what it hosts.

import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react";
import { Group, Panel, Separator } from "react-resizable-panels";
import { ArrowLeft, FolderTree, Info, Maximize2, Minimize2, PanelRightClose, Plus, SquareTerminal, X } from "lucide-react";

import { useMobileKeyboard } from "../hooks/useMobileKeyboard";
import type { WorkspaceController } from "../hooks/useWorkspace";
import { makeT, type Lang } from "../lib/i18n";
import { terminalKeyOfTab, terminalTabId, type TerminalEntry } from "../lib/terminalModel";
import {
  activeTab,
  escapeCollapses,
  readWorkspaceLayout,
  writeWorkspaceLayout,
  type WorkspaceTab,
} from "../lib/workspaceState";
import { InlineRename } from "./InlineRename";
import { TerminalPane } from "./TerminalPane";
import "./fileWorkspace.css";
import "./rightWorkspace.css";

const FileWorkspace = lazy(() => import("./FileWorkspace"));

function storage(): Storage | null {
  return typeof localStorage === "undefined" ? null : localStorage;
}

export function WorkspaceLayout({
  controller,
  lang,
  children,
}: {
  controller: WorkspaceController;
  lang: Lang;
  /** The main view (the shell's view switch). */
  children: ReactNode;
}) {
  const { shown, narrow, state } = controller;
  const maximized = shown && state.maximized && !narrow;
  // Only a docked, side-by-side split has a separator on screen.
  const docked = shown && !maximized && !narrow;
  const [defaultLayout] = useState(() => readWorkspaceLayout(storage()));
  return (
    <Group
      orientation="horizontal"
      id="session-workspace"
      elementRef={controller.hostRef}
      className={`workspace-host${shown ? "" : " workspace-closed"}${maximized ? " workspace-maximized" : ""}${narrow ? " workspace-narrow" : ""}`}
      data-testid="workspace-host"
      defaultLayout={defaultLayout}
      // Hidden / maximized / overlaid states hide a panel and the separator
      // with `display: none`, but the library still hit-tests every child by
      // its on-screen rect: the hidden ones collapse to (0,0) and the "gap"
      // from there to the visible panel — the whole sidebar — became a
      // document-wide resize cursor. Resizing exists only while docked.
      disabled={!docked}
      onLayoutChanged={(layout) => {
        // Only a docked, side-by-side split is a width the user chose: a
        // hidden, maximized or overlaid workspace must not overwrite it.
        if (docked) writeWorkspaceLayout(storage(), layout);
      }}
    >
      <Panel id="session-chat" className="main-view" minSize="280px" style={{ overflow: "hidden" }}>
        {children}
      </Panel>
      <Separator className="workspace-separator outer-separator" />
      <Panel id="session-right-workspace" className="right-workspace-panel" minSize="320px" defaultSize="45%">
        <RightWorkspace controller={controller} lang={lang} maximized={maximized} />
      </Panel>
    </Group>
  );
}

function RightWorkspace({
  controller,
  lang,
  maximized,
}: {
  controller: WorkspaceController;
  lang: Lang;
  maximized: boolean;
}) {
  const t = makeT(lang);
  const { state, shown, narrow, files } = controller;
  const project = state.project;
  const input = useSyncExternalStore(files.subscribe, files.get, files.get);
  const current = activeTab(state);

  // Files mounts on its first visit in this project and then stays (hidden)
  // until the workspace moves to another project — keyed by project, so a
  // project switch never shows the previous project's tree.
  const filesActive = shown && state.active === "files";
  const [filesProject, setFilesProject] = useState<string | null>(null);
  if (filesActive && project && filesProject !== project) setFilesProject(project);
  const mountFiles = !!project && filesProject === project;
  // A chat file link opens in its own project's pane only; once the
  // workspace moves on, it is spent (a pane remounted later must not
  // reopen a file the user already closed).
  const link = input.link;
  const target = link && link.project === project ? link.target : null;
  useEffect(() => {
    if (link && link.project !== project) files.set({ link: null });
  }, [files, link, project]);

  // A user open moves keyboard focus into the pane it shows (never a
  // restore); a terminal pane hands it to the shell's input.
  const panes = useRef<Map<string, HTMLDivElement>>(new Map());
  const focusSeq = useRef(state.focusSeq);
  const { terminals } = controller;
  useEffect(() => {
    if (focusSeq.current === state.focusSeq) return;
    focusSeq.current = state.focusSeq;
    if (!shown || !state.active) return;
    const terminal = terminalKeyOfTab(state.active);
    if (terminal) terminals.focus(terminal);
    else panes.current.get(state.active)?.focus();
  }, [state.focusSeq, state.active, shown, terminals]);

  const filesPaneRef = useCallback((element: HTMLDivElement | null) => {
    if (element) panes.current.set("files", element);
    else panes.current.delete("files");
  }, []);
  const { setContextSlot } = controller;
  const contextPaneRef = useCallback(
    (element: HTMLDivElement | null) => {
      if (element) panes.current.set("context", element);
      else panes.current.delete("context");
      setContextSlot(element);
    },
    [setContextSlot],
  );

  // Escape anywhere inside the workspace hides it. Listened for on the
  // document, after React's own dispatch: the Context pane is a portal whose
  // React events bubble through SessionView, not this frame, and a pane that
  // handles Escape itself (CodeMirror's search, an input) prevents or stops
  // it first. Containment is checked on the DOM, where the portal lives here.
  const section = useRef<HTMLElement>(null);
  const escape = useRef({ collapses: false, collapse: controller.collapse });
  useEffect(() => {
    escape.current = { collapses: !!current && escapeCollapses(current.kind), collapse: controller.collapse };
  });
  useEffect(() => {
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || !escape.current.collapses) return;
      if (!(event.target instanceof Node) || !section.current?.contains(event.target)) return;
      // Consumed: window-level Escape handlers (the StepInspector's close)
      // must not act on the same key.
      event.preventDefault();
      event.stopPropagation();
      escape.current.collapse();
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, []);

  const { terminalSnapshot, terminalTitles } = controller;
  const terminalEntries = terminalSnapshot.enabled ? terminalSnapshot.entries : [];
  const entryOf = (tab: WorkspaceTab): TerminalEntry | null => {
    const key = terminalKeyOfTab(tab.id);
    return key ? (terminalEntries.find((entry) => entry.key === key) ?? null) : null;
  };
  const label = (tab: WorkspaceTab) => {
    if (tab.kind === "files") return t("filesTitle");
    if (tab.kind === "context") return t("ctxPanelTitle");
    const key = terminalKeyOfTab(tab.id);
    return (key && terminalTitles.get(key)) || t("terminal");
  };
  const closeLabel = (tab: WorkspaceTab) =>
    tab.kind === "files" ? t("filesClose") : tab.kind === "context" ? t("ctxClosePanel") : t("termClose");
  const has = (id: string) => state.tabs.some((tab) => tab.id === id);
  const [renaming, setRenaming] = useState<string | null>(null);
  const touch = useMobileKeyboard();

  return (
    <section
      className="right-workspace"
      data-testid="right-workspace"
      aria-label={t("rightPanelTools")}
      ref={section}
    >
      <div className="ws-bar">
        <div className="ws-tabs" role="tablist" aria-label={t("wsTabs")}>
          {state.tabs.map((tab) => {
            const selected = tab.id === state.active;
            const terminal = tab.kind === "terminal" ? entryOf(tab) : null;
            const text = label(tab);
            return (
              <div
                key={tab.id}
                className={`ws-tab${selected ? " active" : ""}${tab.kind === "terminal" ? " ws-tab-terminal" : ""}`}
              >
                {renaming === tab.id && terminal ? (
                  <InlineRename
                    className="ws-tab-rename"
                    initial={text}
                    maxLength={128}
                    ariaLabel={t("termRename")}
                    onSubmit={(title) => {
                      setRenaming(null);
                      controller.renameTerminal(terminal.key, title);
                    }}
                    onCancel={() => setRenaming(null)}
                  />
                ) : (
                  <button
                    type="button"
                    role="tab"
                    id={`ws-tab-${tab.id}`}
                    data-testid={`ws-tab-${tab.kind === "terminal" ? `terminal-${terminal?.tid ?? ""}` : tab.id}`}
                    className="ws-tab-label"
                    aria-selected={selected}
                    aria-controls={`ws-pane-${tab.id}`}
                    title={tab.kind === "terminal" ? (terminal?.cwdPath ?? text) : undefined}
                    onClick={() => controller.activate(tab.id)}
                    onDoubleClick={tab.kind === "terminal" && terminal ? () => setRenaming(tab.id) : undefined}
                  >
                    {tab.kind === "files" ? (
                      <FolderTree aria-hidden />
                    ) : tab.kind === "context" ? (
                      <Info aria-hidden />
                    ) : (
                      <SquareTerminal aria-hidden />
                    )}
                    <span>{text}</span>
                    {terminal ? <TerminalDot entry={terminal} /> : null}
                  </button>
                )}
                <button
                  type="button"
                  className="ws-tab-close"
                  aria-label={closeLabel(tab)}
                  title={closeLabel(tab)}
                  data-testid={
                    tab.kind === "context"
                      ? "ctx-close"
                      : tab.kind === "terminal"
                        ? `ws-close-terminal-${terminal?.tid ?? ""}`
                        : `ws-close-${tab.id}`
                  }
                  onClick={() => controller.close(tab)}
                >
                  <X aria-hidden />
                </button>
              </div>
            );
          })}
        </div>
        <div className="ws-actions">
          {controller.terminalsAvailable && project ? (
            <button
              type="button"
              className="icon-btn sm"
              data-testid="ws-new-terminal"
              aria-label={t("termNew")}
              title={t("termNew")}
              onClick={controller.newTerminal}
            >
              <Plus />
            </button>
          ) : null}
          {narrow ? null : (
            <button
              type="button"
              className="icon-btn sm"
              data-testid="ws-maximize"
              aria-pressed={maximized}
              aria-label={maximized ? t("wsRestore") : t("wsMaximize")}
              title={maximized ? t("wsRestore") : t("wsMaximize")}
              onClick={() => controller.maximize(!maximized)}
            >
              {maximized ? <Minimize2 /> : <Maximize2 />}
            </button>
          )}
          <button
            type="button"
            className="icon-btn sm"
            data-testid="ws-collapse"
            aria-label={narrow ? t("wsBackToChat") : t("wsCollapse")}
            title={narrow ? t("wsBackToChat") : t("wsCollapse")}
            onClick={controller.collapse}
          >
            {narrow ? <ArrowLeft /> : <PanelRightClose />}
          </button>
        </div>
      </div>
      <div className="ws-panes">
        <div
          ref={filesPaneRef}
          id="ws-pane-files"
          className="ws-pane"
          role={has("files") ? "tabpanel" : undefined}
          aria-labelledby={has("files") ? "ws-tab-files" : undefined}
          tabIndex={-1}
          hidden={state.active !== "files"}
        >
          {mountFiles && project ? (
            <Suspense fallback={<div className="files-empty">{t("filesLoading")}</div>}>
              <FileWorkspace
                key={project}
                project={project}
                lang={lang}
                target={target}
                refreshKey={input.refreshKey}
                visible={filesActive}
              />
            </Suspense>
          ) : null}
        </div>
        <div
          ref={contextPaneRef}
          id="ws-pane-context"
          className="ws-pane"
          role={has("context") ? "tabpanel" : undefined}
          aria-labelledby={has("context") ? "ws-tab-context" : undefined}
          tabIndex={-1}
          hidden={state.active !== "context"}
          data-testid="ws-context-slot"
        />
        {terminalEntries.map((entry) => {
          const id = terminalTabId(entry.key);
          return (
            <div
              key={entry.key}
              id={`ws-pane-${id}`}
              className="ws-pane ws-pane-terminal"
              role={has(id) ? "tabpanel" : undefined}
              aria-labelledby={has(id) ? `ws-tab-${id}` : undefined}
              hidden={state.active !== id}
            >
              <TerminalPane
                entry={entry}
                store={terminals}
                lang={lang}
                touch={touch.isMobile}
                keyboardHeight={touch.keyboardHeight}
                onRestart={controller.restartTerminal}
              />
            </div>
          );
        })}
      </div>
    </section>
  );
}

/** A terminal tab's state at a glance: a command running / the last one
 *  failed (OSC 133, when the shell reports it), exited, or ended. */
function TerminalDot({ entry }: { entry: TerminalEntry }) {
  const state = entry.ended
    ? "ended"
    : entry.status === "exited"
      ? "exited"
      : entry.phase === "running"
        ? "running"
        : entry.phase === "complete" && entry.lastExitCode !== null && entry.lastExitCode !== 0
          ? "failed"
          : null;
  if (!state) return null;
  return <span className={`ws-term-dot ${state}`} data-state={state} aria-hidden />;
}
