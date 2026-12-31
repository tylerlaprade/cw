# Commands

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

`-C <dir>` runs any command as if cw started there, as with git. The folder you
give `cw restore` is the exception: it's read from where you are. Exit codes:
0 done, 1 a land or sync that failed, 2 a usage or setup error, 3 a workspace
that remove kept.
