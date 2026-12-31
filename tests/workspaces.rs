use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Fixture {
    _root: TempDir,
    origin: PathBuf,
    hub: PathBuf,
    home: PathBuf,
    gitconfig: PathBuf,
}

impl Fixture {
    fn new(config: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let gitconfig = base.join("gitconfig");
        std::fs::write(
            &gitconfig,
            "[user]\n\tname = Test\n\temail = test@example.com\n[commit]\n\tgpgsign = false\n[init]\n\tdefaultBranch = master\n[advice]\n\tdetachedHead = false\n",
        )
        .unwrap();
        let origin = base.join("origin.git");
        let code = base.join("code");
        std::fs::create_dir_all(&code).unwrap();
        let fixture = Self {
            _root: root,
            origin: origin.clone(),
            hub: code.join("Hub"),
            home,
            gitconfig,
        };
        fixture.git(&base, &["init", "--quiet", "--bare", "origin.git"]);
        fixture.git(
            &code,
            &["clone", "--quiet", &origin.to_string_lossy(), "Hub"],
        );
        std::fs::write(
            fixture.hub.join(".gitignore"),
            "target/\n.envrc.local\n.env.local\n*.log\ncache/\n",
        )
        .unwrap();
        std::fs::write(fixture.hub.join("shared.txt"), "one\ntwo\nthree\n").unwrap();
        if !config.is_empty() {
            std::fs::write(fixture.hub.join(".devcli.toml"), config).unwrap();
        }
        fixture.git(&fixture.hub, &["add", "."]);
        fixture.git(&fixture.hub, &["commit", "--quiet", "-m", "start"]);
        fixture.git(&fixture.hub, &["push", "--quiet", "origin", "master"]);
        fixture.git(&fixture.hub, &["remote", "set-head", "origin", "master"]);
        fixture
    }

    fn env(&self, command: &mut Command) {
        command
            .env("GIT_CONFIG_GLOBAL", &self.gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &self.home)
            .env("XDG_STATE_HOME", self.home.join("state"))
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let mut command = Command::new("git");
        command.args(args).current_dir(dir);
        self.env(&mut command);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn cw(&self, dir: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cw"));
        command.args(args).current_dir(dir);
        self.env(&mut command);
        command.output().unwrap()
    }

    fn cw_with_git(&self, dir: &Path, args: &[&str], during: &str, script: &str) -> Output {
        let bin = self.home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = std::env::var("PATH").unwrap();
        let shim = bin.join("git");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nPATH='{path}'\nonce='{}'\ncase \"$*\" in\n*'{during}'*) if [ ! -e \"$once\" ]; then touch \"$once\"\n{script}\nfi;;\nesac\nexec git \"$@\"\n",
                self.home.join("shim-ran").display()
            ),
        )
        .unwrap();
        set_executable(&shim, true);
        let mut command = Command::new(env!("CARGO_BIN_EXE_cw"));
        command.args(args).current_dir(dir);
        self.env(&mut command);
        command.env("PATH", format!("{}:{path}", bin.display()));
        let output = command.output().unwrap();
        assert!(
            self.home.join("shim-ran").exists(),
            "git {during} never ran"
        );
        output
    }

    fn saved(&self, slug: &str) -> Vec<String> {
        let refs = format!("refs/cw/removed/{slug}");
        self.git(&self.hub, &["for-each-ref", "--format=%(subject)", &refs])
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn new_workspace(&self, name: &str) -> PathBuf {
        let output = self.cw(&self.hub, &["new", name]);
        assert_success(&output);
        PathBuf::from(stdout(&output).trim())
    }

    fn origin_subjects(&self) -> Vec<String> {
        self.git(&self.origin, &["log", "--format=%s", "master"])
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn push_from_elsewhere(&self, file: &str, content: &str, message: &str) {
        let elsewhere = self
            .home
            .join(format!("elsewhere-{}", file.replace('/', "-")));
        if !elsewhere.exists() {
            self.git(
                &self.home,
                &[
                    "clone",
                    "--quiet",
                    &self.origin.to_string_lossy(),
                    &elsewhere.to_string_lossy(),
                ],
            );
        }
        self.git(
            &elsewhere,
            &["pull", "--quiet", "--rebase", "origin", "master"],
        );
        std::fs::write(elsewhere.join(file), content).unwrap();
        self.git(&elsewhere, &["add", file]);
        self.git(&elsewhere, &["commit", "--quiet", "-m", message]);
        self.git(&elsewhere, &["push", "--quiet", "origin", "HEAD:master"]);
    }

    fn check_landing_view(&self) {
        let full = self.cw(&self.home, &["list", "--all", "--json"]);
        assert_success(&full);
        let mut expected: Vec<Value> = serde_json::from_slice(&full.stdout).unwrap();
        for row in &mut expected {
            for field in ["dirty", "untracked", "behind"] {
                assert!(row.as_object_mut().unwrap().remove(field).is_some());
            }
        }
        let landing = self.cw(&self.home, &["list", "--all", "--json", "--landing"]);
        assert_success(&landing);
        let actual: Vec<Value> = serde_json::from_slice(&landing.stdout).unwrap();
        assert_eq!(actual, expected);
    }

    fn status(&self, dir: &Path) -> Value {
        let output = self.cw(dir, &["status", "--json"]);
        assert_success(&output);
        serde_json::from_str(&stdout(&output)).unwrap()
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "cw failed with {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        stdout(output),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_code(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        stdout(output),
        String::from_utf8_lossy(&output.stderr)
    );
}

const PORTS: &str = "[warm]\nclone = [\"target\"]\n[[env.inject]]\nfile = \".envrc.local\"\nline = \"export WS_OFFSET={n}\"\n";

#[test]
fn new_makes_a_warm_numbered_worktree_and_reuses_it() {
    let fixture = Fixture::new(PORTS);
    std::fs::create_dir_all(fixture.hub.join("target/debug")).unwrap();
    std::fs::write(fixture.hub.join("target/debug/app"), "built").unwrap();
    std::fs::write(fixture.hub.join(".env.local"), "SECRET=1\n").unwrap();

    let lobby = fixture.new_workspace("Lobby design");
    assert_eq!(lobby, fixture.hub.with_file_name("Hub-lobby-design"));
    assert_eq!(
        fixture.git(&lobby, &["branch", "--show-current"]),
        "cw/lobby-design"
    );
    assert_eq!(
        std::fs::read_to_string(lobby.join("target/debug/app")).unwrap(),
        "built"
    );
    assert_eq!(
        std::fs::read_to_string(lobby.join(".env.local")).unwrap(),
        "SECRET=1\n"
    );
    assert_eq!(
        std::fs::read_to_string(lobby.join(".envrc.local")).unwrap(),
        "export WS_OFFSET=1\n"
    );

    let other: Value = serde_json::from_str(&stdout(
        &fixture.cw(&fixture.hub, &["new", "Other", "--json"]),
    ))
    .unwrap();
    assert_eq!(other["number"], 2);
    assert_eq!(other["created"], true);

    let again: Value = serde_json::from_str(&stdout(
        &fixture.cw(&lobby, &["new", "Lobby design", "--json"]),
    ))
    .unwrap();
    assert_eq!(again["created"], false);
    assert_eq!(again["number"], 1);
}

#[test]
fn new_stores_the_requested_base_and_refuses_to_change_it_on_reuse() {
    let fixture = Fixture::new("[workspace]\nbase_branch = \"master\"\n");
    commit_file(&fixture, &fixture.hub, "release.txt", "v1", "release");
    fixture.git(&fixture.hub, &["push", "origin", "HEAD:release/v1"]);
    let args = ["new", "patch", "--session", "s", "--base", "release/v1"];
    let made = fixture.cw(&fixture.hub, &args);
    assert_success(&made);
    let workspace = PathBuf::from(stdout(&made).trim());
    assert!(workspace.join("release.txt").exists());
    assert_eq!(fixture.status(&workspace)["base"], "release/v1");
    assert_success(&fixture.cw(&fixture.hub, &args));
    assert_eq!(fixture.new_workspace("patch"), workspace);

    let refused = fixture.cw(
        &fixture.hub,
        &["new", "another", "--session", "s", "--base", "master"],
    );
    assert_code(&refused, 2);
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(message.contains("release/v1") && message.contains("master"));
    commit_file(&fixture, &workspace, "patch.txt", "fixed", "patch");
    assert_success(&fixture.cw(&workspace, &["land"]));
    assert_eq!(fixture.origin_subjects(), ["start"]);
    assert_eq!(
        fixture.git(&fixture.origin, &["log", "-1", "--format=%s", "release/v1"]),
        "patch"
    );
}

fn patch_of_a_release(fixture: &Fixture) -> PathBuf {
    commit_file(fixture, &fixture.hub, "release.txt", "v1", "release");
    fixture.git(&fixture.hub, &["push", "origin", "HEAD:release/v1"]);
    let made = fixture.cw(&fixture.hub, &["new", "patch", "--base", "release/v1"]);
    assert_success(&made);
    let workspace = PathBuf::from(stdout(&made).trim());
    assert_success(&fixture.cw(&workspace, &["remove"]));
    assert!(!workspace.exists());
    workspace
}

#[test]
fn a_removed_workspace_comes_back_on_the_base_it_was_given() {
    let fixture = Fixture::new("");
    let workspace = patch_of_a_release(&fixture);
    for again in [
        vec!["new", "patch"],
        vec!["restore", workspace.to_str().unwrap()],
    ] {
        assert_success(&fixture.cw(&fixture.hub, &again));
        assert!(workspace.join("release.txt").exists(), "{again:?}");
        assert_eq!(fixture.status(&workspace)["base"], "release/v1");
        assert_success(&fixture.cw(&workspace, &["remove"]));
    }
    assert_success(&fixture.cw(&fixture.hub, &["new", "patch", "--base", "master"]));
    assert_eq!(fixture.status(&workspace)["base"], "master");
    assert!(!workspace.join("release.txt").exists());
}

#[test]
fn a_removed_workspace_never_moves_to_the_default_base_when_its_own_is_gone() {
    let fixture = Fixture::new("");
    let workspace = patch_of_a_release(&fixture);
    fixture.git(&fixture.hub, &["push", "origin", "--delete", "release/v1"]);
    let refused = fixture.cw(&fixture.hub, &["new", "patch"]);
    assert_code(&refused, 2);
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(message.contains("origin/release/v1 is gone"), "{message}");
    assert!(!workspace.exists());
}

#[test]
fn a_workspace_on_the_default_base_follows_a_new_default() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("follows");
    assert_success(&fixture.cw(&workspace, &["remove"]));
    fixture.git(&fixture.hub, &["push", "origin", "HEAD:trunk"]);
    fixture.git(&fixture.hub, &["remote", "set-head", "origin", "trunk"]);
    assert_eq!(fixture.new_workspace("follows"), workspace);
    assert_eq!(fixture.status(&workspace)["base"], "trunk");
}

#[test]
fn landing_rebases_onto_origin_and_keeps_history_linear() {
    let fixture = Fixture::new("");
    let first = fixture.new_workspace("first");
    let second = fixture.new_workspace("second");
    std::fs::write(first.join("a.txt"), "a\n").unwrap();
    std::fs::write(second.join("b.txt"), "b\n").unwrap();

    assert_success(&fixture.cw(&first, &["land", "-m", "add a", "a.txt"]));
    assert_success(&fixture.cw(&second, &["land", "-m", "add b", "b.txt"]));

    assert_eq!(fixture.origin_subjects(), ["add b", "add a", "start"]);
    assert_eq!(
        fixture.git(
            &fixture.origin,
            &["rev-list", "--merges", "--count", "master"]
        ),
        "0"
    );
    let status = fixture.status(&second);
    assert_eq!(status["unlanded"].as_array().unwrap().len(), 0);
    assert!(status["land_error"].is_null());
}

#[test]
fn landing_refuses_edits_left_out_of_the_commit() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("partial");
    std::fs::write(workspace.join("a.txt"), "a\n").unwrap();
    std::fs::write(workspace.join("scratch.txt"), "notes\n").unwrap();

    let output = fixture.cw(&workspace, &["land", "-m", "add a", "a.txt"]);
    assert_code(&output, 1);
    assert!(stdout(&output).contains("scratch.txt"));
    assert_eq!(
        fixture.git(&workspace, &["rev-list", "--count", "origin/master..HEAD"]),
        "0"
    );
    assert_eq!(fixture.origin_subjects(), ["start"]);
}

const REJECT: &str = "[land]\ngate = 'exit 7'\n";
const SCRIPT_GATE: &str = "[land]\ngate = 'sh ../gate.sh'\n";

#[test]
fn a_stale_workspace_and_hub_pick_up_the_new_base_gate() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("stale");
    fixture.push_from_elsewhere(".devcli.toml", REJECT, "require gate");
    commit_file(&fixture, &workspace, "a.txt", "a", "add a");

    let output = fixture.cw(&workspace, &["land"]);
    assert_code(&output, 1);
    assert!(stdout(&output).contains("gate: exit 7"));
    assert_eq!(fixture.origin_subjects(), ["require gate", "start"]);
}

