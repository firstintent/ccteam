// The unified right workspace's tab model. One tabbed area beside the main
// view hosts every side tool — Files (per project), Context (per sid) and
// project terminals — so they share one width, one maximize/collapse and one
// per-project memory instead of each tool docking its own panel.
//
// Pure state + reducer + persistence (no React / DOM): ChatConsole owns the
// live instance (`hooks/useWorkspace.ts`), the vitest suite drives the rules
// directly. A tab is a descriptor `{ id, kind }`: Files and Context are
// singletons whose id is their kind; a terminal tab carries its own stable id,
// so N of them sit in the same list without restructuring.

export type WorkspaceTabKind = "files" | "context" | "terminal";

export interface WorkspaceTab {
  /** Stable identity within the tab list (the kind, for singleton tabs). */
  id: string;
  kind: WorkspaceTabKind;
}

export const FILES_TAB: WorkspaceTab = { id: "files", kind: "files" };
export const CONTEXT_TAB: WorkspaceTab = { id: "context", kind: "context" };

/** What survives a reload, per identity × project. Maximize is a transient
 *  view mode and is never written back. */
export interface WorkspaceRecord {
  tabs: WorkspaceTab[];
  active: string | null;
  collapsed: boolean;
}

export interface WorkspaceState extends WorkspaceRecord {
  /** The project this tab list belongs to; `null` = a session whose project
   *  is not known (Files cannot open there, Context still can). */
  project: string | null;
  /** The workspace fills the main area (the main view is hidden, not
   *  unmounted); restore returns to the untouched split ratio. */
  maximized: boolean;
  /** Bumped by every user action that should move keyboard focus into the
   *  active pane (opening from a header button or a chat file link). */
  focusSeq: number;
  /** A user action happened since the last restore: the record is written
   *  back. A restore itself never writes (a phone's no-auto-open must not
   *  overwrite what the desktop remembered). */
  dirty: boolean;
}

export type WorkspaceAction =
  /** `keep`: the user already changed this project's workspace before its
   *  memory arrived (a click before `/me` loaded) — their changes win and
   *  the remembered tabs join them instead of replacing them. */
  | { type: "restore"; project: string | null; record: WorkspaceRecord | null; narrow: boolean; keep?: boolean }
  /** A session page came on screen (another session picked, or back from
   *  Home / Settings). The newly shown chat must be visible: a phone's
   *  full-screen overlay and a desktop maximize both step aside. Not a user
   *  choice about the workspace, so nothing is written back. */
  | { type: "sessionShown"; narrow: boolean }
  /** `project`: open only while the tab list is that project's — an answer
   *  (a new terminal) that lands after the user moved to another project
   *  must neither open there nor take its focus. */
  | { type: "open"; tab: WorkspaceTab; project?: string | null }
  | { type: "toggle"; tab: WorkspaceTab }
  | { type: "activate"; id: string }
  | { type: "close"; id: string }
  | { type: "collapse" }
  | { type: "maximize"; on: boolean }
  /** Terminal tabs follow the identity's live terminals in this project:
   *  `ids` = their tab ids (creation order), `replaced` = old → new tab id of
   *  a restarted terminal (it keeps its slot — that move is remembered;
   *  terminals coming and going elsewhere are not written back). */
  | { type: "syncTerminals"; ids: readonly string[]; replaced: Readonly<Record<string, string>> };

export const EMPTY_WORKSPACE: WorkspaceState = {
  project: null,
  tabs: [],
  active: null,
  collapsed: false,
  maximized: false,
  focusSeq: 0,
  dirty: false,
};

/** The workspace has something to show and the user has not hidden it. */
export function workspaceOpen(state: WorkspaceState): boolean {
  return !state.collapsed && state.active !== null && state.tabs.some((tab) => tab.id === state.active);
}

/** The header button's pressed state: this tab is the one on screen. */
export function tabShown(state: WorkspaceState, id: string): boolean {
  return workspaceOpen(state) && state.active === id;
}

export function activeTab(state: WorkspaceState): WorkspaceTab | null {
  return state.tabs.find((tab) => tab.id === state.active) ?? null;
}

/** Escape inside a pane hides the workspace — except where the pane needs the
 *  key itself (a terminal hands Escape to the shell). */
export function escapeCollapses(kind: WorkspaceTabKind): boolean {
  return kind !== "terminal";
}

