// v0.8.24 Track A — the Conversation view (prototype `#view-conv`), keyed by
// sid from the shell (`<SessionView key={sid} …/>` — a fresh instance mounts
// on every switch, so all per-sid state resets atomically; the v0.8.9
// structural guarantee is unchanged).
//
// Chrome: status/title/model + a shared right-panel toolbar; session details
// live in Context. The chat stream uses user right-aligned soft
// bubble 14/14/4/14, agent left with NO fill + full Markdown rendering,
// streaming cursor while a turn is in flight) + the same composer as Home
// (sans ctx-bar).
//
// Data spine unchanged (红线 §1.6-7): localStorage seed → getHistory mirror →
// live SSE fold; drafts persist per-sid; IME composition guard; Stop
// interrupts the running turn (session kept); HITL approvals resolve through
// the gateway pending machinery (never a fake turn).

import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Group, Panel, Separator, type Layout } from "react-resizable-panels";
import {
  ArrowDown,
  Clock,
  Check,
  Copy,
  FolderTree,
  PanelRightClose,
  PanelRightOpen,
  Pencil,
  X,
} from "lucide-react";
import { ChatComposer } from "../components/ChatComposer";
import { CswapAccountPicker } from "../components/CswapAccountPicker";
import { toastBus } from "../lib/toastBus";
import { ContextPanel } from "../components/ContextPanel";
import { createFilePreviewResolver, type FileTarget } from "../lib/filesApi";
import "../components/fileWorkspace.css";
import { InlineRename } from "../components/InlineRename";
import { copyText } from "../lib/clipboard";
import type { TurnAttachment } from "../lib/attachmentsApi";
import { Markdown } from "../components/Markdown";
import { StepInspector } from "../components/StepInspector";
import {
  foldSessionLiveness,
  isTurnBoundary,
  turnInFlight,
  useSessionEvents,
  type TurnMark,
} from "../hooks/useSessionEvents";
import { makeT, type Lang } from "../lib/i18n";
import {
  defaultDraft,
  normalizeDraft,
  vendorSpec,
  type ComposerDraft,
} from "../lib/vendors";
import {
  getHistory,
  getDaemonTimezone,
  getSessionStatus,
  listScheduled,
  createScheduled,
  cancelScheduled,
  interruptSession as apiInterruptSession,
  projectUploadUrl,
  resolveApproval as apiResolveApproval,
  submitTurn,
  switchSessionClaudeAccount,
  type CswapAccount,
  type OutboundAttachmentRef,
  type SessionView as SessionSummary,
  type ScheduledItem,
  type TurnStatus,
  accountName,
} from "../lib/sessionsApi";
import {
  appendEvent,
  appendRow,
  historyToRows,
  leadingClosingStatus,
  loadRows,
  mergeHistory,
  nextRowId,
  saveRows,
  stepIcon,
  type TranscriptRow,
} from "./chatTranscript";
import { contextPct, formatElapsed, formatTurnStatus } from "../lib/statusLine";
import {
  isNarrowViewport,
  readContextPanelOpen,
  writeContextPanelOpen,
} from "../lib/contextBreakdown";

const FileWorkspace = lazy(() => import("../components/FileWorkspace"));
type RightPanel = "files" | "context";
const FILES_PANEL_OPEN_KEY = "ccteam.files.open";

function formatAttachmentSize(size: number): string {
  if (size < 1024) return `${size} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`;
  return `${(size / (1024 * 1024)).toFixed(1)} MB`;
}

/** A row's server-side timestamp (WEB-TS-1, `row.ts` — RFC 3339) rendered as
 *  local `HH:MM` for today, `MM-DD HH:MM` within the current year, and
 *  `YYYY-MM-DD HH:MM` for older rows; the full date-time rides the tooltip.
 *  Sits on its own line under the bubble, so it never squeezes the bubble on
 *  narrow viewports. Absent/unparseable `ts` (old daemons, rows persisted
 *  before this field) renders nothing. */
function rowTimeParts(
  ts: string,
  now: Date,
): { date: boolean; year: boolean } | null {
  const when = new Date(ts);
  if (Number.isNaN(when.getTime())) return null;
  return {
    date: when.toDateString() !== now.toDateString(),
    year: when.getFullYear() !== now.getFullYear(),
  };
}

/** Live "still working" line under the streaming cursor (GitHub #186
 *  B): elapsed time since the turn was sent, ticking every second, plus the
 *  clock time of the last frame this session emitted — so a turn whose only
 *  visible activity is one long tool call still reads as alive, not stuck. */
export function BusyHeartbeat({
  since,
  lastEventTs,
  lang,
}: {
  since: number | null;
  lastEventTs?: string;
  lang: Lang;
}) {
  const t = makeT(lang);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, []);
  const last = lastEventTs ? new Date(lastEventTs) : null;
  const lastText =
    last && !Number.isNaN(last.getTime())
      ? last.toLocaleTimeString(lang === "en" ? "en-US" : "zh-CN", {
          hour12: false,
        })
      : null;
  const parts: string[] = [];
  if (since !== null)
    parts.push(`${t("busyElapsed")} ${formatElapsed(now - since)}`);
  if (lastText) parts.push(`${t("busyLastEvent")} ${lastText}`);
  if (parts.length === 0) return null;
  return (
    <span className="turn-status" data-testid="busy-heartbeat">
      {parts.join(" · ")}
    </span>
  );
}