#[test]
fn a_candidate_cannot_replace_the_base_gate_with_true() {
    let fixture = Fixture::new(REJECT);
    let workspace = fixture.new_workspace("change");
    commit_file(
        &fixture,
        &workspace,
        ".devcli.toml",
        "[land]\ngate = 'true'\n",
        "change gate",
    );

    let output = fixture.cw(&workspace, &["land"]);
    assert_code(&output, 1);
    assert!(stdout(&output).contains("gate: exit 7"));
    assert_eq!(fixture.origin_subjects(), ["start"]);
}

#[test]
fn a_gate_read_with_git_show_survives_an_emptied_workspace_script() {
    let fixture = Fixture::new(
        r#"[land]
gate = 'script=$(git show "$CW_LAND_BASE:gate.sh") && sh -c "$script"'
"#,
    );
    fixture.push_from_elsewhere("gate.sh", "echo rejected; exit 7\n", "add script");
    let workspace = fixture.new_workspace("empty");
    commit_file(&fixture, &workspace, "gate.sh", "", "empty script");

    let output = fixture.cw(&workspace, &["land"]);
    assert_code(&output, 1);
    assert!(stdout(&output).lines().any(|line| line == "rejected"));
    assert_eq!(fixture.origin_subjects(), ["add script", "start"]);
}

#[test]
fn a_workspace_only_gate_warns_and_does_not_run() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("first");
    commit_file(&fixture, &workspace, ".devcli.toml", REJECT, "require gate");

    let output = fixture.cw(&workspace, &["land"]);
    assert_success(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("not using"));
    assert_eq!(fixture.origin_subjects(), ["require gate", "start"]);
}

#[test]
fn a_new_base_gets_its_own_gate_after_rebase() {
    let fixture = Fixture::new(SCRIPT_GATE);
    let workspace = fixture.new_workspace("race");
    commit_file(
        &fixture,
        &fixture.hub,
        ".devcli.toml",
        REJECT,
        "replace gate",
    );
    std::fs::write(
        workspace.with_file_name("gate.sh"),
        "git -C ../Hub push -q origin master\n",
    )
    .unwrap();
    commit_file(&fixture, &workspace, "a.txt", "a", "add a");

    let output = fixture.cw(&workspace, &["land"]);
    assert_code(&output, 1);
    assert!(stdout(&output).contains("gate: exit 7"));
    assert_eq!(fixture.origin_subjects(), ["replace gate", "start"]);
}

#[test]
fn malformed_base_config_stops_the_land() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("invalid");
    fixture.push_from_elsewhere(".devcli.toml", "[land", "bad config");
    commit_file(&fixture, &workspace, "a.txt", "a", "add a");

    let output = fixture.cw(&workspace, &["land"]);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    let base = fixture.git(&fixture.origin, &["rev-parse", "master"]);
    assert!(error.contains(&format!("{base}:.devcli.toml")), "{error}");
    assert_eq!(fixture.origin_subjects(), ["bad config", "start"]);
}

#[test]
fn a_failed_gate_keeps_the_commit_and_records_why() {
    let fixture = Fixture::new(REJECT);
    let workspace = fixture.new_workspace("gated");
    std::fs::write(workspace.join("a.txt"), "a\n").unwrap();

    assert_code(
        &fixture.cw(&workspace, &["land", "-m", "add a", "a.txt"]),
        1,
    );
    assert_eq!(fixture.origin_subjects(), ["start"]);
    let status = fixture.status(&workspace);
    assert_eq!(status["unlanded"][0]["subject"], "add a");
    assert_eq!(status["land_error"]["step"], "gate");
    fixture.check_landing_view();
}

#[test]
fn a_stale_gate_retries_on_each_new_base_without_claiming_a_pass() {
    let fixture = Fixture::new(SCRIPT_GATE);
    let workspace = fixture.new_workspace("stale");
    std::fs::write(
        workspace.with_file_name("gate.sh"),
        r#"set -e
test -z "${CW_LAND_PASSED+x}"
test "$(git rev-parse HEAD^)" = "$CW_LAND_BASE"
case "$(git log -1 --format=%s "$CW_LAND_BASE")" in
    start) next=first ;;
    first) next=second ;;
    second) git rev-parse HEAD > ../passed; exit 0 ;;
    *) exit 1 ;;
esac
cd ../Hub
git commit -qm "$next" --allow-empty
git push -q origin HEAD:master
exit 75
"#,
    )
    .unwrap();
    commit_file(&fixture, &workspace, "a.txt", "a", "add a");
    assert_success(&fixture.cw(&workspace, &["land"]));
    assert_eq!(
        fixture.origin_subjects(),
        ["add a", "second", "first", "start"]
    );
    assert_eq!(
        fixture.git(&fixture.origin, &["rev-parse", "master"]),
        std::fs::read_to_string(workspace.with_file_name("passed"))
            .unwrap()
            .trim()
    );
    assert!(fixture.status(&workspace)["land_error"].is_null());
}

#[test]
fn a_stale_gate_fails_if_origin_stayed_put_or_went_backwards() {
    for rewind in [false, true] {
        let fixture = Fixture::new(SCRIPT_GATE);
        fixture.push_from_elsewhere("b.txt", "b", "add b");
        let workspace = fixture.new_workspace("stale");
        let change = if rewind {
            "git --git-dir=../../origin.git update-ref refs/heads/master HEAD^"
        } else {
            ""
        };
        std::fs::write(
            workspace.with_file_name("gate.sh"),
            format!("set -e\ntest ! -e ../ran || exit 0\ntouch ../ran\n{change}\nexit 75\n"),
        )
        .unwrap();
        commit_file(&fixture, &workspace, "a.txt", "a", "add a");
        let output = fixture.cw(&workspace, &["land"]);
        assert_code(&output, 1);
        assert!(stdout(&output).contains("did not advance"));
        assert_eq!(fixture.status(&workspace)["land_error"]["step"], "gate");
        assert_eq!(
            fixture.origin_subjects()[0],
            if rewind { "start" } else { "add b" }
        );
    }
}

#[test]
fn a_gate_that_moves_head_cannot_land_the_new_commit() {
    let fixture = Fixture::new("[land]\ngate = \"git commit -qm unchecked --allow-empty\"\n");
    let workspace = fixture.new_workspace("moving");
    commit_file(&fixture, &workspace, "a.txt", "a", "add a");
    let output = fixture.cw(&workspace, &["land"]);
    assert_code(&output, 1);
    assert!(stdout(&output).contains("HEAD moved"));
    assert_eq!(fixture.origin_subjects(), ["start"]);
    assert_eq!(fixture.status(&workspace)["land_error"]["step"], "gate");
}

#[test]
fn the_gate_sees_the_base_it_lands_on() {
    let fixture =
        Fixture::new("[land]\ngate = \"git diff --name-only $CW_LAND_BASE HEAD > ../gate-saw\"\n");
    let workspace = fixture.new_workspace("seen");
    std::fs::write(workspace.join("a.txt"), "a\n").unwrap();
    assert_success(&fixture.cw(&workspace, &["land", "-m", "add a", "a.txt"]));
    let saw = std::fs::read_to_string(workspace.with_file_name("gate-saw")).unwrap();
    assert_eq!(saw, "a.txt\n");
}

#[test]
fn a_conflicting_land_stops_and_continues_after_resolution() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("clash");
    fixture.push_from_elsewhere("shared.txt", "one\nTWO from origin\nthree\n", "origin edit");
    std::fs::write(
        workspace.join("shared.txt"),
        "one\nTWO from workspace\nthree\n",
    )
    .unwrap();

    let stopped = fixture.cw(&workspace, &["land", "-m", "workspace edit", "shared.txt"]);
    assert_code(&stopped, 1);
    assert!(stdout(&stopped).contains("conflicts in shared.txt"));
    assert_eq!(fixture.status(&workspace)["land_error"]["step"], "rebase");

    std::fs::write(workspace.join("shared.txt"), "one\nTWO from both\nthree\n").unwrap();
    fixture.git(&workspace, &["add", "shared.txt"]);
    assert_success(&fixture.cw(&workspace, &["land"]));
    assert_eq!(
        fixture.origin_subjects(),
        ["workspace edit", "origin edit", "start"]
    );
    assert!(fixture.status(&workspace)["land_error"].is_null());
}

#[test]
fn repeating_a_land_that_stopped_after_its_commit_lands_that_commit() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("again");
    fixture.push_from_elsewhere("shared.txt", "one\nTWO from origin\nthree\n", "origin edit");
    std::fs::write(
        workspace.join("shared.txt"),
        "one\nTWO from workspace\nthree\n",
    )
    .unwrap();
    let land = ["land", "-m", "workspace edit", "shared.txt"];
    assert_code(&fixture.cw(&workspace, &land), 1);
    std::fs::write(workspace.join("shared.txt"), "one\nTWO from both\nthree\n").unwrap();
    fixture.git(&workspace, &["add", "shared.txt"]);

    let repeated = fixture.cw(&workspace, &land);
    assert_success(&repeated);
    assert!(stdout(&repeated).contains("nothing new to commit"));
    assert_eq!(
        fixture.origin_subjects(),
        ["workspace edit", "origin edit", "start"]
    );
    assert_code(&fixture.cw(&workspace, &land), 1);
}

#[test]
fn a_push_race_rebases_and_runs_the_gate_again() {
    let fixture = Fixture::new(SCRIPT_GATE);
    let racer = fixture.hub.with_file_name("gate.sh");
    let marker = fixture.home.join("raced");
    let elsewhere = fixture.home.join("racer-clone");
    fixture.git(
        &fixture.home,
        &[
            "clone",
            "--quiet",
            &fixture.origin.to_string_lossy(),
            &elsewhere.to_string_lossy(),
        ],
    );
    std::fs::write(
        &racer,
        format!(
            "[ -e '{marker}' ] && exit 0\ntouch '{marker}'\ncd '{elsewhere}' && echo r > r.txt && git add r.txt && git commit -qm 'raced in' && git push -q origin HEAD:master\n",
            marker = marker.display(),
            elsewhere = elsewhere.display()
        ),
    )
    .unwrap();
    let workspace = fixture.new_workspace("racing");
    std::fs::write(workspace.join("a.txt"), "a\n").unwrap();

    let output = fixture.cw(&workspace, &["land", "-m", "add a", "a.txt"]);
    assert_success(&output);
    assert!(stdout(&output).contains("moved since the gate ran"));
    assert_eq!(fixture.origin_subjects(), ["add a", "raced in", "start"]);
}

fn gate_logging_to(fixture: &Fixture, log: &Path, during_first_gate_of_second: &str) {
    let gate = fixture.hub.with_file_name("gate.sh");
    std::fs::write(
        &gate,
        format!(
            "since=${{CW_LAND_PASSED:-$CW_LAND_BASE}}\nkind=${{CW_LAND_PASSED:+recheck}}\necho \"$(basename \"$CW_WORKSPACE\") ${{kind:-gate}} $(git diff --name-only \"$since\" HEAD | tr '\\n' ' ')\" >> '{log}'\nif [ \"$(basename \"$CW_WORKSPACE\")\" = Hub-second ] && [ -z \"$CW_LAND_PASSED\" ]; then\n{during_first_gate_of_second}\nfi\n",
            log = log.display(),
        ),
    )
    .unwrap();
}

#[test]
fn a_land_that_loses_the_race_rechecks_only_what_the_winner_added() {
    let fixture = Fixture::new(SCRIPT_GATE);
    let log = fixture.home.join("gate.log");
    let first = fixture.hub.with_file_name("Hub-first");
    gate_logging_to(
        &fixture,
        &log,
        &format!(
            "'{cw}' -C '{first}' land -m 'add a' a.txt > /dev/null",
            cw = env!("CARGO_BIN_EXE_cw"),
            first = first.display()
        ),
    );
    assert_eq!(fixture.new_workspace("first"), first);
    let second = fixture.new_workspace("second");
    std::fs::write(first.join("a.txt"), "a\n").unwrap();
    std::fs::write(second.join("b.txt"), "b\n").unwrap();

    let output = fixture.cw(&second, &["land", "-m", "add b", "b.txt"]);
    assert_success(&output);
    assert!(stdout(&output).contains("moved since the gate ran"));
    assert_eq!(fixture.origin_subjects(), ["add b", "add a", "start"]);
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "Hub-second gate b.txt \nHub-first gate a.txt \nHub-second recheck a.txt \n"
    );
}

