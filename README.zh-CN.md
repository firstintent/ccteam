<p align="center">
  <img src="./assets/logo.svg" width="84" height="84" alt="ccteam logo" />
</p>

<h1 align="center">ccteam</h1>

<p align="center">
  <a href="README.md">English</a> · <strong>简体中文</strong>
</p>

<p align="center">在浏览器或常用聊天软件里远程操控你所有的编程 Agent，并让它们组队协作。</p>

<p align="center">
  <a href="docs/zh-CN/quickstart.md"><strong>快速上手</strong></a> ·
  <a href="docs/zh-CN/chat-apps.md">Telegram / Slack / 飞书</a> ·
  <a href="docs/zh-CN/multi-agent.md">多 Agent 与 MCP</a>
</p>

<!-- TODO: 放一张首屏截图（左侧 Web 控制台 + 团队委派树，右侧 Telegram / Slack 手机端） -->

**ccteam** 是一个单二进制的本地后台守护进程，内置 **Web 控制台**与原生 **Telegram、Slack、飞书 / Lark** 通道，直接连接你本机已装的编程 CLI——**Claude Code、Codex、Grok、OpenCode、Kimi、Antigravity、Pi、DSH**——复用你自己的订阅。

不用换新 IDE，不用装手机 App，没有中介大模型，也不注入隐藏提示词。

## 核心能力

- **桌面与手机通用的 Web 控制台。** 在浏览器里管理项目、发起或续聊任意 CLI 会话，在右侧工作区浏览项目文件、打开项目终端（默认关闭，按需开启），并实时查看执行步骤、团队委派树与花费。
- **在 Telegram、Slack 或飞书里操控。** 在 Web 界面直接配置，无需公网域名或 Webhook。手机发任务、传截图、收文件，敏感操作随时一键审批。（Slack 中每个会话自动拥有独立线程。）
- **让 Agent 互相派活。** 在同一仓库里让一个 Agent 雇佣另一个干活——例如 Codex 写代码跑测试、Claude 独立评审 diff——完工结果自动回报。平时终端里的 CLI 同样支持。
- **重启不丢会话。** 每个会话都保留持久 ID 与完整历史，空闲自动休眠省内存，下次发消息透明续接上下文。

## 快速开始

支持 macOS、Linux、Windows（WSL2），本机登录至少一个支持的编程 CLI 即可。

```bash
curl -sSL https://raw.githubusercontent.com/firstintent/ccteam/main/install.sh | sh
ccteam daemon start
```

打开终端打印的登录链接（电脑或手机浏览器均可）。添加项目、管理 CLI、接入 Telegram / Slack / 飞书全部在 Web 控制台内完成。

选好项目后直接发消息：

> *「让 Codex 给 `/api/items` 实现分页并补齐测试；写完后你自己独立评审 diff，把边界风险列出来。」*

*（在某个仓库目录里运行 `ccteam daemon start` 也会顺手自动注册该仓库；日常升级用 `ccteam update`，停止用 `ccteam daemon stop`。）*

## 使用文档

- [快速上手与 Web 控制台](docs/zh-CN/quickstart.md) — 安装启动、Web 工作台与守护进程管理
- [Telegram、Slack 与飞书](docs/zh-CN/chat-apps.md) — 在 Web 界面接入聊天软件与日常指令
- [多 Agent 协作与 MCP](docs/zh-CN/multi-agent.md) — 跨 Agent 组队场景与核心 MCP 工具

## 许可协议

[MIT](LICENSE)
