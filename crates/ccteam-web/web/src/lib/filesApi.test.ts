import { afterEach, describe, expect, it, vi } from "vitest";
import {
  fileLinkTarget,
  createFilePreviewResolver,
  getProjectFiles,
  mergeSubdirectoryFiles,
  normalizeDirPath,
  openFileTab,
  projectRelativePath,
  supportsFilePreview,
  type ProjectFiles,
} from "./filesApi";

describe("project file navigation", () => {
  it("recognizes file URLs on the current origin without hardcoding a host", () => {
    for (const origin of ["https://console.example", "http://localhost:7331"]) {
      expect(fileLinkTarget(`${origin}/repo/docs/issue.md`, origin)).toEqual({
        path: "/repo/docs/issue.md",
      });
      expect(fileLinkTarget(`${origin}/api/v1/projects/a`, origin)).toBeNull();
      expect(fileLinkTarget("https://elsewhere.example/repo/issue.md", origin)).toBeNull();
    }
  });
  it("shares preview controls between HTML and Markdown documents", () => {
    for (const path of [
      "README.md",
      "docs/guide.markdown",
      "README.MD",
      "index.html",
      "INDEX.HTM",
    ])
      expect(supportsFilePreview(path)).toBe(true);
    for (const path of ["lib.rs", "app.mdx", "image.png"])
      expect(supportsFilePreview(path)).toBe(false);
  });
  it("recognizes bare filenames with numeric line suffixes", () => {
    expect(fileLinkTarget("Cargo.toml:12")).toEqual({
      path: "Cargo.toml",
      line: 12,
    });
    expect(fileLinkTarget("Makefile:20")).toEqual({
      path: "Makefile",
      line: 20,
    });
    expect(fileLinkTarget("javascript:1")).toBeNull();
  });
  it("keeps pinned tabs and replaces only the temporary preview", () => {
    let tabs = openFileTab([], "a.rs");
    tabs = openFileTab(tabs, "a.rs", true);
    tabs = openFileTab(tabs, "b.rs");
    tabs = openFileTab(tabs, "c.rs");
    expect(tabs).toEqual([
      { path: "a.rs", pinned: true },
      { path: "c.rs", pinned: false },
    ]);
  });
  it("recognizes file/line references while preserving web and app links", () => {
    expect(fileLinkTarget("/repo/src/lib.rs:42:5")).toEqual({
      path: "/repo/src/lib.rs",
      line: 42,
    });
    expect(fileLinkTarget("src/a.ts#L9-L12")).toEqual({
      path: "src/a.ts",
      line: 9,
    });
    expect(fileLinkTarget("/repo/Makefile:20")).toEqual({
      path: "/repo/Makefile",
      line: 20,
    });
    expect(fileLinkTarget("scripts/run:5")).toEqual({
      path: "scripts/run",
      line: 5,
    });
    for (const href of [
      "https://example.com/file.html",
      "javascript:alert(1)",
      "//example.com/a.ts",
      "#section",
      "/api/v1/projects",
    ])
      expect(fileLinkTarget(href)).toBeNull();
  });
  it("resolves absolute project links and rejects other roots and traversal", () => {
    expect(projectRelativePath("/repo", "/repo/src/a.rs")).toBe("src/a.rs");
    expect(projectRelativePath("/repo", "./src/a.rs")).toBe("src/a.rs");
    for (const p of ["/other/a.rs", "../a.rs", "/repository/a.rs"])
      expect(projectRelativePath("/repo", p)).toBeNull();
  });
});

