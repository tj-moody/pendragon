use super::{Activity, Manager, Row, Target, field};
use crate::{
    core::{hc, terminal_name},
    pi::read_report,
};
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

struct TerminalTree {
    children: HashMap<String, Vec<Value>>,
    historical_parents: HashMap<String, Vec<String>>,
}

impl TerminalTree {
    fn load(terminals: &[Value], has_agents: bool) -> Result<Self> {
        let mut children = HashMap::<String, Vec<Value>>::new();
        if has_agents {
            let all = hc(&["ls", "--all"])?;
            for terminal in all["terminals"]
                .as_array()
                .context("Missing terminal list")?
            {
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
    pub fn rows(&self) -> Result<Vec<Row>> {
        let agents = self.store.agents()?;
        let terminals = self.project_terminals()?;
        let TerminalTree {
            mut children,
            historical_parents,
        } = TerminalTree::load(&terminals, !agents.is_empty())?;
        let mut rows = Vec::new();
        if !agents.iter().any(|a| a["primary_agent"] == 1) {
            rows.push(Row {
                key: "primary".into(),
                title: "primary — not started".into(),
                target: Target::Primary,
                activity: Activity::Other,
            });
        }
        let lock = self.store.lock().ok();
        for agent in &agents {
            let id = field(agent, "id")?;
            let name = if agent["primary_agent"] == 1 {
                "primary".to_owned()
            } else {
                format!("Pi {}", &id[..6])
            };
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
            rows.push(Row {
                key: id.into(),
                title: match task {
                    Some(task) if agent["primary_agent"] == 1 => {
                        format!("primary: {task} — {status}")
                    }
                    Some(task) => format!("{task} — {status}"),
                    None => format!("{name} — {status}"),
                },
                target: Target::Agent(id.into()),
                activity,
            });
            if let Some(parents) = historical_parents.get(id) {
                for address in parents {
                    Self::append_children(&mut rows, &mut children, address, 1)?;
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
                    key: address.into(),
                    title: format!(
                        "{} — {status}",
                        terminal["name"].as_str().unwrap_or(address)
                    ),
                    target: Target::Terminal(address.into()),
                    activity: status.into(),
                });
            }
        }
        Ok(rows)
    }

    fn append_children(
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
                key: address.into(),
                title: format!("{}└─ {name} — {status}", "  ".repeat(depth - 1)),
                target: Target::Terminal(address.into()),
                activity: status.into(),
            });
            Self::append_children(rows, children, address, depth + 1)?;
        }
        Ok(())
    }
}
