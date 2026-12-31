use anyhow::{Context, Result, bail};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub struct Repo {
    pub hub: PathBuf,
    pub common_dir: PathBuf,
    pub top: PathBuf,
    pub git_dir: PathBuf,
}

#[derive(Debug)]
pub struct NotAGitCheckout(PathBuf);

impl std::fmt::Display for NotAGitCheckout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is not inside a git checkout", self.0.display())
    }
}

impl Repo {
    pub fn discover(start: &Path) -> Result<Self> {
        let out = run_in(
            start,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-dir",
                "--git-common-dir",
            ],
        )
        .context(NotAGitCheckout(start.to_path_buf()))?;
        let mut lines = out.lines();
        let (Some(top), Some(git_dir), Some(common_dir)) =
            (lines.next(), lines.next(), lines.next())
        else {
            bail!("git rev-parse printed less than it was asked for: {out}");
        };
        let common_dir = PathBuf::from(common_dir);
        let hub = match common_dir.file_name() {
            Some(name) if name == ".git" => common_dir.parent().map(Path::to_path_buf),
            _ => None,
        }
        .context("cw needs a repository whose git folder is .git inside its main checkout")?;
        Ok(Self {
            hub,
            common_dir,
            top: PathBuf::from(top),
            git_dir: PathBuf::from(git_dir),
        })
    }

    pub fn git(&self, args: &[&str]) -> Result<String> {
        run_in(&self.top, args)
    }

    pub fn hub_git(&self, args: &[&str]) -> Result<String> {
        run_in(&self.hub, args)
    }
}

pub fn command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(dir).env("GIT_TERMINAL_PROMPT", "0");
    command
}

pub fn run_in(dir: &Path, args: &[&str]) -> Result<String> {
    let output = command(dir).args(args).output().context("starting git")?;
    checked(args, &output)
}

pub fn log(dir: &Path, args: &[&str]) -> Result<String> {
    run_in(dir, &[&["log", "--no-show-signature"], args].concat())
}

pub fn feed(dir: &Path, args: &[&str], input: &str) -> Result<String> {
    finish_feeding(command(dir).args(args), args, input)
}

pub fn finish_feeding(command: &mut Command, args: &[&str], input: &str) -> Result<String> {
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("starting git")?;
    child
        .stdin
        .take()
        .context("git has no input")?
        .write_all(input.as_bytes())
        .with_context(|| format!("feeding git {}", args.join(" ")))?;
    checked(args, &child.wait_with_output().context("running git")?)
}

pub fn checked(args: &[&str], output: &Output) -> Result<String> {
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string())
    } else {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
}

pub fn patch_key(dir: &Path, commit: &str) -> Result<String> {
    let diff = command(dir)
        .args(["diff-tree", "-p", "--root", "--no-ext-diff", commit])
        .output()
        .context("starting git")?;
    let diff = checked(&["diff-tree", "-p", commit], &diff)?;
    let printed = feed(dir, &["patch-id", "--stable"], &diff)?;
    if let Some(id) = printed.split_whitespace().next() {
        return Ok(id.to_string());
    }
    let author = log(dir, &["-1", "--format=%ae %at", commit])?;
    Ok(format!("empty {author}"))
}

pub fn is_ancestor(dir: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let args = ["merge-base", "--is-ancestor", ancestor, descendant];
    let output = command(dir).args(args).output().context("starting git")?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => checked(&args, &output).map(|_| false),
    }
}

pub fn has_commit(dir: &Path, name: &str) -> Result<bool> {
    Ok(resolve_commit(dir, name)?.is_some())
}

pub fn resolve_commit(dir: &Path, name: &str) -> Result<Option<String>> {
    let revision = format!("{name}^{{commit}}");
    let args = ["rev-parse", "--verify", "--quiet", &revision];
    let output = command(dir).args(args).output().context("starting git")?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    checked(&args, &output).map(Some)
}

pub fn fetch(dir: &Path, base: &str) -> Result<()> {
    run_in(
        dir,
        &[
            "fetch",
            "--quiet",
            "origin",
            &format!("+refs/heads/{base}:refs/remotes/origin/{base}"),
        ],
    )
    .map(|_| ())
}

pub fn operation_in_progress(git_dir: &Path) -> Option<&'static str> {
    if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
        Some("rebase")
    } else if git_dir.join("MERGE_HEAD").exists() {
        Some("merge")
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        Some("cherry-pick")
    } else {
        None
    }
}

pub fn unresolved(dir: &Path) -> Result<Vec<String>> {
    Ok(run_in(dir, &["diff", "--name-only", "--diff-filter=U"])?
        .lines()
        .map(str::to_string)
        .collect())
}

#[derive(Default)]
pub struct Changes {
    pub tracked: Vec<String>,
    pub untracked: Vec<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.tracked.is_empty() && self.untracked.is_empty()
    }

    pub fn all(&self) -> impl Iterator<Item = &String> {
        self.tracked.iter().chain(&self.untracked)
    }
}

pub fn changes(dir: &Path) -> Result<Changes> {
    let output = command(dir)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=normal"])
        .output()
        .context("starting git")?;
    checked(&["status"], &output)?;
    Ok(parse_status(&String::from_utf8_lossy(&output.stdout)))
}

pub fn parse_status(porcelain: &str) -> Changes {
    let mut changes = Changes::default();
    let mut entries = porcelain.split('\0').filter(|entry| !entry.is_empty());
    while let Some(entry) = entries.next() {
        let (code, path) = entry.split_at(entry.len().min(3));
        let path = path.to_string();
        match code.trim_end() {
            "??" => changes.untracked.push(path),
            renamed if renamed.starts_with('R') || renamed.starts_with('C') => {
                changes.tracked.push(path);
                entries.next();
            }
            _ => changes.tracked.push(path),
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::parse_status;

    #[test]
    fn status_separates_untracked_and_skips_rename_sources() {
        let changes = parse_status(" M a.rs\0?? new.txt\0R  moved.rs\0old.rs\0MM both.rs\0");
        assert_eq!(changes.tracked, ["a.rs", "moved.rs", "both.rs"]);
        assert_eq!(changes.untracked, ["new.txt"]);
    }
}
