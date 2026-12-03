use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    io::Read,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

pub fn hc(args: &[&str]) -> Result<Value> {
    let mut child = Command::new("hc")
        .arg("--json")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Cannot start hc")?;
    // Drain both pipes while waiting so large terminal lists can't block hc.
    let stdout = read_output(child.stdout.take().expect("stdout is piped"));
    let stderr = read_output(child.stderr.take().expect("stderr is piped"));
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait()?
            && stdout.is_finished()
            && stderr.is_finished()
        {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait()?;
            bail!("hc {} timed out", args[0]);
        }
        thread::sleep(Duration::from_millis(20));
    };
    let stderr = stderr.join().expect("hc stderr reader panicked")?;
    ensure!(
        status.success(),
        "hc {}: {}",
        args[0],
        String::from_utf8_lossy(&stderr).trim()
    );
    Ok(serde_json::from_slice(
        &stdout.join().expect("hc stdout reader panicked")?,
    )?)
}

fn read_output(
    mut pipe: impl Read + Send + 'static,
) -> thread::JoinHandle<std::io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut output = Vec::new();
        pipe.read_to_end(&mut output)?;
        Ok(output)
    })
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
