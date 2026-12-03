use super::{Activity, Manager, Row, Target, field};
use crate::{
    core::{hc, terminal_name},
    harness::{Harness, read_report},
};
use anyhow::Result;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

struct TerminalTree {
    children: HashMap<String, Vec<Value>>,
    historical_parents: HashMap<String, Vec<String>>,
}

impl TerminalTree {
    fn load(terminals: &[Value], all: &[Value], has_agents: bool) -> Result<Self> {
        let mut children = HashMap::<String, Vec<Value>>::new();
        if has_agents {
            for terminal in all {
                if let Some(parent) = terminal["parent"].as_str() {
                    children
                        .entry(parent.into())
                        .or_default()
                        .push(terminal.clone());
                }
            }
            for siblings in children.values_mut() {
                siblings.sort_by_key(|terminal| {
                    let address = terminal["address"].as_str().unwrap_or_default();
                    (address.len(), address.to_owned())
                });
            }
        }
        let mut historical_parents = HashMap::<String, Vec<String>>::new();
        for terminal in terminals {
            let address = field(terminal, "address")?;
            if children.contains_key(address)
                && terminal["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("pdagent-"))
            {
                let details = hc(&["get", address])?;
                if let Some(id) = details["labels"]["pendragon-agent"].as_str() {
                    historical_parents
                        .entry(id.into())
                        .or_default()
                        .push(address.into());
                }
            }
        }
        Ok(Self {
            children,
            historical_parents,
        })
    }
}

impl Manager {
    pub fn rows(&self, all: &[Value]) -> Result<Vec<Row>> {
        self.reconcile_ready_launch()?;
        let terminals = self.project_terminals()?;
        let agents = self.store.agents()?;
        let pending = self.store.pending()?;
        let TerminalTree {
            mut children,
            historical_parents,
        } = TerminalTree::load(&terminals, all, !agents.is_empty() || !pending.is_empty())?;
        let mut rows = self.primary_placeholder(&agents, "not started");
        let lock = self.store.lock().ok();
        for attempt in pending {
            let harness = Harness::from_field(&attempt["harness"]);
            if harness.assigns_session_id_at_launch() {
                continue;
            }
            let token = field(&attempt, "token")?;
            let name = terminal_name(token);
            if let Some(terminal) = terminals.iter().find(|terminal| terminal["name"] == name) {
                let address = field(terminal, "address")?;
                if terminal["state"] == "live" {
                    let id = field(&attempt, "id")?;
                    let resume = attempt["resume"] == 1;
                    let is_primary = resume
                        && agents
                            .iter()
                            .any(|agent| agent["id"] == id && agent["primary_agent"] == 1);
                    rows.push(Row {
                        project: self.store.project.clone(),
                        key: if resume { address.into() } else { id.into() },
                        title: format!(
                            "{} — pending session · Enter to attach and send first prompt",
                            harness.name()
                        ),
                        target: Target::Agent(id.into()),
                        activity: terminal["status"].as_str().unwrap_or_default().into(),
                        is_primary,
                    });
                    if !resume && let Some(parents) = historical_parents.get(id) {
                        for parent_address in parents {
                            self.append_children(&mut rows, &mut children, parent_address, 1)?;
                        }
                    }
                } else if terminal["state"] == "finished"
                    && terminal["reason"] != "spawn_pending"
                    && lock.is_some()
                    && !self.report(token).exists()
                {
                    self.store.clear_pending(token)?;
                }
            }
        }
        for agent in &agents {
            let id = field(agent, "id")?;
            let expected = terminal_name(field(agent, "token")?);
            let live = terminals
                .iter()
                .find(|t| t["name"] == expected && t["state"] == "live");
            let mut status = live
                .map(|t| t["status"].as_str().unwrap_or("unknown"))
                .unwrap_or("exited · resume");
            let activity = status.into();
            let association = read_report(&self.report(field(agent, "token")?));
            let mut task = None;
            if let Ok(report) = association
                && let Some(session) = report.session
                && session.harness == Harness::from_field(&agent["harness"])
            {
                task = session.task_label();
                if agent["session"] != session.path || agent["native_id"] != session.id {
                    if !session.verify().unwrap_or(false) {
                        status = "session unresolved";
                    } else if lock.is_some() {
                        self.store.update_session(
                            id,
                            &session.path,
                            &session.id,
                            Some(field(agent, "token")?),
                        )?;
                    }
                }
            } else {
                status = "session unresolved";
            }
            rows.push(self.agent_row(agent, status, activity, task.as_deref())?);
            if let Some(parents) = historical_parents.get(id) {
                for address in parents {
                    self.append_children(&mut rows, &mut children, address, 1)?;
                }
            }
        }
        let child_addresses: HashSet<String> = rows
            .iter()
            .filter_map(|row| match &row.target {
                Target::Terminal(address) => Some(address.clone()),
                _ => None,
            })
            .collect();
        for terminal in terminals {
            if terminal["state"] == "live"
                && !terminal["name"]
                    .as_str()
                    .is_some_and(|n| n.starts_with("pdagent-"))
            {
                let address = field(&terminal, "address")?;
                if child_addresses.contains(address) {
                    continue;
                }
                let status = terminal["status"].as_str().unwrap_or("unknown");
                rows.push(Row {
                    project: self.store.project.clone(),
                    key: address.into(),
                    title: format!(
                        "{} — {status}",
                        terminal["name"].as_str().unwrap_or(address)
                    ),
                    target: Target::Terminal(address.into()),
                    activity: status.into(),
                    is_primary: false,
                });
            }
        }
        Ok(rows)
    }

