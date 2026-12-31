use crate::cli::Outcome;
use crate::config::Config;
use crate::git::{Repo, changes, fetch, has_commit, is_ancestor, patch_key, run_in};
use crate::procs::CwdTable;
use crate::slug::slugify;
use crate::{archive, index, warm};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const META_FILE: &str = "cw.json";
const BRANCH_PREFIX: &str = "cw/";

#[derive(Clone, Deserialize, Serialize)]
pub struct Meta {
    pub name: String,
    pub slug: String,
    #[serde(default)]
    pub session: Option<String>,
    pub number: u32,
    pub base: String,
    pub land_error: Option<LandError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land_hold: Option<LandHold>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct LandHold {
    #[serde(default)]
    pub held: Vec<HeldCommit>,
    pub reason: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct HeldCommit {
    pub patch: String,
    pub commit: String,
    pub subject: String,
}

impl HeldCommit {
    pub fn of(dir: &Path, commit: &str) -> Result<Self> {
        Ok(Self {
            patch: patch_key(dir, commit)?,
            commit: commit.to_string(),
            subject: run_in(dir, &["log", "-1", "--format=%s", commit])?,
        })
    }

    pub fn describe(&self) -> String {
        format!(
            "{} {}",
            &self.commit[..12.min(self.commit.len())],
            self.subject
        )
    }
}

impl LandHold {
    pub fn holds(&self, patch: &str) -> bool {
        self.held.iter().any(|held| held.patch == patch)
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct LandError {
    pub step: LandStep,
    pub message: String,
    pub at: u64,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LandStep {
    Rebase,
    Gate,
    Push,
}

impl LandStep {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rebase => "rebase",
            Self::Gate => "gate",
            Self::Push => "push",
        }
    }
}

pub struct Workspace {
    pub folder: PathBuf,
    pub git_dir: PathBuf,
    pub meta: Meta,
}

impl Workspace {
    pub fn branch(&self) -> String {
        format!("{BRANCH_PREFIX}{}", self.meta.slug)
    }

    pub fn upstream(&self) -> String {
        format!("origin/{}", self.meta.base)
    }

    pub fn base_commit(&self) -> Result<Option<String>> {
        crate::git::resolve_commit(&self.folder, &format!("refs/remotes/{}", self.upstream()))
    }

    pub fn missing_base(&self) -> String {
        format!("{} is gone", self.upstream())
    }

    fn unlanded_revisions(&self) -> Result<String> {
        let base = self.base_commit()?.with_context(|| self.missing_base())?;
        run_in(&self.folder, &["rev-list", &format!("{base}..HEAD")])
    }

    fn update_meta(&mut self, change: impl FnOnce(&mut Meta)) -> Result<()> {
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.git_dir.join("cw-meta.lock"))?;
        lock.lock().context("locking this workspace's metadata")?;
        let mut meta = read_meta(&self.git_dir)?.context("workspace metadata went away")?;
        change(&mut meta);
        write_meta(&self.git_dir, &meta)?;
        self.meta = meta;
        Ok(())
    }

    pub fn hold_land(&mut self, reason: &str) -> Result<()> {
        let reason = reason.trim();
        if reason.is_empty() {
            bail!("name what the land waits for");
        }
        let revisions = self.unlanded_revisions()?;
        if revisions.is_empty() {
            bail!("there are no unlanded commits to hold");
        }
        let held = revisions
            .lines()
            .map(|commit| HeldCommit::of(&self.folder, commit))
            .collect::<Result<Vec<_>>>()?;
        self.update_meta(|meta| {
            meta.land_hold = Some(LandHold {
                held,
                reason: reason.to_string(),
            });
        })
    }

    pub fn unlanded_patches(&self) -> Result<Vec<(String, String)>> {
        self.unlanded_revisions()?
            .lines()
            .map(|commit| Ok((commit.to_string(), patch_key(&self.folder, commit)?)))
            .collect()
    }

    pub fn release_land_hold(&mut self) -> Result<()> {
        self.update_meta(|meta| meta.land_hold = None)
    }

    pub fn replay_land_hold(
        &mut self,
        replayed: &std::collections::HashMap<&str, String>,
        landed: &[&str],
    ) -> Result<()> {
        let expected = self.meta.land_hold.clone();
        let Some(hold) = &expected else {
            return Ok(());
        };
        let mut rekeyed = BTreeMap::new();
        for (old, new) in replayed {
            rekeyed.insert(
                patch_key(&self.folder, old)?,
                HeldCommit::of(&self.folder, new)?,
            );
        }
        let landed = landed
            .iter()
            .map(|commit| patch_key(&self.folder, commit))
            .collect::<Result<BTreeSet<_>>>()?;
        let carried: BTreeMap<String, HeldCommit> = hold
            .held
            .iter()
            .filter(|held| !landed.contains(&held.patch))
            .map(|held| {
                let moved = rekeyed.get(&held.patch).unwrap_or(held).clone();
                (moved.patch.clone(), moved)
            })
            .collect();
        self.update_meta(|meta| {
            if meta.land_hold != expected {
                return;
            }
            if let Some(hold) = &mut meta.land_hold {
                hold.held = carried.into_values().collect();
                if hold.held.is_empty() {
                    meta.land_hold = None;
                }
            }
        })
    }

    pub fn record_land_error(&mut self, step: LandStep, message: &str) -> Result<()> {
        let at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        self.update_meta(|meta| {
            meta.land_error = Some(LandError {
                step,
                message: message.to_string(),
                at,
            });
        })
    }

    pub fn finish_land(&mut self) -> Result<()> {
        self.update_meta(|meta| {
            meta.land_error = None;
            meta.land_hold = None;
        })
    }
}

#[derive(Serialize)]
pub struct Made {
    pub path: PathBuf,
    pub name: String,
    pub session: Option<String>,
    pub number: u32,
    pub branch: String,
    pub created: bool,
}

impl Made {
    fn of(workspace: &Workspace, created: bool) -> Self {
        Self {
            path: workspace.folder.clone(),
            name: workspace.meta.name.clone(),
            session: workspace.meta.session.clone(),
            number: workspace.meta.number,
            branch: workspace.branch(),
            created,
        }
    }
}

fn read_meta(git_dir: &Path) -> Result<Option<Meta>> {
    let path = git_dir.join(META_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn write_meta(git_dir: &Path, meta: &Meta) -> Result<()> {
    let staged = git_dir.join(format!("{META_FILE}.new"));
    std::fs::write(&staged, serde_json::to_string_pretty(meta)?)?;
    std::fs::rename(&staged, git_dir.join(META_FILE))?;
    Ok(())
}

pub fn current(repo: &Repo) -> Result<Option<Workspace>> {
    let Some(meta) = read_meta(&repo.git_dir)? else {
        return Ok(None);
    };
    let mut workspace = Workspace {
        folder: repo.top.clone(),
        git_dir: repo.git_dir.clone(),
        meta,
    };
    crate::sync_rebase::reconcile(&mut workspace)?;
    Ok(Some(workspace))
}

pub fn all(repo: &Repo) -> Result<Vec<Workspace>> {
    let Ok(entries) = std::fs::read_dir(repo.common_dir.join("worktrees")) else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let git_dir = entry.path();
        let Some(meta) = read_meta(&git_dir)? else {
            continue;
        };
        let Ok(pointer) = std::fs::read_to_string(git_dir.join("gitdir")) else {
            continue;
        };
        let Some(folder) = Path::new(pointer.trim_end()).parent() else {
            continue;
        };
        if folder.is_dir() {
            let mut workspace = Workspace {
                folder: folder.to_path_buf(),
                git_dir,
                meta,
            };
            crate::sync_rebase::reconcile(&mut workspace)?;
            found.push(workspace);
        }
    }
    found.sort_by_key(|workspace| workspace.meta.number);
    Ok(found)
}

pub fn targets(repo: &Repo, names: &[String]) -> Result<Vec<Workspace>> {
    if names.is_empty() {
        return current(repo)?
            .map(|workspace| vec![workspace])
            .context("not inside a cw workspace; name the workspaces to remove");
    }
    let mut workspaces = all(repo)?;
    let mut chosen = Vec::new();
    for name in names {
        let slug = slugify(name);
        let position = workspaces
            .iter()
            .position(|workspace| workspace.meta.slug == slug)
            .with_context(|| format!("no workspace named {name}"))?;
        chosen.push(workspaces.swap_remove(position));
    }
    Ok(chosen)
}

pub fn hub_name(repo: &Repo) -> Result<String> {
    Ok(repo
        .hub
        .file_name()
        .context("the main checkout has no folder name")?
        .to_string_lossy()
        .into_owned())
}

struct Layout {
    parent: PathBuf,
    prefix: String,
}

impl Layout {
    fn new(repo: &Repo, config: &Config) -> Result<Self> {
        let name = hub_name(repo)?;
        if let Some(root) = &config.workspace.root {
            let directory = repo.hub.join(root).join(name);
            std::fs::create_dir_all(&directory)
                .with_context(|| format!("creating {}", directory.display()))?;
            return Ok(Self {
                parent: directory.canonicalize()?,
                prefix: String::new(),
            });
        }
        let parent = repo
            .hub
            .parent()
            .context("the main checkout has no parent folder")?;
        Ok(Self {
            parent: parent.to_path_buf(),
            prefix: format!("{name}-"),
        })
    }

    fn folder(&self, slug: &str) -> PathBuf {
        self.parent.join(format!("{}{slug}", self.prefix))
    }
}

struct Identity {
    name: String,
    slug: String,
    session: Option<String>,
}

impl Identity {
    fn saved(entry: index::Entry) -> (Self, Option<String>) {
        let identity = Self {
            slug: entry.slug(),
            name: entry.name,
            session: entry.session,
        };
        (identity, entry.base)
    }
}

const MAX_SUFFIX: u32 = 99;

pub fn new(repo: &Repo, name: &str, session: Option<&str>, base: Option<String>) -> Result<Made> {
    let config = Config::load_hub(repo)?;
    let slug = slugify(name);
    if slug.is_empty() {
        bail!("{name:?} has no letters or digits to name a workspace with");
    }
    let lock = File::create(repo.common_dir.join("cw.lock"))?;
    lock.lock().context("locking the repository for cw new")?;
    let mut live = all(repo)?;
    let owned = live.iter().position(|workspace| match session {
        Some(id) => workspace.meta.session.as_deref() == Some(id),
        None => workspace.meta.slug == slug,
    });
    if let Some(base) = &base {
        if let Some(position) = owned {
            let workspace = &live[position];
            if workspace.meta.base != *base {
                bail!(
                    "{} already uses origin/{} as its base; cannot reuse it with --base {base}",
                    workspace.folder.display(),
                    workspace.meta.base
                );
            }
        }
        if repo.hub_git(&["check-ref-format", "--branch", base])? != *base {
            bail!("--base needs a literal branch name on origin");
        }
    }
    let recorded = index::find(&repo.hub, |entry| match session {
        Some(id) => entry.session.as_deref() == Some(id),
        None => entry.slug() == slug,
    })?;
    let (workspace, created) = if let Some(position) = owned {
        (live.swap_remove(position), false)
    } else if let Some((folder, entry)) = recorded {
        let (identity, saved) = Identity::saved(entry);
        let base = base.or(saved);
        (make(repo, &config, &folder, identity, base)?, true)
    } else {
        let layout = Layout::new(repo, &config)?;
        let (folder, identity) = match session {
            Some(id) => free_identity(repo, &layout, name, &slug, id)?,
            None => (
                layout.folder(&slug),
                Identity {
                    name: name.to_string(),
                    slug,
                    session: None,
                },
            ),
        };
        (make(repo, &config, &folder, identity, base)?, true)
    };
    finish(repo, &config, &workspace)?;
    Ok(Made::of(&workspace, created))
}

pub fn restore(folder: &Path) -> Result<Made> {
    let entry = index::lookup(folder)?
        .with_context(|| format!("cw has no record of a workspace at {}", folder.display()))?;
    let repo = Repo::discover(&entry.hub)?;
    let config = Config::load(&repo)?;
    let lock = File::create(repo.common_dir.join("cw.lock"))?;
    lock.lock()
        .context("locking the repository for cw restore")?;
    let existing = all(&repo)?
        .into_iter()
        .find(|workspace| workspace.folder == folder);
    let (workspace, created) = if let Some(workspace) = existing {
        (workspace, false)
    } else {
        let (identity, base) = Identity::saved(entry);
        (make(&repo, &config, folder, identity, base)?, true)
    };
    finish(&repo, &config, &workspace)?;
    Ok(Made::of(&workspace, created))
}

fn free_identity(
    repo: &Repo,
    layout: &Layout,
    name: &str,
    slug: &str,
    session: &str,
) -> Result<(PathBuf, Identity)> {
    let recorded = index::all()?;
    let reserved: BTreeSet<String> = recorded
        .values()
        .filter(|entry| entry.hub == repo.hub)
        .map(index::Entry::slug)
        .collect();
    for suffix in 1..=MAX_SUFFIX {
        let (name, slug) = if suffix == 1 {
            (name.to_string(), slug.to_string())
        } else {
            (format!("{name} {suffix}"), format!("{slug}-{suffix}"))
        };
        let folder = layout.folder(&slug);
        let taken = folder.exists()
            || recorded.contains_key(&folder)
            || reserved.contains(&slug)
            || has_commit(&repo.hub, &format!("refs/heads/{BRANCH_PREFIX}{slug}"))?;
        if !taken {
            let identity = Identity {
                name,
                slug,
                session: Some(session.to_string()),
            };
            return Ok((folder, identity));
        }
    }
    bail!("every workspace name from {name:?} to {name:?} {MAX_SUFFIX} is taken")
}

fn make(
    repo: &Repo,
    config: &Config,
    folder: &Path,
    identity: Identity,
    base: Option<String>,
) -> Result<Workspace> {
    let Identity {
        name,
        slug,
        session,
    } = identity;
    let base = match base {
        Some(base) => base,
        None => config.base_branch(repo)?,
    };
    let unfinished = unfinished_git_dir(repo, folder);
    if unfinished.is_none() {
        if folder.exists() {
            bail!("{} exists and is not a cw workspace", folder.display());
        }
        if let Err(error) = fetch(&repo.hub, &base) {
            eprintln!(
                "cw: working from the last fetched origin/{base}, since fetching failed: {error:#}"
            );
        }
        if !has_commit(&repo.hub, &format!("refs/remotes/origin/{base}"))? {
            bail!("origin/{base} is gone; name the branch to start from with cw new --base");
        }
        add_worktree(
            repo,
            folder,
            &format!("{BRANCH_PREFIX}{slug}"),
            &format!("origin/{base}"),
        )?;
    }
    let git_dir = match unfinished {
        Some(git_dir) => git_dir,
        None => PathBuf::from(run_in(
            folder,
            &["rev-parse", "--path-format=absolute", "--git-dir"],
        )?),
    };
    let meta = Meta {
        name,
        slug,
        session,
        number: free_number(repo, config, folder)?,
        base,
        land_error: None,
        land_hold: None,
    };
    write_meta(&git_dir, &meta)?;
    Ok(Workspace {
        folder: folder.to_path_buf(),
        git_dir,
        meta,
    })
}

// A cw new cut off between git worktree add and writing cw.json leaves a worktree to adopt.
fn unfinished_git_dir(repo: &Repo, folder: &Path) -> Option<PathBuf> {
    let pointer = std::fs::read_to_string(folder.join(".git")).ok()?;
    let git_dir = PathBuf::from(pointer.trim_end().strip_prefix("gitdir: ")?);
    let ours = git_dir.starts_with(repo.common_dir.join("worktrees"));
    (ours && !git_dir.join(META_FILE).exists()).then_some(git_dir)
}

fn finish(repo: &Repo, config: &Config, workspace: &Workspace) -> Result<()> {
    let mut checkouts = vec![repo.hub.clone()];
    checkouts.extend(
        all(repo)?
            .into_iter()
            .map(|other| other.folder)
            .filter(|other| *other != workspace.folder),
    );
    for cloned in warm::clone_paths(&checkouts, &workspace.folder, &config.warm.clone)? {
        eprintln!("cw: cloned {} from {}", cloned.path, cloned.from.display());
    }
    copy_env_files(&repo.hub, &workspace.folder, config)?;
    exclude_injected_files(repo, config)?;
    inject_env_lines(workspace, config)?;
    allow_direnv(&workspace.folder);
    let default_base = config.base_branch(repo).ok();
    index::record(
        &workspace.folder,
        index::Entry {
            hub: repo.hub.clone(),
            name: workspace.meta.name.clone(),
            slug: Some(workspace.meta.slug.clone()),
            number: workspace.meta.number,
            session: workspace.meta.session.clone(),
            base: Some(workspace.meta.base.clone())
                .filter(|base| default_base.as_ref() != Some(base)),
        },
    )
}

fn free_number(repo: &Repo, config: &Config, folder: &Path) -> Result<u32> {
    let taken: BTreeSet<u32> = all(repo)?
        .iter()
        .map(|workspace| workspace.meta.number)
        .collect();
    let max = config.max_count();
    let usable = |number: &u32| (1..=max).contains(number) && !taken.contains(number);
    index::lookup(folder)?
        .map(|entry| entry.number)
        .filter(usable)
        .or_else(|| (1..=max).find(usable))
        .with_context(|| {
            format!("all {max} workspace numbers are taken; remove a workspace or raise [workspace] max_count")
        })
}

fn add_worktree(repo: &Repo, folder: &Path, branch: &str, upstream: &str) -> Result<()> {
    let folder_arg = folder.to_string_lossy();
    let branch_ref = format!("refs/heads/{branch}");
    if has_commit(&repo.hub, &branch_ref)? && !is_ancestor(&repo.hub, &branch_ref, upstream)? {
        eprintln!(
            "cw: {branch} still holds commits that never landed; the workspace starts from them"
        );
        repo.hub_git(&["worktree", "add", "--quiet", &folder_arg, branch])?;
    } else {
        repo.hub_git(&[
            "worktree",
            "add",
            "--quiet",
            "--no-track",
            "-B",
            branch,
            &folder_arg,
            upstream,
        ])?;
    }
    Ok(())
}

pub fn env_files(hub: &Path, config: &Config) -> Vec<String> {
    if !config.env.copy.is_empty() {
        return config.env.copy.clone();
    }
    let mut files: Vec<String> = [".env", ".env.local", ".claude/settings.local.json"]
        .into_iter()
        .map(str::to_string)
        .collect();
    if let Ok(entries) = std::fs::read_dir(hub) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_dir() && !name.starts_with('.') {
                files.push(format!("{name}/.env"));
                files.push(format!("{name}/.env.local"));
            }
        }
    }
    files
}

fn copy_env_files(hub: &Path, folder: &Path, config: &Config) -> Result<()> {
    for relative in env_files(hub, config) {
        let source = hub.join(&relative);
        let destination = folder.join(&relative);
        if !source.is_file() || destination.exists() {
            continue;
        }
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&source, &destination)
            .with_context(|| format!("copying {} into the workspace", source.display()))?;
    }
    Ok(())
}

