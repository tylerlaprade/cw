use crate::config::Config;
use crate::git::Repo;
use crate::index;
use crate::workspace::{Workspace, as_cw_wrote_it, env_files, hub_name};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn ignored_to_keep(hub: &Path, workspace: &Workspace, config: &Config) -> Result<Vec<String>> {
    let listed = workspace.git(&[
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "-z",
    ])?;
    let mut keep: Vec<String> = Vec::new();
    let mut paths: Vec<&str> = listed
        .split('\0')
        .map(|path| path.trim_end_matches('/'))
        .filter(|path| !path.is_empty())
        .collect();
    paths.sort_unstable();
    for path in paths {
        let inside_kept = keep.iter().any(|kept| Path::new(path).starts_with(kept));
        if !inside_kept && !rebuildable(path, hub, workspace, config) {
            keep.push(path.to_string());
        }
    }
    Ok(keep)
}

fn rebuildable(path: &str, hub: &Path, workspace: &Workspace, config: &Config) -> bool {
    let path = Path::new(path);
    let listed = |entries: &[String]| entries.iter().any(|entry| matches(path, entry));
    listed(&config.warm.clone)
        || listed(&config.remove.rebuildable)
        || (config
            .env
            .inject
            .iter()
            .any(|inject| path == Path::new(&inject.file))
            && as_cw_wrote_it(hub, workspace, config, path))
        || copied_unchanged(path, hub, workspace, config)
}

fn matches(path: &Path, entry: &str) -> bool {
    if entry.contains('/') {
        path.starts_with(entry)
    } else {
        path.components()
            .any(|component| component.as_os_str() == entry)
    }
}

fn copied_unchanged(path: &Path, hub: &Path, workspace: &Workspace, config: &Config) -> bool {
    let copied = env_files(hub, config)
        .iter()
        .any(|file| Path::new(file) == path);
    if !copied {
        return false;
    }
    let (Ok(original), Ok(copy)) = (
        std::fs::read(hub.join(path)),
        std::fs::read(workspace.folder.join(path)),
    ) else {
        return false;
    };
    original == copy
}

const RECORD: &str = "cw-archived.json";

#[derive(Serialize, Deserialize)]
pub struct Archive {
    dir: PathBuf,
    paths: Vec<String>,
    #[serde(skip)]
    copied: Option<Snapshot>,
}

type Snapshot = Vec<(PathBuf, u64, SystemTime)>;

pub fn prepare(repo: &Repo, workspace: &Workspace, paths: &[String]) -> Result<Option<Archive>> {
    if paths.is_empty() {
        return Ok(None);
    }
    let folder_name = format!("{}-{}", hub_name(repo)?, workspace.meta.slug);
    let mut archive = Archive {
        dir: index::state_dir()?
            .join("archive")
            .join(folder_name)
            .join(utc_stamp(SystemTime::now())),
        paths: paths.to_vec(),
        copied: None,
    };
    archive.make_folders()?;
    if !archive.can_take_from(&workspace.folder)? {
        archive.copy_from(&workspace.folder)?;
    }
    Ok(Some(archive))
}

impl Archive {
    pub fn display(&self) -> std::path::Display<'_> {
        self.dir.display()
    }

    fn make_folders(&self) -> Result<()> {
        for path in &self.paths {
            let destination = self.dir.join(path);
            let parent = destination.parent().unwrap_or(&self.dir);
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        Ok(())
    }

    fn can_take_from(&self, folder: &Path) -> Result<bool> {
        let probe = self.dir.join(".cw-probe");
        let linked = std::fs::hard_link(folder.join(".git"), &probe).is_ok();
        if linked {
            std::fs::remove_file(&probe)?;
        }
        Ok(linked)
    }

    fn copy_from(&mut self, folder: &Path) -> Result<()> {
        self.copied = Some(self.snapshot(folder)?);
        for path in &self.paths {
            copy(&folder.join(path), &self.dir.join(path))
                .with_context(|| format!("copying {path} into {}", self.dir.display()))?;
        }
        Ok(())
    }

    fn snapshot(&self, folder: &Path) -> Result<Snapshot> {
        let mut seen = Vec::new();
        let mut pending: Vec<PathBuf> = self.paths.iter().map(|path| folder.join(path)).collect();
        while let Some(path) = pending.pop() {
            let about = path.symlink_metadata()?;
            if about.is_dir() {
                for entry in std::fs::read_dir(&path)? {
                    pending.push(entry?.path());
                }
            }
            seen.push((path, about.len(), about.modified()?));
        }
        seen.sort();
        Ok(seen)
    }

    pub fn missed_a_change(&self, folder: &Path) -> Result<bool> {
        match &self.copied {
            Some(copied) => Ok(self.snapshot(folder)? != *copied),
            None => Ok(false),
        }
    }

    pub fn take_from(&self, workspace: &Workspace) -> Result<()> {
        if self.copied.is_some() {
            return Ok(());
        }
        let unfinished = workspace.git_dir.join(format!("{RECORD}.new"));
        std::fs::write(&unfinished, serde_json::to_vec(self)?)?;
        std::fs::rename(&unfinished, workspace.git_dir.join(RECORD))?;
        for path in &self.paths {
            std::fs::rename(workspace.folder.join(path), self.dir.join(path))
                .with_context(|| format!("moving {path} into {}", self.dir.display()))?;
        }
        Ok(())
    }
}

