use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};
pub fn register(root: &Path) -> Result<(PathBuf, String)> {
    let dir = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|v| PathBuf::from(v).join(".local/state")))
        .context("set HOME or XDG_STATE_HOME")?
        .join("pendragon");
    fs::create_dir_all(&dir)?;
    let path = root
        .to_str()
        .context("workspace path must be UTF-8")?
        .replace('\'', "''");
    let sql = format!(
        "BEGIN IMMEDIATE; CREATE TABLE IF NOT EXISTS workspaces(id TEXT PRIMARY KEY,path TEXT UNIQUE NOT NULL); INSERT INTO workspaces VALUES(lower(hex(randomblob(16))),'{path}') ON CONFLICT(path) DO NOTHING; SELECT id FROM workspaces WHERE path='{path}'; COMMIT;"
    );
    let out = Command::new("sqlite3")
        .args(["-batch", "-bail", "-cmd", ".timeout 5000"])
        .arg(dir.join("manager.sqlite3"))
        .arg(sql)
        .output()?;
    ensure!(
        out.status.success(),
        "SQLite: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((dir, String::from_utf8(out.stdout)?.trim().to_owned()))
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

pub struct Store {
    pub state: PathBuf,
    pub project: String,
}
impl Store {
    pub fn new(state: PathBuf, project: String) -> Result<Self> {
        let manager = Self {
            state: state.canonicalize()?,
            project,
        };
        manager.sql(
            "
            CREATE TABLE IF NOT EXISTS agents (
                id TEXT PRIMARY KEY, project TEXT NOT NULL, token TEXT NOT NULL,
                session TEXT NOT NULL, native_id TEXT NOT NULL, primary_agent INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX IF NOT EXISTS one_primary ON agents(project) WHERE primary_agent=1;
            CREATE TABLE IF NOT EXISTS pending (
                project TEXT PRIMARY KEY, id TEXT NOT NULL, token TEXT NOT NULL,
                resume INTEGER NOT NULL, started INTEGER NOT NULL,
                make_primary INTEGER NOT NULL DEFAULT 1
            );
        ",
        )?;
        if !manager.has_pending_role()?
            && let Err(error) = manager
                .sql("ALTER TABLE pending ADD COLUMN make_primary INTEGER NOT NULL DEFAULT 1")
            && !manager.has_pending_role()?
        {
            return Err(error);
        }
        Ok(manager)
    }

    fn has_pending_role(&self) -> Result<bool> {
        Ok(self
            .sql("PRAGMA table_info(pending)")?
            .iter()
            .any(|column| column["name"] == "make_primary"))
    }

    fn sql(&self, sql: &str) -> Result<Vec<Value>> {
        let out = Command::new("sqlite3")
            .args(["-batch", "-bail", "-json", "-cmd", ".timeout 5000"])
            .arg(self.state.join("manager.sqlite3"))
            .arg(sql)
            .output()?;
        ensure!(
            out.status.success(),
            "SQLite: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        if out.stdout.is_empty() {
            return Ok(vec![]);
        }
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    pub fn agents(&self) -> Result<Vec<Value>> {
        self.sql(&format!(
            "SELECT * FROM agents WHERE project={} ORDER BY primary_agent DESC, rowid",
            quote(&self.project)
        ))
    }

    pub fn lock(&self) -> Result<fs::File> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(self.state.join(format!("{}.lock", self.project)))?;
        lock.try_lock()
            .context("Another manager is opening an agent in this workspace")?;
        Ok(lock)
    }

    pub fn reserve(&self, id: &str, token: &str, make_primary: bool, resume: bool) -> Result<()> {
        let project = quote(&self.project);
        self.sql(&format!(
            "INSERT INTO pending (project,id,token,resume,started,make_primary)
             VALUES ({project},{},{},{},unixepoch(),{});",
            quote(id),
            quote(token),
            usize::from(resume),
            usize::from(make_primary)
        ))?;

        Ok(())
    }

    pub fn promote(&self, id: &str) -> Result<()> {
        let project = quote(&self.project);
        let id = quote(id);
        let rows = self.sql(&format!(
            "BEGIN IMMEDIATE;
             UPDATE agents SET primary_agent=0
             WHERE project={project} AND primary_agent=1 AND id<>{id}
               AND EXISTS (SELECT 1 FROM agents WHERE project={project} AND id={id});
             UPDATE agents SET primary_agent=1 WHERE project={project} AND id={id}
             RETURNING id;
             COMMIT;"
        ))?;
        ensure!(!rows.is_empty(), "Agent no longer exists");
        Ok(())
    }

    pub fn commit_launch(
        &self,
        id: &str,
        token: &str,
        session: &str,
        native_id: &str,
        resume: bool,
    ) -> Result<()> {
        let save = if resume {
            format!(
                "UPDATE agents SET token={}, session={}, native_id={} WHERE id={};",
                quote(token),
                quote(session),
                quote(native_id),
                quote(id)
            )
        } else {
            format!(
                "UPDATE agents SET primary_agent=0
                 WHERE project={project} AND primary_agent=1
                   AND EXISTS (SELECT 1 FROM pending
                               WHERE project={project} AND token={token} AND make_primary=1);
                 INSERT INTO agents
                 SELECT id, project, token, {}, {}, make_primary FROM pending
                 WHERE id={} AND project={project} AND token={token};",
                quote(session),
                quote(native_id),
                quote(id),
                project = quote(&self.project),
                token = quote(token)
            )
        };
        self.sql(&format!(
            "BEGIN IMMEDIATE; {save} DELETE FROM pending WHERE token={}; COMMIT;",
            quote(token)
        ))?;

        Ok(())
    }
    pub fn pending(&self) -> Result<Vec<Value>> {
        let project = quote(&self.project);
        self.sql(&format!(
            "SELECT *, unixepoch()-started AS age FROM pending WHERE project={project}"
        ))
    }
    pub fn launch_token(&self) -> Result<String> {
        let rows = self.sql("SELECT lower(hex(randomblob(16))) AS token;")?;
        Ok(rows[0]["token"]
            .as_str()
            .context("Missing token in response")?
            .to_owned())
    }
    pub fn forget(&self, id: &str) -> Result<()> {
        self.sql(&format!("DELETE FROM agents WHERE id={}", quote(id)))?;
        Ok(())
    }
    pub fn clear_pending(&self, token: &str) -> Result<()> {
        self.sql(&format!("DELETE FROM pending WHERE token={}", quote(token)))?;
        Ok(())
    }
    pub fn update_session(
        &self,
        id: &str,
        path: &str,
        native_id: &str,
        token: Option<&str>,
    ) -> Result<()> {
        let guard = token
            .map(|t| format!(" AND token={}", quote(t)))
            .unwrap_or_default();
        self.sql(&format!(
            "UPDATE agents SET session={},native_id={} WHERE id={}{guard}",
            quote(path),
            quote(native_id),
            quote(id)
        ))?;
        Ok(())
    }
}
