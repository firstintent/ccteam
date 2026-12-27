# 快速上手与 Web 控制台

[English](../quickstart.md) · **简体中文**

启动一次守护进程，日常全部在浏览器里完成。

---

## 1. 安装与启动

支持 macOS、Linux、Windows（WSL2），并已登录至少一个编程 CLI（`claude`、`codex`、`grok`、`opencode`、`kimi`、`agy`、`pi` 或 `dsh`）。

```bash
curl -sSL https://raw.githubusercontent.com/firstintent/ccteam/main/install.sh | sh
ccteam daemon start
```

在电脑或手机浏览器打开终端打印的登录链接即可。

---

## 2. Web 控制台

- **项目与会话：** 在首页点 **＋ 新建项目…** 添加本地目录；选好 CLI 与模型，发送文字或截图即可对话；对话中可在同一模型菜单随时切换模型与思考强度（等同发送 `/model`，与聊天应用一致）；左侧栏点任意历史会话即可带着完整上下文续聊。
- **右侧工作区：** 文件、会话信息、终端以标签页并排在对话右侧；可拖动宽度、最大化、收起，布局与打开的标签按项目记忆，切换会话不丢。
- **会话信息：** 会话此刻在做什么、说了什么；模型、目录、git 状态、上下文占用、账号额度与费用；Claude Code 正在运行的 subagent、工作流（按阶段展开）和后台命令；它派出的子会话，点一下就能进入；上下文由什么构成；以及 CLI 版本、权限模式、MCP 连接状态和 resume ID。有任务在跑时自动更新。
- **文件浏览：** 从项目文件树阅读源码，或实时预览 Markdown / HTML。**复制分享链接** 得到预览的短链接，**新标签页打开** 的地址也是它：任何人 24 小时内可打开，登录 ccteam 的用户随时可打开。要作废某一条，删除它的记录 `~/.ccteam/secrets/file-shares/<id>.json`。
- **终端：** 在项目目录里开真实 shell（仅本地项目）。点顶部 **终端** 按钮或按 `Ctrl+\`` 打开；`+` 新建标签，双击重命名，`×` 结束 shell。切标签、切会话、切项目时 shell 照常运行；最后一个浏览器页面断开后保留 5 分钟。同一终端在两个页面打开时只有一个能输入，另一个可以接管。终端**默认关闭**，在 `~/.ccteam/config.yaml` 写 `terminal: { enabled: true }` 开启（无需重启；需要 web token 登录，免登录的本机回环绑定下不可用）。每个登录用户只看得到自己的终端；shell 以 daemon 的系统用户身份运行，能读到该用户能读的一切。
- **团队（Team）：** 实时查看跨 Agent 委派树、活跃模型与当日花费，点击任意节点直达对话。
- **设置 → 接入 → 访问令牌：** 给程序或外部 Agent 生成令牌。同一个令牌既能调 REST API（接口文档在 `/api/docs`），也能接入 MCP；范围可选单个项目或你的全部项目，随时可以吊销。它不能登录，也不能改配置——只有你的登录 token 可以，所以不要把登录 token 写进程序。令牌限制的是调用方能让 ccteam 做什么，不限制它启动的 Agent 在本机能读到什么。
- **设置 → 运维总览（Settings → Ops）：** 查看守护进程状态、今日花费、订阅配额（Claude、Codex、Kimi），并支持一键安装或更新常用 CLI。

---

## 3. Daemon 管理与卸载

```bash
ccteam daemon start     # 后台启动（自动打印 Web 控制台登录链接）
ccteam daemon status    # 查看运行状态与版本
ccteam daemon restart   # 重启守护进程
ccteam daemon stop      # 停止守护进程（会话与记录保留）
ccteam update           # 升级到最新版并平滑重启
```

卸载（保留 `~/.ccteam`）：

```bash
curl -sSL https://raw.githubusercontent.com/firstintent/ccteam/main/install.sh | sh -s -- --uninstall
```

---

继续阅读：[Telegram、Slack 与飞书](chat-apps.md) · [多 Agent 协作与 MCP](multi-agent.md)
