use crate::git::{Repo, feed, resolve_commit};
use crate::workspace::Workspace;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const DISCARDED: &str = "refs/cw/discarded";
const UNFINISHED: &str = "cw-discard";

#[derive(Serialize)]
pub struct Discarded {
    hub: PathBuf,
    workspace: String,
    record: String,
    date: String,
    reason: String,
    commits: Vec<Commit>,
}

#[derive(Serialize)]
pub struct Commit {
    sha: String,
    subject: String,
}

pub fn reason(given: &str) -> Result<String> {
    let reason = given.split_whitespace().collect::<Vec<_>>().join(" ");
    ensure!(
        !reason.is_empty(),
        "--because needs the reason this work will never land"
    );
    Ok(reason)
}

pub fn commits(repo: &Repo, workspace: &Workspace) -> Result<Vec<Commit>> {
    let branch = format!("refs/heads/{}", workspace.branch());
    let mut tips = vec!["HEAD"];
    if resolve_commit(&repo.hub, &branch)?.is_some() {
        tips.push(&branch);
    }
    Ok(parse(&workspace.unlanded_log(
        workspace.base_commit()?.as_deref(),
        "--format=%H %s",
        &tips,
    )?))
}

pub fn describe(commits: &[Commit]) -> String {
    commits.iter().fold(String::new(), |mut text, commit| {
        let short = &commit.sha[..12.min(commit.sha.len())];
        let _ = writeln!(text, "    {short} {}", commit.subject);
        text
    })
}

fn parse(commits: &str) -> Vec<Commit> {
    commits
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| line.split_once(' ').unwrap_or((line, "")))
        .map(|(sha, subject)| Commit {
            sha: sha.to_string(),
            subject: subject.to_string(),
        })
        .collect()
}

pub fn record(repo: &Repo, workspace: &Workspace, reason: &str, commits: &[Commit]) -> Result<()> {
    let head = workspace.git(&["rev-parse", "HEAD"])?;
    let by = repo.hub_git(&["var", "GIT_COMMITTER_IDENT"])?;
    let slug = &workspace.meta.slug;
    let mut tag = format!("object {head}\ntype commit\ntag {slug}\ntagger {by}\n\n{reason}\n\n");
    for commit in commits {
        writeln!(tag, "{} {}", commit.sha, commit.subject)?;
    }
    let tag = feed(&repo.hub, &["mktag"], &tag)?;
    let reference = format!("{DISCARDED}/{slug}/{tag}");
    std::fs::write(workspace.git_dir.join(UNFINISHED), &reference)?;
    repo.hub_git(&["update-ref", &reference, &tag]).map(|_| ())
}

pub fn undo(repo: &Repo, git_dir: &Path) -> Result<()> {
    let unfinished = git_dir.join(UNFINISHED);
    let reference = match std::fs::read_to_string(&unfinished) {
        Ok(reference) => reference,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", unfinished.display()));
        }
    };
    let written = ["for-each-ref", "--format=%(refname)", &reference];
    if !reference.is_empty() && !repo.hub_git(&written)?.is_empty() {
        repo.hub_git(&["update-ref", "-d", &reference])?;
    }
    std::fs::remove_file(&unfinished)?;
    Ok(())
}

pub fn count(repo: &Repo) -> Result<usize> {
    Ok(repo
        .hub_git(&["for-each-ref", "--format=%(refname)", DISCARDED])?
        .lines()
        .count())
}

pub fn of_repo(repo: &Repo) -> Result<Vec<Discarded>> {
    let listed = repo.hub_git(&[
        "for-each-ref",
        "--sort=-taggerdate",
        "--format=%(refname)%00%(taggerdate:short)%00%(contents:subject)%00%(contents:body)%00",
        DISCARDED,
    ])?;
    let fields: Vec<&str> = listed.split('\0').collect();
    fields
        .as_chunks()
        .0
        .iter()
        .map(|record| read(&repo.hub, record))
        .collect()
}

fn read(hub: &Path, [reference, date, reason, commits]: &[&str; 4]) -> Result<Discarded> {
    let reference = reference.trim_start();
    let (workspace, _) = reference
        .strip_prefix(DISCARDED)
        .and_then(|path| path.strip_prefix('/')?.rsplit_once('/'))
        .with_context(|| format!("{reference} is not a name cw gives"))?;
    Ok(Discarded {
        hub: hub.to_path_buf(),
        workspace: workspace.to_string(),
        record: reference.to_string(),
        date: date.to_string(),
        reason: reason.to_string(),
        commits: parse(commits),
    })
}

impl Discarded {
    pub fn describe(&self) -> String {
        format!(
            "{} in {}, discarded {}: {}\n{}    recorded in {}\n",
            self.workspace,
            self.hub.display(),
            self.date,
            self.reason,
            describe(&self.commits),
            self.record
        )
    }
}
