mod rows;
use crate::{
    core::{hc, list, terminal_name},
    harness::{Harness, Session, read_report, remove_if_present, running, valid_uuid},
    store::Store,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{collections::HashSet, env, fs, path::PathBuf, thread, time::Instant};
#[derive(Debug)]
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
            let _lock = self.store.lock()?;
            self.reconcile_locked()?;
            if self.pending_only(&id)? {
                bail!("Finish starting this agent's session before renaming it.");
            }
            self.store.rename(&id, &name)?;
            return Ok(Opened {
                key: id,
                terminal: None,
            });
        }
        if let Request::Promote(id) = request {
            let _lock = self.store.lock()?;
            self.reconcile_locked()?;
            if self.pending_only(&id)? {
                bail!("Finish starting this agent's session before making it primary.");
            }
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
        if let Request::Open(Target::Agent(id)) = request {
            let _lock = self.store.lock()?;
            self.reconcile_locked()?;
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
            return self
                .recover_pending(&agents, LaunchMode::Open, PendingTarget::Agent(&id))?
                .context("Agent no longer exists");
        }
        let _lock = self.store.lock()?;
        self.reconcile_locked()?;
        let agents = self.store.agents()?;
        match request {
            Request::NewAgent(harness) => self.launch(None, LaunchMode::NewAgent, harness),
            Request::FreshPrimary(harness) => self.launch(None, LaunchMode::FreshPrimary, harness),
            Request::Open(Target::Primary) | Request::OpenPrimary => {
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
            Request::Open(Target::Agent(_) | Target::Terminal(_)) => {
                unreachable!("agent and terminal requests return before locking")
            }
            Request::Promote(_)
            | Request::Send { .. }
            | Request::Rename { .. }
            | Request::Stop(_)
            | Request::Delete(_)
            | Request::Refresh => unreachable!(),
        }
    }

    fn pending_only(&self, id: &str) -> Result<bool> {
        Ok(self
            .store
            .pending()?
            .iter()
            .any(|attempt| attempt["id"] == id)
            && !self.store.agents()?.iter().any(|agent| agent["id"] == id))
    }

    fn stop(&self, id: String) -> Result<Opened> {
        let _lock = self.store.lock()?;
        self.reconcile_locked()?;
        let agents = self.store.agents()?;
        let pending = self.store.pending()?;
        if let Some(attempt) = pending.iter().find(|attempt| attempt["id"] == id) {
            let token = field(attempt, "token")?;
            let terminal = self
                .find_attempt(token)?
                .filter(|t| t["state"] == "live")
                .context("This agent has already exited.")?;
            hc(&["kill", field(&terminal, "address")?])?;
            self.discard(&id, token, attempt["resume"] == 1)?;
            return Ok(Opened {
                key: id,
                terminal: None,
            });
        }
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
        self.reconcile_locked()?;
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
            if terminal["state"] == "live" {
                hc(&["kill", address])?;
            }
            hc(&["rm", address])?;
            removed.insert(address.to_owned());
        }
        if let Some(token) = token
            && let Some(terminal) = self.find_attempt(token)?
        {
            let address = field(&terminal, "address")?;
            if !removed.contains(address) {
                if terminal["state"] == "live" {
                    hc(&["kill", address])?;
                }
                hc(&["rm", address])?;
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
        let agy_report = format!("PENDRAGON_AGY_REPORT={}", report.display());
        let executable = env::current_exe()?;
        let delegate_bin = format!("PENDRAGON_DELEGATE={}", executable.display());
        let harness_env = format!("PENDRAGON_HARNESS={}", harness.slug());
        let codex_hook = format!("PENDRAGON_CODEX_HOOK={}", executable.display());
        let agy_hook = format!("PENDRAGON_AGY_HOOK={}", executable.display());
        argv.extend([delegate_bin.as_str(), harness_env.as_str()]);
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
                    &codex_hook,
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
            Harness::Agy => {
                #[cfg(not(test))]
                crate::agy::install_customizations()?;
                argv.extend([
                    "AGY_CLI_OSC7501=on",
                    &agy_report,
                    &agy_hook,
                    "/bin/sh",
                    "-c",
                    crate::agy::LAUNCH,
                    "pendragon-agy",
                ]);
                if let Some((_, session)) = &resume {
                    argv.extend(["--resume", &session.id]);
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
        self.reconcile_locked()
    }

    fn reconcile_locked(&self) -> Result<()> {
        let pending = self.store.pending()?;
        if pending.is_empty() {
            return Ok(());
        }
        let mut agents = self.store.agents()?;
        for attempt in &pending {
            let token = field(attempt, "token")?;
            let harness = Harness::from_field(&attempt["harness"]);
            let Ok(report) = read_report(&self.report(token)) else {
                continue;
            };
            let Some(terminal) = self.find_attempt(token)? else {
                continue;
            };
            let details = hc(&["get", field(&terminal, "address")?])?;
            let id = field(attempt, "id")?;
            let existing = agents.iter().find(|agent| agent["id"] == id);
            if running(&details, &report)
                && let Some(session) = report.session
                && harness.session_matches(id, existing, &session)
                && session.verify().unwrap_or(false)
            {
                self.commit_ready_launch(id, token, &details, existing, &session)?;
                agents = self.store.agents()?;
            }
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
        let attempt = pending.iter().find(|attempt| match target {
            PendingTarget::Primary => attempt["make_primary"] == 1 && attempt["resume"] == 0,
            PendingTarget::Agent(expected) => attempt["id"] == expected,
        });
        if let Some(attempt) = attempt {
            let token = field(attempt, "token")?;
            if let Some(terminal) = self.find_attempt(token)? {
                let id = field(attempt, "id")?;
                let harness = Harness::from_field(&attempt["harness"]);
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
        let deadline = Instant::now() + harness.startup_deadline();
        while Instant::now() < deadline {
            let details = hc(&["get", address])?;
            if details["state"] == "finished" && details["reason"] != "spawn_pending" {
                if !harness.assigns_session_id_at_launch() {
                    self.discard(id, token, existing.is_some())?;
                    bail!(
                        "{} exited during startup. Run hc read {address} to see its startup output.",
                        harness.name()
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
                if !harness.session_matches(id, existing, &session) {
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
            if !harness.assigns_session_id_at_launch()
                && details["state"] == "live"
                && details["status"]["app"] == harness.slug()
            {
                return Ok(Opened {
                    key: id.into(),
                    terminal: mode.attaches().then(|| address.into()),
                });
            }
            thread::sleep(std::time::Duration::from_millis(200));
        }
        if !harness.assigns_session_id_at_launch() {
            // The Core terminal can be used before the harness runs a session hook.
            // The snapshot reconciles the reservation when its report arrives.
            return Ok(Opened {
                key: id.into(),
                terminal: mode.attaches().then(|| address.into()),
            });
        }
        bail!(
            "{} startup is pending. Complete any startup prompt with hc attach {address}, then retry.",
            harness.name()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core::with_hc_mock, harness::with_delete_mock};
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
                    ["ls", "--all", "--label", label]
                        if label.starts_with("pendragon-project=") =>
                    {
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
                    ["ls", "--all", "--label", label]
                        if label.starts_with("pendragon-project=") =>
                    {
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
}
