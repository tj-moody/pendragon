use super::{LaunchMode, Manager, Opened, PendingTarget, field, kill_and_remove_terminal};
use crate::{
    core::{hc, list, terminal_name},
    harness::{Harness, Session, read_report, remove_if_present, running},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{env, fs, path::PathBuf, thread, time::Instant};

impl Manager {
    pub(super) fn launch(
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

    pub(super) fn reconcile_ready_launch(&self) -> Result<()> {
        if self.store.pending()?.is_empty() {
            return Ok(());
        }
        let Ok(_lock) = self.store.lock() else {
            return Ok(());
        };
        self.reconcile_locked()
    }

    pub(super) fn reconcile_locked(&self) -> Result<()> {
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

    pub(super) fn recover_pending(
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

    pub(super) fn find_attempt(&self, token: &str) -> Result<Option<Value>> {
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

    pub(super) fn report(&self, token: &str) -> PathBuf {
        self.store.state.join(format!("session-{token}.json"))
    }

    pub(super) fn discard(&self, id: &str, token: &str, resume: bool) -> Result<()> {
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
                    kill_and_remove_terminal(address, true)?;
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
