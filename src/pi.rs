use crate::harness::{session_entries, task_text};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub fn extension_path(state: &Path) -> PathBuf {
    state.join("pendragon-session.ts")
}

pub fn install_extension(state: &Path) -> Result<()> {
    let extension = extension_path(state);
    let contents = include_bytes!("pi_extension.ts");
    if fs::read(&extension).is_ok_and(|installed| installed == contents) {
        return Ok(());
    }
    let temporary = state.join(format!("extension-{}.tmp", std::process::id()));
    fs::write(&temporary, contents)?;
    fs::rename(temporary, extension)?;
    Ok(())
}

pub fn matches_header(header: &Value, id: &str) -> bool {
    header["type"] == "session" && header["id"] == id
}

pub fn validate_delete(path: &Path, owned: &Path, present: bool) -> Result<()> {
    ensure!(
        path.parent() == Some(owned) && path.extension().is_some_and(|ext| ext == "jsonl"),
        "This Pi session is outside the agent's session directory."
    );
    if present {
        ensure!(
            owned.canonicalize()? == owned,
            "The agent's session directory is a symlink."
        );
        ensure!(
            path.symlink_metadata()?.is_file(),
            "Expected a regular Pi session file."
        );
    }
    Ok(())
}

pub fn task_label(file: &mut fs::File, head: &[u8], id: &str, window: u64) -> Option<String> {
    let mut entries = session_entries(head);
    let header = entries.next()?;
    if !matches_header(&header, id) {
        return None;
    }
    // A session can acquire an explicit name long after the opening prompt.
    let length = file.metadata().ok()?.len();
    if length > window {
        file.seek(SeekFrom::Start(length - window)).ok()?;
        let mut tail = Vec::new();
        file.take(window).read_to_end(&mut tail).ok()?;
        if let Some(name) = session_name(session_entries(&tail)) {
            return Some(name);
        }
    }
    session_name(entries.clone()).or_else(|| entries.find_map(|entry| opening_prompt(&entry)))
}

fn session_name(entries: impl DoubleEndedIterator<Item = Value>) -> Option<String> {
    let entry = entries
        .rev()
        .find(|entry| entry["type"] == "session_info")?;
    task_text(entry["name"].as_str()?)
}

fn opening_prompt(entry: &Value) -> Option<String> {
    let message = &entry["message"];
    if entry["type"] != "message" || message["role"] != "user" {
        return None;
    }
    let content = &message["content"];
    if let Some(text) = content.as_str() {
        return task_text(text);
    }
    content
        .as_array()?
        .iter()
        .filter(|part| part["type"] == "text")
        .find_map(|part| part["text"].as_str().and_then(task_text))
}
