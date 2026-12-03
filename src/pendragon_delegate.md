---
name: pendragon-delegate
description: >-
  Delegate a bounded task to an interactive child terminal managed by Pendragon
  and Herdr Core (`hc`). Use inside Pendragon-managed sessions (when
  `HC_TERMINAL_ID` and `PENDRAGON_DELEGATE` are set) when the user asks to
  delegate via Pendragon or spawn a visible child agent terminal in Pendragon.
---

# Pendragon Subagent Delegation

When running inside a Pendragon-managed Herdr Core terminal (`HC_TERMINAL_ID` and `PENDRAGON_DELEGATE` are set), use `"$PENDRAGON_DELEGATE" --delegate` to spawn an interactive child terminal under this agent. The child appears indented beneath this agent in Pendragon and outlives the parent if stopped.

If `HC_TERMINAL_ID` or `PENDRAGON_DELEGATE` is not set, this skill does not apply—use built-in `invoke_subagent` instead.

## Spawn a child agent

Run the command outside the terminal sandbox (`BypassSandbox: true`) because `hc` communicates over the Herdr Core Unix socket:

```sh
"$PENDRAGON_DELEGATE" --delegate --name <short-name> <<'EOF'
<self-contained task instructions>
EOF
```

Options:
- `--name <short-name>`: required, 1–23 characters (`[A-Za-z0-9_-]`), e.g. `readme-check`.
- `--task <text>`: optional inline prompt instead of stdin.
- `--cwd <dir>`: optional working directory (defaults to the current directory).
- `--harness <agy|pi|codex>`: optional child harness (defaults to `PENDRAGON_HARNESS`).

## Monitor and inspect output

The command prints the child terminal name and Core address (for example `t42`). Run follow-up `hc` commands with `BypassSandbox: true`:

- Wait until it stops working: `hc wait <address>`
- Read its terminal output: `hc read <address>`
- Inspect live status: `hc get <address>`
- Stop and delete a finished child terminal: use the `pendragon-delete-subagent` skill (or `"$PENDRAGON_DELEGATE" --delete-subagent <address>`)
