use crate::cli::Outcome;
use crate::git::{
    Repo, command, is_ancestor, operation_in_progress, patch_key, run_in, unresolved,
};
use crate::workspace::{LandHold, Workspace};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const AREA: &str = "cw-sync-rebase";
const JOB: &str = "job.json";
const TODO: &str = "todo";
const CHECKPOINT: &str = "rewritten";
const STAGED: &str = "rewritten.new";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Rebase {
    version: u8,
    branch: String,
    original_head: String,
    upstream: String,
    picks: Vec<String>,
    hold: Option<LandHold>,
}

struct LockedRebase {
    file: File,
    job: Rebase,
}

fn read_job(directory: &Path) -> Result<Option<LockedRebase>> {
    let area = directory.join(AREA);
    match fs::symlink_metadata(&area) {
        Ok(metadata) => ensure!(metadata.is_dir(), "sync state is not its own directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("reading the sync state directory"),
    }
    let path = area.join(JOB);
    let mut file = match OpenOptions::new().read(true).write(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let expected = file.metadata()?;
    let actual = fs::symlink_metadata(&path)?;
    ensure!(
        actual.is_file() && (actual.dev(), actual.ino()) == (expected.dev(), expected.ino()),
        "sync job ownership is unknown; the retained hold is unchanged"
    );
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            bail!("cw sync is still running; the retained hold is unchanged")
        }
        Err(TryLockError::Error(error)) => {
            return Err(error).context("locking the retained sync rebase");
        }
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    let job: Rebase = serde_json::from_str(&text)
        .with_context(|| format!("reading the retained sync rebase in {}", path.display()))?;
    ensure!(job.version == 1, "unsupported retained sync rebase version");
    Ok(Some(LockedRebase { file, job }))
}

fn shell_quote(path: &Path) -> String {
    shell_word(&path.to_string_lossy())
}

fn shell_word(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn write_new(path: &Path, contents: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    file.write_all(contents)?;
    file.sync_data()?;
    Ok(())
}

fn cleanup(directory: &Path, file: &File) -> Result<()> {
    let directory = directory.join(AREA);
    ensure!(
        fs::symlink_metadata(&directory)?.is_dir(),
        "sync state directory changed; retaining it"
    );
    let expected = file.metadata()?;
    let actual = fs::symlink_metadata(directory.join(JOB))?;
    ensure!(
        actual.is_file() && (actual.dev(), actual.ino()) == (expected.dev(), expected.ino()),
        "sync state ownership changed; retaining it"
    );
    for name in [TODO, CHECKPOINT, STAGED, JOB] {
        let path = directory.join(name);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("removing {}", path.display()));
            }
        }
    }
    fs::remove_dir(&directory).with_context(|| format!("removing {}", directory.display()))
}

fn active(directory: &Path, job: &Rebase) -> Result<bool> {
    match operation_in_progress(directory) {
        None => return Ok(false),
        Some("rebase") => {}
        Some(operation) => {
            bail!("a {operation} is in progress; the retained sync hold is unchanged")
        }
    }
    let native = directory.join("rebase-merge");
    for (name, expected) in [
        ("orig-head", &job.original_head),
        ("head-name", &job.branch),
        ("onto", &job.upstream),
    ] {
        ensure!(
            fs::read_to_string(native.join(name))?.trim() == expected,
            "another rebase owns this workspace; the retained hold is unchanged"
        );
    }
    Ok(true)
}

fn oid(value: &str) -> Result<()> {
    ensure!(
        matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "unrecognized native rewrite object ID"
    );
    Ok(())
}

fn completed_mapping(
    folder: &Path,
    directory: &Path,
    job: &Rebase,
) -> Result<HashMap<String, String>> {
    ensure!(
        run_in(folder, &["symbolic-ref", "--quiet", "HEAD"])? == job.branch,
        "the branch changed during sync rebase; the retained hold is unchanged"
    );
    let checkpoint = fs::read_to_string(directory.join(AREA).join(CHECKPOINT)).context(
        "the native rebase did not retain its rewrite checkpoint; the hold is unchanged",
    )?;
    let mut lines = checkpoint.lines();
    let head = lines.next().context("empty native rewrite checkpoint")?;
    oid(head)?;
    ensure!(
        is_ancestor(folder, head, "HEAD")?,
        "the retained rewrite belongs to another branch history; the hold is unchanged"
    );
    let mut mapping = HashMap::new();
    for line in lines {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [old, new] = fields.as_slice() else {
            bail!("unrecognized native rewrite checkpoint line");
        };
        oid(old)?;
        oid(new)?;
        if let Some(previous) = mapping.insert((*old).to_string(), (*new).to_string()) {
            ensure!(
                previous == *new,
                "conflicting native rewrite mappings; the hold is unchanged"
            );
        }
    }
    for original in &job.picks {
        let rewritten = match mapping.get(original) {
            Some(rewritten) => rewritten.clone(),
            None if is_ancestor(folder, original, head)? => original.clone(),
            None => bail!("native rewrite for {original} is unknown; the hold is unchanged"),
        };
        ensure!(
            is_ancestor(folder, &rewritten, head)?,
            "native rewrite is outside the completed history; the hold is unchanged"
        );
        mapping.insert(original.clone(), rewritten);
    }
    Ok(mapping)
}