pub fn give_back(git_dir: &Path, folder: &Path) -> Result<()> {
    let record = git_dir.join(RECORD);
    let archive: Archive = match std::fs::read(&record) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("reading {}", record.display()))?,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", record.display())),
    };
    for path in &archive.paths {
        let (from, to) = (archive.dir.join(path), folder.join(path));
        if from.symlink_metadata().is_err() {
            continue;
        }
        if to.symlink_metadata().is_ok() {
            eprintln!("cw: left {path} in {}", archive.display());
            continue;
        }
        std::fs::rename(&from, &to)
            .with_context(|| format!("moving {path} back from {}", archive.display()))?;
    }
    std::fs::remove_file(&record)?;
    Ok(())
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    let output = Command::new("cp")
        .args(["-R", "-P", "-p"])
        .args([from, to])
        .output()
        .context("starting cp")?;
    anyhow::ensure!(
        output.status.success(),
        "cp failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn utc_stamp(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let days = i64::try_from(seconds / 86_400).unwrap_or(0);
    let of_day = seconds % 86_400;
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let day_of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}{:02}{:02}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

#[cfg(test)]
mod tests {
    use super::{Archive, matches, utc_stamp};
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn stamps_are_utc_dates() {
        assert_eq!(utc_stamp(UNIX_EPOCH), "1970-01-01T000000Z");
        let moment = UNIX_EPOCH + Duration::from_secs(1_796_429_045);
        assert_eq!(utc_stamp(moment), "2026-12-05T000405Z");
        let leap_day = UNIX_EPOCH + Duration::from_hours(264_384);
        assert_eq!(utc_stamp(leap_day), "2000-02-29T000000Z");
    }

    #[test]
    fn a_copy_to_another_disk_keeps_links_and_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let (from, to) = (root.path().join("from"), root.path().join("to"));
        std::fs::create_dir_all(from.join("inner")).unwrap();
        let secret = from.join("inner/.env");
        std::fs::write(&secret, "KEY=1\n").unwrap();
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
        symlink("inner/.env", from.join("link")).unwrap();

        let mut archive = Archive {
            dir: to.clone(),
            paths: vec!["inner".to_string(), "link".to_string()],
            copied: None,
        };
        archive.make_folders().unwrap();
        archive.copy_from(&from).unwrap();

        assert!(secret.exists());
        assert!(!archive.missed_a_change(&from).unwrap());

        let copied = to.join("inner/.env");
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "KEY=1\n");
        let mode = std::fs::metadata(&copied).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let link = std::fs::read_link(to.join("link")).unwrap();
        assert_eq!(link, Path::new("inner/.env"));

        std::fs::write(&secret, "KEY=1\nLATE=1\n").unwrap();
        assert!(archive.missed_a_change(&from).unwrap());
    }

    #[test]
    fn bare_names_match_any_folder_and_paths_match_their_tree() {
        assert!(matches(Path::new("bin/__pycache__"), "__pycache__"));
        assert!(matches(
            Path::new("web-client/node_modules"),
            "web-client/node_modules"
        ));
        assert!(matches(
            Path::new("web-client/node_modules/x"),
            "web-client/node_modules"
        ));
        assert!(!matches(
            Path::new("web-client/node_modules_old"),
            "web-client/node_modules"
        ));
        assert!(!matches(Path::new("notes.log"), "__pycache__"));
    }
}
