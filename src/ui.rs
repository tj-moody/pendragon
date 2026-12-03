mod screen;
mod workspaces;

use crate::{
    harness::Harness,
    manager::{Activity, Request, Row, Target},
    worker::{ScopedRequest, Update},
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    text::Line,
    widgets::{Block, List, ListState, Paragraph},
};
use screen::{Screen, attach_optimistic, attach_terminal};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};
use workspaces::{WorkspaceViews, heading_key, overview_key};
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

struct View {
    project: String,
    expanded: Option<HashSet<String>>,
    rows: Vec<Row>,
    visible: Vec<usize>,
    filter: String,
    filter_edit: Option<FilterEdit>,
    draft: Option<Draft>,
    selected: usize,
    message: String,
    connection: String,
    pending: bool,
    confirm: Option<(String, Confirmation)>,
    choose_harness: Option<(String, bool)>,
    list_state: ListState,
}

enum Confirmation {
    FreshPrimary(Harness),
    Stop(String),
    Delete(String),
}

impl Confirmation {
    fn prompt(&self) -> &'static str {
        match self {
            Self::FreshPrimary(_) => "Start a fresh primary? The previous agent stays in the list.",
            Self::Stop(_) => "Stop this agent’s terminal? You can resume its session later.",
            Self::Delete(_) => "Permanently delete this conversation and remove the agent?",
        }
    }
}

struct FilterEdit {
    previous: String,
    selected_key: Option<String>,
}

struct Draft {
    project: String,
    kind: DraftKind,
    text: String,
}

enum DraftKind {
    Send(Target),
    Rename(String),
}

impl View {
    fn new(project: String) -> Self {
        Self {
            project: project.clone(),
            expanded: None,
            rows: vec![Row {
                project,
                key: "primary".into(),
                title: "primary — loading".into(),
                target: Target::Primary,
                terminal: None,
                activity: Activity::Other,
                is_primary: false,
            }],
            visible: vec![0],
            filter: String::new(),
            filter_edit: None,
            draft: None,
            selected: 0,
            message: String::new(),
            connection: "Loading agent status…".into(),
            pending: false,
            confirm: None,
            choose_harness: None,
            list_state: ListState::default(),
        }
    }

    fn selected_row(&self) -> Option<&Row> {
        self.visible
            .get(self.selected)
            .map(|&index| &self.rows[index])
    }

    fn select_key(&mut self, key: &str) {
        if let Some(index) = self.visible.iter().position(|&i| self.rows[i].key == key) {
            self.selected = index;
        }
    }

    fn refresh_visible(&mut self, selected_key: Option<&str>) {
        let query = self.filter.to_lowercase();
        let heading_matches: HashSet<_> = self
            .rows
            .iter()
            .filter(|row| {
                matches!(row.target, Target::Project { .. })
                    && row.title.to_lowercase().contains(&query)
            })
            .map(|row| row.project.as_str())
            .collect();
        let matching_projects: HashSet<_> = if query.is_empty() {
            HashSet::new()
        } else {
            self.rows
                .iter()
                .filter(|row| row.title.to_lowercase().contains(&query))
                .map(|row| row.project.as_str())
                .collect()
        };
        self.visible = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                if let Some(expanded) = &self.expanded {
                    if query.is_empty() {
                        return matches!(row.target, Target::Project { .. })
                            || expanded.contains(&row.project);
                    }
                    if matches!(row.target, Target::Project { .. }) {
                        return matching_projects.contains(row.project.as_str());
                    }
                }
                query.is_empty()
                    || heading_matches.contains(row.project.as_str())
                    || row.title.to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect();
        self.selected = self.selected.min(self.visible.len().saturating_sub(1));
        if let Some(key) = selected_key {
            self.select_key(key);
        }
    }

