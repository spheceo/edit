//! A replacement is validated and (for a cloud project) uploaded before
//! publishing it. Keep the previous inode until the project save succeeds.
use std::path::{Path, PathBuf};

pub(super) struct Swap {
    current: PathBuf,
    staged: PathBuf,
    previous: Option<PathBuf>,
}

impl Swap {
    pub fn begin(staged: &Path, current: &Path) -> Result<Self, String> {
        if crate::file_pins::pinned(current) {
            return Err("an export is using the current render; retry after it finishes".into());
        }
        let previous = if current.is_file() {
            let keep = staged.with_extension("previous");
            // A crash may have left a previous link. Never remove the
            // current path: viewers continue reading its original inode.
            let _ = std::fs::remove_file(&keep);
            std::fs::hard_link(current, &keep)
                .map_err(|e| format!("keeping the previous render: {e}"))?;
            Some(keep)
        } else {
            None
        };
        if let Err(error) = std::fs::rename(staged, current) {
            if let Some(keep) = previous {
                let _ = std::fs::remove_file(keep);
            }
            return Err(format!("replacing the effect: {error}"));
        }
        Ok(Self {
            current: current.into(),
            staged: staged.into(),
            previous,
        })
    }

    pub fn finish(mut self) {
        // Publish succeeded: disarm rollback before removing the backup.
        self.current.clear();
        if let Some(keep) = &self.previous {
            let _ = std::fs::remove_file(keep);
        }
        if let Some(dir) = self.staged.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        if self.current.as_os_str().is_empty() {
            return;
        }
        let result = if let Some(keep) = &self.previous {
            let _ = std::fs::hard_link(&self.current, &self.staged);
            std::fs::rename(keep, &self.current)
        } else {
            std::fs::rename(&self.current, &self.staged)
        };
        if let Err(error) = result {
            crate::diag::warn(
                "effects",
                &format!("restoring the previous render: {error}"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_project_save_restores_the_playing_file_and_keeps_the_staged_retry() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".title.replacing");
        std::fs::create_dir(&dir).unwrap();
        let current = home.path().join("title.mp4");
        let staged = dir.join("title.mp4");
        let cached = home.path().join("cloud.mp4");
        std::fs::write(&current, b"before").unwrap();
        std::fs::hard_link(&current, &cached).unwrap();
        std::fs::write(&staged, b"after").unwrap();
        let export = crate::file_pins::pin([&current]);
        assert!(Swap::begin(&staged, &current).is_err());
        assert_eq!(std::fs::read(&current).unwrap(), b"before");
        drop(export);
        drop(Swap::begin(&staged, &current).unwrap());
        assert_eq!(std::fs::read(&current).unwrap(), b"before");
        assert_eq!(std::fs::read(&staged).unwrap(), b"after");
        Swap::begin(&staged, &current).unwrap().finish();
        assert_eq!(std::fs::read(&current).unwrap(), b"after");
        assert!(!dir.exists());
        // The previous cloud object remains usable by other project versions.
        assert_eq!(std::fs::read(&cached).unwrap(), b"before");
    }
}
