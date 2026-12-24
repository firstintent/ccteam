import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type MouseEvent,
} from "react";
import { FileTree, useFileTree } from "@pierre/trees/react";
import { Group, Panel, Separator } from "react-resizable-panels";
import CodeMirror, { type ReactCodeMirrorRef } from "@uiw/react-codemirror";
import { languages } from "@codemirror/language-data";
import type { Extension } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { ExternalLink, Files, FolderTree, Link2, Pin, RefreshCw, X } from "lucide-react";
import {
  getProjectFile,
  getProjectFiles,
  mergeSubdirectoryFiles,
  mintFilePreview,
  normalizeDirPath,
  supportsFilePreview,
  openFileTab,
  projectRelativePath,
  shareFile,
  type FileTab,
  type FileTarget,
  type ProjectFile,
  type ProjectFiles,
} from "../lib/filesApi";
import { copyText } from "../lib/clipboard";
import { makeT, type Lang } from "../lib/i18n";
import { openInNewTab } from "../lib/openInNewTab";
const READER_THEME = EditorView.theme({
  "&": { fontSize: "12px" },
  ".cm-scroller": {
    fontFamily: "var(--font-mono)",
    lineHeight: "1.6",
    overflow: "auto",
  },
});

// The Files pane of the right workspace (`RightWorkspace.tsx`), one instance
// per project kept mounted while hidden. Closing, Escape, maximize and focus
// belong to the workspace frame; this pane is the tree + reader.
export interface FileWorkspaceProps {
  project: string;
  lang: Lang;
  target?: FileTarget | null;
  refreshKey?: string | number | null;
  visible?: boolean;
}

function readExpanded(project: string): string[] {
  try {
    const stored: unknown = JSON.parse(
      localStorage.getItem(`ccteam.files.expanded.${project}`) ?? "[]",
    );
    return Array.isArray(stored)
      ? stored
          .filter((path): path is string => typeof path === "string")
          .slice(0, 20_000)
      : [];
  } catch {
    return [];
  }
}