    fn filter_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let selected = self.selected_row().map(|row| row.key.clone());
        match code {
            KeyCode::Enter => {
                self.filter_edit = None;
                return;
            }
            KeyCode::Esc => {
                if let Some(edit) = self.filter_edit.take() {
                    self.filter = edit.previous;
                    self.refresh_visible(edit.selected_key.as_deref());
                }
                return;
            }
            _ if edit_text_key(&mut self.filter, code, modifiers) => (),
            _ => return,
        }
        self.refresh_visible(selected.as_deref());
    }

    fn jump_blocked(&mut self) {
        if self.expanded.is_some() {
            self.jump_blocked_in_tree();
            return;
        }
        for index in (self.selected + 1..self.visible.len()).chain(0..=self.selected) {
            if self
                .visible
                .get(index)
                .is_some_and(|&i| self.rows[i].activity == Activity::Blocked)
            {
                self.selected = index;
                self.message.clear();
                return;
            }
        }
        self.message = "No blocked agents in this view.".into();
    }

    fn jump_blocked_in_tree(&mut self) {
        let start = self.visible.get(self.selected).map_or(0, |index| index + 1);
        let Some(row) = self.rows[start..]
            .iter()
            .chain(&self.rows[..start])
            .find(|row| row.activity == Activity::Blocked)
        else {
            self.message = "No blocked agents in the project tree.".into();
            return;
        };
        let key = row.key.clone();
        let project = row.project.clone();
        self.reveal_row(&project, &key);
        self.message.clear();
    }

    fn reveal_row(&mut self, project: &str, key: &str) {
        if !self.rows.iter().any(|row| row.key == key) {
            return;
        }
        if let Some(expanded) = &mut self.expanded {
            expanded.insert(project.to_owned());
        }
        self.refresh_visible(Some(key));
        if self.selected_row().is_none_or(|row| row.key != key) {
            self.filter.clear();
            self.refresh_visible(Some(key));
        }
    }

    fn action_project(&self) -> Option<String> {
        self.selected_row()
            .map(|row| row.project.clone())
            .or_else(|| self.expanded.is_none().then(|| self.project.clone()))
    }

    fn expand_selected(&mut self, open: bool) {
        let Some(project) = self.action_project() else {
            return;
        };
        let selected = self.selected_row().map(|row| row.key.clone());
        let Some(expanded) = &mut self.expanded else {
            return;
        };
        if open {
            expanded.insert(project);
            self.refresh_visible(selected.as_deref());
        } else {
            expanded.remove(&project);
            self.refresh_visible(Some(&heading_key(&project)));
        }
    }

    fn compose(&mut self) {
        match self.selected_row() {
            Some(row) if row.activity == Activity::Blocked => {
                self.message = "Agent is blocked. Attach to answer its prompt.".into();
            }
            Some(row) if !matches!(row.target, Target::Primary | Target::Project { .. }) => {
                self.draft = Some(Draft {
                    project: row.project.clone(),
                    kind: DraftKind::Send(row.target.clone()),
                    text: String::new(),
                });
                self.message.clear();
            }
            _ => self.message = "Select a running agent to send a message.".into(),
        }
    }

    fn selected_managed(&mut self, empty_message: &str) -> Option<(String, String)> {
        if let Some(Row {
            target: Target::Agent(id),
            project,
            ..
        }) = self.selected_row()
        {
            Some((project.clone(), id.clone()))
        } else {
            self.message = empty_message.into();
            None
        }
    }

    fn rename(&mut self) {
        if let Some((project, id)) = self.selected_managed("Select a managed agent to rename.") {
            self.draft = Some(Draft {
                project,
                kind: DraftKind::Rename(id),
                text: String::new(),
            });
            self.message.clear();
        }
    }

    fn stop(&mut self) {
        if let Some((project, id)) = self.selected_managed("Select a managed agent to stop.") {
            self.confirm = Some((project, Confirmation::Stop(id)));
        }
    }

    fn delete(&mut self) {
        if self.selected_row().is_some_and(|row| row.is_primary) {
            self.message = "Promote another agent before deleting the primary.".into();
            return;
        }
        if let Some((project, id)) = self.selected_managed("Select a managed agent to delete.") {
            self.confirm = Some((project, Confirmation::Delete(id)));
        }
    }

    fn compose_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<ScopedRequest> {
        let draft = self.draft.as_mut()?;
        match code {
            KeyCode::Esc => self.draft = None,
            KeyCode::Enter
                if matches!(draft.kind, DraftKind::Rename(_)) || !draft.text.trim().is_empty() =>
            {
                let Draft {
                    project,
                    kind,
                    text,
                } = self.draft.take()?;
                self.pending = true;
                return Some(ScopedRequest {
                    project,
                    action: match kind {
                        DraftKind::Send(target) => Request::Send {
                            target,
                            message: text,
                        },
                        DraftKind::Rename(id) => Request::Rename { id, name: text },
                    },
                });
            }
            _ => {
                edit_text_key(&mut draft.text, code, modifiers);
            }
        }
        None
    }

    fn replace_rows(&mut self, next: Vec<Row>) {
        let selected = self.selected_row().map(|row| row.key.clone());
        self.rows = next;
        self.refresh_visible(selected.as_deref());
    }

    fn update_action(&mut self, update: Update) -> Option<String> {
        match update {
            Update::Rows(_) => unreachable!("snapshots are handled by WorkspaceViews"),
            Update::Sent(result) => {
                self.pending = false;
                self.message = match result {
                    Ok(()) => "Message sent.".into(),
                    Err(error) => error.to_string(),
                };
            }
            Update::Open {
                project,
                reveal,
                result,
            } => {
                self.pending = false;
                match result {
                    Ok(opened) => {
                        let key = if let Some(expanded) = &mut self.expanded {
                            let key = overview_key(&project, &opened.key);
                            if self.filter.is_empty()
                                && self.rows.iter().any(|row| row.key == key)
                                && expanded.insert(project.clone())
                            {
                                self.refresh_visible(Some(&key));
                            }
                            key
                        } else {
                            opened.key
                        };
                        if reveal {
                            self.reveal_row(&project, &key);
                        } else {
                            self.select_key(&key);
                        }
                        if let Some(address) = opened.terminal {
                            return Some(address);
                        }
                    }
                    Err(error) => self.message = error.to_string(),
                }
            }
        }
        None
    }

    fn draw_header(&self, frame: &mut Frame<'_>, root: &Path, area: ratatui::layout::Rect) {
        let title = Paragraph::new(clean(&root.display().to_string()));
        let working = self
            .rows
            .iter()
            .filter(|row| row.activity == Activity::Working)
            .count();
        let blocked = self
            .rows
            .iter()
            .filter(|row| row.activity == Activity::Blocked)
            .count();
        let summary = format!("{working} working · {blocked} blocked");
        let width = summary.chars().count() as u16;
        if self.connection.is_empty() && area.width > width + 1 {
            let [project, counts] =
                Layout::horizontal([Constraint::Min(0), Constraint::Length(width + 1)]).areas(area);
            frame.render_widget(title, project);
            frame.render_widget(Paragraph::new(summary).right_aligned(), counts);
        } else {
            frame.render_widget(title, area);
        }
    }

    fn draw(&mut self, root: &Path, screen: &mut Screen) -> Result<()> {
        self.list_state
            .select((!self.visible.is_empty()).then_some(self.selected));
        screen.draw(|frame| {
            let [header, body, status, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(0),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .areas(frame.area());
            self.draw_header(frame, root, header);
            let list_title = if self.filter_edit.is_none() && !self.filter.is_empty() {
                format!("Agents /{}", clean(&self.filter))
            } else {
                "Agents".into()
            };
            let block = Block::new().title(list_title);
            if self.visible.is_empty() {
                frame.render_widget(Paragraph::new("No matching agents").block(block), body);
            } else {
                let list = List::new(self.visible.iter().map(|&i| {
                    let row = &self.rows[i];
                    if let (Target::Project { .. }, Some(expanded)) = (&row.target, &self.expanded) {
                        let is_open = expanded.contains(&row.project) || !self.filter.is_empty()
                            && self.visible.iter().any(|&j| self.rows[j].project == row.project && j != i);
                        format!("{} {}", if is_open { "▾" } else { "▸" }, clean(&row.title))
                    } else {
                        clean(&row.title)
                    }
                }))
                    .block(block)
                    .highlight_symbol("❯ ");
                frame.render_stateful_widget(list, body, &mut self.list_state);
            }
            let filter_prompt = format!("/{}▏", self.filter);
            let compose_prompt = self.draft.as_ref().map(|draft| {
                let label = match draft.kind {
                    DraftKind::Send(_) => "Send",
                    DraftKind::Rename(_) => "Name",
                };
                format!("{label} > {}▏", draft.text)
            });
            let status_text = if let Some(prompt) = &compose_prompt {
                prompt
            } else if self.filter_edit.is_some() {
                &filter_prompt
            } else if self.choose_harness.is_some() {
                "Choose agent harness"
            } else if let Some((_, confirm)) = &self.confirm {
                confirm.prompt()
            } else if self.pending {
                "Updating agent…"
            } else if !self.message.is_empty() {
                &self.message
            } else {
                &self.connection
            };
            let status_line = Line::from(clean(status_text));
            let offset = if self.draft.is_some() {
                status_line.width().saturating_sub(usize::from(status.width))
            } else {
                0
            };
            frame.render_widget(
                Paragraph::new(status_line).scroll((0, u16::try_from(offset).unwrap_or(u16::MAX))),
                status,
            );
            let keys = if let Some(draft) = &self.draft {
                match draft.kind {
                    DraftKind::Send(_) => "enter send   esc cancel",
                    DraftKind::Rename(_) => "enter save (blank resets name)   esc cancel",
                }
            } else if self.filter_edit.is_some() {
                "enter apply   esc cancel"
            } else if self.choose_harness.is_some() {
                "enter/p Pi   c Codex   a Agy   esc cancel"
            } else if self.confirm.is_some() {
                "enter/y confirm   esc cancel"
            } else if self.expanded.is_some() {
                "enter focus/attach  e primary  h/l fold  esc back  / filter  b blocked  n/N new"
            } else {
                "p projects  / filter  b blocked  enter attach  e primary  s send  n/N new  P promote  R rename  x stop  d delete"
            };
            frame.render_widget(Paragraph::new(keys), footer);
        })?;
        Ok(())
    }
}

