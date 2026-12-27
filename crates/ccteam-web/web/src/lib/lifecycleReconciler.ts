import { retryDelayMs } from "./retryBackoff";

export interface LifecycleReconcilerEnvironment {
  setTimer(callback: () => void, delayMs: number): ReturnType<typeof setTimeout>;
  clearTimer(timer: ReturnType<typeof setTimeout>): void;
  random?(): number;
  isHidden?(): boolean;
  onVisibilityChange?(callback: () => void): () => void;
}

export interface LifecycleReconciler {
  enqueue(slug: string | undefined): void;
  setVisibilityRefreshSlugs(slugs: Iterable<string>): void;
  stop(): void;
}

interface SequencedLifecycleEvent {
  seq?: number;
  kind: string;
  slug?: string;
  relation?: string;
}

/** Whether a frame means a project's session lists are out of date: a session
 *  changed its lifecycle, or one was just hired by another session (which no
 *  page asked for, so nothing else would tell the rail it exists). */
export function changesSessionLists(event: Pick<SequencedLifecycleEvent, "kind" | "relation">): boolean {
  return event.kind === "session_lifecycle" || (event.kind === "delegation" && event.relation === "spawned");
}

/** Enqueue only list-changing frames newer than the caller's numeric watermark.
 * Object identity is intentionally irrelevant because the source is a bounded
 * ring whose retained entries may be reconstructed after an overflow. */
export function enqueueUnseenLifecycleEvents(
  events: readonly SequencedLifecycleEvent[],
  lastConsumedSeq: number,
  enqueue: (slug: string | undefined) => void,
): number {
  let nextConsumedSeq = lastConsumedSeq;
  for (const event of events) {
    if (event.seq === undefined || event.seq <= nextConsumedSeq) continue;
    nextConsumedSeq = Math.max(nextConsumedSeq, event.seq);
    if (changesSessionLists(event)) enqueue(event.slug);
  }
  return nextConsumedSeq;
}

const defaultEnvironment: LifecycleReconcilerEnvironment = {
  setTimer: (callback, delayMs) => setTimeout(callback, delayMs),
  clearTimer: (timer) => clearTimeout(timer),
  random: () => Math.random(),
  isHidden: () => typeof document !== "undefined" && document.hidden,
  onVisibilityChange: (callback) => {
    if (typeof document === "undefined") return () => {};
    document.addEventListener("visibilitychange", callback);
    return () => document.removeEventListener("visibilitychange", callback);
  },
};

/** Collect lifecycle frames for a short window and reconcile each named
 * project once. Failed slugs retry independently with jittered backoff; hidden
 * tabs hold their pending slugs until one visible-state debounce.
 * The API accepts only a slug callback, so it has no path that can refresh
 * `/projects` or fan out across unrelated projects. */
export function createLifecycleReconciler(
  reconcileSlug: (slug: string) => void | Promise<void>,
  delayMs: number = 150,
  env: LifecycleReconcilerEnvironment = defaultEnvironment,
): LifecycleReconciler {
  const pending = new Set<string>();
  const active = new Set<string>();
  const visibilityRefreshSlugs = new Set<string>();
  const failures = new Map<string, number>();
  const retryTimers = new Map<string, ReturnType<typeof setTimeout>>();
  const isHidden = () => env.isHidden?.() ?? false;
  const random = () => env.random?.() ?? Math.random();
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;
  let stopped = false;

  const scheduleDebounce = (): void => {
    if (stopped || isHidden() || pending.size === 0 || debounceTimer !== null) return;
    debounceTimer = env.setTimer(flush, delayMs);
  };

  const scheduleRetry = (slug: string): void => {
    if (stopped) return;
    if (isHidden()) {
      pending.add(slug);
      return;
    }
    const delay = retryDelayMs(failures.get(slug) ?? 1, random());
    const timer = env.setTimer(() => {
      retryTimers.delete(slug);
      attempt(slug);
    }, delay);
    retryTimers.set(slug, timer);
  };

  const attempt = (slug: string): void => {
    if (stopped) return;
    if (isHidden()) {
      pending.add(slug);
      return;
    }
    if (active.has(slug) || retryTimers.has(slug)) {
      pending.add(slug);
      return;
    }
    active.add(slug);
    let result: void | Promise<void>;
    try {
      result = reconcileSlug(slug);
    } catch (error) {
      result = Promise.reject(error);
    }
    void Promise.resolve(result).then(
      () => {
        active.delete(slug);
        failures.delete(slug);
        if (pending.has(slug)) scheduleDebounce();
      },
      () => {
        active.delete(slug);
        pending.delete(slug);
        failures.set(slug, (failures.get(slug) ?? 0) + 1);
        scheduleRetry(slug);
      },
    );
  };

  const flush = (): void => {
    debounceTimer = null;
    const slugs = [...pending];
    pending.clear();
    for (const slug of slugs) attempt(slug);
  };

  const removeVisibility = env.onVisibilityChange?.(() => {
    if (isHidden()) {
      if (debounceTimer !== null) env.clearTimer(debounceTimer);
      debounceTimer = null;
      for (const [slug, timer] of retryTimers) {
        env.clearTimer(timer);
        pending.add(slug);
      }
      retryTimers.clear();
      return;
    }
    // The SSE stream may have disconnected while hidden. Add every registered
    // project to the SAME per-slug debounce window as retained lifecycle
    // frames, filling that replay gap without a global projects refresh.
    for (const slug of visibilityRefreshSlugs) pending.add(slug);
    scheduleDebounce();
  });

  return {
    enqueue: (slug) => {
      if (!slug || stopped) return;
      if (retryTimers.has(slug)) return;
      pending.add(slug);
      if (active.has(slug)) return;
      scheduleDebounce();
    },
    setVisibilityRefreshSlugs: (slugs) => {
      visibilityRefreshSlugs.clear();
      for (const slug of slugs) visibilityRefreshSlugs.add(slug);
    },
    stop: () => {
      stopped = true;
      pending.clear();
      visibilityRefreshSlugs.clear();
      if (debounceTimer !== null) env.clearTimer(debounceTimer);
      debounceTimer = null;
      for (const timer of retryTimers.values()) env.clearTimer(timer);
      retryTimers.clear();
      removeVisibility?.();
    },
  };
}
