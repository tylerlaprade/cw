use anyhow::{Context, Result};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const CARGO_LOCK_FILE: &str = ".cargo-lock";
const CARGO_LOCK_DEPTH: usize = 3;
const FRESHNESS_DEPTH: usize = 2;

pub struct Cloned {
    pub path: String,
    pub from: PathBuf,
}

pub fn clone_paths(checkouts: &[PathBuf], folder: &Path, paths: &[String]) -> Result<Vec<Cloned>> {
    let mut cloned = Vec::new();
    for relative in paths {
        let destination = folder.join(relative);
        if destination.exists() {
            continue;
        }
        let Some(from) = freshest(checkouts, relative) else {
            continue;
        };
        let source = from.join(relative);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let locks = hold_cargo_builds(&source)?;
        clone_tree(&source, &destination)
            .with_context(|| format!("cloning {} into the workspace", source.display()))?;
        drop(locks);
        cloned.push(Cloned {
            path: relative.clone(),
            from: from.clone(),
        });
    }
    Ok(cloned)
}

fn freshest<'a>(checkouts: &'a [PathBuf], relative: &str) -> Option<&'a PathBuf> {
    checkouts
        .iter()
        .filter_map(|checkout| last_changed(&checkout.join(relative)).map(|time| (time, checkout)))
        .max_by_key(|(time, _)| *time)
        .map(|(_, checkout)| checkout)
}

fn last_changed(path: &Path) -> Option<SystemTime> {
    let mut latest = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()?;
    newest_below(path, FRESHNESS_DEPTH, &mut latest);
    Some(latest)
}

fn newest_below(dir: &Path, depth: usize, latest: &mut SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) {
            *latest = (*latest).max(modified);
        }
        if depth > 1 {
            newest_below(&entry.path(), depth - 1, latest);
        }
    }
}

// A build running in the source while it is cloned could leave a fingerprint newer than its artifact.
fn hold_cargo_builds(source: &Path) -> Result<Vec<File>> {
    let mut lock_files = Vec::new();
    find_cargo_locks(source, CARGO_LOCK_DEPTH, &mut lock_files);
    let mut held = Vec::new();
    for path in lock_files {
        let file = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
        match file.try_lock_shared() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                eprintln!(
                    "cw: waiting for the cargo build that holds {}",
                    path.display()
                );
                file.lock_shared()?;
            }
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("locking {}", path.display()));
            }
        }
        held.push(file);
    }
    Ok(held)
}

fn find_cargo_locks(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_file() && entry.file_name() == CARGO_LOCK_FILE {
            found.push(path);
        } else if kind.is_dir() && depth > 1 {
            find_cargo_locks(&path, depth - 1, found);
        }
    }
}

#[cfg(target_os = "macos")]
fn clone_tree(source: &Path, destination: &Path) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let source = CString::new(source.as_os_str().as_bytes())?;
    let destination = CString::new(destination.as_os_str().as_bytes())?;
    // SAFETY: both arguments are valid NUL-terminated paths that outlive the call.
    let result = unsafe { libc::clonefile(source.as_ptr(), destination.as_ptr(), 0) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().into())
    }
}

#[cfg(not(target_os = "macos"))]
fn clone_tree(source: &Path, destination: &Path) -> Result<()> {
    let status = std::process::Command::new("cp")
        .arg("-a")
        .arg("--reflink=auto")
        .arg(source)
        .arg(destination)
        .status()
        .context("starting cp")?;
    anyhow::ensure!(status.success(), "cp exited with {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{clone_paths, find_cargo_locks};
    use std::fs::{File, FileTimes};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    fn build_folder(checkout: &Path, binary: &str, age: Duration) {
        let build = checkout.join("target/debug");
        std::fs::create_dir_all(&build).unwrap();
        std::fs::write(build.join(".cargo-lock"), "").unwrap();
        std::fs::write(build.join("app"), binary).unwrap();
        let then = FileTimes::new().set_modified(SystemTime::now() - age);
        for dir in [checkout.join("target"), build] {
            File::open(dir).unwrap().set_times(then).unwrap();
        }
    }

    #[test]
    fn clones_each_path_from_its_freshest_copy_and_skips_missing_ones() {
        let hub = tempfile::tempdir().unwrap();
        let busy = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        build_folder(hub.path(), "stale", Duration::from_secs(3600));
        build_folder(busy.path(), "fresh", Duration::from_secs(60));
        let checkouts = [hub.path().to_path_buf(), busy.path().to_path_buf()];
        let cloned = clone_paths(
            &checkouts,
            folder.path(),
            &["target".into(), "web/node_modules".into()],
        )
        .unwrap();
        assert_eq!(cloned.len(), 1);
        assert_eq!(cloned[0].path, "target");
        assert_eq!(cloned[0].from, busy.path());
        assert_eq!(
            std::fs::read_to_string(folder.path().join("target/debug/app")).unwrap(),
            "fresh"
        );
        assert!(!folder.path().join("web").exists());
    }

    #[test]
    fn finds_cargo_locks_within_three_levels() {
        let root = tempfile::tempdir().unwrap();
        for dir in ["debug", "x86_64-pc-windows-gnu/debug", "a/b/c"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
            std::fs::write(root.path().join(dir).join(".cargo-lock"), "").unwrap();
        }
        let mut found = Vec::new();
        find_cargo_locks(root.path(), 3, &mut found);
        found.sort();
        assert_eq!(found.len(), 2);
    }
}
