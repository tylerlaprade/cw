use crate::config::Config;
use crate::git::{Repo, run_in};
use crate::index;
use crate::workspace::{Workspace, env_files, hub_name};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn ignored_to_keep(hub: &Path, workspace: &Workspace, config: &Config) -> Result<Vec<String>> {
    let listed = run_in(
        &workspace.folder,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ],
    )?;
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
        || config
            .env
            .inject
            .iter()
            .any(|inject| path == Path::new(&inject.file))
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

pub fn store(repo: &Repo, workspace: &Workspace, paths: &[String]) -> Result<PathBuf> {
    let folder_name = format!("{}-{}", hub_name(repo)?, workspace.meta.slug);
    let dir = index::state_dir()?
        .join("archive")
        .join(folder_name)
        .join(utc_stamp(SystemTime::now()));
    for path in paths {
        let destination = dir.join(path);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::rename(workspace.folder.join(path), &destination)
            .with_context(|| format!("moving {path} into {}", dir.display()))?;
    }
    Ok(dir)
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
    use super::{matches, utc_stamp};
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
