---
name: pendragon-delete-subagent
description: >-
  Stop and delete a child subagent terminal spawned by Pendragon and Herdr
  Core (`hc`). Use inside Pendragon-managed sessions (when `HC_TERMINAL_ID`
  and `PENDRAGON_DELEGATE` are set) when asked to delete, clean up, or remove
  a delegated subagent.
---

# Pendragon Subagent Cleanup

When running inside a Pendragon-managed Herdr Core terminal (`HC_TERMINAL_ID` and `PENDRAGON_DELEGATE` are set), use `"$PENDRAGON_DELEGATE" --delete-subagent` to stop (if live) and remove a delegated child terminal owned by this agent.

If `HC_TERMINAL_ID` or `PENDRAGON_DELEGATE` is not set, this skill does not apply.

## Delete a child subagent

Run the command outside the terminal sandbox (`{{UNSANDBOXED_PARAM}}`) because it communicates over the Herdr Core Unix socket:

```sh
"$PENDRAGON_DELEGATE" --delete-subagent <address-or-name>
```

- `<address-or-name>`: Core terminal address (for example `t42`) or terminal name returned when the subagent was spawned.
- If you do not remember the child's address or name, run `hc ls --all` with `{{UNSANDBOXED_PARAM}}` first to inspect child terminals whose `parent` matches this terminal.
- Deletion kills the terminal if it is still live and removes it from Herdr Core. Only child terminals belonging to this agent can be deleted.
