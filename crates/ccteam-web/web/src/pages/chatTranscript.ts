// v0.8.7 W4 (DD.1) — per-session transcript model for the rewired
// ChatConsole. Pure + dependency-free (no React, no `window` at module
// load) so the per-sid keying invariant is unit-testable in node env and
// shared as the single source of truth.
//
// THE FIX this enables: the old ChatConsole stored EVERY session's turns in
// ONE flat localStorage key (`ccteam.chat.rows.v1`) over one global WS, so
// switching sessions interleaved streams. Here each gateway `s{n}` session
// owns its OWN transcript (a per-sid localStorage key), so switching the
// sid view NEVER mixes two sessions' rows.

import {
  isTurnBoundary,
  type SessionActivity,
  type SessionEvent,
  type SessionEventOption,
} from "../hooks/useSessionEvents";
import type { OutboundAttachmentRef, SessionHistoryEvent, TurnStatus } from "../lib/sessionsApi";

export type RowKind = "user" | "assistant" | "tool" | "system" | "approval" | "activity";

/** One rendered transcript row. `approval` rows carry the W2 ChoicePrompt
 *  options (`{label, id}`) so ChatConsole can render clickable
 *  [Approve][Deny] chips, plus the `token` the web resolve path POSTs back
 *  (R-H1); `resolved` flips once the user clicks (so the chips disable).
 *  `activity` rows carry the structured per-step payload (v0.8.19) for a
 *  compact mono activity line. */
export interface TranscriptRow {
  /** The render key (React key; also what an expanded fold, an open footer
   *  or the step inspector remember). A reseed may keep the key a message
   *  already had on screen, so it is not the row's identity. */
  id: string;
  /** History rows only: the persistent identity, its turn (`<turn_id>-u` /
   *  `<turn_id>-a`). Two turns never share it, whatever they say. */
  historyId?: string;
  kind: RowKind;
  content: string;
  /** Server-side timestamp (RFC 3339) — from the history event's `ts` or the
   *  live SSE frame's `ts` (WEB-TS-1). Rows of one turn legitimately share
   *  it; rows persisted before this field existed simply have none. */
  ts?: string;
  status?: TurnStatus;
  /** Project asset references only; rendering constructs a fixed same-origin
   * URL from `id` and never accepts a URL or byte payload from this state. */
  attachments?: OutboundAttachmentRef[];
  /** Approval-only: the options to render as buttons (`{label, id}`). */
  options?: SessionEventOption[];
  /** Approval-only: the pending-resolution token the resolve POST carries
   *  (R-H1). Absent ⇒ the row can't be resolved (no affordance). */
  token?: string;
  /** Approval-only: true once an option was clicked. */
  resolved?: boolean;
  /** Activity-only (single, legacy): the structured per-step payload. Only a
   *  bare/malformed activity frame (no fold) carries this now; folded runs use
   *  {@link fold}. */
  activity?: SessionActivity;
  /** Activity-only: the FOLDED run of activity steps (v0.8.21). Mirrors the IM
   *  ProgressFold — a turn's many tool/think steps collapse into ONE counter
   *  row. Present ⇒ render {@link TranscriptRow.content} as the fold line. */
  fold?: ActivityFold;
  /** Assistant-only, live: an answer that is neither a mid-turn line nor a
   *  turn's status-bearing end (a watchdog heads-up, a slash-command reply,
   *  a failure notice). Complete on its own, it is no
   *  turn's last reply, so a later status-only closing frame never footers it
   *  (#209). */
  standalone?: boolean;
}

export const ROWS_CAP = 400;

const ROWS_PREFIX = "ccteam.chat.rows.";
const ROWS_VERSION = `${ROWS_PREFIX}v4.`;

/** Per-sid localStorage key. Its version follows the stored row shape: rows
 *  cached in another shape are never read — the server's history reseeds
 *  the page — and {@link dropStaleTranscripts} frees their space. (This
 *  shape gives history rows their turn identity, `historyId`; rows cached
 *  without one cannot supply it.) */
