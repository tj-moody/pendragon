use super::workspaces::WorkspaceViews;
use crate::{manager::Request, pty, worker::ScopedRequest};
use anyhow::Result;
use crossterm::{
    cursor,
    event::{DisableBracketedPaste, DisableFocusChange, DisableMouseCapture},
    execute,
    terminal::{Clear, ClearType, EnterAlternateScreen, enable_raw_mode},
};
use ratatui::{DefaultTerminal, Frame};
use std::{
    io,
    process::ExitStatus,
    sync::mpsc,
    time::{Duration, Instant},
};

const OPTIMISTIC_FALLBACK_WINDOW: Duration = Duration::from_secs(2);

pub(super) struct Screen(DefaultTerminal);

impl Screen {
    pub(super) fn enter() -> Result<Self> {
        match ratatui::try_init() {
            Ok(terminal) => Ok(Self(terminal)),
            Err(error) => {
                ratatui::restore();
                Err(error.into())
            }
        }
    }

    pub(super) fn draw(&mut self, render: impl FnOnce(&mut Frame<'_>)) -> Result<()> {
        self.0.draw(render)?;
        Ok(())
    }

    /// Keep raw mode and the alternate screen active while an attached child
    /// runs in its own PTY so keystrokes pass through and detached output stays
    /// off the outer shell scrollback.
    fn suspend(&mut self) -> Result<()> {
        execute!(
            io::stdout(),
            cursor::Show,
            Clear(ClearType::All),
            cursor::MoveTo(0, 0)
        )?;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        enable_raw_mode()?;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            DisableMouseCapture,
            DisableBracketedPaste,
            DisableFocusChange,
            cursor::Hide,
            Clear(ClearType::All),
            cursor::MoveTo(0, 0)
        )?;
        self.0.clear()?;
        Ok(())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        ratatui::restore();
    }
}

fn attach_message(result: Result<ExitStatus>) -> String {
    match result {
        Ok(status) if status.success() => String::new(),
        Ok(status) => format!("hc attach exited with {status}"),
        Err(error) => format!("Cannot attach: {error}"),
    }
}

fn should_fallback_attach(elapsed: Duration, result: &Result<ExitStatus>) -> bool {
    elapsed < OPTIMISTIC_FALLBACK_WINDOW && !matches!(result, Ok(status) if status.success())
}

fn complete_attach(
    views: &mut WorkspaceViews,
    request: &mpsc::Sender<ScopedRequest>,
    result: Result<ExitStatus>,
) {
    let view = views.active_mut();
    view.message = attach_message(result);
    let _ = request.send(ScopedRequest {
        project: view.project.clone(),
        action: Request::Refresh,
    });
}

pub(super) fn attach_terminal(
    screen: &mut Screen,
    views: &mut WorkspaceViews,
    request: &mpsc::Sender<ScopedRequest>,
    address: &str,
) -> Result<()> {
    screen.suspend()?;
    let result = pty::attach(address);
    screen.resume()?;
    complete_attach(views, request, result);
    Ok(())
}

pub(super) fn attach_optimistic(
    screen: &mut Screen,
    views: &mut WorkspaceViews,
    request: &mpsc::Sender<ScopedRequest>,
    address: &str,
    fallback: ScopedRequest,
) -> Result<()> {
    screen.suspend()?;
    let started = Instant::now();
    let result = pty::attach(address);
    screen.resume()?;
    if should_fallback_attach(started.elapsed(), &result) {
        request.send(fallback)?;
        let view = views.active_mut();
        view.pending = true;
        view.message.clear();
    } else {
        complete_attach(views, request, result);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn optimistic_attach_falls_back_only_on_fast_failure() {
        let ok = Ok(ExitStatus::from_raw(0));
        let failed = Ok(ExitStatus::from_raw(1 << 8));
        let err = Err(anyhow::anyhow!("boom"));

        assert!(!should_fallback_attach(Duration::from_millis(50), &ok));
        assert!(should_fallback_attach(Duration::from_millis(50), &failed));
        assert!(should_fallback_attach(Duration::from_millis(50), &err));
        assert!(!should_fallback_attach(OPTIMISTIC_FALLBACK_WINDOW, &failed));
    }
}
