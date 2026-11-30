use crate::{
    manager::{Request, Row, Target},
    worker::Update,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal,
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
    selected: usize,
    message: String,
    connection: String,
    pending: bool,
    confirm: bool,
    list_state: ListState,
}
impl View {
    fn update(&mut self, update: Update) -> Option<String> {
        match update {
            Update::Rows(Ok(next)) => {
                self.selected = self
                    .rows
                    .get(self.selected)
                    .and_then(|row| next.iter().position(|candidate| candidate.key == row.key))
                    .unwrap_or_else(|| self.selected.min(next.len().saturating_sub(1)));
                self.rows = next;
                self.connection.clear();
            }
            Update::Rows(Err(error)) => self.connection = error.to_string(),
            Update::Open(result) => {
                self.pending = false;
                match result {
                    Ok(opened) => {
                        if let Some(index) = self.rows.iter().position(|row| row.key == opened.key)
                        {
                            self.selected = index;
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
    fn draw(&mut self, root: &Path, screen: &mut Screen) -> Result<()> {
        self.list_state.select(Some(self.selected));
        screen.0.draw(|frame| {
            let [header, body, status, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(0),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .areas(frame.area());
            frame.render_widget(Paragraph::new(clean(&root.display().to_string())), header);
            let list = List::new(self.rows.iter().map(|row| clean(&row.title)))
                .block(Block::new().title("Agents"))
                .highlight_symbol("❯ ");
            frame.render_stateful_widget(list, body, &mut self.list_state);
            let status_text = if self.confirm {
                "Start a fresh primary? The previous agent stays in the list."
            } else if self.pending {
                "Opening Pi session…"
            } else if !self.message.is_empty() {
                &self.message
            } else {
                &self.connection
            };
            frame.render_widget(Paragraph::new(clean(status_text)), status);
            let keys = if self.confirm {
                "enter/y confirm   esc cancel"
            } else {
                "j/k move   enter attach   n new agent   N new primary   q quit"
            };
            frame.render_widget(Paragraph::new(keys), footer);
        })?;
        Ok(())
    }
}
pub fn run(root: &Path, request: mpsc::Sender<Request>, rx: mpsc::Receiver<Update>) -> Result<()> {
    let mut screen = Screen::enter()?;
    let mut view = View {
        rows: vec![Row {
            key: "primary".into(),
            title: "primary — loading".into(),
            target: Target::Primary,
        }],
        selected: 0,
        message: String::new(),
        connection: "Connecting to Core…".into(),
        pending: false,
        confirm: false,
        list_state: ListState::default(),
    };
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
        if view.confirm {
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
                    view.selected = (view.selected + 1).min(view.rows.len().saturating_sub(1))
                }
                KeyCode::Char('k') | KeyCode::Up => view.selected = view.selected.saturating_sub(1),
                KeyCode::Char('N') if !view.pending => view.confirm = true,
                KeyCode::Char('n') if !view.pending => {
                    request.send(Request::NewAgent)?;
                    view.pending = true;
                    view.message.clear();
                }
                KeyCode::Enter if !view.pending => {
                    if let Some(row) = view.rows.get(view.selected) {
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