#[test]
fn a_killed_land_frees_the_turn_for_the_land_waiting_on_it() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let fixture = Fixture::new(SCRIPT_GATE);
    let holding = fixture.home.join("holding");
    let elsewhere = fixture.home.join("racer-clone");
    fixture.git(
        &fixture.home,
        &[
            "clone",
            "--quiet",
            &fixture.origin.to_string_lossy(),
            &elsewhere.to_string_lossy(),
        ],
    );
    let gate = fixture.hub.with_file_name("gate.sh");
    std::fs::write(
        &gate,
        format!(
            "[ \"$(basename \"$CW_WORKSPACE\")\" = Hub-holder ] || exit 0\nif [ -n \"$CW_LAND_PASSED\" ]; then touch '{holding}'; exec sleep 600; fi\ncd '{elsewhere}' && echo r > r.txt && git add r.txt && git commit -qm 'raced in' && git push -q origin HEAD:master\n",
            holding = holding.display(),
            elsewhere = elsewhere.display()
        ),
    )
    .unwrap();
    let holder = fixture.new_workspace("holder");
    let next = fixture.new_workspace("next");
    std::fs::write(holder.join("a.txt"), "a\n").unwrap();
    std::fs::write(next.join("b.txt"), "b\n").unwrap();

    let mut holding_land = Command::new(env!("CARGO_BIN_EXE_cw"));
    holding_land
        .args(["land", "-m", "add a", "a.txt"])
        .current_dir(&holder)
        .stdout(Stdio::null())
        .process_group(0);
    fixture.env(&mut holding_land);
    let mut holding_land = holding_land.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !holding.exists() {
        assert!(
            Instant::now() < deadline,
            "the holder never reached its re-check"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut waiting_land = Command::new(env!("CARGO_BIN_EXE_cw"));
    waiting_land
        .args(["land", "-m", "add b", "b.txt"])
        .current_dir(&next)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    fixture.env(&mut waiting_land);
    let mut waiting_land = waiting_land.spawn().unwrap();
    let mut said = BufReader::new(waiting_land.stdout.take().unwrap());
    let mut heard = String::new();
    while !heard.contains("waiting for the land in") {
        assert_ne!(said.read_line(&mut heard).unwrap(), 0, "{heard}");
    }
    assert!(heard.contains("Hub-holder"), "{heard}");

    let group = holding_land.id().to_string();
    let killed = Command::new("kill")
        .args(["-KILL", &format!("-{group}")])
        .status()
        .unwrap();
    assert!(killed.success());
    holding_land.wait().unwrap();

    let finished = waiting_land.wait().unwrap();
    std::io::Read::read_to_string(&mut said, &mut heard).unwrap();
    assert!(finished.success(), "{heard}");
    assert_eq!(fixture.origin_subjects(), ["add b", "raced in", "start"]);
}

#[test]
fn sync_fast_forwards_under_uncommitted_edits_and_refuses_overlap() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("syncing");
    std::fs::write(workspace.join("shared.txt"), "one\ntwo\nthree\nmine\n").unwrap();

    fixture.push_from_elsewhere("other.txt", "theirs\n", "other file");
    assert_success(&fixture.cw(&workspace, &["sync"]));
    assert_eq!(
        std::fs::read_to_string(workspace.join("other.txt")).unwrap(),
        "theirs\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("shared.txt")).unwrap(),
        "one\ntwo\nthree\nmine\n"
    );

    fixture.push_from_elsewhere("shared.txt", "ONE\ntwo\nthree\n", "same file");
    assert_code(&fixture.cw(&workspace, &["sync"]), 1);
    assert_eq!(
        std::fs::read_to_string(workspace.join("shared.txt")).unwrap(),
        "one\ntwo\nthree\nmine\n"
    );
}

#[test]
fn sync_in_the_main_checkout_replays_unpushed_commits_without_stashing() {
    let fixture = Fixture::new("");
    std::fs::write(fixture.hub.join("local.txt"), "local\n").unwrap();
    fixture.git(&fixture.hub, &["add", "local.txt"]);
    fixture.git(&fixture.hub, &["commit", "--quiet", "-m", "unpushed"]);
    std::fs::write(fixture.hub.join("shared.txt"), "one\ntwo\nthree\nwip\n").unwrap();
    fixture.push_from_elsewhere("other.txt", "theirs\n", "landed elsewhere");

    assert_success(&fixture.cw(&fixture.hub, &["sync"]));
    assert_eq!(
        fixture.git(&fixture.hub, &["log", "--format=%s", "-3"]),
        "unpushed\nlanded elsewhere\nstart"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.hub.join("other.txt")).unwrap(),
        "theirs\n"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.hub.join("shared.txt")).unwrap(),
        "one\ntwo\nthree\nwip\n"
    );
    assert_eq!(
        fixture.git(
            &fixture.hub,
            &["status", "--porcelain", "--untracked-files=no"]
        ),
        "M shared.txt"
    );
}

fn commit_file(fixture: &Fixture, dir: &Path, file: &str, content: &str, message: &str) {
    std::fs::write(dir.join(file), content).unwrap();
    fixture.git(dir, &["add", file]);
    fixture.git(dir, &["commit", "--quiet", "-m", message]);
}

fn set_executable(path: &Path, executable: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if executable { 0o755 } else { 0o644 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn sync_drops_commits_origin_already_has_even_when_origin_changed_them_since() {
    let fixture = Fixture::new("");
    std::fs::write(fixture.hub.join("wip.txt"), "start\n").unwrap();
    std::fs::write(fixture.hub.join("tool.sh"), "echo a\n").unwrap();
    set_executable(&fixture.hub.join("tool.sh"), true);
    fixture.git(&fixture.hub, &["add", "wip.txt", "tool.sh"]);
    fixture.git(&fixture.hub, &["commit", "--quiet", "-m", "add tools"]);
    fixture.git(&fixture.hub, &["push", "--quiet", "origin", "master"]);
    let elsewhere = fixture.home.join("elsewhere");
    fixture.git(
        &fixture.home,
        &[
            "clone",
            "--quiet",
            &fixture.origin.to_string_lossy(),
            &elsewhere.to_string_lossy(),
        ],
    );

    commit_file(
        &fixture,
        &fixture.hub,
        "shared.txt",
        "one\ntwo-x\nthree\n",
        "local x",
    );
    commit_file(&fixture, &fixture.hub, "tool.sh", "echo b\n", "local tool");
    commit_file(&fixture, &fixture.hub, "local.txt", "local\n", "local only");
    std::fs::write(fixture.hub.join("wip.txt"), "start\nwip\n").unwrap();

    commit_file(
        &fixture,
        &elsewhere,
        "shared.txt",
        "one\ntwo-x\nthree\n",
        "x on origin",
    );
    commit_file(
        &fixture,
        &elsewhere,
        "shared.txt",
        "one\ntwo-y\nthree\n",
        "origin changed x since",
    );
    std::fs::write(elsewhere.join("tool.sh"), "echo b\n").unwrap();
    set_executable(&elsewhere.join("tool.sh"), false);
    fixture.git(&elsewhere, &["add", "tool.sh"]);
    fixture.git(
        &elsewhere,
        &["commit", "--quiet", "-m", "tool on origin, mode lost"],
    );
    set_executable(&elsewhere.join("tool.sh"), true);
    fixture.git(&elsewhere, &["add", "tool.sh"]);
    fixture.git(
        &elsewhere,
        &["commit", "--quiet", "-m", "tool executable again"],
    );
    fixture.git(&elsewhere, &["push", "--quiet", "origin", "HEAD:master"]);

    let output = fixture.cw(&fixture.hub, &["sync"]);
    assert_success(&output);
    assert!(stdout(&output).contains("local x"));
    assert!(stdout(&output).contains("local tool"));
    assert_eq!(
        fixture.git(&fixture.hub, &["log", "--format=%s", "-2"]),
        "local only\ntool executable again"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.hub.join("shared.txt")).unwrap(),
        "one\ntwo-y\nthree\n"
    );
    assert_eq!(
        fixture
            .git(&fixture.hub, &["ls-tree", "HEAD", "tool.sh"])
            .split_whitespace()
            .next(),
        Some("100755")
    );
    assert_eq!(
        fixture.git(
            &fixture.hub,
            &["status", "--porcelain", "--untracked-files=no"]
        ),
        "M wip.txt"
    );
}

#[test]
fn sync_names_a_true_conflict_and_drops_it_once_a_workspace_lands_the_pick() {
    let fixture = Fixture::new("");
    std::fs::write(fixture.hub.join("wip.txt"), "start\n").unwrap();
    fixture.git(&fixture.hub, &["add", "wip.txt"]);
    fixture.git(&fixture.hub, &["commit", "--quiet", "-m", "add wip"]);
    fixture.git(&fixture.hub, &["push", "--quiet", "origin", "master"]);
    commit_file(
        &fixture,
        &fixture.hub,
        "shared.txt",
        "one\ntwo-local\nthree\n",
        "local edit",
    );
    let local = fixture.git(&fixture.hub, &["rev-parse", "HEAD"]);
    std::fs::write(fixture.hub.join("wip.txt"), "start\nwip\n").unwrap();
    fixture.push_from_elsewhere("shared.txt", "one\ntwo-origin\nthree\n", "origin edit");

    let refused = fixture.cw(&fixture.hub, &["sync"]);
    assert_code(&refused, 1);
    let advice = stdout(&refused);
    assert!(advice.contains("local edit"), "{advice}");
    assert!(advice.contains("shared.txt"), "{advice}");
    assert!(
        advice.contains("whole commit series are unchanged"),
        "{advice}"
    );
    assert!(!advice.contains("git cherry-pick -x"), "{advice}");
    assert!(!advice.contains("cw new"), "{advice}");
    assert_eq!(fixture.git(&fixture.hub, &["rev-parse", "HEAD"]), local);

    let workspace = fixture.new_workspace("replay local edit");
    let mut pick = Command::new("git");
    pick.args(["cherry-pick", "-x", &local])
        .current_dir(&workspace);
    fixture.env(&mut pick);
    assert!(!pick.output().unwrap().status.success());
    std::fs::write(workspace.join("shared.txt"), "one\ntwo-both\nthree\n").unwrap();
    fixture.git(&workspace, &["add", "shared.txt"]);
    fixture.git(
        &workspace,
        &["-c", "core.editor=true", "cherry-pick", "--continue"],
    );
    assert_success(&fixture.cw(&workspace, &["land"]));

    let synced = fixture.cw(&fixture.hub, &["sync"]);
    assert_success(&synced);
    assert!(stdout(&synced).contains("already has every commit here"));
    assert_eq!(
        fixture.git(&fixture.hub, &["rev-parse", "HEAD"]),
        fixture.git(&fixture.hub, &["rev-parse", "origin/master"])
    );
    assert_eq!(
        std::fs::read_to_string(fixture.hub.join("shared.txt")).unwrap(),
        "one\ntwo-both\nthree\n"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.hub.join("wip.txt")).unwrap(),
        "start\nwip\n"
    );
}

fn conflicted_held_series(fixture: &Fixture) -> (PathBuf, String) {
    let workspace = fixture.new_workspace("dependent series");
    commit_file(
        fixture,
        &workspace,
        "first.txt",
        "first prerequisite\n",
        "first prerequisite",
    );
    commit_file(
        fixture,
        &workspace,
        "second.txt",
        "second prerequisite\n",
        "second prerequisite",
    );
    commit_file(
        fixture,
        &workspace,
        "shared.txt",
        "local rule\n",
        "dependent check",
    );
    let original = fixture.git(&workspace, &["rev-parse", "HEAD"]);
    assert_success(&fixture.cw(&workspace, &["hold", "wait for the demo"]));
    fixture.push_from_elsewhere("shared.txt", "upstream rule\n", "upstream change");
    let stopped = fixture.cw(&workspace, &["sync"]);
    assert_code(&stopped, 1);
    assert!(
        stdout(&stopped).contains("rebase stopped here"),
        "{}",
        stdout(&stopped)
    );
    (workspace, original)
}

fn finish_series_rebase(fixture: &Fixture, workspace: &Path) {
    std::fs::write(workspace.join("shared.txt"), "resolved rule\n").unwrap();
    fixture.git(workspace, &["add", "shared.txt"]);
    fixture.git(
        workspace,
        &["-c", "core.editor=true", "rebase", "--continue"],
    );
}

#[test]
fn clean_sync_conflict_keeps_the_workspace_whole_series_and_hold_after_plain_continue() {
    let fixture = Fixture::new("");
    let (workspace, original) = conflicted_held_series(&fixture);
    fixture.check_landing_view();
    let report = fixture.status(&workspace);
    assert_eq!(report["land_hold"], "wait for the demo");
    assert_eq!(
        std::fs::read_to_string(workspace.join("first.txt")).unwrap(),
        "first prerequisite\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("second.txt")).unwrap(),
        "second prerequisite\n"
    );
    finish_series_rebase(&fixture, &workspace);
    let report = fixture.status(&workspace);
    assert_eq!(report["land_hold"], "wait for the demo");
    assert_eq!(report["unlanded"].as_array().unwrap().len(), 3);
    assert_ne!(fixture.git(&workspace, &["rev-parse", "HEAD"]), original);
    assert_eq!(
        fixture.git(&workspace, &["symbolic-ref", "--short", "HEAD"]),
        "cw/dependent-series"
    );
    assert_eq!(fixture.git(&workspace, &["status", "--porcelain"]), "");
    let git_dir = PathBuf::from(fixture.git(&workspace, &["rev-parse", "--absolute-git-dir"]));
    assert!(!git_dir.join("cw-sync-rebase/job.json").exists());
    fixture.git(
        &workspace,
        &["commit", "--allow-empty", "-m", "new unheld work"],
    );
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait for the demo");
    fixture.check_landing_view();
}

