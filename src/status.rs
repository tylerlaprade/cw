use crate::git::{NotAGitCheckout, Repo, changes, run_in};
use crate::index;
use crate::workspace::{self, LandError, Workspace};
use anyhow::Result;
use serde::Serialize;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
pub struct Report {
    workspace: bool,
    hub: Option<PathBuf>,
    name: Option<String>,
    session: Option<String>,
    path: Option<PathBuf>,
    number: Option<u32>,
    base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    missing_base: Option<String>,
    unlanded: Vec<CommitLine>,
    dirty: Vec<String>,
    untracked: Vec<String>,
    behind: Option<u32>,
    land_error: Option<LandError>,
    land_hold: Option<String>,
}

#[derive(Serialize)]
struct CommitLine {
    sha: String,
    subject: String,
}

impl Report {
    fn outside() -> Self {
        Self {
            workspace: false,
            hub: None,
            name: None,
            session: None,
            path: None,
            number: None,
            base: None,
            missing_base: None,
            unlanded: Vec::new(),
            dirty: Vec::new(),
            untracked: Vec::new(),
            behind: Some(0),
            land_error: None,
            land_hold: None,
        }
    }

    fn of(hub: &Path, workspace: &Workspace) -> Result<Self> {
        let folder = &workspace.folder;
        let format = "--format=%H%x1f%s";
        let (log, behind) = if let Some(base) = workspace.base_commit()? {
            let log = run_in(folder, &["log", format, &format!("{base}..HEAD")])?;
            let count = run_in(folder, &["rev-list", "--count", &format!("HEAD..{base}")])?;
            (log, Some(count.parse()?))
        } else {
            let mut log = run_in(
                folder,
                &["log", format, "HEAD", "--not", "--remotes=origin"],
            )?;
            if log.is_empty() {
                log = run_in(folder, &["log", format, "-1", "HEAD"])?;
            }
            (log, None)
        };
        let unlanded: Vec<CommitLine> = log
            .lines()
            .filter_map(|line| line.split_once('\u{1f}'))
            .map(|(sha, subject)| CommitLine {
                sha: sha.to_string(),
                subject: subject.to_string(),
            })
            .collect();
        let edits = changes(&workspace.folder)?;
        let land_hold = match crate::sync_rebase::active_hold(workspace)? {
            Some(reason) => Some(reason),
            None => match &workspace.meta.land_hold {
                Some(hold) if behind.is_none() => Some(hold.reason.clone()),
                Some(hold)
                    if !unlanded.is_empty()
                        && workspace
                            .unlanded_patches()?
                            .iter()
                            .any(|(_, patch)| hold.holds(patch)) =>
                {
                    Some(hold.reason.clone())
                }
                _ => None,
            },
        };
        Ok(Self {
            workspace: true,
            hub: Some(hub.to_path_buf()),
            name: Some(workspace.meta.name.clone()),
            session: workspace.meta.session.clone(),
            path: Some(workspace.folder.clone()),
            number: Some(workspace.meta.number),
            base: Some(workspace.meta.base.clone()),
            missing_base: behind.is_none().then(|| workspace.missing_base()),
            unlanded,
            dirty: edits.tracked,
            untracked: edits.untracked,
            behind,
            land_error: workspace.meta.land_error.clone(),
            land_hold,
        })
    }

    pub fn describe(&self) -> String {
        let mut text = String::new();
        let (Some(name), Some(path)) = (&self.name, &self.path) else {
            return "not inside a cw workspace\n".to_string();
        };
        let _ = writeln!(text, "{name} at {}", path.display());
        if let Some(reason) = &self.missing_base {
            let _ = writeln!(text, "  {reason}, treating these commits as unlanded:");
        } else if let Some(behind) = self.behind {
            let _ = writeln!(
                text,
                "  {} unlanded commit(s), {behind} behind origin/{}",
                self.unlanded.len(),
                self.base.as_deref().unwrap_or("?")
            );
        }
        for commit in &self.unlanded {
            let _ = writeln!(
                text,
                "    {} {}",
                &commit.sha[..12.min(commit.sha.len())],
                commit.subject
            );
        }
        if !self.dirty.is_empty() || !self.untracked.is_empty() {
            let _ = writeln!(
                text,
                "  uncommitted: {}",
                self.dirty
                    .iter()
                    .chain(&self.untracked)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        if let Some(reason) = &self.land_hold {
            let _ = writeln!(text, "  land held: {reason}");
        }
        if let Some(error) = &self.land_error {
            let _ = writeln!(
                text,
                "  last land failed at {}: {}",
                error.step.label(),
                error.message
            );
        }
        text
    }
}

pub fn here(start: &Path) -> Result<Report> {
    let Ok(repo) = Repo::discover(start) else {
        return Ok(Report::outside());
    };
    match workspace::current(&repo)? {
        Some(workspace) => Report::of(&repo.hub, &workspace),
        None => Ok(Report::outside()),
    }
}

pub fn of_repo(repo: &Repo) -> Result<Vec<Report>> {
    workspace::all(repo)?
        .iter()
        .map(|workspace| Report::of(&repo.hub, workspace))
        .collect()
}

pub fn every_indexed() -> Result<Vec<Report>> {
    let hubs: BTreeSet<PathBuf> = index::all()?.into_values().map(|entry| entry.hub).collect();
    let mut reports = Vec::new();
    for hub in hubs.iter().filter(|hub| hub.is_dir()) {
        match Repo::discover(hub) {
            Ok(repo) => reports.extend(of_repo(&repo)?),
            Err(error) if error.is::<NotAGitCheckout>() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(reports)
}
