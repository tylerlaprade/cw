# cw

cw gives each coding-agent session its own git worktree with a warm build
folder and its own port band. Every commit lands
on the base branch at once: cw rebases it onto origin, runs the repository's
quick gate, and pushes, so no session drifts and no session's unfinished edits
reach another's build.

## Install

```sh
cargo install --path .
```

## A session's life

```sh
folder=$(cw -C ~/Code/Project new "Lobby design")   # make or reuse ~/Code/Project-lobby-design
cd "$folder"                                        # start the agent here
# ... edit ...
cw land -m "Center the lobby title" lobby/title.rs  # commit, rebase, gate, push
cw sync                                             # pick up others' landings between commits
cw remove                                           # when the session ends; kept if anything is unlanded
```

An agent launcher passes the session's id, `cw new <name> --session <id>`, and
the workspace records it. That session always gets the same folder back, and
after the workspace was removed cw makes it again there from the base branch,
so a resumed session finds its folder and its transcripts where it left them.
A different session given the same name never inherits it, or whatever it
left unlanded: it gets a fresh workspace, `<name> 2`, `<name> 3` and so on.
Without `--session`, the name alone picks the workspace. Every `cw new` also
finishes any setup a cut-off run left undone. `cw restore <folder>` makes a
removed workspace again from the folder path alone, for a tool that only knows
a dead session's working folder.

`cw new patch --base release/v1` starts the workspace at `origin/release/v1`
and saves `release/v1` as its base for sync and land. This overrides
`[workspace] base_branch` for that workspace alone. When reusing a workspace,
omit `--base` to keep its saved base. Naming a different base fails.

## Commands

```
cw new <name> [--session <id>] [--base <branch>] [--json]
                                make the workspace for a session, or reuse it; print its folder
cw restore <folder> [--json]    make a removed workspace again from its old folder
cw land [-m msg | -F file] [<path>...]
                                commit the paths, rebase onto origin/<base>, run the gate, push
cw sync                         bring the tree up to origin/<base> without touching uncommitted edits
cw hold <reason>                record why the current commits are waiting to land
cw unhold                       release a hold without landing
cw status [--json]              this workspace's unlanded commits, uncommitted edits, hold, last failed land
cw list [--all] [--json]        this repository's workspaces, or every workspace cw made on this machine
cw list [--all] --json --landing
                                omit dirty, untracked and behind when checking what remains to land
cw remove [<name>...] [--dry-run]
                                remove workspaces whose work has all landed and that nobody is in
cw cleanup [--dry-run]          remove every workspace remove would remove
cw config                       print the effective configuration
```

`-C <dir>` runs any command as if cw started there, as with git. Exit codes:
0 done, 1 a land or sync that failed, 2 a usage or setup error, 3 a workspace
that remove kept.

## Landing

When someone needs to try or approve the current commits before they land,
run `cw hold "waiting for a playtest"`. The hold appears in status and list
as `land_hold` while any recorded commit is unlanded, follows those commits
through rewording, rebasing and `cw sync`, and makes `cw land` refuse, naming
them, until `cw unhold`. Run `cw hold` again to include new commits.
`cw unhold` releases the hold, and a successful `cw land` clears it.

`cw land` needs a clean tree apart from the paths it is given, so the gate
builds exactly what lands. It commits those paths, fetches origin, rebases onto
`origin/<base>`, runs `[land] gate` with `CW_LAND_BASE` set to the commit it
lands on, and pushes the exact commit the gate checked to `<base>`. If
`HEAD` moves during the gate, the land stops.

Each time it runs the gate, `cw land` reads `[land] gate` from the
`.devcli.toml` committed at `CW_LAND_BASE`, the exact base commit it just
fetched. A change to the gate applies to the next land after it reaches
the base branch. If the base has no file or no gate, cw runs no gate and
warns if the local configuration specifies one. An unreadable or invalid
base configuration stops the land.

The command runs in the workspace, where the commits being checked can
change a script. Use `git show` to read the script from `CW_LAND_BASE`, as
in the example below. Read every file the script sources from the same
commit too.

Gates run side by side, but lands push in turn. To push, a land takes the
repository's land lock, `cw-land.lock` in the git folder that every workspace
and the main checkout share, and waits while another land holds it, naming
that land. Holding it, the land fetches; if origin is still the commit its
gate passed on, it pushes. If someone else landed first, it rebases and runs
the gate again before it pushes, still holding the lock, so no other land
here can push in between. Only a push made without cw can beat it then, and
it repeats for each one until its push goes through. A failed gate, a
conflict or a failed push lets the lock go, as does a killed land, since the
kernel drops the lock with its process. If `origin/<base>` went backward or
its history diverged from `CW_LAND_BASE`, `cw land` exits with status 1
even if the gate passed.

