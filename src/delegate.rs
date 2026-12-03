use crate::{core::hc, harness::Harness};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

fn require_parent_terminal() -> Result<String> {
    env::var("HC_TERMINAL_ID")
        .ok()
        .filter(|id| !id.trim().is_empty())
        .context("HC_TERMINAL_ID is required; run inside a Herdr Core terminal.")
}

pub fn run() -> Result<()> {
    let args = parse_args(env::args_os().skip(2))?;
    let parent = require_parent_terminal()?;
    let task = match args.task {
        Some(task) if task != "-" => task,
        _ => {
            let mut stdin = String::new();
            io::stdin().read_to_string(&mut stdin)?;
            stdin
        }
    };
    let cwd = match args.cwd {
        Some(cwd) => cwd,
        None => env::current_dir()?,
    };
    let harness = match args.harness {
        Some(harness) => harness,
        None => detect_harness(),
    };
    let path_env = format!("PATH={}", env::var("PATH").unwrap_or_default());
    let output = spawn(&args.name, &task, &parent, &cwd, harness, &path_env)?;
    println!("{output}");
    Ok(())
}

pub fn delete() -> Result<()> {
    let target = parse_delete_args(env::args_os().skip(2))?;
    let parent = require_parent_terminal()?;
    let output = delete_subagent(&target, &parent)?;
    println!("{output}");
    Ok(())
}

struct DelegateArgs {
    name: String,
    task: Option<String>,
    cwd: Option<PathBuf>,
    harness: Option<Harness>,
}

fn parse_args(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<DelegateArgs> {
    let mut name = None;
    let mut task = None;
    let mut cwd = None;
    let mut harness = None;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--name") => {
                let value = args.next().context("--name requires a value")?;
                name = Some(value.to_string_lossy().into_owned());
            }
            Some("--task") => {
                let value = args.next().context("--task requires a value")?;
                task = Some(value.to_string_lossy().into_owned());
            }
            Some("--cwd") => {
                let value = args.next().context("--cwd requires a directory")?;
                cwd = Some(PathBuf::from(value));
            }
            Some("--harness") => {
                let value = args
                    .next()
                    .context("--harness requires pi, codex, or agy")?;
                harness = Some(parse_harness(
                    value
                        .to_str()
                        .context("--harness must be pi, codex, or agy")?,
                )?);
            }
            other => bail!(
                "unexpected argument {}; usage: --delegate --name NAME [--task TASK] [--cwd DIR] [--harness pi|codex|agy]",
                other.unwrap_or("<non-utf8>")
            ),
        }
    }
    Ok(DelegateArgs {
        name: name.context("--name is required")?,
        task,
        cwd,
        harness,
    })
}

fn parse_harness(value: &str) -> Result<Harness> {
    match value {
        "pi" => Ok(Harness::Pi),
        "codex" => Ok(Harness::Codex),
        "agy" => Ok(Harness::Agy),
        other => bail!("unsupported harness {other}; expected pi, codex, or agy"),
    }
}

fn detect_harness() -> Harness {
    if let Ok(slug) = env::var("PENDRAGON_HARNESS")
        && let Ok(harness) = parse_harness(&slug)
    {
        return harness;
    }
    if env::var_os("PENDRAGON_AGY_HOOK").is_some() {
        Harness::Agy
    } else if env::var_os("PENDRAGON_CODEX_HOOK").is_some() {
        Harness::Codex
    } else {
        Harness::Pi
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 23
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn random_suffix() -> Result<String> {
    let mut bytes = [0u8; 4];
    let mut file = fs::File::open("/dev/urandom")?;
    file.read_exact(&mut bytes)?;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3]
    ))
}

fn spawn(
    name: &str,
    task: &str,
    parent: &str,
    cwd: &Path,
    harness: Harness,
    path_env: &str,
) -> Result<String> {
    ensure!(
        valid_name(name),
        "Invalid subagent name: use 1-23 letters, digits, underscores, or hyphens."
    );
    let task = task.trim();
    ensure!(!task.is_empty(), "Enter a task for the child agent.");
    ensure!(
        cwd.is_dir(),
        "Working directory does not exist: {}",
        cwd.display()
    );
    let cwd_str = cwd.to_str().context("Working directory is not UTF-8")?;
    let suffix = random_suffix()?;
    let terminal = format!("{name}-{suffix}");
    let prompt = format!("Delegated task:\n{task}");
    let mut argv = vec![
        "run",
        "--bg",
        "--outlive-parent",
        "--name",
        &terminal,
        "--parent",
        parent,
        "--cwd",
        cwd_str,
        "--",
        "/usr/bin/env",
        "-u",
        "PENDRAGON_REPORT",
        "-u",
        "PENDRAGON_CODEX_REPORT",
        "-u",
        "PENDRAGON_CODEX_HOOK",
        "-u",
        "PENDRAGON_CODEX_PID",
        "-u",
        "PENDRAGON_CODEX_TTY",
        "-u",
        "PENDRAGON_AGY_REPORT",
        "-u",
        "PENDRAGON_AGY_HOOK",
        "-u",
        "PENDRAGON_AGY_PID",
        "-u",
        "PENDRAGON_DELEGATE",
        "-u",
        "PENDRAGON_HARNESS",
        "-u",
        "ANTIGRAVITY_CONVERSATION_ID",
        "-u",
        "ANTIGRAVITY_PROJECT_ID",
        "-u",
        "CODEX_THREAD_ID",
        path_env,
    ];
    match harness {
        Harness::Pi => argv.extend(["PI_PROGRAM_STATUS=1", "pi", "--name", name, "--", &prompt]),
        Harness::Agy => argv.extend(["AGY_CLI_OSC7501=on", "agy", "-i", &prompt]),
        Harness::Codex => argv.extend(["codex", "--no-daemon", &prompt]),
    }
    let response = hc(&argv)?;
    let address = response["address"]
        .as_str()
        .filter(|addr| !addr.is_empty())
        .context("Herdr Core did not return a terminal address")?;
    Ok(format!(
        "Started {terminal} in {address}. Use hc wait {address} to check when it stops working and hc read {address} to inspect its output."
    ))
}

