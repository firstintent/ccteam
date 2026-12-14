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

Open the login URL printed in your terminal from any desktop or mobile browser. *(If you run `ccteam daemon start` inside a repo, it registers that repo automatically too.)*

---

## 2. Web Console

- **Projects & Sessions:** Click **+ New project…** on Home to add any local directory. Pick a CLI and model, paste screenshots or files, and chat. Switch a running session's model or effort from the same model menu (it sends `/model`, as in chat apps). Click any past session in the sidebar to resume it with full context.
- **Files:** Open the right-side file browser to read source files or preview Markdown / HTML beside your chat.
- **Team:** Watch live cross-agent delegation trees, active models, and daily spend; click any node to open its chat.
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
