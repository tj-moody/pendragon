use crate::{
    core::hc,
    manager::{Manager, Opened, Request, Row},
    store::{Store, Workspace},
};
use anyhow::{Context, Result, anyhow, ensure};
use std::{sync::mpsc, thread, time::Duration};

pub struct ScopedRequest {
    pub project: String,
    pub action: Request,
}

pub struct ProjectRows {
    pub workspace: Workspace,
    pub available: bool,
    pub rows: Result<Vec<Row>>,
    pub runtime_error: Option<String>,
}

pub enum Update {
    Rows(Result<Vec<ProjectRows>>),
    Open {
        project: String,
        reveal: bool,
        result: Result<Opened>,
    },
    Sent(Result<()>),
}

fn snapshot(store: &Store) -> Result<Vec<ProjectRows>> {
    let workspaces = store.workspaces()?;
    let all = hc(&["ls", "--all"]).and_then(|value| {
        value["terminals"]
            .as_array()
            .cloned()
            .context("Missing terminal list")
    });
    Ok(workspaces
        .into_iter()
        .map(|workspace| {
            let available = workspace.root.is_dir();
            let (rows, runtime_error) = if available {
                let manager = Manager::new(
                    workspace.root.clone(),
                    store.for_project(workspace.id.clone()),
                );
                match &all {
                    Ok(all) => manager.rows(all),
                    Err(error) => Err(anyhow!("{error}")),
                }
                .map_or_else(
                    |error| (manager.offline_rows(), Some(error.to_string())),
                    |rows| (Ok(rows), None),
                )
            } else {
                (Ok(Vec::new()), None)
            };
            ProjectRows {
                workspace,
                available,
                rows,
                runtime_error,
            }
        })
        .collect())
}

fn dispatch(store: &Store, request: ScopedRequest) -> Update {
    let ScopedRequest { project, action } = request;
    let manager = (|| {
        let workspace = store
            .workspaces()?
            .into_iter()
            .find(|workspace| workspace.id == project)
            .context("Project is no longer registered")?;
        ensure!(
            workspace.root.is_dir(),
            "Project path is unavailable: {}",
            workspace.root.display()
        );
        Ok::<_, anyhow::Error>(Manager::new(
            workspace.root,
            store.for_project(project.clone()),
        ))
    })();
    match action {
        Request::Send { target, message } => {
            Update::Sent(manager.and_then(|m| m.send(target, &message)))
        }
        action => Update::Open {
            project,
            reveal: matches!(action, Request::OpenPrimary),
            result: manager.and_then(|m| m.open(action)),
        },
    }
}

pub fn start(store: Store) -> (mpsc::Sender<ScopedRequest>, mpsc::Receiver<Update>) {
    let (tx, rx) = mpsc::sync_channel(4);
    let (request, actions) = mpsc::channel::<ScopedRequest>();
    thread::spawn(move || {
        loop {
            // While attached, the manager doesn't consume snapshots.
            if let Err(mpsc::TrySendError::Disconnected(_)) =
                tx.try_send(Update::Rows(snapshot(&store)))
            {
                break;
            }
            match actions.recv_timeout(Duration::from_secs(2)) {
                Ok(action) => {
                    if matches!(action.action, Request::Refresh) {
                        continue;
                    }
                    let result = dispatch(&store, action);
                    if tx.send(result).is_err() {
                        break;
                    }
                    // Refresh in the background after delivering the action result so
                    // attaching doesn't stall on a full multi-workspace snapshot.
                    if let Err(mpsc::TrySendError::Disconnected(_)) =
                        tx.try_send(Update::Rows(snapshot(&store)))
                    {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    (request, rx)
}