fn finish(folder: &Path, directory: &Path, workspace: Option<&mut Workspace>) -> Result<()> {
    let Some(locked) = read_job(directory)? else {
        return Ok(());
    };
    let job = &locked.job;
    if active(directory, job)? {
        return Ok(());
    }
    if run_in(folder, &["rev-parse", "HEAD"])? == job.original_head {
        ensure!(
            directory.join(AREA).join(CHECKPOINT).is_file(),
            "sync preparation was interrupted before its native rebase was confirmed; the hold is unchanged"
        );
        return cleanup(directory, &locked.file);
    }
    let mapping = completed_mapping(folder, directory, job)?;
    if let Some(expected) = &job.hold {
        let workspace = workspace.context("the retained sync hold has no workspace metadata")?;
        if workspace.meta.land_hold.as_ref() == Some(expected) {
            let borrowed: HashMap<_, _> = mapping
                .iter()
                .map(|(old, new)| (old.as_str(), new.clone()))
                .collect();
            workspace.replay_land_hold(&borrowed, &[])?;
        }
    }
    cleanup(directory, &locked.file)
}

pub fn reconcile(workspace: &mut Workspace) -> Result<()> {
    let folder = workspace.folder.clone();
    let directory = workspace.git_dir.clone();
    finish(&folder, &directory, Some(workspace))
}

pub fn reconcile_root(repo: &Repo) -> Result<()> {
    finish(&repo.top, &repo.git_dir, None)
}

pub fn active_hold(workspace: &Workspace) -> Result<Option<String>> {
    let Some(locked) = read_job(&workspace.git_dir)? else {
        return Ok(None);
    };
    let job = &locked.job;
    if active(&workspace.git_dir, job)?
        && let Some(hold) = &job.hold
        && workspace.meta.land_hold.as_ref() == Some(hold)
    {
        for commit in &job.picks {
            if !hold.holds(&patch_key(&workspace.folder, commit)?) {
                return Ok(None);
            }
        }
        return Ok(Some(hold.reason.clone()));
    }
    Ok(None)
}

pub fn start(
    repo: &Repo,
    upstream: &str,
    picks: Vec<String>,
    workspace: Option<&mut Workspace>,
) -> Result<Outcome> {
    ensure!(
        !repo
            .git_dir
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(|byte| matches!(byte, b'\n' | b'\r')),
        "Git's line-based rebase instructions cannot name this git directory"
    );
    ensure!(
        read_job(&repo.git_dir)?.is_none(),
        "a retained sync rebase must be reconciled before another starts"
    );
    let job = Rebase {
        version: 1,
        branch: repo.git(&["symbolic-ref", "--quiet", "HEAD"])?,
        original_head: repo.git(&["rev-parse", "HEAD"])?,
        upstream: repo.git(&["rev-parse", upstream])?,
        picks,
        hold: workspace
            .as_ref()
            .and_then(|workspace| workspace.meta.land_hold.clone()),
    };
    for commit in &job.picks {
        oid(commit)?;
    }
    let area = repo.git_dir.join(AREA);
    fs::create_dir(&area).context("creating this workspace's sync rebase state")?;
    let mut owned_job = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(area.join(JOB))?;
    owned_job.lock().context("locking the new sync rebase")?;
    owned_job.write_all(&serde_json::to_vec(&job)?)?;
    owned_job.sync_data()?;
    let staged = shell_quote(&area.join(STAGED));
    let native = shell_quote(&repo.git_dir.join("rebase-merge/rewritten-list"));
    let checkpoint = shell_quote(&area.join(CHECKPOINT));
    // Git removes rewritten-list after completion, so its native exec retains it before cleanup.
    let retain = format!(
        "git rev-parse HEAD > {staged} && if test -f {native}; then cat {native} >> {staged}; fi && mv {staged} {checkpoint}"
    );
    let mut todo = String::new();
    for commit in &job.picks {
        writeln!(todo, "pick {commit}\nexec {retain}")?;
    }
    writeln!(todo, "exec {retain}")?;
    write_new(&area.join(TODO), todo.as_bytes())?;
    ensure!(
        repo.git(&["rev-parse", "HEAD"])? == job.original_head,
        "the branch moved before sync rebase started"
    );
    let mut editor = String::new();
    for (name, expected) in [
        ("orig-head", &job.original_head),
        ("head-name", &job.branch),
        ("onto", &job.upstream),
    ] {
        let native = shell_quote(&repo.git_dir.join("rebase-merge").join(name));
        write!(
            editor,
            "test \"$(cat {native})\" = {} && ",
            shell_word(expected)
        )?;
    }
    write!(editor, "{retain} && cp {}", shell_quote(&area.join(TODO)))?;
    let result = command(&repo.top)
        .env("GIT_SEQUENCE_EDITOR", editor)
        .args([
            "rebase",
            "--interactive",
            "--no-autosquash",
            "--no-autostash",
            "--no-update-refs",
            "--empty=drop",
            &job.upstream,
        ])
        .output()?;
    if !result.status.success()
        && operation_in_progress(&repo.git_dir).is_none()
        && repo.git(&["rev-parse", "HEAD"])? == job.original_head
    {
        cleanup(&repo.git_dir, &owned_job)?;
    }
    owned_job
        .unlock()
        .context("releasing the sync rebase startup lock")?;
    drop(owned_job);
    if result.status.success() {
        finish(&repo.top, &repo.git_dir, workspace)?;
        println!("replayed this branch's whole unpushed series onto {upstream}");
        return Ok(Outcome::Done);
    }
    let conflicts = unresolved(&repo.top)?;
    if conflicts.is_empty() {
        println!(
            "git rebase stopped:\n{}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
    } else {
        println!(
            "the rebase stopped here in {}; resolve the files here, git add them, and run git rebase --continue. The whole branch stays in this workspace.",
            conflicts.join(", ")
        );
    }
    Ok(Outcome::Failed)
}
