// #251 — the `ccteam-term.v1` socket wrapper: control frames as text, input
// as binary, the subprotocol offered, and WebSocketTransport's outbound
// bounds (RangeError before accepting any part of an over-limit message).

import { describe, expect, it } from "vitest";

import {
  SEND_LIMITS,
  TERMINAL_SUBPROTOCOL,
  openTerminalSocket,
  parseServerFrame,
  utf8Length,
  type ServerFrame,
  type WebSocketLike,
} from "./terminalSocket";

class FakeWebSocket implements WebSocketLike {
  binaryType = "blob";
  readyState = 0;
  bufferedAmount = 0;
  sent: (string | Uint8Array)[] = [];
  closed = false;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  constructor(
    readonly url: string,
    readonly protocols: string[],
  ) {}
  send(data: string | Uint8Array) {
    this.sent.push(data);
  }
  close() {
    this.closed = true;
    this.readyState = 3;
  }
  open() {
    this.readyState = 1;
    this.onopen?.({});
  }
}

function harness(limits?: Partial<typeof SEND_LIMITS>) {
  let ws!: FakeWebSocket;
  const frames: ServerFrame[] = [];
  const output: number[][] = [];
  let closes = 0;
  const closeInfo: { unsentInput: boolean }[] = [];
  const timers: (() => void)[] = [];
  const socket = openTerminalSocket(
    "ws://h/ws/p/terminals/t1",
    {
      onOpen: () => {},
      onFrame: (frame) => frames.push(frame),
      onOutput: (bytes) => output.push([...bytes]),
      onClose: (info) => {
        closes++;
        closeInfo.push(info);
      },
    },
    {
      factory: (url, protocols) => (ws = new FakeWebSocket(url, protocols)),
      limits,
      setTimer: (fn) => timers.push(fn),
      clearTimer: () => {},
    },
  );
  return { socket, ws, frames, output, closes: () => closes, closeInfo, timers };
}

describe("ccteam-term.v1 frames", () => {
  it("parses every server frame and drops what it does not know", () => {
    expect(parseServerFrame('{"type":"hello","offset":7}')).toEqual({ type: "hello", offset: 7 });
    // Fields this page does not use (an older daemon's `created_at`) are ignored.
    expect(parseServerFrame('{"type":"hello","offset":7,"created_at":"2026-12-14T00:00:01Z"}')).toEqual({
      type: "hello",
      offset: 7,
    });
    expect(parseServerFrame('{"type":"size","cols":80,"rows":24}')).toEqual({ type: "size", cols: 80, rows: 24 });
    expect(parseServerFrame('{"type":"control","you":true,"held":true}')).toEqual({ type: "control", you: true, held: true });
    expect(parseServerFrame('{"type":"reset","truncated":true,"offset":9}')).toEqual({ type: "reset", truncated: true, offset: 9 });
    expect(parseServerFrame('{"type":"exit","code":3,"signal":null}')).toEqual({ type: "exit", code: 3, signal: null });
    expect(parseServerFrame('{"type":"closed","reason":"daemon_shutdown"}')).toEqual({ type: "closed", reason: "daemon_shutdown" });
    expect(parseServerFrame('{"type":"closed","reason":"whatever"}')).toBeNull();
    expect(parseServerFrame('{"type":"size","cols":0,"rows":24}')).toBeNull();
    expect(parseServerFrame("not json")).toBeNull();
    expect(parseServerFrame('{"type":"later"}')).toBeNull();
  });

  it("counts UTF-8 like the encoder does", () => {
    for (const text of ["abc", "中文", "😀", "aé中😀", "\ud800x"]) {
      expect(utf8Length(text)).toBe(new TextEncoder().encode(text).length);
    }
  });
});