#[test]
fn aborting_sync_rebase_preserves_the_original_commits_and_hold() {
    let fixture = Fixture::new("");
    let (workspace, original) = conflicted_held_series(&fixture);
    fixture.git(&workspace, &["rebase", "--abort"]);
    assert_eq!(fixture.git(&workspace, &["rev-parse", "HEAD"]), original);
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait for the demo");
    let git_dir = PathBuf::from(fixture.git(&workspace, &["rev-parse", "--absolute-git-dir"]));
    assert!(!git_dir.join("cw-sync-rebase/job.json").exists());
}

#[test]
fn a_user_cleared_hold_is_not_reinstated_by_sync_rebase_completion() {
    let fixture = Fixture::new("");
    let (workspace, _) = conflicted_held_series(&fixture);
    assert_success(&fixture.cw(&workspace, &["unhold"]));
    finish_series_rebase(&fixture, &workspace);
    assert!(fixture.status(&workspace)["land_hold"].is_null());
}

#[test]
fn an_unrelated_native_checkpoint_cannot_rewrite_a_retained_hold() {
    let fixture = Fixture::new("");
    let (workspace, _) = conflicted_held_series(&fixture);
    finish_series_rebase(&fixture, &workspace);
    let git_dir = PathBuf::from(fixture.git(&workspace, &["rev-parse", "--absolute-git-dir"]));
    let metadata = std::fs::read(git_dir.join("cw.json")).unwrap();
    let tree = fixture.git(&workspace, &["rev-parse", "HEAD^{tree}"]);
    let unrelated = fixture.git(
        &workspace,
        &["commit-tree", &tree, "-m", "unrelated checkpoint"],
    );
    std::fs::write(
        git_dir.join("cw-sync-rebase/rewritten"),
        format!("{unrelated}\n"),
    )
    .unwrap();
    let refused = fixture.cw(&workspace, &["status", "--json"]);
    assert_code(&refused, 2);
    assert_eq!(std::fs::read(git_dir.join("cw.json")).unwrap(), metadata);
    assert!(git_dir.join("cw-sync-rebase/job.json").exists());
}

#[test]
fn skipping_a_conflicted_commit_keeps_the_other_held_prerequisites() {
    let fixture = Fixture::new("");
    let (workspace, _) = conflicted_held_series(&fixture);
    fixture.git(&workspace, &["rebase", "--skip"]);
    let report = fixture.status(&workspace);
    assert_eq!(report["land_hold"], "wait for the demo");
    assert_eq!(report["unlanded"].as_array().unwrap().len(), 2);
    assert_eq!(
        std::fs::read_to_string(workspace.join("first.txt")).unwrap(),
        "first prerequisite\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("second.txt")).unwrap(),
        "second prerequisite\n"
    );
}

#[test]
fn status_cannot_remove_a_sync_operation_that_is_still_preparing() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("preparing");
    fixture.git(&workspace, &["commit", "--allow-empty", "-m", "held work"]);
    assert_success(&fixture.cw(&workspace, &["hold", "wait"]));
    let git_dir = PathBuf::from(fixture.git(&workspace, &["rev-parse", "--absolute-git-dir"]));
    let metadata = std::fs::read(git_dir.join("cw.json")).unwrap();
    let area = git_dir.join("cw-sync-rebase");
    std::fs::create_dir(&area).unwrap();
    let file = std::fs::File::create(area.join("job.json")).unwrap();
    file.lock().unwrap();
    let refused = fixture.cw(&workspace, &["status", "--json"]);
    assert_code(&refused, 2);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("still running"));
    assert_eq!(std::fs::read(git_dir.join("cw.json")).unwrap(), metadata);
    assert!(area.join("job.json").exists());
    file.unlock().unwrap();
}

#[test]
fn an_existing_sync_state_directory_is_not_overwritten_or_removed() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("collision");
    commit_file(
        &fixture,
        &workspace,
        "shared.txt",
        "local\n",
        "local change",
    );
    fixture.push_from_elsewhere("shared.txt", "upstream\n", "upstream change");
    let original = fixture.git(&workspace, &["rev-parse", "HEAD"]);
    let git_dir = PathBuf::from(fixture.git(&workspace, &["rev-parse", "--absolute-git-dir"]));
    let area = git_dir.join("cw-sync-rebase");
    std::fs::create_dir(&area).unwrap();
    std::fs::write(area.join("retained"), "existing data\n").unwrap();
    assert_code(&fixture.cw(&workspace, &["sync"]), 2);
    assert_eq!(
        std::fs::read_to_string(area.join("retained")).unwrap(),
        "existing data\n"
    );
    assert_eq!(fixture.git(&workspace, &["rev-parse", "HEAD"]), original);
    assert_eq!(fixture.git(&workspace, &["status", "--porcelain"]), "");
}

#[test]
fn unheld_work_added_after_plain_continue_leaves_the_old_commits_held() {
    let fixture = Fixture::new("");
    let (workspace, _) = conflicted_held_series(&fixture);
    finish_series_rebase(&fixture, &workspace);
    fixture.git(
        &workspace,
        &["commit", "--allow-empty", "-m", "new unheld work"],
    );
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait for the demo");
}

#[test]
fn linked_sync_state_is_not_followed_or_cleaned_up() {
    let fixture = Fixture::new("");
    let (workspace, _) = conflicted_held_series(&fixture);
    finish_series_rebase(&fixture, &workspace);
    let git_dir = PathBuf::from(fixture.git(&workspace, &["rev-parse", "--absolute-git-dir"]));
    let metadata = std::fs::read(git_dir.join("cw.json")).unwrap();
    let area = git_dir.join("cw-sync-rebase");
    let retained = fixture.home.join("retained-sync-state");
    std::fs::rename(&area, &retained).unwrap();
    std::os::unix::fs::symlink(&retained, &area).unwrap();
    let job = std::fs::read(retained.join("job.json")).unwrap();
    let checkpoint = std::fs::read(retained.join("rewritten")).unwrap();
    assert_code(&fixture.cw(&workspace, &["status", "--json"]), 2);
    assert_eq!(std::fs::read(git_dir.join("cw.json")).unwrap(), metadata);
    assert_eq!(std::fs::read(retained.join("job.json")).unwrap(), job);
    assert_eq!(
        std::fs::read(retained.join("rewritten")).unwrap(),
        checkpoint
    );
}

#[test]
fn aborting_a_first_commit_conflict_keeps_the_original_hold() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("first conflict");
    commit_file(&fixture, &workspace, "shared.txt", "local\n", "held change");
    assert_success(&fixture.cw(&workspace, &["hold", "wait"]));
    let original = fixture.git(&workspace, &["rev-parse", "HEAD"]);
    fixture.push_from_elsewhere("shared.txt", "upstream\n", "upstream change");
    assert_code(&fixture.cw(&workspace, &["sync"]), 1);
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait");
    fixture.git(&workspace, &["rebase", "--abort"]);
    assert_eq!(fixture.git(&workspace, &["rev-parse", "HEAD"]), original);
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait");
}

#[test]
fn an_unconfirmed_sync_preparation_is_retained_without_guessing_an_abort() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("unconfirmed");
    fixture.git(&workspace, &["commit", "--allow-empty", "-m", "held work"]);
    assert_success(&fixture.cw(&workspace, &["hold", "wait"]));
    let git_dir = PathBuf::from(fixture.git(&workspace, &["rev-parse", "--absolute-git-dir"]));
    let metadata = std::fs::read(git_dir.join("cw.json")).unwrap();
    let value: Value = serde_json::from_slice(&metadata).unwrap();
    let head = fixture.git(&workspace, &["rev-parse", "HEAD"]);
    let job = serde_json::json!({
        "version":1,"branch":fixture.git(&workspace, &["symbolic-ref", "HEAD"]),
        "original_head":head,"upstream":fixture.git(&workspace, &["rev-parse", "origin/master"]),
        "picks":[head],"hold":value["land_hold"]
    });
    let area = git_dir.join("cw-sync-rebase");
    std::fs::create_dir(&area).unwrap();
    let raw = serde_json::to_vec(&job).unwrap();
    std::fs::write(area.join("job.json"), &raw).unwrap();
    assert_code(&fixture.cw(&workspace, &["status", "--json"]), 2);
    assert_eq!(std::fs::read(git_dir.join("cw.json")).unwrap(), metadata);
    assert_eq!(std::fs::read(area.join("job.json")).unwrap(), raw);
}

#[test]
fn clean_main_checkout_conflict_resolves_in_place_without_another_workspace() {
    let fixture = Fixture::new("");
    commit_file(
        &fixture,
        &fixture.hub,
        "first.txt",
        "first\n",
        "first prerequisite",
    );
    commit_file(
        &fixture,
        &fixture.hub,
        "second.txt",
        "second\n",
        "second prerequisite",
    );
    commit_file(
        &fixture,
        &fixture.hub,
        "shared.txt",
        "local\n",
        "dependent change",
    );
    fixture.push_from_elsewhere("shared.txt", "upstream\n", "upstream change");
    assert_code(&fixture.cw(&fixture.hub, &["sync"]), 1);
    finish_series_rebase(&fixture, &fixture.hub);
    assert_success(&fixture.cw(&fixture.hub, &["sync"]));
    assert_eq!(
        fixture.git(&fixture.hub, &["symbolic-ref", "--short", "HEAD"]),
        "master"
    );
    assert_eq!(
        fixture.git(
            &fixture.hub,
            &["rev-list", "--count", "origin/master..HEAD"]
        ),
        "3"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.hub.join("first.txt")).unwrap(),
        "first\n"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.hub.join("second.txt")).unwrap(),
        "second\n"
    );
    assert!(!fixture.hub.join(".git/cw-sync-rebase").exists());
    let workspaces = fixture.cw(&fixture.hub, &["list", "--json"]);
    assert_success(&workspaces);
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&workspaces)).unwrap(),
        serde_json::json!([])
    );
}

#[test]
fn status_outside_a_workspace_says_so() {
    let fixture = Fixture::new("");
    assert_eq!(fixture.status(&fixture.hub)["workspace"], false);
    assert_eq!(fixture.status(&fixture.home)["workspace"], false);
}

#[test]
fn remove_keeps_unlanded_or_occupied_work_and_restore_brings_it_back() {
    let fixture = Fixture::new(PORTS);
    let workspace = fixture.new_workspace("Short lived");
    std::fs::write(workspace.join("a.txt"), "a\n").unwrap();
    fixture.git(&workspace, &["add", "a.txt"]);
    fixture.git(&workspace, &["commit", "--quiet", "-m", "add a"]);

    let kept = fixture.cw(&workspace, &["remove"]);
    assert_code(&kept, 3);
    assert!(stdout(&kept).contains("not on origin/master"));

    assert_success(&fixture.cw(&workspace, &["land"]));
    let mut sitter = Command::new("sleep");
    let mut sitter = sitter.arg("60").current_dir(&workspace).spawn().unwrap();
    let occupied = fixture.cw(&fixture.hub, &["remove", "Short lived"]);
    sitter.kill().unwrap();
    sitter.wait().unwrap();
    assert_code(&occupied, 3);
    assert!(stdout(&occupied).contains("in use by sleep"));

    assert_success(&fixture.cw(&workspace, &["remove"]));
    assert!(!workspace.exists());
    assert_eq!(fixture.git(&fixture.hub, &["branch", "--list", "cw/*"]), "");

    let restored = fixture.cw(&fixture.hub, &["restore", &workspace.to_string_lossy()]);
    assert_success(&restored);
    assert_eq!(stdout(&restored).trim(), workspace.to_string_lossy());
    assert!(workspace.join("a.txt").exists());
    assert_eq!(
        std::fs::read_to_string(workspace.join(".envrc.local")).unwrap(),
        "export WS_OFFSET=1\n"
    );
}

#[test]
fn remove_keeps_commits_left_on_the_workspace_branch() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    std::fs::write(workspace.join("a.txt"), "a\n").unwrap();
    fixture.git(&workspace, &["add", "a.txt"]);
    fixture.git(&workspace, &["commit", "--quiet", "-m", "add a"]);

    for switch in [
        &["switch", "--quiet", "--detach", "origin/master"][..],
        &["switch", "--quiet", "-c", "experiment", "origin/master"][..],
    ] {
        fixture.git(&workspace, switch);
        let kept = fixture.cw(&fixture.hub, &["remove", "Fix login"]);
        assert_code(&kept, 3);
        assert!(stdout(&kept).contains("1 commit(s) on cw/fix-login not on origin/master"));
        let cleaned = fixture.cw(&fixture.hub, &["cleanup"]);
        assert_success(&cleaned);
        assert!(stdout(&cleaned).contains("kept"));
        assert!(workspace.exists());
    }
    let subject = ["log", "-1", "--format=%s", "cw/fix-login"];
    assert_eq!(fixture.git(&fixture.hub, &subject), "add a");
}

#[test]
fn a_workspace_whose_branch_was_renamed_can_still_be_removed() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    fixture.git(&workspace, &["branch", "-m", "renamed"]);
    assert_success(&fixture.cw(&fixture.hub, &["remove", "Fix login"]));
    assert!(!workspace.exists());
}

