# Multi-Agent & MCP

**English** · [简体中文](zh-CN/multi-agent.md)

Let one coding agent hire, follow up with, and review another on the same repo — from the Web Console, chat apps, or your own terminal.

---

## 1. Everyday Workflows

Pick a one-click **Quick Start** template on the Web Console **Home** page, or ask naturally in chat:

- **Cross-Review:** *"Have Codex implement pagination on `/api/items` with tests. When it finishes, review the diff yourself and list any bugs."*
- **Research + Build:** *"Ask Grok to check community workarounds while Codex prototypes the fix, then combine and verify."*
- **Parallel Solve:** *"Send this bug to Claude and Codex in parallel to investigate independently, then compare and apply the best fix."*

In Web and IM sessions, completion results are pushed back to the lead automatically, and the live delegation tree appears under **Team** (click any child node to watch or step in).

---

## 2. Terminal MCP (Zero Manual Setup)

`ccteam daemon start` automatically registers its MCP endpoint (`POST http://127.0.0.1:7331/mcp`) into installed CLIs (`claude`, `codex`, `grok`, `opencode`, `kimi`, `agy`).

Inside a terminal session you started manually, simply name the project on your first request:

> *"In project `my-app`, hire Codex to write the migration and tests, then review the diff."*

For an agent on another machine, generate an [access token](quickstart.md#2-web-console) and paste the MCP config that comes with it.

---

## 3. Core MCP Tools

| Tool | What it does | Key parameters |
| :--- | :--- | :--- |
| `agent` | Hire a new agent (omit `sid`) or follow up on an existing one (`sid`) | `task`, `sid`, `vendor`, `model`, `effort`, `wait`, `project` |
| `agent_read` | List reachable sessions (no `sid`) or read a session's replies (`sid`) | `sid`, `n`, `since`, `wait` |
| `agent_stop` | Stop a delegated child process while keeping its transcript | `sid` |
| `status` | Check available agents and 24-hour spend | `detail` (`brief` \| `models` \| `vendors` \| `usage` \| `full`) |
| `chat_send_file` | Send a local file or image back to your bound chat | `path`, `caption` |

*(Managed Web/IM sessions receive completion pushes automatically; hand-started terminal sessions pass `project` once and use `wait` on `agent` or `agent_read`.)*

---

## 4. Across Projects

A session can work with sessions in your **other projects**, too. Ask it by session id or project name:

> *"Read what `s2030` concluded."* · *"List the sessions in project `my-api`, then ask `s2041` to update the client."*

- **Reading is on by default.** Turn it off per project if you want one kept separate.
- **Sending needs your permission.** In the Web Console, open **Settings → Access → Between projects**, pick the project that should receive messages, and tick the projects allowed to send to it. It takes effect right away and works in that one direction only.
- Hiring and stopping agents stay within a session's own project. A client you started by hand in a terminal stays in the project it named.
- Projects of different users never see each other.

---

See also: [Quickstart & Web Console](quickstart.md) · [Telegram, Slack & Lark](chat-apps.md)
