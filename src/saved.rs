use crate::git::{Repo, feed, resolve_commit, run_in};
use crate::workspace::Workspace;
use anyhow::Result;
use std::collections::BTreeSet;

const SAVED: &str = "refs/cw/removed";
const LISTED: usize = 10;

pub fn save_commits(
    repo: &Repo,
    workspace: &Workspace,
    base: Option<&str>,
) -> Result<Option<String>> {
    let mut seen = BTreeSet::new();
    let mut add = |listed: String| seen.extend(listed.lines().map(str::to_string));
    add(workspace.git(&["rev-parse", "HEAD"])?);
    add(workspace.git(&["rev-list", "--walk-reflogs", "HEAD", "--"])?);
    add(workspace.git(&[
        "for-each-ref",
        "--format=%(objectname)",
        "refs/worktree",
        "refs/bisect",
        "refs/rewritten",
    ])?);
    let branch = format!("refs/heads/{}", workspace.branch());
    let tip = resolve_commit(&repo.hub, &branch)?;
    if let Some(tip) = &tip {
        add(tip.clone());
        add(repo.hub_git(&["rev-list", "--walk-reflogs", &branch, "--"])?);
    }

    let mut asked: Vec<String> = seen.into_iter().collect();
    asked.extend(base.map(|base| format!("^{base}")));
    asked.push(String::new());
    let family = feed(
        &repo.hub,
        &["rev-list", "--children", "--stdin"],
        &asked.join("\n"),
    )?;
    let mut updates = Vec::new();
    for commit in family.lines().filter(|line| !line.contains(' ')) {
        let saved = format!("{SAVED}/{}/{commit}", workspace.meta.slug);
        updates.push(format!("update {saved} {commit}\n"));
    }
    if !updates.is_empty() {
        feed(&repo.hub, &["update-ref", "--stdin"], &updates.concat())?;
    }
    Ok(tip)
}

pub fn announce(repo: &Repo, workspace: &Workspace) -> Result<()> {
    let folder = format!("{SAVED}/{}", workspace.meta.slug);
    let listed = run_in(
        &repo.hub,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(objectname:short) %(committerdate:short) %(subject)",
            &format!("--no-merged=refs/remotes/{}", workspace.upstream()),
            &folder,
        ],
    )?;
    let commits: Vec<&str> = listed.lines().collect();
    if commits.is_empty() {
        return Ok(());
    }
    eprintln!("cw: kept under {folder} when this workspace was removed:");
    for commit in commits.iter().take(LISTED) {
        eprintln!("  {commit}");
    }
    if commits.len() > LISTED {
        eprintln!("  and {} older", commits.len() - LISTED);
    }
    Ok(())
}
