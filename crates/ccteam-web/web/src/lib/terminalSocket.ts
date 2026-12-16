// One `ccteam-term.v1` WebSocket (#251): binary frames carry raw bytes both
// ways, text frames carry JSON control frames.
//
// Why not `@wterm/core`'s `WebSocketTransport`: it cannot offer a subprotocol
// (the server refuses the handshake without `ccteam-term.v1`), it encodes
// every string into a binary frame (a JSON control frame would reach the
// shell as typed input), and its auto-reconnect replays the same URL, so the
// `?since=` offset could never advance. This wrapper keeps that transport's
// outbound contract instead — the same byte / message caps and water marks,
// and a `RangeError` thrown before any part of an over-limit message is
// accepted — so the page can say "input not accepted" rather than drop or
// retry keystrokes. A `takeover` shares those bounds. A size has one slot in
// the queue instead — a newer one replaces it — so a slow link never piles
// sizes up and a size is never refused.
// Reconnecting (with `since`) is the terminal store's job: one socket here is
// one connection attempt.

export const TERMINAL_SUBPROTOCOL = "ccteam-term.v1";

export type TerminalCloseReason =
  | "user_closed"
  | "grace_expired"
  | "disabled"
  | "auth_revoked"
  | "daemon_shutdown"
  | "project_removed";

export type ServerFrame =
  | { type: "hello"; offset: number }
  | { type: "size"; cols: number; rows: number }
  | { type: "control"; you: boolean; held: boolean }
  | { type: "reset"; truncated: boolean; offset: number }
  | { type: "exit"; code: number | null; signal: string | null }
  | { type: "closed"; reason: TerminalCloseReason };

export type ClientFrame = { type: "resize"; cols: number; rows: number } | { type: "takeover" };

const CLOSE_REASONS: ReadonlySet<string> = new Set([
  "user_closed",
  "grace_expired",
  "disabled",
  "auth_revoked",
  "daemon_shutdown",
  "project_removed",
]);

const isCount = (value: unknown): value is number => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;

/** A server text frame, or `null` for anything this page does not know. */
export function parseServerFrame(text: string): ServerFrame | null {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    return null;
  }
  if (!raw || typeof raw !== "object") return null;
  const f = raw as Record<string, unknown>;
  switch (f.type) {
    case "hello":
      return isCount(f.offset) ? { type: "hello", offset: f.offset } : null;
    case "size":
      return isCount(f.cols) && isCount(f.rows) && f.cols > 0 && f.rows > 0
        ? { type: "size", cols: f.cols, rows: f.rows }
        : null;
    case "control":
      return { type: "control", you: f.you === true, held: f.held === true };
    case "reset":
      return isCount(f.offset) ? { type: "reset", truncated: f.truncated === true, offset: f.offset } : null;
    case "exit":
      return {
        type: "exit",
        code: typeof f.code === "number" ? f.code : null,
        signal: typeof f.signal === "string" ? f.signal : null,
      };
    case "closed":
      return typeof f.reason === "string" && CLOSE_REASONS.has(f.reason)
        ? { type: "closed", reason: f.reason as TerminalCloseReason }
        : null;
    default:
      return null;
  }
}

/** Outbound bounds — the `WebSocketTransport` defaults. */
export const SEND_LIMITS = {
  /** Queued here + `WebSocket.bufferedAmount`. */
  maxBufferedBytes: 1024 * 1024,
  maxBufferedMessages: 1024,
  /** Stop feeding the socket at this many buffered bytes… */
  highWaterMark: 64 * 1024,
  /** …and resume at or below this. */
  lowWaterMark: 16 * 1024,
} as const;

/** UTF-8 length, counted before encoding so a rejected paste allocates
 *  nothing; stops counting once past `limit`. */
export function utf8Length(text: string, limit = Number.POSITIVE_INFINITY): number {
  let bytes = 0;
  for (let i = 0; i < text.length && bytes <= limit; i++) {
    const code = text.charCodeAt(i);
    if (code < 0x80) bytes++;
    else if (code < 0x800) bytes += 2;
    else if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
      const next = text.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        bytes += 4;
        i++;
      } else bytes += 3;
    } else bytes += 3;
  }
  return bytes;
}

