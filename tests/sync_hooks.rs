use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const LOG_HOOK: &str = "#!/bin/sh\nname=$1\nshift\nprintf '%s %s [%s]\\n' \"$name\" \"$*\" \"$(tr '\\n' ';')\" >> \"$(dirname \"$0\")/hooks.log\"\n";

struct Fixture {
    root: TempDir,
    hub: PathBuf,
    elsewhere: PathBuf,
    gitconfig: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let gitconfig = base.join("gitconfig");
        std::fs::write(
            &gitconfig,
            "[user]\n\tname = Test\n\temail = test@example.com\n[commit]\n\tgpgsign = false\n[init]\n\tdefaultBranch = master\n[advice]\n\tskippedCherryPicks = false\n",
        )
        .unwrap();
        let fixture = Self {
            hub: base.join("Hub"),
            elsewhere: base.join("elsewhere"),
            gitconfig,
            root,
        };
        let origin = base.join("origin.git").to_string_lossy().to_string();
        fixture.git(&base, &["init", "--quiet", "--bare", &origin]);
        fixture.git(&base, &["clone", "--quiet", &origin, "Hub"]);
        fixture.commit(&fixture.hub, "shared.txt", "start\n", "start");
        fixture.git(&fixture.hub, &["push", "--quiet", "origin", "master"]);
        fixture.git(&fixture.hub, &["remote", "set-head", "origin", "master"]);
        fixture.git(&base, &["clone", "--quiet", &origin, "elsewhere"]);
        let logger = base.join("log-hook");
        std::fs::write(&logger, LOG_HOOK).unwrap();
        set_executable(&logger);
        for hook in ["post-checkout", "post-merge"] {
            fixture.git(
                &fixture.hub,
                &[
                    "config",
                    &format!("hook.log-{hook}.command"),
                    &format!("{} {hook}", logger.display()),
                ],
            );
            fixture.git(
                &fixture.hub,
                &["config", &format!("hook.log-{hook}.event"), hook],
            );
        }
        let post_rewrite = fixture.hub.join(".git/hooks/post-rewrite");
        std::fs::write(
            &post_rewrite,
            format!(
                "#!/bin/sh\nexec '{}' post-rewrite \"$@\"\n",
                logger.display()
            ),
        )
        .unwrap();
        set_executable(&post_rewrite);
        fixture
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", &self.gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn commit(&self, dir: &Path, file: &str, content: &str, message: &str) -> String {
        std::fs::write(dir.join(file), content).unwrap();
        self.git(dir, &["add", file]);
        self.git(dir, &["commit", "--quiet", "-m", message]);
        self.git(dir, &["rev-parse", "HEAD"])
    }

    fn push_from_elsewhere(&self, file: &str, content: &str, message: &str) -> String {
        self.git(
            &self.elsewhere,
            &["pull", "--quiet", "--rebase", "origin", "master"],
        );
        let commit = self.commit(&self.elsewhere, file, content, message);
        self.git(
            &self.elsewhere,
            &["push", "--quiet", "origin", "HEAD:master"],
        );
        commit
    }

    fn sync_logging_hooks(&self) -> Vec<String> {
        let home = self.root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_cw"))
            .arg("sync")
            .current_dir(&self.hub)
            .env("GIT_CONFIG_GLOBAL", &self.gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "cw sync failed with {:?}\nstdout: {}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::read_to_string(self.root.path().canonicalize().unwrap().join("hooks.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

fn set_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_sync_that_replays_commits_runs_the_hooks_a_rebase_runs() {
    let fixture = Fixture::new();
    let old = fixture.commit(&fixture.hub, "local.txt", "local\n", "unpushed");
    let onto = fixture.push_from_elsewhere("other.txt", "theirs\n", "landed elsewhere");

    let ran = fixture.sync_logging_hooks();

    let new = fixture.git(&fixture.hub, &["rev-parse", "HEAD"]);
    assert_ne!(new, old);
    assert_eq!(
        ran,
        [
            format!("post-checkout {old} {onto} 1 []"),
            format!("post-rewrite rebase [{old} {new};]"),
        ]
    );
    let left_behind: Vec<String> = std::fs::read_dir(fixture.hub.join(".git"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("cw-rewritten-list"))
        .collect();
    assert_eq!(left_behind, Vec::<String>::new());
}

#[test]
fn a_sync_onto_an_origin_with_every_commit_runs_only_post_checkout() {
    let fixture = Fixture::new();
    let old = fixture.commit(&fixture.hub, "local.txt", "local\n", "unpushed");
    fixture.push_from_elsewhere("local.txt", "local\n", "the same change, picked");
    let onto = fixture.push_from_elsewhere("other.txt", "theirs\n", "landed elsewhere");

    let ran = fixture.sync_logging_hooks();

    assert_eq!(fixture.git(&fixture.hub, &["rev-parse", "HEAD"]), onto);
    assert_eq!(ran, [format!("post-checkout {old} {onto} 1 []")]);
}

#[test]
fn a_fast_forward_sync_runs_post_merge() {
    let fixture = Fixture::new();
    let onto = fixture.push_from_elsewhere("other.txt", "theirs\n", "landed elsewhere");

    let ran = fixture.sync_logging_hooks();

    assert_eq!(fixture.git(&fixture.hub, &["rev-parse", "HEAD"]), onto);
    assert_eq!(ran, ["post-merge 0 []"]);
}

#[test]
fn a_sync_with_index_entries_that_carry_no_stat_data_is_not_refused() {
    let fixture = Fixture::new();
    fixture.commit(&fixture.hub, "local.txt", "local\n", "unpushed");
    let onto = fixture.push_from_elsewhere("shared.txt", "theirs\n", "landed elsewhere");
    let entries = fixture.git(&fixture.hub, &["ls-files", "--stage"]);
    let mut update = Command::new("git")
        .args(["update-index", "--index-info"])
        .current_dir(&fixture.hub)
        .env("GIT_CONFIG_GLOBAL", &fixture.gitconfig)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut update.stdin.take().unwrap(), entries.as_bytes()).unwrap();
    assert!(update.wait().unwrap().success());

    fixture.sync_logging_hooks();

    assert_eq!(fixture.git(&fixture.hub, &["rev-parse", "HEAD~1"]), onto);
}