That second run sets `CW_LAND_PASSED` to the commit whose tree just passed,
so a gate can check only what others landed since then: the two lands then
get the checks they would have had landing in the other order. A gate that
ignores it checks the whole land again.

A gate that finds its base stale can exit with status 75. Under the land
lock, cw fetches again and retries only if `origin/<base>` has advanced
to a descendant of `CW_LAND_BASE`. It rebases and runs the gate again
without `CW_LAND_PASSED`. If the base stayed put, went backward or diverged,
`cw land` exits with status 1. Any other nonzero gate status fails immediately.

A conflict stops the rebase where git left it: resolve the files, `git add`
them, and run `cw land` again. A failed land is recorded, and
`cw status --json` shows it as `land_error` until a land succeeds.

`cw sync` fast-forwards when the tree has no unpushed commits, which git does
under uncommitted edits and refuses only when an incoming commit touches an
edited file. With unpushed commits it replays them onto `origin/<base>` and
moves the files the same way, so it also serves a shared main checkout that
several sessions edit at once. It never stashes. It runs the hooks a rebase
would: `post-checkout` from the old commit to `origin/<base>`, then
`post-rewrite` with each replayed commit, so a hook that follows the branch
sees the move. Like `git rebase`, it drops a
commit origin already has: one whose change matches a commit there, one whose
change origin's commits already make in full, and one that origin names as
picked from it (`git cherry-pick -x`). When a commit conflicts in a clean tree,
`cw sync` stops a rebase in the current folder with the whole unpushed series.
Resolve the files, `git add` them, and run `git rebase --continue`;
`git rebase --abort` restores the original branch. The workspace's hold follows
the exact rewritten commits even when Git continues directly. With uncommitted
edits, `cw sync` names the conflict and leaves the tree and branch unchanged.
Finish those edits, then run `cw sync` here again.

## What a workspace is

- A worktree on branch `cw/<slug>`, started from `origin/<base>`. By default
  the folder is `<main checkout>-<slug>`. With `[workspace] root` in the
  main checkout, new worktrees go under `<root>/<main checkout name>/<slug>`.
  Existing workspaces and resumed sessions keep their original paths.
- `cw.json` in the worktree's own git folder holds its name, owning session,
  number, base and last land error. The worktree's `.git` file names that folder, so a hook can
  tell a workspace apart with shell builtins alone.
- A number from 1 to `[workspace] max_count` (99), the lowest free, kept across
  `remove` and `restore`. Write it where the project's tools read it with
  `[[env.inject]]`, such as a port offset.
- The paths in `[warm] clone`, copied from the main checkout with one
  copy-on-write clone (macOS clonefile; `cp --reflink=auto` elsewhere), so a
  multi-gigabyte cargo build folder arrives in seconds and costs no disk until
  files change. cargo's dependencies stay built; the workspace's own crates
  rebuild once, since git gives their sources new times. cw holds cargo's
  build locks in the source while it clones. Never clone a whole checkout
  instead: cargo then calls everything fresh, and binaries keep the old
  checkout's paths.
- Untracked env files from the main checkout (`[env] copy`, by default `.env`,
  `.env.local` and `.claude/settings.local.json`, plus each top-level folder's
  `.env` and `.env.local`), and `direnv allow` for its `.envrc`.
- An entry in `~/.local/state/cw/workspaces.json` (or `$XDG_STATE_HOME/cw`),
  which `restore` and `list --all` read.

`cw remove` keeps a workspace with uncommitted edits, unlanded commits, or a
process working inside it, and says which. Run from inside the workspace, as
a session's own exit hook runs it, the session's processes don't count; a
shell left idle in a finished session's tab never counts. It reads every
process from the kernel, root's included, so a shell running something
another user owns still counts.

Before it removes a workspace, `cw remove` moves the files git ignores into
`~/.local/state/cw/archive/<folder>/<UTC time>/` and prints where: logs,
notes, a local database, anything a session made that git doesn't track.
It skips only what can be made again: the `[warm] clone` paths, files cw
wrote, env files still identical to the main checkout's, and the paths in
`[remove] rebuildable`. Then it deletes the worktree and its branch, never
anything outside them.

## Configuration

An optional `.devcli.toml` at the repository root:

```toml
[workspace]
base_branch = "master"        # default: origin's HEAD, else main, else master
max_count = 99
root = "../.worktrees"        # optional, relative to the main checkout or absolute

[warm]
clone = [".cargo-target", "web-client/node_modules"]

[env]
copy = [".env.local"]         # replaces the default list

[[env.inject]]
file = ".envrc.local"
line = "export WS_OFFSET={n}"  # {n}, {name} and {slug} are filled in

[land]
gate = 'script=$(git show "$CW_LAND_BASE:bin/land-gate") && sh -c "$script"'

[remove]
rebuildable = [".ruff_cache", "__pycache__"]  # a bare name matches that folder anywhere
```

## License

MIT — see [LICENSE](LICENSE).
