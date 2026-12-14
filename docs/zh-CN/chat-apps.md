# Telegram、Slack 与飞书

[English](../chat-apps.md) · **简体中文**

在手机上直接操控编程 Agent，无需公网 IP、域名或 Webhook。所有配置均在 Web 控制台 **设置 → 接入（Settings → Access）** 中完成。

---

## 1. 接入聊天软件

### Telegram
1. 在 Telegram 找 `@BotFather` 创建机器人并复制 Bot Token。
2. 粘贴到 **设置 → 接入 → Telegram** 保存。
3. 私聊机器人一次完成绑定。

### Slack（每会话独立线程）
在 Slack 中，每个 Agent 会话自动拥有独立线程，并行任务互不串台。
1. 在 **设置 → 接入 → Slack** 使用预填好的 **App Manifest** 创建应用。
2. 粘贴 **Bot Token**（`xoxb-…`）和 **App-Level Token**（`xapp-…`）并保存。
3. 私聊机器人一次，点击页面捕获到的成员 ID 放行。

### 飞书 / Lark
1. 在飞书（国内版）或 Lark（国际版）开放平台创建应用并开启**长连接（WebSocket）**。
2. 在 **设置 → 接入 → 飞书 / Lark** 选择区域，填入 **App ID** 与 **App Secret** 保存。
3. 私聊或 `@` 机器人一次，点 **发现 `open_id`** 放行。

---

## 2. 常用指令

直接发文字、截图或文件都会转给当前会话；Agent 原生斜杠命令（如 `/compact`、`/clear`）原样透传。

| 指令 | 作用 |
| :--- | :--- |
| `/new [vendor]` | 新建会话（如 `/new codex`） |
| `/new [vendor] hitl` | 开启手机端工具审批（执行改文件或命令前弹窗确认） |
| `/sessions` | 查看当前项目的会话 |
| `/use <id>` | 切换会话 |
| `/model [id] [effort]` | 即时切换当前会话的模型（及思考强度）；只发 `/model` 弹出 Agent 自带的选单 |
| `/cd <project>` | 切换项目 |

---

相关文档：[快速上手与 Web 控制台](quickstart.md) · [多 Agent 协作与 MCP](multi-agent.md)
