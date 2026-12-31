# Workspaces

## What a workspace is

- A worktree on branch `cw/<slug>`, started from `origin/<base>`. By default
  the folder is `<main checkout>-<slug>`. With `[workspace] root` in the
  main checkout, new worktrees go under `<root>/<main checkout name>/<slug>`.
  Existing workspaces and resumed sessions keep their original paths.
- `cw.json` in the worktree's own git folder holds its name, owning session,
  number, base and last land error. The worktree's `.git` file names that folder, so a hook can
  tell a workspace apart with shell builtins alone.
- A number from 1 to `[workspace] max_count` (99), the lowest free. A
  workspace you make again gets its old number back if it's still free. Write it where the project's tools read it with
  `[[env.inject]]`, such as a port offset.
- The paths in `[warm] clone`, copied from the main checkout, or from
  another workspace if its copy is newer, with one copy-on-write clone (macOS clonefile; `cp --reflink=auto` elsewhere), so a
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

## Which workspace a session gets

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
omit `--base` to keep its saved base. Naming a different base fails. If you
make the workspace again after `cw remove`, with `cw new` or `cw restore`, it
starts from that same base. `cw new` can name a new one then.

## Removing one

`cw remove` keeps a workspace with uncommitted edits, unlanded commits, or a
process working inside it, and says which. Run from inside the workspace, as
a session's own exit hook runs it, the session's processes don't count; a
shell left idle in a finished session's tab never counts, if the shell is zsh, bash, sh or fish. It reads every
process from the kernel, root's included, so a shell running something
another user owns still counts.

Before it removes a workspace, `cw remove` moves the files git ignores into
`~/.local/state/cw/archive/<folder>/<UTC time>/` and prints where: logs,
notes, a local database, anything a session made that git doesn't track.
It skips only what can be made again: the `[warm] clone` paths, files cw
wrote (including any edits you made to a file named in `[[env.inject]]`), env
files still identical to the main checkout's, and the paths in
`[remove] rebuildable`. Then it deletes the worktree and its branch, never
anything outside them.
