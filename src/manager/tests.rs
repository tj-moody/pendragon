use super::*;
use crate::{
    core::{terminal_name, with_hc_mock},
    harness::with_delete_mock,
};
use serde_json::json;
use std::{cell::RefCell, process::Command, rc::Rc};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self> {
        let out = Command::new("mktemp").arg("-d").output()?;
        ensure!(out.status.success());
        let path = PathBuf::from(String::from_utf8(out.stdout)?.trim()).canonicalize()?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn setup_manager() -> Result<(TempDir, Manager)> {
    let dir = TempDir::new()?;
    let root = dir.0.join("repo");
    let state = dir.0.join("state");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&state)?;
    let store = Store::new(state, "proj-1".into())?;
    Ok((dir, Manager::new(root, store)))
}

#[test]
fn pending_codex_row_uses_agent_target_and_supports_open_stop_and_delete() -> Result<()> {
    let (_dir, manager) = setup_manager()?;
    let token = manager.store.launch_token()?;
    let id = token.clone();
    fs::create_dir_all(manager.store.state.join("sessions").join(&id))?;
    manager
        .store
        .reserve(&id, &token, false, false, Harness::Codex)?;

    let name = terminal_name(&token);
    let list_terminal = json!({
        "address": "t1",
        "name": name,
        "state": "live",
        "status": "idle",
    });
    let detail_terminal = json!({
        "address": "t1",
        "name": name,
        "state": "live",
        "status": { "state": "idle", "app": "codex" },
    });
    let calls: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let calls_for_mock = calls.clone();
    let list_for_mock = list_terminal.clone();
    let detail_for_mock = detail_terminal.clone();

    with_hc_mock(
        move |args| {
            calls_for_mock
                .borrow_mut()
                .push(args.iter().map(|arg| (*arg).to_owned()).collect());
            match args {
                ["ls", "--all", "--label", label] if label.starts_with("pendragon-project=") => {
                    Ok(json!({ "terminals": [list_for_mock.clone()] }))
                }
                ["ls", "--all", "--label", label]
                    if label.starts_with("pendragon-agent=")
                        || label.starts_with("pendragon-launch=") =>
                {
                    Ok(json!({ "terminals": [list_for_mock.clone()] }))
                }
                ["get", "t1"] => Ok(detail_for_mock.clone()),
                ["send", "--if", "idle", "--", "t1", "hello"] => Ok(json!({})),
                ["kill", "t1"] | ["rm", "t1"] => Ok(json!({})),
                other => bail!("unexpected hc args: {other:?}"),
            }
        },
        || -> Result<()> {
            let rows = manager.rows(std::slice::from_ref(&list_terminal))?;
            let pending_row = rows
                .iter()
                .find(|row| row.key == id)
                .context("missing pending codex row")?;
            assert_eq!(pending_row.target, Target::Agent(id.clone()));
            assert!(!pending_row.is_primary);

            let opened = manager.open(Request::Open(pending_row.target.clone()))?;
            assert_eq!(opened.key, id);
            assert_eq!(opened.terminal.as_deref(), Some("t1"));

            manager.send(pending_row.target.clone(), "hello")?;

            let rename_err = manager
                .open(Request::Rename {
                    id: id.clone(),
                    name: "renamed".into(),
                })
                .unwrap_err();
            assert!(rename_err.to_string().contains("Finish starting"));

            let promote_err = manager.open(Request::Promote(id.clone())).unwrap_err();
            assert!(promote_err.to_string().contains("Finish starting"));

            let deleted = manager.open(Request::Delete(id.clone()))?;
            assert_eq!(deleted.key, id);
            assert!(deleted.terminal.is_none());
            assert!(manager.store.pending()?.is_empty());
            assert!(!manager.store.state.join("sessions").join(&id).exists());
            Ok(())
        },
    )?;

    let calls = calls.borrow();
    assert!(calls.iter().any(|args| args == &["kill", "t1"]));
    assert!(calls.iter().any(|args| args == &["rm", "t1"]));
    Ok(())
}

