mod rows;
use crate::{
    core::{hc, list, terminal_name},
    pi::{Harness, Session, read_report, running},
    store::Store,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    env, fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
#[derive(Debug)]
pub struct Row {
    pub project: String,
    pub key: String,
    pub title: String,
    pub target: Target,
    pub activity: Activity,
    pub is_primary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Working,
    Blocked,
    Other,
}

impl From<&str> for Activity {
    fn from(status: &str) -> Self {
        match status {
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Target {
    Project { available: bool },
    Primary,
    Agent(String),
    Terminal(String),
}

#[derive(Debug)]
pub enum Request {
    Open(Target),
    OpenPrimary,
    NewAgent(Harness),
    FreshPrimary(Harness),
    Promote(String),
    Stop(String),
    Delete(String),
    Rename { id: String, name: String },
    Send { target: Target, message: String },
}

#[derive(Clone, Copy)]
enum LaunchMode {
    Open,
    NewAgent,
    FreshPrimary,
}

impl LaunchMode {
    fn attaches(self) -> bool {
        matches!(self, Self::Open)
    }
}

enum PendingTarget<'a> {
    Any,
    Primary,
    Agent(&'a str),
    Harness(Harness),
}

pub struct Opened {
    pub key: String,
    pub terminal: Option<String>,
}

pub struct Manager {
    root: PathBuf,
    pub(crate) store: Store,
}

pub(crate) fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .with_context(|| format!("Missing {key} in response"))
}

impl Manager {
    pub fn new(root: PathBuf, store: Store) -> Self {
        Self { root, store }
    }
    fn project_terminals(&self) -> Result<Vec<Value>> {
        list(&format!("pendragon-project={}", self.store.project))
    }

    pub fn open(&self, request: Request) -> Result<Opened> {
        if let Request::Delete(id) = request {
            return self.delete(id);
        }
        if let Request::Stop(id) = request {
            return self.stop(id);
        }
        if let Request::Rename { id, name } = request {
            self.store.rename(&id, &name)?;
            return Ok(Opened {
                key: id,
                terminal: None,
            });
        }
        if let Request::Promote(id) = request {
            let _lock = self.store.lock()?;
            self.store.promote(&id)?;
            return Ok(Opened {
                key: id,
                terminal: None,
            });
        }
        if let Request::Open(Target::Terminal(address)) = &request {
            ensure!(
                hc(&["get", address])?["state"] == "live",
                "This terminal has exited"
            );
            return Ok(Opened {
                key: address.clone(),
                terminal: Some(address.clone()),
            });
        }
        let mode = match request {
            Request::Open(_) | Request::OpenPrimary => LaunchMode::Open,
            Request::NewAgent(_) => LaunchMode::NewAgent,
            Request::FreshPrimary(_) => LaunchMode::FreshPrimary,
            Request::Promote(_) => unreachable!(),
            Request::Send { .. } => unreachable!(),
            Request::Rename { .. } => unreachable!(),
            Request::Stop(_) => unreachable!(),
            Request::Delete(_) => unreachable!(),
        };
        let harness = match request {
            Request::NewAgent(harness) | Request::FreshPrimary(harness) => harness,
            _ => Harness::Pi,
        };
        let _lock = self.store.lock()?;
        let agents = self.store.agents()?;
        let pending_target = match request {
            Request::OpenPrimary => PendingTarget::Primary,
            Request::NewAgent(harness) | Request::FreshPrimary(harness) => {
                PendingTarget::Harness(harness)
            }
            _ => PendingTarget::Any,
        };
        let existing = match request {
            Request::NewAgent(_) | Request::FreshPrimary(_) => None,
            Request::Promote(_) => unreachable!(),
            Request::Send { .. } => unreachable!(),
            Request::Rename { .. } => unreachable!(),
            Request::Stop(_) => unreachable!(),
            Request::Delete(_) => unreachable!(),
            Request::Open(Target::Primary) | Request::OpenPrimary => {
                agents.iter().find(|a| a["primary_agent"] == 1)
            }
            Request::Open(Target::Agent(id)) => Some(
                agents
                    .iter()
                    .find(|a| a["id"] == id)
                    .context("Agent no longer exists")?,
            ),
            Request::Open(Target::Terminal(_)) => {
                unreachable!("terminal requests return before locking")
            }
            Request::Open(Target::Project { .. }) => bail!("Select an agent to attach."),
        };
        match existing {
            Some(agent) => self.open_agent(agent, &agents),
            None => match self.recover_pending(&agents, mode, pending_target)? {
                Some(opened) => Ok(opened),
                None => self.launch(None, mode, harness),
            },
        }
    }

    fn stop(&self, id: String) -> Result<Opened> {
        let _lock = self.store.lock()?;
        let agents = self.store.agents()?;
        let agent = agents
            .iter()
            .find(|a| a["id"] == id)
            .context("Agent no longer exists")?;
        let terminal = self
            .live_agent(&id, field(agent, "token")?)?
            .context("This agent has already exited.")?;
        hc(&["kill", field(&terminal, "address")?])?;
        Ok(Opened {
            key: id,
            terminal: None,
        })
    }

    fn delete(&self, id: String) -> Result<Opened> {
        let _lock = self.store.lock()?;
        let agents = self.store.agents()?;
        let agent = agents
            .iter()
            .find(|a| a["id"] == id)
            .context("Agent no longer exists")?;
        ensure!(
            agent["primary_agent"] != 1,
            "Promote another agent before deleting the primary."
        );
        ensure!(
            !self
                .store
                .pending()?
                .iter()
                .any(|attempt| attempt["id"] == id),
            "Finish reconciling this agent's pending launch before deleting it."
        );
        let report_path = self.report(field(agent, "token")?);
        let session = read_report(&report_path)?
            .session
            .context("Agent session association is unresolved")?;
        let path = PathBuf::from(&session.path);
        let owned = self.store.state.join("sessions").join(&id);
        let harness = Harness::from_field(&agent["harness"]);
        ensure!(
            session.harness == harness,
            "Session report belongs to a different harness"
        );
        if harness == Harness::Codex {
            ensure!(
                agent["native_id"] == session.id && session.verify()?,
                "Codex session association is unresolved"
            );
        } else {
            ensure!(
                path.parent() == Some(owned.as_path())
                    && path.extension().is_some_and(|ext| ext == "jsonl"),
                "This Pi session is outside the agent's session directory."
            );
            let present = session.verify()?;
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
        }
        for terminal in list(&format!("pendragon-agent={id}"))? {
            let address = field(&terminal, "address")?;
            if terminal["state"] == "live" {
                hc(&["kill", address])?;
            }
            hc(&["rm", address])?;
        }
        let latest = read_report(&report_path)?
            .session
            .context("Agent session association is unresolved")?;
        ensure!(
            latest.path == session.path && latest.id == session.id,
            "The agent switched sessions during cleanup. Review the agent and retry deletion."
        );
        if harness == Harness::Codex {
            crate::codex::delete(&session.id, &self.root)?;
        } else if latest.verify()? {
            remove_if_present(fs::remove_file(&path))?;
        }
        self.store.forget(&id)?;
        let _ = fs::remove_file(report_path);
        Ok(Opened {
            key: id,
            terminal: None,
        })
    }

    fn open_agent(&self, agent: &Value, agents: &[Value]) -> Result<Opened> {
        let id = field(agent, "id")?;
        let token = field(agent, "token")?;
        let pending = self.store.pending()?;
        let resuming = pending.iter().any(|attempt| attempt["id"] == id);
        let live = if resuming {
            None
        } else {
            self.live_agent(id, token)?
        };
        if live.is_none()
            && let Some(opened) =
                self.recover_pending(agents, LaunchMode::Open, PendingTarget::Agent(id))?
        {
            return Ok(opened);
        }
        let session = read_report(&self.report(token))?
            .session
            .context("Agent session association is unresolved")?;
        ensure!(
            session.harness == Harness::from_field(&agent["harness"]),
            "Session report belongs to a different harness"
        );
        if !session.verify()? {
            ensure!(
                live.is_none(),
                "Agent session is missing for a live terminal."
            );
            self.store.forget(id)?;
            bail!("Agent session is missing. Removed the stale agent record.");
        }
        self.store
            .update_session(id, &session.path, &session.id, None)?;
        if let Some(terminal) = live {
            return Ok(Opened {
                key: id.into(),
                terminal: Some(field(&terminal, "address")?.into()),
            });
        }
        let harness = session.harness;
        self.launch(Some((id, session)), LaunchMode::Open, harness)
    }

    fn live_agent(&self, id: &str, token: &str) -> Result<Option<Value>> {
        for terminal in list(&format!("pendragon-agent={id}"))? {
            if terminal["state"] == "live" {
                let address = field(&terminal, "address")?;
                let details = hc(&["get", address])?;
                let report = read_report(&self.report(token))?;
                ensure!(
                    running(&details, &report),
                    "Existing terminal {address} is live but its agent process is unverified"
                );
                return Ok(Some(details));
            }
        }
        Ok(None)
    }

    pub fn send(&self, target: Target, message: &str) -> Result<()> {
        ensure!(!message.trim().is_empty(), "Enter a message first.");
        let terminal = match target {
            Target::Primary | Target::Project { .. } => {
                bail!("Start an agent before sending a message.")
            }
            Target::Terminal(address) => hc(&["get", &address])?,
            Target::Agent(id) => {
                let agents = self.store.agents()?;
                let agent = agents
                    .iter()
                    .find(|agent| agent["id"] == id)
                    .context("Agent no longer exists")?;
                self.live_agent(&id, field(agent, "token")?)?
                    .context("Agent has exited. Resume it before sending a message.")?
            }
        };
        ensure!(terminal["state"] == "live", "This terminal has exited.");
        let status = terminal["status"]["state"].as_str().unwrap_or("unknown");
        ensure!(
            status != "blocked",
            "Agent is blocked. Attach to answer its prompt."
        );
        ensure!(
            status == "idle",
            "Agent is {status}. Sending requires an idle agent."
        );
        // Core checks the status again at delivery. Never force input into a dialog.
        hc(&[
            "send",
            "--if",
            "idle",
            "--",
            field(&terminal, "address")?,
            message,
        ])?;
        Ok(())
    }

    fn launch(
        &self,
        resume: Option<(&str, Session)>,
        mode: LaunchMode,
        harness: Harness,
    ) -> Result<Opened> {
        // Confirm that Core is reachable before changing the primary.
        self.project_terminals()?;
        let token = self.store.launch_token()?;
        let token = token.as_str();
        let id = resume.as_ref().map_or(token, |(id, _)| *id);
        let state_dir = self.store.state.join("sessions").join(id);
        fs::create_dir_all(&state_dir)?;
        self.store.reserve(
            id,
            token,
            !matches!(mode, LaunchMode::NewAgent),
            resume.is_some(),
            harness,
        )?;
        let name = terminal_name(token);
        let project_label = format!("pendragon-project={}", self.store.project);
        let agent_label = format!("pendragon-agent={id}");
        let launch_label = format!("pendragon-launch={token}");
        let harness_label = format!("pendragon-harness={}", harness.slug());
        let path = format!("PATH={}", env::var("PATH")?);
        let report = self.report(token);
        let mut argv = vec![
            "run",
            "--bg",
            "--no-parent",
            "--name",
            &name,
            "--cwd",
            self.root.to_str().context("Project path is not UTF-8")?,
            "--label",
            &project_label,
            "--label",
            &agent_label,
            "--label",
            &launch_label,
            "--label",
            &harness_label,
            "--",
            "/usr/bin/env",
            &path,
        ];
        let extension = crate::pi::extension_path(&self.store.state);
        let pi_report = format!("PENDRAGON_REPORT={}", report.display());
        let codex_report = format!("PENDRAGON_CODEX_REPORT={}", report.display());
        let executable = env::current_exe()?;
        let hook = format!("PENDRAGON_CODEX_HOOK={}", executable.display());
        match harness {
            Harness::Pi => argv.extend([
                "PI_PROGRAM_STATUS=1",
                &pi_report,
                "pi",
                "--extension",
                extension.to_str().context("State path is not UTF-8")?,
                "--session-dir",
                state_dir.to_str().context("Session path is not UTF-8")?,
                if resume.is_some() {
                    "--session"
                } else {
                    "--session-id"
                },
                resume
                    .as_ref()
                    .map_or(id, |(_, session)| session.path.as_str()),
            ]),
            Harness::Codex => {
                argv.extend([
                    &codex_report,
                    &hook,
                    "/bin/sh",
                    "-c",
                    crate::codex::LAUNCH,
                    "pendragon-codex",
                    "--no-daemon",
                ]);
                if let Some((_, session)) = &resume {
                    argv.extend(["resume", &session.id]);
                }
            }
        }
        let terminal = match hc(&argv) {
            Ok(terminal) => terminal,
            Err(error) => self.find_attempt(token)?.ok_or(error)?,
        };
        let agents = self.store.agents()?;
        self.finish(
            id,
            token,
            &terminal,
            agents.iter().find(|a| a["id"] == id),
            mode,
            harness,
        )
    }

    fn reconcile_ready_launch(&self) -> Result<()> {
        if self.store.pending()?.is_empty() {
            return Ok(());
        }
        let Ok(_lock) = self.store.lock() else {
            return Ok(());
        };
        let pending = self.store.pending()?;
        let Some(attempt) = pending.first() else {
            return Ok(());
        };
        let token = field(attempt, "token")?;
        let harness = Harness::from_field(&attempt["harness"]);
        let Ok(report) = read_report(&self.report(token)) else {
            return Ok(());
        };
        let Some(terminal) = self.find_attempt(token)? else {
            return Ok(());
        };
        let details = hc(&["get", field(&terminal, "address")?])?;
        let id = field(attempt, "id")?;
        let agents = self.store.agents()?;
        let existing = agents.iter().find(|agent| agent["id"] == id);
        if running(&details, &report)
            && let Some(session) = report.session
            && session_matches(id, existing, &session, harness)
            && session.verify().unwrap_or(false)
        {
            self.commit_ready_launch(id, token, &details, existing, &session)?;
        }
        Ok(())
    }

    fn recover_pending(
        &self,
        agents: &[Value],
        mode: LaunchMode,
        target: PendingTarget<'_>,
    ) -> Result<Option<Opened>> {
        let pending = self.store.pending()?;
        if let Some(attempt) = pending.first() {
            let token = field(attempt, "token")?;
            if let Some(terminal) = self.find_attempt(token)? {
                let id = field(attempt, "id")?;
                let harness = Harness::from_field(&attempt["harness"]);
                match target {
                    PendingTarget::Harness(expected) => ensure!(
                        expected == harness,
                        "A {} launch is pending. Complete it before launching {}.",
                        harness.name(),
                        expected.name(),
                    ),
                    PendingTarget::Primary => ensure!(
                        attempt["make_primary"] == 1 && attempt["resume"] == 0,
                        "A helper launch is pending. Complete its startup before opening the primary."
                    ),
                    PendingTarget::Agent(expected) => ensure!(
                        expected == id,
                        "Another agent launch is pending. Complete its startup before resuming this agent."
                    ),
                    PendingTarget::Any => (),
                }
                let existing = agents.iter().find(|agent| agent["id"] == id);
                return self
                    .finish(id, token, &terminal, existing, mode, harness)
                    .map(Some);
            }
            ensure!(
                attempt["age"].as_i64().unwrap_or_default() >= 30,
                "Waiting to reconcile an earlier launch. Try again shortly."
            );
            self.discard(field(attempt, "id")?, token, attempt["resume"] == 1)?;
        }

        Ok(None)
    }
    fn find_attempt(&self, token: &str) -> Result<Option<Value>> {
        let mut matches = list(&format!("pendragon-launch={token}"))?;
        if matches.is_empty() {
            let name = terminal_name(token);
            let all = hc(&["ls", "--all"])?;
            matches.extend(
                all["terminals"]
                    .as_array()
                    .context("Missing terminal list")?
                    .iter()
                    .filter(|t| {
                        t["name"] == name && !t["address"].as_str().unwrap_or("").contains('/')
                    })
                    .cloned(),
            );
        }
        ensure!(
            matches.len() <= 1,
            "Multiple terminals match the pending launch"
        );
        Ok(matches.pop())
    }

    fn report(&self, token: &str) -> PathBuf {
        self.store.state.join(format!("session-{token}.json"))
    }

    fn discard(&self, id: &str, token: &str, resume: bool) -> Result<()> {
        remove_if_present(fs::remove_file(self.report(token)))?;
        remove_if_present(fs::remove_file(
            self.store.state.join(format!("session-{token}.json.tmp")),
        ))?;
        if !resume {
            remove_if_present(fs::remove_dir_all(
                self.store.state.join("sessions").join(id),
            ))?;
        }
        self.store.clear_pending(token)?;
        Ok(())
    }

    fn finish(
        &self,
        id: &str,
        token: &str,
        terminal: &Value,
        existing: Option<&Value>,
        mode: LaunchMode,
        harness: Harness,
    ) -> Result<Opened> {
        let address = field(terminal, "address")?;
        let deadline = Instant::now()
            + if harness == Harness::Codex {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(12)
            };
        while Instant::now() < deadline {
            let details = hc(&["get", address])?;
            if details["state"] == "finished" && details["reason"] != "spawn_pending" {
                if harness == Harness::Codex {
                    self.discard(id, token, existing.is_some())?;
                    bail!(
                        "Codex exited during startup. Run hc read {address} to see its startup output."
                    );
                }
                hc(&["rm", address])?;
                self.discard(id, token, existing.is_some())?;
                bail!("{} exited before startup completed", harness.name());
            }
            if let Ok(report) = read_report(&self.report(token))
                && running(&details, &report)
                && let Some(session) = report.session
            {
                if !session_matches(id, existing, &session, harness) {
                    hc(&["kill", address])?;
                    hc(&["rm", address])?;
                    self.discard(id, token, existing.is_some())?;
                    bail!(
                        "{} opened a different session than requested",
                        harness.name()
                    );
                }
                if session.verify()? {
                    self.commit_ready_launch(id, token, &details, existing, &session)?;
                    return Ok(Opened {
                        key: id.into(),
                        terminal: mode.attaches().then(|| address.into()),
                    });
                }
            }
            if harness == Harness::Codex
                && details["state"] == "live"
                && details["status"]["app"] == "codex"
            {
                return Ok(Opened {
                    key: existing.map_or(id, |_| address).into(),
                    terminal: mode.attaches().then(|| address.into()),
                });
            }
            thread::sleep(Duration::from_millis(200));
        }
        if harness == Harness::Codex {
            // The Core terminal can be used before Codex runs a session hook.
            // The snapshot reconciles the reservation when its report arrives.
            return Ok(Opened {
                key: existing.map_or(id, |_| address).into(),
                terminal: mode.attaches().then(|| address.into()),
            });
        }
        bail!(
            "Pi startup is pending. Complete any startup prompt with hc attach {address}, then retry."
        )
    }

    fn commit_ready_launch(
        &self,
        id: &str,
        token: &str,
        terminal: &Value,
        existing: Option<&Value>,
        session: &Session,
    ) -> Result<()> {
        if terminal["labels"]["pendragon-launch"] != token {
            hc(&[
                "label",
                field(terminal, "address")?,
                &format!("pendragon-project={}", self.store.project),
                &format!("pendragon-agent={id}"),
                &format!("pendragon-launch={token}"),
                &format!("pendragon-harness={}", session.harness.slug()),
            ])?;
        }
        self.store
            .commit_launch(id, token, &session.path, &session.id, existing.is_some())
    }
}

fn session_matches(
    id: &str,
    existing: Option<&Value>,
    session: &Session,
    harness: Harness,
) -> bool {
    if session.harness != harness {
        return false;
    }
    match existing {
        Some(agent) => {
            agent["native_id"] == session.id
                && (harness == Harness::Codex || agent["session"] == session.path)
        }
        None => harness == Harness::Codex || session.id == id,
    }
}

fn remove_if_present(result: std::io::Result<()>) -> Result<()> {
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}
