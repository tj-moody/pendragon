use crate::{
    manager::{Activity, Request, Row, Target},
    worker::Update,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout},
    widgets::{Block, List, ListState, Paragraph},
};
use std::{path::Path, process::Command, sync::mpsc, time::Duration};
struct Screen(DefaultTerminal);

impl Screen {
    fn enter() -> Result<Self> {
        match ratatui::try_init() {
            Ok(terminal) => Ok(Self(terminal)),
            Err(error) => {
                ratatui::restore();
                Err(error.into())
            }
        }
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        ratatui::restore();
    }
}
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

struct View {
    rows: Vec<Row>,
    visible: Vec<usize>,
    filter: String,
    filter_edit: Option<FilterEdit>,
    selected: usize,
    message: String,
    connection: String,
    pending: bool,
    confirm: bool,
    list_state: ListState,
}

struct FilterEdit {
    previous: String,
    selected_key: Option<String>,
}

impl View {
    fn new() -> Self {
        Self {
            rows: vec![Row {
                key: "primary".into(),
                title: "primary — loading".into(),
                target: Target::Primary,
                activity: Activity::Other,
            }],
            visible: vec![0],
            filter: String::new(),
            filter_edit: None,
            selected: 0,
            message: String::new(),
            connection: "Connecting to Core…".into(),
            pending: false,
            confirm: false,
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
        self.visible = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| query.is_empty() || row.title.to_lowercase().contains(&query))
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
            KeyCode::Backspace => {
                self.filter.pop();
            }
            KeyCode::Char(c)
                if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.filter.push(c);
            }
            _ => return,
        }
        self.refresh_visible(selected.as_deref());
    }

    fn jump_blocked(&mut self) {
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

    fn update(&mut self, update: Update) -> Option<String> {
        match update {
            Update::Rows(Ok(next)) => {
                let selected = self.selected_row().map(|row| row.key.clone());
                self.rows = next;
                self.refresh_visible(selected.as_deref());
                self.connection.clear();
            }
            Update::Rows(Err(error)) => self.connection = error.to_string(),
            Update::Open(result) => {
                self.pending = false;
                match result {
                    Ok(opened) => {
                        self.select_key(&opened.key);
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
        screen.0.draw(|frame| {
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
                let list = List::new(self.visible.iter().map(|&i| clean(&self.rows[i].title)))
                    .block(block)
                    .highlight_symbol("❯ ");
                frame.render_stateful_widget(list, body, &mut self.list_state);
            }
            let filter_prompt = format!("/{}▏", self.filter);
            let status_text = if self.filter_edit.is_some() {
                &filter_prompt
            } else if self.confirm {
                "Start a fresh primary? The previous agent stays in the list."
            } else if self.pending {
                "Opening Pi session…"
            } else if !self.message.is_empty() {
                &self.message
            } else {
                &self.connection
            };
            frame.render_widget(Paragraph::new(clean(status_text)), status);
            let keys = if self.filter_edit.is_some() {
                "enter apply   esc cancel"
            } else if self.confirm {
                "enter/y confirm   esc cancel"
            } else {
                "j/k move  enter attach  / filter  b blocked  n new  N new primary  P promote  q quit"
            };
            frame.render_widget(Paragraph::new(keys), footer);
        })?;
        Ok(())
    }
}
pub fn run(root: &Path, request: mpsc::Sender<Request>, rx: mpsc::Receiver<Update>) -> Result<()> {
    let mut screen = Screen::enter()?;
    let mut view = View::new();
    let mut dirty = true;
    loop {
        while let Ok(update) = rx.try_recv() {
            if let Some(address) = view.update(update) {
                drop(screen);
                let result = Command::new("hc").args(["attach", &address]).status();
                screen = Screen::enter()?;
                view.message = match result {
                    Ok(status) if status.success() => String::new(),
                    Ok(status) => format!("hc attach exited with {status}"),
                    Err(error) => format!("Cannot attach: {error}"),
                };
            }
            dirty = true;
        }
        if dirty {
            view.draw(root, &mut screen)?;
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
        if view.filter_edit.is_some() {
            view.filter_key(key.code, key.modifiers);
        } else if view.confirm {
            match key.code {
                KeyCode::Enter | KeyCode::Char('y') => {
                    request.send(Request::FreshPrimary)?;
                    view.confirm = false;
                    view.pending = true;
                    view.message.clear();
                }
                KeyCode::Esc | KeyCode::Char('n' | 'q') => view.confirm = false,
                _ => continue,
            }
        } else {
            match key.code {
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                KeyCode::Char('q') => break,
                KeyCode::Char('j') | KeyCode::Down => {
                    view.selected = (view.selected + 1).min(view.visible.len().saturating_sub(1))
                }
                KeyCode::Char('k') | KeyCode::Up => view.selected = view.selected.saturating_sub(1),
                KeyCode::Char('/') => {
                    view.filter_edit = Some(FilterEdit {
                        previous: view.filter.clone(),
                        selected_key: view.selected_row().map(|row| row.key.clone()),
                    });
                }
                KeyCode::Esc if !view.filter.is_empty() => {
                    let selected = view.selected_row().map(|row| row.key.clone());
                    view.filter.clear();
                    view.refresh_visible(selected.as_deref());
                }
                KeyCode::Char('b') => view.jump_blocked(),
                KeyCode::Char('N') if !view.pending => view.confirm = true,
                KeyCode::Char('n') if !view.pending => {
                    request.send(Request::NewAgent)?;
                    view.pending = true;
                    view.message.clear();
                }
                KeyCode::Char('P') if !view.pending => {
                    if let Some(Row {
                        target: Target::Agent(id),
                        ..
                    }) = view.selected_row()
                    {
                        request.send(Request::Promote(id.clone()))?;
                        view.pending = true;
                        view.message.clear();
                    } else {
                        view.message = "Select a managed agent to make primary.".into();
                    }
                }
                KeyCode::Enter if !view.pending => {
                    if let Some(row) = view.selected_row() {
                        request.send(Request::Open(row.target.clone()))?;
                        view.pending = true;
                        view.message.clear();
                    }
                }
                _ => continue,
            }
        }
        dirty = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, title: &str, activity: Activity) -> Row {
        Row {
            key: key.into(),
            title: title.into(),
            target: Target::Terminal(key.into()),
            activity,
        }
    }

    #[test]
    fn filter_preserves_selection_on_refresh_and_restores_it_on_cancel() {
        let mut view = View::new();
        view.update(Update::Rows(Ok(vec![
            row("t1", "primary", Activity::Working),
            row("t2", "Reviewer", Activity::Blocked),
        ])));
        view.select_key("t2");
        view.filter_edit = Some(FilterEdit {
            previous: String::new(),
            selected_key: Some("t2".into()),
        });
        view.filter_key(KeyCode::Char('R'), KeyModifiers::SHIFT);
        view.update(Update::Rows(Ok(vec![
            row("t2", "Reviewer", Activity::Blocked),
            row("t3", "Writer", Activity::Working),
        ])));
        assert_eq!(view.selected_row().unwrap().key, "t2");
        view.filter_key(KeyCode::Char('z'), KeyModifiers::NONE);
        assert!(view.selected_row().is_none());
        view.filter_key(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(view.visible.len(), 2);
        assert_eq!(view.selected_row().unwrap().key, "t2");
    }

    #[test]
    fn blocked_jump_wraps_within_committed_filter() {
        let mut view = View::new();
        view.update(Update::Rows(Ok(vec![
            row("t1", "primary", Activity::Blocked),
            row("t2", "Pi review", Activity::Blocked),
            row("t3", "Pi implementation", Activity::Working),
            row("t4", "Pi tests", Activity::Blocked),
        ])));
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
}