/** The slice of the DOM `WebSocket` this wrapper uses (a fake in tests). */
export interface WebSocketLike {
  binaryType: string;
  readonly readyState: number;
  readonly bufferedAmount: number;
  onopen: ((event: unknown) => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: ((event: unknown) => void) | null;
  onerror: ((event: unknown) => void) | null;
  send(data: string | Uint8Array): void;
  close(code?: number, reason?: string): void;
}

export type WebSocketFactory = (url: string, protocols: string[]) => WebSocketLike;

export interface TerminalSocketHandlers {
  onOpen(): void;
  onFrame(frame: ServerFrame): void;
  onOutput(bytes: Uint8Array): void;
  /** Fired exactly once, whether or not the socket ever opened.
   *  `unsentInput`: typed input was accepted but never reached the socket
   *  (it closed first) — the caller says so instead of losing it silently. */
  onClose(info: { unsentInput: boolean }): void;
}

export interface TerminalSocket {
  /** Raw input. Throws `RangeError` when the outbound bounds would be
   *  exceeded, `Error` when the socket is closed — nothing is enqueued. */
  sendInput(data: string | Uint8Array): void;
  /** A JSON control frame, kept in order with input; ignored once closed.
   *  A `resize` is never refused: it takes the queue's one size slot, or
   *  replaces the size waiting there (in its place) — only the newest
   *  matters, and a refused one would never be sent (the view reports a
   *  size only when it changes). Other frames throw `RangeError` like input
   *  when over the bounds. */
  sendControl(frame: ClientFrame): void;
  close(): void;
  readonly bufferedAmount: number;
}

const OPEN = 1;
const CONNECTING = 0;

interface Queued {
  data: string | Uint8Array;
  bytes: number;
  kind: "input" | "resize" | "control";
}

export function openTerminalSocket(
  url: string,
  handlers: TerminalSocketHandlers,
  options: {
    factory?: WebSocketFactory;
    limits?: Partial<typeof SEND_LIMITS>;
    setTimer?: (fn: () => void, ms: number) => unknown;
    clearTimer?: (handle: unknown) => void;
  } = {},
): TerminalSocket {
  const limits = { ...SEND_LIMITS, ...options.limits };
  const factory: WebSocketFactory =
    options.factory ?? ((target, protocols) => new WebSocket(target, protocols) as unknown as WebSocketLike);
  const setTimer = options.setTimer ?? ((fn, ms) => setTimeout(fn, ms));
  const clearTimer = options.clearTimer ?? ((handle) => clearTimeout(handle as ReturnType<typeof setTimeout>));

  const ws = factory(url, [TERMINAL_SUBPROTOCOL]);
  ws.binaryType = "arraybuffer";
  let queue: Queued[] = [];
  let queuedBytes = 0;
  let paused = false;
  let drainTimer: unknown = null;
  let closed = false;
  let closeReported = false;

  const socketBuffered = () => (ws.readyState === OPEN ? ws.bufferedAmount : 0);

  const reportClose = (unsentInput: boolean) => {
    if (closeReported) return;
    closeReported = true;
    handlers.onClose({ unsentInput });
  };

  const flush = () => {
    if (ws.readyState !== OPEN) return;
    if (paused && ws.bufferedAmount <= limits.lowWaterMark) paused = false;
    // Bound one turn's work by messages as well as bytes; keep boundaries.
    for (let sent = 0; !paused && queue.length > 0 && sent < 64; sent++) {
      const item = queue[0]!;
      if (ws.bufferedAmount > 0 && ws.bufferedAmount + item.bytes > limits.highWaterMark) {
        paused = true;
        break;
      }
      ws.send(item.data);
      queue.shift();
      queuedBytes -= item.bytes;
      if (ws.bufferedAmount >= limits.highWaterMark) paused = true;
    }
    if ((queue.length > 0 || ws.bufferedAmount > 0) && drainTimer === null && !closed) {
      drainTimer = setTimer(() => {
        drainTimer = null;
        flush();
      }, 16);
    }
  };

  ws.onopen = () => {
    if (closed) return;
    flush();
    handlers.onOpen();
  };
  ws.onmessage = (event) => {
    if (closed) return;
    if (typeof event.data === "string") {
      const frame = parseServerFrame(event.data);
      if (frame) handlers.onFrame(frame);
      return;
    }
    if (event.data instanceof ArrayBuffer) handlers.onOutput(new Uint8Array(event.data));
    else if (event.data instanceof Uint8Array) handlers.onOutput(event.data);
  };
  ws.onclose = () => {
    closed = true;
    if (drainTimer !== null) clearTimer(drainTimer);
    drainTimer = null;
    const unsentInput = queue.some((item) => item.kind === "input");
    queue = [];
    queuedBytes = 0;
    reportClose(unsentInput);
  };
  ws.onerror = () => {
    // A failed handshake or a broken connection; `onclose` follows.
  };

  const enqueue = (item: Queued) => {
    queue.push(item);
    queuedBytes += item.bytes;
    flush();
  };

  return {
    sendInput(data) {
      if (closed || (ws.readyState !== OPEN && ws.readyState !== CONNECTING)) {
        throw new Error("terminal socket is closed");
      }
      const available = limits.maxBufferedBytes - (queuedBytes + socketBuffered());
      const bytes = typeof data === "string" ? utf8Length(data, available) : data.byteLength;
      if (bytes > available || queue.length >= limits.maxBufferedMessages) {
        throw new RangeError("terminal input buffer limit exceeded");
      }
      // Input is always a binary frame; copy views so a caller's later
      // mutation cannot change a queued keystroke.
      enqueue({ data: typeof data === "string" ? new TextEncoder().encode(data) : new Uint8Array(data), bytes, kind: "input" });
    },
    sendControl(frame) {
      if (closed) return;
      const data = JSON.stringify(frame);
      const bytes = utf8Length(data);
      if (frame.type === "resize") {
        // One slot, bounded by construction (a single small frame).
        const pending = queue.findIndex((item) => item.kind === "resize");
        if (pending < 0) {
          enqueue({ data, bytes, kind: "resize" });
          return;
        }
        queuedBytes += bytes - queue[pending]!.bytes;
        queue[pending] = { data, bytes, kind: "resize" };
        return;
      }
      if (queuedBytes + socketBuffered() + bytes > limits.maxBufferedBytes || queue.length >= limits.maxBufferedMessages) {
        throw new RangeError("terminal send buffer limit exceeded");
      }
      enqueue({ data, bytes, kind: "control" });
    },
    close() {
      if (closed) return;
      closed = true;
      if (drainTimer !== null) clearTimer(drainTimer);
      drainTimer = null;
      queue = [];
      queuedBytes = 0;
      try {
        ws.close();
      } finally {
        reportClose(false);
      }
    },
    get bufferedAmount() {
      return queuedBytes + socketBuffered();
    },
  };
}