function open(state: WorkspaceState, tab: WorkspaceTab): WorkspaceState {
  const tabs = state.tabs.some((existing) => existing.id === tab.id) ? state.tabs : [...state.tabs, tab];
  return { ...state, tabs, active: tab.id, collapsed: false, focusSeq: state.focusSeq + 1, dirty: true };
}

export function workspaceReducer(state: WorkspaceState, action: WorkspaceAction): WorkspaceState {
  switch (action.type) {
    case "restore": {
      const record = action.record;
      // `project: null` = the page's project was not known yet when the user
      // opened something; it belongs to the project that just arrived.
      if (action.keep && state.dirty && (state.project === null || state.project === action.project)) {
        const tabs = [...state.tabs, ...(record?.tabs ?? []).filter((tab) => !state.tabs.some((own) => own.id === tab.id))];
        return { ...state, project: action.project, tabs, active: state.active ?? record?.active ?? tabs[0]?.id ?? null };
      }
      const tabs = record?.tabs ?? [];
      const active = tabs.some((tab) => tab.id === record?.active) ? (record?.active ?? null) : (tabs[0]?.id ?? null);
      return {
        project: action.project,
        tabs,
        active,
        // A phone never auto-opens the full-screen workspace over the chat:
        // the tabs come back, the user re-opens them.
        collapsed: (record?.collapsed ?? false) || action.narrow,
        maximized: false,
        focusSeq: state.focusSeq,
        dirty: false,
      };
    }
    case "open":
      return action.project !== undefined && action.project !== state.project ? state : open(state, action.tab);
    case "toggle":
      // The header buttons: the tab already on screen → hide the workspace
      // (state kept, focus stays on the button); anything else → show it.
      return tabShown(state, action.tab.id)
        ? { ...state, collapsed: true, maximized: false, dirty: true }
        : open(state, action.tab);
    case "activate":
      // A tab-bar pick: keyboard focus stays on the tab the user picked.
      if (!state.tabs.some((tab) => tab.id === action.id)) return state;
      return { ...state, active: action.id, collapsed: false, dirty: true };
    case "close": {
      const index = state.tabs.findIndex((tab) => tab.id === action.id);
      if (index < 0) return state;
      const tabs = state.tabs.filter((tab) => tab.id !== action.id);
      // Closing the active tab shows its right neighbour, else its left one.
      const active =
        state.active === action.id ? (tabs[index]?.id ?? tabs[index - 1]?.id ?? null) : state.active;
      return { ...state, tabs, active, maximized: active === null ? false : state.maximized, dirty: true };
    }
    case "collapse":
      return { ...state, collapsed: true, maximized: false, dirty: true };
    case "maximize":
      return workspaceOpen(state) || !action.on ? { ...state, maximized: action.on } : state;
    case "sessionShown": {
      const collapsed = state.collapsed || action.narrow;
      if (collapsed === state.collapsed && !state.maximized) return state;
      // A phone stepping its overlay aside must not overwrite what a wide
      // screen remembered (as a restore never does).
      return { ...state, collapsed, maximized: false, dirty: collapsed !== state.collapsed ? false : state.dirty };
    }
    case "syncTerminals":
      return syncTerminals(state, action.ids, action.replaced);
  }
}

function syncTerminals(
  state: WorkspaceState,
  ids: readonly string[],
  replaced: Readonly<Record<string, string>>,
): WorkspaceState {
  const live = new Set(ids);
  const swap = (id: string) => {
    const next = replaced[id];
    return next !== undefined && live.has(next) ? next : id;
  };
  const kept: WorkspaceTab[] = [];
  for (const tab of state.tabs) {
    const id = tab.kind === "terminal" ? swap(tab.id) : tab.id;
    if (tab.kind === "terminal" && !live.has(id)) continue;
    if (kept.some((seen) => seen.id === id)) continue;
    kept.push(id === tab.id ? tab : { id, kind: "terminal" });
  }
  for (const id of ids) {
    if (!kept.some((tab) => tab.id === id)) kept.push({ id, kind: "terminal" });
  }
  let active = state.active === null ? null : swap(state.active);
  if (active !== null && !kept.some((tab) => tab.id === active)) {
    // The active terminal ended elsewhere: show its nearest surviving
    // neighbour, right first (as closing a tab does).
    const index = state.tabs.findIndex((tab) => tab.id === state.active);
    const right = state.tabs.slice(index + 1).find((tab) => kept.some((k) => k.id === swap(tab.id)));
    const left = [...state.tabs.slice(0, Math.max(index, 0))].reverse().find((tab) => kept.some((k) => k.id === swap(tab.id)));
    active = right ? swap(right.id) : left ? swap(left.id) : (kept[0]?.id ?? null);
  }
  const same =
    active === state.active &&
    kept.length === state.tabs.length &&
    kept.every((tab, index) => tab.id === state.tabs[index]?.id);
  if (same) return state;
  // A restart moved a tab to a new id in place: remember that position
  // (an arrival or departure elsewhere is not the user's doing).
  const moved = state.tabs.some((tab) => tab.kind === "terminal" && swap(tab.id) !== tab.id);
  return { ...state, tabs: kept, active, maximized: active === null ? false : state.maximized, dirty: state.dirty || moved };
}

