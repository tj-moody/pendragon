# Project Agent Manager — MVP Design

**Status:** Implementation proposal  
**Audience:** Coding agent implementing the MVP  
**Working name:** `agent` (changeable)

## 1. Product intent

Build a lightweight, keyboard-driven terminal application for managing persistent coding agents within the current project. The interaction should feel like lazygit: a management-first screen with Vim-style navigation and immediate actions, with an explicit transition into an agent's native terminal.

Use Herdr Core (`hc`) as the terminal runtime and Pi as the initial coding harness. The application will normally run within an existing tmux pane. The user typically has one tmux session per project and one long-lived primary agent per project, occasionally starting a fresh conversation or delegating work to helpers.

### Design priorities

1. **Fast:** instantaneous navigation, asynchronous I/O, low idle resource usage.
2. **Extensible:** clean interfaces for additional harnesses and management actions.
3. **Customizable:** Vim-first bindings and configurable harness defaults.
4. **Persistent:** closing or restarting the application does not end running agents.
5. **Local and composable:** the runtime remains accessible to other clients through Herdr Core.

## 2. Core workflows

### Daily development

1. Run `agent` from any directory in a Git repository or worktree.
2. Resolve the workspace from the current directory. Enter management mode immediately, with the primary agent or the empty primary slot selected.
3. Press Enter to attach to an existing primary agent. If absent, create it. If its process exited, resume its saved Pi session.
4. Interact directly with Pi in the current tmux pane.
5. Press the native Herdr Core detach key, Ctrl+Backslash, to return to management mode with selection and filter preserved.
6. Quit the manager with `q`. Agent terminals remain running.

### Start a fresh primary conversation

1. Press `N` and confirm that a fresh conversation should become primary.
2. Start the new agent in the background. Once its Pi session is verified, save the agent, designate it primary, and select it. Press Enter to attach.
3. The former primary becomes an ordinary agent and retains its session, any running turn, and its children. If creation fails, clean up the failed attempt and keep the current primary designation.

### Work with helpers

1. A parent agent launches scoped helpers via Herdr Core, or the user presses `n` to create a helper in the background and stay in management mode.
2. The manager observes the runtime's child relationships and status updates.
3. The user selects any helper and presses Enter to inspect or take over its native terminal.
4. Completed managed helpers remain visible as agents until deleted. Runtime-only children remain visible while Core exposes their terminal records.

### Switch projects (uncommon)

Press `p` to open the all-projects tree. The current project starts expanded. Use `h` to collapse and `l` to expand groups, `/` to filter, and Enter on a project heading to focus it. Escape returns to the focused view. Agent actions in the tree use the selected row’s project. Launching again uses CWD.

## 3. UI specification

Use a full-screen TUI with a single vertically navigable list. The header identifies the current workspace and branch when available. Never repeat the project name beside every agent. Keep a concise context-sensitive shortcut footer. The primary agent or empty primary slot appears first, followed by other agents and shells created through the manager.

Illustrative layout:

```text
 teejsite · main                           2 working · 1 blocked

 Agents
 ❯ primary                  ● working
   ├─ implementation        ● working
   └─ reviewer              ! blocked
   previous                 ○ idle

 Terminals
   shell                     running
   dev-server                running

 enter attach   n new agent   N new primary   / filter   ? help
```

A workspace without a primary shows a selectable `primary — not started` entry derived from the absence of a primary designation. Enter creates a Pi conversation and attaches. An exited primary displays `exited · resume`.

Use status names alongside symbols so the interface remains useful without color. Keep list selection stable by logical agent ID or runtime terminal ID during refreshes. If selected item disappears, select its nearest surviving neighbor. Avoid changing selection when an unrelated event arrives. Show loading and connection failures without blocking navigation.

Show helpers indented below their actual runtime parents, including parents that used to be primary. Sort the primary group first, then other agents and their children by stable creation order. Show unknown or unresolved status explicitly.

### Modes

| Mode | Input handling |
|---|---|
| Management | Vim-style application bindings |
| Filter | Text input, Enter to commit, Esc to dismiss |
| Create / confirmation | Focused form or dialog; Esc cancels |
| Projects | Vim navigation and fuzzy filter |
| Help | Scrollable keybinding list; Esc or q closes |
| Terminal | Entire pane belongs to the native program |

Render management using an alternate screen. Before terminal attachment, release raw mode and restore the terminal; after attachment exits, re-enter the alternate screen and restore UI state. Ensure terminal modes and cursor are restored on normal exit and errors. Do not intercept Pi's normal keyboard input during attachment.

### Default keybindings

