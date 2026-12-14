# Telegram, Slack & Lark

**English** · [简体中文](zh-CN/chat-apps.md)

Steer your coding agents from your phone with zero public URLs, domains, or webhooks. All setup happens inside the Web Console under **Settings → Access**.

---

## 1. Connect a Chat App

### Telegram
1. Create a bot via `@BotFather` and copy the bot token.
2. Paste it in **Settings → Access → Telegram** and save.
3. DM your bot once to bind your chat.

### Slack (one thread per session)
Every agent session lives in its own native Slack thread so parallel tasks never collide.
1. In **Settings → Access → Slack**, create the app using the prefilled **App Manifest**.
2. Paste your **Bot Token** (`xoxb-…`) and **App-Level Token** (`xapp-…`) and save.
3. DM your bot, then click your detected member ID to allow yourself.

### Lark / Feishu
1. Create an app on Feishu (CN) or Lark (international) with **WebSocket long connection** enabled.
2. In **Settings → Access → Lark / Feishu**, select the region, paste **App ID** and **App Secret**, and save.
3. DM or `@mention` the bot once, then click **Discover `open_id`** to allow yourself.

---

## 2. Everyday Commands

Plain text, screenshots, and files go straight to your active session. Native agent commands (`/compact`, `/clear`, etc.) pass through directly.

| Command | Action |
| :--- | :--- |
| `/new [vendor]` | Start a new session (e.g. `/new codex`) |
| `/new [vendor] hitl` | Start with tap-to-approve prompts before edits or shell commands |
| `/sessions` | List sessions in the current project |
| `/use <id>` | Switch to another session |
| `/model [id] [effort]` | Switch the session's model (and effort) live; bare `/model` opens the agent's own picker |
| `/cd <project>` | Switch active project |

---

See also: [Quickstart & Web Console](quickstart.md) · [Multi-Agent & MCP](multi-agent.md)
