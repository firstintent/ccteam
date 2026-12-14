// Project terminals (#251) — REST surface of the daemon's terminal manager
// (`crates/ccteam-web/src/routes/terminals.rs`). The byte stream itself is the
// `ccteam-term.v1` WebSocket (`terminalSocket.ts`); this file only lists,
// creates, renames and ends terminals, and reads the capability that decides
// whether any terminal entry is shown at all.

import { t as translate, type Lang } from "./i18n";

export type TerminalStatus = "running" | "exited";

/** `TerminalView` as the server returns it. */
export interface TerminalInfo {
  tid: string;
  project: string;
  /** The user's title (server-saved); `null` = derive one on the page. */
  title: string | null;
  status: TerminalStatus;
  exit_code: number | null;
  signal: string | null;
  created_at: string;
  connected_clients: number;
  cols: number;
  rows: number;
}

export interface TerminalCapability {
  enabled: boolean;
  reason: "disabled" | "auth_required" | null;
}

/** A non-2xx terminal response with the server's machine code kept. */
export class TerminalApiError extends Error {
  readonly status: number;
  readonly code: string | null;
  /** `TERMINAL_LIMIT` details. */
  readonly scope: "project" | "owner" | "global" | null;
  readonly limit: number | null;

  constructor(status: number, code: string | null, message: string, extra: { scope?: unknown; limit?: unknown } = {}) {
    super(message);
    this.name = "TerminalApiError";
    this.status = status;
    this.code = code;
    this.scope = extra.scope === "project" || extra.scope === "owner" || extra.scope === "global" ? extra.scope : null;
    this.limit = typeof extra.limit === "number" ? extra.limit : null;
  }
}

async function request<T>(method: string, url: string, body?: unknown): Promise<T> {
  let res: Response;
  try {
    res = await fetch(url, {
      method,
      credentials: "same-origin",
      headers: body === undefined ? { Accept: "application/json" } : { Accept: "application/json", "Content-Type": "application/json" },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
  } catch (e) {
    throw new TerminalApiError(0, "NETWORK", e instanceof Error ? e.message : "connection failed");
  }
  if (res.ok) return (await res.json()) as T;
  let parsed: Record<string, unknown> = {};
  try {
    const text = await res.text();
    const value: unknown = text ? JSON.parse(text) : {};
    if (value && typeof value === "object" && !Array.isArray(value)) parsed = value as Record<string, unknown>;
    else parsed = { message: text };
  } catch {
    // A plain-text body (401 "auth required", an extractor rejection).
  }
  const code = typeof parsed.error === "string" ? parsed.error : null;
  const message =
    (typeof parsed.message === "string" && parsed.message) || code || `HTTP ${res.status}`;
  throw new TerminalApiError(res.status, res.status === 401 ? "UNAUTHENTICATED" : code, message, parsed);
}

const projectTerminals = (slug: string) => `/api/v1/projects/${encodeURIComponent(slug)}/terminals`;

export interface TerminalApi {
  capability(): Promise<TerminalCapability>;
  /** Every terminal of the caller, oldest first. */
  list(): Promise<TerminalInfo[]>;
  create(slug: string, body: { title?: string; cols?: number; rows?: number }): Promise<TerminalInfo>;
  /** `null` / blank clears the user title. */
  rename(slug: string, tid: string, title: string | null): Promise<TerminalInfo>;
  /** Ends the shell now (no grace). */
  remove(slug: string, tid: string): Promise<void>;
}

export const terminalApi: TerminalApi = {
  async capability() {
    const caps = await request<{ terminal?: Partial<TerminalCapability> }>("GET", "/api/v1/capabilities");
    const terminal = caps.terminal;
    return {
      enabled: terminal?.enabled === true,
      reason: terminal?.reason === "disabled" || terminal?.reason === "auth_required" ? terminal.reason : null,
    };
  },
  async list() {
    return (await request<{ terminals: TerminalInfo[] }>("GET", "/api/v1/terminals")).terminals;
  },
  create(slug, body) {
    return request<TerminalInfo>("POST", projectTerminals(slug), body);
  },
  rename(slug, tid, title) {
    return request<TerminalInfo>("PATCH", `${projectTerminals(slug)}/${encodeURIComponent(tid)}`, { title });
  },
  async remove(slug, tid) {
    await request<unknown>("DELETE", `${projectTerminals(slug)}/${encodeURIComponent(tid)}`);
  },
};

/** The terminal's WebSocket URL on this page's origin (cookie auth). */
export function terminalSocketUrl(slug: string, tid: string, since?: number): string {
  const loc = typeof window === "undefined" ? { protocol: "http:", host: "localhost" } : window.location;
  const scheme = loc.protocol === "https:" ? "wss" : "ws";
  const query = since === undefined ? "" : `?since=${since}`;
  return `${scheme}://${loc.host}/ws/${encodeURIComponent(slug)}/terminals/${encodeURIComponent(tid)}${query}`;
}

/** A terminal request the server refused, in the user's language. */
export function terminalErrorText(lang: Lang, error: unknown): string {
  if (error instanceof TerminalApiError) {
    switch (error.code) {
      case "TERMINAL_LIMIT": {
        const key = error.scope === "global" ? "termLimitGlobal" : error.scope === "owner" ? "termLimitOwner" : "termLimitProject";
        return translate(lang, key).replace("{n}", String(error.limit ?? ""));
      }
      case "TERMINAL_DISABLED":
        return translate(lang, "termDisabled");
      case "TERMINAL_REMOTE_UNSUPPORTED":
        return translate(lang, "termRemote");
    }
  }
  return `${translate(lang, "termFailed")}: ${error instanceof Error ? error.message : String(error)}`;
}
