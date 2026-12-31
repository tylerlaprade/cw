use crate::cli::Outcome;
use crate::config::Config;
use crate::git::{
    Repo, changes, command, fetch, is_ancestor, log, operation_in_progress, run_in, unresolved,
};
use crate::workspace::{self, HeldCommit, LandStep, Workspace};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const LAND_LOCK: &str = "cw-land.lock";
const STALE_BASE: i32 = 75;
const PICKED_PREFIX: &str = "(cherry picked from commit ";

pub struct Commit {
    pub messages: Vec<String>,
    pub message_file: Option<PathBuf>,
    pub paths: Vec<PathBuf>,
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

pub fn sync(repo: &Repo, config: &Config) -> Result<Outcome> {
    let mut workspace = workspace::current(repo)?;
    if workspace.is_none() {
        crate::sync_rebase::reconcile_root(repo)?;
    }
    let base = match &workspace {
        Some(workspace) => workspace.meta.base.clone(),
        None => config.base_branch(repo)?,
    };
    let upstream = format!("origin/{base}");
    if let Some(operation) = operation_in_progress(&repo.git_dir) {
        bail!("a {operation} is in progress here; finish it before cw sync");
    }
    if let Err(error) = fetch(&repo.top, &base) {
        println!("could not fetch {upstream}: {error:#}");
        return Ok(Outcome::Failed);
    }
    if is_ancestor(&repo.top, &upstream, "HEAD")? {
        println!("up to date with {upstream}");
        return Ok(Outcome::Done);
    }
    if is_ancestor(&repo.top, "HEAD", &upstream)? {
        let output = command(&repo.top)
            .args(["merge", "--ff-only", "--quiet", &upstream])
            .output()?;
        if output.status.success() {
            if let Some(workspace) = &mut workspace
                && workspace.meta.land_hold.is_some()
            {
                workspace.release_land_hold()?;
            }
            println!("fast-forwarded to {upstream}");
            return Ok(Outcome::Done);
        }
        println!(
            "could not fast-forward to {upstream}:\n{}",
            stderr_of(&output)
        );
        println!("commit the edits git names (or land them), then run cw sync again");
        return Ok(Outcome::Failed);
    }
    replay_onto(repo, &upstream, workspace.as_mut())
}

fn replay_onto(repo: &Repo, upstream: &str, workspace: Option<&mut Workspace>) -> Result<Outcome> {
    let branch = repo
        .git(&["symbolic-ref", "--quiet", "--short", "HEAD"])
        .context("HEAD is detached, and cw sync needs a branch to move")?;
    let branch_ref = format!("refs/heads/{branch}");
    let old = repo.git(&["rev-parse", "HEAD"])?;
    let picked = picked_on(repo, upstream, &old)?;
    let marked = repo.git(&[
        "rev-list",
        "--reverse",
        "--cherry-mark",
        "--right-only",
        "--no-merges",
        &format!("{upstream}...{old}"),
    ])?;
    let onto = repo.git(&["rev-parse", upstream])?;
    let mut new = onto.clone();
    let picks: Vec<String> = marked
        .lines()
        .filter_map(|line| line.strip_prefix('+'))
        .filter(|commit| !picked.contains(*commit))
        .map(ToOwned::to_owned)
        .collect();
    let mut replayed = std::collections::HashMap::new();
    let mut rewritten = String::new();
    let mut already_there = Vec::new();
    for line in marked.lines() {
        let (mark, commit) = line.split_at(1);
        match mark {
            "=" => already_there.push(commit),
            "+" if picked.contains(commit) => already_there.push(commit),
            "+" => match replay_commit(repo, &branch_ref, &new, commit)? {
                Replay::Onto(next) if next == new => already_there.push(commit),
                Replay::Onto(next) => {
                    new = next;
                    let _ = writeln!(rewritten, "{commit} {new}");
                    replayed.insert(commit, new.clone());
                }
                Replay::Conflict(files) => {
                    if changes(&repo.top)?.all().next().is_none() {
                        return crate::sync_rebase::start(repo, upstream, picks, workspace);
                    }
                    report_conflict(repo, upstream, commit, &files)?;
                    return Ok(Outcome::Failed);
                }
            },
            _ => bail!("git rev-list --cherry-mark printed an unmarked line: {line}"),
        }
    }
    command(&repo.top)
        .args(["update-index", "-q", "--refresh"])
        .output()?;
    let check = command(&repo.top)
        .args(["read-tree", "-m", "-u", "-n", &old, &new])
        .output()?;
    if !check.status.success() {
        println!(
            "uncommitted edits touch files that changed on {upstream}; commit them, then run cw sync again:\n{}",
            stderr_of(&check)
        );
        return Ok(Outcome::Failed);
    }
    repo.git(&[
        "update-ref",
        "-m",
        &format!("cw sync: replay onto {upstream}"),
        &branch_ref,
        &new,
        &old,
    ])
    .context("the branch moved during cw sync; run it again")?;
    let moved = command(&repo.top)
        .args(["read-tree", "-m", "-u", &old, &new])
        .output()?;
    if !moved.status.success() {
        repo.git(&["update-ref", "-m", "cw sync: undo", &branch_ref, &old, &new])?;
        println!(
            "could not update the files here, so nothing moved:\n{}",
            stderr_of(&moved)
        );
        return Ok(Outcome::Failed);
    }
    run_rebase_hooks(repo, &old, &onto, &rewritten)?;
    if let Some(workspace) = workspace
        && workspace.meta.land_hold.is_some()
    {
        workspace.replay_land_hold(&replayed, &already_there)?;
    }
    if already_there.is_empty() {
        println!("replayed this branch's unpushed commits onto {upstream}");
        return Ok(Outcome::Done);
    }
    let mut listing = vec!["--no-walk", "--format=  %h %s"];
    listing.extend(&already_there);
    let dropped = log(&repo.top, &listing)?;
    if replayed.is_empty() {
        println!(
            "{upstream} already has every commit here, so this branch moved to it:\n{dropped}"
        );
    } else {
        println!(
            "replayed {} commit(s) onto {upstream} and dropped these, which it already has:\n{dropped}",
            replayed.len()
        );
    }
    Ok(Outcome::Done)
}

fn run_rebase_hooks(repo: &Repo, old: &str, onto: &str, rewritten: &str) -> Result<()> {
    run_hook(repo, &["post-checkout", "--", old, onto, "1"])?;
    if rewritten.is_empty() {
        return Ok(());
    }
    let list = repo
        .git_dir
        .join(format!("cw-rewritten-list-{}", std::process::id()));
    std::fs::write(&list, rewritten).with_context(|| format!("writing {}", list.display()))?;
    let ran = run_hook(
        repo,
        &[
            &format!("--to-stdin={}", list.display()),
            "post-rewrite",
            "--",
            "rebase",
        ],
    );
    std::fs::remove_file(&list).with_context(|| format!("removing {}", list.display()))?;
    ran
}

fn run_hook(repo: &Repo, hook: &[&str]) -> Result<()> {
    // Git ignores the exit status of post-checkout and post-rewrite, so a failing hook doesn't fail the sync.
    command(&repo.top)
        .args(["hook", "run", "--ignore-missing"])
        .args(hook)
        .status()
        .context("starting git hook run")?;
    Ok(())
}

enum Replay {
    Onto(String),
    Conflict(Vec<String>),
}

fn replay_commit(repo: &Repo, branch_ref: &str, onto: &str, commit: &str) -> Result<Replay> {
    let replayed = command(&repo.top)
        .args([
            "replay",
            "--ref-action=print",
            &format!("--ref={branch_ref}"),
            "--onto",
            onto,
            &format!("{commit}^!"),
        ])
        .output()?;
    if !replayed.status.success() {
        let merged = command(&repo.top)
            .args([
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                &format!("--merge-base={commit}^"),
                onto,
                commit,
            ])
            .output()?;
        let files: Vec<String> = String::from_utf8_lossy(&merged.stdout)
            .lines()
            .skip(1)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        if files.is_empty() {
            bail!("git replay of {commit} failed: {}", stderr_of(&replayed));
        }
        return Ok(Replay::Conflict(files));
    }
    let printed = String::from_utf8_lossy(&replayed.stdout);
    printed
        .lines()
        .find_map(
            |line| match line.split_whitespace().collect::<Vec<_>>()[..] {
                ["update", name, new, _] if name == branch_ref => {
                    Some(Replay::Onto(new.to_string()))
                }
                _ => None,
            },
        )
        .with_context(|| format!("git replay printed no update for {branch_ref}: {printed}"))
}

fn picked_on(repo: &Repo, upstream: &str, old: &str) -> Result<HashSet<String>> {
    let messages = log(
        &repo.top,
        &[
            "--format=%B",
            "--fixed-strings",
            &format!("--grep={PICKED_PREFIX}"),
            &format!("{old}..{upstream}"),
        ],
    )?;
    Ok(messages
        .lines()
        .filter_map(|line| line.trim().strip_prefix(PICKED_PREFIX)?.strip_suffix(')'))
        .map(str::to_string)
        .collect())
}

fn report_conflict(repo: &Repo, upstream: &str, commit: &str, files: &[String]) -> Result<()> {
    let named = log(&repo.top, &["--no-walk", "--format=%h %s", commit])?;
    println!(
        "{named}\nconflicts with {upstream} in {}. The uncommitted edits and this whole commit series are unchanged. Commit the edits here, then run cw sync again; its rebase will stop here for conflict resolution.",
        files.join(", ")
    );
    Ok(())
}

fn hold_refusal(workspace: &Workspace) -> Result<Option<String>> {
    let Some(hold) = &workspace.meta.land_hold else {
        return Ok(None);
    };
    let unlanded = workspace.unlanded_patches()?;
    if unlanded.is_empty() {
        return Ok(None);
    }
    let held_here = unlanded
        .iter()
        .filter(|(_, patch)| hold.holds(patch))
        .map(|(commit, _)| HeldCommit::of(&workspace.folder, commit).map(|held| held.describe()))
        .collect::<Result<Vec<_>>>()?;
    if !held_here.is_empty() {
        return Ok(Some(format!(
            "cw land would push commits held for: {}\n{}\nrun cw unhold to release them, then land",
            hold.reason,
            held_here
                .iter()
                .map(|line| format!("  {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        )));
    }
    let recorded: Vec<String> = hold.held.iter().map(HeldCommit::describe).collect();
    let recorded = recorded
        .iter()
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Some(format!(
        "the hold ({}) matches none of this branch's commits, so cw cannot tell what it protects. It recorded:\n{recorded}\nrun cw unhold to drop it, or cw hold again to hold the current commits",
        hold.reason
    )))
}

pub fn land(repo: &Repo, commit: &Commit) -> Result<Outcome> {
    let mut workspace = workspace::current(repo)?.context(
        "cw land runs inside a workspace made by cw new; in the main checkout, commit and push as before, and cw sync keeps it current",
    )?;
    let folder = workspace.folder.clone();
    match operation_in_progress(&workspace.git_dir) {
        Some("rebase") => {
            if !continue_rebase(&folder)? {
                return Ok(Outcome::Failed);
            }
            crate::sync_rebase::reconcile(&mut workspace)?;
        }
        Some(operation) => bail!("a {operation} is in progress here; finish it before cw land"),
        None => {}
    }
    if let Some(refusal) = hold_refusal(&workspace)? {
        println!("{refusal}");
        return Ok(Outcome::Failed);
    }
    if commit.paths.is_empty() && (!commit.messages.is_empty() || commit.message_file.is_some()) {
        bail!("a commit message needs the paths to commit; name them after the message");
    }
    let named: Vec<PathBuf> = commit
        .paths
        .iter()
        .map(|path| path.strip_prefix(&folder).unwrap_or(path).to_path_buf())
        .collect();
    let edits = changes(&folder)?;
    let left_out: Vec<&str> = edits
        .all()
        .map(String::as_str)
        .filter(|changed| {
            !named
                .iter()
                .any(|path| Path::new(changed).starts_with(path))
        })
        .collect();
    if !left_out.is_empty() {
        println!(
            "cw land needs a clean tree so the gate builds exactly what lands. Name these in the land too, or undo them: {}",
            left_out.join(", ")
        );
        return Ok(Outcome::Failed);
    }
    if !commit.paths.is_empty() {
        if edits.is_empty() && workspace.commits_hold(&named)? {
            println!("nothing new to commit; landing the commits already here");
        } else if !make_commit(&folder, commit)? {
            return Ok(Outcome::Failed);
        }
    }
    let Some(mut base) = fetch_base(&mut workspace)? else {
        return Ok(Outcome::Failed);
    };
    let mut turn = None;
    let mut passed = None;
    loop {
        if let Some(outcome) = onto_upstream(&mut workspace, &base)? {
            return Ok(outcome);
        }
        let head = repo.git(&["rev-parse", "HEAD"])?;
        let result = gate(&mut workspace, repo, &base, passed.as_deref())?;
        if result == Gate::Failed {
            return Ok(Outcome::Failed);
        }
        if turn.is_none() {
            turn = Some(take_turn(repo, &workspace)?);
        }
        let Some(mut next) = fetch_base(&mut workspace)? else {
            return Ok(Outcome::Failed);
        };
        if repo.git(&["rev-parse", "HEAD"])? != head {
            return gate_failure(
                &mut workspace,
                "HEAD moved since the gate started; run cw land again",
            );
        }
        if result == Gate::Passed && next == base {
            if let Some(outcome) = push(&mut workspace, &head)? {
                return Ok(outcome);
            }
            let Some(updated) = fetch_base(&mut workspace)? else {
                return Ok(Outcome::Failed);
            };
            next = updated;
        }
        let upstream = workspace.upstream();
        if next == base || !is_ancestor(&folder, &base, &next)? {
            let message = format!("{upstream} did not advance from {base}");
            if result == Gate::Stale {
                return gate_failure(
                    &mut workspace,
                    &format!("gate exited with {STALE_BASE} but {message}"),
                );
            }
            workspace.record_land_error(LandStep::Push, &message)?;
            println!("{message}");
            return Ok(Outcome::Failed);
        }
        println!("{upstream} moved since the gate ran; checking what it added");
        passed = (result == Gate::Passed).then_some(head);
        base = next;
    }
}

fn fetch_base(workspace: &mut Workspace) -> Result<Option<String>> {
    let upstream = workspace.upstream();
    if let Err(error) = fetch(&workspace.folder, &workspace.meta.base) {
        let message = format!("fetching {upstream} failed: {error:#}");
        workspace.record_land_error(LandStep::Push, &message)?;
        println!("{message}");
        return Ok(None);
    }
    run_in(
        &workspace.folder,
        &["rev-parse", &format!("refs/remotes/{upstream}")],
    )
    .map(Some)
}

fn onto_upstream(workspace: &mut Workspace, base: &str) -> Result<Option<Outcome>> {
    let folder = workspace.folder.clone();
    let upstream = workspace.upstream();
    if is_ancestor(&folder, "HEAD", base)? {
        workspace.finish_land()?;
        println!("nothing to land: everything here is on {upstream}");
        return Ok(Some(Outcome::Done));
    }
    if is_ancestor(&folder, base, "HEAD")? {
        return Ok(None);
    }
    let rebased = command(&folder)
        .args(["rebase", "--quiet", base])
        .output()?;
    if rebased.status.success() {
        return Ok(None);
    }
    let conflicts = unresolved(&folder)?;
    let message = if conflicts.is_empty() {
        stderr_of(&rebased)
    } else {
        format!("conflicts in {}", conflicts.join(", "))
    };
    workspace.record_land_error(LandStep::Rebase, &message)?;
    println!("rebasing onto {upstream} stopped: {message}");
    println!("resolve them, git add them, and run cw land again; it continues the rebase");
    Ok(Some(Outcome::Failed))
}

fn take_turn(repo: &Repo, workspace: &Workspace) -> Result<File> {
    let path = repo.common_dir.join(LAND_LOCK);
    let turn = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match turn.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            let holder = std::fs::read_to_string(&path)?;
            match holder.trim() {
                "" => println!("waiting for another land to push"),
                named => println!("waiting for {named} to push"),
            }
            turn.lock()
                .with_context(|| format!("waiting for {}", path.display()))?;
        }
        Err(TryLockError::Error(error)) => {
            return Err(error).with_context(|| format!("locking {}", path.display()));
        }
    }
    std::fs::write(&path, format!("the land in {}", workspace.folder.display()))?;
    Ok(turn)
}

fn push(workspace: &mut Workspace, head: &str) -> Result<Option<Outcome>> {
    let folder = workspace.folder.clone();
    let upstream = workspace.upstream();
    let landing = log(
        &folder,
        &["--format=  %h %s", &format!("{upstream}..{head}")],
    )?;
    let pushed = command(&folder)
        .args([
            "push",
            "--porcelain",
            "origin",
            &format!("{head}:refs/heads/{}", workspace.meta.base),
        ])
        .output()?;
    if pushed.status.success() {
        workspace.finish_land()?;
        println!("landed on {upstream}:\n{landing}");
        return Ok(Some(Outcome::Done));
    }
    let report = format!(
        "{}\n{}",
        String::from_utf8_lossy(&pushed.stdout),
        stderr_of(&pushed)
    );
    if report.contains("(fetch first)") || report.contains("(non-fast-forward)") {
        return Ok(None);
    }
    let message = report.trim().to_string();
    workspace.record_land_error(LandStep::Push, &message)?;
    println!("push failed:\n{message}");
    Ok(Some(Outcome::Failed))
}

#[derive(PartialEq, Eq)]
enum Gate {
    Passed,
    Stale,
    Failed,
}

fn gate_failure(workspace: &mut Workspace, message: &str) -> Result<Outcome> {
    workspace.record_land_error(LandStep::Gate, message)?;
    println!("{message}");
    Ok(Outcome::Failed)
}

fn gate(workspace: &mut Workspace, repo: &Repo, base: &str, passed: Option<&str>) -> Result<Gate> {
    let Some(gate) = Config::land_gate(repo, base)? else {
        return Ok(Gate::Passed);
    };
    println!("gate: {gate}");
    let mut run = Command::new("sh");
    run.args(["-c", &gate])
        .current_dir(&workspace.folder)
        .env("CW_LAND_BASE", base)
        .env("CW_WORKSPACE", &workspace.folder);
    match passed {
        Some(commit) => run.env("CW_LAND_PASSED", commit),
        None => run.env_remove("CW_LAND_PASSED"),
    };
    let status = run
        .status()
        .with_context(|| format!("starting the gate {gate}"))?;
    if status.success() {
        return Ok(Gate::Passed);
    }
    if status.code() == Some(STALE_BASE) {
        return Ok(Gate::Stale);
    }
    let message = format!("{gate} exited with {status}");
    workspace.record_land_error(LandStep::Gate, &message)?;
    println!(
        "the gate failed ({message}); fix it, then land the fix with cw land -m <message> <paths>"
    );
    Ok(Gate::Failed)
}

fn continue_rebase(folder: &Path) -> Result<bool> {
    let conflicts = unresolved(folder)?;
    if !conflicts.is_empty() {
        println!(
            "the rebase still has conflicts in {}; resolve them, git add them, and run cw land again",
            conflicts.join(", ")
        );
        return Ok(false);
    }
    let continued = command(folder)
        .env("GIT_EDITOR", "true")
        .args(["rebase", "--continue"])
        .output()?;
    if continued.status.success() {
        return Ok(true);
    }
    let conflicts = unresolved(folder)?;
    if conflicts.is_empty() {
        println!("git rebase --continue failed:\n{}", stderr_of(&continued));
    } else {
        println!(
            "the next commit conflicts too, in {}; resolve them, git add them, and run cw land again",
            conflicts.join(", ")
        );
    }
    Ok(false)
}

fn make_commit(folder: &Path, commit: &Commit) -> Result<bool> {
    if commit.messages.is_empty() && commit.message_file.is_none() {
        bail!("give the commit message with -m or -F");
    }
    let mut add = command(folder);
    add.args(["add", "-A", "--"]).args(&commit.paths);
    let added = add.output()?;
    if !added.status.success() {
        bail!("git add failed: {}", stderr_of(&added));
    }
    let mut git_commit = command(folder);
    git_commit.arg("commit");
    for message in &commit.messages {
        git_commit.args(["-m", message]);
    }
    if let Some(file) = &commit.message_file {
        git_commit.arg("-F").arg(file);
    }
    git_commit.arg("--").args(&commit.paths);
    if git_commit.status()?.success() {
        // A pre-commit hook that formats a path stages it in the temporary index of a
        // `commit -- <paths>`, so the real index keeps the unformatted version.
        let resynced = command(folder)
            .args(["add", "-A", "--"])
            .args(&commit.paths)
            .output()?;
        if !resynced.status.success() {
            bail!("git add after the commit failed: {}", stderr_of(&resynced));
        }
        Ok(true)
    } else {
        println!("git commit failed, so nothing landed");
        Ok(false)
    }
}
