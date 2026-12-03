//! Codex lifecycle hooks run in the harness and report into the owning Core terminal.
use crate::harness::{
    Harness, run_delete_command, session_entries, task_text, valid_uuid, write_hook_report,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
};

pub fn hook() -> Result<()> {
    if env::var_os("PENDRAGON_CODEX_REPORT").is_none() {
        return Ok(());
    }
    let event: Value = serde_json::from_reader(io::stdin().lock())?;
    let id = event["session_id"]
        .as_str()
        .filter(|id| valid_uuid(id))
        .context("Missing Codex session UUID")?;
    if env::var("CODEX_THREAD_ID").is_ok_and(|thread| !thread.is_empty() && thread != id) {
        return Ok(());
    }
    let event_name = event["hook_event_name"].as_str().unwrap_or_default();
    let status = match event_name {
        "SessionStart" => "idle",
        "UserPromptSubmit" | "PostToolUse" => "working",
        "PermissionRequest" => "blocked",
        "Stop" | "Interrupt" => "idle",
        _ => return Ok(()),
    };
    let path = event["transcript_path"].as_str().unwrap_or_default();
    if !write_hook_report(
        "PENDRAGON_CODEX_REPORT",
        "PENDRAGON_CODEX_PID",
        Harness::Codex,
        id,
        path,
        event_name == "SessionStart",
    )? {
        return Ok(());
    }

    // Hook stdout is captured by Codex. Send OSC to the launcher's PTY instead.
    let tty = env::var("PENDRAGON_CODEX_TTY")?;
    ensure!(
        tty.starts_with("/dev/") && tty != "/dev/tty",
        "Missing Codex terminal device"
    );
    let mut device = fs::OpenOptions::new().write(true).open(tty)?;
    write!(device, "\x1b]7501;state={status}:app=codex\x1b\\")?;
    Ok(())
}

pub fn matches_header(header: &Value, id: &str) -> bool {
    header["type"] == "session_meta" && header["payload"]["id"] == id
}

pub fn task_label(head: &[u8], id: &str) -> Option<String> {
    let mut entries = session_entries(head);
    let header = entries.next()?;
    if !matches_header(&header, id) {
        return None;
    }
    entries.find_map(|entry| {
        let payload = &entry["payload"];
        if entry["type"] == "event_msg" && payload["type"] == "user_message" {
            return payload["message"].as_str().and_then(task_text);
        }
        if entry["type"] != "response_item"
            || payload["type"] != "message"
            || payload["role"] != "user"
        {
            return None;
        }
        payload["content"].as_array()?.iter().find_map(|item| {
            let text = item["text"].as_str()?;
            (!text.starts_with("# AGENTS.md instructions")
                && !text.starts_with("<environment_context>"))
            .then_some(text)
            .and_then(task_text)
        })
    })
}

pub fn delete(id: &str, root: &Path) -> Result<()> {
    run_delete_command("codex", &["delete", "--force", id], id, root)
}

pub const LAUNCH: &str = r#"
    PENDRAGON_CODEX_PID=$$
    PENDRAGON_CODEX_TTY=$(tty)
    export PENDRAGON_CODEX_PID PENDRAGON_CODEX_TTY
    unset CODEX_THREAD_ID
    exec codex "$@"
"#;