    pub fn offline_rows(&self) -> Result<Vec<Row>> {
        let agents = self.store.agents()?;
        let mut rows = self.primary_placeholder(&agents, "status unavailable");
        for agent in &agents {
            let task = read_report(&self.report(field(agent, "token")?))
                .ok()
                .and_then(|report| report.session)
                .and_then(|session| session.task_label());
            rows.push(self.agent_row(
                agent,
                "status unavailable",
                Activity::Other,
                task.as_deref(),
            )?);
        }
        Ok(rows)
    }

    fn primary_placeholder(&self, agents: &[Value], status: &str) -> Vec<Row> {
        if agents.iter().any(|agent| agent["primary_agent"] == 1) {
            return Vec::new();
        }
        vec![Row {
            project: self.store.project.clone(),
            key: "primary".into(),
            title: format!("primary — {status}"),
            target: Target::Primary,
            activity: Activity::Other,
            is_primary: false,
        }]
    }

    fn agent_row(
        &self,
        agent: &Value,
        status: &str,
        activity: Activity,
        task: Option<&str>,
    ) -> Result<Row> {
        let id = field(agent, "id")?;
        let is_primary = agent["primary_agent"] == 1;
        let harness = Harness::from_field(&agent["harness"]);
        let label = agent["display_name"].as_str().or(task);
        let name = match (is_primary, label) {
            (true, Some(label)) => format!("primary: {label}"),
            (true, None) => "primary".into(),
            (false, Some(label)) => label.into(),
            (false, None) => format!("{} {}", harness.name(), &id[..6]),
        };
        Ok(Row {
            project: self.store.project.clone(),
            key: id.into(),
            title: format!("{name} — {status}"),
            target: Target::Agent(id.into()),
            activity,
            is_primary,
        })
    }

    fn append_children(
        &self,
        rows: &mut Vec<Row>,
        children: &mut std::collections::HashMap<String, Vec<Value>>,
        parent: &str,
        depth: usize,
    ) -> Result<()> {
        for terminal in children.remove(parent).unwrap_or_default() {
            let address = field(&terminal, "address")?;
            let name = terminal["name"].as_str().unwrap_or(address);
            let status = if terminal["state"] == "live" {
                terminal["status"].as_str().unwrap_or("unknown")
            } else {
                "exited"
            };
            rows.push(Row {
                project: self.store.project.clone(),
                key: address.into(),
                title: format!("{}└─ {name} — {status}", "  ".repeat(depth - 1)),
                target: Target::Terminal(address.into()),
                activity: status.into(),
                is_primary: false,
            });
            self.append_children(rows, children, address, depth + 1)?;
        }
        Ok(())
    }
}
