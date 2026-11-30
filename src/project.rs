use anyhow::{Result, ensure};
use std::{
    path::{Path, PathBuf},
    process::Command,
};
pub fn resolve(path: &Path) -> Result<PathBuf> {
    let cwd = path.canonicalize()?;
    ensure!(cwd.is_dir(), "expected a project directory");
    let out = Command::new("git")
        .current_dir(&cwd)
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    if out.status.success() {
        Ok(Path::new(std::str::from_utf8(&out.stdout)?.trim_end_matches('\n')).canonicalize()?)
    } else {
        Ok(cwd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn resolves_git_subdirectory() -> Result<()> {
        let tmp = Command::new("mktemp").arg("-d").output()?;
        let root = PathBuf::from(String::from_utf8(tmp.stdout)?.trim()).canonicalize()?;
        ensure!(
            Command::new("git")
                .arg("init")
                .arg("-q")
                .arg(&root)
                .status()?
                .success()
        );
        fs::create_dir(root.join("sub"))?;
        assert_eq!(resolve(&root.join("sub"))?, root);
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
