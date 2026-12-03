use crate::manager::field;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harness {
    Pi,
    Codex,
}

impl Harness {
    pub fn from_field(value: &Value) -> Self {
        if value == "codex" {
            Self::Codex
        } else {
            Self::Pi
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Codex => "codex",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Pi => "Pi",
            Self::Codex => "Codex",
        }
    }
}

pub struct Session {
    pub harness: Harness,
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
        serde_json::from_slice(&fs::read(path).context("Agent session report is unavailable")?)?;
    let session = &report["session"];
    Ok(Report {
        terminal: field(&report, "terminal")?.into(),
        pid: report["pid"].as_u64().context("Missing agent process ID")?,
        session: if session.is_null() {
            None
        } else {
            Some(Session {
                harness: Harness::from_field(&report["harness"]),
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
        if !self.matches_header(&header) {
            return None;
        }
        if self.harness == Harness::Codex {
            return entries.find_map(|entry| {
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
            });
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

    fn matches_header(&self, header: &Value) -> bool {
        match self.harness {
            Harness::Pi => header["type"] == "session" && header["id"] == self.id,
            Harness::Codex => {
                header["type"] == "session_meta" && header["payload"]["id"] == self.id
            }
        }
    }

    pub fn verify(&self) -> Result<bool> {
        if self.harness == Harness::Codex {
            ensure!(
                crate::codex::valid_id(&self.id),
                "Invalid Codex session UUID"
            );
            // Codex may report its UUID before a transcript is materialized.
            if self.path.is_empty() || !Path::new(&self.path).exists() {
                return Ok(true);
            }
        }
        let path = &self.path;
        ensure!(Path::new(path).is_absolute(), "Invalid agent session path");
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let mut header = String::new();
        BufReader::new(file).read_line(&mut header)?;
        let header: Value = serde_json::from_str(&header)?;
        ensure!(
            self.matches_header(&header),
            "Session header does not match its recorded ID"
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