fn parse_delete_args(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<String> {
    let first = args
        .next()
        .context("usage: --delete-subagent <address-or-name>")?;
    let target = match first.to_str() {
        Some("--address") => args
            .next()
            .context("--address requires a terminal address or name")?
            .to_string_lossy()
            .into_owned(),
        Some(flag) if flag.starts_with('-') => {
            bail!("unexpected argument {flag}; usage: --delete-subagent <address-or-name>");
        }
        _ => first.to_string_lossy().into_owned(),
    };
    ensure!(
        args.next().is_none(),
        "unexpected extra argument; usage: --delete-subagent <address-or-name>"
    );
    let trimmed = target.trim();
    ensure!(
        !trimmed.is_empty(),
        "usage: --delete-subagent <address-or-name>"
    );
    Ok(trimmed.to_owned())
}

fn resolve_subagent(target: &str, parent: &str) -> Result<Value> {
    if let Ok(terminal) = hc(&["get", target]) {
        return Ok(terminal);
    }
    let response = hc(&["ls", "--all"])?;
    let terminals = response["terminals"]
        .as_array()
        .context("Missing terminal list")?;
    let mut matches = terminals.iter().filter(|terminal| {
        terminal["address"].as_str() == Some(target) || terminal["name"].as_str() == Some(target)
    });
    let first = matches
        .next()
        .with_context(|| format!("Subagent terminal {target} not found."))?;
    let preferred = matches
        .find(|terminal| terminal["parent"].as_str() == Some(parent))
        .unwrap_or(first);
    Ok(preferred.clone())
}

fn verify_owned_subagent(terminal: &Value, parent: &str) -> Result<String> {
    let address = terminal["address"]
        .as_str()
        .filter(|addr| !addr.is_empty())
        .context("Herdr Core terminal is missing an address")?;
    ensure!(
        address != parent,
        "Cannot delete the current agent terminal."
    );
    let Some(terminal_parent) = terminal["parent"].as_str().filter(|p| !p.is_empty()) else {
        bail!("Refusing to delete {address}: it is not a child subagent of this agent.");
    };
    if terminal_parent == parent {
        return Ok(address.to_owned());
    }
    let caller = hc(&["get", parent])?;
    let old_parent = hc(&["get", terminal_parent])?;
    let caller_agent = caller["labels"]["pendragon-agent"]
        .as_str()
        .filter(|id| !id.is_empty());
    let old_agent = old_parent["labels"]["pendragon-agent"]
        .as_str()
        .filter(|id| !id.is_empty());
    ensure!(
        caller_agent.is_some() && caller_agent == old_agent,
        "Refusing to delete {address}: it is not a child subagent of this agent."
    );
    Ok(address.to_owned())
}

fn delete_subagent(target: &str, parent: &str) -> Result<String> {
    let target = target.trim();
    ensure!(
        !target.is_empty(),
        "Enter a subagent address or name to delete."
    );
    let terminal = resolve_subagent(target, parent)?;
    let address = verify_owned_subagent(&terminal, parent)?;
    if terminal["state"] == "live" {
        hc(&["kill", &address])?;
    }
    hc(&["rm", &address])?;
    Ok(match terminal["name"].as_str().filter(|n| !n.is_empty()) {
        Some(name) => format!("Deleted subagent {name} ({address})."),
        None => format!("Deleted subagent {address}."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::with_hc_mock;
    use serde_json::json;
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn parses_delegate_flags_and_spawns_agy_child() -> Result<()> {
        let parsed = parse_args(
            [
                "--name",
                "reviewer",
                "--task",
                "Check README",
                "--harness",
                "agy",
            ]
            .into_iter()
            .map(Into::into),
        )?;
        assert_eq!(parsed.name, "reviewer");
        assert_eq!(parsed.task.as_deref(), Some("Check README"));
        assert_eq!(parsed.harness, Some(Harness::Agy));

        let recorded: Rc<RefCell<Vec<String>>> = Rc::default();
        let recorded_for_mock = recorded.clone();
        let cwd = env::current_dir()?;
        let output = with_hc_mock(
            move |args| {
                *recorded_for_mock.borrow_mut() =
                    args.iter().map(|arg| (*arg).to_owned()).collect();
                Ok(json!({ "address": "t99" }))
            },
            || {
                spawn(
                    "reviewer",
                    "Check README",
                    "t10",
                    &cwd,
                    Harness::Agy,
                    "PATH=/usr/bin",
                )
            },
        )?;
        assert!(output.contains("in t99."));
        let argv = recorded.borrow();
        assert!(argv.windows(2).any(|w| w == ["--parent", "t10"]));
        assert!(argv.contains(&"--outlive-parent".to_owned()));
        assert!(argv.contains(&"AGY_CLI_OSC7501=on".to_owned()));
        assert!(
            argv.windows(3)
                .any(|w| w == ["agy", "-i", "Delegated task:\nCheck README"])
        );
        assert!(argv.windows(2).any(|w| w == ["-u", "PENDRAGON_AGY_REPORT"]));
        Ok(())
    }

    #[test]
    fn rejects_invalid_names_and_empty_tasks() {
        let cwd = env::current_dir().unwrap();
        assert!(spawn("bad name", "hi", "t1", &cwd, Harness::Agy, "PATH=").is_err());
        assert!(spawn("good_name", "   ", "t1", &cwd, Harness::Agy, "PATH=").is_err());
    }

    #[test]
    fn deletes_owned_live_subagent_and_skips_kill_for_exited() -> Result<()> {
        assert_eq!(parse_delete_args(["t99".into()].into_iter())?, "t99");
        assert_eq!(
            parse_delete_args(["--address".into(), "rev-1234".into()].into_iter())?,
            "rev-1234"
        );
        assert!(parse_delete_args(std::iter::empty()).is_err());

        let calls: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
        let calls_for_mock = calls.clone();
        let message = with_hc_mock(
            move |args| {
                calls_for_mock
                    .borrow_mut()
                    .push(args.iter().map(|s| (*s).to_owned()).collect());
                match args {
                    ["get", "t99"] => Ok(json!({
                        "address": "t99",
                        "name": "reviewer-deadbeef",
                        "parent": "t10",
                        "state": "live"
                    })),
                    ["kill", "t99"] | ["rm", "t99"] => Ok(json!({})),
                    other => bail!("unexpected hc call {other:?}"),
                }
            },
            || delete_subagent("t99", "t10"),
        )?;
        assert_eq!(message, "Deleted subagent reviewer-deadbeef (t99).");
        assert_eq!(
            *calls.borrow(),
            vec![vec!["get", "t99"], vec!["kill", "t99"], vec!["rm", "t99"],]
        );

        let exited_calls: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
        let exited_for_mock = exited_calls.clone();
        let message = with_hc_mock(
            move |args| {
                exited_for_mock
                    .borrow_mut()
                    .push(args.iter().map(|s| (*s).to_owned()).collect());
                match args {
                    ["get", "reviewer-deadbeef"] => bail!("not found"),
                    ["ls", "--all"] => Ok(json!({
                        "terminals": [{
                            "address": "t98",
                            "name": "reviewer-deadbeef",
                            "parent": "t5",
                            "state": "exited"
                        }]
                    })),
                    ["get", "t20"] => Ok(json!({
                        "address": "t20",
                        "labels": { "pendragon-agent": "agent-1" }
                    })),
                    ["get", "t5"] => Ok(json!({
                        "address": "t5",
                        "labels": { "pendragon-agent": "agent-1" }
                    })),
                    ["rm", "t98"] => Ok(json!({})),
                    other => bail!("unexpected hc call {other:?}"),
                }
            },
            || delete_subagent("reviewer-deadbeef", "t20"),
        )?;
        assert_eq!(message, "Deleted subagent reviewer-deadbeef (t98).");
        assert!(!exited_calls.borrow().iter().any(|c| c[0] == "kill"));
        Ok(())
    }

    #[test]
    fn refuses_to_delete_self_or_unrelated_terminal() {
        let self_err = with_hc_mock(
            |args| match args {
                ["get", "t10"] => Ok(json!({
                    "address": "t10",
                    "name": "self",
                    "parent": "t1",
                    "state": "live"
                })),
                other => bail!("unexpected hc call {other:?}"),
            },
            || delete_subagent("t10", "t10"),
        )
        .unwrap_err();
        assert!(self_err.to_string().contains("current agent terminal"));

        let unrelated_err = with_hc_mock(
            |args| match args {
                ["get", "t77"] => Ok(json!({
                    "address": "t77",
                    "name": "other",
                    "parent": "t9",
                    "state": "live"
                })),
                ["get", "t10"] => Ok(json!({
                    "address": "t10",
                    "labels": { "pendragon-agent": "agent-1" }
                })),
                ["get", "t9"] => Ok(json!({
                    "address": "t9",
                    "labels": { "pendragon-agent": "agent-2" }
                })),
                other => bail!("unexpected hc call {other:?}"),
            },
            || delete_subagent("t77", "t10"),
        )
        .unwrap_err();
        assert!(unrelated_err.to_string().contains("not a child subagent"));
    }
}
