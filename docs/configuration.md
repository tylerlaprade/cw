# Configuration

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
