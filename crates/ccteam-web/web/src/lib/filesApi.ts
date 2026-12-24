import { httpError } from "./httpError";

export interface ProjectFiles {
  root: string;
  paths: string[];
  truncated: boolean;
  unloaded_dirs?: string[];
  git_status: Record<
    string,
    "added" | "deleted" | "ignored" | "modified" | "renamed" | "untracked"
  >;
}
export interface ProjectFile {
  path: string;
  size: number;
  content: string | null;
  binary: boolean;
}
export interface FileTarget {
  path: string;
  line?: number;
}

export function supportsFilePreview(path: string): boolean {
  return /\.(?:html?|md|markdown)$/i.test(path);
}
const projectUrl = (slug: string) =>
  `/api/v1/projects/${encodeURIComponent(slug)}`;

async function json<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, init);
  if (!response.ok) throw await httpError(response);
  return response.json() as Promise<T>;
}

export interface ProjectFilesOptions {
  dir?: string;
  signal?: AbortSignal;
}

export const getProjectFiles = (
  slug: string,
  options?: ProjectFilesOptions | AbortSignal,
) => {
  const dir = options instanceof AbortSignal ? undefined : options?.dir;
  const signal = options instanceof AbortSignal ? options : options?.signal;
  const query = dir ? `?${new URLSearchParams({ dir })}` : "";
  return json<ProjectFiles>(`${projectUrl(slug)}/files${query}`, { signal });
};

export function normalizeDirPath(dir: string): string {
  const trimmed = dir.replace(/^\/+|\/+$/g, "");
  return trimmed ? `${trimmed}/` : "";
}

/** Merge an on-demand subdirectory response (`GET /files?dir=...`) into the
 *  current tree snapshot without duplicating existing paths. Returns both the
 *  merged tree and the exact newly added paths so the tree controller can apply
 *  a localized `batch()` mutation instead of rebuilding the whole tree. */
export function mergeSubdirectoryFiles(
  current: ProjectFiles,
  loadedDir: string,
  sub: ProjectFiles,
  prevHardTruncated = false,
): { tree: ProjectFiles; addedPaths: string[]; hardTruncated: boolean } {
  const normalizedLoaded = normalizeDirPath(loadedDir);
  const existing = new Set(current.paths);
  const addedPaths: string[] = [];
  for (const path of sub.paths) {
    if (!existing.has(path)) {
      existing.add(path);
      addedPaths.push(path);
    }
  }
  const nextUnloaded = new Set(
    (current.unloaded_dirs ?? []).map(normalizeDirPath).filter(Boolean),
  );
  if (normalizedLoaded) nextUnloaded.delete(normalizedLoaded);
  for (const dir of sub.unloaded_dirs ?? []) {
    const norm = normalizeDirPath(dir);
    if (norm) nextUnloaded.add(norm);
  }
  const unloadedDirs = Array.from(nextUnloaded).sort();
  const subHardTruncated = sub.truncated && (sub.unloaded_dirs?.length ?? 0) === 0;
  const hardTruncated = prevHardTruncated || subHardTruncated;
  const gitStatus =
    Object.keys(sub.git_status).length > 0
      ? { ...current.git_status, ...sub.git_status }
      : current.git_status;
  return {
    addedPaths,
    hardTruncated,
    tree: {
      ...current,
      paths:
        addedPaths.length > 0
          ? [...current.paths, ...addedPaths].sort()
          : current.paths,
      unloaded_dirs: unloadedDirs,
      truncated: hardTruncated || unloadedDirs.length > 0,
      git_status: gitStatus,
    },
  };
}
export const getProjectFile = (
  slug: string,
  path: string,
  signal?: AbortSignal,
) =>
  json<ProjectFile>(
    `${projectUrl(slug)}/file?${new URLSearchParams({ path })}`,
    { signal },
  );
const mintLink = (
  slug: string,
  kind: "preview" | "share",
  path: string,
  signal?: AbortSignal,
) =>
  json<{ url: string; expires_in: number }>(
    `${projectUrl(slug)}/files/${kind}`,
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path }),
      signal,
    },
  );
/** The link behind a preview the console shows by itself. Long, and leaves
 *  nothing on the daemon however often it is minted. */