| Key | Management action |
|---|---|
| j / k | Next / previous selectable row |
| gg / G | First / last selectable row |
| Ctrl+d / Ctrl+u | Half-page down / up |
| Enter | Attach, or create/resume when necessary |
| e | Open the primary for the focused project or selected project in the tree |
| n | Create helper agent |
| N | New primary conversation |
| P | Make the selected managed agent primary |
| t | Create shell in project |
| s | Send message to selected agent |
| i | Interrupt current agent turn |
| r | Resume selected exited managed agent |
| R | Rename selected managed agent |
| x | Stop selected managed agent, with confirmation |
| d | Delete selected managed agent and its session and terminals, with confirmation |
| / | Filter rows |
| Esc | Dismiss dialog/filter; otherwise no effect |
| b | Next blocked agent |
| p | All-projects tree |
| ? | Help |
| q | Quit manager without stopping terminals |
| Ctrl+Backslash | Native detach in terminal mode |

Support arrow keys as optional equivalents. Use a central keymap and action enum so adding remapping later does not require rewriting views. Text fields accept normal text; single-letter global actions are suspended while typing. Do not bind terminal mode controls beyond native detach.

## 4. Architectural boundaries

Three owners of state:

| Component | Authoritative data |
|---|---|
| Herdr Core | Terminal IDs, live/finished state, status, runtime parent/child relationships, process lifecycle, attachment |
| Pi | Conversation history, session identity, provider authentication, model and agent behavior |
| Manager | Project registration, logical agent identity, primary designation, association with native session identity, preferences |

The manager is a client, with no separate persistent daemon for the MVP.

Recommended implementation: Rust, Ratatui, Crossterm, Tokio, Serde, and SQLite (rusqlite or equivalent). Use a single-threaded UI event reducer and background I/O workers. Use the existing project's conventions if integrating into a repository.

Suggested modules:
- `app`: UI state, selection, dialogs, actions and reducer.
- `ui`: view rendering and keymap.
- `project`: CWD resolution, all-projects tree and project registration.
- `runtime`: Herdr Core client, terminal lifecycle and status.
- `harness`: Pi adapter and future harness abstraction.
- `store`: migrations and durable metadata.
- `attach`: full-screen terminal handoff and restoration.

No embedded terminal emulator is required. Spawn the native attachment client with inherited stdin/stdout/stderr.

## 5. Herdr Core integration

Use the supplied `hc` manual as the runtime reference. Herdr Core differs from the older Herdr multiplexer. Check the locally installed `hc --help`, relevant command help and `hc schema` before implementing the client. Pin or document the supported version and verify actual JSON fields; examples below describe capabilities, not a fixed wire contract.

Initial operations:

| Capability | CLI reference |
|---|---|
| Enumerate terminals | `hc ls`, `hc ls --all` |
| Inspect terminal | `hc get <terminal>` |
| Launch | `hc run --bg --name <name> --cwd <path> ...` |
| Attach | `hc attach <terminal>` |
| Label | `hc label <terminal> key=value` |
| Message | `hc send <terminal> <message>` |
| Interrupt | `hc interrupt <terminal>` |
| Stop | `hc kill <terminal>` |
| Remove | `hc rm <terminal>` |
| Inspect output | `hc read <terminal>` |
| Templates | `hc templates` |

Prefer a long-lived event subscription over periodic CLI invocations if the installed API supports it. A CLI implementation is acceptable for the first vertical slice. Keep all runtime operations behind one typed client interface so the CLI implementation can be replaced by the socket client. If using events, reconcile an initial snapshot with subsequent events and resnapshot after reconnect.

Use process arguments as argv, avoiding shell-string interpolation. Parse structured responses on piped stdout; attach inherits the terminal. Treat structured errors and nonzero exits as distinguishable outcomes. Run async calls off the UI path.

Agent terminal labels should include a stable manager project ID, logical agent ID, and harness kind. Mark shells created through the manager with the project ID and their shell role. Use labels when supported at launch and reconcile after launch otherwise. Agent names are scoped to the project. Use stable IDs for identity and actual terminal IDs for runtime mutations. Include unlabelled descendants of any managed parent when the runtime provides the parent chain. Shell membership requires creation through the manager.

Use Herdr Core status reports (OSC 7501): idle, working, done, blocked, error. Distinguish terminal lifecycle from semantic status. Plain programs may have no status. No output scraping for determining lifecycle state.

The manager must not stop or restart the global Core server. Native terminals and other clients must continue working independently.

### Launch and lifecycle semantics

