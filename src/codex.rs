//! Codex lifecycle hooks run in the harness and report into the owning Core terminal.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
    process::Command,
};

pub fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

pub fn hook() -> Result<()> {
    let Some(report) = env::var_os("PENDRAGON_CODEX_REPORT") else {
        return Ok(());
    };
    let terminal = env::var("HC_TERMINAL_ID")?;
    let pid: u64 = env::var("PENDRAGON_CODEX_PID")?.parse()?;
    let event: Value = serde_json::from_reader(io::stdin().lock())?;
    let id = event["session_id"]
        .as_str()
        .filter(|id| valid_id(id))
        .context("Missing Codex session UUID")?;
    if env::var("CODEX_THREAD_ID").is_ok_and(|thread| !thread.is_empty() && thread != id) {
        return Ok(());
    }
    let previous = fs::read(&report)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let event_name = event["hook_event_name"].as_str().unwrap_or_default();
    let status = match event_name {
        "SessionStart" => "idle",
        "UserPromptSubmit" | "PostToolUse" => "working",
        "PermissionRequest" => "blocked",
        "Stop" | "Interrupt" => "idle",
        _ => return Ok(()),
    };
    if event_name != "SessionStart"
        && previous
            .as_ref()
            .is_some_and(|previous| previous["session"]["id"] != id)
    {
        return Ok(());
    }
    let path = event["transcript_path"]
        .as_str()
        .filter(|path| Path::new(path).is_absolute())
        .or_else(|| {
            previous
                .as_ref()
                .filter(|previous| previous["session"]["id"] == id)?["session"]["path"]
                .as_str()
        })
        .unwrap_or_default();
    let record = json!({
        "terminal": terminal, "pid": pid, "harness": "codex", "session": {"id": id, "path": path},
    });
    let mut temporary = report.clone();
    temporary.push(format!(".{}.tmp", std::process::id()));
    fs::write(&temporary, serde_json::to_vec(&record)?)?;
    fs::rename(temporary, report)?;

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

#[cfg(test)]
type DeleteMock = Box<dyn FnMut(&str, &Path) -> Result<()>>;

#[cfg(test)]
std::thread_local! {
    static DELETE_MOCK: std::cell::RefCell<Option<DeleteMock>> = std::cell::RefCell::new(None);
}

#[cfg(test)]
pub fn with_delete_mock<T>(
    handler: impl FnMut(&str, &Path) -> Result<()> + 'static,
    f: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            DELETE_MOCK.with(|cell| *cell.borrow_mut() = None);
        }
    }
    DELETE_MOCK.with(|cell| *cell.borrow_mut() = Some(Box::new(handler)));
    let _reset = Reset;
    f()
}

pub fn delete(id: &str, root: &Path) -> Result<()> {
    #[cfg(test)]
    if let Some(result) =
        DELETE_MOCK.with(|cell| cell.borrow_mut().as_mut().map(|mock| mock(id, root)))
    {
        return result;
    }
    ensure!(valid_id(id), "Invalid Codex session UUID");
    let output = Command::new("codex")
        .args(["delete", "--force", id])
        .current_dir(root)
        .output()?;
    ensure!(
        output.status.success(),
        "Codex could not delete the session: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

pub const LAUNCH: &str = r#"
    PENDRAGON_CODEX_PID=$$
    PENDRAGON_CODEX_TTY=$(tty)
    export PENDRAGON_CODEX_PID PENDRAGON_CODEX_TTY
    unset CODEX_THREAD_ID
    exec codex "$@"
"#;