#[test]
fn a_new_cut_off_partway_finishes_on_the_base_it_was_given() {
    let fixture = Fixture::new("");
    fixture.git(
        &fixture.hub,
        &["push", "--quiet", "origin", "master:refs/heads/release/v1"],
    );
    let killed = fixture.cw_with_git(
        &fixture.hub,
        &["new", "patch", "--base", "release/v1"],
        "worktree add",
        "git \"$@\"; kill -9 $PPID; exit",
    );
    assert_eq!(killed.status.code(), None);

    let refused = fixture.cw(&fixture.hub, &["new", "patch", "--base", "master"]);
    assert_code(&refused, 2);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("started from origin/release/v1"));

    let workspace = fixture.new_workspace("patch");
    assert_eq!(fixture.status(&workspace)["base"], "release/v1");
}

#[test]
fn a_worktree_git_never_finished_is_not_taken_for_a_workspace() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Half");
    let git_dir = git_dir_of(&fixture, &workspace);
    std::fs::remove_file(git_dir.join("cw.json")).unwrap();
    std::fs::write(git_dir.join("locked"), "initializing").unwrap();
    let refused = fixture.cw(&fixture.hub, &["new", "Half"]);
    assert_code(&refused, 2);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("is locked"));
    assert!(workspace.exists());
}

fn git_dir_of(fixture: &Fixture, workspace: &Path) -> PathBuf {
    let args = ["rev-parse", "--path-format=absolute", "--git-dir"];
    PathBuf::from(fixture.git(workspace, &args))
}

#[test]
fn remove_saves_commits_that_only_the_reflog_remembers() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    fixture.git(&workspace, &["switch", "--quiet", "--detach"]);
    commit_file(&fixture, &workspace, "a.txt", "a\n", "tried first");
    commit_file(&fixture, &workspace, "a.txt", "b\n", "tried second");
    fixture.git(&workspace, &["switch", "--quiet", "cw/fix-login"]);

    assert_success(&fixture.cw(&fixture.hub, &["remove", "Fix login"]));
    assert!(!workspace.exists());
    assert_eq!(fixture.saved("fix-login"), ["tried second"]);

    for args in [
        &["restore", &*workspace.to_string_lossy()][..],
        &["new", "Fix login"][..],
    ] {
        let made = fixture.cw(&fixture.hub, args);
        assert_success(&made);
        let said = String::from_utf8_lossy(&made.stderr).to_string();
        assert!(said.contains("refs/cw/removed/fix-login") && said.contains("tried second"));
        assert_success(&fixture.cw(&fixture.hub, &["remove", "Fix login"]));
    }
    assert_eq!(fixture.saved("fix-login"), ["tried second"]);
}

#[test]
fn remove_saves_nothing_when_every_commit_is_on_the_base() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    std::fs::write(workspace.join("a.txt"), "a\n").unwrap();
    assert_success(&fixture.cw(&workspace, &["land", "-m", "add a", "a.txt"]));
    assert_success(&fixture.cw(&workspace, &["remove"]));
    assert_eq!(fixture.saved("fix-login"), Vec::<String>::new());
}

#[test]
fn work_that_starts_while_remove_runs_is_kept() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    std::fs::write(workspace.join("notes.log"), "mine\n").unwrap();
    let committed = fixture.home.join("committed");
    let script = format!(
        "cd '{}' || exit 9\ngit commit --quiet --allow-empty -m late && touch '{}'\necho late > shared.txt\ncd - >/dev/null",
        fixture
            .hub
            .with_file_name(".Hub-fix-login.cw-removing")
            .display(),
        committed.display()
    );
    let output = fixture.cw_with_git(
        &fixture.hub,
        &["remove", "Fix login"],
        "ls-files --others",
        &script,
    );
    assert_code(&output, 3);
    assert!(!committed.exists());
    assert!(stdout(&output).contains("uncommitted edits in shared.txt"));
    let read = |file: &str| std::fs::read_to_string(workspace.join(file)).unwrap();
    assert_eq!(read("shared.txt"), "late\n");
    assert_eq!(read("notes.log"), "mine\n");
    commit_file(&fixture, &workspace, "a.txt", "a\n", "still works");
}

#[test]
fn a_branch_that_moves_while_remove_runs_stays() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    let script = format!(
        "git -C '{}' update-ref refs/heads/cw/fix-login \"$(git -C '{0}' commit-tree -m late -p origin/master 'origin/master^{{tree}}')\"",
        fixture.hub.display()
    );
    let output = fixture.cw_with_git(
        &fixture.hub,
        &["remove", "Fix login"],
        "worktree remove",
        &script,
    );
    assert_success(&output);
    assert!(!workspace.exists());
    assert!(String::from_utf8_lossy(&output.stderr).contains("kept the branch cw/fix-login"));
    let subject = ["log", "-1", "--format=%s", "cw/fix-login"];
    assert_eq!(fixture.git(&fixture.hub, &subject), "late");
}

#[test]
fn a_remove_killed_partway_leaves_the_workspace_whole() {
    for during in [
        "rev-parse HEAD",
        "ls-files --others",
        "ls-files -s",
        "worktree remove",
    ] {
        let fixture = Fixture::new("");
        let workspace = fixture.new_workspace("Fix login");
        fixture.git(&workspace, &["switch", "--quiet", "--detach"]);
        commit_file(&fixture, &workspace, "a.txt", "a\n", "tried this");
        let tried = fixture.git(&workspace, &["rev-parse", "HEAD"]);
        fixture.git(&workspace, &["switch", "--quiet", "cw/fix-login"]);
        std::fs::create_dir(workspace.join("sub")).unwrap();
        std::fs::write(workspace.join("sub/notes.log"), "mine\n").unwrap();
        let removing = git_dir_of(&fixture, &workspace).join("locked");
        let killed = fixture.cw_with_git(
            &fixture.hub,
            &["remove", "Fix login"],
            during,
            &format!(
                "if [ -e '{}' ]; then kill -9 $PPID; exit; else rm \"$once\"; fi",
                removing.display()
            ),
        );
        assert_eq!(killed.status.code(), None, "{during}");

        fixture.git(&fixture.hub, &["worktree", "prune", "--expire", "now"]);
        let again = fixture.cw(&fixture.hub, &["new", "Fix login", "--json"]);
        assert_success(&again);
        let made: Value = serde_json::from_str(&stdout(&again)).unwrap();
        assert_eq!(made["created"], false, "{during}");
        let notes = std::fs::read_to_string(workspace.join("sub/notes.log")).unwrap();
        assert_eq!(notes, "mine\n", "{during}");
        let remembered = fixture.git(&workspace, &["rev-list", "--walk-reflogs", "HEAD", "--"]);
        assert!(remembered.contains(&tried), "{during}");
        commit_file(&fixture, &workspace, "b.txt", "b\n", "still works");
    }
}

#[test]
fn a_prune_while_remove_runs_changes_nothing() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    fixture.git(&workspace, &["switch", "--quiet", "--detach"]);
    commit_file(&fixture, &workspace, "a.txt", "a\n", "tried this");
    fixture.git(&workspace, &["switch", "--quiet", "cw/fix-login"]);
    let script = format!(
        "git -C '{}' worktree prune --expire now",
        fixture.hub.display()
    );
    let args = ["remove", "Fix login"];
    let output = fixture.cw_with_git(&fixture.hub, &args, "ls-files --others", &script);
    assert_success(&output);
    assert_eq!(fixture.saved("fix-login"), ["tried this"]);
}

#[test]
fn a_folder_made_in_its_place_while_remove_runs_hides_nothing() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    let aside = workspace.with_file_name(".Hub-fix-login.cw-removing");
    let script = format!("mkdir '{0}'; echo new > '{0}/new.txt'", workspace.display());
    let args = ["remove", "Fix login"];
    let output = fixture.cw_with_git(&fixture.hub, &args, "ls-files --others", &script);
    assert_code(&output, 2);
    assert!(String::from_utf8_lossy(&output.stderr).contains("made again"));

    let blocked = fixture.cw(&fixture.hub, &["new", "Fix login"]);
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("made again"));
    assert_ne!(PathBuf::from(stdout(&blocked).trim()), workspace);
    assert!(aside.is_dir());

    std::fs::rename(&workspace, fixture.home.join("new")).unwrap();
    assert_success(&fixture.cw(&fixture.hub, &["new", "other"]));
    assert!(!aside.exists());
    commit_file(&fixture, &workspace, "a.txt", "a\n", "still works");
}

#[test]
fn remove_keeps_a_workspace_with_another_worktree_inside() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    std::fs::write(fixture.hub.join(".git/info/exclude"), "inner\n").unwrap();
    let args = ["worktree", "add", "--quiet", "--detach", "inner"];
    fixture.git(&workspace, &args);
    commit_file(&fixture, &workspace.join("inner"), "a.txt", "a\n", "inside");
    let kept = fixture.cw(&fixture.hub, &["remove", "Fix login"]);
    assert_code(&kept, 3);
    assert!(stdout(&kept).contains("another worktree is inside it"));
}

#[test]
fn an_ignored_file_made_while_remove_runs_is_kept() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    std::fs::write(workspace.join("notes.log"), "mine\n").unwrap();
    let aside = workspace.with_file_name(".Hub-fix-login.cw-removing");
    let script = format!(
        "if [ -d '{0}' ]; then echo late > '{0}/late.log'; else rm \"$once\"; fi",
        aside.display()
    );
    let args = ["remove", "Fix login"];
    let output = fixture.cw_with_git(&fixture.hub, &args, "ls-files -s", &script);
    assert_code(&output, 3);
    let read = |file: &str| std::fs::read_to_string(workspace.join(file)).unwrap();
    assert_eq!(read("late.log"), "late\n");
    assert_eq!(read("notes.log"), "mine\n");
}

#[test]
fn remove_works_beside_a_file_named_head() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    std::fs::write(workspace.join("HEAD"), "mine\n").unwrap();
    assert_success(&fixture.cw(&workspace, &["land", "-m", "add HEAD", "HEAD"]));
    assert_success(&fixture.cw(&workspace, &["remove"]));
    assert!(!workspace.exists());
}

#[test]
fn remove_leaves_a_branch_the_main_checkout_is_on() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    fixture.git(&workspace, &["switch", "--quiet", "--detach"]);
    fixture.git(&fixture.hub, &["switch", "--quiet", "cw/fix-login"]);
    let removed = fixture.cw(&fixture.hub, &["remove", "Fix login"]);
    assert_success(&removed);
    assert!(String::from_utf8_lossy(&removed.stderr).contains("checked out in"));
    assert_ne!(fixture.git(&fixture.hub, &["rev-parse", "HEAD"]), "");
}

#[test]
fn remove_leaves_a_worktree_on_an_absent_disk_registered() {
    let fixture = Fixture::new("");
    let elsewhere = fixture.home.join("disk");
    let args = ["worktree", "add", "--quiet", "--detach"];
    fixture.git(
        &fixture.hub,
        &[&args[..], &[&elsewhere.to_string_lossy()]].concat(),
    );
    commit_file(&fixture, &elsewhere, "a.txt", "a\n", "only there");
    let ejected = fixture.home.join("ejected");
    std::fs::rename(&elsewhere, &ejected).unwrap();

    fixture.new_workspace("Fix login");
    assert_success(&fixture.cw(&fixture.hub, &["remove", "Fix login"]));
    assert_success(&fixture.cw(&fixture.hub, &["cleanup"]));

    std::fs::rename(&ejected, &elsewhere).unwrap();
    let subject = ["log", "-1", "--format=%s"];
    assert_eq!(fixture.git(&elsewhere, &subject), "only there");
}

#[test]
fn remove_sees_edits_git_was_told_to_overlook() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let fixture = Fixture::new("");
        let workspace = fixture.new_workspace("Fix login");
        fixture.git(&workspace, &["update-index", flag, "shared.txt"]);
        assert_success(&fixture.cw(&fixture.hub, &["remove", "Fix login", "--dry-run"]));
        std::fs::write(workspace.join("shared.txt"), "mine\n").unwrap();
        let kept = fixture.cw(&fixture.hub, &["remove", "Fix login"]);
        assert_code(&kept, 3);
        assert!(stdout(&kept).contains("uncommitted edits in shared.txt"));
    }
}

#[test]
fn remove_keeps_a_locked_workspace_and_one_in_the_middle_of_a_merge() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("Fix login");
    fixture.git(&workspace, &["worktree", "lock", "."]);
    let kept = fixture.cw(&fixture.hub, &["remove", "Fix login"]);
    assert_code(&kept, 3);
    assert!(stdout(&kept).contains("locked"));
    fixture.git(&workspace, &["worktree", "unlock", "."]);

    let head = fixture.git(&workspace, &["rev-parse", "HEAD"]);
    let git_dir = git_dir_of(&fixture, &workspace);
    std::fs::write(git_dir.join("MERGE_HEAD"), format!("{head}\n")).unwrap();
    let kept = fixture.cw(&fixture.hub, &["remove", "Fix login"]);
    assert_code(&kept, 3);
    assert!(stdout(&kept).contains("a merge is in progress"));
}

