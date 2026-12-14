// The unified right workspace's live state, owned by ChatConsole — above the
// per-sid `SessionView` (which remounts on every session switch) and outside
// the view switch, so the workspace and what it hosts survive session, view
// and project changes. Model + rules live in `lib/workspaceState.ts`.
//
// Content is held by whoever owns its lifetime:
//   · Files   — per project, mounted by the workspace frame itself; SessionView
//               only publishes the turn-boundary refresh signal and chat file
//               links through the small `files` store below.
//   · Context — per sid: SessionView renders its ContextPanel into the
//               workspace's context slot through a portal (`contextSlot`).
//   · Terminal — per identity: the tab model already carries the kind; its
//               store (instances, sockets) belongs in this controller.
//
// SessionView reaches all of it through `useWorkspace()`; without a provider
// (a standalone render) it gets null and its header buttons do nothing.

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
  type RefObject,
} from "react";

import type { FileTarget } from "../lib/filesApi";
import {
  CONTEXT_TAB,
  EMPTY_WORKSPACE,
  FILES_TAB,
  WORKSPACE_NARROW_PX,
  readWorkspaceRecord,
  workspaceOpen,
  workspaceReducer,
  workspaceRecordKey,
  writeWorkspaceRecord,
  type WorkspaceState,
  type WorkspaceTab,
  type WorkspaceTabKind,
} from "../lib/workspaceState";

// ---- Files inputs published by the session on screen -----------------------

/** A chat file link followed in a session of `project` (object identity =
 *  one navigation). It belongs to that project's Files pane only, and is
 *  dropped once the workspace moves to another project — a pane mounted
 *  later never replays it. */
export interface WorkspaceFileLink {
  project: string;
  target: FileTarget;
}

export interface WorkspaceFilesInput {
  /** Identity of the newest turn-ending frame of the session on screen: a
   *  change re-reads the tree and the open file. */
  refreshKey: string | null;
  /** The last chat file link followed, not yet superseded by a project
   *  switch. */
  link: WorkspaceFileLink | null;
}

export interface WorkspaceFilesStore {
  get(): WorkspaceFilesInput;
  subscribe(listener: () => void): () => void;
  set(patch: Partial<WorkspaceFilesInput>): void;
}

/** An external store, so a turn boundary re-renders the Files pane only —
 *  not the whole shell (sidebar, view) a state lift into ChatConsole would. */
export function createWorkspaceFilesStore(): WorkspaceFilesStore {
  let snapshot: WorkspaceFilesInput = { refreshKey: null, link: null };
  const listeners = new Set<() => void>();
  return {
    get: () => snapshot,
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    set(patch) {
      const next = { ...snapshot, ...patch };
      if (next.refreshKey === snapshot.refreshKey && next.link === snapshot.link) return;
      snapshot = next;
      for (const listener of listeners) listener();
    },
  };
}

// ---- the API SessionView consumes ---------------------------------------------

export type FixedTabKind = "files" | "context";

export interface WorkspaceApi {
  state: WorkspaceState;
  /** On screen right now: a session page of the project the tabs belong to,
   *  with an active tab the user has not hidden. */
  shown: boolean;
  /** Where SessionView portals its per-sid ContextPanel (null until mounted). */
  contextSlot: HTMLElement | null;
  /** Header buttons: show the tab (focus moves in), or hide the workspace
   *  when that tab is already on screen. */
  toggle(kind: FixedTabKind): void;
  /** A chat file link: open Files at the target. */
  openFile(target: FileTarget): void;
  /** The session's newest turn boundary (Files refreshes on change). */
  publishRefresh(key: string): void;
}

export const WorkspaceContext = createContext<WorkspaceApi | null>(null);

export function useWorkspace(): WorkspaceApi | null {
  return useContext(WorkspaceContext);
}

/** The attribute SessionView's header buttons carry
 *  (`data-workspace-toggle="files"`), so closing a pane can hand keyboard
 *  focus back to the button that opens it. */
const WORKSPACE_TOGGLE_ATTR = "data-workspace-toggle";

const FIXED_TABS: Record<FixedTabKind, WorkspaceTab> = { files: FILES_TAB, context: CONTEXT_TAB };

function storage(): Storage | null {
  return typeof localStorage === "undefined" ? null : localStorage;
}

// ---- the controller ChatConsole owns ----------------------------------------------

export interface WorkspaceController {
  api: WorkspaceApi;
  state: WorkspaceState;
  shown: boolean;
  /** The split is phone-narrow: the workspace is a full-screen overlay. */
  narrow: boolean;
  files: WorkspaceFilesStore;
  /** The `[main view | workspace]` split element (measured for `narrow`). */
  hostRef: RefObject<HTMLDivElement | null>;
  setContextSlot(element: HTMLElement | null): void;
  activate(id: string): void;
  /** Close a tab; keyboard focus returns to the button that reopens it. */
  close(tab: WorkspaceTab): void;
  /** Hide the workspace (Escape / the collapse button); focus returns to the
   *  active tab's header button. */
  collapse(): void;
  maximize(on: boolean): void;
}

