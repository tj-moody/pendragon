use crate::harness::Harness;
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

pub struct Workspace {
    pub id: String,
    pub root: PathBuf,
}

impl Store {
    pub fn workspaces(&self) -> Result<Vec<Workspace>> {
        self.sql("SELECT id,path FROM workspaces ORDER BY path")?
            .iter()
            .map(|row| {
                Ok(Workspace {
                    id: row["id"].as_str().context("Missing workspace ID")?.into(),
                    root: PathBuf::from(row["path"].as_str().context("Missing workspace path")?),
                })
            })
            .collect()
    }

    pub fn for_project(&self, project: String) -> Self {
        Self {
            state: self.state.clone(),
            project,
        }
    }
    pub fn new(state: PathBuf, project: String) -> Result<Self> {
        let manager = Self {
            state: state.canonicalize()?,
            project,
        };
        manager.sql(
            "
            CREATE TABLE IF NOT EXISTS agents (
                id TEXT PRIMARY KEY, project TEXT NOT NULL, token TEXT NOT NULL,
                session TEXT NOT NULL, native_id TEXT NOT NULL, primary_agent INTEGER NOT NULL,
                display_name TEXT
            );
            CREATE UNIQUE INDEX IF NOT EXISTS one_primary ON agents(project) WHERE primary_agent=1;
            CREATE TABLE IF NOT EXISTS pending (
                token TEXT PRIMARY KEY, project TEXT NOT NULL, id TEXT NOT NULL,
                resume INTEGER NOT NULL, started INTEGER NOT NULL,
                make_primary INTEGER NOT NULL DEFAULT 1, harness TEXT NOT NULL DEFAULT 'pi'
            );
        ",
        )?;
        manager.ensure_column("pending", "make_primary", "INTEGER NOT NULL DEFAULT 1")?;
        manager.ensure_column("agents", "display_name", "TEXT")?;
        manager.ensure_column("agents", "harness", "TEXT NOT NULL DEFAULT 'pi'")?;
        manager.ensure_column("pending", "harness", "TEXT NOT NULL DEFAULT 'pi'")?;
        manager.migrate_pending()?;
        Ok(manager)
    }

    fn migrate_pending(&self) -> Result<()> {
        if self.has_project_pk()?
            && let Err(error) = self.sql(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS pending_v2 (
                     token TEXT PRIMARY KEY, project TEXT NOT NULL, id TEXT NOT NULL,
                     resume INTEGER NOT NULL, started INTEGER NOT NULL,
                     make_primary INTEGER NOT NULL DEFAULT 1, harness TEXT NOT NULL DEFAULT 'pi'
                 );
                 INSERT OR IGNORE INTO pending_v2 (token, project, id, resume, started, make_primary, harness)
                 SELECT token, project, id, resume, started, make_primary, harness FROM pending;
                 DROP TABLE pending;
                 ALTER TABLE pending_v2 RENAME TO pending;
                 COMMIT;",
            )
            && self.has_project_pk()?
        {
            return Err(error);
        }
        Ok(())
    }

    fn has_project_pk(&self) -> Result<bool> {
        Ok(self
            .sql("PRAGMA table_info(pending)")?
            .iter()
            .any(|entry| entry["name"] == "project" && entry["pk"] == 1))
    }

    fn ensure_column(&self, table: &str, column: &str, definition: &str) -> Result<()> {
        if !self.has_column(table, column)?
            && let Err(error) = self.sql(&format!(
                "ALTER TABLE {table} ADD COLUMN {column} {definition}"
            ))
            && !self.has_column(table, column)?
        {
            return Err(error);
        }
        Ok(())
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        Ok(self
            .sql(&format!("PRAGMA table_info({table})"))?
            .iter()
            .any(|entry| entry["name"] == column))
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
        #[cfg(test)]
        for _ in 0..10 {
            match lock.try_lock() {
                Ok(()) => return Ok(lock),
                Err(fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(error) => return Err(error.into()),
            }
        }
        lock.try_lock()
            .context("Another manager is opening an agent in this workspace")?;
        Ok(lock)
    }

    pub fn reserve(
        &self,
        id: &str,
        token: &str,
        make_primary: bool,
        resume: bool,
        harness: Harness,
    ) -> Result<()> {
        let project = quote(&self.project);
        self.sql(&format!(
            "INSERT INTO pending (project,id,token,resume,started,make_primary,harness)
             VALUES ({project},{},{},{},unixepoch(),{},{});",
            quote(id),
            quote(token),
            usize::from(resume),
            usize::from(make_primary),
            quote(harness.slug())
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
                 INSERT INTO agents (id, project, token, session, native_id, primary_agent, harness)
                 SELECT id, project, token, {}, {}, make_primary, harness FROM pending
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
            "SELECT *, unixepoch()-started AS age FROM pending WHERE project={project} ORDER BY started, rowid"
        ))
    }
    pub fn rename(&self, id: &str, name: &str) -> Result<()> {
        let rows = self.sql(&format!(
            "UPDATE agents SET display_name=NULLIF({}, '') WHERE project={} AND id={} RETURNING id;",
            quote(name.trim()),
            quote(&self.project),
            quote(id)
        ))?;
        ensure!(!rows.is_empty(), "Agent no longer exists");
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_pending_table_primary_key() -> Result<()> {
        let out = Command::new("mktemp").arg("-d").output()?;
        ensure!(out.status.success());
        let dir = PathBuf::from(String::from_utf8(out.stdout)?.trim()).canonicalize()?;
        let db = dir.join("manager.sqlite3");
        let setup = Command::new("sqlite3")
            .arg(&db)
            .arg(
                "CREATE TABLE pending (
                    project TEXT PRIMARY KEY, id TEXT NOT NULL, token TEXT NOT NULL,
                    resume INTEGER NOT NULL, started INTEGER NOT NULL,
                    make_primary INTEGER NOT NULL DEFAULT 1, harness TEXT NOT NULL DEFAULT 'pi'
                );
                INSERT INTO pending VALUES ('proj', 'id1', 'tok1', 0, 100, 0, 'codex');",
            )
            .output()?;
        ensure!(setup.status.success());

        let store = Store::new(dir.clone(), "proj".into())?;
        store.reserve("id2", "tok2", false, false, Harness::Codex)?;
        let pending = store.pending()?;
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0]["id"], "id1");
        assert_eq!(pending[1]["id"], "id2");

        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