export function rowsKeyFor(sid: string): string {
  return `${ROWS_VERSION}${sid}`;
}

/** Remove this app's transcript caches of any other version: they are never
 *  read again, and every session's transcript shares the origin's ~5 MB
 *  localStorage quota. One pass over the keys; never throws. */
export function dropStaleTranscripts(
  store: Pick<Storage, "length" | "key" | "removeItem"> | undefined = safeStorage(),
): void {
  if (!store) return;
  try {
    const stale: string[] = [];
    for (let i = 0; i < store.length; i++) {
      const key = store.key(i);
      if (key?.startsWith(ROWS_PREFIX) && !key.startsWith(ROWS_VERSION)) stale.push(key);
    }
    for (const key of stale) store.removeItem(key);
  } catch {
    // Storage disabled or locked: nothing to free.
  }
}

/** The first load of a page drops stale caches (once is enough: nothing
 *  writes the old keys any more). */
let staleDropped = false;

/** Stable-ish id for a new row (no crypto dependency — collisions are
 *  cosmetic, only used as a React key). */
export function nextRowId(prefix: string): string {
  return `${prefix}-${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

/** Append `row` to `rows`, capping the buffer at {@link ROWS_CAP} (oldest
 *  drop). Returns a NEW array. */
export function appendRow(rows: TranscriptRow[], row: TranscriptRow): TranscriptRow[] {
  const next = [...rows, row];
  return next.length > ROWS_CAP ? next.slice(next.length - ROWS_CAP) : next;
}

/** Map one SSE {@link SessionEvent} to a transcript row, or `null` when it
 *  carries nothing to render (an empty non-final progress edit). An event
 *  with non-empty `options` becomes an `approval` row (the W2 prompt); an
 *  `activity` event becomes a compact `activity` row (v0.8.19); otherwise an
 *  `answer` becomes an assistant bubble and a `progress` becomes a system
 *  note. */
export function eventToRow(ev: SessionEvent): TranscriptRow | null {
  // Capacity/lifecycle frames update shell state; they are not conversation
  // content and must never appear as an assistant bubble.
  if (ev.kind === "session_lifecycle" || ev.kind === "scheduled_changed") return null;
  if (ev.options && ev.options.length > 0) {
    return {
      id: ev.id ?? nextRowId("approval"),
      kind: "approval",
      content: ev.content || "needs approval",
      ts: ev.ts,
      options: ev.options,
      token: ev.token,
    };
  }
  // A bare/malformed activity frame (no structured payload to fold) renders
  // as a single compact mono row. Well-formed activity frames are folded by
  // {@link appendEvent} into ONE counter row, so they never reach here.
  if (ev.kind === "activity") {
    const summary = ev.activity?.summary || ev.content;
    if (!summary) return null;
    return {
      id: ev.id ?? nextRowId("activity"),
      kind: "activity",
      content: summary,
      ts: ev.ts,
      activity: ev.activity,
    };
  }
  if (ev.kind === "answer") {
    if (!ev.content && (!ev.attachments || ev.attachments.length === 0)) return null;
    return {
      id: ev.id ?? nextRowId("assistant"),
      kind: "assistant",
      content: ev.content,
      ts: ev.ts,
      status: ev.status,
      attachments: ev.attachments,
      ...(ev.interim !== true && !ev.status ? { standalone: true } : {}),
    };
  }
  // progress — only surface a sealed card with text (status churn is noise).
  // It reads the frame's own text: mid-turn an interim answer seals the card
  // as `↳ 3 tools · 1 files`, only the boundary's reads `✅ done · …` (#209).
  if (ev.done && ev.content) {
    return { id: ev.id ?? nextRowId("system"), kind: "system", content: ev.content, ts: ev.ts };
  }
  return null;
}

// ---- activity fold (v0.8.21) ----------------------------------------------
//
// THE FIX this enables: the gateway emits one activity frame per item
// lifecycle (start / update / complete) for EVERY step (see
// `ccteam-im/src/gateway.rs` "ACTIVITY (web-only)"), so a turn with 40 bash +
// 15 read + 16 edit calls produced ~140 rows — a wall of `Bash(…)` lines that
// also blew past {@link ROWS_CAP} and evicted real messages. We fold a run of
// consecutive activity steps into ONE compact counter row, mirroring the IM
// `ProgressFold` (ccteam-im/src/progress.rs) so the two surfaces can't drift:
// `⏳ working… · 🔧 bash ×40 · 📖 read ×15 · ✏️ edit ×16`.

/** A folded run of activity steps: each step counted ONCE (deduped by
 *  `item_id` — a tool's start+complete pair, or a reasoning item's repeated
 *  updates, must not double-count) and bucketed by category. */
export interface ActivityFold {
  /** `item_id`s already counted (dedup of the start/complete/update lifecycle). */
  seen: string[];
  /** Count buckets in first-seen order (stable render). */
  buckets: { emoji: string; label: string; count: number }[];
  /** Any reasoning step seen — drives the `💭 thinking…` head when no tool ran. */
  thinking: boolean;
  /** The run's steps in order (newest last, capped at {@link FOLD_STEPS_CAP}) —
   *  what the expanded row lists and the step inspector opens. Light on
   *  purpose: the full input / output / reasoning is fetched by `step_id` on
   *  demand, never stored in the per-sid localStorage buffer. Absent on a fold
   *  persisted before the list existed. */
  steps?: FoldStep[];
}

/** One step of a folded run, as the expanded activity row lists it. */
export interface FoldStep {
  item_id: string;
  /** Empty when the daemon sent none — the step then has no full record. */
  step_id: string;
  kind: string;
  name: string;
  /** One-line preview: the call, or the opening of the reasoning. */
  summary: string;
  /** Whether the step finished (its record is then fetchable). */
  done: boolean;
}

/** Most steps a fold keeps for the expanded list; older ones drop (the
 *  counters above still count them). Kept small: every fold row is persisted
 *  with the per-sid transcript. */
export const FOLD_STEPS_CAP = 100;

/** Longest step summary the list keeps — the rows buffer lives in a 5 MB
 *  localStorage quota shared by every session; the full text is a fetch away. */
const STEP_SUMMARY_MAX = 120;

interface ActivityCategory {
  emoji: string;
  label: string;
}

/** Mirror of the Rust `tool_category` (ccteam-im/src/progress.rs): a raw
 *  Claude/Codex tool name → a folded category. Match is case-sensitive (the
 *  adapter emits the canonical tool name); an unknown tool folds under the
 *  wrench keeping its own lowercased name, so nothing is silently dropped
 *  (e.g. `Agent` → `🔧 agent`). */
function toolCategory(name: string): ActivityCategory {
  switch (name) {
    case "Read":
    case "Grep":
    case "Glob":
    case "LS":
    case "NotebookRead":
      return { emoji: "📖", label: "read" };
    case "Bash":
    case "BashOutput":
    case "KillBash":
    case "KillShell":
      return { emoji: "🔧", label: "bash" };
    case "Edit":
    case "MultiEdit":
    case "Write":
    case "NotebookEdit":
      return { emoji: "✏️", label: "edit" };
    case "WebSearch":
    case "WebFetch":
      return { emoji: "🔎", label: "web" };
    case "Task":
      return { emoji: "🤖", label: "task" };
    case "TodoWrite":
      return { emoji: "📝", label: "todo" };
    default:
      return { emoji: "🔧", label: name.toLowerCase() || "tool" };
  }
}

/** The count bucket for one structured activity, keyed off its `kind` first
 *  (command/file/web fold to fixed categories), then the tool `name` for a
 *  generic `tool_call`. Returns `null` for `thinking` (it sets the head, not a
 *  bucket). Mirrors `ProgressFold::apply`. */
function activityCategory(a: SessionActivity): ActivityCategory | null {
  switch (a.kind) {
    case "thinking":
      return null;
    case "command_exec":
      return { emoji: "🔧", label: "bash" };
    case "file_change":
      return { emoji: "✏️", label: "edit" };
    case "web_search":
      return { emoji: "🔎", label: "web" };
    default: // tool_call / tool_result / anything else → key off the name
      return toolCategory(a.name);
  }
}

/** A fresh, empty fold. */
export function emptyFold(): ActivityFold {
  return { seen: [], buckets: [], thinking: false, steps: [] };
}

/** A step is finished once its item completes; a reasoning block is whole
 *  when it is reported (the daemon records it then). */
function stepDone(a: SessionActivity): boolean {
  return a.status === "completed" || a.kind === "thinking";
}

/** `steps` with `a` merged in: a known item updates in place (a completion
 *  marks it done and fills a step id it lacked), a new one appends. */
function foldStep(steps: readonly FoldStep[], a: SessionActivity): FoldStep[] {
  const at = a.item_id ? steps.findIndex((s) => s.item_id === a.item_id) : -1;
  if (at >= 0) {
    const prev = steps[at]!;
    const done = prev.done || stepDone(a);
    const step_id = prev.step_id || a.step_id;
    if (done === prev.done && step_id === prev.step_id) return steps as FoldStep[];
    const next = [...steps];
    next[at] = { ...prev, done, step_id };
    return next;
  }
  const next = [
    ...steps,
    {
      item_id: a.item_id,
      step_id: a.step_id,
      kind: a.kind,
      name: a.name,
      summary:
        a.summary.length > STEP_SUMMARY_MAX ? `${a.summary.slice(0, STEP_SUMMARY_MAX)}…` : a.summary,
      done: stepDone(a),
    },
  ];
  return next.length > FOLD_STEPS_CAP ? next.slice(next.length - FOLD_STEPS_CAP) : next;
}

/** Fold one structured activity into `prev`, returning a NEW fold (pure +
 *  immutable). De-dups by `item_id`; a `thinking` step only flags the head.
 *  Every step also lands in {@link ActivityFold.steps}. */
export function foldActivity(prev: ActivityFold, a: SessionActivity): ActivityFold {
  const prevSteps = prev.steps ?? [];
  const steps = foldStep(prevSteps, a);
  // Already counted (start↔complete pair, or a repeated reasoning update):
  // re-assert the thinking flag if needed, otherwise only the step list moves.
  if (a.item_id && prev.seen.includes(a.item_id)) {
    const thinking = prev.thinking || a.kind === "thinking";
    if (thinking === prev.thinking && steps === prevSteps) return prev;
    return { ...prev, thinking, steps };
  }
  const seen = a.item_id ? [...prev.seen, a.item_id] : prev.seen;
  const cat = activityCategory(a);
  if (!cat) return { ...prev, seen, thinking: true, steps };
  const buckets = prev.buckets.map((b) => ({ ...b }));
  const hit = buckets.find((b) => b.label === cat.label);
  if (hit) hit.count += 1;
  else buckets.push({ emoji: cat.emoji, label: cat.label, count: 1 });
  return { ...prev, seen, buckets, steps };
}

/** The icon the expanded list shows for a step — its fold category's. */
export function stepIcon(step: Pick<FoldStep, "kind" | "name">): string {
  if (step.kind === "thinking") return "💭";
  const cat = activityCategory({
    kind: step.kind,
    name: step.name,
    summary: "",
    status: "",
    item_id: "",
    step_id: "",
  });
  return cat?.emoji ?? "🔧";
}

/** Render a fold to its one-line summary, mirroring `ProgressFold::render`:
 *  `⏳ working… · 🔧 bash ×40 · 📖 read ×15`, or `💭 thinking…` when only
 *  reasoning has happened. */
export function renderFold(fold: ActivityFold): string {
  const head = fold.buckets.length === 0 && fold.thinking ? "💭 thinking…" : "⏳ working…";
  if (fold.buckets.length === 0) return head;
  const counts = fold.buckets.map((b) => `${b.emoji} ${b.label} ×${b.count}`).join(" · ");
  return `${head} · ${counts}`;
}

/** `sid`'s activity folded over its CURRENT turn (the team view's side
 *  panel): every step since that session's last turn end. An interim answer
 *  is the session speaking mid-turn (#209) — the turn goes on, so the count
 *  keeps growing across it; only an end ({@link isTurnBoundary}) starts a
 *  fresh fold. Pure — unit-testable. */
export function currentTurnFold(
  events: readonly {
    sid?: string;
    kind: string;
    activity?: SessionActivity;
    interim?: boolean;
    options?: readonly unknown[];
  }[],
  sid: string,
): ActivityFold {
  let fold = emptyFold();
  for (const ev of events) {
    if (ev.sid !== sid) continue;
    if (ev.kind === "activity" && ev.activity) fold = foldActivity(fold, ev.activity);
    else if (isTurnBoundary(ev)) fold = emptyFold();
  }
  return fold;
}

/** Index of the assistant row a status-only turn boundary footers (#209), or
 *  `-1`. A long turn's replies go out mid-turn with no status, and the turn
 *  closes with a frame (live) / row (history) that has the status but no
 *  text: its `turn N · ctx` footer belongs on the turn's LAST reply. Walks
 *  back over activity / progress / approval rows and standalone answers
 *  (no turn's reply); a user row (where the turn began) or an
 *  already-footered reply (a previous turn's end) stops the walk, so a
 *  footer never lands on another turn's bubble. */
function turnFooterIndex(rows: readonly TranscriptRow[]): number {
  for (let index = rows.length - 1; index >= 0; index -= 1) {
    const row = rows[index]!;
    if (row.kind === "user") return -1;
    if (row.kind !== "assistant" || row.standalone) continue;
    return row.status ? -1 : index;
  }
  return -1;
}

/** Reduce one SSE {@link SessionEvent} into the transcript, FOLDING a run of
 *  consecutive structured activity steps into a single counter row. Any other
 *  event (answer / approval / sealed progress card, or a bare activity frame
 *  with no payload) lands as its own row via {@link eventToRow} — which
 *  naturally "closes" the current fold, so the next activity starts a fresh
 *  one. An interim answer is therefore a normal bubble that also closes the
 *  fold; a status-only turn boundary draws no bubble and hands its status to
 *  the turn's last reply as the footer (#209). This is the single entry the
 *  live SSE loop uses. */
export function appendEvent(rows: TranscriptRow[], ev: SessionEvent): TranscriptRow[] {
  if (isTurnBoundary(ev) && ev.status && !ev.content && !ev.attachments?.length) {
    const at = turnFooterIndex(rows);
    if (at < 0) return rows;
    const next = [...rows];
    next[at] = { ...rows[at]!, status: ev.status };
    return next;
  }
  if (ev.kind === "activity" && ev.activity) {
    const last = rows[rows.length - 1];
    if (last && last.kind === "activity" && last.fold) {
      const fold = foldActivity(last.fold, ev.activity);
      // The fold row's time is the LATEST step's, so a long turn's one
      // activity line visibly advances instead of pinning the first step's
      // clock (GitHub #186 B).
      const merged: TranscriptRow = { ...last, fold, content: renderFold(fold), ts: ev.ts ?? last.ts };
      return [...rows.slice(0, -1), merged];
    }
    const fold = foldActivity(emptyFold(), ev.activity);
    return appendRow(rows, {
      id: ev.id ?? nextRowId("activity"),
      kind: "activity",
      content: renderFold(fold),
      ts: ev.ts,
      fold,
    });
  }
  const row = eventToRow(ev);
  return row ? appendRow(rows, row) : rows;
}

/** Apply an authoritative history page on top of what the live stream
 *  delivered WHILE that page was being fetched (GitHub #186 A).
 *
 *  `events` is the sid's whole SSE buffer and `barrier` how much of it was
 *  already buffered when the history request left. Everything before the
 *  barrier was mirrored to turns.jsonl before it was fanned out, hence is
 *  represented by `seeded` (or is transient activity) — with ONE exception:
 *  approval prompts never enter history, so an unresolved approval row that
 *  arrived on this stream is carried over from `current`. Frames after the
 *  barrier raced the server's read and are re-applied, minus the replies the
 *  page already mirrors ({@link mirroredLateReplies}), so a reply can neither
 *  vanish (`setRows(history)` over a just-folded answer — the "TG has it,
 *  web shows a bare completed turn" report) nor double. Pure —
 *  unit-testable. */
export function mergeHistory(
  current: TranscriptRow[],
  seeded: TranscriptRow[],
  events: SessionEvent[],
  barrier: number,
): TranscriptRow[] {
  let next = [...seeded];
  const delivered = new Set(
    events.slice(0, barrier).flatMap((ev) => (ev.id ? [ev.id] : [])),
  );
  for (const row of current) {
    if (
      row.kind === "approval" &&
      !row.resolved &&
      delivered.has(row.id) &&
      !next.some((r) => r.id === row.id)
    ) {
      next = appendRow(next, row);
    }
  }
  const mirrored = mirroredLateReplies(seeded, events, barrier);
  for (const ev of events.slice(barrier)) {
    if (mirrored.has(ev)) continue; // already mirrored into this page
    if (ev.id && next.some((r) => r.id === ev.id)) continue;
    next = appendEvent(next, ev);
  }
  return keepOnScreenIdentity(current, next);
}

/** A reseed rebuilds the transcript from history, whose rows carry their turn
 *  as identity (`historyId`), while rows already on screen may have come from
 *  the live stream (frame ids) or the composer (local ids). Re-keying them
 *  made React unmount and remount the whole transcript on every reconnect:
 *  the user's text selection vanished mid-copy, the scroll position jumped
 *  and every bubble replayed its fade-in. So a seeded row keeps the render
 *  key of the row on screen that is the same message.
 *
 *  A shown row that already carries a history identity is that turn's row
 *  and no other: it is found by identity only — turns can say the same
 *  thing, and a history window that slid must not hand one turn's key to
 *  its neighbour. Text decides only for shown rows without one yet: same
 *  kind, same text (a live reply may carry the IM decoration {@link mirrors}
 *  accepts) and, for a reply, the same attachments; each at most once, in
 *  order. No key goes to two rows. */
function keepOnScreenIdentity(current: readonly TranscriptRow[], next: TranscriptRow[]): TranscriptRow[] {
  const byTurn = new Map<string, TranscriptRow>();
  for (const shown of current) if (shown.historyId) byTurn.set(shown.historyId, shown);
  const loose = current.filter((shown) => !shown.historyId && (shown.kind === "user" || shown.kind === "assistant"));
  // Keys spoken for: each seeded turn's own, and those of the rows kept as
  // they are (live frames re-applied after the page, approvals).
  const taken = new Set(next.map((row) => row.historyId ?? row.id));
  let from = 0;
  const shownKey = (turn: string, row: TranscriptRow): string | null => {
    const own = byTurn.get(turn);
    if (own) return own.id === turn || !taken.has(own.id) ? own.id : null;
    for (let i = from; i < loose.length; i++) {
      const shown = loose[i]!;
      if (taken.has(shown.id) || !sameMessage(shown, row)) continue;
      from = i + 1;
      return shown.id;
    }
    return null;
  };
  return next.map((row) => {
    if (!row.historyId) return row;
    const key = shownKey(row.historyId, row);
    if (key === null || key === row.id) return row;
    taken.add(key);
    return { ...row, id: key };
  });
}

/** Whether a row on screen without a history identity is the message a
 *  seeded row re-derives. */
function sameMessage(shown: TranscriptRow, row: TranscriptRow): boolean {
  if (shown.kind !== row.kind) return false;
  if (row.kind === "user") return shown.content === row.content;
  const a = shown.attachments ?? [];
  const b = row.attachments ?? [];
  return (
    (shown.content === row.content || mirrors(row.content, shown.content)) &&
    a.length === b.length &&
    a.every((attachment, i) => attachment.id === b[i]!.id)
  );
}

/** A text reply a history page can hold (approval prompts never enter it). */
function isMirrorableReply(ev: SessionEvent): boolean {
  return ev.kind === "answer" && !(ev.options && ev.options.length > 0) && !!ev.content;
}

/** Whether a live reply is the one a history row mirrors. The IM leg may
 *  decorate what the page stores raw: a leading `[sid project vendor role] `
 *  context tag and a trailing `\n\n<status line>`. */
function mirrors(stored: string, live: string): boolean {
  if (live === stored) return true;
  const body = live.replace(/^\[[^\]\n]*\] /, "");
  return body === stored || body.startsWith(`${stored}\n\n`);
}

/** Match `texts` in order into `replies`, skipping replies that match
 *  nothing, each text taking the EARLIEST reply left; `null` when some text
 *  finds none. */
function matchInOrder(texts: readonly string[], replies: readonly SessionEvent[]): SessionEvent[] | null {
  const matched: SessionEvent[] = [];
  let at = 0;
  for (const text of texts) {
    while (at < replies.length && !mirrors(text, replies[at]!.content)) at += 1;
    if (at === replies.length) return null;
    matched.push(replies[at]!);
    at += 1;
  }
  return matched;
}

/** The late replies (`events[barrier..]`) that `seeded` already holds.
 *
 *  The page's replies end with the late ones the gateway mirrored before the
 *  server read turns.jsonl — the FIRST mirrored late replies, in order. Late
 *  replies the page never stores (a ⏱️ heads-up, a slash-command reply) can
 *  sit anywhere among them, so the page's tail is matched as an in-order
 *  SUBSEQUENCE of the late replies, never as a contiguous run (#209).
 *
 *  How long that tail is, content alone cannot always say — a session may
 *  say the same line twice. The frames that arrived BEFORE the request
 *  anchor it: the page holds each of those, so the newest one the page holds
 *  sits right before the tail. Where the anchor still leaves a choice, the
 *  shorter tail wins: a doubled line beats a lost one. With nothing to
 *  anchor on (a fresh mount), the longest matching tail is taken. */
function mirroredLateReplies(
  seeded: readonly TranscriptRow[],
  events: readonly SessionEvent[],
  barrier: number,
): Set<SessionEvent> {
  const page = seeded.filter((row) => row.kind === "assistant" && row.content).map((row) => row.content);
  const late = events.slice(barrier).filter(isMirrorableReply);
  let longest = Math.min(page.length, late.length);
  while (longest > 0 && !matchInOrder(page.slice(page.length - longest), late)) longest -= 1;
  let tail = longest;
  const anchor = events
    .slice(0, barrier)
    .filter(isMirrorableReply)
    .reverse()
    .find((ev) => page.some((text) => mirrors(text, ev.content)));
  if (anchor) {
    // The anchor sits right before the tail; failing that (rows the stream
    // never delivered in between), somewhere before it.
    let adjacent = -1;
    for (let length = 0; length <= longest && adjacent < 0; length += 1) {
      const before = page[page.length - length - 1];
      if (before !== undefined && mirrors(before, anchor.content)) adjacent = length;
    }
    const lastSeen = page.findLastIndex((text) => mirrors(text, anchor.content));
    tail = adjacent >= 0 ? adjacent : Math.min(longest, page.length - 1 - lastSeen);
  }
  return new Set(matchInOrder(page.slice(page.length - tail), late) ?? []);
}

/** Seed a transcript from mirrored history (`GET /sessions/{sid}`). Each
 *  turn yields a user row (when it had a prompt) then an assistant row
 *  (when it had a reply). A reply without a status is one the session gave
 *  mid-turn — a normal bubble; a closing row with a status but no reply
 *  (#209) draws nothing and footers the turn's last reply instead. When the
 *  NEXT (newer) page opened with such a closing row, pass its status as
 *  `closedBy` ({@link leadingClosingStatus}) so this page's last reply gets
 *  it. Used to populate a reopened per-session page before the live SSE
 *  takes over, and for each "load earlier" page. */
export function historyToRows(
  events: SessionHistoryEvent[],
  closedBy?: TurnStatus,
): TranscriptRow[] {
  const rows: TranscriptRow[] = [];
  const footer = (status: TurnStatus) => {
    const at = turnFooterIndex(rows);
    if (at >= 0) rows[at] = { ...rows[at]!, status };
  };
  for (const ev of events) {
    if (ev.user) {
      const id = `${ev.turn_id}-u`;
      rows.push({ id, historyId: id, kind: "user", content: ev.user, ts: ev.ts });
    }
    if (ev.assistant || (ev.attachments && ev.attachments.length > 0)) {
      const id = `${ev.turn_id}-a`;
      rows.push({
        id,
        historyId: id,
        kind: "assistant",
        content: ev.assistant,
        ts: ev.ts,
        status: ev.status,
        attachments: ev.attachments,
      });
    } else if (ev.status) {
      footer(ev.status);
    }
  }
  if (closedBy) footer(closedBy);
  return rows;
}

/** The status of a closing row that OPENS a history page, before any row of
 *  its own to footer: it closes the turn whose last reply is on the earlier
 *  page, which {@link historyToRows} is handed as `closedBy`. */
export function leadingClosingStatus(events: SessionHistoryEvent[]): TurnStatus | undefined {
  for (const ev of events) {
    if (ev.user || ev.assistant || (ev.attachments && ev.attachments.length > 0)) return undefined;
    if (ev.status) return ev.status;
  }
  return undefined;
}

/** The last `count` mirrored turns that have something to show — a closing
 *  row (#209) carries only a status, and would be a blank line. */
export function recentHistoryTurns(
  events: SessionHistoryEvent[],
  count: number,
): SessionHistoryEvent[] {
  return events.filter((ev) => ev.user || ev.assistant).slice(-count);
}

/** Load a sid's persisted transcript from localStorage. Returns `[]` on
 *  miss / parse error / storage disabled. The first load of a page also
 *  drops stale transcript caches ({@link dropStaleTranscripts}). The `store`
 *  arg is injectable so tests don't need a DOM `localStorage`. */
export function loadRows(
  sid: string,
  store: (Pick<Storage, "getItem"> & Partial<Pick<Storage, "length" | "key" | "removeItem">>) | undefined = safeStorage(),
): TranscriptRow[] {
  if (!store) return [];
  if (!staleDropped && store.key && store.removeItem) {
    staleDropped = true;
    dropStaleTranscripts(store as Pick<Storage, "length" | "key" | "removeItem">);
  }
  try {
    const parsed = JSON.parse(store.getItem(rowsKeyFor(sid)) ?? "[]");
    return Array.isArray(parsed) ? (parsed as TranscriptRow[]) : [];
  } catch {
    return [];
  }
}

/** Persist a sid's transcript (capped). No-op on storage failure. */
export function saveRows(
  sid: string,
  rows: TranscriptRow[],
  store: Pick<Storage, "setItem"> | undefined = safeStorage(),
): void {
  if (!store) return;
  try {
    store.setItem(rowsKeyFor(sid), JSON.stringify(rows.slice(-ROWS_CAP)));
  } catch {
    // storage full / disabled — the in-memory transcript still works.
  }
}

/** Best-effort handle to `window.localStorage`, or `undefined` in a non-DOM
 *  (node / SSR) context. Keeps this module importable without a `window`. */
function safeStorage(): Storage | undefined {
  try {
    return typeof localStorage !== "undefined" ? localStorage : undefined;
  } catch {
    return undefined;
  }
}
