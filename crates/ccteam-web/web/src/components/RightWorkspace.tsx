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
//   · context — an empty slot SessionView portals its per-sid ContextPanel into.
// Another kind (a terminal) adds its pane here and its label / icon in the
// tab bar; the frame itself never unmounts, so neither does what it hosts.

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
import { ArrowLeft, Gauge, FolderTree, Maximize2, Minimize2, PanelRightClose, X } from "lucide-react";

import type { WorkspaceController } from "../hooks/useWorkspace";
import { makeT, type Lang } from "../lib/i18n";
import {
  activeTab,
  escapeCollapses,
  readWorkspaceLayout,
  writeWorkspaceLayout,
  type WorkspaceTab,
} from "../lib/workspaceState";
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
  const [defaultLayout] = useState(() => readWorkspaceLayout(storage()));
  return (
    <Group
      orientation="horizontal"
      id="session-workspace"
      elementRef={controller.hostRef}
      className={`workspace-host${shown ? "" : " workspace-closed"}${maximized ? " workspace-maximized" : ""}${narrow ? " workspace-narrow" : ""}`}
      data-testid="workspace-host"
      defaultLayout={defaultLayout}
      onLayoutChanged={(layout) => {
        // Only a docked, side-by-side split is a width the user chose: a
        // hidden, maximized or overlaid workspace must not overwrite it.
        if (shown && !maximized && !narrow) writeWorkspaceLayout(storage(), layout);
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

  // A user open moves keyboard focus into the pane it shows (never a restore).
  const panes = useRef<Map<string, HTMLDivElement>>(new Map());
  const focusSeq = useRef(state.focusSeq);
  useEffect(() => {
    if (focusSeq.current === state.focusSeq) return;
    focusSeq.current = state.focusSeq;
    if (shown && state.active) panes.current.get(state.active)?.focus();
  }, [state.focusSeq, state.active, shown]);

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

  const label = (tab: WorkspaceTab) => (tab.kind === "files" ? t("filesTitle") : t("ctxPanelTitle"));
  const closeLabel = (tab: WorkspaceTab) => (tab.kind === "files" ? t("filesClose") : t("ctxClosePanel"));
  const has = (id: string) => state.tabs.some((tab) => tab.id === id);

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
            return (
              <div key={tab.id} className={`ws-tab${selected ? " active" : ""}`}>
                <button
                  type="button"
                  role="tab"
                  id={`ws-tab-${tab.id}`}
                  data-testid={`ws-tab-${tab.id}`}
                  className="ws-tab-label"
                  aria-selected={selected}
                  aria-controls={`ws-pane-${tab.id}`}
                  onClick={() => controller.activate(tab.id)}
                >
                  {tab.kind === "files" ? <FolderTree aria-hidden /> : <Gauge aria-hidden />}
                  <span>{label(tab)}</span>
                </button>
                <button
                  type="button"
                  className="ws-tab-close"
                  aria-label={closeLabel(tab)}
                  title={closeLabel(tab)}
                  data-testid={tab.kind === "context" ? "ctx-close" : `ws-close-${tab.id}`}
                  onClick={() => controller.close(tab)}
                >
                  <X aria-hidden />
                </button>
              </div>
            );
          })}
        </div>
        <div className="ws-actions">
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
      </div>
    </section>
  );
}