// ---- per identity × project memory ------------------------------------------

/** Tab kinds a record may bring back. A terminal tab only means something
 *  while its terminal lives: `syncTerminals` drops the ones the server no
 *  longer lists, so a record keeps only their order and the active tab. */
const PERSISTED_KINDS: ReadonlySet<WorkspaceTabKind> = new Set(["files", "context", "terminal"]);

type StorageLike = Pick<Storage, "getItem" | "setItem">;

/** Keyed by identity AND project: a tenant and the admin on the same browser,
 *  or two projects, never share open tabs. */
export function workspaceRecordKey(identity: string, project: string): string {
  return `ccteam.workspace.tabs:${encodeURIComponent(identity)}:${encodeURIComponent(project)}`;
}

export function readWorkspaceRecord(storage: StorageLike | null | undefined, key: string): WorkspaceRecord | null {
  if (!storage) return null;
  try {
    const raw: unknown = JSON.parse(storage.getItem(key) ?? "null");
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    const value = raw as { tabs?: unknown; active?: unknown; collapsed?: unknown };
    const tabs: WorkspaceTab[] = [];
    for (const entry of Array.isArray(value.tabs) ? value.tabs : []) {
      const tab = entry as { id?: unknown; kind?: unknown };
      if (
        typeof tab?.id === "string" &&
        typeof tab.kind === "string" &&
        PERSISTED_KINDS.has(tab.kind as WorkspaceTabKind) &&
        !tabs.some((seen) => seen.id === tab.id)
      ) {
        tabs.push({ id: tab.id, kind: tab.kind as WorkspaceTabKind });
      }
    }
    return {
      tabs,
      active: typeof value.active === "string" ? value.active : null,
      collapsed: value.collapsed === true,
    };
  } catch {
    return null;
  }
}

export function writeWorkspaceRecord(
  storage: StorageLike | null | undefined,
  key: string,
  record: WorkspaceRecord,
): void {
  if (!storage) return;
  try {
    storage.setItem(
      key,
      JSON.stringify({ tabs: record.tabs, active: record.active, collapsed: record.collapsed }),
    );
  } catch {
    // Private mode / quota — the workspace still works for this page.
  }
}

// ---- split width memory ------------------------------------------------------

/** `[main view | workspace]` split ratio, shared by every project. */
export const WORKSPACE_LAYOUT_KEY = "ccteam.workspace.layout";

/** A saved `{ panelId: percent }` map, or undefined when absent / malformed. */
export function readWorkspaceLayout(storage: StorageLike | null | undefined): Record<string, number> | undefined {
  if (!storage) return undefined;
  try {
    const saved: unknown = JSON.parse(storage.getItem(WORKSPACE_LAYOUT_KEY) ?? "null");
    if (
      saved &&
      typeof saved === "object" &&
      !Array.isArray(saved) &&
      Object.values(saved).every((n) => typeof n === "number" && Number.isFinite(n) && n >= 0 && n <= 100)
    )
      return saved as Record<string, number>;
  } catch {
    /* layout storage is optional */
  }
  return undefined;
}

export function writeWorkspaceLayout(storage: StorageLike | null | undefined, layout: Record<string, number>): void {
  if (!storage) return;
  try {
    storage.setItem(WORKSPACE_LAYOUT_KEY, JSON.stringify(layout));
  } catch {
    /* optional */
  }
}

/** The container width at which the workspace stops docking beside the main
 *  view and becomes a full-screen overlay (the shell's phone breakpoint). */
export const WORKSPACE_NARROW_PX = 820;
