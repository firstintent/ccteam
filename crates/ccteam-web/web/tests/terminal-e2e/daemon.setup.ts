// Global setup for the project-terminal suite (#251): a real `ccteam` daemon
// in a throwaway sandbox, plus `vite preview` of the freshly built SPA
// proxying to it.
//
// Isolation: the daemon gets HOME and CCTEAM_HOME inside the sandbox (never
// the user's), a fixed PATH and SHELL, terminals on, and a sandbox-only auth
// token. It must bind a non-loopback address — a loopback bind turns web auth
// off, and terminals require a signed-in identity — so it takes the first
// non-internal IPv4 of this machine (override: CCTEAM_TERM_E2E_HOST) on
// CCTEAM_TERM_E2E_DAEMON_PORT (default: the preview port + 1).
//
// Run:  npm run build && CCTEAM_BIN=<target>/debug/ccteam \
//       CCTEAM_WEB_TEST_PORT=<port> npx playwright test -c playwright.terminal.config.ts

import { spawn, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export interface TerminalE2E {
  token: string;
  sandbox: string;
  configPath: string;
  daemonUrl: string;
}

function bindHost(): string {
  if (process.env.CCTEAM_TERM_E2E_HOST) return process.env.CCTEAM_TERM_E2E_HOST;
  for (const addresses of Object.values(os.networkInterfaces())) {
    for (const address of addresses ?? []) {
      if (address.family === "IPv4" && !address.internal) return address.address;
    }
  }
  throw new Error("terminal e2e: no non-loopback IPv4 to bind (set CCTEAM_TERM_E2E_HOST)");
}

async function waitFor(check: () => Promise<boolean>, what: string, timeoutMs = 60_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await check().catch(() => false)) return;
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  throw new Error(`terminal e2e: timed out waiting for ${what}`);
}

/** The bash a terminal starts reads this: a plain prompt plus the OSC 7
 *  directory report a user's own shell setup would emit (ccteam injects
 *  nothing). */
const BASH_PROFILE = `PS1='$ '
__e2e_osc7() { printf '\\033]7;file://%s%s\\033\\\\' "\${HOSTNAME:-localhost}" "$PWD"; }
PROMPT_COMMAND=__e2e_osc7
`;

export default async function globalSetup(): Promise<() => Promise<void>> {
  const binary = process.env.CCTEAM_BIN;
  if (!binary || !fs.existsSync(binary)) {
    throw new Error("terminal e2e: set CCTEAM_BIN to the ccteam binary built from this checkout");
  }
  const previewPort = Number(process.env.CCTEAM_WEB_TEST_PORT ?? 4173);
  const daemonPort = Number(process.env.CCTEAM_TERM_E2E_DAEMON_PORT ?? previewPort + 1);
  const host = bindHost();
  const root = process.env.CCTEAM_TERM_E2E_TMP ?? os.tmpdir();
  const sandbox = fs.mkdtempSync(path.join(root, "ccteam-term-e2e-"));
  const home = path.join(sandbox, "home");
  const ccteamHome = path.join(home, ".ccteam");
  const realHome = os.homedir();
  if (home === realHome || ccteamHome.startsWith(path.join(realHome, ".ccteam"))) {
    throw new Error("terminal e2e: refusing to run against the real home");
  }
  fs.mkdirSync(path.join(ccteamHome, "secrets"), { recursive: true });
  const token = randomBytes(32).toString("hex");
  fs.writeFileSync(path.join(ccteamHome, "secrets", "web-token"), token, { mode: 0o600 });
  const configPath = path.join(ccteamHome, "config.yaml");
  fs.writeFileSync(configPath, "terminal:\n  enabled: true\n");
  fs.writeFileSync(path.join(home, ".bash_profile"), BASH_PROFILE);

  const env: NodeJS.ProcessEnv = {
    HOME: home,
    CCTEAM_HOME: ccteamHome,
    PATH: "/usr/local/bin:/usr/bin:/bin",
    SHELL: "/bin/bash",
    LANG: "C.UTF-8",
    TERM: "xterm-256color",
  };
  const projects = ["ccteam", "other"];
  for (const project of projects) {
    fs.mkdirSync(path.join(sandbox, "work", project), { recursive: true });
  }

  const children: ChildProcess[] = [];
  const log = fs.openSync(path.join(sandbox, "daemon.log"), "a");
  const daemon = spawn(
    binary,
    ["internal", "daemon-run", "--web-bind", `${host}:${daemonPort}`, "--dsh-web-bind", "off", "--no-imd", "--no-clipboard"],
    { env, stdio: ["ignore", log, log] },
  );
  children.push(daemon);
  const daemonUrl = `http://${host}:${daemonPort}`;
  await waitFor(async () => {
    const res = await fetch(`${daemonUrl}/api/v1/capabilities`, { headers: { Authorization: `Bearer ccteam:${token}` } });
    return res.ok && ((await res.json()) as { terminal?: { enabled?: boolean } }).terminal?.enabled === true;
  }, "the daemon");
  // Projects come into being through the API; the CLI has no creation verb.
  for (const project of projects) {
    const res = await fetch(`${daemonUrl}/api/v1/projects`, {
      method: "POST",
      headers: { Authorization: `Bearer ccteam:${token}`, "Content-Type": "application/json" },
      body: JSON.stringify({ slug: project, path: path.join(sandbox, "work", project) }),
    });
    if (res.status !== 201) {
      throw new Error(`terminal e2e: creating project ${project} failed: ${res.status} ${await res.text()}`);
    }
  }

  const vite = path.join(process.cwd(), "node_modules", ".bin", "vite");
  const preview = spawn(vite, ["preview", "--host", "127.0.0.1", "--port", String(previewPort), "--strictPort"], {
    env: { ...process.env, CCTEAM_WEB_PROXY: daemonUrl },
    stdio: ["ignore", log, log],
  });
  children.push(preview);
  await waitFor(async () => (await fetch(`http://127.0.0.1:${previewPort}/app/`)).ok, "vite preview");

  const info: TerminalE2E = { token, sandbox, configPath, daemonUrl };
  process.env.CCTEAM_TERM_E2E = JSON.stringify(info);

  return async () => {
    for (const child of children.reverse()) child.kill("SIGTERM");
    await new Promise((resolve) => setTimeout(resolve, 500));
    for (const child of children) if (child.exitCode === null) child.kill("SIGKILL");
    if (!process.env.CCTEAM_TERM_E2E_KEEP) fs.rmSync(sandbox, { recursive: true, force: true });
  };
}
