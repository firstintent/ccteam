# Quickstart & Web Console

**English** · [简体中文](zh-CN/quickstart.md)

Start the daemon once, then run everything from your browser.

---

## 1. Install & Start

Requires macOS, Linux, or Windows (WSL2) and at least one supported coding CLI (`claude`, `codex`, `grok`, `opencode`, `kimi`, `agy`, `pi`, or `dsh`) signed in.

```bash
curl -sSL https://raw.githubusercontent.com/firstintent/ccteam/main/install.sh | sh
ccteam daemon start
```

Open the login URL printed in your terminal from any desktop or mobile browser.

---

## 2. Web Console

- **Projects & Sessions:** Click **+ New project…** on Home to add any local directory. Pick a CLI and model, paste screenshots or files, and chat. Switch a running session's model or effort from the same model menu (it sends `/model`, as in chat apps). Click any past session in the sidebar to resume it with full context.
- **Right workspace:** Files, Session info and Terminal open as tabs beside your chat. Drag to resize, maximize, or collapse; your layout and open tabs are remembered per project, and switching sessions keeps them.
- **Session info:** what the session is doing right now and in its own words; model, directory, git state, context window, account quota and cost; Claude Code's running subagents, workflows (phase by phase) and background commands; the child sessions it hired, each one click away; what fills the context window; and the CLI version, permission mode, MCP servers and resume ID. It updates by itself while work is running.
- **Files:** Read source files or preview Markdown / HTML from the project tree. **Copy share link** gives a short link to a preview, and **Open in new tab** opens the same link: anyone can open it for 24 hours, and signed-in ccteam users can open it at any time. To revoke one, delete its record, `~/.ccteam/secrets/file-shares/<id>.json`.
- **Terminal:** A real shell in the project directory (local projects only). Open it from the **Terminal** button or with `Ctrl+\``; `+` adds more tabs, double-click renames, `×` ends the shell. Shells keep running while you switch tabs, sessions or projects, and for 5 minutes after the last browser page disconnects. If the same terminal is open in two pages, one types and the other can take over. Terminals are **off by default** — enable them in `~/.ccteam/config.yaml` with `terminal: { enabled: true }` (applies without a restart; requires the web token, so they are unavailable on an auth-less loopback bind). Each signed-in user sees only their own terminals; a shell runs as the daemon's OS user and can read anything that user can.
- **Team:** Watch live cross-agent delegation trees, active models, and daily spend; click any node to open its chat.
- **Settings → Access → Access tokens:** Generate a token for a program or an external agent. The same token calls the REST API (reference at `/api/docs`) and connects over MCP; choose one project or all of yours, and revoke it any time. It cannot sign in or change configuration — your login token is the only one that can, so keep that one out of programs. A token limits what the caller can ask ccteam to do, not what an agent it starts can read on this machine.
- **Settings → Ops:** Check daemon health, daily spend, subscription quota (Claude, Codex, Kimi), and one-click install or update supported CLIs.

---

## 3. Daemon Lifecycle & Uninstall

```bash
ccteam daemon start     # start in background (prints Web Console login URL)
ccteam daemon status    # check running state and version
ccteam daemon restart   # restart the daemon
ccteam daemon stop      # stop the daemon (sessions stay intact)
ccteam update           # upgrade and restart gracefully
```

Uninstall (keeps `~/.ccteam`):

```bash
curl -sSL https://raw.githubusercontent.com/firstintent/ccteam/main/install.sh | sh -s -- --uninstall
```

---

Next: [Telegram, Slack & Lark](chat-apps.md) · [Multi-Agent & MCP](multi-agent.md)
