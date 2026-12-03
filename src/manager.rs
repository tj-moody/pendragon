mod launch;
mod rows;
#[cfg(test)]
mod tests;

use crate::{
    core::{hc, list},
    harness::{Harness, read_report, running, valid_uuid},
    store::Store,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{collections::HashSet, fs, path::PathBuf, thread, time::Instant};

#[derive(Clone, Debug)]
pub struct Row {
    pub project: String,
    pub key: String,
    pub title: String,
    pub target: Target,
    pub terminal: Option<String>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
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
    Refresh,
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
    Primary,
    Agent(&'a str),
}

#[derive(Debug)]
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

pub(super) fn kill_and_remove_terminal(address: &str, live: bool) -> Result<()> {
    if live {
        hc(&["kill", address])?;
    }
    hc(&["rm", address])?;
    Ok(())
}

impl Manager {
    pub fn new(root: PathBuf, store: Store) -> Self {
        Self { root, store }
    }

    fn project_terminals(&self) -> Result<Vec<Value>> {
        list(&format!("pendragon-project={}", self.store.project))
    }

    pub fn open(&self, request: Request) -> Result<Opened> {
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
        let _lock = self.store.lock()?;
        self.reconcile_locked()?;
        match request {
            Request::Delete(id) => self.delete_locked(id),
            Request::Stop(id) => self.stop_locked(id),
            Request::Rename { id, name } => {
                self.ensure_not_pending_only(&id, "renaming it")?;
                self.store.rename(&id, &name)?;
                Ok(Opened {
                    key: id,
                    terminal: None,
                })
            }
            Request::Promote(id) => {
                self.ensure_not_pending_only(&id, "making it primary")?;
                self.store.promote(&id)?;
                Ok(Opened {
                    key: id,
                    terminal: None,
                })
            }
            Request::Open(Target::Agent(id)) => {
                let agents = self.store.agents()?;
                if let Some(agent) = agents.iter().find(|a| a["id"] == id) {
                    return self.open_agent(agent, &agents);
                }
                ensure!(
                    self.store
                        .pending()?
                        .iter()
                        .any(|attempt| attempt["id"] == id),
                    "Agent no longer exists"
                );
                self.recover_pending(&agents, LaunchMode::Open, PendingTarget::Agent(&id))?
                    .context("Agent no longer exists")
            }
            Request::NewAgent(harness) => self.launch(None, LaunchMode::NewAgent, harness),
            Request::FreshPrimary(harness) => self.launch(None, LaunchMode::FreshPrimary, harness),
            Request::Open(Target::Primary) | Request::OpenPrimary => {
                let agents = self.store.agents()?;
                match agents.iter().find(|a| a["primary_agent"] == 1) {
                    Some(agent) => self.open_agent(agent, &agents),
                    None => match self.recover_pending(
                        &agents,
                        LaunchMode::Open,
                        PendingTarget::Primary,
                    )? {
                        Some(opened) => Ok(opened),
                        None => self.launch(None, LaunchMode::Open, Harness::Pi),
                    },
                }
            }
            Request::Open(Target::Project { .. }) => bail!("Select an agent to attach."),
            Request::Open(Target::Terminal(_)) => {
                unreachable!("terminal requests return before locking")
            }
            Request::Send { .. } | Request::Refresh => unreachable!(),
        }
    }

    fn ensure_not_pending_only(&self, id: &str, action: &str) -> Result<()> {
        if self
            .store
            .pending()?
            .iter()
            .any(|attempt| attempt["id"] == id)
            && !self.store.agents()?.iter().any(|agent| agent["id"] == id)
        {
            bail!("Finish starting this agent's session before {action}.");
        }
        Ok(())
    }

    fn stop_locked(&self, id: String) -> Result<Opened> {
        let agents = self.store.agents()?;
        let pending = self.store.pending()?;
        let (terminal, discard) = if let Some(attempt) = pending.iter().find(|a| a["id"] == id) {
            let token = field(attempt, "token")?;
            let terminal = self
                .find_attempt(token)?
                .filter(|t| t["state"] == "live")
                .context("This agent has already exited.")?;
            (terminal, Some((token.to_owned(), attempt["resume"] == 1)))
        } else {
            let agent = agents
                .iter()
                .find(|a| a["id"] == id)
                .context("Agent no longer exists")?;
            let terminal = self
                .live_agent(&id, field(agent, "token")?)?
                .context("This agent has already exited.")?;
            (terminal, None)
        };
        hc(&["kill", field(&terminal, "address")?])?;
        if let Some((token, resume)) = discard {
            self.discard(&id, &token, resume)?;
        }
        Ok(Opened {
            key: id,
            terminal: None,
        })
    }

    fn delete_locked(&self, id: String) -> Result<Opened> {
        let agents = self.store.agents()?;
        let pending = self.store.pending()?;
        let pending_attempt = pending.iter().find(|attempt| attempt["id"] == id);
        let Some(agent) = agents.iter().find(|a| a["id"] == id) else {
            let attempt = pending_attempt.context("Agent no longer exists")?;
            return self.delete_pending(&id, attempt);
        };
        ensure!(
            agent["primary_agent"] != 1,
            "Promote another agent before deleting the primary."
        );
        let report_path = self.report(field(agent, "token")?);
        let session = read_report(&report_path)?
            .session
            .context("Agent session association is unresolved")?;
        let owned = self.store.state.join("sessions").join(&id);
        let harness = Harness::from_field(&agent["harness"]);
        harness.validate_delete(agent, &session, &owned)?;
        let pending_token = pending_attempt
            .map(|attempt| field(attempt, "token"))
            .transpose()?;
        self.remove_agent_terminals(&id, pending_token)?;
        let latest = read_report(&report_path)?
            .session
            .context("Agent session association is unresolved")?;
        ensure!(
            latest.path == session.path && latest.id == session.id,
            "The agent switched sessions during cleanup. Review the agent and retry deletion."
        );
        harness.delete_session(&latest, &self.root)?;
        self.store.forget(&id)?;
        let _ = fs::remove_file(report_path);
        if let Some(attempt) = pending_attempt {
            self.discard(&id, field(attempt, "token")?, attempt["resume"] == 1)?;
        }
        let _ = fs::remove_dir(&owned);
        Ok(Opened {
            key: id,
            terminal: None,
        })
    }

    fn delete_pending(&self, id: &str, attempt: &Value) -> Result<Opened> {
        let token = field(attempt, "token")?;
        let harness = Harness::from_field(&attempt["harness"]);
        self.remove_agent_terminals(id, Some(token))?;
        if !harness.assigns_session_id_at_launch()
            && let Ok(report) = read_report(&self.report(token))
            && let Some(session) = report.session
            && session.harness == harness
            && valid_uuid(&session.id)
        {
            harness.delete_session(&session, &self.root)?;
        }
        self.discard(id, token, attempt["resume"] == 1)?;
        Ok(Opened {
            key: id.into(),
            terminal: None,
        })
    }

    fn remove_agent_terminals(&self, id: &str, token: Option<&str>) -> Result<()> {
        let mut removed = HashSet::new();
        for terminal in list(&format!("pendragon-agent={id}"))? {
            let address = field(&terminal, "address")?;
            kill_and_remove_terminal(address, terminal["state"] == "live")?;
            removed.insert(address.to_owned());
        }
        if let Some(token) = token
            && let Some(terminal) = self.find_attempt(token)?
        {
            let address = field(&terminal, "address")?;
            if !removed.contains(address) {
                kill_and_remove_terminal(address, terminal["state"] == "live")?;
            }
        }
        Ok(())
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
        if agent["session"] != session.path || agent["native_id"] != session.id {
            self.store
                .update_session(id, &session.path, &session.id, None)?;
        }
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
                let _lock = self.store.lock()?;
                self.reconcile_locked()?;
                let pending = self.store.pending()?;
                if let Some(attempt) = pending.iter().find(|attempt| attempt["id"] == id) {
                    if let Some(terminal) = self
                        .find_attempt(field(attempt, "token")?)?
                        .filter(|t| t["state"] == "live")
                    {
                        hc(&["get", field(&terminal, "address")?])?
                    } else {
                        self.resume_for_send(&id)?
                    }
                } else {
                    let agents = self.store.agents()?;
                    let agent = agents
                        .iter()
                        .find(|agent| agent["id"] == id)
                        .context("Agent no longer exists")?;
                    if let Some(terminal) = self.live_agent(&id, field(agent, "token")?)? {
                        terminal
                    } else {
                        self.resume_for_send(&id)?
                    }
                }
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

    fn resume_for_send(&self, id: &str) -> Result<Value> {
        let agents = self.store.agents()?;
        let agent = agents
            .iter()
            .find(|agent| agent["id"] == id)
            .context("Agent has exited without a saved session.")?;
        let opened = self.open_agent(agent, &agents)?;
        let address = opened
            .terminal
            .context("Missing resumed terminal address")?;
        self.wait_for_idle(&address)
    }

    fn wait_for_idle(&self, address: &str) -> Result<Value> {
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let details = hc(&["get", address])?;
            ensure!(details["state"] == "live", "Agent exited during resume.");
            let status = details["status"]["state"].as_str().unwrap_or("unknown");
            ensure!(
                status != "blocked",
                "Agent resumed, but is blocked. Attach to answer its prompt."
            );
            if status == "idle" || Instant::now() >= deadline {
                return Ok(details);
            }
            thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}