export function useWorkspaceController({
  onSessionPage,
  sid = null,
  project,
  identity,
}: {
  /** A session page is on screen (the workspace only shows there). */
  onSessionPage: boolean;
  /** The session on screen (a new one steps a phone overlay aside). */
  sid?: string | null;
  /** That session's project (`null` while unknown — e.g. a session created
   *  from Home before the rail has listed it: the workspace keeps what it
   *  shows and hides until the project is known). */
  project: string | null;
  /** `/api/v1/me` id — half of the per-project memory key. */
  identity: string | null;
}): WorkspaceController {
  const [state, dispatch] = useReducer(workspaceReducer, EMPTY_WORKSPACE);
  const [files] = useState(createWorkspaceFilesStore);
  const [contextSlot, setContextSlot] = useState<HTMLElement | null>(null);
  const [narrow, setNarrow] = useState(false);
  const narrowRef = useRef(false);
  const hostRef = useRef<HTMLDivElement | null>(null);

  // Docked vs overlay follows the split's own width (a tablet with the
  // sidebar open folds like a phone). Measured before the first paint; a
  // zero width means "not laid out" (hidden / jsdom), never "narrow".
  useLayoutEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const apply = (width: number) => {
      if (width <= 0) return;
      narrowRef.current = width <= WORKSPACE_NARROW_PX;
      setNarrow(narrowRef.current);
    };
    apply(host.clientWidth);
    const Observer = host.ownerDocument.defaultView?.ResizeObserver;
    if (!Observer) return;
    const observer = new Observer(() => apply(host.clientWidth));
    observer.observe(host);
    return () => observer.disconnect();
  }, []);

  // Per identity × project memory: entering another project's session swaps
  // in that project's tabs; switching sessions inside a project, or leaving
  // for Home / Settings, keeps everything (the frame stays mounted, hidden).
  const restoredFor = useRef<{ identity: string | null; project: string | null } | null>(null);
  useEffect(() => {
    if (!onSessionPage) return;
    const previous = restoredFor.current;
    // A transient unknown project keeps the last one (and its Files pane).
    if (project === null && previous !== null) return;
    if (previous && previous.identity === identity && previous.project === project) return;
    restoredFor.current = { identity, project };
    const key = identity && project ? workspaceRecordKey(identity, project) : null;
    dispatch({
      type: "restore",
      project,
      record: key ? readWorkspaceRecord(storage(), key) : null,
      narrow: narrowRef.current,
      // The identity just arrived for the project already on screen: what
      // the user did meanwhile stays, the memory joins it.
      keep: previous !== null && previous.identity === null && previous.project === project,
    });
  }, [onSessionPage, project, identity]);

  // Every session coming on screen is visible: the phone overlay and a
  // desktop maximize step aside for it.
  useEffect(() => {
    if (onSessionPage) dispatch({ type: "sessionShown", narrow: narrowRef.current });
  }, [onSessionPage, sid]);

  useEffect(() => {
    if (!state.dirty || !identity || !state.project) return;
    writeWorkspaceRecord(storage(), workspaceRecordKey(identity, state.project), state);
  }, [state, identity]);

  // Focus hand-back runs after the commit that hides the pane, so a button
  // that was inside a maximized-away main view is focusable again.
  const returnFocus = useRef<WorkspaceTabKind | null>(null);
  useEffect(() => {
    const kind = returnFocus.current;
    if (!kind) return;
    returnFocus.current = null;
    const toggle = document.querySelector<HTMLElement>(`[${WORKSPACE_TOGGLE_ATTR}="${kind}"]`);
    toggle?.focus();
    if (toggle && document.activeElement === toggle) return;
    // The button is out of reach (the workspace is still maximized over the
    // main view): keep focus in the workspace, on the tab now showing.
    hostRef.current?.querySelector<HTMLElement>('.ws-tab.active [role="tab"]')?.focus();
  });

  const shown = onSessionPage && state.project === project && workspaceOpen(state);

  const toggle = useCallback((kind: FixedTabKind) => dispatch({ type: "toggle", tab: FIXED_TABS[kind] }), []);
  const openFile = useCallback(
    (target: FileTarget) => {
      if (!project) return;
      files.set({ link: { project, target } });
      dispatch({ type: "open", tab: FILES_TAB });
    },
    [files, project],
  );
  const publishRefresh = useCallback((key: string) => files.set({ refreshKey: key }), [files]);
  const activate = useCallback((id: string) => dispatch({ type: "activate", id }), []);
  const close = useCallback((tab: WorkspaceTab) => {
    returnFocus.current = tab.kind;
    dispatch({ type: "close", id: tab.id });
  }, []);
  const activeKind = state.tabs.find((tab) => tab.id === state.active)?.kind ?? null;
  const collapse = useCallback(() => {
    returnFocus.current = activeKind;
    dispatch({ type: "collapse" });
  }, [activeKind]);
  const maximize = useCallback((on: boolean) => dispatch({ type: "maximize", on }), []);

  const api = useMemo<WorkspaceApi>(
    () => ({ state, shown, contextSlot, toggle, openFile, publishRefresh }),
    [state, shown, contextSlot, toggle, openFile, publishRefresh],
  );

  return {
    api,
    state,
    shown,
    narrow,
    files,
    hostRef,
    setContextSlot,
    activate,
    close,
    collapse,
    maximize,
  };
}
