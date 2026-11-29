# 多 Agent 协作与 MCP

[English](../multi-agent.md) · **简体中文**

让一个编程 Agent 在同一仓库里雇佣、追问和评审另一个 Agent——在 Web 控制台、聊天软件或你平时的终端里都能用。

---

## 1. 高频协作场景

直接点 Web 控制台 **首页（Home）** 的一键 **快速开始** 模板，或在对话里自然语言安排：

- **交叉评审：** *「让 Codex 给 `/api/items` 实现分页并补齐测试；完工后你自己独立评审 diff，列出所有隐患。」*
- **调研 + 开发：** *「让 Grok 查社区最新方案，同时让 Codex 写修复原型，汇总后你来验收。」*
- **并行求解：** *「把这个问题同时派给 Claude 和 Codex 独立排查，对比择优落地。」*

在 Web 与 IM 会话中，子 Agent 完工后结果会自动推回主会话，并在 **团队（Team）** 页面实时展示委派树（点击任意子节点即可围观或插话）。

---

## 2. 终端自动接入 MCP（零手动配置）

`ccteam daemon start` 会自动把 MCP（`POST http://127.0.0.1:7331/mcp`）注册到本机已装的 CLI（`claude`、`codex`、`grok`、`opencode`、`kimi`、`agy`）。

在你自己手动开的终端里，首次派活时提一句项目名即可：

> *「在项目 `my-app` 里，雇一个 Codex 写好迁移脚本和测试，完成后你来审 diff。」*

---

## 3. 核心 MCP 工具

| 工具 | 作用 | 常用参数 |
| :--- | :--- | :--- |
| `agent` | 雇佣新 Agent（不传 `sid`）或给已有会话继续派活（传 `sid`） | `task`、`sid`、`vendor`、`model`、`effort`、`wait`、`project` |
| `agent_read` | 列出可达会话（不传 `sid`）或读取指定会话回复（传 `sid`） | `sid`、`n`、`since`、`wait` |
| `agent_stop` | 停止派出的子会话进程，保留对话记录 | `sid` |
| `status` | 查看本机可用 Agent 与近 24 小时花费 | `detail`（`brief` \| `models` \| `vendors` \| `usage` \| `full`） |
| `chat_send_file` | 将本机文件或图片回传到当前聊天窗口 | `path`、`caption` |

*（Web / IM 受管会话自动推送完工结果；终端手起会话首次需传 `project`，并通过 `agent` 或 `agent_read` 的 `wait` 等待结果。）*

---

相关文档：[快速上手与 Web 控制台](quickstart.md) · [Telegram、Slack 与飞书](chat-apps.md)
