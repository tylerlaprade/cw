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

`cw remove` never loses a commit. Before it deletes a workspace, it saves every
commit made there that `origin/<base>` doesn't have, including ones you amended
or left behind on a detached HEAD, under `refs/cw/removed/<workspace>/`. When
you make the workspace again, `cw new` and `cw restore` list what was saved.
`git cherry-pick <commit>` brings one back. cw never deletes these refs. When
you no longer want one, `git update-ref -d refs/cw/removed/<workspace>/<commit>`
does.

It keeps the whole workspace, and says why, when there are:

- uncommitted edits, even in files you told git to overlook with
  `--assume-unchanged` or `--skip-worktree`
- commits that haven't landed, on what's checked out or on the workspace's own
  branch
- commits in a submodule that no remote has
- another worktree of the same repository inside it
- a merge, rebase or cherry-pick in progress, or a `git worktree lock`
- programs running inside it

To remove a workspace whose commits will never land, such as a finished trial,
run `cw remove --discard <name> --because "<reason>"`. It saves the commits as
above, prints them, and records the reason. It works even when the base branch
has been deleted. `cw list --discarded` shows everything you discarded, with the
reason, the date and each commit. The rest of the list above still keeps the
workspace, and here any program running inside it counts, even the agent that
asked, so a session can't discard the workspace it's working in. cw can't see a
session whose programs all run somewhere else. Each entry
ends with the ref it's recorded in, which `git update-ref -d <ref>` drops.

If any of that starts while `cw remove` is running, it puts the workspace back.
If `cw remove` itself is killed, the next `cw new`, `cw restore`, `cw remove` or
`cw cleanup` in the project does.

When an agent runs it from inside the workspace, as its own exit hook does, the
agent and the programs it started don't count; a server you left running from
your shell does. So does a program in another tmux, screen or Zellij pane, even
one started inside the workspace. A shell (zsh, bash, sh or fish) or one of
those three left idle in a finished session's tab never counts. On a Mac, cw
sees every user's programs, root's included. On Linux it sees only yours, unless
you run it as root.

It also moves the files git ignores into
`~/.local/state/cw/archive/<folder>/<UTC time>/` and prints where: logs,
notes, a local database, anything a session made that git doesn't track.
It skips only what can be made again: the `[warm] clone` paths, env files and
`[[env.inject]]` files you haven't edited, and the paths in
`[remove] rebuildable`. Then it deletes the worktree and its branch, never
anything outside them.
