# clanker

`clanker` is a small Rust CLI for running Codex cleanup workers against real
source files.

Developers leave intent where it belongs: in the code. Clanker picks up those
`CLANKER:` comments, starts a Codex worker for the repo, captures logs, prevents
duplicate workers, and gives you simple controls to list, inspect, stop, prune,
or nuke the fleet.

It is the goose to your Maverick. The cleanup crew for your slop. 🧹

## Why

Sometimes the best task tracker is the file already open in your editor:

```go
// CLANKER: Handle the error returned by rows.Close().
```

The Clanker skill teaches Codex how to:

- search for `CLANKER` comments
- understand the surrounding code
- make the smallest complete fix
- run focused validation
- remove the completed `CLANKER` comment
- keep watching for more work

The `clanker` CLI handles the boring process work around that skill:

- one live worker per repository directory
- central pid metadata
- central logs
- readable `ls`
- targeted `logs <id>`
- safe `prune`
- hard reset with `nuke`

## Install

Requirements:

- Rust toolchain
- Codex CLI available as `codex`
- Clanker Codex skill installed or symlinked

Build from source:

```bash
git clone <repo-url> clanker
cd clanker
cargo build --release
```

Put the binary on `PATH`:

```bash
ln -s "$PWD/target/release/clanker" "$HOME/.local/bin/clanker"
```

Verify:

```bash
clanker --help
```

## Install The Skill

The Codex skill lives in this repo:

```text
skills/clanker/SKILL.md
```

Symlink it into your Codex skills directory:

```bash
mkdir -p "$HOME/.codex/skills/clanker"
ln -s "$PWD/skills/clanker/SKILL.md" \
  "$HOME/.codex/skills/clanker/SKILL.md"
```

If you already have a local skill file, back it up first:

```bash
mv "$HOME/.codex/skills/clanker/SKILL.md" \
  "$HOME/.codex/skills/clanker/SKILL.md.bak"
```

Why symlink? The repo becomes the source of truth. Improve the skill here, and
Codex uses the updated instructions next run.

## Quick Start

Add a task in a repo:

```rust
// CLANKER: Replace this unwrap with proper error handling.
```

Start a worker in that repo:

```bash
clanker start
```

Or target another repo:

```bash
clanker start -C /path/to/repo
```

See workers:

```bash
clanker ls
```

Read logs:

```bash
clanker logs <id-prefix>
clanker logs -f <id-prefix>
```

Stop workers:

```bash
clanker stop <id-prefix>
clanker stop -C /path/to/repo
```

Clean stopped/stale logs:

```bash
clanker prune
```

Stop everything and remove all logs:

```bash
clanker nuke
```

## Commands

```text
clanker start [-C dir] [prompt]   spawn one Codex clanker worker
clanker list [-C dir]             show all workers, or filter by dir
clanker ls [-C dir]               alias for list
clanker logs [-C dir] [-f] <id>   print/follow log by id prefix
clanker stop [-C dir] [id]        stop one or many workers
clanker prune                     remove stopped/stale worker logs
clanker nuke                      stop all workers and remove all logs
```

`clanker start` defaults to:

```text
codex exec -C <repo> "use clanker skill"
```

You can pass a custom prompt:

```bash
clanker start -C /path/to/repo "use clanker skill single-pass"
```

## State And Logs

By default, state and logs live under the Clanker install directory:

```text
.clanker/
  clankers/   pid metadata
  logs/       one log per worker
```

Override state location:

```bash
CLANKER_HOME=/path/to/state clanker ls
```

Override config file:

```bash
CLANKER_CONFIG=/path/to/clanker.toml clanker ls
```

## Config

`clanker.toml` lives in the install directory by default:

```toml
[state]
dir = ".clanker"

[logs]
dir = ".clanker/logs"
# max_age_seconds = 604800

[process]
one_per_directory = true
startup_grace_ms = 750
stop_timeout_ms = 5000
kill_after_timeout = false

[clanker]
prompt = "use clanker skill"
codex_bin = "codex"
# ttl_seconds = 1800
```

Useful settings:

- `one_per_directory`: prevent accidental duplicate workers for same repo
- `ttl_seconds`: mark old running workers as expired in `clanker ls`
- `logs.max_age_seconds`: make `prune` keep newer stopped/stale logs
- `kill_after_timeout`: escalate from TERM to KILL on stop timeout
- `prompt`: default Codex prompt for new workers

## Skill Overview

The skill is intentionally strict:

- handle one `CLANKER` comment at a time
- inspect surrounding code before editing
- prefer focused validation over giant test runs
- never delete the comment until the fix is done
- remove the whole `CLANKER` comment after validation
- keep checking in continuous mode

The CLI owns process lifecycle. The skill owns repository maintenance behavior.

That split matters: the worker can focus on code, while the CLI keeps you from
accidentally spawning a fog of mystery processes.