fn exclude_injected_files(repo: &Repo, config: &Config) -> Result<()> {
    let path = repo.common_dir.join("info/exclude");
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut changed = false;
    for inject in &config.env.inject {
        let pattern = format!("/{}", inject.file.trim_start_matches('/'));
        if text.lines().any(|line| line == pattern) {
            continue;
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&pattern);
        text.push('\n');
        changed = true;
    }
    if changed {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

fn inject_env_lines(workspace: &Workspace, config: &Config) -> Result<()> {
    for inject in &config.env.inject {
        let path = workspace.folder.join(&inject.file);
        let line = inject
            .line
            .replace("{n}", &workspace.meta.number.to_string())
            .replace("{name}", &workspace.meta.name)
            .replace("{slug}", &workspace.meta.slug);
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        if text.lines().any(|existing| existing == line) {
            continue;
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&line);
        text.push('\n');
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

fn allow_direnv(folder: &Path) {
    let envrc = folder.join(".envrc");
    if !envrc.is_file() {
        return;
    }
    match std::process::Command::new("direnv")
        .arg("allow")
        .arg(&envrc)
        .output()
    {
        Ok(output) if output.status.success() => {}
        Ok(output) => eprintln!(
            "cw: direnv allow failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => eprintln!("cw: direnv allow failed: {error}"),
    }
}

pub enum Verdict {
    Removable,
    Keep(String),
}

pub fn verdict(workspace: &Workspace, table: &CwdTable) -> Result<Verdict> {
    let edits = changes(&workspace.folder)?;
    if !edits.is_empty() {
        let files: Vec<&str> = edits.all().map(String::as_str).take(5).collect();
        return Ok(Verdict::Keep(format!(
            "uncommitted edits in {}",
            files.join(", ")
        )));
    }
    let Some(base) = workspace.base_commit()? else {
        return Ok(Verdict::Keep(workspace.missing_base()));
    };
    let unlanded: usize = run_in(
        &workspace.folder,
        &["rev-list", "--count", &format!("{base}..HEAD")],
    )?
    .parse()?;
    if unlanded > 0 {
        return Ok(Verdict::Keep(format!(
            "{unlanded} commit(s) not on {}",
            workspace.upstream()
        )));
    }
    let occupants = table.occupants(&workspace.folder);
    if !occupants.is_empty() {
        let who: Vec<String> = occupants
            .iter()
            .map(|occupant| format!("{} (pid {})", occupant.command, occupant.pid))
            .collect();
        return Ok(Verdict::Keep(format!("in use by {}", who.join(", "))));
    }
    Ok(Verdict::Removable)
}

pub fn remove(
    repo: &Repo,
    config: &Config,
    workspaces: &[Workspace],
    dry_run: bool,
) -> Result<Outcome> {
    let table = CwdTable::read()?;
    let mut outcome = Outcome::Done;
    for workspace in workspaces {
        let folder = workspace.folder.display();
        if let Verdict::Keep(reason) = verdict(workspace, &table)? {
            println!("kept {folder}: {reason}");
            outcome = Outcome::Kept;
            continue;
        }
        let keep = archive::ignored_to_keep(&repo.hub, workspace, config)?;
        if dry_run {
            println!("would remove {folder}");
            if !keep.is_empty() {
                println!("  and first archive {}", keep.join(", "));
            }
            continue;
        }
        if !keep.is_empty() {
            let archived = archive::store(repo, workspace, &keep)?;
            println!("archived {} into {}", keep.join(", "), archived.display());
        }
        remove_worktree(repo, workspace)?;
        println!("removed {folder}");
    }
    Ok(outcome)
}

const REMOVED_MARK: &str = ".cw-removed-";

// Deleting a cloned build folder takes seconds, and a hook that runs remove
// can be killed partway; a rename leaves no half-deleted workspace behind.
fn remove_worktree(repo: &Repo, workspace: &Workspace) -> Result<()> {
    let folder_name = workspace
        .folder
        .file_name()
        .context("the workspace has no folder name")?
        .to_string_lossy();
    let doomed = workspace.folder.with_file_name(format!(
        ".{folder_name}{REMOVED_MARK}{}",
        std::process::id()
    ));
    std::fs::rename(&workspace.folder, &doomed)
        .with_context(|| format!("moving {} aside", workspace.folder.display()))?;
    repo.hub_git(&["worktree", "prune"])?;
    repo.hub_git(&["branch", "--quiet", "-D", &workspace.branch()])?;
    delete_in_background(&doomed)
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
