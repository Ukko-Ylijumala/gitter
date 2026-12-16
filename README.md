# gitter

Keeps many git projects in sync with each of their remotes, for someone
who works on more than one machine and uses the remotes to carry the work
between them.

**Status: early.** The configuration, the inventory of projects, their
status as of the last fetch, and the `status` / `list` / `scan` / `add`
commands are there. Fetching, syncing and the TUI are not yet.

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
gitter status [--all] [--branches] [--check]
gitter list [--all]
gitter scan DIR... [--owner NAME]... [--author TEXT]... [--depth N]
gitter add [DIR] [--name NAME] [--group GROUP] [--hidden]
```

`status` shows where each project stands, a row a project: the branch
checked out against each remote, under the host the remote is on, and
what is in the work tree.

```
project | branch | local               | forge | work         | fetched  | last commit
--------+--------+---------------------+-------+--------------+----------+------------
foo     | main   | clean               | ok    | ↑12 (mirror) | 2 h ago  | 3 h ago
bar     | topic  | 3 changed, +1 br    | ↑2    | -            | 2 h ago  | 5 min ago
baz     | main   | 1 stashed           | ↑1↓4  | -            | 9 d ago  | 9 d ago
qux     | new    | clean               | absent| -            | never    | 1 d ago
```

- `ok` in sync, `↑n` commits to push, `↓n` to fast-forward, `↑n↓m`
  diverged, `absent` the remote has no such branch, `-` no remote there.
- `local`: paths changed or untracked, stashes, a rebase or merge under
  way, and `+n br`: other branches that are not where the remote they
  are synced with is. `--branches` gives each of those a row of its own.
- The branches kept in sync are those that follow a remote, or the ones
  the configuration names; the branch checked out always is.
- A remote's side is what the last fetch left: `status` asks no remote,
  and `fetched` says how old its answer is.
- `--check` exits with status 2 if any project has work its synced
  remotes lack: changes, stashes, or a branch not in sync. A mirror that
  lags is not counted.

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