#[test]
fn remove_keeps_a_submodule_commit_no_remote_has() {
    let fixture = Fixture::new("");
    let allow = ["-c", "protocol.file.allow=always", "submodule"];
    let origin = fixture.origin.to_string_lossy().to_string();
    let add = ["add", "--quiet", "-b", "master", &origin, "lib"];
    fixture.git(&fixture.hub, &[&allow[..], &add].concat());
    fixture.git(&fixture.hub, &["commit", "--quiet", "-m", "add lib"]);
    fixture.git(&fixture.hub, &["push", "--quiet", "origin", "master"]);
    let workspace = fixture.new_workspace("Fix login");
    let update = ["update", "--quiet", "--init"];
    fixture.git(&workspace, &[&allow[..], &update].concat());
    let lib = workspace.join("lib");
    let pinned = fixture.git(&lib, &["rev-parse", "HEAD"]);
    commit_file(&fixture, &lib, "a.txt", "a\n", "only in lib");
    fixture.git(&lib, &["switch", "--quiet", "--detach", &pinned]);

    let kept = fixture.cw(&fixture.hub, &["remove", "Fix login"]);
    assert_code(&kept, 3);
    assert!(stdout(&kept).contains("commits in the submodule lib"));

    fixture.git(
        &lib,
        &["push", "--quiet", "origin", "HEAD@{1}:refs/heads/lib"],
    );
    std::fs::write(lib.join("notes.txt"), "mine\n").unwrap();
    let kept = fixture.cw(&fixture.hub, &["remove", "Fix login"]);
    assert_code(&kept, 3);
    assert!(stdout(&kept).contains("in the submodule lib, uncommitted edits in notes.txt"));
    std::fs::remove_file(lib.join("notes.txt")).unwrap();
    assert_success(&fixture.cw(&fixture.hub, &["remove", "Fix login"]));
}

#[test]
fn land_refuses_a_path_that_is_in_none_of_the_commits_waiting() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("typo");
    commit_file(&fixture, &workspace, "a.txt", "a\n", "add a");
    let refused = fixture.cw(&workspace, &["land", "-m", "add b", "b.txt"]);
    assert_code(&refused, 2);
    assert_eq!(fixture.origin_subjects(), ["start"]);
    assert_success(&fixture.cw(&workspace, &["land", "-m", "add a", "a.txt"]));
    assert_eq!(fixture.origin_subjects(), ["add a", "start"]);
}

#[test]
fn files_cw_adds_a_line_to_keep_bytes_that_are_not_utf8() {
    let fixture = Fixture::new(PORTS);
    let exclude = fixture.hub.join(".git/info/exclude");
    std::fs::write(&exclude, b"caf\xe9.txt\n").unwrap();
    std::fs::write(fixture.hub.join(".envrc.local"), b"NAME=caf\xe9\n").unwrap();
    let workspace = fixture.new_workspace("Fix login");
    assert!(
        std::fs::read(&exclude)
            .unwrap()
            .starts_with(b"caf\xe9.txt\n")
    );
    std::fs::write(workspace.join(".envrc.local"), b"NAME=caf\xe9\n").unwrap();
    fixture.new_workspace("Fix login");
    assert_eq!(
        std::fs::read(workspace.join(".envrc.local")).unwrap(),
        b"NAME=caf\xe9\nexport WS_OFFSET=1\n"
    );
}

#[test]
fn a_new_with_no_number_left_leaves_nothing_behind() {
    let fixture = Fixture::new("[workspace]\nmax_count = 1\n");
    fixture.new_workspace("First");
    let refused = fixture.cw(&fixture.hub, &["new", "Second"]);
    assert_code(&refused, 2);
    let worktrees = fixture.git(&fixture.hub, &["worktree", "list", "--porcelain"]);
    assert!(!worktrees.contains("second"));
    assert_eq!(
        fixture.git(&fixture.hub, &["branch", "--list", "cw/second"]),
        ""
    );
}

fn wait_until_gone(path: &Path) -> bool {
    for _ in 0..100 {
        if !path.exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

#[test]
fn remove_with_an_untracked_file_leaves_every_tracked_file() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("scratch left");
    std::fs::write(workspace.join("notes.txt"), "mine\n").unwrap();

    let kept = fixture.cw(&workspace, &["remove"]);
    assert_code(&kept, 3);
    assert!(stdout(&kept).contains("notes.txt"));
    assert_eq!(
        fixture.git(&workspace, &["status", "--porcelain"]),
        "?? notes.txt"
    );
    assert!(workspace.join("shared.txt").is_file());
}

#[test]
fn removal_unregisters_the_worktree_at_once_and_cleanup_sweeps_leftovers() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("gone");
    assert_success(&fixture.cw(&workspace, &["remove"]));
    assert!(!workspace.exists());
    assert!(
        !fixture
            .git(&fixture.hub, &["worktree", "list"])
            .contains("Hub-gone")
    );

    let leftover = fixture.hub.with_file_name(".Hub-old.cw-removed-1");
    std::fs::create_dir_all(leftover.join("target")).unwrap();
    assert_success(&fixture.cw(&fixture.hub, &["cleanup"]));
    assert!(wait_until_gone(&leftover));
    let parent = fixture.hub.parent().unwrap();
    let removed: Vec<_> = std::fs::read_dir(parent)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains(".cw-removed-"))
        .map(|entry| entry.path())
        .collect();
    assert!(removed.iter().all(|path| wait_until_gone(path)));
}

#[test]
fn removal_archives_ignored_files_except_rebuildable_ones() {
    let fixture = Fixture::new(&format!("{PORTS}[remove]\nrebuildable = [\"cache\"]\n"));
    std::fs::create_dir_all(fixture.hub.join("target/debug")).unwrap();
    std::fs::write(fixture.hub.join("target/debug/app"), "built").unwrap();
    std::fs::write(fixture.hub.join(".env.local"), "SECRET=1\n").unwrap();
    let kept_copy = fixture.new_workspace("kept copy");
    let workspace = fixture.new_workspace("history");
    std::fs::write(workspace.join("run.log"), "what happened\n").unwrap();
    std::fs::create_dir_all(workspace.join("sub")).unwrap();
    std::fs::write(workspace.join("sub/deep.log"), "deeper\n").unwrap();
    std::fs::create_dir_all(workspace.join("cache")).unwrap();
    std::fs::write(workspace.join("cache/blob"), "rebuildable\n").unwrap();
    std::fs::write(workspace.join(".env.local"), "SECRET=2\n").unwrap();

    let removed = fixture.cw(&workspace, &["remove"]);
    assert_success(&removed);
    let report = stdout(&removed);
    let archive_root = fixture.home.join("state/cw/archive/Hub-history");
    let stamps: Vec<PathBuf> = std::fs::read_dir(&archive_root)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    assert_eq!(stamps.len(), 1);
    let archived = &stamps[0];
    assert!(
        report.contains(&archived.to_string_lossy().to_string()),
        "{report}"
    );
    assert_eq!(
        std::fs::read_to_string(archived.join("run.log")).unwrap(),
        "what happened\n"
    );
    assert_eq!(
        std::fs::read_to_string(archived.join("sub/deep.log")).unwrap(),
        "deeper\n"
    );
    assert_eq!(
        std::fs::read_to_string(archived.join(".env.local")).unwrap(),
        "SECRET=2\n"
    );
    for skipped in ["cache", "target", ".envrc.local"] {
        assert!(!archived.join(skipped).exists(), "{skipped} was archived");
    }

    assert_success(&fixture.cw(&kept_copy, &["remove"]));
    assert!(!fixture.home.join("state/cw/archive/Hub-kept-copy").exists());
}

#[test]
fn removal_archives_an_injected_file_only_when_it_was_edited() {
    let inject = "[[env.inject]]\nfile = \".env.local\"\nline = \"PORT={n}\"\n";
    let fixture = Fixture::new(inject);
    std::fs::write(fixture.hub.join(".env.local"), "SECRET=1").unwrap();
    let untouched = fixture.new_workspace("untouched");
    let edited = fixture.new_workspace("edited");
    let with_edit = "SECRET=1\nPORT=2\nDEBUG=1\n";
    assert_eq!(
        std::fs::read_to_string(edited.join(".env.local")).unwrap(),
        "SECRET=1\nPORT=2\n"
    );
    std::fs::write(edited.join(".env.local"), with_edit).unwrap();

    let removed = fixture.cw(&fixture.hub, &["remove", "untouched"]);
    assert_success(&removed);
    assert!(!untouched.exists());
    assert!(
        !stdout(&removed).contains("archived"),
        "{}",
        stdout(&removed)
    );

    assert_success(&fixture.cw(&fixture.hub, &["remove", "edited"]));
    let archive = fixture.home.join("state/cw/archive/Hub-edited");
    let stamp = std::fs::read_dir(archive).unwrap().next().unwrap().unwrap();
    assert_eq!(
        std::fs::read_to_string(stamp.path().join(".env.local")).unwrap(),
        with_edit
    );
}

#[test]
fn restore_reads_a_relative_folder_from_the_one_named_with_c() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("relative");
    assert_success(&fixture.cw(&workspace, &["remove"]));
    let parent = workspace.parent().unwrap().to_string_lossy().into_owned();
    let folder = workspace
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let restored = fixture.cw(&fixture.home, &["-C", &parent, "restore", &folder]);
    assert_success(&restored);
    assert_eq!(stdout(&restored).trim(), workspace.to_string_lossy());
}

#[test]
fn removal_archives_ignored_paths_when_neither_copy_can_be_read() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("failed copy reads");
    let local = workspace.join(".env.local");
    std::fs::create_dir(&local).unwrap();
    std::fs::write(local.join("retained.txt"), "local data\n").unwrap();
    assert!(std::fs::read(&local).is_err());
    assert!(std::fs::read(fixture.hub.join(".env.local")).is_err());
    let removed = fixture.cw(&workspace, &["remove"]);
    assert_success(&removed);
    let archive = fixture.home.join("state/cw/archive/Hub-failed-copy-reads");
    let stamp = std::fs::read_dir(archive)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        std::fs::read_to_string(stamp.join(".env.local/retained.txt")).unwrap(),
        "local data\n"
    );
}

#[test]
fn removal_archives_permission_restricted_env_without_a_hub_copy() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("restricted env");
    let local = workspace.join(".env.local");
    std::fs::write(&local, "retained setting\n").unwrap();
    std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(unsafe { libc::geteuid() } == 0 || std::fs::read(&local).is_err());
    let removed = fixture.cw(&workspace, &["remove"]);
    assert_success(&removed);
    let archive = fixture.home.join("state/cw/archive/Hub-restricted-env");
    let stamp = std::fs::read_dir(archive)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let saved = stamp.join(".env.local");
    std::fs::set_permissions(&saved, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        std::fs::read_to_string(saved).unwrap(),
        "retained setting\n"
    );
}

#[test]
fn files_cw_writes_never_count_as_edits() {
    let fixture = Fixture::new("[[env.inject]]\nfile = \"ports.env\"\nline = \"OFFSET={n}\"\n");
    let workspace = fixture.new_workspace("ported");
    assert_eq!(
        std::fs::read_to_string(workspace.join("ports.env")).unwrap(),
        "OFFSET=1\n"
    );
    let status = fixture.status(&workspace);
    assert_eq!(status["untracked"].as_array().unwrap().len(), 0);
    assert_success(&fixture.cw(&workspace, &["remove"]));
}

fn new_for(fixture: &Fixture, name: &str, session: &str) -> Value {
    let output = fixture.cw(&fixture.hub, &["new", name, "--session", session, "--json"]);
    assert_success(&output);
    serde_json::from_str(&stdout(&output)).unwrap()
}

