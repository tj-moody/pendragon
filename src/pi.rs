use crate::manager::field;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{fs, path::Path};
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
    pub fn verify(&self) -> Result<bool> {
        let path = &self.path;
        let id = self.id.as_str();
        use std::io::{BufRead, BufReader};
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
