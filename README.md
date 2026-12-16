# gitter

Keeps many git projects in sync with each of their remotes, for someone
who works on more than one machine and uses the remotes to carry the work
between them.

**Status: early.** The configuration, the inventory of projects and the
`scan` / `add` / `list` commands are there. The sync engine and the TUI
are not yet.

## Configuration

One TOML file, `~/.config/gitter/config.toml` (or `--config FILE`). It
lists every project; nothing about whose they are or where they are
hosted is built in.

```toml
# Files merged under this one, table by table: a list shared between
# machines, and here only what differs on this one.
include = ["~/dotfiles/gitter-projects.toml"]

[settings]
stale_after = "6h"      # a fetch older than this is shown as stale
jobs_per_host = 4
on_diverged = "ask"     # ask | rebase | merge
key_lifetime = "1h"     # a key unlocked here stays in the agent this long; "0" for no limit

# The columns, in this order: a label, and the hosts whose remotes it holds.
[host.forge]
match = ["example.com", "ssh.example.com"]

[host.work]
match = ["git.example.org"]
note = "VPN"            # shown when the host cannot be reached

# One table per project. Only `path` is required.
[project.foo]
path = "~/src/foo"

[project.bar]
path = "~/src/bar"
group = "tools"                 # the heading it is listed under
url = "git@example.com:alice/bar.git"   # where to clone it from if it is not here
remote.backup = "mirror"        # sync | mirror | ignore, by remote name
branches = ["main"]             # default: every branch that follows a remote
hold = true                     # left out when everything is pushed
hidden = true                   # kept in sync, but off the list
skip = true                     # not wanted on this machine
```

- A project's remotes are read from its repository. The file names one
  only to give it another role than the default: the remote the checked
  out branch follows (or the only remote) is `sync`, any other `mirror`.
- A remote on a host no `[host.*]` table matches gets a column of its
  own, under the host's name.
- A key the program does not know is an error.
- A list in a later file replaces the list in an earlier one.

## Commands

```
gitter list [--all]
gitter scan DIR... [--owner NAME]... [--author TEXT]... [--depth N]
gitter add [DIR] [--name NAME] [--group GROUP] [--hidden]
```

`scan` prints `[project.*]` tables for the repositories under the
directories that the configuration does not have yet, so its output can
be appended to the file:

```
gitter scan ~/src --owner alice >> ~/.config/gitter/config.toml
```

With `--owner`, only repositories that have a remote owned by that name
(`alice`, `team/sub`, `example.com/alice`). A repository where fewer than
half of the commits are by `--author` (default: git's `user.name`) is
written `hidden = true`: a fork, most likely. Submodules and repositories
inside other repositories are not listed.

`add` appends the repository of the current directory. Neither command
rewrites what the file already has.

## License

GPL-3.0-or-later; see [LICENSE](LICENSE).