export const mintFilePreview = (
  slug: string,
  path: string,
  signal?: AbortSignal,
) => mintLink(slug, "preview", path, signal);
/** The short `/s/<id>/` link for a page of its own, whose address people pass
 *  on. The daemon keeps a record per link, so ask only when the user acts. */
export const shareFile = (slug: string, path: string) =>
  mintLink(slug, "share", path);

/** Local Markdown references only; ordinary web/navigation links retain their
 * browser behavior. Project containment is checked again by the server. */
export function fileLinkTarget(href: string, origin?: string): FileTarget | null {
  // Replies may spell a local path as an absolute URL on this console.
  // Compare origins, never a deployment hostname or a string prefix.
  if (origin && /^(?:https?:)?\/\//i.test(href)) {
    try {
      const url = new URL(href, origin);
      if (url.origin !== origin) return null;
      href = `${url.pathname}${url.search}${url.hash}`;
    } catch {
      return null;
    }
  }
  if (
    /^(?:https?|ftp|javascript|data|blob|mailto|tel|file):/i.test(href) ||
    /^[a-z][a-z\d+.-]*:\/\//i.test(href) ||
    href.startsWith("//") ||
    href.startsWith("#") ||
    /^\/(api|app|ws)\//.test(href)
  )
    return null;
  let path: string;
  try {
    path = decodeURIComponent(href);
  } catch {
    return null;
  }
  const match = /(?::(\d+)(?::\d+)?|#L(\d+)(?:-L?\d+)?)$/.exec(path);
  const line = match ? Number(match[1] ?? match[2]) : undefined;
  if (match) path = path.slice(0, match.index);
  if (/^[a-z][a-z\d+.-]*:/i.test(path)) return null;
  if (
    (!match &&
      !/\.[\w-]+$/.test(path) &&
      !/(?:^|\/)(?:Makefile|Dockerfile|LICENSE|README|Justfile|Gemfile|Cargo\.lock)$/.test(
        path,
      )) ||
    path.includes("?") ||
    path.includes("#")
  )
    return null;
  return { path, ...(line && line > 0 ? { line } : {}) };
}

/** One resolver per mounted conversation: share root discovery and preview
 * requests across its messages, without caching capabilities across logins.
 * `opening` = the user is opening the document in a tab of its own: that takes
 * a fresh share link, which its message then keeps. */
export function createFilePreviewResolver(slug: string) {
  let root: Promise<string> | undefined;
  const previews = new Map<
    string,
    { expires: number; url: Promise<string>; share: boolean }
  >();
  return async (target: FileTarget, opening = false): Promise<string | null> => {
    if (target.line || !supportsFilePreview(target.path)) return null;
    root ??= getProjectFiles(slug).then((tree) => tree.root).catch((error: unknown) => {
      root = undefined;
      throw error;
    });
    const path = projectRelativePath(await root, target.path);
    if (!path) return null;
    const cached = previews.get(path);
    const pending = cached?.expires === Infinity;
    if (cached && (opening ? pending && cached.share : pending || cached.expires > Date.now())) return cached.url;
    const entry = {
      expires: Infinity,
      share: opening,
      url: (opening ? shareFile : mintFilePreview)(slug, path).then((preview) => {
        entry.expires = Date.now() + Math.max(0, preview.expires_in * 1000 - 5000);
        return preview.url;
      }).catch((error: unknown) => {
        if (previews.get(path) === entry) previews.delete(path);
        throw error;
      }),
    };
    previews.set(path, entry);
    return entry.url;
  };
}

export interface FileTab {
  path: string;
  pinned: boolean;
}
export function openFileTab(
  tabs: FileTab[],
  path: string,
  pin = false,
): FileTab[] {
  if (tabs.some((t) => t.path === path))
    return tabs.map((t) =>
      t.path === path ? { ...t, pinned: t.pinned || pin } : t,
    );
  return [...tabs.filter((t) => t.pinned), { path, pinned: pin }].slice(-20);
}

export function projectRelativePath(root: string, path: string): string | null {
  const relative = path.startsWith(`${root}/`)
    ? path.slice(root.length + 1)
    : path;
  if (
    relative.startsWith("/") ||
    relative.includes("\\") ||
    relative.split("/").some((s) => s === ".." || !s)
  )
    return null;
  return relative.replace(/^\.\//, "");
}
