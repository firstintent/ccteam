// Issue #264 — REST client for what sessions of the owner's other projects may
// do with one project's sessions.
//
// Backend SoT: `crates/ccteam-web/src/routes/cross_project.rs`. Auth + error
// mapping mirror `routingApi.ts` (401 → UNAUTHENTICATED).

import { httpError } from "./httpError";

/** Mirrors the Rust `CrossProjectDoc`. */
export interface CrossProjectDoc {
  /** Other projects' sessions may read this project's sessions. */
  read: boolean;
  /** Projects whose sessions may send to this project's sessions. */
  send_from: string[];
  /** The owner's other projects — what `send_from` may name. */
  projects: string[];
}

export function crossProjectUrl(slug: string): string {
  return `/api/v1/projects/${encodeURIComponent(slug)}/cross-project`;
}

export function getCrossProject(slug: string): Promise<CrossProjectDoc> {
  return request(slug, { headers: { Accept: "application/json" } });
}

/** Replace the settings; answers with what was saved. */
export function putCrossProject(
  slug: string,
  access: Pick<CrossProjectDoc, "read" | "send_from">,
): Promise<CrossProjectDoc> {
  return request(slug, {
    method: "PUT",
    headers: { Accept: "application/json", "Content-Type": "application/json" },
    body: JSON.stringify(access),
  });
}

async function request(slug: string, init: RequestInit): Promise<CrossProjectDoc> {
  const res = await fetch(crossProjectUrl(slug), { ...init, credentials: "same-origin" });
  if (res.status === 401) throw new Error("UNAUTHENTICATED");
  if (!res.ok) throw await httpError(res);
  return (await res.json()) as CrossProjectDoc;
}
