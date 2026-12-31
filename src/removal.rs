use crate::cli::Outcome;
use crate::config::Config;
use crate::git::{Repo, operation_in_progress, resolve_commit};
use crate::procs::CwdTable;
use crate::workspace::{Workspace, hub_name, read_meta, registered};
use crate::{archive, discard, index, saved};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

const REMOVING: &str = "cw remove\n";
const REMOVING_MARK: &str = ".cw-removing";
const REMOVED_MARK: &str = ".cw-removed-";

pub fn is_being_removed(git_dir: &Path) -> bool {
    is_ours(&git_dir.join("locked"))
}

fn is_ours(lock: &Path) -> bool {
    std::fs::read_to_string(lock).is_ok_and(|text| text == REMOVING)
}

pub fn remove(
    repo: &Repo,
    config: &Config,
    workspaces: &[Workspace],
    discard: Option<&str>,
    dry_run: bool,
) -> Result<Outcome> {
    let mut outcome = Outcome::Done;
    for workspace in workspaces {
        let folder = workspace.folder.display();
        if !workspace.folder.is_dir() {
            println!("already removed {folder}");
            continue;
        }
        let mut reason = reason_to_keep(repo, workspace, discard.is_some())?;
        if reason.is_none() {
            if dry_run {
                println!("would remove {folder}");
                let keep = archive::ignored_to_keep(&repo.hub, workspace, config)?;
                if !keep.is_empty() {
                    println!("  and first archive {}", keep.join(", "));
                }
                if discard.is_some() {
                    let commits = discard::commits(repo, workspace)?;
                    print!("  and set aside:\n{}", discard::describe(&commits));
                }
                continue;
            }
            reason = Removal::of(workspace, discard)?.run(repo, config)?;
        }
        if let Some(reason) = reason {
            println!("kept {folder}: {reason}");
            outcome = Outcome::Kept;
        } else {
            println!("removed {folder}");
        }
    }
    Ok(outcome)
}

fn reason_to_keep(repo: &Repo, workspace: &Workspace, discarding: bool) -> Result<Option<String>> {
    let lock = workspace.git_dir.join("locked");
    if lock.exists() && !is_ours(&lock) {
        return Ok(Some("locked with git worktree lock".to_string()));
    }
    if let Some(operation) = operation_in_progress(&workspace.git_dir) {
        return Ok(Some(format!("a {operation} is in progress there")));
    }
    if let Some(inner) = worktree_inside(repo, workspace)? {
        return Ok(Some(format!(
            "another worktree is inside it, {}; if that folder is gone, run git worktree prune",
            inner.display()
        )));
    }
    if let Some(reason) = workspace.checkout().reason_to_keep()? {
        return Ok(Some(reason));
    }
    if !discarding && let Some(reason) = work_to_land(repo, workspace)? {
        return Ok(Some(reason));
    }
    let processes = CwdTable::read()?;
    let occupants = if discarding {
        processes.everyone_in(&workspace.folder)
    } else {
        processes.occupants(&workspace.folder)
    };
    if !occupants.is_empty() {
        let who: Vec<String> = occupants
            .iter()
            .map(|occupant| format!("{} (pid {})", occupant.command, occupant.pid))
            .collect();
        return Ok(Some(format!("in use by {}", who.join(", "))));
    }
    Ok(None)
}

fn work_to_land(repo: &Repo, workspace: &Workspace) -> Result<Option<String>> {
    let Some(base) = resolve_commit(&repo.hub, &format!("refs/remotes/{}", workspace.upstream()))?
    else {
        return Ok(Some(workspace.missing_base()));
    };
    let head = workspace.git(&["rev-parse", "HEAD"])?;
    let branch = workspace.branch();
    let tip = resolve_commit(&repo.hub, &format!("refs/heads/{branch}"))?;
    let on_branch = tip.map(|tip| (tip, format!(" on {branch}")));
    for (tip, place) in [(head, String::new())].into_iter().chain(on_branch) {
        let unlanded = repo.hub_git(&["rev-list", "--count", &tip, &format!("^{base}")])?;
        if unlanded != "0" {
            return Ok(Some(format!(
                "{unlanded} commit(s){place} not on {}",
                workspace.upstream()
            )));
        }
    }
    Ok(None)
}

fn worktree_inside(repo: &Repo, workspace: &Workspace) -> Result<Option<PathBuf>> {
    let Some(folder) = registered(&workspace.git_dir) else {
        bail!("git no longer knows {}", workspace.folder.display());
    };
    Ok(git_dirs(repo)?
        .iter()
        .filter(|git_dir| **git_dir != workspace.git_dir)
        .filter_map(|git_dir| registered(git_dir))
        .find(|other| other.starts_with(&folder)))
}

