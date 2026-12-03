// Pi 1.7.0 defers writing setup entries until the first conversation message.
import { existsSync, renameSync, writeFileSync } from "node:fs";
import { randomBytes } from "node:crypto";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

function registerDelegation(pi: ExtensionAPI, parent: string) {
  pi.registerTool({
    name: "pendragon_delegate",
    label: "Delegate to a Pi subagent",
    description: "Start an interactive Pi child under this agent in Herdr Core. Use when the user requests delegation. The child runs independently, and its terminal appears under this agent in Pendragon.",
    parameters: Type.Object({
      name: Type.String({ description: "Short terminal name, using letters, digits, underscores, or hyphens", pattern: "^[A-Za-z0-9_-]{1,23}$" }),
      task: Type.String({ description: "Self-contained instructions for the delegated task", minLength: 1 }),
    }),
    executionMode: "sequential",
    async execute(_id, { name, task }, signal, _onUpdate, ctx) {
      if (!task.trim()) throw new Error("Enter a task for the child agent.");
      const terminal = `${name}-${randomBytes(4).toString("hex")}`;
      const args = [
        "--json", "run", "--bg", "--outlive-parent",
        "--name", terminal, "--parent", parent, "--cwd", ctx.cwd,
        "--", "/usr/bin/env", "-u", "PENDRAGON_REPORT",
        `PATH=${process.env.PATH ?? ""}`, "PI_PROGRAM_STATUS=1",
        "pi", "--name", name, "--", `Delegated task:\n${task.trim()}`,
      ];
      const result = await pi.exec("hc", args, { signal, timeout: 10_000 });
      const check = `Check hc ls for ${terminal} before trying again.`;
      if (result.killed) throw new Error(`The launch response was interrupted. ${check}`);
      if (result.code !== 0) {
        throw new Error(`Herdr Core launch failed: ${result.stderr.trim() || result.stdout.trim() || result.code}. ${check}`);
      }
      let address: unknown;
      try {
        address = JSON.parse(result.stdout).address;
      } catch {
        throw new Error(`Herdr Core returned an unreadable launch response. ${check}`);
      }
      if (typeof address !== "string" || !address) {
        throw new Error(`Herdr Core did not return a terminal address. ${check}`);
      }
      return {
        content: [{ type: "text", text: `Started ${terminal} in ${address}. Use hc wait ${address} to check when it stops working and hc read ${address} to inspect its output.` }],
        details: { address, name: terminal, parent },
      };
    },
  });

  const delegateBin = process.env.PENDRAGON_DELEGATE;
  if (!delegateBin) return;

  pi.registerTool({
    name: "pendragon_delete_subagent",
    label: "Delete a delegated subagent",
    description: "Stop (if live) and remove a child subagent terminal spawned under this agent in Herdr Core.",
    parameters: Type.Object({
      target: Type.String({ description: "Child terminal address (for example t42) or terminal name", minLength: 1 }),
    }),
    executionMode: "sequential",
    async execute(_id, { target }, signal) {
      const trimmed = target.trim();
      if (!trimmed) throw new Error("Enter a subagent address or name to delete.");
      const result = await pi.exec(delegateBin, ["--delete-subagent", trimmed], { signal, timeout: 10_000 });
      if (result.killed) throw new Error("Subagent deletion was interrupted.");
      if (result.code !== 0) {
        throw new Error(result.stderr.trim() || result.stdout.trim() || `Subagent deletion failed (${result.code}).`);
      }
      return {
        content: [{ type: "text", text: result.stdout.trim() || `Deleted subagent ${trimmed}.` }],
        details: { target: trimmed, parent },
      };
    },
  });
}

export default function (pi: ExtensionAPI) {
  const report = process.env.PENDRAGON_REPORT;
  if (!report) return;

  const parent = process.env.HC_TERMINAL_ID;
  if (parent) registerDelegation(pi, parent);

  function publish(session) {
    const temporary = report + ".tmp";
    writeFileSync(temporary, JSON.stringify({
      terminal: process.env.HC_TERMINAL_ID ?? null,
      pid: process.pid,
      session,
    }), { mode: 0o600 });
    renameSync(temporary, report);
  }

  pi.on("session_start", (_event, ctx) => {
    publish(null);
    const manager = ctx.sessionManager;
    const path = manager.getSessionFile();
    const id = manager.getSessionId();
    const header = manager.getHeader();
    if (!path || !id || header?.id !== id) return;

    // Seed only a new, empty native file. Pi owns subsequent session writes.
    if (!existsSync(path)) {
      try {
        const entries = manager.getEntries();
        if (entries.some((entry) => entry.type === "message")) return;
        writeFileSync(path, [header, ...entries].map((entry) => JSON.stringify(entry)).join("\n") + "\n",
          { flag: "wx", mode: 0o600 });
      } catch (error) {
        if (error.code !== "EEXIST") throw error;
      }
    }
    publish({ path, id });
  });

  pi.on("session_shutdown", (event) => {
    if (event.reason !== "quit") publish(null);
  });
}
