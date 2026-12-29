use crate::git::{Repo, command, has_commit};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::PathBuf;

pub const FILE: &str = ".devcli.toml";
const DEFAULT_MAX_COUNT: u32 = 99;

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub workspace: WorkspaceConfig,
    pub warm: WarmConfig,
    pub env: EnvConfig,
    pub land: LandConfig,
    pub remove: RemoveConfig,
    #[serde(skip)]
    source: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct WorkspaceConfig {
    pub base_branch: Option<String>,
    pub max_count: Option<u32>,
    pub root: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct WarmConfig {
    pub clone: Vec<String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct EnvConfig {
    pub copy: Vec<String>,
    pub inject: Vec<Inject>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Inject {
    pub file: String,
    pub line: String,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct LandConfig {
    pub gate: Option<String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct RemoveConfig {
    pub rebuildable: Vec<String>,
}

impl Config {
    pub fn load(repo: &Repo) -> Result<Self> {
        Self::load_from([repo.top.join(FILE), repo.hub.join(FILE)])
    }

    pub fn load_hub(repo: &Repo) -> Result<Self> {
        Self::load_from([repo.hub.join(FILE)])
    }

    pub fn land_gate(repo: &Repo, base: &str) -> Result<Option<String>> {
        let gate = Self::at_commit(repo, base)?.land.gate;
        if gate.is_none() {
            let local = Self::load(repo)?;
            if let Some(path) = local.source
                && local.land.gate.is_some()
            {
                eprintln!(
                    "cw: not using the gate in {} because {base}:{FILE} has no gate",
                    path.display()
                );
            }
        }
        Ok(gate)
    }

    fn at_commit(repo: &Repo, base: &str) -> Result<Self> {
        let path = format!("{base}:{FILE}");
        let mode = repo.git(&["ls-tree", "--format=%(objectmode)", base, "--", FILE])?;
        match mode.as_str() {
            "" => return Ok(Self::default()),
            "100644" | "100755" => {}
            _ => bail!("{path} is not a regular file"),
        }
        let blob = command(&repo.top)
            .args(["cat-file", "blob", &path])
            .output()
            .with_context(|| format!("reading {path}"))?;
        if !blob.status.success() {
            bail!(
                "reading {path} failed: {}",
                String::from_utf8_lossy(&blob.stderr).trim()
            );
        }
        let text = std::str::from_utf8(&blob.stdout).with_context(|| format!("reading {path}"))?;
        toml::from_str(text).with_context(|| format!("parsing {path}"))
    }

    fn load_from(paths: impl IntoIterator<Item = PathBuf>) -> Result<Self> {
        let Some(path) = paths.into_iter().find(|path| path.is_file()) else {
            return Ok(Self::default());
        };
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let mut config: Self =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        config.source = Some(path);
        Ok(config)
    }

    pub fn base_branch(&self, repo: &Repo) -> Result<String> {
        if let Some(base) = &self.workspace.base_branch {
            return Ok(base.clone());
        }
        if let Ok(head) = repo.hub_git(&["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
            && let Some(base) = head.strip_prefix("origin/")
        {
            return Ok(base.to_string());
        }
        for candidate in ["main", "master"] {
            if has_commit(&repo.hub, &format!("refs/remotes/origin/{candidate}"))? {
                return Ok(candidate.to_string());
            }
        }
        bail!(
            "cw can't tell the base branch: origin has no HEAD, main or master; set [workspace] base_branch in {FILE}"
        )
    }

    pub fn max_count(&self) -> u32 {
        self.workspace.max_count.unwrap_or(DEFAULT_MAX_COUNT)
    }

    pub fn describe(&self, repo: &Repo) -> Result<String> {
        let mut text = String::new();
        match &self.source {
            Some(path) => writeln!(text, "# from {}", path.display())?,
            None => writeln!(text, "# no {FILE}; defaults")?,
        }
        writeln!(text, "# base branch: {}", self.base_branch(repo)?)?;
        writeln!(text, "# workspace numbers: 1 to {}", self.max_count())?;
        text.push_str(&toml::to_string(self)?);
        Ok(text)
    }
}
