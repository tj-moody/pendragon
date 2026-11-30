use crate::manager::field;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};
pub struct Session {
    pub path: String,
    pub id: String,
}

pub struct Report {
    terminal: String,
    pid: u64,
    pub session: Option<Session>,
}

pub fn read_report(path: &Path) -> Result<Report> {
    let report: Value =
        serde_json::from_slice(&fs::read(path).context("Pi session report is unavailable")?)?;
    let session = &report["session"];
    Ok(Report {
        terminal: field(&report, "terminal")?.into(),
        pid: report["pid"].as_u64().context("Missing Pi process ID")?,
        session: if session.is_null() {
            None
        } else {
            Some(Session {
                path: field(session, "path")?.into(),
                id: field(session, "id")?.into(),
            })
        },
    })
}

pub fn running(terminal: &Value, report: &Report) -> bool {
    terminal["state"] == "live"
        && terminal["address"] == report.terminal
        && (terminal["foreground"]["pid"] == report.pid
            || (terminal["pid"] == report.pid && terminal["status"].is_object()))
}

impl Session {
    pub fn task_label(&self) -> Option<String> {
        const WINDOW: u64 = 64 * 1024;
        let path = Path::new(&self.path);
        if !path.is_absolute() {
            return None;
        }
        let mut file = fs::File::open(path).ok()?;
        let mut head = Vec::new();
        (&mut file).take(WINDOW).read_to_end(&mut head).ok()?;
        let mut entries = session_entries(&head);
        let header = entries.next()?;
        if header["type"] != "session" || header["id"] != self.id {
            return None;
        }

        // A session can acquire an explicit name long after the opening prompt.
        let length = file.metadata().ok()?.len();
        if length > WINDOW {
            file.seek(SeekFrom::Start(length - WINDOW)).ok()?;
            let mut tail = Vec::new();
            file.take(WINDOW).read_to_end(&mut tail).ok()?;
            if let Some(name) = session_name(session_entries(&tail)) {
                return Some(name);
            }
        }
        session_name(entries.clone()).or_else(|| entries.find_map(|entry| opening_prompt(&entry)))
    }

    pub fn verify(&self) -> Result<bool> {
        let path = &self.path;
        let id = self.id.as_str();
        ensure!(Path::new(path).is_absolute(), "Invalid Pi session path");
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let mut header = String::new();
        BufReader::new(file).read_line(&mut header)?;
        let header: Value = serde_json::from_str(&header)?;
        ensure!(
            header["type"] == "session" && header["id"] == id,
            "Pi session header does not match its recorded ID"
        );
        Ok(true)
    }
}

fn session_entries(bytes: &[u8]) -> impl DoubleEndedIterator<Item = Value> + Clone + '_ {
    bytes
        .split(|&byte| byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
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

fn task_text(text: &str) -> Option<String> {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = normalized.chars();
    let mut preview: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    (!preview.is_empty()).then_some(preview)
}