- Agents are interactive and backgrounded at launch.
- Primary agents started from the manager have no dependency on the manager process.
- Helpers created directly by a primary can inherit Herdr Core's default parent lifecycle; preserve these relationships. User-created helpers are independent project agents unless a supported explicit parent association is provided.
- An agent can use any number of terminals over its lifetime. Reuse a recoverable shell when possible for speed. Otherwise start a new terminal and resume the verified Pi session. Check the foreground program before treating a terminal as an active Pi agent.
- When a launch might have succeeded despite an error, reconcile the runtime before retrying. Never blindly repeat a launch or prompt.
- For blocked agents, show the state and let the user attach to resolve it; do not force-send through blocked prompts.
- Closing the manager or detaching is never a terminal stop operation.
- `x` stops the selected managed agent after confirmation and preserves the agent and its conversation. Core's configured parent lifecycle still applies.
- `d` targets the selected managed agent. Require another agent to be promoted before deleting the primary. Confirm deletion of the current Pi session in the selected agent’s session directory and all terminal records associated with that agent, including any that still need to be stopped. Clear its primary designation if applicable and remove its logical record and row. Child agents are separate deletion targets. Track incomplete deletion so it can be retried, and discard the logical record once cleanup succeeds.

## 6. Pi-first harness adapter

Define a small interface around actual harness differences. Example Rust shapes (illustrative):

```rust
struct LaunchSpec {
    program: OsString,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    cwd: PathBuf,
}

trait Harness {
    fn id(&self) -> &'static str;
    fn launch(&self, options: &LaunchOptions) -> Result<LaunchSpec>;
    fn resume(&self, session: &NativeSessionRef,
              options: &LaunchOptions) -> Result<LaunchSpec>;
}
```

Add session discovery or session registration methods once needed by the concrete Pi adapter. Avoid a generalized plugin system for the MVP. Unknown harnesses can remain attachable as runtime terminals without assuming Pi-specific resumption.

Pi requirements:

- Launch Pi interactively in the workspace, preserving its native UI, settings, model configuration, and authentication.
- Use Pi's native session persistence and explicit session identity for resume.
- Verify supported Pi CLI flags and session API against installed version; do not resume through a global latest-session heuristic.
- Implement a minimal Pi extension if needed to report session identity to the manager, propagate logical identity through launches, and emit semantic status if the installed Pi/Core combination does not already do so.
- Update the logical agent's session reference after a successful Pi session change (new session, session switch, or fork). If the session association cannot be verified, return to the current project's management list, show the error, and leave resume unavailable until the association can be verified.
- Preserve provider credentials within Pi. The manager stores no OAuth tokens or API keys.
- Support optional per-project provider, model and thinking defaults; unset options inherit Pi's behavior.

Pi reference: https://docs.pi.dev/latest/extensions and https://docs.pi.dev/latest/cli-integration

## 7. Workspace identity and persistence

### Project resolution

For MVP, normalize the Git worktree root (e.g. `git rev-parse --show-toplevel`) using canonical paths. Different worktrees are separate workspaces. In a non-Git directory, use canonical CWD. An explicit `--project <path>` override is useful for scripts.

Register on first launch. Store a stable project ID independent of its display name. Remote machine identity can be added later; keep initial operation local. Do not couple the project to the tmux session name.

### Durable state

Use a small SQLite database in the application's XDG state directory (platform equivalents where required).

Suggested starting tables:

| Entity | Important fields |
|---|---|
| projects | id, canonical_path (unique), display_name, created_at, last_opened_at |
| agents | id, project_id, name, harness_id, native_session_ref (required and verified at creation), created_at |
| project_primary | project_id (unique), agent_id (unique), updated_at |

Reconcile terminal ownership from runtime data, using any saved terminal IDs as hints. Retain enough association information to find all surviving terminal records for an agent. Keep status in Core and conversation history in Pi. Store native session references as opaque harness-specific values. Pi may require a path depending on verified CLI behavior.

Use transactional updates for primary designation. Persist workspace registration before launch. Serialize primary creation and resume across manager instances with a per-project lock or transaction-backed reservation. Use the prospective agent ID and a launch correlation value to reconcile incomplete launches, including missing labels. Keep launch bookkeeping separate from the agent record. Commit the agent record and any primary designation only once its Pi session is verified. On confirmed failure, remove the resources created by that attempt and clear its bookkeeping. Reconcile an uncertain outcome before allowing a retry.

Prefer attaching to a matching terminal with Pi running. Otherwise, resume the verified conversation, reusing a shell when possible. If the saved session is missing or unresolved, return to the current project's management list and show an error. If Pi confirms that the session is gone, remove the stale agent record and clear its primary designation if applicable. Leave any live terminal running. Starting a fresh agent remains an explicit action.

