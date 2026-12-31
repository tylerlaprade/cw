use crate::git::{checked, command, finish_feeding, parse_status, run_in};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

const STATUS: [&str; 5] = [
    "status",
    "--porcelain=v1",
    "-z",
    "--untracked-files=normal",
    "--ignore-submodules=dirty",
];
const NAMED: usize = 5;

pub struct Checkout<'a> {
    pub folder: &'a Path,
    pub git_dir: &'a Path,
}

impl Checkout<'_> {
    pub fn git(&self, args: &[&str]) -> Result<String> {
        checked(args, &self.command().args(args).output()?)
    }

    fn command(&self) -> Command {
        let mut git = command(self.folder);
        git.arg("--git-dir")
            .arg(self.git_dir)
            .arg("--work-tree")
            .arg(self.folder)
            .env("GIT_OPTIONAL_LOCKS", "0");
        git
    }

    pub fn reason_to_keep(&self) -> Result<Option<String>> {
        let listed = self.git(&["ls-files", "-s", "-v", "-z"])?;
        let mut hidden = Vec::new();
        let mut modules = Vec::new();
        for entry in listed.split('\0') {
            let Some((about, path)) = entry.split_once('\t') else {
                continue;
            };
            let mut about = about.split(' ');
            let (tag, mode) = (about.next().unwrap_or(""), about.next().unwrap_or(""));
            let overlooked = tag == "S" || tag.chars().all(char::is_lowercase);
            if overlooked && self.folder.join(path).symlink_metadata().is_ok() {
                hidden.push(path);
            }
            if mode == "160000" {
                modules.push(path);
            }
        }
        let status = parse_status(&self.status(&hidden)?);
        let edits: Vec<&str> = status.all().map(String::as_str).take(NAMED).collect();
        if !edits.is_empty() {
            return Ok(Some(format!("uncommitted edits in {}", edits.join(", "))));
        }
        for path in modules {
            let folder = self.folder.join(path);
            let Some(git_dir) = git_dir_of(&folder)? else {
                continue;
            };
            if has_unpushed(&git_dir)? {
                return Ok(Some(only_here(Path::new(path))));
            }
            let module = Checkout {
                folder: &folder,
                git_dir: &git_dir,
            };
            if let Some(reason) = module.reason_to_keep()? {
                return Ok(Some(format!("in the submodule {path}, {reason}")));
            }
        }
        Ok(unpushed_module(&self.git_dir.join("modules"))?.map(|module| only_here(&module)))
    }

    fn status(&self, hidden: &[&str]) -> Result<String> {
        if hidden.is_empty() {
            return self.git(&STATUS);
        }
        let index = self.git_dir.join("cw-index");
        std::fs::copy(self.git_dir.join("index"), &index)?;
        let paths = hidden.join("\0");
        for flag in ["--no-assume-unchanged", "--no-skip-worktree"] {
            let show = ["update-index", flag, "-z", "--stdin"];
            let mut git = self.command();
            git.args(show).env("GIT_INDEX_FILE", &index);
            finish_feeding(&mut git, &show, &paths)?;
        }
        let mut git = self.command();
        git.args(STATUS).env("GIT_INDEX_FILE", &index);
        checked(&STATUS, &git.output()?)
    }
}

fn only_here(module: &Path) -> String {
    format!(
        "commits in the submodule {} that no remote has",
        module.display()
    )
}

fn git_dir_of(module: &Path) -> Result<Option<PathBuf>> {
    let dot_git = module.join(".git");
    if dot_git.is_dir() {
        return Ok(Some(dot_git));
    }
    if !dot_git.exists() {
        return Ok(None);
    }
    let pointer = std::fs::read_to_string(&dot_git)?;
    let named = pointer
        .trim_end()
        .strip_prefix("gitdir: ")
        .with_context(|| format!("{} names no git folder", dot_git.display()))?;
    Ok(Some(module.join(named)))
}

fn has_unpushed(git_dir: &Path) -> Result<bool> {
    let module = git_dir.to_string_lossy();
    let ask = [
        "--git-dir",
        &module,
        "--work-tree",
        &module,
        "rev-list",
        "--max-count=1",
        "--all",
        "--reflog",
        "--not",
        "--remotes",
    ];
    Ok(!run_in(git_dir, &ask)?.is_empty())
}

fn unpushed_module(folder: &Path) -> Result<Option<PathBuf>> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Ok(None);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let inner = if path.join("HEAD").is_file() {
            if has_unpushed(&path)? {
                return Ok(Some(PathBuf::from(entry.file_name())));
            }
            path.join("modules")
        } else {
            path
        };
        if let Some(found) = unpushed_module(&inner)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}
