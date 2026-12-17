# gitter

Keeps many git projects in sync with each of their remotes, for someone
who works on more than one machine and uses the remotes to carry the work
between them.

**Status: early.** The configuration, the inventory of projects, their
status, the TUI that shows it, fetching, syncing and cloning what is not
on this machine yet, and the `status` / `fetch` / `sync` / `arrive` /
`leave` / `clone` / `urls` / `list` / `scan` / `add` commands are there.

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
on_diverged = "ask"     # ask | rebase | merge: a diverged branch synced by itself
key_lifetime = "1h"     # a key unlocked here stays in the agent this long; "0" for no limit
connect_timeout = "5s"  # a host that does not answer in this time is offline
fetch_timeout = "2m"    # one fetch may take this long
push_timeout = "5m"     # and one push this long, its hooks included
clone_timeout = "15m"   # and one clone this long

# The columns, in this order: a label, and the hosts whose remotes it holds.
[host.forge]
match = ["example.com", "ssh.example.com"]

[host.work]
match = ["git.example.org"]
note = "VPN"            # shown when the host cannot be reached

# The groups, in the order they are listed in. A group needs no table:
# one without is listed after those that have one.
[group.tools]

# One table per project. Only `path` is required.
[project.foo]
path = "~/src/foo"

[project.bar]
path = "~/src/bar"
group = "tools"                 # the heading it is listed under
url = "git@example.com:alice/bar.git"   # where to clone it from if it is not here
remote.backup = "mirror"        # sync | mirror | ignore, by remote name
branches = ["main"]             # default: every branch that follows a remote
hold = true                     # not pushed when everything is, only when asked by name
hidden = true                   # kept in sync, but off the list
skip = true                     # not wanted on this machine

[project.baz]
path = "~/src/baz"
# A URL for each remote by its name; the first is the one cloned from.
url = { origin = "git@example.com:alice/baz.git", work = "git@git.example.org:team/baz.git" }
```

- A project's remotes are read from its repository. The file names one
  only to give it another role than the default: the remote the checked
  out branch follows (or the only remote) is `sync`, any other `mirror`.
- A remote on a host no `[host.*]` table matches gets a column of its
  own, under the host's name, while a project with such a remote is
  listed: a host only hidden projects are on has none until they are.
- A key the program does not know is an error.
- A list in a later file replaces the list in an earlier one.

## The TUI

`gitter` alone opens it: a row a project, a column a host, and in each
cell where the branch checked out stands against the remote there.

```
 gitter  v0.1.8  4 projects · 2 need attention · 1 hidden
┌ projects ────────────────────────────────────────────────────────────────┐┌ gamma ──────────────────────┐
│project    branch    local            forge    work    fetched    commit  ││path    ~/src/gamma          │
│gamma      master    +1 br            -        ↓4      1 h ago    9 d ago ││branch  master               │
│── tools ──                                                               ││tree    clean                │
│alpha      main      clean            ok       ↑3 m    1 h ago    2 d ago ││commit  9 d ago              │
│beta       main      2 changed        ↑1       -       1 h ago    1 d ago ││fetched 1 h ago              │
│── libs ──                                                                ││                             │
│epsilon    -         not cloned here  -        -       -          -       ││remotes                      │
└──────────────────────────────────────────────────────────────────────────┘└─────────────────────────────┘
                                                                                           read just now
 ? help  q quit  / filter  y sync  f fetch  p push  c clone  s sort  L log  ! attention  g groups  d detail