fn git_dirs(repo: &Repo) -> Result<Vec<PathBuf>> {
    match std::fs::read_dir(repo.common_dir.join("worktrees")) {
        Ok(entries) => Ok(entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<_>>()?),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).context("listing this repository's worktrees"),
    }
}

struct Removal {
    folder: PathBuf,
    moved: Workspace,
    discard: Option<String>,
}

impl Removal {
    fn of(workspace: &Workspace, discard: Option<&str>) -> Result<Self> {
        Ok(Self {
            discard: discard.map(str::to_string),
            folder: workspace.folder.clone(),
            moved: Workspace {
                folder: aside(&workspace.folder, REMOVING_MARK)?,
                git_dir: workspace.git_dir.clone(),
                meta: workspace.meta.clone(),
            },
        })
    }

    fn run(&self, repo: &Repo, config: &Config) -> Result<Option<String>> {
        if self.moved.folder.exists() {
            return Ok(Some(format!(
                "{} is left from a remove that was cut off; delete it once you have what you need from it",
                self.moved.folder.display()
            )));
        }
        if !take(&self.git_dir().join("locked"))? {
            return Ok(Some("locked with git worktree lock".to_string()));
        }
        let tip = match self.unregister(repo, config) {
            Ok(Ok(tip)) => tip,
            Ok(Err(reason)) => {
                self.undo(repo)?;
                return Ok(Some(reason));
            }
            Err(error) => {
                self.undo(repo).with_context(|| format!("{error:#}"))?;
                return Err(error);
            }
        };
        if let Some(tip) = tip {
            delete_branch(repo, &self.moved.branch(), &tip);
        }
        let doomed = aside(
            &self.folder,
            &format!("{REMOVED_MARK}{}", std::process::id()),
        )?;
        std::fs::rename(&self.moved.folder, &doomed)?;
        delete_in_background(&doomed)?;
        Ok(None)
    }

    fn unregister(
        &self,
        repo: &Repo,
        config: &Config,
    ) -> Result<std::result::Result<Option<String>, String>> {
        if !take(&self.git_dir().join("index.lock"))? {
            return Ok(Err("git is running there".to_string()));
        }
        let here = Workspace {
            folder: self.folder.clone(),
            git_dir: self.moved.git_dir.clone(),
            meta: self.moved.meta.clone(),
        };
        let base = here.base_commit()?;
        let mut tip = saved::save_commits(repo, &here, base.as_deref())?;

        std::fs::rename(&self.folder, &self.moved.folder)
            .with_context(|| format!("moving {} aside", self.folder.display()))?;
        let keep = archive::ignored_to_keep(&repo.hub, &self.moved, config)?;
        let archive = archive::prepare(repo, &self.moved, &keep)?;
        if let Some(reason) = reason_to_keep(repo, &self.moved, self.discard.is_some())? {
            return Ok(Err(reason));
        }
        let missed = match &archive {
            Some(archive) => archive.missed_a_change(&self.moved.folder)?,
            None => false,
        };
        if missed || archive::ignored_to_keep(&repo.hub, &self.moved, config)? != keep {
            return Ok(Err("files git ignores are being written there".to_string()));
        }
        let mut set_aside = None;
        if let Some(reason) = &self.discard {
            tip = saved::save_commits(repo, &self.moved, base.as_deref())?;
            let commits = discard::commits(repo, &self.moved)?;
            discard::record(repo, &self.moved, reason, &commits)?;
            set_aside = Some(commits);
        }
        if let Some(archive) = &archive {
            archive.take_from(&self.moved)?;
        }
        let folder = self.folder.to_string_lossy();
        repo.hub_git(&["worktree", "remove", "--force", "--force", &folder])?;
        if let Some(archive) = &archive {
            println!("archived {} into {}", keep.join(", "), archive.display());
        }
        if let Some(commits) = &set_aside {
            print!(
                "set aside, and cw list --discarded shows them:\n{}",
                discard::describe(commits)
            );
        }
        Ok(Ok(tip))
    }

    fn undo(&self, repo: &Repo) -> Result<()> {
        if self.moved.folder.exists() {
            std::fs::rename(&self.moved.folder, &self.folder).with_context(|| {
                format!(
                    "{0} was made again while cw was removing it, and the workspace is safe in {1}; move the new {0} away and run cw again",
                    self.folder.display(),
                    self.moved.folder.display()
                )
            })?;
        }
        archive::give_back(self.git_dir(), &self.folder)?;
        discard::undo(repo, self.git_dir())?;
        for name in ["index.lock", "locked"] {
            let lock = self.git_dir().join(name);
            if is_ours(&lock) {
                std::fs::remove_file(&lock)?;
            }
        }
        Ok(())
    }