Discover runtime descendants of every managed parent. Runtime-only children use Core terminal IDs. Any future adoption must verify a native session before saving a managed agent record.

## 8. Implementation milestones

### M0 — Verify integration contracts

- Confirm installed Core and Pi versions, schema, session-resume arguments, JSON output, and Pi native status, session identity, and session deletion capabilities.
- Run a small isolated runtime experiment: create an interactive Pi terminal, label it, attach/detach, inspect state, and verify the precise session identity across Pi exit and resume.
- Verify tmux behavior, including Ctrl+Backslash detach and terminal restoration.
- Document findings in the repository.

### M1 — Daily-use vertical slice

- Launch manager scoped to CWD.
- Register workspace and present primary row.
- Create, attach, detach and reopen primary.
- Persist native session association and resume after process exit.
- Start a fresh primary while retaining the former primary and its children. Preserve the existing primary designation if creation fails.
- Implement core Vim navigation and quit behavior.

### M2 — Manage agents

- Render native live status and child relationships.
- Create helpers in the background and list shells created through the manager.
- Attach to listed terminals and support send, interrupt, and stop through Core. Support confirmed deletion of a managed agent across Pi, Core, and the store.
- Add filter, blocked navigation, all-projects tree and help.
- Refresh from runtime events where available, with polling as a fallback. Reconnect and reconcile.

### M3 — Harden and document

- Handle failed launches, session mapping changes, concurrent manager instances and runtime disconnection.
- Validate terminal cleanup and restart behavior.
- Add basic config defaults and document integration contracts.
- Verify test scenarios below.

## 9. Acceptance criteria

A successful MVP satisfies all of these:

1. Running from two subdirectories of the same Git worktree opens the same project. Different worktrees remain distinct.
2. First Enter on a new project creates one interactive Pi agent and attaches.
3. Detach returns to the same selected management row without terminating the agent.
4. Manager quit and reopen discover the existing runtime terminal without creating duplicates.
5. Exiting Pi and reopening the primary resumes its exact previous conversation. It reuses a recoverable shell when available and works with a new terminal otherwise.
6. Creating a fresh primary selects it and preserves the former primary, its conversation, and its children. A failed creation preserves the current primary designation and leaves no agent record or resources from the failed attempt.
7. New Core child terminals appear under their parent regardless of primary designation, with accurate reported status. Blocked agents are reachable by keyboard. Creating a helper through the manager keeps the user in management mode.
8. The list updates when an external Core client creates or removes a relevant agent terminal. Shells appear only when created through the manager, and unrelated projects stay excluded.
9. A missing or unresolved session returns the user to the current project's management list with an error. A confirmed missing session clears the stale agent record. Runtime failures surface a recoverable state and uncertain launches are reconciled before retrying.
10. Two manager invocations opening the same project concurrently do not launch duplicate primaries.
11. Quit, attach/detach, and errors restore tty modes correctly inside tmux.
12. Stopping a terminal preserves the agent and its conversation. Confirmed agent deletion removes its session, associated terminal records, and row, even if the agent has used several terminals.
13. SSH or terminal disconnection does not cause the manager to kill running agents. Reopening reconciles their state.
14. The UI does not depend on periodic full-screen buffer reads to determine agent status. Long-running backend operations do not stall keyboard navigation.

Test state transitions and persistence/reconciliation with a fake runtime and harness. Use a separate isolated Herdr Core session and temporary XDG directories for integration experiments, never the user's live Core server. Test interactive attachment manually inside tmux as part of the MVP.

## 10. Deferred scope

- Custom terminal emulation, tiling, previews and scrollback rendering.
- Separate manager daemon, web dashboard, multi-host project management and synchronization.
- General harness plugin discovery and arbitrary workflow definitions.
- Automated task queues, scheduling and dependency graphs.
- Automatic Git worktree creation or merge management.
- Conversation editing, and importing externally created shells.
- Rich model configuration and credential handling.
- Complete user-configurable keymaps (centralized defaults in MVP).

## 11. Instructions for the implementing agent

Begin with M0 and the smallest M1 vertical slice. Make actual runtime and Pi version checks before relying on command flags or API schemas. Preserve the separation of terminal, conversation and project metadata. Prefer existing Herdr Core capabilities whenever they provide the needed primitive. Keep the manager compatible with ordinary tmux usage and treat native attachment as the terminal-mode transition.

Deliver a working CLI/TUI, minimal documented prerequisites and startup instructions, and verification of the acceptance criteria applicable to the completed milestones. Keep the implementation focused on the MVP rather than expanding into unrelated terminal-management features.