#[test]
fn stop_pending_codex_kills_terminal_and_clears_or_commits_by_report() -> Result<()> {
    let (_dir, manager) = setup_manager()?;
    let token = manager.store.launch_token()?;
    let id = token.clone();
    fs::create_dir_all(manager.store.state.join("sessions").join(&id))?;
    manager
        .store
        .reserve(&id, &token, false, false, Harness::Codex)?;

    let name = terminal_name(&token);
    let list_terminal = json!({
        "address": "t1",
        "name": name,
        "state": "live",
        "status": "idle",
    });

    with_hc_mock(
        move |args| match args {
            ["ls", "--all", "--label", label] if label.starts_with("pendragon-launch=") => {
                Ok(json!({ "terminals": [list_terminal.clone()] }))
            }
            ["kill", "t1"] => Ok(json!({})),
            other => bail!("unexpected hc args: {other:?}"),
        },
        || -> Result<()> {
            let stopped = manager.open(Request::Stop(id.clone()))?;
            assert_eq!(stopped.key, id);
            assert!(manager.store.pending()?.is_empty());
            assert!(!manager.store.state.join("sessions").join(&id).exists());
            Ok(())
        },
    )?;

    // When a valid Codex session report already arrived before stop, reconcile commits it first.
    let token2 = manager.store.launch_token()?;
    let id2 = token2.clone();
    let native_id = "11111111-2222-4333-8444-555555555555";
    manager
        .store
        .reserve(&id2, &token2, false, false, Harness::Codex)?;
    fs::write(
        manager.report(&token2),
        serde_json::to_vec(&json!({
            "terminal": "t2",
            "pid": 4321,
            "harness": "codex",
            "session": { "id": native_id, "path": "" },
        }))?,
    )?;
    let list_t2 = json!({
        "address": "t2",
        "name": terminal_name(&token2),
        "state": "live",
        "status": "idle",
    });
    let detail_t2 = json!({
        "address": "t2",
        "state": "live",
        "pid": 4321,
        "status": { "state": "idle", "app": "codex" },
        "labels": { "pendragon-launch": token2 },
    });
    with_hc_mock(
        move |args| match args {
            ["ls", "--all", "--label", label]
                if label.starts_with("pendragon-launch=")
                    || label.starts_with("pendragon-agent=") =>
            {
                Ok(json!({ "terminals": [list_t2.clone()] }))
            }
            ["get", "t2"] => Ok(detail_t2.clone()),
            ["kill", "t2"] => Ok(json!({})),
            other => bail!("unexpected hc args: {other:?}"),
        },
        || -> Result<()> {
            let stopped = manager.open(Request::Stop(id2.clone()))?;
            assert_eq!(stopped.key, id2);
            assert!(manager.store.pending()?.is_empty());
            assert_eq!(manager.store.agents()?.len(), 1);
            Ok(())
        },
    )
}

#[test]
fn committed_codex_without_transcript_deletes_even_when_codex_delete_fails() -> Result<()> {
    let (_dir, manager) = setup_manager()?;
    let token = manager.store.launch_token()?;
    let id = token.clone();
    let native_id = "11111111-2222-4333-8444-555555555555";
    manager
        .store
        .reserve(&id, &token, false, false, Harness::Codex)?;
    manager
        .store
        .commit_launch(&id, &token, "", native_id, false)?;
    fs::write(
        manager.report(&token),
        serde_json::to_vec(&json!({
            "terminal": "t1",
            "pid": 1234,
            "harness": "codex",
            "session": { "id": native_id, "path": "" },
        }))?,
    )?;

    with_hc_mock(
        move |args| match args {
            ["ls", "--all", "--label", label] if label.starts_with("pendragon-agent=") => {
                Ok(json!({
                    "terminals": [{
                        "address": "t1",
                        "state": "live",
                    }]
                }))
            }
            ["kill", "t1"] | ["rm", "t1"] => Ok(json!({})),
            other => bail!("unexpected hc args: {other:?}"),
        },
        || {
            with_delete_mock(
                |_, _, _| {
                    bail!("Codex could not delete the session: Error: failed to delete session")
                },
                || -> Result<()> {
                    manager.open(Request::Delete(id.clone()))?;
                    assert!(manager.store.agents()?.is_empty());
                    assert!(!manager.report(&token).exists());
                    Ok(())
                },
            )
        },
    )
}