```

The pane beside the table is the project the cursor is on: its remotes,
and every branch kept in sync against each of them. The repositories are
read again every half a minute, and on `r`.

| key | |
| --- | --- |
| `↑` `↓` `j` `k`, `PgUp` `PgDn`, `Home` `End` | the project |
| `←` `→` `h` `l` | the column; a host's column is the project's remote there |
| `Ctrl-↑` `Ctrl-↓` | move the project a place up or down in the configuration, among those listed with it |
| `Space` | mark the project, or take its mark away: `f` `y` `u` `p` `c` `H` are then about the marked projects on the list |
| `Backspace` | no project marked, and the cursor on no column |
| `/` | filter: Enter keeps it, Esc drops it |
| `s`, `S` | sort by the column (again turns it round); the order of the configuration |
| `!` | only what needs attention |
| `g` | under the groups, or not |
| `a` | hidden and skipped projects too |
| `d`, `Enter` | the project's pane |
| `t` | what has changed in the project's work tree, as `git status --short` lists it |
| `D` | the changes themselves, as `git diff` has them; on a host's column the commits the branch and the remote there lack of each other's, and what differs |
| `z` | what is stashed in the project, and the paths of each stash |
| `r` | read the repositories again |
| `f` | fetch the project's remotes; on a host's column only its remote there |
| `F` | fetch every remote of every project listed |
| `y` | sync the project: fetch, fast-forward, push; on a host's column with its remote there only |
| `Y` | sync every project listed |
| `u` | pull the project: fetch and fast-forward, and push nothing; on a host's column from its remote there only |
| `U` | pull every project listed |
| `p` | push the project everywhere, its mirrors too; on a host's column to its remote there |
| `P` | push every project listed everywhere |
| `c` | clone the project, when it is not on this machine |
| `C` | clone every project listed that is not on this machine |
| `T` | the project's tags, and which of them each remote has, asked of the remotes then: `p` pushes the ones a remote lacks, once that is agreed to |
| `R` | where the remotes of the project's repository are not the ones the configuration has URLs for: `c` writes the repository's into the configuration, `r` gives the repository what the configuration has and it lacks (nothing is removed from it) |
| `b` | the project's branches, its own and those only a remote has: Enter switches to one, `n` makes a new one from what is checked out, `d` deletes one (`D` also one with commits only it has), `x` every one that is done with: what it follows is gone from its remote, or it follows nothing and is merged |
| `e` | change the project: its name, its group, whether it is hidden, its remotes (in its repository too, if it is on this machine) |
| `A` | add a project: from a directory here that is in a repository, or from the URL of one to clone |
| `G` | the groups: `n` a new one, `r` another name, `Ctrl-↑` `Ctrl-↓` up and down a place, `x` an empty one removed |
| `H` | hold the project, or let it go |
| `m` | on a host's column: the remote there `sync`, `mirror` or `ignore`, round |
| `X` | call what is under way off |
| `L` | the log; `PgUp` `PgDn` move it while it is open |
| `?`, `F1` | help |
| `q`, `Ctrl-C` | quit |

A word of the filter is looked for in the name, the group, the branch
and the path, and every word must hold. A word may ask one thing instead:
`is:dirty`, `is:stashed`, `is:busy`, `is:ahead`, `is:behind`,
`is:diverged`, `is:absent`, `is:lagging` (a mirror behind the branch),
`is:attention`, `is:clean`, `is:missing`, `is:hidden`, `is:held`,
`is:drift` (remotes that are not the ones the configuration has);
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

## Syncing

A sync fetches the remotes it is about, then brings each branch kept in
sync level with them, as far as that takes no decision:

- **Behind** is fast-forwarded, and only that. A branch that is not
  checked out is moved without a checkout; one whose fast-forward would
  write over changes in the work tree fails and stays where it is.
- **Ahead** is pushed. Nothing is ever forced: a push the remote will
  not take fails.
- **Diverged** is left as it is, and said. Syncing one project by itself
  in the TUI asks: rebase, merge, or leave it; `on_diverged` answers
  that beforehand, as `--rebase` and `--merge` do for `gitter sync`. It
  is done to the branch checked out only, and a rebase or a merge that
  ends in conflicts is taken back: the branch and the work tree are as
  they were.
- A **mirror** is pushed to and never merged from, and only when asked:
  `p` and `P` in the TUI, `--mirrors`, `gitter leave`. One that has
  commits the branch lacks is left alone.
- A project that is **held** is fast-forwarded like any other, and not
  pushed unless it is asked for by itself.
- A work tree with a rebase, a merge or the like under way is not
  touched.

The TUI shows what a sync would do before any of it is done, project by
project, with what it would leave and why; `p` there takes the pushes
out, or puts them back. `gitter sync -n` prints the same.

Two of them have names, for the two ends of a day on a machine:

- `gitter arrive` fetches and fast-forwards, and pushes nothing: what
  the other machine pushed, brought here.
- `gitter leave` pushes everything everywhere, the mirrors too, then
  lists what is still only on this machine: changes not committed,
  stashes, branches a remote lacks commits of.

What `e`, `A` and `G` change is written to the configuration file, in whichever of
its files each thing is written, and the rest of the file is left as it
is: its comments, its layout, the order of what was not moved. So is
the order `Ctrl-↑` and `Ctrl-↓` give the projects. A project or a group
is moved among those of its own file only: the order is that of where
each first appears, and a table is not carried from one file to another.

`H` and `m` in the TUI hold a project and give a remote another role
without writing to the configuration file: what they toggle is kept in
the state file and laid over the configuration wherever it is read. `m`
back to the role the configuration gives takes the entry out again.

## Cloning

A project whose `path` is not there is listed as `not cloned here`, and
is cloned from its `url`: `c` and `C` in the TUI, which say from where
and into where first, or `gitter clone`. One `url` is the project's
`origin`. A table of them names each remote: the first is cloned from,
so the branch checked out follows it, and the others are added to the
clone and fetched, each with the role the configuration gives it (a
`mirror`, without a word from it).

A clone asks its host first like a fetch does, and may take
`clone_timeout`. One that fails, runs out of time or is called off leaves
nothing at the path. Nothing is cloned over what is there, and a project
with `skip = true` is never cloned.

`scan` and `add` write the `url` of a project from its remotes, so a
list made on one machine can be cloned from on the next. For projects
the configuration already has, `gitter urls` prints the same as tables
of their own, to be kept in a file the configuration includes:

```
gitter urls > ~/dotfiles/gitter-urls.toml
```

## Commands

```
gitter status [--all] [--branches] [--check]
gitter fetch [PROJECT...] [--all] [--no-prompt]
gitter sync [PROJECT...] [--all] [-n] [--mirrors] [--rebase | --merge]
gitter arrive [PROJECT...] [--all] [-n]
gitter leave [PROJECT...] [--all] [-n]
gitter clone [PROJECT...] [--all] [-n]
gitter urls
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

`sync`, `arrive` and `leave` are of the same projects, a line for each
thing done and each thing left; see [Syncing](#syncing). `-n` fetches,
says what would be done, and does none of it. A project named is pushed
though it is held. They exit with:

| status | |
| --- | --- |
| 0 | everything asked for was done |
| 1 | a fetch, a step or a push failed |
| 2 | nothing failed, but something was left as it is: a diverged branch, a held project; for `leave`, anything that is still only on this machine |
| 3 | nothing failed or was left, but a host was offline or locked and its remotes passed over |

`clone` clones the projects named, or without names every one that is
not on this machine (and not hidden, without `--all`); see
[Cloning](#cloning). `-n` says what would be cloned from where. It exits
like a sync does: 2 when a project was left, for having no `url`, being
skipped, or having something at its path already.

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
