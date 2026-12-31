# cw

Run several coding agents on one repository without them getting in each
other's way. cw gives each one its own folder and branch, and puts each finished
commit on your main branch right away.

When agents share a folder, one agent's half-finished edit breaks another's
build. When each has its own branch, they drift apart and you're left merging.
With cw, each agent works in its own
[git worktree](https://git-scm.com/docs/git-worktree). `cw land` commits its
work, rebases it onto the latest main branch, runs your checks and pushes.

It works with any agent, or none: everything is a command you can run yourself.

## Install

You need [git](https://git-scm.com/downloads) 2.54 or later and
[Rust](https://rustup.rs), on macOS or Linux.

```sh
cargo install --git https://github.com/tylerlaprade/cw
```

`cw` on crates.io is a different program.

## Try it

Your repository needs a remote named `origin` that you can push to. `cw land`
pushes straight to its main branch, without a pull request.

```sh
cd ~/code/my-app
cd "$(cw new "Fix login")"      # makes ~/code/my-app-fix-login
claude                          # or any other agent, or your editor
```

When a piece of work is ready, you or the agent can land it from that folder:

```sh
cw land -m "Accept emails with a plus sign" src/login.rs
```

Then:

```sh
cw sync      # bring in what the others have landed
cw list      # see every workspace, and what hasn't landed yet
cw remove    # delete this workspace
```

`cw remove` keeps the workspace if it has uncommitted edits, commits that
haven't landed, or a program still running in it. When an agent removes its own
workspace, the agent and the programs it started don't count.

To have your agents land their own work, tell them in `AGENTS.md` or
`CLAUDE.md`: "Commit with `cw land -m <message> <paths>`."

## Set up your project

cw works without any settings. Two are worth adding, in a file named
`.devcli.toml` at the top of your repository:

```toml
[warm]
clone = ["target", "node_modules"]

[land]
gate = "cargo test"
```

- **`clone`** copies your build folders into each new workspace, so its first
  build doesn't start from nothing. On macOS, and on Linux file systems that
  support it, the copies take almost no time or disk space until files change.
- **`gate`** is the command that must pass before anything lands. Commit
  `.devcli.toml` and push it before you rely on this, because `cw land` reads
  the gate from the main branch.

cw also copies your untracked `.env` files into each workspace.
[All the settings](docs/configuration.md)

## Good to know

- Name every file you changed when you run `cw land`. It stops if the workspace
  has other uncommitted edits, so that your checks run on exactly what lands.
- If two agents land at once, the second one waits, rebases and runs the checks
  again on the combined code before it pushes.
- If a rebase conflicts, git stops as usual. Fix the files, `git add` them and
  run `cw land` with nothing after it.
- To commit something that shouldn't land yet, use `git commit`, then
  `cw hold "waiting for review"`. It won't land until you run `cw unhold`.
- `cw remove` never loses a commit made in the workspace. It doesn't protect
  commits in a different repository's worktree kept in an ignored folder there,
  unless they're on a branch.

## More

- [How landing and syncing work](docs/landing.md)
- [What's in a workspace, and what happens when you remove it](docs/workspaces.md)
- [Configuration](docs/configuration.md)
- [Every command](docs/commands.md)

## License

[MIT](LICENSE)