    fn git_dir(&self) -> &Path {
        &self.moved.git_dir
    }
}

fn take(lock: &Path) -> Result<bool> {
    match File::create_new(lock) {
        Ok(mut file) => {
            if let Err(error) = file.write_all(REMOVING.as_bytes()) {
                std::fs::remove_file(lock)?;
                return Err(error).with_context(|| format!("writing {}", lock.display()));
            }
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error).with_context(|| format!("making {}", lock.display())),
    }
}

fn aside(folder: &Path, mark: &str) -> Result<PathBuf> {
    let name = folder
        .file_name()
        .context("the workspace has no folder name")?
        .to_string_lossy();
    Ok(folder.with_file_name(format!(".{name}{mark}")))
}

pub fn undo_interrupted(repo: &Repo) -> Result<()> {
    for git_dir in git_dirs(repo)? {
        if !is_being_removed(&git_dir) {
            continue;
        }
        let (Some(meta), Some(folder)) = (read_meta(&git_dir)?, registered(&git_dir)) else {
            continue;
        };
        let workspace = Workspace {
            folder,
            git_dir,
            meta,
        };
        let removal = Removal::of(&workspace, None)?;
        if !removal.folder.exists() && !removal.moved.folder.exists() {
            continue;
        }
        if let Err(error) = removal.undo(repo) {
            eprintln!("cw: {error:#}");
        }
    }
    Ok(())
}

fn delete_branch(repo: &Repo, branch: &str, tip: &str) {
    let name = format!("refs/heads/{branch}");
    let checked_out = ["for-each-ref", "--format=%(worktreepath)", &name];
    match repo.hub_git(&checked_out) {
        Ok(folder) if folder.is_empty() => {}
        Ok(folder) => {
            eprintln!("cw: kept the branch {branch}, which is checked out in {folder}");
            return;
        }
        Err(error) => {
            eprintln!("cw: kept the branch {branch}: {error:#}");
            return;
        }
    }
    if let Err(error) = repo.hub_git(&["update-ref", "--no-deref", "-d", &name, tip]) {
        eprintln!("cw: kept the branch {branch}: {error:#}");
        return;
    }
    let section = format!("branch.{branch}");
    let settings = ["config", "--get-regexp", &format!("^{section}\\.")];
    if repo.hub_git(&settings).is_ok()
        && let Err(error) = repo.hub_git(&["config", "--remove-section", &section])
    {
        eprintln!("cw: left the settings of {branch}: {error:#}");
    }
}

fn delete_in_background(path: &Path) -> Result<()> {
    let status = std::process::Command::new("sh")
        .args(["-c", "rm -rf -- \"$1\" </dev/null >/dev/null 2>&1 &", "sh"])
        .arg(path)
        .process_group(0)
        .status()
        .context("starting the background delete")?;
    anyhow::ensure!(
        status.success(),
        "the background delete exited with {status}"
    );
    Ok(())
}

pub fn sweep_removed(repo: &Repo) -> Result<()> {
    let parent = repo
        .hub
        .parent()
        .context("the main checkout has no parent folder")?;
    let prefix = format!("{}-", hub_name(repo)?);
    sweep_directory(parent, |folder| folder.starts_with(&prefix))?;

    let mut names_by_parent = BTreeMap::<_, BTreeSet<_>>::new();
    for (folder, record) in index::all()? {
        if record.hub == repo.hub
            && let (Some(directory), Some(name)) = (folder.parent(), folder.file_name())
            && directory != parent
        {
            names_by_parent
                .entry(directory.to_path_buf())
                .or_default()
                .insert(name.to_string_lossy().into_owned());
        }
    }
    for (directory, names) in names_by_parent {
        if directory.is_dir() {
            sweep_directory(&directory, |folder| names.contains(folder))?;
        }
    }
    Ok(())
}

fn sweep_directory(directory: &Path, belongs_to_repo: impl Fn(&str) -> bool) -> Result<()> {
    for entry in std::fs::read_dir(directory)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some((folder, pid)) = name
            .strip_prefix('.')
            .and_then(|name| name.rsplit_once(REMOVED_MARK))
            && pid.parse::<u32>().is_ok()
            && belongs_to_repo(folder)
        {
            delete_in_background(&entry.path())?;
        }
    }
    Ok(())
}