#[test]
fn committed_codex_with_transcript_propagates_codex_delete_error() -> Result<()> {
    let (dir, manager) = setup_manager()?;
    let token = manager.store.launch_token()?;
    let id = token.clone();
    let native_id = "11111111-2222-4333-8444-555555555555";
    let transcript = dir.0.join("rollout.jsonl");
    fs::write(
        &transcript,
        format!(
            "{}\n",
            json!({ "type": "session_meta", "payload": { "id": native_id } })
        ),
    )?;
    let transcript_str = transcript.to_str().unwrap().to_owned();
    manager
        .store
        .reserve(&id, &token, false, false, Harness::Codex)?;
    manager
        .store
        .commit_launch(&id, &token, &transcript_str, native_id, false)?;
    fs::write(
        manager.report(&token),
        serde_json::to_vec(&json!({
            "terminal": "t1",
            "pid": 1234,
            "harness": "codex",
            "session": { "id": native_id, "path": transcript_str },
        }))?,
    )?;

    with_hc_mock(
        move |args| match args {
            ["ls", "--all", "--label", label] if label.starts_with("pendragon-agent=") => {
                Ok(json!({ "terminals": [] }))
            }
            other => bail!("unexpected hc args: {other:?}"),
        },
        || {
            with_delete_mock(
                |_, _, _| bail!("Codex could not delete the session: permission denied"),
                || -> Result<()> {
                    let error = manager.open(Request::Delete(id.clone())).unwrap_err();
                    assert!(error.to_string().contains("permission denied"));
                    assert_eq!(manager.store.agents()?.len(), 1);
                    Ok(())
                },
            )
        },
    )
}