export function RowTime({ ts, lang }: { ts?: string; lang: Lang }) {
  if (!ts) return null;
  const when = new Date(ts);
  const parts = rowTimeParts(ts, new Date());
  if (!parts) return null;
  const locale = lang === "en" ? "en-US" : "zh-CN";
  const text = when.toLocaleString(locale, {
    ...(parts.date
      ? parts.year
        ? {
            year: "numeric" as const,
            month: "2-digit" as const,
            day: "2-digit" as const,
          }
        : { month: "2-digit" as const, day: "2-digit" as const }
      : {}),
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
  return (
    <time
      className="msg-time"
      dateTime={ts}
      title={when.toLocaleString(locale)}
    >
      {text}
    </time>
  );
}

export function ReplyCopyButton({ content, lang }: { content: string; lang: Lang }) {
  const t = makeT(lang);
  const [result, setResult] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => {
    if (result !== "copied") return;
    const timer = window.setTimeout(() => setResult("idle"), 2000);
    return () => window.clearTimeout(timer);
  }, [result]);
  if (!content) return null;
  const label = result === "copied" ? t("replyCopied") : t("replyCopyMarkdown");
  return <>
    <button type="button" className="icon-btn sm reply-copy" data-testid="reply-copy" title={label} aria-label={label}
      onClick={() => { void copyText(content).then((ok) => setResult(ok ? "copied" : "failed")); }}>
      {result === "copied" ? <Check /> : <Copy />}
    </button>
    <span className="reply-copy-feedback" role="status">{result === "copied" ? t("replyCopied") : result === "failed" ? t("copyFailed") : ""}</span>
  </>;
}

function OutboundAttachments({
  project,
  attachments,
}: {
  project?: string;
  attachments?: OutboundAttachmentRef[];
}) {
  if (!project || !attachments || attachments.length === 0) return null;
  return (
    <div className="outbound-attachments" data-testid="outbound-attachments">
      {attachments.map((attachment) => {
        const url = projectUploadUrl(project, attachment.id);
        return attachment.kind === "image" ? (
          <a
            key={attachment.id}
            className="outbound-attachment image"
            href={url}
            aria-label={attachment.name}
          >
            <img loading="lazy" src={url} alt={attachment.name} />
            <span>{attachment.name}</span>
          </a>
        ) : (
          <a
            key={attachment.id}
            className="outbound-attachment file"
            href={url}
            download={attachment.name}
          >
            <span>📎 {attachment.name}</span>
            <small>{formatAttachmentSize(attachment.size)}</small>
          </a>
        );
      })}
    </div>
  );
}

export default function SessionView({
  sid,
  session,
  lang = "zh",
  onRename,
}: {
  sid: string;
  session: SessionSummary | null;
  lang?: Lang;
  /** Rename this session's title (the shell owns the request + toast, so the
   *  rail and this header stay in lockstep). Omitted ⇒ the title is plain
   *  text, no edit affordance. */
  onRename?: (sid: string, title: string) => void | Promise<void>;
}) {
  const t = makeT(lang);
  const previewProject = session?.project;
  const resolveFilePreview = useMemo(
    () => previewProject ? createFilePreviewResolver(previewProject) : undefined,
    [previewProject],
  );
  // Inline title edit in the header. `pendingTitle` is the optimistic value
  // shown only WHILE the shell's rename is in flight — without it the header
  // visibly snaps back to the old title for a beat after Enter. It is cleared
  // the moment the request settles (the shell refreshes the session list
  // before resolving), so a server-side truncation — or a failure — always
  // wins over what the user typed.
  const [editingTitle, setEditingTitle] = useState(false);
  const [pendingTitle, setPendingTitle] = useState<string | null>(null);
  // The turn this page sent, as a watermark into the SSE buffer (see
  // `turnInFlight`); `null` = no turn of ours is running.
  const [turnMark, setTurnMark] = useState<TurnMark | null>(null);
  const [busySince, setBusySince] = useState<number | null>(null);
  const [historyError, setHistoryError] = useState<string | null>(null);
  const [rows, setRows] = useState<TranscriptRow[]>(() => loadRows(sid));
  // Step view: which folded activity rows are expanded into their step list,
  // and which step the inspector shows (looked up live in `rows`, so a running
  // step flips to done — and its record loads — while the panel is open).
  // Per-sid by construction: the shell remounts this view on a sid change.
  const [expandedFolds, setExpandedFolds] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const [inspected, setInspected] = useState<{
    rowId: string;
    itemId: string;
  } | null>(null);
  const inspectedStep = useMemo(() => {
    if (!inspected) return null;
    const row = rows.find((r) => r.id === inspected.rowId);
    return (
      row?.fold?.steps?.find((st) => st.item_id === inspected.itemId) ?? null
    );
  }, [inspected, rows]);
  const closeInspector = useCallback(() => setInspected(null), []);
  const toggleFold = useCallback((rowId: string) => {
    setExpandedFolds((prev) => {
      const next = new Set(prev);
      if (next.has(rowId)) next.delete(rowId);
      else next.add(rowId);
      return next;
    });
  }, []);
  // Reply footers a touch reader has tapped open (#246). Touch devices hide
  // the `HH:MM · vendor · sid · model · turn · ctx` line until the reply is
  // tapped; hover devices fade it in on hover/focus (index.css). Per-sid like
  // `expandedFolds`.
  const [openFooters, setOpenFooters] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const toggleFooter = useCallback((rowId: string) => {
    setOpenFooters((prev) => {
      const next = new Set(prev);
      if (next.has(rowId)) next.delete(rowId);
      else next.add(rowId);
      return next;
    });
  }, []);
  const [statusModel, setStatusModel] = useState<string | null>(null);
  const [statusEffort, setStatusEffort] = useState<string | null>(null);
  const [ctxPct, setCtxPct] = useState<number | null>(null);
  /** The turn boundary (`latestTurnEndId`) the last landed status read was
   *  taken at; `null` until one lands. */
  const [statusReadAt, setStatusReadAt] = useState<{ at: string | undefined } | null>(null);
  const [contextRefreshEpoch, setContextRefreshEpoch] = useState(0);

  // ---- context panel (the right sidebar) ------------------------------------
  // Docked/closed is a per-browser LAYOUT preference: it survives this
  // component's per-sid remount by living in localStorage. A phone viewport
  // never auto-restores it (the panel is a chat-covering overlay there — the
  // user re-opens it). `ctxOpenedByUser` tells the panel whether to take
  // focus: yes after a click, no when the docked state was merely restored.
  const [activePanel, setActivePanel] = useState<RightPanel | null>(() =>
    !isNarrowViewport(typeof window === "undefined" ? undefined : window)
      ? (() => {
          try {
            if (
              typeof localStorage !== "undefined" &&
              localStorage.getItem(FILES_PANEL_OPEN_KEY) === "1"
            )
              return "files";
          } catch {
            /* layout storage is optional */
          }
          return readContextPanelOpen(
            typeof localStorage === "undefined" ? null : localStorage,
          )
            ? "context"
            : null;
        })()
      : null,
  );
  const ctxOpen = activePanel === "context";
  const [filesVisited, setFilesVisited] = useState(activePanel === "files");
  const [workspaceLayout] = useState<Layout | undefined>(() => {
    try {
      const saved: unknown = JSON.parse(
        localStorage.getItem("ccteam.workspace.layout") ?? "null",
      );
      if (
        saved &&
        typeof saved === "object" &&
        !Array.isArray(saved) &&
        Object.values(saved).every(
          (n) =>
            typeof n === "number" && Number.isFinite(n) && n >= 0 && n <= 100,
        )
      )
        return saved as Layout;
    } catch {
      /* layout storage is optional */
    }
    return undefined;
  });
  const [fileTarget, setFileTarget] = useState<FileTarget | null>(null);
  const [ctxOpenedByUser, setCtxOpenedByUser] = useState(false);
  const ctxToggleRef = useRef<HTMLButtonElement>(null);
  const filesToggleRef = useRef<HTMLButtonElement>(null);
  const setRightPanel = useCallback(
    (next: RightPanel | null, byUser: boolean) => {
      if (next === "files") setFilesVisited(true);
      setActivePanel(next);
      setCtxOpenedByUser(byUser);
      writeContextPanelOpen(
        typeof localStorage === "undefined" ? null : localStorage,
        next === "context",
      );
      try {
        localStorage.setItem(
          FILES_PANEL_OPEN_KEY,
          next === "files" ? "1" : "0",
        );
      } catch {
        /* optional */
      }
    },
    [],
  );
  const setContextOpen = useCallback(
    (next: boolean, byUser: boolean) => {
      setRightPanel(next ? "context" : null, byUser);
    },
    [setRightPanel],
  );
  const openFile = useCallback(
    (target: FileTarget) => {
      setFileTarget(target);
      setRightPanel("files", true);
    },
    [setRightPanel],
  );
  const closeFiles = useCallback(() => {
    setRightPanel(null, false);
    filesToggleRef.current?.focus();
  }, [setRightPanel]);
  const toggleContext = useCallback(
    () => setContextOpen(!ctxOpen, true),
    [ctxOpen, setContextOpen],
  );
  // Closing from inside the panel (Esc / ×) hands focus back to the toggle.
  const closeContext = useCallback(() => {
    setContextOpen(false, false);
    ctxToggleRef.current?.focus();
  }, [setContextOpen]);

  const { events, lastError, gatewayUnavailable, connectionEpoch, turnState } =
    useSessionEvents(sid);

  // A turn ending is the moment the window changes, so the panel re-fetches
  // on the newest boundary frame's id (identity, not a count: the ring drops
  // its oldest frames once full, so a count could stand still).
  const latestTurnEndId = [...events]
    .reverse()
    .find((event) => isTurnBoundary(event))?.id;
  const latestContextChangeId = [...events].reverse().find((event) =>
    isTurnBoundary(event) || event.kind === "session_lifecycle" || !!event.options?.length,
  )?.id;

  // The SSE buffer survives reconnects. Keep both the fold cursor and a live
  // view of its current length so an authoritative history reseed can install
  // a precise barrier: everything already buffered is represented by history;
  // only frames arriving after the reseed append from then on.
  const foldedRef = useRef(0);
  const eventsRef = useRef(events);
  const historyRequestRef = useRef(0);
  const [historyPage, setHistoryPage] = useState({
    hasMore: false,
    nextBefore: null as string | null,
    loadingEarlier: false,
    // The oldest loaded page opened with a closing row (#209): its status
    // footers the last reply of the next earlier page.
    closedBy: undefined as TurnStatus | undefined,
  });
  useEffect(() => {
    eventsRef.current = events;
  }, [events]);

  // ---- authoritative seed: mirrored history -------------------------------
  // ONE seed path for the mount, every reconnect and the retry button. The
  // page is applied through `mergeHistory` on top of whatever the live
  // stream delivered while the fetch was in flight (`barrier` = frames
  // already buffered when the request left), so a reply that lands between
  // the server's turns.jsonl read and our render is re-applied instead of
  // being wiped by a plain `setRows(history)` — the GitHub #186
  // "TG has the answer, web shows a bare completed turn" race — and an
  // outstanding approval prompt survives a reseed. A failed fetch is SHOWN
  // (`history-error` banner + retry), never silently left as stale rows.
  const seedHistory = useCallback(
    (replaceEmpty: boolean) => {
      const request = ++historyRequestRef.current;
      const barrier = eventsRef.current.length;
      getHistory(sid)
        .then((h) => {
          if (request !== historyRequestRef.current) return;
          const seeded = historyToRows(h.events);
          const events = eventsRef.current;
          if (seeded.length > 0 || replaceEmpty) {
            setRows((current) =>
              mergeHistory(current, seeded, events, barrier),
            );
            foldedRef.current = events.length;
          }
          // Newest turn status in the page — a status-only closing row counts
          // even when it had no reply of its own to footer (#209).
          const latest = [...h.events]
            .reverse()
            .find((ev) => ev.status)?.status;
          if (latest) {
            setStatusModel(latest.model ?? null);
            setCtxPct(contextPct(latest.context));
          }
          setHistoryPage({
            hasMore: h.has_more === true,
            nextBefore: h.next_before ?? null,
            loadingEarlier: false,
            closedBy: leadingClosingStatus(h.events),
          });
          setHistoryError(null);
        })
        .catch((error) => {
          if (request !== historyRequestRef.current) return;
          setHistoryError(
            error instanceof Error ? error.message : String(error),
          );
        });
    },
    [sid],
  );

  // Mount: the localStorage rows stay when the server has no history yet.
  useEffect(() => {
    seedHistory(false);
  }, [seedHistory]);

  // The first successful open races the mount seed above, so epoch 1 needs no
  // second fetch. Every later open follows a real disconnect: the server's
  // turns.jsonl mirror is authoritative even when the SSE replay ring no
  // longer contains every missed answer.
  useEffect(() => {
    if (connectionEpoch <= 1) return;
    seedHistory(true);
  }, [seedHistory, connectionEpoch]);

  const loadEarlier = useCallback(() => {
    if (
      !historyPage.hasMore ||
      !historyPage.nextBefore ||
      historyPage.loadingEarlier
    )
      return;
    const before = historyPage.nextBefore;
    const request = historyRequestRef.current;
    setHistoryPage((current) => ({ ...current, loadingEarlier: true }));
    getHistory(sid, { before })
      .then((history) => {
        if (request !== historyRequestRef.current) return;
        const earlier = historyToRows(history.events, historyPage.closedBy);
        if (earlier.length > 0) setRows((current) => [...earlier, ...current]);
        setHistoryPage({
          hasMore: history.has_more === true,
          nextBefore: history.next_before ?? null,
          loadingEarlier: false,
          closedBy: leadingClosingStatus(history.events),
        });
      })
      .catch(() => {
        if (request !== historyRequestRef.current) return;
        setHistoryPage((current) => ({ ...current, loadingEarlier: false }));
      });
  }, [sid, historyPage]);

  // ---- live SSE → append into this sid's transcript ------------------------
  useEffect(() => {
    if (events.length <= foldedRef.current) return;
    const fresh = events.slice(foldedRef.current);
    foldedRef.current = events.length;
    setRows((current) => {
      let next = current;
      for (const ev of fresh) {
        next = appendEvent(next, ev);
      }
      return next;
    });
  }, [events]);

  // ---- persist this sid's transcript ---------------------------------------
  useEffect(() => {
    saveRows(sid, rows);
  }, [sid, rows]);

  // ---- working state of the turn we sent (#209) ------------------------------
  // Ends on the first answer that ends the exchange (`isTurnBoundary`): any
  // answer the server does not mark interim, with or without a status. An
  // interim line (the session talking mid-turn; Stop + the cursor must stay),
  // an approval prompt, or a sealed progress card (`done` closes one card,
  // not the turn) does not end it.
  const localBusy = turnInFlight(events, turnMark);
  if (turnMark !== null && !localBusy) {
    // Retire the finished turn's watermark (render-phase adjust) so its
    // boundary aging out of the ring can never resurrect it.
    setTurnMark(null);
  }
  // ---- a turn started anywhere (#247) --------------------------------------
  // The daemon says on the stream whether a turn is in flight (`turn_state`),
  // so a turn IM / CLI / another device started shows the cursor, heartbeat
  // and Stop here too. It ends on the same boundary a send from this page
  // waits for (ordered by the daemon's replay seq), or on an idle frame.
  const remoteBusy = turnState?.busy === true;
  const busy = localBusy || remoteBusy;
  // The heartbeat's clock: our own send's when we sent it, else the daemon's.
  const shownBusySince = localBusy
    ? busySince
    : turnState?.busy
      ? turnState.receivedAt - (turnState.elapsedSeconds ?? 0) * 1000
      : null;

  // ---- per-session status (model + effort + ctx%) --------------------------
  // Read at mount and again at every exchange boundary — a turn's final
  // answer or a directive's receipt (`/model …`, picked or typed), either of
  // which may have changed what the session runs on. The DSH plugin's
  // statusline re-reads on the same beat. A failed read is decoration: the
  // last one stands.
  const lastEventTs =
    events.length > 0 ? events[events.length - 1]?.ts : undefined;
  useEffect(() => {
    let cancelled = false;
    getSessionStatus(sid)
      .then((s) => {
        if (cancelled) return;
        setStatusModel(s.model);
        setStatusEffort(s.effort ?? null);
        setCtxPct(s.context ? s.context.pct : null);
        setStatusReadAt({ at: latestTurnEndId });
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [sid, latestTurnEndId]);

  const latestTurnStatus = [...rows]
    .reverse()
    .find((row) => row.kind === "assistant" && row.status)?.status;
  const latestEventStatus = [...events]
    .reverse()
    .find((event) => event.kind === "answer" && event.status)?.status;
  // A read taken at the newest boundary is the freshest word on the model —
  // it sees a live `/model` switch, which no turn status carries. Until it
  // lands, the newest status-bearing frame / history row speaks.
  const statusReadIsCurrent = statusReadAt !== null && statusReadAt.at === latestTurnEndId;
  const displayStatusModel =
    (statusReadIsCurrent ? statusModel : null) ??
    latestEventStatus?.model ??
    latestTurnStatus?.model ??
    statusModel ??
    session?.model;
  const displayCtxPct = latestEventStatus
    ? contextPct(latestEventStatus.context)
    : latestTurnStatus
      ? contextPct(latestTurnStatus.context)
      : ctxPct;

  const pushRow = useCallback((row: Omit<TranscriptRow, "id">) => {
    setRows((current) =>
      appendRow(current, { ...row, id: nextRowId(row.kind) }),
    );
  }, []);

  // ---- delayed user-message queue ------------------------------------------
  const [scheduled, setScheduled] = useState<ScheduledItem[]>([]);
  const [daemonTimezone, setDaemonTimezone] = useState("local");
  const scheduledRevision = events.reduce(
    (count, event) => count + (event.kind === "scheduled_changed" ? 1 : 0),
    0,
  );
  const reloadScheduled = useCallback(() => {
    listScheduled(sid)
      .then(setScheduled)
      .catch(() => {
        /* best-effort: retain the last authoritative queue */
      });
  }, [sid]);
  useEffect(() => {
    reloadScheduled();
  }, [reloadScheduled, scheduledRevision]);
  useEffect(() => {
    getDaemonTimezone()
      .then(setDaemonTimezone)
      .catch(() => setDaemonTimezone("local"));
  }, []);

  const scheduleText = useCallback(
    // Resolves the composer's draft (#237): it is kept unless the row landed.
    (content: string, when: string) =>
      createScheduled(sid, content, when)
        .then(() => {
          reloadScheduled();
          return true;
        })
        .catch((error) => {
          pushRow({
            kind: "system",
            content: `${t("scheduleFailed")}: ${error instanceof Error ? error.message : "unknown"}`,
          });
          return false;
        }),
    [sid, reloadScheduled, pushRow, t],
  );

  const removeScheduled = useCallback(
    (id: string) => {
      cancelScheduled(sid, id)
        .then(() => reloadScheduled())
        .catch((error) => {
          pushRow({
            kind: "system",
            content: `${t("scheduleCancelFailed")}: ${error instanceof Error ? error.message : "unknown"}`,
          });
        });
    },
    [sid, reloadScheduled, pushRow, t],
  );

  // ---- send a turn ----------------------------------------------------------
  const submitText = useCallback(
    (content: string, attachments: TurnAttachment[] = []) => {
      // Optimistic transcript row: show the text plus a compact attachment
      // note (the server-side turn text carries the full attachment lines).
      const names = attachments
        .map((a) =>
          a.kind === "skill" ? `skill:${a.name}` : (a.name ?? a.path ?? ""),
        )
        .filter(Boolean);
      const shown =
        names.length > 0 ? `${content}\n📎 ${names.join(", ")}` : content;
      pushRow({ kind: "user", content: shown });
      // The frames this tree RENDERED, not `eventsRef` — that ref catches up
      // in an effect, and a send landing between a commit and its effects
      // would anchor behind a boundary already on screen (ending busy at once).
      setTurnMark({ after: events[events.length - 1] ?? null });
      setBusySince(Date.now());
      // Resolves the composer's draft (#237): a failed send leaves the text
      // in the composer to retry instead of only in the optimistic row.
      return submitTurn(sid, content, attachments).then(
        () => true,
        (e) => {
          setTurnMark(null);
          setBusySince(null);
          const detail = e instanceof Error ? e.message : "unknown";
          pushRow({
            kind: "system",
            content: detail.startsWith("发送失败")
              ? detail
              : `发送失败: ${detail}`,
          });
          return false;
        },
      );
    },
    [sid, pushRow, events],
  );

  // A composer model/effort pick: the `/model` directive goes out as an
  // ordinary send, so it shows as the user's line, the adapter's receipt
  // answers it, and the boundary re-reads the status the label prints.
  const switchModel = useCallback(
    (directive: string) => {
      void submitText(directive);
    },
    [submitText],
  );
  // Not offered until the session record has loaded (the vendor, hence the
  // menu's rows, would be a guess), on the frozen terminal protocol (its
  // `/model` drives claude's own dialog inside the pane — maintenance-only,
  // never extended), or for DSH (its adapter refuses `/model`).
  const modelSwitchable =
    !!session &&
    (session.protocol ?? "stream-json") !== "terminal" &&
    session.vendor !== "dsh";

  // ---- resolve a HITL approval prompt (gateway pending machinery) ----------
  const resolveApproval = useCallback(
    (row: TranscriptRow, optionIndex: number) => {
      const option = row.options?.[optionIndex];
      if (!row.token || !option?.id) {
        pushRow({
          kind: "system",
          content:
            "无法批准: 该提示缺少 token/选项 id(请在 IM 批准,或重开会话)",
        });
        return;
      }
      setRows((current) =>
        current.map((r) => (r.id === row.id ? { ...r, resolved: true } : r)),
      );
      pushRow({ kind: "user", content: `→ ${option.label}` });
      apiResolveApproval(sid, row.token, option.id).then(() => {
        setContextRefreshEpoch((epoch) => epoch + 1);
      }).catch((e) => {
        setRows((current) =>
          current.map((r) => (r.id === row.id ? { ...r, resolved: false } : r)),
        );
        pushRow({
          kind: "system",
          content: `批准提交失败: ${e instanceof Error ? e.message : "unknown"}`,
        });
      });
    },
    [sid, pushRow],
  );

  // ---- interrupt the running turn (session kept) ----------------------------
  const interruptActive = useCallback(() => {
    apiInterruptSession(sid)
      .then(() => {
        pushRow({ kind: "system", content: "已中断当前 turn(会话保留)" });
      })
      .catch((e) => {
        pushRow({
          kind: "system",
          content: `中断失败: ${e instanceof Error ? e.message : "unknown"}`,
        });
      });
  }, [sid, pushRow]);

  // Auto-scroll only when already near the bottom; 「回到最新」 appears when
  // the reader scrolled up (a streaming reply never yanks them down).
  const scrollRef = useRef<HTMLDivElement>(null);
  const atBottomRef = useRef(true);
  const [showJump, setShowJump] = useState(false);
  const onTranscriptScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 120;
    atBottomRef.current = atBottom;
    setShowJump(!atBottom);
  }, []);
  const jumpToBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    atBottomRef.current = true;
    setShowJump(false);
  }, []);
  useLayoutEffect(() => {
    if (atBottomRef.current && scrollRef.current) {
      scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
    }
  }, [rows]);

  // conv-head status dot: busy amber › SESSION RESIDENCY. The base is the
  // rail's REST `session.residency`; this sid's live `session_lifecycle`
  // frames fold on top, so a release greys the dot immediately, without
  // waiting for the rail's next REST reconcile. The SSE CONNECTION state is a
  // different fact and no longer drives this dot (an open stream on a dead
  // session is what made it "always green").
  //
  // It reads `residency`, not `status`: `status` carries the ACTIVITY word
  // (`working|idle|stale|stuck`) the list endpoint resolves, so the old
  // `status === "live"` test could never be true and the dot was permanently
  // grey until a lifecycle frame happened to arrive.
  const sessionLive = foldSessionLiveness(
    session?.residency === "resident",
    events,
  );
  const headDot = busy ? "dot busy" : sessionLive ? "dot on" : "dot off";
  // A broken stream (retries exhausted / no gateway) stays visible as its own
  // red connection dot next to the status dot.
  const connLost = gatewayUnavailable || lastError !== null;

  // #236 — the session's Claude account. A switch answers with the new
  // binding at once; the rail refresh (lifecycle frame) catches up after.
  const [accountSwitch, setAccountSwitch] = useState<
    { sid: string; was: CswapAccount | null | undefined; now: CswapAccount | null } | null
  >(null);
  const serverAccount = session?.claude_account;
  const boundAccount = accountSwitch?.sid === sid && accountSwitch.was === serverAccount
    ? accountSwitch.now
    : (serverAccount ?? null);
  const accountCapable = session?.vendor === "claude"
    && (session?.protocol ?? "stream-json") === "stream-json"
    && (session?.host ?? "local") === "local";
  const switchAccount = async (id: string) => {
    const result = await switchSessionClaudeAccount(sid, id || null);
    setAccountSwitch({ sid, was: serverAccount, now: result.claude_account });
    if (result.changed) {
      const name = result.claude_account ? accountName(result.claude_account) : t("accountDefaultLogin");
      toastBus.handler?.info(`${t("accountSwitched")} ${name}${result.released ? ` · ${t("accountNextMessage")}` : ""}`);
    }
  };

  const serverTitle = session?.title || session?.role || sid;
  const title = pendingTitle ?? serverTitle;
  const vendor = session?.vendor ?? "claude";

  // The conversation composer is LOCKED to this session: vendor, protocol and
  // approval mode are spawn-time (picking toasts), while a model / effort pick
  // sends the `/model <id> [effort]` directive through the ordinary send path
  // — the verb IM's buttons and the DSH plugin use. What the live
  // session REPORTS rides the display props (`modelLabel` / `effortLabel`)
  // rather than the draft, because the draft is menu state — normalizeDraft
  // holds it to rows the menu offers, while the pill must print the session's
  // own tokens verbatim (unreported ⇒ 默认 / `default`, never a made-up 中).
  const lockedDraft: ComposerDraft = useMemo(
    () =>
      normalizeDraft({
        ...defaultDraft(),
        vendor: vendorSpec(vendor).id,
        model: displayStatusModel ?? "",
        hitl: session?.permission_mode === "hitl",
        effort: statusEffort ?? "",
      }),
    [vendor, displayStatusModel, statusEffort, session?.permission_mode],
  );

  return (
    <section className="view active" data-testid="conversation-view">
      <div className="conv-head">
        <span className={headDot} data-testid="conv-dot" />
        {connLost ? (
          <span
            className="dot err"
            data-testid="conn-dot"
            title={t("connLost")}
          />
        ) : null}
        {editingTitle && onRename ? (
          <InlineRename
            className="title rename-input"
            initial={title}
            ariaLabel={`${t("renameTip")} ${sid}`}
            onSubmit={(next) => {
              setEditingTitle(false);
              setPendingTitle(next);
              void Promise.resolve(onRename(sid, next)).finally(() =>
                setPendingTitle(null),
              );
            }}
            onCancel={() => setEditingTitle(false)}
          />
        ) : (
          <span
            className="title"
            data-testid="conv-title"
            title={
              onRename ? `${t("renameTip")} · ${t("renameHint")}` : undefined
            }
            onDoubleClick={() => {
              if (onRename) setEditingTitle(true);
            }}
          >
            {title}
          </span>
        )}
        {onRename && !editingTitle ? (
          <button
            type="button"
            className="icon-btn sm rename-title"
            data-testid="conv-rename"
            title={t("renameTip")}
            aria-label={`${t("renameTip")} ${sid}`}
            onClick={() => setEditingTitle(true)}
          >
            <Pencil />
          </button>
        ) : null}
        {session?.role ? <span className="chip session-role" data-testid="session-role" title={session.role}>{session.role}</span> : null}
        {boundAccount ? <span className="chip" data-testid="session-claude-account"
          title={boundAccount.active
            ? (lang === "en" ? "Default login; may follow cswap auto" : "默认登录，可能跟随 cswap auto 切换")
            : boundAccount.label}>
          {boundAccount.active ? (lang === "en" ? "Default login" : "默认登录") : accountName(boundAccount)}
        </span> : null}
        <span className="session-model" data-testid="session-model" title={displayStatusModel ?? vendor}>
          {displayStatusModel ?? vendor}
        </span>
        <div
          className="right-panel-tools"
          role="toolbar"
          aria-label={t("rightPanelTools")}
        >
          <button
            ref={filesToggleRef}
            type="button"
            className={`icon-btn sm panel-toggle${activePanel === "files" ? " on" : ""}`}
            data-testid="files-toggle"
            title={t("filesTitle")}
            aria-label={t("filesTitle")}
            aria-pressed={activePanel === "files"}
            disabled={!session?.project}
            onClick={() =>
              setRightPanel(activePanel === "files" ? null : "files", true)
            }
          >
            <FolderTree />
            <span>{t("filesTitle")}</span>
          </button>
          <button
            ref={ctxToggleRef}
            type="button"
            className={`icon-btn sm ctx-toggle${ctxOpen ? " on" : ""}`}
            data-testid="ctx-toggle"
            title={ctxOpen ? t("ctxClosePanel") : t("ctxOpen")}
            aria-label={ctxOpen ? t("ctxClosePanel") : t("ctxOpen")}
            aria-pressed={ctxOpen}
            onClick={toggleContext}
          >
            {ctxOpen ? <PanelRightClose /> : <PanelRightOpen />}
            <span>{t("ctxPanelTitle")}</span>
            {displayCtxPct != null ? <span className="panel-context-pct">{Math.round(displayCtxPct)}%</span> : null}
          </button>
        </div>
      </div>

      {/* [chat column | context panel] — the panel is a docked right
          sidebar beside the chat (an overlay drawer ≤820px, see index.css),
          mounted only while open so mount = fetch. */}
      <Group
        orientation="horizontal"
        className={`conv-body${activePanel ? "" : " workspace-closed"}`}
        id="session-workspace"
        defaultLayout={workspaceLayout}
        onLayoutChanged={(layout) => {
          // Match the drawer's container query, including tablets whose left
          // sidebar leaves less room than the viewport width suggests.
          const width = document.getElementById("session-workspace")?.clientWidth;
          if (!activePanel || width == null || width <= 820) return;
          try {
            localStorage.setItem(
              "ccteam.workspace.layout",
              JSON.stringify(layout),
            );
          } catch {
            /* optional */
          }
        }}
      >
        <Panel id="session-chat" className="conv-main" minSize="280px">
            <>
              <div
                style={{
                  position: "relative",
                  flex: 1,
                  minHeight: 0,
                  display: "flex",
                }}
              >
                <div
                  ref={scrollRef}
                  onScroll={onTranscriptScroll}
                  className="chat-scroll"
                  data-testid="chat-scroll"
                >
                  <div className="chat-inner">
                    {historyError ? (
                      <div
                        className="msg system"
                        data-testid="history-error"
                        role="alert"
                      >
                        <div className="bubble">
                          {t("historyLoadFailed")}: {historyError}{" "}
                          <button
                            type="button"
                            className="btn ghost mini"
                            data-testid="history-retry"
                            onClick={() => seedHistory(false)}
                          >
                            {t("retry")}
                          </button>
                        </div>
                      </div>
                    ) : null}
                    {historyPage.hasMore ? (
                      <button
                        type="button"
                        className="btn ghost mini self-center"
                        data-testid="load-earlier"
                        disabled={historyPage.loadingEarlier}
                        onClick={loadEarlier}
                      >
                        {historyPage.loadingEarlier
                          ? lang === "en"
                            ? "Loading…"
                            : "加载中…"
                          : lang === "en"
                            ? "Load earlier"
                            : "加载更早消息"}
                      </button>
                    ) : null}
                    {rows.map((row) => {
                      if (row.kind === "approval") {
                        return (
                          <div key={row.id} className="msg approval fade-in">
                            <span className="who">{t("approve")}</span>
                            <div className="bubble">
                              {row.content}
                              <div
                                style={{
                                  display: "flex",
                                  gap: 8,
                                  flexWrap: "wrap",
                                  marginTop: 10,
                                }}
                              >
                                {(row.options ?? []).map((opt, i) => (
                                  <button
                                    key={`${row.id}-${i}`}
                                    type="button"
                                    className="btn primary mini"
                                    disabled={row.resolved}
                                    style={
                                      row.resolved
                                        ? { opacity: 0.45 }
                                        : undefined
                                    }
                                    onClick={() => resolveApproval(row, i)}
                                  >
                                    {opt.label}
                                  </button>
                                ))}
                              </div>
                              {row.resolved ? (
                                <div
                                  style={{
                                    marginTop: 6,
                                    fontSize: 11,
                                    color: "var(--text-faint)",
                                  }}
                                >
                                  已回应
                                </div>
                              ) : null}
                            </div>
                            <RowTime ts={row.ts} lang={lang} />
                          </div>
                        );
                      }
                      if (row.kind === "system") {
                        return (
                          <div key={row.id} className="msg system fade-in">
                            <div className="bubble">{row.content}</div>
                            <RowTime ts={row.ts} lang={lang} />
                          </div>
                        );
                      }
                      if (row.kind === "activity") {
                        const steps = row.fold?.steps ?? [];
                        if (steps.length === 0) {
                          return (
                            <div key={row.id} className="msg activity">
                              <div className="bubble">{row.content}</div>
                              <RowTime ts={row.ts} lang={lang} />
                            </div>
                          );
                        }
                        const open = expandedFolds.has(row.id);
                        return (
                          <div key={row.id} className="msg activity">
                            <button
                              type="button"
                              className="bubble fold-toggle"
                              data-testid="fold-toggle"
                              aria-expanded={open}
                              title={open ? t("stepsHide") : t("stepsShow")}
                              onClick={() => toggleFold(row.id)}
                            >
                              <span className="fold-caret" aria-hidden>
                                {open ? "▾" : "▸"}
                              </span>
                              {row.content}
                            </button>
                            {open ? (
                              <ol
                                className="fold-steps"
                                data-testid="fold-steps"
                              >
                                {steps.map((step) => {
                                  const selected =
                                    inspected?.rowId === row.id &&
                                    inspected.itemId === step.item_id;
                                  return (
                                    <li key={step.item_id || step.step_id}>
                                      <button
                                        type="button"
                                        className={`fold-step${step.kind === "thinking" ? " thinking" : ""}${selected ? " selected" : ""}`}
                                        data-testid="fold-step"
                                        onClick={() =>
                                          setInspected({
                                            rowId: row.id,
                                            itemId: step.item_id,
                                          })
                                        }
                                      >
                                        <span aria-hidden>
                                          {stepIcon(step)}
                                        </span>
                                        <span className="fold-step-summary">
                                          {step.summary}
                                        </span>
                                        <span
                                          className="fold-step-state"
                                          aria-hidden
                                        >
                                          {step.done ? "✓" : "…"}
                                        </span>
                                      </button>
                                    </li>
                                  );
                                })}
                              </ol>
                            ) : null}
                            <RowTime ts={row.ts} lang={lang} />
                          </div>
                        );
                      }
                      if (row.kind === "user") {
                        return (
                          <div key={row.id} className="msg user fade-in">
                            <span className="who">you</span>
                            <div className="bubble">{row.content}</div>
                            <RowTime ts={row.ts} lang={lang} />
                          </div>
                        );
                      }
                      if (row.kind === "tool") {
                        return (
                          <div key={row.id} className="msg tool fade-in">
                            <div className="bubble">{row.content}</div>
                            <RowTime ts={row.ts} lang={lang} />
                          </div>
                        );
                      }
                      // assistant — full Markdown document (红线: never plain text).
                      return (
                        <div
                          key={row.id}
                          className={`msg agent fade-in${openFooters.has(row.id) ? " footer-open" : ""}`}
                          data-testid="agent-reply"
                          onClick={(event) => {
                            // A tap on the reply body toggles its footer; a tap
                            // on a link / button / file chip keeps its own job,
                            // and finishing a text selection is not a tap.
                            const target = event.target as Element | null;
                            if (target?.closest("a, button, input, textarea, select, summary, [role=button]")) return;
                            if (window.getSelection()?.toString()) return;
                            toggleFooter(row.id);
                          }}
                        >
                          <div className="bubble md">
                            {row.content ? (
                              <Markdown
                                content={row.content}
                                onFileOpen={openFile}
                                resolveFilePreview={resolveFilePreview}
                              />
                            ) : null}
                            <OutboundAttachments
                              project={session?.project}
                              attachments={row.attachments}
                            />
                          </div>
                          {(() => {
                            // ONE footer line, no bubble header:
                            // `HH:MM · claude · s12 · <model> · turn N · ctx N%` —
                            // identity + model + metrics once, in the order the IM
                            // status line uses (`render_status_line`), so the two
                            // surfaces read the same. The ledger lives on the
                            // session pages.
                            const footer = formatTurnStatus(row.status);
                            const model =
                              row.status?.model || displayStatusModel;
                            const tail = [vendor, sid, model, footer?.text]
                              .filter((part): part is string => !!part)
                              .join(" · ");
                            return (
                              <div className={`reply-footer${footer?.warn ? " warn" : ""}`} data-testid="reply-footer">
                                <span className={`turn-status${footer?.warn ? " warn" : ""}`} title={tail}>
                                <RowTime ts={row.ts} lang={lang} />
                                {row.ts ? ` · ${tail}` : tail}
                                </span>
                                <ReplyCopyButton content={row.content} lang={lang} />
                              </div>
                            );
                          })()}
                        </div>
                      );
                    })}
                    {busy ? (
                      <div
                        className="msg agent"
                        aria-label="生成中"
                        data-testid="streaming-cursor"
                      >
                        <div className="bubble">
                          <span className="cursor" />
                          <BusyHeartbeat
                            since={shownBusySince}
                            lastEventTs={lastEventTs}
                            lang={lang}
                          />
                        </div>
                      </div>
                    ) : null}
                  </div>
                </div>
                {showJump ? (
                  <button
                    type="button"
                    className="jump-latest"
                    onClick={jumpToBottom}
                  >
                    <ArrowDown /> 回到最新
                  </button>
                ) : null}
                {inspectedStep ? (
                  <StepInspector
                    sid={sid}
                    step={inspectedStep}
                    lang={lang}
                    onClose={closeInspector}
                  />
                ) : null}
              </div>

              <div className="conv-composer-wrap">
                <div className="composer-group">
                  {scheduled.length > 0 ? (
                    <div
                      className="scheduled-queue"
                      data-testid="scheduled-queue"
                    >
                      <div className="scheduled-head">
                        <Clock />
                        <span>{t("scheduleQueue")}</span>
                      </div>
                      {scheduled.map((item) => (
                        <div
                          key={item.id}
                          className={`scheduled-row ${item.status}`}
                        >
                          <time
                            dateTime={item.send_at}
                            title={`${t("scheduleLocalTime")}: ${item.send_at}`}
                          >
                            {new Date(item.send_at).toLocaleString(
                              lang === "en" ? "en-US" : "zh-CN",
                              {
                                month: "2-digit",
                                day: "2-digit",
                                hour: "2-digit",
                                minute: "2-digit",
                              },
                            )}
                          </time>
                          <span className="scheduled-preview" title={item.text}>
                            {item.text.replace(/\s+/g, " ").trim().slice(0, 80)}
                          </span>
                          {item.status === "failed" ? (
                            <span
                              className="scheduled-error"
                              title={item.fail_reason ?? ""}
                            >
                              {t("scheduleFailed")}
                            </span>
                          ) : null}
                          <button
                            type="button"
                            aria-label={`${t("scheduleCancel")} ${item.id}`}
                            title={`${t("scheduleCancel")} ${item.id}`}
                            onClick={() => removeScheduled(item.id)}
                          >
                            <X />
                          </button>
                        </div>
                      ))}
                    </div>
                  ) : null}
                  <ChatComposer
                    draftKey={sid}
                    lang={lang}
                    placeholderKey="convPh"
                    busy={busy}
                    onStop={interruptActive}
                    onSend={submitText}
                    draft={lockedDraft}
                    onDraftChange={() => {}}
                    locked
                    onModelSwitch={modelSwitchable ? switchModel : undefined}
                    modelLabel={displayStatusModel ?? ""}
                    effortLabel={statusEffort ?? ""}
                    uploadSlug={session?.project}
                    accountSlot={accountCapable ? (
                      <CswapAccountPicker
                        key={sid}
                        value={boundAccount && !boundAccount.active ? boundAccount.id : ""}
                        onChange={switchAccount}
                        lang={lang}
                        session={{ sid, bound: boundAccount }}
                      />
                    ) : undefined}
                    onSchedule={scheduleText}
                    scheduleTimezone={daemonTimezone}
                  />
                </div>
              </div>
            </>
        </Panel>
        {activePanel || filesVisited ? (
          <>
            <Separator className="workspace-separator outer-separator" />
            <Panel
              id="session-right-workspace"
              className="right-workspace-panel"
              minSize="320px"
              defaultSize={activePanel === "files" ? "55%" : "360px"}
            >
              {ctxOpen ? (
                <ContextPanel
                  sid={sid}
                  model={displayStatusModel}
                  lang={lang}
                  onClose={closeContext}
                  refreshKey={`${latestContextChangeId ?? ""}:${busy}:${session?.waiting_approval ?? false}:${contextRefreshEpoch}`}
                  focusOnMount={ctxOpenedByUser}
                />
              ) : null}
              {filesVisited && session?.project ? (
                <div className="files-mount" hidden={activePanel !== "files"}>
                  <Suspense
                    fallback={
                      <div className="files-empty">{t("filesLoading")}</div>
                    }
                  >
                    <FileWorkspace
                      key={session.project}
                      project={session.project}
                      lang={lang}
                      onClose={closeFiles}
                      target={fileTarget}
                      refreshKey={latestTurnEndId}
                      focusOnMount={ctxOpenedByUser}
                      visible={activePanel === "files"}
                    />
                  </Suspense>
                </div>
              ) : null}
            </Panel>
          </>
        ) : null}
      </Group>
    </section>
  );
}
