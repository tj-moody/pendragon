# Pendragon

Manage a project's persistent Pi terminals from a Ratatui interface.

Build with Rust 1.89 or newer. Put Git, the SQLite CLI, Herdr Core (`hc`), and Pi on your PATH. The initial integration targets Herdr Core 0.1.22 and Pi 1.7.0. Pi 1.7.0 requires Node.js 22.19 or newer.

```sh
cargo run -- --project /path/to/worktree
```

Without `--project`, the manager uses the current Git worktree or directory. State lives under `$XDG_STATE_HOME/pendragon`, defaulting to `~/.local/state/pendragon`.

- **Enter** creates, resumes, or attaches to the selected agent.
- **n** starts a regular agent in the background and selects it.
- **P** makes the selected managed agent primary.
- **N** asks for confirmation, starts a new agent in the background, and makes it primary once it is ready. The previous primary stays in the list.
- **j/k** or the arrow keys move between rows.
- **/** filters rows by task label or status as you type. Enter applies the filter. Esc cancels editing or clears an applied filter.
- **b** jumps to the next blocked agent in the visible list and wraps at the end. The header counts working and blocked agents across the project.
- **Ctrl+Backslash** detaches through Herdr Core and returns to the manager.
- **q** quits the manager. Agent terminals stay running.

Managed agents show Pi’s session name when available, or a preview of the opening prompt. Agents awaiting their first prompt show their short ID.

Herdr Core owns each terminal. Pi owns the conversation file. The manager uses a Pi extension to verify the session path and ID, including before the first prompt, and resumes that exact path. Core status comes from terminal metadata. The manager polls the Core CLI in the background.

If Pi is waiting on a startup prompt, the manager displays the terminal address. Attach with `hc attach <address>` to finish the prompt, then retry Enter in the manager.

## Verification

Run `cargo test --locked` for the Git worktree and list navigation tests. The Pi session extension was exercised directly in a PTY with Pi 1.7.0, including exact-path resume and `/new`. The sandbox blocks Unix sockets, so real Core attach and detach inside tmux require a separate check on a host that can launch an isolated Core session.