describe("terminal socket", () => {
  it("offers the subprotocol, takes binary output, parses text control frames", () => {
    const h = harness();
    expect(h.ws.protocols).toEqual([TERMINAL_SUBPROTOCOL]);
    expect(h.ws.binaryType).toBe("arraybuffer");
    h.ws.open();
    h.ws.onmessage?.({ data: '{"type":"hello","offset":3}' });
    h.ws.onmessage?.({ data: new Uint8Array([104, 105]).buffer });
    expect(h.frames).toEqual([{ type: "hello", offset: 3 }]);
    expect(h.output).toEqual([[104, 105]]);
  });

  it("sends input as binary frames and control frames as JSON text, in order, queued until open", () => {
    const h = harness();
    h.socket.sendInput("ls\r");
    h.socket.sendControl({ type: "resize", cols: 100, rows: 30 });
    expect(h.ws.sent).toEqual([]);
    h.ws.open();
    expect(h.ws.sent[0]).toEqual(new TextEncoder().encode("ls\r"));
    expect(h.ws.sent[1]).toBe('{"type":"resize","cols":100,"rows":30}');
  });

  it("refuses a message over the byte bound before accepting any of it (RangeError)", () => {
    const h = harness({ maxBufferedBytes: 16, highWaterMark: 8, lowWaterMark: 2 });
    h.ws.open();
    h.ws.bufferedAmount = 10;
    expect(() => h.socket.sendInput("1234567")).toThrow(RangeError);
    expect(h.ws.sent).toEqual([]);
    h.socket.sendInput("123456");
    expect(h.ws.sent).toHaveLength(0); // paused above the high-water mark, still queued
    expect(h.socket.bufferedAmount).toBe(16);
    // Draining resumes at the low-water mark.
    h.ws.bufferedAmount = 0;
    h.timers.shift()?.();
    expect(h.ws.sent).toHaveLength(1);
  });

  it("an unsent resize is replaced by a newer one in place; takeover keeps its place among input", () => {
    const h = harness();
    const text = (data: string | Uint8Array) => (typeof data === "string" ? data : new TextDecoder().decode(data));
    h.socket.sendInput("a");
    h.socket.sendControl({ type: "resize", cols: 100, rows: 30 });
    h.socket.sendControl({ type: "takeover" });
    h.socket.sendInput("b");
    h.socket.sendControl({ type: "resize", cols: 120, rows: 40 });
    h.socket.sendControl({ type: "resize", cols: 90, rows: 20 });
    expect(h.socket.bufferedAmount).toBe(2 + '{"type":"resize","cols":90,"rows":20}'.length + '{"type":"takeover"}'.length);
    h.ws.open();
    expect(h.ws.sent.map(text)).toEqual(["a", '{"type":"resize","cols":90,"rows":20}', '{"type":"takeover"}', "b"]);
    // Once sent, the next size is a message of its own.
    h.socket.sendControl({ type: "resize", cols: 80, rows: 24 });
    expect(h.ws.sent.map(text).at(-1)).toBe('{"type":"resize","cols":80,"rows":24}');
  });

  it("a takeover counts against the bounds; a size is never refused: it waits in one slot, newest, behind the input", () => {
    const text = (data: string | Uint8Array) => (typeof data === "string" ? data : new TextDecoder().decode(data));
    const h = harness({ maxBufferedMessages: 2 });
    h.socket.sendInput("a");
    h.socket.sendInput("b");
    expect(() => h.socket.sendInput("c")).toThrow(RangeError);
    expect(() => h.socket.sendControl({ type: "takeover" })).toThrow(RangeError);
    h.socket.sendControl({ type: "resize", cols: 100, rows: 30 });
    h.socket.sendControl({ type: "resize", cols: 90, rows: 20 });
    h.ws.open();
    expect(h.ws.sent.map(text)).toEqual(["a", "b", '{"type":"resize","cols":90,"rows":20}']);

    const g = harness({ maxBufferedBytes: 40 });
    g.socket.sendInput("x".repeat(30));
    expect(() => g.socket.sendControl({ type: "takeover" })).toThrow(RangeError);
    g.socket.sendControl({ type: "resize", cols: 100, rows: 30 });
    expect(g.socket.bufferedAmount).toBe(30 + '{"type":"resize","cols":100,"rows":30}'.length);
  });

  it("a close with typed input still queued says so (it was accepted, never sent)", () => {
    const h = harness();
    h.socket.sendInput("ls\r"); // still CONNECTING
    h.ws.onclose?.({});
    expect(h.closeInfo).toEqual([{ unsentInput: true }]);
    const g = harness();
    g.socket.sendControl({ type: "takeover" });
    g.ws.onclose?.({});
    expect(g.closeInfo).toEqual([{ unsentInput: false }]);
  });

  it("refuses past the message cap and once closed; reports close exactly once", () => {
    const h = harness({ maxBufferedMessages: 2 });
    h.socket.sendInput("a");
    h.socket.sendInput("b");
    expect(() => h.socket.sendInput("c")).toThrow(RangeError);
    h.ws.onclose?.({});
    h.ws.onclose?.({});
    expect(h.closes()).toBe(1);
    expect(() => h.socket.sendInput("d")).toThrow(Error);
    const g = harness();
    g.socket.close();
    expect(g.ws.closed).toBe(true);
    expect(g.closes()).toBe(1);
  });
});
