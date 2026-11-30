use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::process::{Command, Stdio};
pub fn hc(args: &[&str]) -> Result<Value> {
    let output = Command::new("hc")
        .arg("--json")
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    ensure!(
        output.status.success(),
        "hc {}: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

pub fn list(label: &str) -> Result<Vec<Value>> {
    hc(&["ls", "--all", "--label", label])?["terminals"]
        .as_array()
        .cloned()
        .context("Missing terminal list")
}

pub fn terminal_name(token: &str) -> String {
    format!("pdagent-{}", &token[..24])
}