#[test]
fn pending_codex_agents_do_not_block_each_other_or_other_agents() -> Result<()> {
    let (dir, manager) = setup_manager()?;
    let t1 = manager.store.launch_token()?;
    let t2 = manager.store.launch_token()?;
    let pi_id = manager.store.launch_token()?;
    let pi_dir = manager.store.state.join("sessions").join(&pi_id);
    fs::create_dir_all(&pi_dir)?;
    let pi_session = pi_dir.join("session.jsonl");
    fs::write(
        &pi_session,
        format!("{}\n", json!({ "type": "session", "id": pi_id })),
    )?;
    let pi_session_str = pi_session.to_str().unwrap().to_owned();
    manager
        .store
        .reserve(&pi_id, &pi_id, false, false, Harness::Pi)?;
    manager
        .store
        .commit_launch(&pi_id, &pi_id, &pi_session_str, &pi_id, false)?;
    fs::write(
        manager.report(&pi_id),
        serde_json::to_vec(&json!({
            "terminal": "tp0",
            "pid": 111,
            "harness": "pi",
            "session": { "id": pi_id, "path": pi_session_str },
        }))?,
    )?;

    manager
        .store
        .reserve(&t1, &t1, false, false, Harness::Codex)?;
    manager
        .store
        .reserve(&t2, &t2, false, false, Harness::Codex)?;

    let term1 = json!({
        "address": "c1",
        "name": terminal_name(&t1),
        "state": "live",
        "status": "idle",
    });
    let term2 = json!({
        "address": "c2",
        "name": terminal_name(&t2),
        "state": "live",
        "status": "idle",
    });
    let list_terms = vec![term1.clone(), term2.clone()];
    let manager_state = manager.store.state.clone();
    let dir_root = dir.0.clone();
    let mock_t1 = t1.clone();
    let mock_t2 = t2.clone();
    let mock_term1 = term1.clone();
    let mock_term2 = term2.clone();
    let mock_pi_id = pi_id.clone();

    with_hc_mock(
        move |args| match args {
            ["ls", "--all", "--label", label] if label.starts_with("pendragon-project=") => {
                Ok(json!({ "terminals": list_terms.clone() }))
            }
            ["ls", "--all", "--label", label] if label.starts_with("pendragon-agent=") => {
                Ok(json!({ "terminals": [] }))
            }
            ["ls", "--all", "--label", label] if label.starts_with("pendragon-launch=") => {
                let token = label.strip_prefix("pendragon-launch=").unwrap();
                if token == mock_t1 {
                    Ok(json!({ "terminals": [mock_term1.clone()] }))
                } else if token == mock_t2 {
                    Ok(json!({ "terminals": [mock_term2.clone()] }))
                } else {
                    Ok(json!({ "terminals": [] }))
                }
            }
            ["run", "--bg", ..] => {
                let launch_label = args
                    .iter()
                    .find(|a| a.starts_with("pendragon-launch="))
                    .unwrap();
                let launch_token = launch_label.strip_prefix("pendragon-launch=").unwrap();
                let is_pi = args.contains(&"pi");
                let addr = if is_pi { "tp1" } else { "c3" };
                if is_pi {
                    let session = if args.contains(&"--session") {
                        pi_session.to_str().unwrap().to_owned()
                    } else {
                        let sdir = manager_state.join("sessions").join(launch_token);
                        fs::create_dir_all(&sdir).unwrap();
                        let spath = sdir.join("session.jsonl");
                        fs::write(
                            &spath,
                            format!("{}\n", json!({ "type": "session", "id": launch_token })),
                        )
                        .unwrap();
                        spath.to_str().unwrap().to_owned()
                    };
                    let session_id = if args.contains(&"--session") {
                        mock_pi_id.clone()
                    } else {
                        launch_token.to_owned()
                    };
                    fs::write(
                        manager_state.join(format!("session-{launch_token}.json")),
                        serde_json::to_vec(&json!({
                            "terminal": addr,
                            "pid": 999,
                            "harness": "pi",
                            "session": { "id": session_id, "path": session },
                        }))
                        .unwrap(),
                    )
                    .unwrap();
                }
                Ok(json!({
                    "address": addr,
                    "state": "live",
                    "pid": 999,
                    "status": { "state": "idle", "app": if is_pi { "pi" } else { "codex" } },
                    "labels": { "pendragon-launch": launch_token },
                }))
            }
            ["get", "tp1"] => Ok(json!({
                "address": "tp1",
                "state": "live",
                "pid": 999,
                "status": { "state": "idle", "app": "pi" },
                "labels": {},
            })),
            ["get", "c3"] => Ok(json!({
                "address": "c3",
                "state": "live",
                "pid": 999,
                "status": { "state": "idle", "app": "codex" },
            })),
            ["label", ..] => Ok(json!({})),
            other => bail!("unexpected hc args in {:?}: {other:?}", dir_root),
        },
        || -> Result<()> {
            let rows = manager.rows(&[term1.clone(), term2.clone()])?;
            assert!(
                rows.iter()
                    .any(|r| r.key == t1 && r.target == Target::Agent(t1.clone()))
            );
            assert!(
                rows.iter()
                    .any(|r| r.key == t2 && r.target == Target::Agent(t2.clone()))
            );

            // Starting a third Codex helper works independently of t1 and t2.
            let new_codex = manager.open(Request::NewAgent(Harness::Codex))?;
            assert_ne!(new_codex.key, t1);
            assert_ne!(new_codex.key, t2);
            assert_eq!(manager.store.pending()?.len(), 3);

            // Resuming an existing exited Pi agent is not blocked by pending Codex agents.
            let resumed = manager.open(Request::Open(Target::Agent(pi_id.clone())))?;
            assert_eq!(resumed.key, pi_id);
            assert_eq!(resumed.terminal.as_deref(), Some("tp1"));

            // Opening primary is not blocked by pending Codex helpers.
            let primary = manager.open(Request::OpenPrimary)?;
            assert_eq!(primary.terminal.as_deref(), Some("tp1"));
            assert!(
                manager
                    .store
                    .agents()?
                    .iter()
                    .any(|a| a["id"] == primary.key && a["primary_agent"] == 1)
            );
            Ok(())
        },
    )
}