#[test]
fn only_the_owning_session_gets_a_workspace_back() {
    let fixture = Fixture::new("");
    let first = new_for(&fixture, "Lobby", "session-a");
    assert_eq!(
        first["path"],
        fixture
            .hub
            .with_file_name("Hub-lobby")
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(first["session"], "session-a");

    let again = new_for(&fixture, "Lobby", "session-a");
    assert_eq!(again["created"], false);
    assert_eq!(again["path"], first["path"]);

    let stranger = new_for(&fixture, "Lobby", "session-b");
    assert_eq!(stranger["name"], "Lobby 2");
    assert_eq!(
        stranger["path"],
        fixture
            .hub
            .with_file_name("Hub-lobby-2")
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(stranger["branch"], "cw/lobby-2");

    let first_folder = PathBuf::from(first["path"].as_str().unwrap());
    assert_success(&fixture.cw(&first_folder, &["remove"]));
    let resumed = new_for(&fixture, "Lobby", "session-a");
    assert_eq!(resumed["created"], true);
    assert_eq!(resumed["path"], first["path"]);
    assert_eq!(fixture.status(&first_folder)["session"], "session-a");

    let latecomer = new_for(&fixture, "Lobby", "session-c");
    assert_eq!(latecomer["name"], "Lobby 3");
}

#[test]
fn new_again_finishes_a_workspace_that_was_cut_off() {
    let fixture = Fixture::new(PORTS);
    std::fs::create_dir_all(fixture.hub.join("target/debug")).unwrap();
    std::fs::write(fixture.hub.join("target/debug/app"), "built").unwrap();
    let workspace = fixture.new_workspace("cut off");
    std::fs::remove_dir_all(workspace.join("target")).unwrap();
    std::fs::remove_file(workspace.join(".envrc.local")).unwrap();

    let again: Value = serde_json::from_str(&stdout(
        &fixture.cw(&fixture.hub, &["new", "cut off", "--json"]),
    ))
    .unwrap();
    assert_eq!(again["created"], false);
    assert_eq!(
        std::fs::read_to_string(workspace.join("target/debug/app")).unwrap(),
        "built"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join(".envrc.local")).unwrap(),
        "export WS_OFFSET=1\n"
    );
}

#[test]
fn configured_root_moves_only_new_workspaces_and_cleanup_handles_both_paths() {
    let fixture = Fixture::new("");
    let old = new_for(&fixture, "Lobby", "session-a");
    let old_path = PathBuf::from(old["path"].as_str().unwrap());
    std::fs::write(
        fixture.hub.join(".devcli.toml"),
        "[workspace]\nroot = \"../.worktrees\"\n",
    )
    .unwrap();

    let reused = new_for(&fixture, "Lobby", "session-a");
    assert_eq!(reused["path"], old["path"]);
    assert_eq!(reused["created"], false);
    assert_success(&fixture.cw(&old_path, &["remove"]));

    let new = new_for(&fixture, "Lobby", "session-b");
    let new_path = fixture.hub.with_file_name(".worktrees").join("Hub/lobby-2");
    assert_eq!(new["path"], new_path.to_string_lossy().as_ref());
    assert_eq!(new["branch"], "cw/lobby-2");
    assert_eq!(new_for(&fixture, "Lobby", "session-a")["path"], old["path"]);

    std::fs::write(new_path.join("output.log"), "keep this\n").unwrap();
    let leftover = new_path.with_file_name(".lobby-2.cw-removed-1");
    let unrelated = new_path.with_file_name(".other.cw-removed-1");
    std::fs::create_dir(&leftover).unwrap();
    std::fs::create_dir(&unrelated).unwrap();
    let cleaned = fixture.cw(&fixture.hub, &["cleanup"]);
    assert_success(&cleaned);
    assert!(!old_path.exists());
    assert!(!new_path.exists());
    assert!(wait_until_gone(&leftover));
    assert!(unrelated.is_dir());
    let archive = fixture.home.join("state/cw/archive/Hub-lobby-2");
    assert!(std::fs::read_dir(archive).unwrap().flatten().any(|entry| {
        std::fs::read_to_string(entry.path().join("output.log")).unwrap() == "keep this\n"
    }));
}

#[test]
fn landing_view_skips_edits_and_distance_and_stops_at_the_first_matching_patch() {
    let fixture = Fixture::new("");
    let first = fixture.new_workspace("first");
    let second = fixture.new_workspace("second");
    commit_file(&fixture, &first, "a", "one", "first");
    commit_file(&fixture, &first, "b", "two", "second");
    assert_success(&fixture.cw(&first, &["hold", "testing"]));
    std::fs::write(second.join("untracked"), "work").unwrap();
    std::fs::write(second.join("shared.txt"), "changed").unwrap();
    fixture.check_landing_view();
    assert_code(&fixture.cw(&fixture.hub, &["list", "--landing"]), 2);

    let trace = fixture.home.join("trace");
    let mut list = Command::new(env!("CARGO_BIN_EXE_cw"));
    fixture.env(&mut list);
    let output = list
        .args(["list", "--all", "--json", "--landing"])
        .current_dir(&fixture.home)
        .env("GIT_TRACE2_EVENT", &trace)
        .output()
        .unwrap();
    assert_success(&output);
    let calls: Vec<Value> = std::fs::read_to_string(trace)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["event"] == "start")
        .map(|row| row["argv"].clone())
        .collect();
    let count = |name: &str| calls.iter().filter(|args| args[1] == name).count();
    assert_eq!(count("status"), 0);
    assert_eq!(count("rev-list"), 0);
    assert_eq!(count("patch-id"), 1);
    assert_eq!(count("rev-parse"), 2);
}

#[test]
fn list_all_covers_every_hub_cw_has_seen() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("listed");
    let output = fixture.cw(&fixture.home, &["list", "--all", "--json"]);
    assert_success(&output);
    let listed: Value = serde_json::from_str(&stdout(&output)).unwrap();
    let entries = listed.as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["path"], workspace.to_string_lossy().as_ref());
    assert_eq!(entries[0]["hub"], fixture.hub.to_string_lossy().as_ref());
    assert_eq!(entries[0]["name"], "listed");
}

#[test]
fn a_missing_base_keeps_the_workspace_and_does_not_hide_its_neighbors() {
    let fixture = Fixture::new("");
    fixture.git(&fixture.hub, &["push", "origin", "HEAD:trial"]);
    let made = fixture.cw(&fixture.hub, &["new", "work", "--base", "trial"]);
    assert_success(&made);
    let work = PathBuf::from(stdout(&made).trim());
    let neighbor = fixture.new_workspace("neighbor");
    commit_file(&fixture, &work, "a", "one", "first");
    commit_file(&fixture, &work, "b", "two", "second");
    assert_success(&fixture.cw(&work, &["hold", "waiting"]));
    fixture.git(&fixture.hub, &["push", "origin", "--delete", "trial"]);

    let output = fixture.cw(&fixture.home, &["list", "--all", "--json"]);
    assert_success(&output);
    let listed: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 2);
    let report = fixture.status(&work);
    assert_eq!(listed[0], report);
    fixture.check_landing_view();
    assert_eq!(report["missing_base"], "origin/trial is gone");
    assert_eq!(report["land_hold"], "waiting");
    assert_eq!(report["unlanded"].as_array().unwrap().len(), 2);
    assert_eq!(report["unlanded"][0]["subject"], "second");
    assert_eq!(report["unlanded"][1]["subject"], "first");
    assert_eq!(listed[1], fixture.status(&neighbor));
    assert!(listed[1]["missing_base"].is_null());
    let text = fixture.cw(&fixture.hub, &["list"]);
    assert_success(&text);
    assert!(stdout(&text).contains("origin/trial is gone"));
    let cleanup = fixture.cw(&fixture.hub, &["cleanup"]);
    assert_success(&cleanup);
    assert!(stdout(&cleanup).contains("origin/trial is gone"));
    assert!(work.is_dir());
    assert!(!neighbor.exists());
}

#[test]
fn work_whose_base_was_deleted_can_be_held_and_released() {
    let fixture = Fixture::new("");
    fixture.git(&fixture.hub, &["push", "origin", "HEAD:trial"]);
    let made = fixture.cw(&fixture.hub, &["new", "work", "--base", "trial"]);
    assert_success(&made);
    let work = PathBuf::from(stdout(&made).trim());
    commit_file(&fixture, &work, "a", "one", "first");
    fixture.git(&fixture.hub, &["push", "origin", "--delete", "trial"]);

    assert_success(&fixture.cw(&work, &["hold", "a finished trial"]));
    assert_eq!(fixture.status(&work)["land_hold"], "a finished trial");
    fixture.check_landing_view();
    let land = fixture.cw(&work, &["land"]);
    assert!(!land.status.success());
    let refusal = stdout(&land) + &String::from_utf8_lossy(&land.stderr);
    assert!(refusal.contains("held for: a finished trial"), "{refusal}");

    let remove = fixture.cw(&fixture.hub, &["remove", "work"]);
    assert_code(&remove, 3);
    assert!(work.is_dir());

    assert_success(&fixture.cw(&work, &["unhold"]));
    assert!(fixture.status(&work)["land_hold"].is_null());
    let land = fixture.cw(&work, &["land"]);
    assert!(!land.status.success());
    let refusal = stdout(&land) + &String::from_utf8_lossy(&land.stderr);
    assert!(refusal.contains("origin/trial"), "{refusal}");
}

#[test]
fn discarded_work_is_saved_with_its_reason_and_can_be_found() {
    let fixture = Fixture::new("");
    let trial = fixture.new_workspace("Old trial");
    commit_file(&fixture, &trial, "a", "one", "first");
    commit_file(&fixture, &trial, "b", "two", "second");
    let tip = fixture.git(&trial, &["rev-parse", "HEAD"]);
    let discard = ["remove", "--discard", "Old trial", "--because"];
    let because = |reason| [&discard[..], &[reason]].concat();

    assert_code(&fixture.cw(&fixture.hub, &discard[..3]), 2);
    assert_code(&fixture.cw(&fixture.hub, &because(" ")), 2);
    let nameless = ["remove", "--discard", "--because", "over"];
    assert_code(&fixture.cw(&trial, &nameless), 2);
    let neighbor = fixture.new_workspace("neighbor");
    let both = [&because("over")[..], &["neighbor"]].concat();
    assert_code(&fixture.cw(&fixture.hub, &both), 2);

    std::fs::write(trial.join("a"), "edited").unwrap();
    assert_code(&fixture.cw(&fixture.hub, &because("over")), 3);
    std::fs::write(trial.join("a"), "one").unwrap();
    let from_inside = fixture.cw(&trial, &because("over"));
    assert_code(&from_inside, 3);
    assert!(stdout(&from_inside).contains("in use by"));
    let rehearsal = [&because("over")[..], &["--dry-run"]].concat();
    let rehearsed = fixture.cw(&fixture.hub, &rehearsal);
    assert_success(&rehearsed);
    assert!(stdout(&rehearsed).contains("second"));
    assert!(trial.is_dir() && neighbor.is_dir());
    let listed = fixture.cw(&fixture.hub, &["list", "--discarded", "--json"]);
    assert_eq!(stdout(&listed).trim(), "[]");

    let gone = fixture.cw(&fixture.hub, &because("the trial\n\nis over"));
    assert_success(&gone);
    assert!(stdout(&gone).contains("first") && stdout(&gone).contains("second"));
    assert!(!trial.exists());
    assert_eq!(fixture.saved("old-trial"), ["second"]);
    fixture.git(&fixture.hub, &["cat-file", "-e", &tip]);

    let listed = fixture.cw(&fixture.home, &["list", "--all", "--discarded", "--json"]);
    assert_success(&listed);
    let found: Value = serde_json::from_str(&stdout(&listed)).unwrap();
    assert_eq!(found.as_array().unwrap().len(), 1);
    assert_eq!(found[0]["workspace"], "old-trial");
    assert_eq!(found[0]["reason"], "the trial is over");
    assert_eq!(found[0]["commits"][0]["sha"], tip.as_str());
    assert_eq!(found[0]["commits"][1]["subject"], "first");
    let text = fixture.cw(&fixture.hub, &["list", "--discarded"]);
    assert!(stdout(&text).contains("the trial is over"));
    assert!(stdout(&fixture.cw(&fixture.hub, &["list"])).contains("1 discarded"));
    let workspaces = fixture.cw(&fixture.hub, &["list", "--json"]);
    let workspaces: Value = serde_json::from_str(&stdout(&workspaces)).unwrap();
    assert_eq!(workspaces.as_array().unwrap().len(), 1);
}

#[test]
fn a_discard_killed_partway_leaves_no_record() {
    let fixture = Fixture::new("");
    let trial = fixture.new_workspace("trial");
    commit_file(&fixture, &trial, "a", "one", "first");
    let gone = ["remove", "--discard", "trial", "--because", "over"];
    let killed = fixture.cw_with_git(
        &fixture.hub,
        &gone,
        "worktree remove",
        "kill -9 $PPID; exit",
    );
    assert_eq!(killed.status.code(), None);
    let discarded = || stdout(&fixture.cw(&fixture.hub, &["list", "--discarded"]));
    assert!(discarded().contains("over"));

    fixture.new_workspace("trial");
    assert_eq!(discarded(), "");
    assert_eq!(fixture.git(&trial, &["log", "-1", "--format=%s"]), "first");
}

#[test]
fn discarding_the_same_name_again_keeps_the_earlier_record() {
    let fixture = Fixture::new("");
    for reason in ["over", "over again"] {
        fixture.new_workspace("trial");
        let gone = ["remove", "--discard", "trial", "--because", reason];
        assert_success(&fixture.cw(&fixture.hub, &gone));
    }
    let trial = fixture.new_workspace("trial");
    let last = ["remove", "--discard", "trial", "--because", "cut off"];
    let killed = fixture.cw_with_git(
        &fixture.hub,
        &last,
        "worktree remove",
        "kill -9 $PPID; exit",
    );
    assert_eq!(killed.status.code(), None);
    fixture.new_workspace("trial");
    assert!(trial.is_dir());

    let listed = fixture.cw(&fixture.hub, &["list", "--discarded", "--json"]);
    let found: Vec<Value> = serde_json::from_slice(&listed.stdout).unwrap();
    let mut reasons: Vec<&str> = found
        .iter()
        .map(|record| record["reason"].as_str().unwrap())
        .collect();
    reasons.sort_unstable();
    assert_eq!(reasons, ["over", "over again"]);
}

