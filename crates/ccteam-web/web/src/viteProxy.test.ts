// The dev / preview proxy against the daemon's Origin guard (#252): a page
// served by this proxy must reach the daemon as the daemon's own origin —
// for plain requests and WebSocket upgrades alike — while any other origin
// is passed through untouched (and still refused by the daemon).

import { EventEmitter } from "node:events";
import { describe, expect, it } from "vitest";

import config, { daemonProxy, relabelOwnOrigin } from "../vite.config";

function fakeRequest(origin?: string) {
  const headers = new Map<string, string>(origin ? [["origin", origin]] : []);
  return {
    headers,
    getHeader: (name: string) => headers.get(name),
    setHeader: (name: string, value: string) => void headers.set(name, value),
  };
}

describe("dev proxy Origin relabel", () => {
  it("rewrites the proxy's own origin to the daemon's, leaves foreign and absent origins alone", () => {
    const own = fakeRequest("http://localhost:5173");
    relabelOwnOrigin(own, "localhost:5173", "http://127.0.0.1:7331");
    expect(own.headers.get("origin")).toBe("http://127.0.0.1:7331");

    const foreign = fakeRequest("https://evil.example");
    relabelOwnOrigin(foreign, "localhost:5173", "http://127.0.0.1:7331");
    expect(foreign.headers.get("origin")).toBe("https://evil.example");

    // DNS rebinding: Origin and Host agree, but on a borrowed name.
    const rebound = fakeRequest("http://evil.example:5173");
    relabelOwnOrigin(rebound, "evil.example:5173", "http://127.0.0.1:7331");
    expect(rebound.headers.get("origin")).toBe("http://evil.example:5173");
    // IP-literal hosts (a LAN dev server) are relabelled.
    for (const host of ["127.0.0.1:5173", "192.168.0.10:5173", "[::1]:5173", "localhost"]) {
      const lan = fakeRequest(`http://${host}`);
      relabelOwnOrigin(lan, host, "http://127.0.0.1:7331");
      expect(lan.headers.get("origin"), host).toBe("http://127.0.0.1:7331");
    }

    const none = fakeRequest();
    relabelOwnOrigin(none, "localhost:5173", "http://127.0.0.1:7331");
    expect(none.headers.has("origin")).toBe(false);
  });

  it("is wired for HTTP and WebSocket upgrades on every proxied route", () => {
    const proxies = (config as { server: { proxy: Record<string, ReturnType<typeof daemonProxy>> } }).server.proxy;
    for (const route of ["/api", "/ws"]) {
      const options = proxies[route]!;
      const proxy = new EventEmitter();
      options.configure?.(proxy as never, options);
      for (const event of ["proxyReq", "proxyReqWs"]) {
        const req = fakeRequest("http://localhost:5173");
        proxy.emit(event, req, { headers: { host: "localhost:5173" } });
        expect(req.headers.get("origin"), `${route} ${event}`).toBe(new URL(String(options.target)).origin);
      }
    }
  });
});
