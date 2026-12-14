<p align="center">
  <img src="./assets/logo.svg" width="84" height="84" alt="ccteam logo" />
</p>

<h1 align="center">ccteam</h1>

<p align="center">
  <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">Control all your coding agents from any browser or chat app — and let them work as a team.</p>

<p align="center">
  <a href="docs/quickstart.md"><strong>Quickstart</strong></a> ·
  <a href="docs/chat-apps.md">Telegram / Slack / Lark</a> ·
  <a href="docs/multi-agent.md">Multi-Agent & MCP</a>
</p>

<!-- TODO: add hero screenshot (Web Console + Team tree next to Telegram/Slack) -->

**ccteam** is a single-binary local daemon with a built-in **Web Console** and native **Telegram, Slack, and Lark / Feishu** bridges. It connects the coding CLIs already on your machine — **Claude Code, Codex, Grok, OpenCode, Kimi, Antigravity, Pi, and DSH** — using your own subscriptions.

No new IDE to switch to. No mobile app to install. No wrapper LLM or prompt injection.

## What you get

- **One Web Console for desktop & phone.** Add projects, run or resume sessions on any CLI, browse project files and open project terminals (off by default) in the right-side workspace, and monitor live progress, delegation trees, and spend in your browser.
- **Chat from Telegram, Slack, or Lark.** Set up in the Web UI with no public URL or webhooks. Send tasks and screenshots from your phone, receive files back, and approve sensitive tool calls on the go. (On Slack, every session gets its own thread.)
- **Agents that hire other agents.** Ask one agent to delegate work to another on the same repo — e.g. Codex implements with tests, Claude reviews the diff — and results return automatically. Works from your normal terminal CLIs too.
- **Sessions that stay alive.** Every session keeps a durable ID and transcript across restarts, sleeping when idle and resuming with full context on your next message.

## Get Started

Requires macOS, Linux, or Windows (WSL2), plus at least one supported coding CLI signed in.

```bash
curl -sSL https://raw.githubusercontent.com/firstintent/ccteam/main/install.sh | sh
ccteam daemon start
```

Open the login URL printed in your terminal (on desktop or phone). Add projects, install or update CLIs, and connect Telegram, Slack, or Lark directly inside the Web Console.

Then pick a project and ask naturally:

> *"Ask Codex to implement pagination on `/api/items` with tests. When it finishes, review the diff yourself and flag any edge cases."*

*(Running `ccteam daemon start` inside a repo also registers it automatically. Run `ccteam update` to upgrade or `ccteam daemon stop` to stop the daemon.)*

## Guides

- [Quickstart & Web Console](docs/quickstart.md) — install, Web UI basics, and daemon management
- [Telegram, Slack & Lark](docs/chat-apps.md) — connect chat apps in the Web UI and daily commands
- [Multi-Agent & MCP](docs/multi-agent.md) — cross-agent workflows and core MCP tools

## License

[MIT](LICENSE)
