use crate::git::{NotAGitCheckout, Repo, changes, patch_key, run_in};
use crate::index;
use crate::workspace::{self, LandError, LandHold, Workspace};
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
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
    #[serde(flatten)]
    details: Option<Details>,
    land_error: Option<LandError>,
    land_hold: Option<String>,
}

#[derive(Serialize)]
struct Details {
    dirty: Vec<String>,
    untracked: Vec<String>,
    behind: Option<u32>,
}

#[derive(Serialize)]
struct CommitLine {
    sha: String,
    subject: String,
}

enum View {
    Full,
    Landing(BTreeMap<String, Option<String>>),
}

impl View {
    fn base(&mut self, workspace: &Workspace) -> Result<Option<String>> {
        let Self::Landing(bases) = self else {
            return workspace.base_commit();
        };
        let upstream = workspace.upstream();
        if let Some(base) = bases.get(&upstream) {
            return Ok(base.clone());
        }
        let base = workspace.base_commit()?;
        bases.insert(upstream, base.clone());
        Ok(base)
    }

    fn matches_hold(
        &self,
        workspace: &Workspace,
        hold: &LandHold,
        commits: &[CommitLine],
    ) -> Result<bool> {
        match self {
            Self::Full => Ok(workspace
                .unlanded_patches()?
                .iter()
                .any(|(_, patch)| hold.holds(patch))),
            Self::Landing(_) => {
                for commit in commits {
                    if hold.holds(&patch_key(&workspace.folder, &commit.sha)?) {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }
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
            details: Some(Details {
                dirty: Vec::new(),
                untracked: Vec::new(),
                behind: Some(0),
            }),
            land_error: None,
            land_hold: None,
        }
    }

    fn of(hub: &Path, workspace: &Workspace, view: &mut View) -> Result<Self> {
        let folder = &workspace.folder;
        let format = "--format=%H%x1f%s";
        let base = view.base(workspace)?;
        let log = if let Some(base) = &base {
            run_in(folder, &["log", format, &format!("{base}..HEAD")])?
        } else {
            let mut log = run_in(
                folder,
                &["log", format, "HEAD", "--not", "--remotes=origin"],
            )?;
            if log.is_empty() {
                log = run_in(folder, &["log", format, "-1", "HEAD"])?;
            }
            log
        };
        let unlanded: Vec<CommitLine> = log
            .lines()
            .filter_map(|line| line.split_once('\u{1f}'))
            .map(|(sha, subject)| CommitLine {
                sha: sha.to_string(),
                subject: subject.to_string(),
            })
            .collect();
        let details = match view {
            View::Full => {
                let behind = match &base {
                    Some(base) => Some(
                        run_in(folder, &["rev-list", "--count", &format!("HEAD..{base}")])?
                            .parse()?,
                    ),
                    None => None,
                };
                let edits = changes(folder)?;
                Some(Details {
                    dirty: edits.tracked,
                    untracked: edits.untracked,
                    behind,
                })
            }
            View::Landing(_) => None,
        };
        let land_hold = match crate::sync_rebase::active_hold(workspace)? {
            Some(reason) => Some(reason),
            None => match &workspace.meta.land_hold {
                Some(hold) if base.is_none() => Some(hold.reason.clone()),
                Some(hold)
                    if !unlanded.is_empty() && view.matches_hold(workspace, hold, &unlanded)? =>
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
            missing_base: base.is_none().then(|| workspace.missing_base()),
            unlanded,
            details,
            land_error: workspace.meta.land_error.clone(),
            land_hold,
        })
    }

    pub fn describe(&self) -> String {
        let mut text = String::new();
        let (Some(name), Some(path)) = (&self.name, &self.path) else {
            return "not inside a cw workspace\n".to_string();
        };
        let details = self
            .details
            .as_ref()
            .expect("text output needs the full report");
        let _ = writeln!(text, "{name} at {}", path.display());
        if let Some(reason) = &self.missing_base {
            let _ = writeln!(text, "  {reason}, treating these commits as unlanded:");
        } else if let Some(behind) = details.behind {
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
        if !details.dirty.is_empty() || !details.untracked.is_empty() {
            let _ = writeln!(
                text,
                "  uncommitted: {}",
                details
                    .dirty
                    .iter()
                    .chain(&details.untracked)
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
        Some(workspace) => Report::of(&repo.hub, &workspace, &mut View::Full),
        None => Ok(Report::outside()),
    }
}

pub fn of_repo(repo: &Repo, landing: bool) -> Result<Vec<Report>> {
    let mut view = if landing {
        View::Landing(BTreeMap::new())
    } else {
        View::Full
    };
    workspace::all(repo)?
        .iter()
        .map(|workspace| Report::of(&repo.hub, workspace, &mut view))
        .collect()
}

pub fn every_indexed(landing: bool) -> Result<Vec<Report>> {
    let hubs: BTreeSet<PathBuf> = index::all()?.into_values().map(|entry| entry.hub).collect();
    let mut reports = Vec::new();
    for hub in hubs.iter().filter(|hub| hub.is_dir()) {
        match Repo::discover(hub) {
            Ok(repo) => reports.extend(of_repo(&repo, landing)?),
            Err(error) if error.is::<NotAGitCheckout>() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(reports)
}