#[test]
fn agy_launch_reconcile_resume_and_delete_lifecycle() -> Result<()> {
    let (dir, manager) = setup_manager()?;
    let native_id = "11111111-2222-4333-8444-555555555555";
    let logs = dir.0.join(native_id).join(".system_generated").join("logs");
    fs::create_dir_all(&logs)?;
    let transcript = logs.join("transcript.jsonl");
    fs::write(
        &transcript,
        format!(
            "{}\n",
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "content": "<USER_REQUEST>\nFix failing agy tests\n</USER_REQUEST>"
            })
        ),
    )?;
    let transcript_str = transcript.to_str().unwrap().to_owned();
    let calls: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let calls_for_mock = calls.clone();
    let live = Rc::new(RefCell::new(true));
    let live_for_mock = live.clone();
    let current_token: Rc<RefCell<String>> = Rc::default();
    let token_for_mock = current_token.clone();

    with_hc_mock(
        move |args| {
            calls_for_mock
                .borrow_mut()
                .push(args.iter().map(|arg| (*arg).to_owned()).collect());
            match args {
                ["ls", "--all", "--label", label] if label.starts_with("pendragon-project=") => {
                    let tok = token_for_mock.borrow();
                    if *live_for_mock.borrow() && !tok.is_empty() {
                        Ok(json!({
                            "terminals": [{
                                "address": "a1",
                                "name": terminal_name(&tok),
                                "state": "live",
                                "status": "idle",
                            }]
                        }))
                    } else {
                        Ok(json!({ "terminals": [] }))
                    }
                }
                ["ls", "--all", "--label", label] if label.starts_with("pendragon-agent=") => {
                    if *live_for_mock.borrow() {
                        Ok(json!({
                            "terminals": [{
                                "address": "a1",
                                "state": "live",
                            }]
                        }))
                    } else {
                        Ok(json!({ "terminals": [] }))
                    }
                }
                ["ls", "--all", "--label", label] if label.starts_with("pendragon-launch=") => {
                    if *live_for_mock.borrow() {
                        Ok(json!({
                            "terminals": [{
                                "address": "a1",
                                "name": terminal_name(&token_for_mock.borrow()),
                                "state": "live",
                            }]
                        }))
                    } else {
                        Ok(json!({ "terminals": [] }))
                    }
                }
                ["run", "--bg", ..] => {
                    assert!(args.contains(&"AGY_CLI_OSC7501=on"));
                    assert!(args.iter().any(|a| a.starts_with("PENDRAGON_AGY_REPORT=")));
                    assert!(args.iter().any(|a| a.starts_with("PENDRAGON_AGY_HOOK=")));
                    let launch_label = args
                        .iter()
                        .find(|a| a.starts_with("pendragon-launch="))
                        .unwrap();
                    *token_for_mock.borrow_mut() = launch_label
                        .strip_prefix("pendragon-launch=")
                        .unwrap()
                        .into();
                    *live_for_mock.borrow_mut() = true;
                    Ok(json!({
                        "address": "a1",
                        "state": "live",
                        "pid": 777,
                        "status": { "state": "idle", "app": "agy" },
                        "labels": { "pendragon-launch": token_for_mock.borrow().clone() },
                    }))
                }
                ["get", "a1"] => Ok(json!({
                    "address": "a1",
                    "state": if *live_for_mock.borrow() { "live" } else { "finished" },
                    "pid": 777,
                    "status": { "state": "idle", "app": "agy" },
                    "labels": { "pendragon-launch": token_for_mock.borrow().clone() },
                })),
                ["kill", "a1"] => {
                    *live_for_mock.borrow_mut() = false;
                    Ok(json!({}))
                }
                ["rm", "a1"] => Ok(json!({})),
                ["ls", "--all"] => Ok(json!({ "terminals": [] })),
                other => bail!("unexpected hc args: {other:?}"),
            }
        },
        || -> Result<()> {
            let launched = manager.open(Request::NewAgent(Harness::Agy))?;
            let id = launched.key;
            let token = current_token.borrow().clone();

            let pending_rows = manager.rows(&[])?;
            let pending_row = pending_rows.iter().find(|r| r.key == id).unwrap();
            assert_eq!(pending_row.target, Target::Agent(id.clone()));
            assert!(pending_row.title.starts_with("Agy — pending session"));

            // Simulate --agy-hook writing the session report once a turn begins.
            fs::write(
                manager.report(&token),
                serde_json::to_vec(&json!({
                    "terminal": "a1",
                    "pid": 777,
                    "harness": "agy",
                    "session": { "id": native_id, "path": transcript_str },
                }))?,
            )?;

            let rows = manager.rows(&[])?;
            let committed_row = rows.iter().find(|r| r.key == id).unwrap();
            assert!(committed_row.title.contains("Fix failing agy tests"));
            assert!(manager.store.pending()?.is_empty());

            // Stop and resume via `--resume <native_id>`.
            manager.open(Request::Stop(id.clone()))?;
            let resumed = manager.open(Request::Open(Target::Agent(id.clone())))?;
            assert_eq!(resumed.key, id);
            assert_eq!(resumed.terminal.as_deref(), Some("a1"));

            // Even before the resumed session's hook updates its new launch report,
            // rows() should show a single live row for the agent rather than a duplicate
            // pending entry + exited entry.
            let resumed_rows = manager.rows(&[])?;
            let matching: Vec<_> = resumed_rows
                .iter()
                .filter(|r| r.target == Target::Agent(id.clone()))
                .collect();
            assert_eq!(matching.len(), 1);
            assert_eq!(matching[0].key, id);
            assert_eq!(matching[0].terminal.as_deref(), Some("a1"));
            assert!(matching[0].title.contains("Fix failing agy tests"));
            assert!(matching[0].title.contains("idle"));
            assert!(!matching[0].title.contains("exited · resume"));
            assert!(!matching[0].title.contains("pending session"));

            let deleted_hooks: Rc<RefCell<Vec<(Harness, String)>>> = Rc::default();
            let deleted_for_mock = deleted_hooks.clone();
            with_delete_mock(
                move |harness, session_id, _| {
                    deleted_for_mock
                        .borrow_mut()
                        .push((harness, session_id.to_owned()));
                    Ok(())
                },
                || manager.open(Request::Delete(id.clone())),
            )?;
            assert_eq!(
                deleted_hooks.borrow().as_slice(),
                &[(Harness::Agy, native_id.to_owned())]
            );
            assert!(manager.store.agents()?.is_empty());
            Ok(())
        },
    )?;

    let calls = calls.borrow();
    assert!(
        calls
            .iter()
            .any(|args| args.windows(2).any(|w| w == ["--resume", native_id]))
    );
    Ok(())
}