#[test]
fn a_discard_records_commits_with_odd_or_empty_subjects() {
    let fixture = Fixture::new("");
    let odd = fixture.new_workspace("odd");
    commit_file(&fixture, &odd, "a", "one", "a\u{1e}b\u{1f}c");
    let empty = fixture.new_workspace("empty");
    let nameless = [
        "commit",
        "--quiet",
        "--allow-empty",
        "--allow-empty-message",
        "-m",
        "",
    ];
    fixture.git(&empty, &nameless);
    let tip = fixture.git(&empty, &["rev-parse", "HEAD"]);
    for name in ["odd", "empty"] {
        let gone = ["remove", "--discard", name, "--because", name];
        assert_success(&fixture.cw(&fixture.hub, &gone));
    }
    let listed = fixture.cw(&fixture.hub, &["list", "--discarded", "--json"]);
    assert_success(&listed);
    let found: Vec<Value> = serde_json::from_slice(&listed.stdout).unwrap();
    let commit = |name: &str| {
        let record = found.iter().find(|record| record["reason"] == name);
        record.unwrap()["commits"][0].clone()
    };
    assert_eq!(commit("odd")["subject"], "a\u{1e}b\u{1f}c");
    assert_eq!(commit("empty")["subject"], "");
    assert_eq!(commit("empty")["sha"], tip.as_str());
}

#[test]
fn a_trial_whose_base_was_deleted_can_be_discarded() {
    let fixture = Fixture::new("");
    fixture.git(&fixture.hub, &["push", "origin", "HEAD:trial"]);
    let made = fixture.cw(&fixture.hub, &["new", "work", "--base", "trial"]);
    assert_success(&made);
    let work = PathBuf::from(stdout(&made).trim());
    commit_file(&fixture, &work, "a", "one", "first");
    fixture.git(&fixture.hub, &["push", "origin", "--delete", "trial"]);

    let gone = ["remove", "--discard", "work", "--because", "over"];
    assert_success(&fixture.cw(&fixture.hub, &gone));
    assert!(!work.exists());
    assert_eq!(fixture.saved("work"), ["first"]);
}

#[test]
fn a_discard_keeps_new_edits_and_saves_new_commits() {
    let fixture = Fixture::new("");
    let trial = fixture.new_workspace("trial");
    commit_file(&fixture, &trial, "a", "one", "first");
    let gone = ["remove", "--discard", "trial", "--because", "over"];
    let moved = fixture.hub.with_file_name(".Hub-trial.cw-removing");
    let edit = format!("echo late >> '{}/a'", moved.display());
    let during = "ls-files --others";
    assert_code(&fixture.cw_with_git(&fixture.hub, &gone, during, &edit), 3);
    assert!(trial.is_dir());
    let listed = fixture.cw(&fixture.hub, &["list", "--discarded", "--json"]);
    assert_eq!(stdout(&listed).trim(), "[]");

    std::fs::write(trial.join("a"), "one").unwrap();
    std::fs::remove_file(fixture.home.join("shim-ran")).unwrap();
    let commit = format!(
        "git -C '{0}' update-ref refs/heads/cw/trial \"$(git -C '{0}' commit-tree -m late -p cw/trial 'cw/trial^{{tree}}')\"",
        fixture.hub.display()
    );
    assert_success(&fixture.cw_with_git(&fixture.hub, &gone, during, &commit));
    assert!(!trial.exists());
    assert!(fixture.saved("trial").contains(&"late".to_string()));
}

#[test]
fn signed_commits_are_not_mistaken_for_more_commits() {
    let fixture = Fixture::new("");
    let work = fixture.new_workspace("signed");
    let key = fixture.home.join("signing-key");
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .status()
        .unwrap();
    assert!(made.success());
    let key = key.to_string_lossy();
    for (name, value) in [
        ("log.showSignature", "true"),
        ("gpg.format", "ssh"),
        ("user.signingKey", &*key),
        ("commit.gpgSign", "true"),
    ] {
        fixture.git(&fixture.hub, &["config", name, value]);
    }
    commit_file(&fixture, &work, "a", "one", "first");
    let head = fixture.git(&work, &["rev-parse", "HEAD"]);
    assert_success(&fixture.cw(&work, &["hold", "waiting"]));
    let report = fixture.status(&work);
    assert_eq!(report["unlanded"].as_array().unwrap().len(), 1);
    assert_eq!(report["unlanded"][0]["sha"], head.as_str());
    assert_eq!(report["land_hold"], "waiting");
}

#[test]
fn a_missing_base_keeps_even_a_workspace_with_no_local_commits() {
    let fixture = Fixture::new("");
    let work = fixture.new_workspace("work");
    fixture.git(
        &fixture.hub,
        &["update-ref", "-d", "refs/remotes/origin/master"],
    );
    let report = fixture.status(&work);
    fixture.check_landing_view();
    assert_eq!(
        report["unlanded"][0]["sha"],
        fixture.git(&work, &["rev-parse", "HEAD"])
    );
    let remove = fixture.cw(&fixture.hub, &["remove", "work"]);
    assert_code(&remove, 3);
    assert!(stdout(&remove).contains("origin/master is gone"));
    assert!(work.is_dir());
}

fn delete_files_keeping_directories(folder: &Path) {
    for entry in std::fs::read_dir(folder).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            delete_files_keeping_directories(&path);
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn list_all_skips_a_hub_whose_git_folder_was_emptied() {
    let fixture = Fixture::new("");
    let gutted_workspace = fixture.new_workspace("gutted");
    let other_hub = fixture.hub.with_file_name("Other");
    fixture.git(
        &fixture.home,
        &[
            "clone",
            "--quiet",
            &fixture.origin.to_string_lossy(),
            &other_hub.to_string_lossy(),
        ],
    );
    let output = fixture.cw(&other_hub, &["new", "kept"]);
    assert_success(&output);
    let kept_workspace = PathBuf::from(stdout(&output).trim());
    fixture.git(
        &other_hub,
        &["update-ref", "-d", "refs/remotes/origin/master"],
    );
    fixture.check_landing_view();
    delete_files_keeping_directories(&fixture.hub.join(".git"));

    let output = fixture.cw(&fixture.home, &["list", "--all", "--json"]);
    assert_success(&output);
    let listed: Value = serde_json::from_str(&stdout(&output)).unwrap();
    let paths: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, [kept_workspace.to_string_lossy().as_ref()]);
    assert!(gutted_workspace.is_dir());
}

#[test]
fn land_outside_a_workspace_explains_itself() {
    let fixture = Fixture::new("");
    let output = fixture.cw(&fixture.hub, &["land"]);
    assert_code(&output, 2);
    assert!(String::from_utf8_lossy(&output.stderr).contains("runs inside a workspace"));
}

#[test]
fn a_pre_commit_hook_that_rewrites_a_new_file_still_lands() {
    let fixture = Fixture::new("");
    let hooks = fixture.hub.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    std::fs::write(
        &hook,
        "#!/bin/sh\nprintf 'a, formatted\\n' > a.txt\ngit add a.txt\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let workspace = fixture.new_workspace("formatted");
    std::fs::write(workspace.join("a.txt"), "a\n").unwrap();

    assert_success(&fixture.cw(&workspace, &["land", "-m", "add a", "a.txt"]));
    assert_eq!(fixture.origin_subjects(), ["add a", "start"]);
    assert_eq!(fixture.git(&workspace, &["status", "--porcelain"]), "");
}

#[test]
fn hold_names_the_exact_commits_and_unhold_does_not_land() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("held");
    assert_code(&fixture.cw(&workspace, &["hold", "wait for review"]), 2);
    assert_code(&fixture.cw(&fixture.hub, &["hold", "wait for review"]), 2);
    fixture.git(&workspace, &["commit", "--allow-empty", "-m", "prototype"]);
    assert_code(&fixture.cw(&workspace, &["hold", " "]), 2);
    assert_success(&fixture.cw(&workspace, &["hold", "wait for review"]));
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait for review");
    assert!(stdout(&fixture.cw(&workspace, &["status"])).contains("land held: wait for review"));
    let listed = fixture.cw(&fixture.hub, &["list", "--all", "--json"]);
    assert_success(&listed);
    let listed: Value = serde_json::from_str(&stdout(&listed)).unwrap();
    assert_eq!(listed[0]["land_hold"], "wait for review");

    fixture.git(&workspace, &["commit", "--allow-empty", "-m", "unreviewed"]);
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait for review");
    assert_success(&fixture.cw(&workspace, &["hold", "wait for both changes"]));
    assert_eq!(
        fixture.status(&workspace)["land_hold"],
        "wait for both changes"
    );
    assert_success(&fixture.cw(&workspace, &["unhold"]));
    assert!(fixture.status(&workspace)["land_hold"].is_null());
    assert_eq!(fixture.origin_subjects(), ["start"]);
}

#[test]
fn syncing_preserves_replayed_held_commits_and_landing_clears_the_hold() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("held");
    std::fs::write(workspace.join("prototype.txt"), "first pass\n").unwrap();
    fixture.git(&workspace, &["add", "prototype.txt"]);
    fixture.git(&workspace, &["commit", "-m", "prototype"]);
    assert_success(&fixture.cw(&workspace, &["hold", "wait for review"]));

    fixture.push_from_elsewhere("upstream.txt", "change\n", "another change");
    assert_success(&fixture.cw(&workspace, &["sync"]));
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait for review");

    assert_code(&fixture.cw(&workspace, &["land"]), 1);
    assert_success(&fixture.cw(&workspace, &["unhold"]));
    assert_success(&fixture.cw(&workspace, &["land"]));
    assert!(fixture.status(&workspace)["land_hold"].is_null());
    fixture.git(&workspace, &["commit", "--allow-empty", "-m", "new work"]);
    assert!(fixture.status(&workspace)["land_hold"].is_null());
    assert_eq!(
        fixture.origin_subjects(),
        ["prototype", "another change", "start"]
    );
}

#[test]
fn a_hold_expires_when_sync_finds_the_change_already_landed() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("held");
    std::fs::write(workspace.join("prototype.txt"), "same patch\n").unwrap();
    fixture.git(&workspace, &["add", "prototype.txt"]);
    fixture.git(&workspace, &["commit", "-m", "prototype"]);
    assert_success(&fixture.cw(&workspace, &["hold", "wait for review"]));

    fixture.push_from_elsewhere("prototype.txt", "same patch\n", "same change");
    assert_success(&fixture.cw(&workspace, &["sync"]));
    assert!(fixture.status(&workspace)["land_hold"].is_null());
    fixture.git(
        &workspace,
        &["commit", "--allow-empty", "-m", "different work"],
    );
    assert!(fixture.status(&workspace)["land_hold"].is_null());
}

#[test]
fn a_reworded_held_commit_stays_held() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("reworded");
    commit_file(
        &fixture,
        &workspace,
        "demo.txt",
        "scaffold\n",
        "demo scaffold",
    );
    assert_success(&fixture.cw(&workspace, &["hold", "wait for the demo"]));
    fixture.git(
        &workspace,
        &["commit", "--amend", "-m", "reworded scaffold"],
    );
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait for the demo");
}

#[test]
fn a_held_commit_rebased_by_git_stays_held() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("rebased");
    commit_file(
        &fixture,
        &workspace,
        "demo.txt",
        "scaffold\n",
        "demo scaffold",
    );
    assert_success(&fixture.cw(&workspace, &["hold", "wait for the demo"]));
    fixture.push_from_elsewhere("upstream.txt", "change\n", "another change");
    fixture.git(&workspace, &["fetch", "--quiet", "origin"]);
    fixture.git(&workspace, &["rebase", "--quiet", "origin/master"]);
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait for the demo");
}

#[test]
fn land_refuses_when_the_hold_matches_no_commit_and_names_what_it_recorded() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("stale");
    commit_file(
        &fixture,
        &workspace,
        "demo.txt",
        "scaffold\n",
        "demo scaffold",
    );
    assert_success(&fixture.cw(&workspace, &["hold", "wait for the demo"]));
    std::fs::write(workspace.join("demo.txt"), "changed scaffold\n").unwrap();
    fixture.git(
        &workspace,
        &["commit", "--quiet", "-a", "--amend", "-m", "demo scaffold"],
    );
    fixture.check_landing_view();
    let refused = fixture.cw(&workspace, &["land"]);
    assert_code(&refused, 1);
    let printed = stdout(&refused);
    assert!(printed.contains("wait for the demo"), "{printed}");
    assert!(printed.contains("demo scaffold"), "{printed}");
    assert_eq!(fixture.origin_subjects(), ["start"]);
}

#[test]
fn commits_added_on_top_of_held_ones_keep_them_held_and_land_refuses_naming_them() {
    let fixture = Fixture::new("");
    let workspace = fixture.new_workspace("added");
    commit_file(
        &fixture,
        &workspace,
        "demo.txt",
        "scaffold\n",
        "demo scaffold",
    );
    assert_success(&fixture.cw(&workspace, &["hold", "wait for the demo"]));
    commit_file(&fixture, &workspace, "band.txt", "band\n", "band work");
    assert_eq!(fixture.status(&workspace)["land_hold"], "wait for the demo");
    fixture.check_landing_view();
    let refused = fixture.cw(&workspace, &["land"]);
    assert_code(&refused, 1);
    let printed = stdout(&refused);
    assert!(printed.contains("demo scaffold"), "{printed}");
    assert!(!printed.contains("band work"), "{printed}");
    assert_eq!(fixture.origin_subjects(), ["start"]);
}