describe("chat document preview links", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it("resolves project paths and reuses fresh previews; opening one takes a short share link", async () => {
    vi.useFakeTimers();
    let minted = 0;
    const fetcher = vi.fn(async (url: string, init?: RequestInit) =>
      new Response(JSON.stringify(url.endsWith("/files/share")
        ? { url: "/s/k3v9x2m7q4tz/", expires_in: 3600 }
        : init?.method === "POST"
        ? { url: `/api/v1/projects/team/files/preview/t${++minted}/docs/issue.md`, expires_in: 3600 }
        : { root: "/repo", paths: [], git_status: {}, truncated: false })),
    );
    vi.stubGlobal("fetch", fetcher);
    const resolve = createFilePreviewResolver("team");
    const first = await Promise.all([
      resolve({ path: "/repo/docs/issue.md" }),
      resolve({ path: "docs/issue.md" }),
    ]);
    expect(first).toEqual(Array(2).fill("/api/v1/projects/team/files/preview/t1/docs/issue.md"));
    expect(fetcher).toHaveBeenCalledTimes(2);
    expect(JSON.parse(fetcher.mock.calls[1][1]?.body as string)).toEqual({ path: "docs/issue.md" });
    vi.advanceTimersByTime(3600_000);
    expect(await resolve({ path: "/repo/docs/issue.md" })).toContain("/preview/t2/");
    // Opening never settles for a preview link, not even one still in flight;
    // afterwards the message keeps the short link.
    vi.advanceTimersByTime(3600_000);
    const [shown, opened, openedTwice] = await Promise.all([
      resolve({ path: "/repo/docs/issue.md" }),
      resolve({ path: "/repo/docs/issue.md" }, true),
      resolve({ path: "/repo/docs/issue.md" }, true),
    ]);
    expect(shown).toContain("/preview/t3/");
    expect([opened, openedTwice]).toEqual(["/s/k3v9x2m7q4tz/", "/s/k3v9x2m7q4tz/"]);
    expect(fetcher.mock.calls.filter(([url]) => url.endsWith("/files/share"))).toHaveLength(1);
    expect(await resolve({ path: "/repo/docs/issue.md" })).toBe("/s/k3v9x2m7q4tz/");
  });

  it("does not mint previews for sources, line links or files outside the project", async () => {
    const fetcher = vi.fn(async () => new Response(JSON.stringify({ root: "/repo" })));
    vi.stubGlobal("fetch", fetcher);
    const resolve = createFilePreviewResolver("team");
    expect(await resolve({ path: "src/lib.rs" })).toBeNull();
    expect(await resolve({ path: "README.md", line: 10 })).toBeNull();
    expect(await resolve({ path: "/repository/issue.md" })).toBeNull();
    expect(await resolve({ path: "../issue.md" })).toBeNull();
    expect(fetcher).toHaveBeenCalledTimes(1);
  });
});

describe("hybrid lazy subdirectory loading", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("passes dir query parameter only when requesting a subdirectory", async () => {
    const fetcher = vi.fn(
      async () =>
        new Response(
          JSON.stringify({
            root: "/repo",
            paths: ["references/codex/README.md"],
            unloaded_dirs: [],
            git_status: {},
            truncated: false,
          }),
        ),
    );
    vi.stubGlobal("fetch", fetcher);
    await getProjectFiles("team");
    await getProjectFiles("team", { dir: "references/codex" });
    expect(fetcher.mock.calls[0]?.[0]).toBe("/api/v1/projects/team/files");
    expect(fetcher.mock.calls[1]?.[0]).toBe(
      "/api/v1/projects/team/files?dir=references%2Fcodex",
    );
  });

  it("merges lazy subdirectory responses, deduplicates paths, and tracks unloaded/hard-truncated state", () => {
    expect(normalizeDirPath("references/codex")).toBe("references/codex/");
    expect(normalizeDirPath("/references/codex///")).toBe("references/codex/");
    expect(normalizeDirPath("/")).toBe("");

    const initial: ProjectFiles = {
      root: "/repo",
      paths: ["README.md", "docs-local/", "docs-local/draft.md", "references/"],
      unloaded_dirs: ["references/"],
      truncated: true,
      git_status: { "README.md": "modified" },
    };

    // First expansion returns nested unloaded dir
    const step1 = mergeSubdirectoryFiles(initial, "references", {
      root: "/repo",
      paths: ["references/", "references/codex/", "references/note.md"],
      unloaded_dirs: ["references/codex/"],
      truncated: true,
      git_status: {},
    });
    expect(step1.addedPaths).toEqual(["references/codex/", "references/note.md"]);
    expect(step1.hardTruncated).toBe(false);
    expect(step1.tree.unloaded_dirs).toEqual(["references/codex/"]);
    expect(step1.tree.truncated).toBe(true);
    expect(step1.tree.git_status).toEqual({ "README.md": "modified" });

    // Second expansion finishes the last deferred subtree -> truncated clears!
    const step2 = mergeSubdirectoryFiles(
      step1.tree,
      "references/codex/",
      {
        root: "/repo",
        paths: ["references/codex/Cargo.toml"],
        unloaded_dirs: [],
        truncated: false,
        git_status: {},
      },
      step1.hardTruncated,
    );
    expect(step2.addedPaths).toEqual(["references/codex/Cargo.toml"]);
    expect(step2.hardTruncated).toBe(false);
    expect(step2.tree.unloaded_dirs).toEqual([]);
    expect(step2.tree.truncated).toBe(false);

    // Hard flat-dir truncation persists even when unloaded_dirs becomes empty.
    const step3 = mergeSubdirectoryFiles(
      step2.tree,
      "flat",
      {
        root: "/repo",
        paths: ["flat/a.txt"],
        unloaded_dirs: [],
        truncated: true,
        git_status: {},
      },
      step2.hardTruncated,
    );
    expect(step3.hardTruncated).toBe(true);
    expect(step3.tree.truncated).toBe(true);
  });
});