#[test]
fn send_to_exited_agent_resumes_and_waits_for_idle() -> Result<()> {
    let (_dir, manager) = setup_manager()?;
    let pi_id = manager.store.launch_token()?;
    let pi_dir = manager.store.state.join("sessions").join(&pi_id);
    fs::create_dir_all(&pi_dir)?;
    let pi_session = pi_dir.join("session.jsonl");
    fs::write(
        &pi_session,
        format!("{}\n", json!({ "type": "session", "id": pi_id })),
    )?;
    let pi_session_str = pi_session.to_str().unwrap().to_owned();
    manager
        .store
        .reserve(&pi_id, &pi_id, false, false, Harness::Pi)?;
    manager
        .store
        .commit_launch(&pi_id, &pi_id, &pi_session_str, &pi_id, false)?;
    fs::write(
        manager.report(&pi_id),
        serde_json::to_vec(&json!({
            "terminal": "tp0",
            "pid": 100,
            "harness": "pi",
            "session": { "id": pi_id, "path": pi_session_str },
        }))?,
    )?;

    let agy_id = manager.store.launch_token()?;
    let agy_native = "11111111-2222-4333-8444-555555555555";
    manager
        .store
        .reserve(&agy_id, &agy_id, false, false, Harness::Agy)?;
    manager
        .store
        .commit_launch(&agy_id, &agy_id, "", agy_native, false)?;
    fs::write(
        manager.report(&agy_id),
        serde_json::to_vec(&json!({
            "terminal": "ta0",
            "pid": 200,
            "harness": "agy",
            "session": { "id": agy_native, "path": "" },
        }))?,
    )?;

    let sent: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
    let sent_for_mock = sent.clone();
    let agy_gets = Rc::new(RefCell::new(0usize));
    let agy_gets_for_mock = agy_gets.clone();
    let manager_state = manager.store.state.clone();
    let pi_id_for_mock = pi_id.clone();
    let pi_session_for_mock = pi_session_str.clone();

    with_hc_mock(
        move |args| match args {
            ["ls", "--all", "--label", label] if label.starts_with("pendragon-agent=") => {
                Ok(json!({ "terminals": [] }))
            }
            ["ls", "--all", "--label", label] if label.starts_with("pendragon-project=") => {
                Ok(json!({ "terminals": [] }))
            }
            ["run", "--bg", ..] => {
                let launch_label = args
                    .iter()
                    .find(|a| a.starts_with("pendragon-launch="))
                    .unwrap();
                let launch_token = launch_label.strip_prefix("pendragon-launch=").unwrap();
                let is_pi = args.contains(&"pi");
                let addr = if is_pi { "tp1" } else { "ta1" };
                if is_pi {
                    fs::write(
                        manager_state.join(format!("session-{launch_token}.json")),
                        serde_json::to_vec(&json!({
                            "terminal": addr,
                            "pid": 901,
                            "harness": "pi",
                            "session": { "id": pi_id_for_mock, "path": pi_session_for_mock },
                        }))
                        .unwrap(),
                    )
                    .unwrap();
                }
                Ok(json!({
                    "address": addr,
                    "state": "live",
                    "pid": 901,
                    "status": { "state": "idle", "app": if is_pi { "pi" } else { "agy" } },
                    "labels": { "pendragon-launch": launch_token },
                }))
            }
            ["get", "tp1"] => Ok(json!({
                "address": "tp1",
                "state": "live",
                "pid": 901,
                "status": { "state": "idle", "app": "pi" },
                "labels": {},
            })),
            ["get", "ta1"] => {
                let mut count = agy_gets_for_mock.borrow_mut();
                *count += 1;
                // First check from finish() sees app="agy"; wait_for_idle sees unknown then idle.
                let state = if *count <= 2 { "unknown" } else { "idle" };
                Ok(json!({
                    "address": "ta1",
                    "state": "live",
                    "pid": 902,
                    "status": { "state": state, "app": "agy" },
                }))
            }
            ["label", ..] => Ok(json!({})),
            ["send", "--if", "idle", "--", addr, msg] => {
                sent_for_mock
                    .borrow_mut()
                    .push(((*addr).to_owned(), (*msg).to_owned()));
                Ok(json!({}))
            }
            other => bail!("unexpected hc args: {other:?}"),
        },
        || -> Result<()> {
            manager.send(Target::Agent(pi_id.clone()), "hello pi")?;
            manager.send(Target::Agent(agy_id.clone()), "hello agy")?;
            Ok(())
        },
    )?;

    assert_eq!(
        sent.borrow().as_slice(),
        &[
            ("tp1".into(), "hello pi".into()),
            ("ta1".into(), "hello agy".into()),
        ]
    );
    assert!(*agy_gets.borrow() >= 3);
    Ok(())
}
