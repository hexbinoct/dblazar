//! DBlazar was called "dbide" before its first public release. Someone who used it then keeps
//! their connections, settings, tabs and saved passwords (`secrets` handles those).

use std::path::{Path, PathBuf};

pub(crate) const OLD_NAME: &str = "dbide";

const FILES: [&str; 3] = ["connections.json", "settings.json", "session.json"];

/// Where dbide kept its files, if it was ever used here.
pub(crate) fn data_dir() -> Option<PathBuf> {
    let dir = directories::ProjectDirs::from("", "", OLD_NAME)?
        .config_dir()
        .to_path_buf();
    dir.exists().then_some(dir)
}

/// On the first start (no `new` folder yet), copy dbide's files. The originals stay.
pub fn import_data(new: &Path) {
    if let Some(old) = data_dir()
        && let Err(e) = copy_files(&old, new)
    {
        log::warn!("could not import dbide's files: {e}");
    }
}

/// All or nothing: the files are gathered beside `new`, which then appears in one step.
fn copy_files(old: &Path, new: &Path) -> std::io::Result<()> {
    if new.exists() {
        return Ok(());
    }
    let partial = new.with_extension("importing");
    std::fs::create_dir_all(&partial)?;
    for name in FILES {
        let from = old.join(name);
        if from.exists() {
            std::fs::copy(&from, partial.join(name))?;
        }
    }
    std::fs::rename(&partial, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_once_and_keeps_the_originals() {
        let root = std::env::temp_dir().join(format!("dblazar-import-{}", uuid::Uuid::new_v4()));
        let (old, new) = (root.join("old"), root.join("app").join("config"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("connections.json"), "[1]").unwrap();
        std::fs::write(old.join("crash.log"), "x").unwrap();
        copy_files(&old, &new).unwrap();
        let read = |p: &Path| std::fs::read_to_string(p.join("connections.json")).unwrap();
        assert_eq!(read(&new), "[1]");
        assert!(!new.join("crash.log").exists() && !new.join("settings.json").exists());

        // Later starts never overwrite what DBlazar saved since.
        std::fs::write(new.join("connections.json"), "[2]").unwrap();
        copy_files(&old, &new).unwrap();
        assert_eq!((read(&new), read(&old)), ("[2]".into(), "[1]".into()));
        let _ = std::fs::remove_dir_all(root);
    }
}
