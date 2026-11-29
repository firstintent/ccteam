# Examples — policy hooks, ccteam flows, Claude-native bridging

Runnable examples for pre-agent policy hooks, ccteam Flow scripts, and Claude-native workflow bridging (see [docs/multi-agent.md](../docs/multi-agent.md) / [中文](../docs/zh-CN/multi-agent.md)).

| dir | what | install / run |
|---|---|---|
| `hooks/` | pre-agent policy scripts (deny with a reason on stderr, exit 2) | `cp examples/hooks/quota-route.sh <project>/.ccteam/hooks/pre-agent && chmod +x <project>/.ccteam/hooks/pre-agent` — takes effect on the very next `agent` call |
| `flows/` | ccteam **Flow** scripts (deterministic JS driving real cross-harness hires) | `ccteam flow run examples/flows/audit-fanout.flow.js --project <slug>`; start your own with `ccteam flow new <name>`, which scaffolds into `.agents/flows/` (git-shared — **not** `.ccteam/`, which ccteam gitignores) and prints the script surface |
| `claude-native/` | Claude Code *native* dynamic-workflow scripts whose leaves hire ccteam agents over MCP | save into your project's `.claude/workflows/` and run as `/<name>`, or ask Claude for a workflow and point it at the file |

Hooks decide **whether** a hire happens; a Flow decides **what** happens next; the Claude-native bridge gives you Claude Code's workflow UI with ccteam's cross-harness leaves. All three compose: every hire in every mode still passes the pre-agent hook.

**Improving a flow.** `flows/flow-review.flow.js` grades a finished run from its journal and proposes edits, both as validated JSON. Install it once as the evaluator — `cp examples/flows/flow-review.flow.js .agents/flows/_eval.flow.js` — and `ccteam flow eval <run-dir>` finds it. `flows/self-review-loop.sh` wires write → run → evaluate → improve into one recipe; it stops at the improve hop, because script space has no filesystem and a flow cannot edit itself.
