use crate::slug::slugify;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};

#[derive(Clone, Deserialize, Serialize)]
pub struct Entry {
    pub hub: PathBuf,
    pub name: String,
    #[serde(default)]
    pub slug: Option<String>,
    pub number: u32,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

impl Entry {
    pub fn slug(&self) -> String {
        self.slug.clone().unwrap_or_else(|| slugify(&self.name))
    }
}

type Index = BTreeMap<PathBuf, Entry>;

pub fn state_dir() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => {
            PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".local/state")
        }
    };
    Ok(base.join("cw"))
}

fn index_path(dir: &Path) -> PathBuf {
    dir.join("workspaces.json")
}

fn read(dir: &Path) -> Result<Index> {
    let path = index_path(dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Index::new()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn record(folder: &Path, entry: Entry) -> Result<()> {
    let dir = state_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let lock = File::create(dir.join("workspaces.lock"))?;
    lock.lock().context("locking cw's workspace index")?;
    let mut index = read(&dir)?;
    index.insert(folder.to_path_buf(), entry);
    let staged = dir.join("workspaces.json.new");
    std::fs::write(&staged, serde_json::to_string_pretty(&index)?)?;
    std::fs::rename(&staged, index_path(&dir))?;
    Ok(())
}

pub fn lookup(folder: &Path) -> Result<Option<Entry>> {
    Ok(read(&state_dir()?)?.remove(folder))
}

pub fn all() -> Result<Index> {
    read(&state_dir()?)
}

pub fn find(hub: &Path, matches: impl Fn(&Entry) -> bool) -> Result<Option<(PathBuf, Entry)>> {
    Ok(all()?
        .into_iter()
        .find(|(_, entry)| entry.hub == hub && matches(entry)))
}
