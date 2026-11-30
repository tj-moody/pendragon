mod rows;
use crate::{
    core::{hc, list, terminal_name},
    pi::{Session, read_report, running},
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
    pub key: String,
    pub title: String,
    pub target: Target,
    pub activity: Activity,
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
    Primary,
    Agent(String),
    Terminal(String),
}

#[derive(Debug)]
pub enum Request {
    Open(Target),
    NewAgent,
    FreshPrimary,
    Promote(String),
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

pub struct Opened {
    pub key: String,
    pub terminal: Option<String>,
}

pub struct Manager {
    root: PathBuf,
    store: Store,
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
            Request::Open(_) => LaunchMode::Open,
            Request::NewAgent => LaunchMode::NewAgent,
            Request::FreshPrimary => LaunchMode::FreshPrimary,
            Request::Promote(_) => unreachable!(),
        };
        let _lock = self.store.lock()?;
        let agents = self.store.agents()?;
        if let Some(opened) = self.recover_pending(&agents, mode)? {
            return Ok(opened);
        }
        let existing = match request {
            Request::NewAgent | Request::FreshPrimary => None,
            Request::Promote(_) => unreachable!(),
            Request::Open(Target::Primary) => agents.iter().find(|a| a["primary_agent"] == 1),
            Request::Open(Target::Agent(id)) => Some(
                agents
                    .iter()
                    .find(|a| a["id"] == id)
                    .context("Agent no longer exists")?,
            ),
            Request::Open(Target::Terminal(_)) => {
                unreachable!("terminal requests return before locking")
            }
        };
        match existing {
            Some(agent) => self.open_agent(agent),
            None => self.launch(None, mode),
        }
    }

    fn open_agent(&self, agent: &Value) -> Result<Opened> {
        let id = field(agent, "id")?;
        let token = field(agent, "token")?;
        let session = read_report(&self.report(token))?
            .session
            .context("Pi session association is unresolved")?;
        if !session.verify()? {
            self.store.forget(id)?;
            bail!("Pi session is missing. Removed the stale agent record.");
        }
        self.store
            .update_session(id, &session.path, &session.id, None)?;
        for terminal in list(&format!("pendragon-agent={id}"))? {
            if terminal["state"] == "live" {
                let address = field(&terminal, "address")?;
                let details = hc(&["get", address])?;
                let report = read_report(&self.report(token))?;
                ensure!(
                    running(&details, &report),
                    "Existing terminal {address} is live but its Pi process is unverified"
                );
                return Ok(Opened {
                    key: id.into(),
                    terminal: Some(address.into()),
                });
            }
        }
        self.launch(Some((id, session)), LaunchMode::Open)
    }

    fn launch(&self, resume: Option<(&str, Session)>, mode: LaunchMode) -> Result<Opened> {
        // Confirm that Core is reachable before changing the primary.
        self.project_terminals()?;
        let token = self.store.launch_token()?;
        let token = token.as_str();
        let id = resume.as_ref().map_or(token, |(id, _)| *id);
        let state_dir = self.store.state.join("sessions").join(id);
        let extension = self.store.state.join("pendragon-session.ts");
        fs::create_dir_all(&state_dir)?;
        let temporary = self.store.state.join(format!("extension-{token}.tmp"));
        fs::write(&temporary, include_str!("pi_extension.ts"))?;
        fs::rename(temporary, &extension)?;
        self.store.reserve(
            id,
            token,
            !matches!(mode, LaunchMode::NewAgent),
            resume.is_some(),
        )?;
        let argv = [
            "run",
            "--bg",
            "--no-parent",
            "--name",
            &terminal_name(token),
            "--cwd",
            self.root.to_str().context("Project path is not UTF-8")?,
            "--label",
            &format!("pendragon-project={}", self.store.project),
            "--label",
            &format!("pendragon-agent={id}"),
            "--label",
            &format!("pendragon-launch={token}"),
            "--label",
            "pendragon-harness=pi",
            "--",
            "/usr/bin/env",
            &format!("PATH={}", env::var("PATH")?),
            "PI_PROGRAM_STATUS=1",
            &format!("PENDRAGON_REPORT={}", self.report(token).display()),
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
        ];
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
        )
    }

    fn recover_pending(&self, agents: &[Value], mode: LaunchMode) -> Result<Option<Opened>> {
        let pending = self.store.pending()?;
        if let Some(attempt) = pending.first() {
            let token = field(attempt, "token")?;
            if let Some(terminal) = self.find_attempt(token)? {
                let id = field(attempt, "id")?;
                let existing = agents.iter().find(|agent| agent["id"] == id);
                return self.finish(id, token, &terminal, existing, mode).map(Some);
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
    ) -> Result<Opened> {
        let address = field(terminal, "address")?;
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            let details = hc(&["get", address])?;
            if details["state"] == "finished" && details["reason"] != "spawn_pending" {
                hc(&["rm", address])?;
                self.discard(id, token, existing.is_some())?;
                bail!("Pi exited before startup completed");
            }
            if let Ok(report) = read_report(&self.report(token))
                && running(&details, &report)
                && let Some(session) = report.session
            {
                let matches = existing.map_or(session.id == id, |a| {
                    a["session"] == session.path && a["native_id"] == session.id
                });
                if !matches {
                    hc(&["kill", address])?;
                    hc(&["rm", address])?;
                    self.discard(id, token, existing.is_some())?;
                    bail!("Pi opened a different session than requested");
                }
                if session.verify()? {
                    if details["labels"]["pendragon-launch"] != token {
                        hc(&[
                            "label",
                            address,
                            &format!("pendragon-project={}", self.store.project),
                            &format!("pendragon-agent={id}"),
                            &format!("pendragon-launch={token}"),
                            "pendragon-harness=pi",
                        ])?;
                    }
                    self.store.commit_launch(
                        id,
                        token,
                        &session.path,
                        &session.id,
                        existing.is_some(),
                    )?;
                    return Ok(Opened {
                        key: id.into(),
                        terminal: mode.attaches().then(|| address.into()),
                    });
                }
            }
            thread::sleep(Duration::from_millis(200));
        }
        bail!(
            "Pi startup is pending in {address}. Complete any startup prompt with hc attach {address}, then retry."
        )
    }
}

fn remove_if_present(result: std::io::Result<()>) -> Result<()> {
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}
