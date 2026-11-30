// Pi 1.7.0 defers writing setup entries until the first conversation message.
import { existsSync, renameSync, writeFileSync } from "node:fs";

export default function (pi) {
  const report = process.env.PENDRAGON_REPORT;
  if (!report) return;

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
