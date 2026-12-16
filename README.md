# gitter

Keeps many git projects in sync with each of their remotes, for someone
who works on more than one machine and uses the remotes to carry the work
between them.

**Status: early.** The configuration, the inventory of projects, their
status, the TUI that shows it, fetching, and the `status` / `fetch` /
`list` / `scan` / `add` commands are there. Syncing (merging and pushing)
is not yet: nothing here changes a branch or a remote.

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
connect_timeout = "5s"  # a host that does not answer in this time is offline
fetch_timeout = "2m"    # one fetch may take this long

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

## The TUI

`gitter` alone opens it: a row a project, a column a host, and in each
cell where the branch checked out stands against the remote there.

```
 gitter  4 projects · 2 need attention · 1 hidden
┌ projects ────────────────────────────────────────────────────────────────┐┌ gamma ──────────────────────┐
│project    branch    local            forge    work    fetched    commit  ││path    ~/src/gamma          │
│gamma      master    +1 br            -        ↓4      1 h ago    9 d ago ││branch  master               │
│── tools ──                                                               ││tree    clean                │
│alpha      main      clean            ok       ↑3 m    1 h ago    2 d ago ││commit  9 d ago              │
│beta       main      2 changed        ↑1       -       1 h ago    1 d ago ││fetched 1 h ago              │
│── libs ──                                                                ││                             │
│epsilon    -         not cloned here  -        -       -          -       ││remotes                      │
└──────────────────────────────────────────────────────────────────────────┘└─────────────────────────────┘
 ? help  q quit  / filter  s sort  ! attention  g groups  a hidden  d detail  r reread      read just now
```

The pane beside the table is the project the cursor is on: its remotes,
and every branch kept in sync against each of them. The repositories are
read again every half a minute, and on `r`.

| key | |
| --- | --- |
| `↑` `↓` `j` `k`, `PgUp` `PgDn`, `Home` `End` | the project |
| `←` `→` `h` `l` | the column; a host's column is the project's remote there |
| `/` | filter: Enter keeps it, Esc drops it |
| `s`, `S` | sort by the column (again turns it round); the order of the configuration |
| `!` | only what needs attention |
| `g` | under the groups, or not |
| `a` | hidden and skipped projects too |
| `d`, `Enter` | the project's pane |
| `r` | read the repositories again |
| `f` | fetch the project's remotes; on a host's column only its remote there |
| `F` | fetch every remote of every project listed |
| `X` | call the fetch under way off |
| `L` | the log; `PgUp` `PgDn` move it while it is open |
| `?`, `F1` | help |
| `q`, `Ctrl-C` | quit |

A word of the filter is looked for in the name, the group, the branch
and the path, and every word must hold. A word may ask one thing instead:
`is:dirty`, `is:stashed`, `is:busy`, `is:ahead`, `is:behind`,
`is:diverged`, `is:absent`, `is:lagging` (a mirror behind the branch),
`is:attention`, `is:clean`, `is:missing`, `is:hidden`, `is:held`;
`g:GROUP`, `h:HOST`, `b:BRANCH`.

A standing is as of the last fetch of its remote, and faint when that is
older than `stale_after`. While a fetch is under way a cell says where its
remote's is: `·` waiting, `⟳` running, `✗` failed. The head of a host's
column is marked `⊘` when the host was not reached and `✗` when it lets
nobody in.

Where the output is not a terminal, `gitter` alone prints what
`gitter status` does.

## Fetching

A fetch asks each host once, before any of its remotes:

- **Whether it is there.** A host that does not answer within
  `connect_timeout` is offline, said once (with the `note` of its
  `[host]` table, such as `VPN`), and its remotes are passed over. That
  is no failure: nothing was wrong with them.
- **Whether it lets you in**, for a remote reached by ssh. If a key needs
  its passphrase, ssh is run once for the host and asks for it: in a
  dialog of the TUI, on the terminal for `gitter fetch`. The key then
  stays in the ssh agent for `key_lifetime`, so the fetches that follow,
  and the next host that takes the same key, ask nothing. ssh picks the
  key: it asks only for the one the host accepts. A host whose key ssh
  does not know is asked about the same way.

Without an ssh agent (`SSH_AUTH_SOCK`), as in a session opened over ssh,
one is started for the run and ends with it, its keys with it.

`--no-prompt` asks nothing: a host that needs an answer is locked, and
its remotes are passed over. A passphrase goes from you to ssh and is
kept nowhere by gitter.

Remotes reached by HTTPS are fetched with whatever git's credential
helper has; nothing is asked for them.

When each remote was last fetched is kept in
`~/.local/state/gitter/state.toml` (under `XDG_STATE_HOME` if set). git
itself remembers one such time for a whole repository.

## Commands

```
gitter status [--all] [--branches] [--check]
gitter fetch [PROJECT...] [--all] [--no-prompt]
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

`fetch` fetches every remote of the projects named (all that are not
hidden or skipped, without names), a line each as it ends; see
[Fetching](#fetching). It exits with 0 when all were fetched, 1 when a
fetch failed, and 3 when none failed but some were passed over because
their host was offline or locked.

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
