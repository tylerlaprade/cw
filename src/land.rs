use crate::cli::Outcome;
use crate::config::Config;
use crate::git::{
    Repo, changes, command, fetch, is_ancestor, operation_in_progress, run_in, unresolved,
};
use crate::workspace::{self, LandStep, Workspace};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ATTEMPTS: u32 = 5;

pub struct Commit {
    pub messages: Vec<String>,
    pub message_file: Option<PathBuf>,
    pub paths: Vec<PathBuf>,
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

pub fn sync(repo: &Repo, config: &Config) -> Result<Outcome> {
    let base = match workspace::current(repo)? {
        Some(workspace) => workspace.meta.base,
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
    replay_onto(repo, &upstream)
}

fn replay_onto(repo: &Repo, upstream: &str) -> Result<Outcome> {
    let branch = repo
        .git(&["symbolic-ref", "--quiet", "--short", "HEAD"])
        .context("HEAD is detached, and cw sync needs a branch to move")?;
    let branch_ref = format!("refs/heads/{branch}");
    let old = repo.git(&["rev-parse", "HEAD"])?;
    let replayed = command(&repo.top)
        .args([
            "replay",
            "--ref-action=print",
            "--onto",
            upstream,
            &format!("{upstream}..{branch_ref}"),
        ])
        .output()?;
    if !replayed.status.success() {
        println!(
            "the commits here that aren't on {upstream} conflict with it; rebase them by hand:\n{}",
            stderr_of(&replayed)
        );
        return Ok(Outcome::Failed);
    }
    let printed = String::from_utf8_lossy(&replayed.stdout);
    let new = printed
        .lines()
        .find_map(
            |line| match line.split_whitespace().collect::<Vec<_>>()[..] {
                ["update", name, new, _] if name == branch_ref => Some(new.to_string()),
                _ => None,
            },
        )
        .with_context(|| format!("git replay printed no update for {branch_ref}: {printed}"))?;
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
    println!("replayed this branch's unpushed commits onto {upstream}");
    Ok(Outcome::Done)
}

pub fn land(repo: &Repo, config: &Config, commit: &Commit) -> Result<Outcome> {
    let mut workspace = workspace::current(repo)?.context(
        "cw land runs inside a workspace made by cw new; in the main checkout, commit and push as before, and cw sync keeps it current",
    )?;
    let folder = workspace.folder.clone();
    match operation_in_progress(&workspace.git_dir) {
        Some("rebase") => {
            if !continue_rebase(&folder)? {
                return Ok(Outcome::Failed);
            }
        }
        Some(operation) => bail!("a {operation} is in progress here; finish it before cw land"),
        None => {}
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
    if !commit.paths.is_empty() && !make_commit(&folder, commit)? {
        return Ok(Outcome::Failed);
    }
    for attempt in 1..=ATTEMPTS {
        if let Some(outcome) = land_once(&mut workspace, config, attempt)? {
            return Ok(outcome);
        }
    }
    let message = format!(
        "{} kept moving through {ATTEMPTS} attempts",
        workspace.upstream()
    );
    workspace.record_land_error(LandStep::Push, &message)?;
    println!("{message}; run cw land again");
    Ok(Outcome::Failed)
}

fn land_once(workspace: &mut Workspace, config: &Config, attempt: u32) -> Result<Option<Outcome>> {
    let folder = workspace.folder.clone();
    let base = workspace.meta.base.clone();
    let upstream = workspace.upstream();
    if let Err(error) = fetch(&folder, &base) {
        let message = format!("fetching {upstream} failed: {error:#}");
        workspace.record_land_error(LandStep::Push, &message)?;
        println!("{message}");
        return Ok(Some(Outcome::Failed));
    }
    if is_ancestor(&folder, "HEAD", &upstream)? {
        workspace.clear_land_error()?;
        println!("nothing to land: everything here is on {upstream}");
        return Ok(Some(Outcome::Done));
    }
    if !is_ancestor(&folder, &upstream, "HEAD")? {
        let rebased = command(&folder)
            .args(["rebase", "--quiet", &upstream])
            .output()?;
        if !rebased.status.success() {
            let conflicts = unresolved(&folder)?;
            let message = if conflicts.is_empty() {
                stderr_of(&rebased)
            } else {
                format!("conflicts in {}", conflicts.join(", "))
            };
            workspace.record_land_error(LandStep::Rebase, &message)?;
            println!("rebasing onto {upstream} stopped: {message}");
            println!("resolve them, git add them, and run cw land again; it continues the rebase");
            return Ok(Some(Outcome::Failed));
        }
    }
    if let Some(gate) = &config.land.gate
        && !run_gate(workspace, gate, &upstream)?
    {
        return Ok(Some(Outcome::Failed));
    }
    let landing = run_in(
        &folder,
        &["log", "--format=  %h %s", &format!("{upstream}..HEAD")],
    )?;
    let pushed = command(&folder)
        .args([
            "push",
            "--porcelain",
            "origin",
            &format!("HEAD:refs/heads/{base}"),
        ])
        .output()?;
    if pushed.status.success() {
        workspace.clear_land_error()?;
        println!("landed on {upstream}:\n{landing}");
        return Ok(Some(Outcome::Done));
    }
    let report = format!(
        "{}\n{}",
        String::from_utf8_lossy(&pushed.stdout),
        stderr_of(&pushed)
    );
    if report.contains("(fetch first)") || report.contains("(non-fast-forward)") {
        println!("{upstream} moved while landing (attempt {attempt}); rebasing again");
        return Ok(None);
    }
    let message = report.trim().to_string();
    workspace.record_land_error(LandStep::Push, &message)?;
    println!("push failed:\n{message}");
    Ok(Some(Outcome::Failed))
}

fn run_gate(workspace: &mut Workspace, gate: &str, upstream: &str) -> Result<bool> {
    let base_commit = run_in(&workspace.folder, &["rev-parse", upstream])?;
    println!("gate: {gate}");
    let status = Command::new("sh")
        .args(["-c", gate])
        .current_dir(&workspace.folder)
        .env("CW_LAND_BASE", &base_commit)
        .env("CW_WORKSPACE", &workspace.folder)
        .status()
        .with_context(|| format!("starting the gate {gate}"))?;
    if status.success() {
        return Ok(true);
    }
    let message = format!("{gate} exited with {status}");
    workspace.record_land_error(LandStep::Gate, &message)?;
    println!(
        "the gate failed ({message}); fix it, then land the fix with cw land -m <message> <paths>"
    );
    Ok(false)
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
