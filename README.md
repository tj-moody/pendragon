# Pendragon

Manage a project's persistent Pi terminals from a Ratatui interface.

Build with Rust 1.89 or newer. Put Git, the SQLite CLI, Herdr Core (`hc`), and Pi on your PATH. The initial integration targets Herdr Core 0.1.22 and Pi 1.7.0. Pi 1.7.0 requires Node.js 22.19 or newer.

```sh
cargo run -- --project /path/to/worktree
```

Without `--project`, the manager uses the current Git worktree or directory. State lives under `$XDG_STATE_HOME/pendragon`, defaulting to `~/.local/state/pendragon`.

- **Enter** creates, resumes, or attaches to the selected agent.
- **e** opens the primary for the current project, or for the selected row’s project in the all-projects tree. It starts the primary if needed.
- **s** opens a message composer for the selected agent (automatically resuming an exited managed agent). Enter sends and Esc cancels. Attach to a blocked agent to answer its prompt.
- **n** chooses a harness and starts a regular agent in the background. Enter or **p** selects Pi, **c** selects Codex, and **a** selects Antigravity (`agy`).
- **R** renames the selected managed agent. Enter saves, Esc cancels, and a blank name restores the automatic label.
- **x** stops the selected agent’s terminal after confirmation. Enter resumes its saved conversation, including for the primary.
- **d** permanently deletes the selected agent’s current conversation and removes the agent and its terminals after confirmation. For Pi, the conversation must live in the agent’s own session directory. Promote another agent with **P** before deleting the former primary.
- **P** makes the selected managed agent primary.
- **N** chooses a harness, asks for confirmation, starts a new agent in the background, and makes it primary once it is ready. The previous primary stays in the list.
- **p** toggles the all-projects tree. Use **h** to collapse and **l** to expand groups, Enter on a project heading to focus it, and Esc to return. Agent actions use the selected row’s project.
- **j/k** or the arrow keys move between rows.
- **/** filters rows by display name, automatic task label, or status as you type. Enter applies the filter. Esc cancels editing or clears an applied filter.
- **b** jumps to the next blocked agent in the visible list and wraps at the end. In the all-projects tree, it searches collapsed groups too and expands the destination. The header counts working and blocked agents across the project.
- **Ctrl+Backslash** detaches through Herdr Core and returns to the manager.
- **q** quits the manager. Agent terminals stay running.

Managed agents show their custom display name when set. The automatic label uses Pi’s session name or a preview of the opening prompt. Agents awaiting their first prompt show their short ID.

Herdr Core owns each terminal. Pi owns the conversation file. The manager uses a Pi extension to verify the session path and ID, including before the first prompt, and resumes that exact path. Core status comes from terminal metadata. The manager polls the Core CLI in the background.

### Codex agents

Install and sign in to Codex CLI. The integration targets Codex CLI 0.172.0. Add the following hook handlers to `~/.codex/config.toml`, alongside any existing handlers. They report only inside Pendragon-launched Codex terminals.

```toml
[[hooks.SessionStart]]
[[hooks.SessionStart.hooks]]
type = "command"
command = 'test -z "$PENDRAGON_CODEX_HOOK" || "$PENDRAGON_CODEX_HOOK" --codex-hook'
timeout = 3

[[hooks.UserPromptSubmit]]
[[hooks.UserPromptSubmit.hooks]]
type = "command"
command = 'test -z "$PENDRAGON_CODEX_HOOK" || "$PENDRAGON_CODEX_HOOK" --codex-hook'
timeout = 3

[[hooks.PermissionRequest]]
[[hooks.PermissionRequest.hooks]]
type = "command"
command = 'test -z "$PENDRAGON_CODEX_HOOK" || "$PENDRAGON_CODEX_HOOK" --codex-hook'
timeout = 3

[[hooks.PostToolUse]]
[[hooks.PostToolUse.hooks]]
type = "command"
command = 'test -z "$PENDRAGON_CODEX_HOOK" || "$PENDRAGON_CODEX_HOOK" --codex-hook'
timeout = 3

[[hooks.Stop]]
[[hooks.Stop.hooks]]
type = "command"
command = 'test -z "$PENDRAGON_CODEX_HOOK" || "$PENDRAGON_CODEX_HOOK" --codex-hook'
timeout = 3

[[hooks.Interrupt]]
[[hooks.Interrupt.hooks]]
type = "command"
command = 'test -z "$PENDRAGON_CODEX_HOOK" || "$PENDRAGON_CODEX_HOOK" --codex-hook'
timeout = 3
```

Use **n**, **c** for a Codex helper, or **N**, **c**, Enter to make a Codex agent primary once verified. If you see a pending Codex row, select it and press Enter to attach. Review and trust the handlers in `/hooks`, then submit a prompt. Pendragon registers the agent after its session hook reports, even if the startup event was skipped.

Codex uses your normal Codex account, model, and permission settings. Enter resumes by exact session UUID, and confirmed deletion uses Codex’s native delete command. Submit at least one prompt before stopping a new Codex conversation so Codex has persisted it. Blocked detection covers Codex permission requests exposed by its hooks. On startup, Pendragon also installs global `pendragon-delegate` and `pendragon-delete-subagent` skills under `$CODEX_HOME/skills/` (defaulting to `~/.codex/skills/`) so Codex can spawn and clean up Core child terminals via `"$PENDRAGON_DELEGATE"`.

### Antigravity (`agy`) agents

Install and sign in to Antigravity CLI (`agy`). On startup, Pendragon automatically ensures a `"pendragon"` hook entry exists in `~/.gemini/config/hooks.json` (preserving any existing hooks and acting as a no-op outside Pendragon-launched `agy` terminals):

```json
{
  "pendragon": {
    "SessionStart": [
      {
        "type": "command",
        "command": "test -z \"$PENDRAGON_AGY_HOOK\" && echo '{}' || \"$PENDRAGON_AGY_HOOK\" --agy-hook",
        "timeout": 3
      }
    ],
    "PreInvocation": [
      {
        "type": "command",
        "command": "test -z \"$PENDRAGON_AGY_HOOK\" && echo '{}' || \"$PENDRAGON_AGY_HOOK\" --agy-hook",
        "timeout": 3
      }
    ],
    "Stop": [
      {
        "type": "command",
        "command": "test -z \"$PENDRAGON_AGY_HOOK\" && echo '{}' || \"$PENDRAGON_AGY_HOOK\" --agy-hook",
        "timeout": 3
      }
    ]
  }
}
```

Use **n**, **a** for an Antigravity helper, or **N**, **a**, Enter to make an Antigravity agent primary once verified. Pendragon sets `AGY_CLI_OSC7501=on` so `agy` reports working, blocked, and idle status natively. Enter resumes via `agy --resume <id>`, and confirmed deletion uses `agy conversations clean --yes <id>`. Pendragon also installs global `pendragon-delegate` and `pendragon-delete-subagent` skills under `~/.gemini/config/skills/` so `agy` can spawn and clean up Core child terminals via `"$PENDRAGON_DELEGATE"`.

### Delegate from Pi, Codex, or Antigravity

A Core-backed Pi agent opened by Pendragon exposes the `pendragon_delegate` and `pendragon_delete_subagent` tools, and Core-backed Codex and `agy` agents have the global `pendragon-delegate` and `pendragon-delete-subagent` skills pointing at `"$PENDRAGON_DELEGATE" --delegate` and `"$PENDRAGON_DELEGATE" --delete-subagent`. Ask it to delegate a bounded task, for example, “Use `pendragon_delegate` to have a subagent read README.md and report how the project is tested.” The parent starts the child in the background and receives its Core terminal address, and can later clean it up with `pendragon-delete-subagent`.

Detach to see the child beneath its parent. Enter attaches to the child, and **b** can select it when Core reports it blocked. The child keeps running if its parent stops. It is a Core terminal with its own conversation, and it appears in the tree without creating a managed Pendragon agent record.

Restart Pendragon with the rebuilt binary. It refreshes the extension on startup. Then start a new agent, or stop and reopen an existing agent to load the tool into Pi.

If Pi is waiting on a startup prompt, the manager displays the terminal address. Attach with `hc attach <address>` to finish the prompt, then retry Enter in the manager.

If Core is unreachable, saved agents and their primary designation remain visible with status unavailable. Pendragon retries in the background. When Core responds, live status and runtime children return, and Enter attaches to the verified live Pi process. The manager also checks for a pending launch that Core already started and records it once the Pi session is verified.

## Verification

Run `cargo test --locked` for the Git worktree and list navigation tests. The Pi session extension was exercised directly in a PTY with Pi 1.7.0, including exact-path resume and `/new`. The sandbox blocks Unix sockets, so real Core attach and detach inside tmux require a separate check on a host that can launch an isolated Core session.

### Check disconnect recovery in tmux

Start a primary and a helper, detach, and note their terminal addresses with `hc ls`. Quit Pendragon with **q**, open it again in the same project, and use Enter on both agents. Check that each opens the same conversation and that the addresses and primary designation are unchanged. For an SSH check, disconnect the SSH client while attached, then reconnect and return to the same tmux session.

To simulate a Core outage for Pendragon alone, run this from the repository in tmux after creating agents. Pass `--project /path/to/worktree` if your agents are in another worktree.

```sh
cargo build --locked
test_dir=$(mktemp -d)
export PENDRAGON_TEST_HC="$(command -v hc)" PENDRAGON_TEST_DOWN="$test_dir/down"
cat > "$test_dir/hc" <<'SH'
#!/bin/sh
if [ -f "$PENDRAGON_TEST_DOWN" ]; then
  echo "Simulated Core outage" >&2
  exit 1
fi
exec "$PENDRAGON_TEST_HC" "$@"
SH
chmod +x "$test_dir/hc"
touch "$PENDRAGON_TEST_DOWN"
printf 'Remove %s from another tmux window to restore Core access.\n' "$PENDRAGON_TEST_DOWN"
PATH="$test_dir:$PATH" target/debug/agent
```

Check that the primary and helper are still listed with status unavailable. Try Enter while the flag exists, then remove the printed flag file from another tmux window. Within a few seconds the live statuses should return. Press Enter again and confirm it opens the original Pi conversation. Compare `hc ls` with the addresses you recorded before the test.
