/// <reference types="vitest/config" />
// V0.3.2 F53 — vite config for the ccteam-web SPA bundle.
//
// `base: "/app/"` keeps bundled asset URLs aligned with the new
// rust-embed mount point (`/assets/spa/...` paths under `/app/...`).
// The dev / preview proxy sends the API + SSE + screenshot + WS surface to
// the daemon: by default the loopback port `ccteam web` binds (see
// `crates/ccteam-web/src/lib.rs::ServeOpts::default`), or `CCTEAM_WEB_PROXY`.
//
// The daemon refuses browser writes and WebSocket upgrades whose `Origin` is
// not the host they address (#252). `changeOrigin` rewrites only `Host`, so
// a page served by this dev server reaches the daemon as a foreign origin;
// the proxy re-labels exactly that one origin (its own) as the daemon's —
// and only while it is addressed as localhost or an IP address. Vite checks
// `Host` on plain requests but not on proxied WebSocket upgrades, so under
// DNS rebinding (`evil.example` → 127.0.0.1) Origin and Host would both say
// evil.example: that pair is passed through and the daemon refuses it, like
// any other foreign origin.

import { defineConfig, type ProxyOptions } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const CCTEAM_WEB = process.env.CCTEAM_WEB_PROXY ?? "http://127.0.0.1:7331";

interface ProxiedRequest {
  getHeader(name: string): unknown;
  setHeader(name: string, value: string): void;
}

/** `localhost` or an IP literal (with or without a port) — names DNS
 *  rebinding cannot borrow. */
function isLocalOrIpHost(authority: string): boolean {
  let hostname: string;
  try {
    hostname = new URL(`http://${authority}`).hostname;
  } catch {
    return false;
  }
  return (
    hostname === "localhost" ||
    /^\d{1,3}(?:\.\d{1,3}){3}$/.test(hostname) ||
    (hostname.startsWith("[") && hostname.endsWith("]"))
  );
}

/** Rewrite `Origin` to the daemon's when the browser page is this proxy's
 *  own (its origin host = the `Host` it addressed) and that host is
 *  localhost or an IP address. */
export function relabelOwnOrigin(proxyReq: ProxiedRequest, incomingHost: string | undefined, target: string): void {
  const origin = proxyReq.getHeader("origin");
  if (typeof origin !== "string" || !incomingHost || !isLocalOrIpHost(incomingHost)) return;
  let host: string;
  try {
    host = new URL(origin).host;
  } catch {
    return;
  }
  if (host === incomingHost) proxyReq.setHeader("origin", new URL(target).origin);
}

export function daemonProxy(target: string, extra: ProxyOptions = {}): ProxyOptions {
  return {
    target,
    changeOrigin: true,
    configure: (proxy) => {
      proxy.on("proxyReq", (proxyReq, req) => relabelOwnOrigin(proxyReq, req.headers.host, target));
      proxy.on("proxyReqWs", (proxyReq, req) => relabelOwnOrigin(proxyReq, req.headers.host, target));
    },
    ...extra,
  };
}

const proxy = {
  "/api": daemonProxy(CCTEAM_WEB),
  "/sse": daemonProxy(CCTEAM_WEB, { ws: false }),
  "/screenshot": daemonProxy(CCTEAM_WEB),
  "/ws": daemonProxy(CCTEAM_WEB, { ws: true }),
  "/s/": daemonProxy(CCTEAM_WEB),
};

export default defineConfig({
  base: "/app/",
  plugins: [react(), tailwindcss()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
  },
  server: { proxy },
  preview: { proxy },
  // Vitest unit tests live alongside source as `*.test.ts(x)`. Playwright
  // suites under `tests/` use the same `.spec.ts` extension Playwright
  // expects but aren't valid vitest tests, so we explicitly exclude them.
  test: {
    include: ["src/**/*.{test,spec}.{ts,tsx}"],
    exclude: ["tests/**", "node_modules/**", "dist/**"],
  },
});
