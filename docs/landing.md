# Landing and syncing

## Landing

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
change a script. Use `git show` to read the script from `CW_LAND_BASE`, as in
the [example configuration](configuration.md). Read every file the script
sources from the same commit too.

Gates run side by side, but lands push in turn. To push, a land takes the
repository's land lock, `cw-land.lock` in the git folder that every workspace
and the main checkout share, and waits while another land holds it, naming
that land. Holding it, the land fetches; if origin is still the commit its
gate passed on, it pushes. If someone else landed first, it rebases and runs
the gate again before it pushes, still holding the lock, so no other land
here can push in between. Only a push made without cw, or from another clone or
machine, can beat it then, and it repeats for each one until its push goes through. A failed gate, a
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
them, and run `cw land` with nothing after it. A failed land is recorded, and
`cw status --json` shows it as `land_error` until a land succeeds.

## Holding commits back

When someone needs to try or approve the current commits before they land,
run `cw hold "waiting for a playtest"`. The hold appears in status and list
as `land_hold` while any recorded commit is unlanded, follows those commits
through rewording, rebasing and `cw sync`, and makes `cw land` refuse, naming
them, until `cw unhold`. Run `cw hold` again to include new commits.
`cw unhold` releases the hold, and a successful `cw land` clears it.

You can hold work whose base branch has been deleted. cw then counts every
commit that isn't on any of origin's branches as unlanded, or just the newest
one if they all are.

## Syncing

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