fn edit_text_key(text: &mut String, code: KeyCode, modifiers: KeyModifiers) -> bool {
    match code {
        KeyCode::Backspace => {
            text.pop();
            true
        }
        KeyCode::Char(c) if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
            text.push(c);
            true
        }
        _ => false,
    }
}

fn send_pending(
    request: &mpsc::Sender<ScopedRequest>,
    view: &mut View,
    project: String,
    action: Request,
) -> Result<()> {
    request.send(ScopedRequest { project, action })?;
    view.pending = true;
    view.message.clear();
    Ok(())
}

fn open_or_attach(
    screen: &mut Screen,
    views: &mut WorkspaceViews,
    request: &mpsc::Sender<ScopedRequest>,
    address: Option<String>,
    project: String,
    action: Request,
) -> Result<()> {
    if let Some(address) = address {
        views.active_mut().message.clear();
        attach_optimistic(
            screen,
            views,
            request,
            &address,
            ScopedRequest { project, action },
        )
    } else {
        send_pending(request, views.active_mut(), project, action)
    }
}

enum KeyOutcome {
    Redraw,
    Skip,
    Quit,
}

fn handle_modal_key(
    view: &mut View,
    request: &mpsc::Sender<ScopedRequest>,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> Result<Option<KeyOutcome>> {
    if view.draft.is_some() {
        if let Some(action) = view.compose_key(code, modifiers) {
            request.send(action)?;
        }
        return Ok(Some(KeyOutcome::Redraw));
    }
    if view.filter_edit.is_some() {
        view.filter_key(code, modifiers);
        return Ok(Some(KeyOutcome::Redraw));
    }
    if view.choose_harness.is_some() {
        let harness = match code {
            KeyCode::Enter | KeyCode::Char('p') => Some(Harness::Pi),
            KeyCode::Char('c') => Some(Harness::Codex),
            KeyCode::Char('a') => Some(Harness::Agy),
            KeyCode::Esc => None,
            _ => return Ok(Some(KeyOutcome::Skip)),
        };
        if let (Some((project, primary)), Some(harness)) = (view.choose_harness.take(), harness) {
            if primary {
                view.confirm = Some((project, Confirmation::FreshPrimary(harness)));
            } else {
                send_pending(request, view, project, Request::NewAgent(harness))?;
            }
        }
        return Ok(Some(KeyOutcome::Redraw));
    }
    if view.confirm.is_some() {
        match code {
            KeyCode::Enter | KeyCode::Char('y') => {
                if let Some((project, confirm)) = view.confirm.take() {
                    let action = match confirm {
                        Confirmation::FreshPrimary(harness) => Request::FreshPrimary(harness),
                        Confirmation::Stop(id) => Request::Stop(id),
                        Confirmation::Delete(id) => Request::Delete(id),
                    };
                    send_pending(request, view, project, action)?;
                }
            }
            KeyCode::Esc | KeyCode::Char('n' | 'q') => view.confirm = None,
            _ => return Ok(Some(KeyOutcome::Skip)),
        }
        return Ok(Some(KeyOutcome::Redraw));
    }
    Ok(None)
}

fn handle_key(
    screen: &mut Screen,
    views: &mut WorkspaceViews,
    request: &mpsc::Sender<ScopedRequest>,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> Result<KeyOutcome> {
    let view = views.active_mut();
    if let Some(outcome) = handle_modal_key(view, request, code, modifiers)? {
        return Ok(outcome);
    }
    match code {
        KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => {
            return Ok(KeyOutcome::Quit);
        }
        KeyCode::Char('q') => return Ok(KeyOutcome::Quit),
        KeyCode::Char('j') | KeyCode::Down => {
            view.selected = (view.selected + 1).min(view.visible.len().saturating_sub(1));
            return Ok(KeyOutcome::Redraw);
        }
        KeyCode::Char('k') | KeyCode::Up => {
            view.selected = view.selected.saturating_sub(1);
            return Ok(KeyOutcome::Redraw);
        }
        KeyCode::Char('/') => {
            view.filter_edit = Some(FilterEdit {
                previous: view.filter.clone(),
                selected_key: view.selected_row().map(|row| row.key.clone()),
            });
            return Ok(KeyOutcome::Redraw);
        }
        KeyCode::Esc if !view.filter.is_empty() => {
            let selected = view.selected_row().map(|row| row.key.clone());
            view.filter.clear();
            view.refresh_visible(selected.as_deref());
            return Ok(KeyOutcome::Redraw);
        }
        KeyCode::Char('h') if view.expanded.is_some() => {
            view.expand_selected(false);
            return Ok(KeyOutcome::Redraw);
        }
        KeyCode::Char('l') if view.expanded.is_some() => {
            view.expand_selected(true);
            return Ok(KeyOutcome::Redraw);
        }
        KeyCode::Char('b') => {
            view.jump_blocked();
            return Ok(KeyOutcome::Redraw);
        }
        _ if view.pending => return Ok(KeyOutcome::Skip),
        _ => {}
    }

    match code {
        KeyCode::Char('p') => views.toggle_overview(),
        KeyCode::Esc if view.expanded.is_some() => views.close_overview(),
        KeyCode::Char('s') => view.compose(),
        KeyCode::Char('R') => view.rename(),
        KeyCode::Char('n' | 'N') => {
            if let Some(project) = view.action_project() {
                view.choose_harness = Some((project, code == KeyCode::Char('N')));
            }
        }
        KeyCode::Char('x') => view.stop(),
        KeyCode::Char('d') => view.delete(),
        KeyCode::Char('P') => {
            if let Some((project, id)) =
                view.selected_managed("Select a managed agent to make primary.")
            {
                send_pending(request, view, project, Request::Promote(id))?;
            }
        }
        KeyCode::Char('e') => {
            let Some(project) = view.action_project() else {
                view.message = "Select a project to open its primary.".into();
                return Ok(KeyOutcome::Redraw);
            };
            let primary = view
                .rows
                .iter()
                .find(|row| row.project == project && row.is_primary)
                .map(|row| (row.key.clone(), row.terminal.clone()));
            let address = primary.as_ref().and_then(|(_, addr)| addr.clone());
            if let Some((key, Some(_))) = &primary {
                view.reveal_row(&project, key);
            }
            open_or_attach(
                screen,
                views,
                request,
                address,
                project,
                Request::OpenPrimary,
            )?;
        }
        KeyCode::Enter => {
            let Some(row) = view.selected_row().cloned() else {
                return Ok(KeyOutcome::Redraw);
            };
            if let Target::Project { available } = row.target {
                if available {
                    views.focus(row.project);
                } else {
                    view.message = "Project path is unavailable.".into();
                }
            } else {
                open_or_attach(
                    screen,
                    views,
                    request,
                    row.terminal,
                    row.project,
                    Request::Open(row.target),
                )?;
            }
        }
        _ => return Ok(KeyOutcome::Skip),
    }
    Ok(KeyOutcome::Redraw)
}

pub fn run(
    project: String,
    root: PathBuf,
    request: mpsc::Sender<ScopedRequest>,
    rx: mpsc::Receiver<Update>,
) -> Result<()> {
    let mut screen = Screen::enter()?;
    let mut views = WorkspaceViews::new(project, root);
    let mut dirty = true;
    loop {
        while let Ok(update) = rx.try_recv() {
            let address = match update {
                Update::Rows(snapshot) => {
                    views.snapshot(snapshot);
                    None
                }
                update => views.active_mut().update_action(update),
            };
            if let Some(address) = address {
                attach_terminal(&mut screen, &mut views, &request, &address)?;
            }
            dirty = true;
        }
        if dirty {
            let root = views.title().to_owned();
            views.active_mut().draw(&root, &mut screen)?;
            dirty = false;
        }
        if !event::poll(Duration::from_millis(200))? {
            continue;
        }
        let key = match event::read()? {
            Event::Resize(_, _) => {
                dirty = true;
                continue;
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            _ => continue,
        };
        match handle_key(&mut screen, &mut views, &request, key.code, key.modifiers)? {
            KeyOutcome::Redraw => dirty = true,
            KeyOutcome::Skip => continue,
            KeyOutcome::Quit => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, title: &str, activity: Activity) -> Row {
        Row {
            project: "workspace".into(),
            key: key.into(),
            title: title.into(),
            target: Target::Terminal(key.into()),
            terminal: Some(key.into()),
            activity,
            is_primary: false,
        }
    }

    #[test]
    fn filter_preserves_selection_on_refresh_and_restores_it_on_cancel() {
        let mut view = View::new("workspace".into());
        view.replace_rows(vec![
            row("t1", "primary", Activity::Working),
            row("t2", "Reviewer", Activity::Blocked),
        ]);
        view.select_key("t2");
        view.filter_edit = Some(FilterEdit {
            previous: String::new(),
            selected_key: Some("t2".into()),
        });
        view.filter_key(KeyCode::Char('R'), KeyModifiers::SHIFT);
        view.replace_rows(vec![
            row("t2", "Reviewer", Activity::Blocked),
            row("t3", "Writer", Activity::Working),
        ]);
        assert_eq!(view.selected_row().unwrap().key, "t2");
        view.filter_key(KeyCode::Char('z'), KeyModifiers::NONE);
        assert!(view.selected_row().is_none());
        view.filter_key(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(view.visible.len(), 2);
        assert_eq!(view.selected_row().unwrap().key, "t2");
    }

    #[test]
    fn blocked_jump_wraps_within_committed_filter() {
        let mut view = View::new("workspace".into());
        view.replace_rows(vec![
            row("t1", "primary", Activity::Blocked),
            row("t2", "Pi review", Activity::Blocked),
            row("t3", "Pi implementation", Activity::Working),
            row("t4", "Pi tests", Activity::Blocked),
        ]);
        view.filter_edit = Some(FilterEdit {
            previous: String::new(),
            selected_key: None,
        });
        for c in "pi ".chars() {
            view.filter_key(KeyCode::Char(c), KeyModifiers::NONE);
        }
        view.filter_key(KeyCode::Enter, KeyModifiers::NONE);
        assert!(view.filter_edit.is_none());
        view.jump_blocked();
        assert_eq!(view.selected_row().unwrap().key, "t4");
        view.jump_blocked();
        assert_eq!(view.selected_row().unwrap().key, "t2");
    }

    #[test]
    fn stop_and_delete_require_managed_agent_and_block_deleting_primary() {
        let mut view = View::new("workspace".into());
        view.replace_rows(vec![
            Row {
                project: "workspace".into(),
                key: "primary-id".into(),
                title: "primary — idle".into(),
                target: Target::Agent("primary-id".into()),
                terminal: Some("t1".into()),
                activity: Activity::Other,
                is_primary: true,
            },
            Row {
                project: "workspace".into(),
                key: "pending-id".into(),
                title: "Codex — pending session · Enter to attach and send first prompt".into(),
                target: Target::Agent("pending-id".into()),
                terminal: Some("t3".into()),
                activity: Activity::Other,
                is_primary: false,
            },
            row("t2", "shell — running", Activity::Other),
        ]);

        view.select_key("primary-id");
        view.delete();
        assert!(view.confirm.is_none());
        assert_eq!(
            view.message,
            "Promote another agent before deleting the primary."
        );

        view.select_key("pending-id");
        view.stop();
        assert!(matches!(
            &view.confirm,
            Some((project, Confirmation::Stop(id))) if project == "workspace" && id == "pending-id"
        ));

        view.confirm = None;
        view.delete();
        assert!(matches!(
            &view.confirm,
            Some((project, Confirmation::Delete(id))) if project == "workspace" && id == "pending-id"
        ));

        view.confirm = None;
        view.select_key("t2");
        view.stop();
        assert!(view.confirm.is_none());
        assert_eq!(view.message, "Select a managed agent to stop.");

        view.delete();
        assert!(view.confirm.is_none());
        assert_eq!(view.message, "Select a managed agent to delete.");
    }
}