function ProjectTree({
  data,
  generation,
  project,
  active,
  open,
  onLoadDir,
}: {
  data: ProjectFiles;
  generation: number;
  project: string;
  active: string | null;
  open: (path: string, pin?: boolean) => void;
  onLoadDir: (dir: string) => void;
}) {
  const openRef = useRef(open);
  const onLoadDirRef = useRef(onLoadDir);
  const unloadedRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    openRef.current = open;
  }, [open]);
  useEffect(() => {
    onLoadDirRef.current = onLoadDir;
  }, [onLoadDir]);
  const { model } = useFileTree({
    paths: data.paths,
    icons: "complete",
    search: true,
    density: "compact",
    stickyFolders: true,
    flattenEmptyDirectories: true,
    initialExpansion: "closed",
    initialExpandedPaths: readExpanded(project),
    gitStatus: Object.entries(data.git_status).map(([path, status]) => ({
      path,
      status,
    })),
    onSelectionChange: (selected) => {
      const path = selected.at(-1);
      if (
        path &&
        !path.endsWith("/") &&
        model.getItem(path)?.isDirectory() === false
      )
        openRef.current(path);
    },
  });
  const requestExpandedUnloaded = useCallback(() => {
    for (const dir of unloadedRef.current) {
      const bare = dir.slice(0, -1);
      const item = model.getItem(bare) ?? model.getItem(dir);
      if (item && "isExpanded" in item && item.isExpanded()) {
        onLoadDirRef.current(bare);
      }
    }
  }, [model]);
  const lastGenerationRef = useRef<number>(generation);
  const appliedPathsRef = useRef<Set<string>>(new Set(data.paths));
  useEffect(() => {
    unloadedRef.current = new Set(
      (data.unloaded_dirs ?? []).map(normalizeDirPath).filter(Boolean),
    );
    if (generation !== lastGenerationRef.current) {
      lastGenerationRef.current = generation;
      const liveExpanded = new Set(readExpanded(project));
      for (const path of appliedPathsRef.current) {
        if (!path.endsWith("/")) continue;
        const bare = path.slice(0, -1);
        const item = model.getItem(bare);
        if (item && "isExpanded" in item) {
          if (item.isExpanded()) liveExpanded.add(bare);
          else liveExpanded.delete(bare);
        }
      }
      model.resetPaths(data.paths, {
        initialExpandedPaths: Array.from(liveExpanded),
      });
      model.setGitStatus(
        Object.entries(data.git_status).map(([path, status]) => ({
          path,
          status,
        })),
      );
      appliedPathsRef.current = new Set(data.paths);
    } else {
      const additions: { type: "add"; path: string }[] = [];
      for (const path of data.paths) {
        if (!appliedPathsRef.current.has(path) && !model.getItem(path)) {
          additions.push({ type: "add", path });
        }
      }
      if (additions.length > 0) {
        model.batch(additions);
        for (const op of additions) appliedPathsRef.current.add(op.path);
      }
    }
    requestExpandedUnloaded();
  }, [data, generation, model, project, requestExpandedUnloaded]);
  useEffect(() => {
    const directories = data.paths
      .filter((p) => p.endsWith("/"))
      .map((p) => p.slice(0, -1));
    let timer: ReturnType<typeof setTimeout> | undefined;
    let previous = JSON.stringify(readExpanded(project).sort());
    const persist = () => {
      const expanded = directories
        .filter((path) => {
          const item = model.getItem(path);
          return item && "isExpanded" in item && item.isExpanded();
        })
        .sort();
      const next = JSON.stringify(expanded);
      if (next === previous) return;
      previous = next;
      try {
        localStorage.setItem(`ccteam.files.expanded.${project}`, next);
      } catch {
        /* storage optional */
      }
    };
    const unsubscribe = model.subscribe(() => {
      requestExpandedUnloaded();
      clearTimeout(timer);
      timer = setTimeout(persist, 200);
    });
    return () => {
      clearTimeout(timer);
      unsubscribe();
      persist();
    };
  }, [data.paths, model, project, requestExpandedUnloaded]);
  const revealedActiveRef = useRef<string | null>(null);
  useEffect(() => {
    if (!active) {
      revealedActiveRef.current = null;
      return;
    }
    if (revealedActiveRef.current === active && model.getItem(active)) return;
    const parts = active.split("/");
    for (let count = 1; count < parts.length; count++) {
      const parent = model.getItem(parts.slice(0, count).join("/"));
      if (parent && "expand" in parent) parent.expand();
    }
    requestExpandedUnloaded();
    if (model.getItem(active)) {
      if (!model.getSelectedPaths().includes(active))
        model.getItem(active)?.select();
      model.scrollToPath(active, { focus: false, offset: "nearest" });
      revealedActiveRef.current = active;
    }
  }, [active, data, model, requestExpandedUnloaded]);
  const style = {
    height: "100%",
    width: "100%",
    "--trees-bg-override": "var(--bg-side)",
    "--trees-fg-override": "var(--text)",
    "--trees-selected-bg-override": "var(--bg-soft)",
    "--trees-border-color-override": "var(--border-soft)",
  } as CSSProperties;
  return (
    <FileTree
      model={model}
      style={style}
      onDoubleClick={() => {
        const path = model.getFocusedPath();
        if (path && model.getItem(path)?.isDirectory() === false)
          openRef.current(path, true);
      }}
    />
  );
}

