// @vitest-environment jsdom
// Issue #264 — the "between projects" card against a mocked REST surface.

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const projectsState = vi.hoisted(() => ({ projects: [{ slug: "a" }, { slug: "b" }] }));
vi.mock("../hooks/useProjectsStore", () => ({
  useProjectsStore: () => ({ projects: projectsState.projects, loading: false, error: null }),
}));

import { CrossProjectCard } from "./CrossProjectCard";

const realFetch = globalThis.fetch;
let container: HTMLDivElement;
let root: Root;
/** Bodies of the PUTs the card sent, with their URL. */
let saved: { url: string; body: unknown }[];
let failSaves: boolean;

const answer = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });

beforeEach(async () => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  saved = [];
  failSaves = false;
  globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const projects = url.includes("/a/") ? ["b", "c"] : ["a", "c"];
    if (init?.method !== "PUT") return answer(200, { read: true, send_from: [], projects });
    const body = JSON.parse(String(init.body)) as { read: boolean; send_from: string[] };
    saved.push({ url, body });
    return failSaves ? answer(500, { error: "disk full" }) : answer(200, { ...body, projects });
  });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  await act(async () => root.render(<CrossProjectCard lang="en" />));
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  globalThis.fetch = realFetch;
});

const box = (id: string) =>
  container.querySelector<HTMLInputElement>(`[data-testid="access-cross-${id}"]`)!;
const click = (id: string) => act(async () => box(id).click());

describe("CrossProjectCard", () => {
  it("shows reading on and every sender off until the owner says otherwise", () => {
    expect(box("read").checked).toBe(true);
    expect(box("send-b").checked).toBe(false);
    expect(box("send-c").checked).toBe(false);
    expect(box("send-a")).toBeNull();
  });

  it("saves each tick with the rest of the settings unchanged", async () => {
    const url = "/api/v1/projects/a/cross-project";
    await click("send-b");
    await click("read");
    await click("send-b");
    expect(saved).toEqual([
      { url, body: { read: true, send_from: ["b"] } },
      { url, body: { read: false, send_from: ["b"] } },
      { url, body: { read: false, send_from: [] } },
    ]);
    expect(box("read").checked).toBe(false);
    expect(box("send-b").checked).toBe(false);
  });

  it("keeps showing what is in force when a save fails", async () => {
    failSaves = true;
    await click("send-b");
    expect(box("send-b").checked).toBe(false);
    expect(box("error").textContent).toContain("Failed to save");
  });

  it("loads the project that is picked", async () => {
    const select = container.querySelector<HTMLSelectElement>(
      'select[name="cross-project-target"]',
    )!;
    await act(async () => {
      select.value = "b";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(box("send-a")).not.toBeNull();
    expect(box("send-b")).toBeNull();
    await click("send-a");
    expect(saved.at(-1)).toEqual({
      url: "/api/v1/projects/b/cross-project",
      body: { read: true, send_from: ["a"] },
    });
  });
});
