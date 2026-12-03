use super::{Activity, Row, Target, View};
use crate::worker::ProjectRows;
use anyhow::Result;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

struct ProjectView {
    root: PathBuf,
    available: bool,
    view: View,
}

pub(super) struct WorkspaceViews {
    focused: String,
    projects: HashMap<String, ProjectView>,
    overview: View,
    showing_overview: bool,
}

pub(super) fn heading_key(project: &str) -> String {
    format!("{project}/")
}

pub(super) fn overview_key(project: &str, row: &str) -> String {
    format!("{project}/{row}")
}

impl WorkspaceViews {
    pub(super) fn new(project: String, root: PathBuf) -> Self {
        let projects = HashMap::from([(
            project.clone(),
            ProjectView {
                root,
                available: true,
                view: View::new(project.clone()),
            },
        )]);
        let mut overview = View::new(String::new());
        overview.expanded = Some([project.clone()].into());
        overview.replace_rows(vec![]);
        Self {
            focused: project,
            projects,
            overview,
            showing_overview: false,
        }
    }

    pub(super) fn title(&self) -> &Path {
        if self.showing_overview {
            Path::new("All projects")
        } else {
            &self.projects[&self.focused].root
        }
    }

    pub(super) fn active_mut(&mut self) -> &mut View {
        if self.showing_overview {
            &mut self.overview
        } else {
            &mut self
                .projects
                .get_mut(&self.focused)
                .expect("focused project is registered")
                .view
        }
    }

    pub(super) fn toggle_overview(&mut self) {
        self.showing_overview = !self.showing_overview;
    }

    pub(super) fn close_overview(&mut self) {
        self.showing_overview = false;
    }

    pub(super) fn focus(&mut self, project: String) {
        if self
            .projects
            .get(&project)
            .is_some_and(|entry| entry.available && entry.root.is_dir())
        {
            self.focused = project;
            self.close_overview();
        } else {
            self.overview.message = "Project path is unavailable.".into();
        }
    }