export default function FileWorkspace({
  project,
  lang,
  target,
  refreshKey,
  visible = true,
}: FileWorkspaceProps) {
  const t = makeT(lang);
  const [treeState, setTreeState] = useState<{
    generation: number;
    data: ProjectFiles;
    hardTruncated: boolean;
  } | null>(null);
  const tree = treeState?.data ?? null;
  const [treeError, setTreeError] = useState<string | null>(null);
  const [loadingDirs, setLoadingDirs] = useState<Set<string>>(() => new Set());
  const [tabs, setTabs] = useState<FileTab[]>([]);
  const [active, setActive] = useState<string | null>(null);
  const [file, setFile] = useState<ProjectFile | null>(null);
  const [fileFailure, setFileFailure] = useState<{
    path: string;
    message: string;
  } | null>(null);
  const [loading, setLoading] = useState(true);
  const [revision, setRevision] = useState(0);
  const [mode, setMode] = useState<"source" | "preview">("source");
  const [preview, setPreview] = useState<{ path: string; url: string } | null>(
    null,
  );
  const [previewFailure, setPreviewFailure] = useState<{
    path: string;
    message: string;
  } | null>(null);
  const [treeVisible, setTreeVisible] = useState(true);
  const [extensions, setExtensions] = useState<Extension[]>([]);
  const [copied, setCopied] = useState(false);
  // `url`: a link the browser refused to copy because it arrived after the
  // click was over (Safari on plain http) — the retry copies it at once.
  const [shareCopy, setShareCopy] = useState<{
    path: string;
    ok: boolean;
    url?: string;
  } | null>(null);
  const [appliedTarget, setAppliedTarget] = useState<FileTarget | null>(null);
  const editorRef = useRef<ReactCodeMirrorRef>(null);
  const scrollCleanup = useRef<(() => void) | null>(null);
  const appliedNavigation = useRef<FileTarget | null>(null);
  const scrollPositions = useRef(new Map<string, number>());
  const generationRef = useRef(0);
  const inFlightDirsRef = useRef(new Set<string>());
  const failedDirsRef = useRef(new Set<string>());
  const dirAbortRef = useRef<AbortController | null>(null);
  const canPreview = supportsFilePreview(active ?? "");
  const shareCopied = shareCopy?.path === active ? shareCopy : null;
  const readerExtensions = useMemo(
    () => [...extensions, READER_THEME],
    [extensions],
  );

  const copyShareLink = async (path: string) => {
    const link =
      (shareCopied?.ok ? undefined : shareCopied?.url) ??
      shareFile(project, path).then(
        ({ url }) => new URL(url, window.location.origin).href,
      );
    let result: NonNullable<typeof shareCopy>;
    try {
      const ok = await copyText(link);
      result = { path, ok, url: await link };
    } catch {
      result = { path, ok: false };
    }
    setShareCopy(result);
    setTimeout(
      () => setShareCopy((shown) => (shown === result ? null : shown)),
      result.ok ? 1600 : 6000,
    );
  };

  // The tab gets the short link, so its address can be passed on. The anchor's
  // own href (the preview link) stays for "copy link address" and as fallback.
  const openShared = (event: MouseEvent<HTMLAnchorElement>, path: string) => {
    if (event.type === "auxclick" && event.button !== 1) return;
    event.preventDefault();
    const fallback = event.currentTarget.href;
    void openInNewTab(
      shareFile(project, path).then(
        ({ url }) => url,
        () => fallback,
      ),
    );
  };

  const open = useCallback(
    (path: string, pin = false) => {
      setTabs((old) => openFileTab(old, path, pin));
      setActive(path);
      if (active !== path)
        setMode(supportsFilePreview(path) ? "preview" : "source");
    },
    [active],
  );

  useEffect(() => {
    const controller = new AbortController();
    dirAbortRef.current?.abort();
    dirAbortRef.current = new AbortController();
    const nextGeneration = generationRef.current + 1;
    generationRef.current = nextGeneration;
    inFlightDirsRef.current.clear();
    failedDirsRef.current.clear();
    getProjectFiles(project, controller.signal)
      .then((data) => {
        if (controller.signal.aborted || generationRef.current !== nextGeneration)
          return;
        const unloaded = (data.unloaded_dirs ?? [])
          .map(normalizeDirPath)
          .filter(Boolean);
        const hardTruncated = data.truncated && unloaded.length === 0;
        setTreeState({
          generation: nextGeneration,
          data: { ...data, unloaded_dirs: unloaded },
          hardTruncated,
        });
        setLoadingDirs((prev) => (prev.size > 0 ? new Set() : prev));
        setTreeError(null);
        setLoading(false);
      })
      .catch((e: Error) => {
        if (
          !controller.signal.aborted &&
          generationRef.current === nextGeneration
        ) {
          setLoadingDirs((prev) => (prev.size > 0 ? new Set() : prev));
          setTreeError(e.message);
          setLoading(false);
        }
      });
    return () => {
      controller.abort();
      dirAbortRef.current?.abort();
    };
  }, [project, revision, refreshKey]);

  const loadDir = useCallback(
    (dir: string) => {
      const normalized = normalizeDirPath(dir);
      if (
        !normalized ||
        inFlightDirsRef.current.has(normalized) ||
        failedDirsRef.current.has(normalized)
      ) {
        return;
      }
      const startedGeneration = generationRef.current;
      const signal = dirAbortRef.current?.signal;
      const queryDir = normalized.slice(0, -1);
      inFlightDirsRef.current.add(normalized);
      setLoadingDirs((prev) => {
        const next = new Set(prev);
        next.add(normalized);
        return next;
      });
      getProjectFiles(project, { dir: queryDir, signal })
        .then((sub) => {
          if (signal?.aborted || generationRef.current !== startedGeneration)
            return;
          setTreeState((prev) => {
            if (!prev || prev.generation !== startedGeneration) return prev;
            const merged = mergeSubdirectoryFiles(
              prev.data,
              queryDir,
              sub,
              prev.hardTruncated,
            );
            return {
              generation: prev.generation,
              data: merged.tree,
              hardTruncated: merged.hardTruncated,
            };
          });
        })
        .catch((e: Error) => {
          if (signal?.aborted || generationRef.current !== startedGeneration)
            return;
          failedDirsRef.current.add(normalized);
          setTreeError(e.message);
        })
        .finally(() => {
          inFlightDirsRef.current.delete(normalized);
          if (generationRef.current === startedGeneration) {
            setLoadingDirs((prev) => {
              if (!prev.has(normalized)) return prev;
              const next = new Set(prev);
              next.delete(normalized);
              return next;
            });
          }
        });
    },
    [project],
  );

  if (target && tree && target !== appliedTarget) {
    const relative = projectRelativePath(tree.root, target.path);
    setAppliedTarget(target);
    if (relative) {
      setTabs((old) => openFileTab(old, relative, true));
      setActive(relative);
      setMode(
        !target.line && supportsFilePreview(relative) ? "preview" : "source",
      );
    }
  }

  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    getProjectFile(project, active, controller.signal)
      .then((data) => {
        setFile(data);
        setFileFailure(null);
      })
      .catch((e: Error) => {
        if (!controller.signal.aborted)
          setFileFailure({ path: active, message: e.message });
      });
    const language = languages.find((l) =>
      l.extensions.includes(active.split(".").at(-1) ?? ""),
    );
    void Promise.resolve(language?.load())
      .then((support) => {
        if (!controller.signal.aborted) setExtensions(support ? [support] : []);
      })
      .catch(() => {
        if (!controller.signal.aborted) setExtensions([]);
      });
    return () => controller.abort();
  }, [project, active, revision, refreshKey]);

  useEffect(() => {
    if (
      !visible ||
      !active ||
      !supportsFilePreview(active) ||
      mode !== "preview"
    )
      return;
    const controller = new AbortController();
    mintFilePreview(project, active, controller.signal)
      .then((data) => {
        setPreview({ path: active, url: data.url });
        setPreviewFailure(null);
      })
      .catch((e: Error) => {
        if (!controller.signal.aborted)
          setPreviewFailure({ path: active, message: e.message });
      });
    return () => controller.abort();
  }, [project, active, mode, revision, refreshKey, visible]);

  // Only render responses for the selected path. A previous file's content
  // must never flash while the next request is in flight.
  const current = file?.path === active ? file : null;
  const applyNavigation = useCallback(
    (view: EditorView) => {
      if (
        !appliedTarget?.line ||
        !tree ||
        !active ||
        appliedNavigation.current === appliedTarget ||
        projectRelativePath(tree.root, appliedTarget.path) !== active
      )
        return false;
      const pos = view.state.doc.line(
        Math.min(appliedTarget.line, view.state.doc.lines),
      ).from;
      view.dispatch({
        selection: { anchor: pos },
        effects: EditorView.scrollIntoView(pos, { y: "center" }),
      });
      appliedNavigation.current = appliedTarget;
      return true;
    },
    [active, appliedTarget, tree],
  );
  useEffect(() => {
    const view = editorRef.current?.view;
    if (view && current) applyNavigation(view);
  }, [applyNavigation, current]);
  useEffect(() => () => scrollCleanup.current?.(), []);
  useEffect(() => {
    if (!active || mode !== "source") {
      scrollCleanup.current?.();
      scrollCleanup.current = null;
    }
  }, [active, mode]);
  const refresh = () => {
    setLoading(true);
    setRevision((v) => v + 1);
  };
  const closeTab = (path: string) => {
    const next = tabs.filter((tab) => tab.path !== path);
    setTabs(next);
    if (active === path) {
      const last = next.at(-1);
      setActive(last?.path ?? null);
      setMode(supportsFilePreview(last?.path ?? "") ? "preview" : "source");
    }
  };
  const freshPreview = preview?.path === active ? preview.url : null;
  const previewError =
    previewFailure?.path === active ? previewFailure.message : null;
  const fileError = fileFailure?.path === active ? fileFailure.message : null;

  return (
    <aside
      className="files-workspace"
      aria-label={t("filesTitle")}
      data-testid="file-workspace"
    >
      <header className="files-head">
        <button
          className={`icon-btn sm${treeVisible ? " on" : ""}`}
          title={t("filesTree")}
          aria-label={t("filesTree")}
          aria-pressed={treeVisible}
          onClick={() => setTreeVisible((v) => !v)}
        >
          <FolderTree />
        </button>
        <span className="files-project" title={tree?.root}>
          {project}
        </span>
        <button
          className="icon-btn sm"
          title={t("filesRefresh")}
          aria-label={t("filesRefresh")}
          aria-busy={loading || loadingDirs.size > 0}
          onClick={refresh}
        >
          <RefreshCw
            className={loading || loadingDirs.size > 0 ? "ctx-spin" : ""}
          />
        </button>
      </header>
      {treeError ? (
        <div className="files-error" role="alert">
          {treeError}
          <button className="btn ghost mini" onClick={refresh}>
            {t("retry")}
          </button>
        </div>
      ) : null}
      {treeState?.hardTruncated ? (
        <div className="files-notice">{t("filesTruncated")}</div>
      ) : (tree?.unloaded_dirs?.length ?? 0) > 0 ? (
        <div className="files-notice">{t("filesLazyHint")}</div>
      ) : null}
      {/* Kept mounted while hidden: a hidden split must not hit-test (its
          collapsed (0,0) rects would claim the resize cursor, see
          `WorkspaceLayout`). */}
      <Group orientation="horizontal" className="files-body" disabled={!visible}>
        {treeVisible ? (
          <>
            <Panel id="file-tree" defaultSize="32%" minSize="130px">
              <div className="files-tree" data-testid="project-file-tree">
                {treeState ? (
                  <ProjectTree
                    key={project}
                    data={treeState.data}
                    generation={treeState.generation}
                    project={project}
                    active={active}
                    open={open}
                    onLoadDir={loadDir}
                  />
                ) : (
                  <div className="files-empty">
                    {loading ? t("filesLoading") : t("filesEmpty")}
                  </div>
                )}
              </div>
            </Panel>
            <Separator className="workspace-separator" />
          </>
        ) : null}
        <Panel id="file-reader" minSize="180px">
          <div className="files-reader">
            <div
              className="files-tabs"
              role="tablist"
              aria-label={t("filesOpenTabs")}
            >
              {tabs.map((tab) => (
                <div
                  className={`files-tab${tab.path === active ? " active" : ""}${tab.pinned ? " pinned" : ""}`}
                  key={tab.path}
                >
                  <button
                    role="tab"
                    aria-selected={tab.path === active}
                    title={tab.path}
                    onClick={() => open(tab.path)}
                    onDoubleClick={() => open(tab.path, true)}
                  >
                    {tab.path.split("/").at(-1)}
                  </button>
                  <button
                    className="files-tab-action"
                    aria-label={`${t("filesCloseTab")} ${tab.path}`}
                    onClick={() => closeTab(tab.path)}
                  >
                    <X size={12} />
                  </button>
                </div>
              ))}
            </div>
            {active ? (
              <>
                <div className="files-filebar">
                  <span title={active}>{active}</span>
                  <button
                    className="icon-btn sm"
                    title={copied ? t("filesCopied") : t("filesCopyPath")}
                    aria-label={t("filesCopyPath")}
                    onClick={() => {
                      void copyText(active).then((ok) => {
                        if (!ok) return;
                        setCopied(true);
                        setTimeout(() => setCopied(false), 1200);
                      });
                    }}
                  >
                    <Files />
                  </button>
                  <button
                    className="icon-btn sm"
                    title={t("filesPin")}
                    aria-label={t("filesPin")}
                    onClick={() => open(active, true)}
                  >
                    <Pin />
                  </button>
                </div>
                {canPreview ? (
                  <div className="files-modes">
                    <button
                      className={`tab${mode === "preview" ? " active" : ""}`}
                      onClick={() => setMode("preview")}
                    >
                      {t("filesPreview")}
                    </button>
                    <button
                      className={`tab${mode === "source" ? " active" : ""}`}
                      onClick={() => setMode("source")}
                    >
                      {t("filesSource")}
                    </button>
                    <div className="files-share">
                      <button
                        type="button"
                        className="files-share-action"
                        title={t("filesShareHint")}
                        onClick={() => void copyShareLink(active)}
                      >
                        <Link2 size={14} />
                        <span aria-live="polite">
                          {shareCopied
                            ? t(shareCopied.ok ? "filesCopied" : "filesShareFailed")
                            : t("filesShare")}
                        </span>
                      </button>
                      {freshPreview ? (
                        <a
                          className="files-share-action"
                          href={freshPreview}
                          target="_blank"
                          rel="noopener noreferrer"
                          title={`${t("filesNewTab")} · ${t("filesShareHint")}`}
                          onClick={(event) => openShared(event, active)}
                          onAuxClick={(event) => openShared(event, active)}
                        >
                          <ExternalLink size={14} />
                          {t("filesNewTab")}
                        </a>
                      ) : null}
                    </div>
                  </div>
                ) : null}
                {mode === "preview" && canPreview ? (
                  previewError ? (
                    <div role="alert" className="files-error">
                      {previewError}
                    </div>
                  ) : freshPreview && visible ? (
                    <iframe
                      key={`${freshPreview}:${revision}`}
                      className="files-preview"
                      title={`${t("filesPreview")} ${active}`}
                      src={freshPreview}
                      sandbox="allow-scripts"
                      referrerPolicy="no-referrer"
                    />
                  ) : (
                    <div className="files-empty">{t("filesLoading")}</div>
                  )
                ) : fileError ? (
                  <div role="alert" className="files-error">
                    {fileError}
                  </div>
                ) : current ? (
                  current.binary ? (
                    <div className="files-empty">{t("filesBinary")}</div>
                  ) : (
                    <CodeMirror
                      key={active}
                      ref={editorRef}
                      value={current.content ?? ""}
                      height="100%"
                      theme={
                        document.documentElement.classList.contains("dark")
                          ? "dark"
                          : "light"
                      }
                      readOnly
                      editable={false}
                      extensions={readerExtensions}
                      basicSetup={{
                        searchKeymap: true,
                        foldGutter: true,
                        highlightActiveLine: false,
                        highlightActiveLineGutter: false,
                      }}
                      onCreateEditor={(view) => {
                        scrollCleanup.current?.();
                        const saveScroll = () => {
                          if (
                            view.scrollDOM.isConnected &&
                            view.scrollDOM.clientHeight > 0
                          )
                            scrollPositions.current.set(
                              active,
                              view.scrollDOM.scrollTop,
                            );
                        };
                        view.scrollDOM.addEventListener(
                          "scroll",
                          saveScroll,
                          { passive: true },
                        );
                        scrollCleanup.current = () =>
                          view.scrollDOM.removeEventListener(
                            "scroll",
                            saveScroll,
                          );
                        if (!applyNavigation(view)) {
                          const savedTop =
                            scrollPositions.current.get(active) ?? 0;
                          // Restore after CodeMirror measures actual line heights;
                          // restoring against its estimates shifts small scrolls.
                          view.requestMeasure({
                            read: () => savedTop,
                            write: (top) => {
                              view.scrollDOM.scrollTop = top;
                            },
                          });
                        }
                      }}
                    />
                  )
                ) : (
                  <div className="files-empty">{t("filesLoading")}</div>
                )}
              </>
            ) : (
              <div className="files-empty">
                <FolderTree size={28} />
                <span>{t("filesChoose")}</span>
                <small>{t("filesChooseHint")}</small>
              </div>
            )}
          </div>
        </Panel>
      </Group>
    </aside>
  );
}
