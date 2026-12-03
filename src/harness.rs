use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read},
    path::Path,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harness {
    Pi,
    Codex,
    Agy,
}

impl Harness {
    pub fn parse_slug(slug: &str) -> Result<Self> {
        match slug {
            "pi" => Ok(Self::Pi),
            "codex" => Ok(Self::Codex),
            "agy" => Ok(Self::Agy),
            other => bail!("unsupported harness {other}; expected pi, codex, or agy"),
        }
    }

    pub fn from_field(value: &Value) -> Self {
        value
            .as_str()
            .and_then(|slug| Self::parse_slug(slug).ok())
            .unwrap_or(Self::Pi)
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Pi => "Pi",
            Self::Codex => "Codex",
            Self::Agy => "Agy",
        }
    }

    /// Pi accepts an explicit session ID/path at spawn; Codex and Agy assign UUIDs asynchronously via hooks.
    pub fn assigns_session_id_at_launch(self) -> bool {
        matches!(self, Self::Pi)
    }

    pub fn startup_deadline(self) -> Duration {
        if self.assigns_session_id_at_launch() {
            Duration::from_secs(12)
        } else {
            Duration::from_secs(1)
        }
    }

    pub fn session_matches(self, id: &str, existing: Option<&Value>, session: &Session) -> bool {
        if session.harness != self {
            return false;
        }
        match existing {
            Some(agent) => {
                agent["native_id"] == session.id
                    && (!self.assigns_session_id_at_launch() || agent["session"] == session.path)
            }
            None => !self.assigns_session_id_at_launch() || session.id == id,
        }
    }

    pub fn validate_delete(self, agent: &Value, session: &Session, owned: &Path) -> Result<()> {
        ensure!(
            session.harness == self,
            "Session report belongs to a different harness"
        );
        if self.assigns_session_id_at_launch() {
            let path = Path::new(&session.path);
            let present = session.verify()?;
            crate::pi::validate_delete(path, owned, present)
        } else {
            ensure!(
                agent["native_id"] == session.id && session.verify()?,
                "{} session association is unresolved",
                self.name()
            );
            Ok(())
        }
    }

    pub fn delete_session(self, session: &Session, root: &Path) -> Result<()> {
        match self {
            Self::Pi => {
                if session.verify()? {
                    remove_if_present(fs::remove_file(&session.path))?;
                }
                Ok(())
            }
            Self::Codex => delete_cli_session(session, root, crate::codex::delete),
            Self::Agy => delete_cli_session(session, root, crate::agy::delete),
        }
    }
}

pub struct Session {
    pub harness: Harness,
    pub path: String,
    pub id: String,
}

pub struct Report {
    terminal: String,
    pid: u64,
    pub session: Option<Session>,
}

pub fn read_report(path: &Path) -> Result<Report> {
    let report: Value =
        serde_json::from_slice(&fs::read(path).context("Agent session report is unavailable")?)?;
    let session = &report["session"];
    Ok(Report {
        terminal: report["terminal"]
            .as_str()
            .context("Missing terminal in response")?
            .into(),
        pid: report["pid"].as_u64().context("Missing agent process ID")?,
        session: if session.is_null() {
            None
        } else {
            Some(Session {
                harness: Harness::from_field(&report["harness"]),
                path: session["path"]
                    .as_str()
                    .context("Missing path in response")?
                    .into(),
                id: session["id"]
                    .as_str()
                    .context("Missing id in response")?
                    .into(),
            })
        },
    })
}

pub fn write_hook_report(
    report_env: &str,
    pid_env: &str,
    harness: Harness,
    id: &str,
    path: &str,
    is_session_start: bool,
) -> Result<bool> {
    let Some(report) = env::var_os(report_env) else {
        return Ok(false);
    };
    let terminal = env::var("HC_TERMINAL_ID")?;
    let pid: u64 = env::var(pid_env)?.parse()?;
    let previous = fs::read(&report)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if !is_session_start
        && previous
            .as_ref()
            .is_some_and(|previous| previous["session"]["id"] != id)
    {
        return Ok(false);
    }
    let resolved_path = if !path.is_empty() && Path::new(path).is_absolute() {
        path
    } else {
        previous
            .as_ref()
            .filter(|previous| previous["session"]["id"] == id)
            .and_then(|previous| previous["session"]["path"].as_str())
            .unwrap_or_default()
    };
    let record = json!({
        "terminal": terminal,
        "pid": pid,
        "harness": harness.slug(),
        "session": {"id": id, "path": resolved_path},
    });
    write_atomic(Path::new(&report), &serde_json::to_vec(&record)?)?;
    Ok(true)
}

pub fn running(terminal: &Value, report: &Report) -> bool {
    terminal["state"] == "live"
        && terminal["address"] == report.terminal
        && (terminal["foreground"]["pid"] == report.pid
            || (terminal["pid"] == report.pid && terminal["status"].is_object()))
}

pub fn valid_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

pub fn session_entries(bytes: &[u8]) -> impl DoubleEndedIterator<Item = Value> + Clone + '_ {
    bytes
        .split(|&byte| byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
}