    pub(super) fn snapshot(&mut self, snapshot: Result<Vec<ProjectRows>>) {
        let updates = match snapshot {
            Ok(updates) => updates,
            Err(error) => {
                let error = error.to_string();
                self.overview.connection = error.clone();
                for entry in self.projects.values_mut() {
                    entry.view.connection = error.clone();
                }
                return;
            }
        };
        let initial = self.overview.rows.is_empty();
        let mut overview_rows = Vec::new();
        let mut errors = 0;
        for update in updates {
            let project = update.workspace.id;
            let entry = self
                .projects
                .entry(project.clone())
                .or_insert_with(|| ProjectView {
                    root: update.workspace.root.clone(),
                    available: update.available,
                    view: View::new(project.clone()),
                });
            entry.root = update.workspace.root;
            entry.available = update.available;
            let suffix = if update.available {
                ""
            } else {
                " — unavailable"
            };
            overview_rows.push(Row {
                key: heading_key(&project),
                project: project.clone(),
                title: format!("{}{suffix}", entry.root.display()),
                target: Target::Project {
                    available: entry.available,
                },
                terminal: None,
                activity: Activity::Other,
                is_primary: false,
            });
            match update.rows {
                Ok(rows) => {
                    entry.view.replace_rows(rows);
                    entry.view.connection = if let Some(error) = update.runtime_error {
                        errors += 1;
                        format!("Agent status unavailable. Retrying… {error}")
                    } else if entry.available {
                        String::new()
                    } else {
                        "Project path is unavailable.".into()
                    };
                }
                Err(error) => {
                    errors += 1;
                    entry.view.connection = error.to_string();
                }
            }
            overview_rows.extend(entry.view.rows.iter().map(|row| Row {
                key: overview_key(&project, &row.key),
                project: project.clone(),
                title: format!("  {}", row.title),
                target: row.target.clone(),
                terminal: row.terminal.clone(),
                activity: row.activity,
                is_primary: row.is_primary,
            }));
        }
        self.overview.replace_rows(overview_rows);
        if initial {
            self.overview.select_key(&heading_key(&self.focused));
        }
        self.overview.connection = if errors == 0 {
            String::new()
        } else {
            format!("Agent status unavailable for {errors} project(s). Retrying…")
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Workspace;

    fn project(id: &str, title: &str, activity: Activity) -> ProjectRows {
        ProjectRows {
            workspace: Workspace {
                id: id.into(),
                root: PathBuf::from("."),
            },
            available: true,
            runtime_error: None,
            rows: Ok(vec![Row {
                project: id.into(),
                key: "primary".into(),
                title: title.into(),
                target: Target::Primary,
                terminal: None,
                activity,
                is_primary: false,
            }]),
        }
    }

    #[test]
    fn overview_filters_collapsed_projects_without_changing_expansion_or_focus_state() {
        let mut views = WorkspaceViews::new("alpha".into(), ".".into());
        views.snapshot(Ok(vec![
            project("alpha", "Implement API", Activity::Working),
            project("beta", "Review docs", Activity::Blocked),
        ]));
        views.active_mut().filter = "API".into();
        views.active_mut().refresh_visible(None);
        views.toggle_overview();
        let overview = views.active_mut();
        assert_eq!(overview.visible.len(), 3);
        assert_eq!(overview.selected_row().unwrap().key, heading_key("alpha"));

        overview.filter = "review".into();
        overview.refresh_visible(None);
        assert_eq!(overview.visible.len(), 2);
        overview.select_key(&overview_key("beta", "primary"));
        assert_eq!(overview.action_project().as_deref(), Some("beta"));

        overview.filter.clear();
        overview.refresh_visible(None);
        assert!(!overview.expanded.as_ref().unwrap().contains("beta"));
        assert_eq!(overview.visible.len(), 3);
        views.close_overview();
        assert_eq!(views.active_mut().filter, "API");
    }

    #[test]
    fn offline_snapshot_preserves_selected_agent_and_clears_stale_activity() {
        let mut views = WorkspaceViews::new("alpha".into(), ".".into());
        let snapshot = |status, activity, error| {
            let mut update = project("alpha", "Primary", Activity::Other);
            update.runtime_error = error;
            update.rows.as_mut().unwrap().push(Row {
                project: "alpha".into(),
                key: "helper".into(),
                title: format!("Review tests — {status}"),
                target: Target::Agent("helper".into()),
                terminal: None,
                activity,
                is_primary: false,
            });
            Ok(vec![update])
        };
        views.snapshot(snapshot("blocked", Activity::Blocked, None));
        views.active_mut().select_key("helper");

        views.snapshot(snapshot(
            "status unavailable",
            Activity::Other,
            Some("Connection refused".into()),
        ));
        let view = views.active_mut();
        assert!(view.connection.contains("Retrying"));
        assert_eq!(view.selected_row().unwrap().key, "helper");
        assert_eq!(view.selected_row().unwrap().activity, Activity::Other);

        views.snapshot(snapshot("working", Activity::Working, None));
        let view = views.active_mut();
        assert!(view.connection.is_empty());
        assert_eq!(view.selected_row().unwrap().key, "helper");
        assert_eq!(view.selected_row().unwrap().activity, Activity::Working);
    }

    #[test]
    fn blocked_jump_expands_collapsed_project_and_reveals_hidden_match() {
        let mut views = WorkspaceViews::new("alpha".into(), ".".into());
        views.snapshot(Ok(vec![
            project("alpha", "Implement API", Activity::Blocked),
            project("beta", "Review docs", Activity::Blocked),
        ]));
        views.toggle_overview();
        let overview = views.active_mut();
        overview.filter = "API".into();
        overview.refresh_visible(Some(&overview_key("alpha", "primary")));
        assert!(!overview.expanded.as_ref().unwrap().contains("beta"));

        overview.jump_blocked();
        assert_eq!(
            overview.selected_row().unwrap().key,
            overview_key("beta", "primary")
        );
        assert!(overview.expanded.as_ref().unwrap().contains("beta"));
        assert!(overview.filter.is_empty());
        overview.jump_blocked();
        assert_eq!(
            overview.selected_row().unwrap().key,
            overview_key("alpha", "primary")
        );
    }
}