pub fn task_text(text: &str) -> Option<String> {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = normalized.chars();
    let mut preview: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    (!preview.is_empty()).then_some(preview)
}

pub fn remove_if_present(result: std::io::Result<()>) -> Result<()> {
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

#[cfg(test)]
type DeleteMock = Box<dyn FnMut(Harness, &str, &Path) -> Result<()>>;

#[cfg(test)]
std::thread_local! {
    static DELETE_MOCK: std::cell::RefCell<Option<DeleteMock>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub fn with_delete_mock<T>(
    handler: impl FnMut(Harness, &str, &Path) -> Result<()> + 'static,
    f: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            DELETE_MOCK.with(|cell| *cell.borrow_mut() = None);
        }
    }
    DELETE_MOCK.with(|cell| *cell.borrow_mut() = Some(Box::new(handler)));
    let _reset = Reset;
    f()
}

pub fn run_delete_command(program: &str, args: &[&str], id: &str, root: &Path) -> Result<()> {
    ensure!(valid_uuid(id), "Invalid {program} session UUID");
    let output = std::process::Command::new(program)
        .args(args)
        .current_dir(root)
        .output()?;
    ensure!(
        output.status.success(),
        "{program} could not delete the session: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn delete_cli_session(
    session: &Session,
    root: &Path,
    deleter: fn(&str, &Path) -> Result<()>,
) -> Result<()> {
    let has_transcript = !session.path.is_empty() && Path::new(&session.path).exists();
    #[cfg(test)]
    let result = DELETE_MOCK
        .with(|cell| {
            cell.borrow_mut()
                .as_mut()
                .map(|mock| mock(session.harness, &session.id, root))
        })
        .unwrap_or_else(|| deleter(&session.id, root));
    #[cfg(not(test))]
    let result = deleter(&session.id, root);
    if let Err(error) = result
        && has_transcript
    {
        return Err(error);
    }
    Ok(())
}

impl Session {
    pub fn task_label(&self) -> Option<String> {
        const WINDOW: u64 = 64 * 1024;
        let path = Path::new(&self.path);
        if !path.is_absolute() {
            return None;
        }
        let mut file = fs::File::open(path).ok()?;
        let mut head = Vec::new();
        (&mut file).take(WINDOW).read_to_end(&mut head).ok()?;
        match self.harness {
            Harness::Pi => crate::pi::task_label(&mut file, &head, &self.id, WINDOW),
            Harness::Codex => crate::codex::task_label(&head, &self.id),
            Harness::Agy => crate::agy::task_label(path, &head, &self.id),
        }
    }

    pub fn verify(&self) -> Result<bool> {
        if !self.harness.assigns_session_id_at_launch() {
            ensure!(
                valid_uuid(&self.id),
                "Invalid {} session UUID",
                self.harness.name()
            );
            // Hook-reported harnesses may report their UUID before a transcript is materialized.
            if self.path.is_empty() || !Path::new(&self.path).exists() {
                return Ok(true);
            }
        }
        let path = Path::new(&self.path);
        ensure!(path.is_absolute(), "Invalid agent session path");
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if self.harness == Harness::Agy {
            return crate::agy::verify_transcript(path, &self.id, file);
        }
        let mut header = String::new();
        BufReader::new(file).read_line(&mut header)?;
        let header: Value = serde_json::from_str(&header)?;
        let matches = match self.harness {
            Harness::Pi => crate::pi::matches_header(&header, &self.id),
            Harness::Codex => crate::codex::matches_header(&header, &self.id),
            Harness::Agy => unreachable!(),
        };
        ensure!(matches, "Session header does not match its recorded ID");
        Ok(true)
    }
}

const DELEGATE_SKILL: &str = include_str!("pendragon_delegate.md");
const DELETE_SUBAGENT_SKILL: &str = include_str!("pendragon_delete_subagent.md");

pub fn install_skill_set(skills_dir: &Path, harness: Harness) -> Result<()> {
    let (sandbox_param, unset_fallback) = match harness {
        Harness::Agy => (
            "BypassSandbox: true",
            "—use built-in `invoke_subagent` instead",
        ),
        Harness::Codex => ("sandbox_permissions: \"require_escalated\"", ""),
        Harness::Pi => return Ok(()),
    };
    for (dir_name, template) in [
        ("pendragon-delegate", DELEGATE_SKILL),
        ("pendragon-delete-subagent", DELETE_SUBAGENT_SKILL),
    ] {
        let rendered = template
            .replace("{{UNSANDBOXED_PARAM}}", sandbox_param)
            .replace("{{UNSET_FALLBACK}}", unset_fallback);
        write_if_changed(
            &skills_dir.join(dir_name).join("SKILL.md"),
            rendered.as_bytes(),
        )?;
    }
    Ok(())
}

pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("Missing file name for atomic write")?;
    let temporary = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    fs::write(&temporary, contents)?;
    fs::rename(temporary, path)?;
    Ok(())
}

pub fn write_if_changed(path: &Path, contents: &[u8]) -> Result<()> {
    if fs::read(path).is_ok_and(|installed| installed == contents) {
        return Ok(());
    }
    write_atomic(path, contents)
}
