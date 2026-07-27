# clanker

Rust CLI for running Codex cleanup workers against `CLANKER:` comments in your
source files.

## Reason

Developers leave intent in the code:

```go
// CLANKER: Handle the error returned by rows.Close().
```

`clanker` starts and manages Codex workers that search for those comments, make
the fix, validate it, and remove the completed comment.

It is the goose to your Maverick. The cleanup crew for your slop. 🧹

## Install

Requirements:

- Rust
- Codex CLI available as `codex`

Install from git:

```bash
cargo install --git https://github.com/guevarez30/clanker
```

Initialize config, state dirs, and Codex skill:

```bash
clanker init
```

Verify:

```bash
clanker --help
```

For local development:

```bash
git clone https://github.com/guevarez30/clanker.git
cd clanker
cargo install --path .
clanker init
```

## Use

Start a worker in the current repo:

```bash
clanker start
```

Start one for another repo:

```bash
clanker start -C /path/to/repo
```

Add extra ignored paths for a worker:

```bash
clanker start --ignore target --ignore node_modules
```

List workers:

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
clanker stop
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

## Config

`clanker init` creates config here by default:

```text
~/.config/clanker/clanker.toml
```

State and logs live here by default:

```text
~/.local/state/clanker/
  clankers/
  logs/
```

Default config:

```toml
[logs]
# max_age_seconds = 604800

[process]
one_per_directory = true
startup_grace_ms = 750
stop_timeout_ms = 5000
kill_after_timeout = false

[clanker]
prompt = "use clanker skill"
codex_bin = "codex"
codex_args = ["--skip-git-repo-check"]
idle_timeout_seconds = 1800
ignore = [
  ".git",
  ".clanker",
  ".cache",
  ".next",
  ".nuxt",
  ".turbo",
  ".venv",
  "__pycache__",
  "bin",
  "build",
  "coverage",
  "dist",
  "node_modules",
  "obj",
  "target",
  "vendor",
]
```

Overrides:

```bash
CLANKER_HOME=/path/to/state clanker ls
CLANKER_CONFIG=/path/to/clanker.toml clanker ls
```

## Skill

The skill lives at:

```text
~/.codex/skills/clanker/SKILL.md
```

`clanker init` writes that file if it does not already exist, and replaces a
symlinked `SKILL.md` with a real file so Codex skill discovery can load it.

The CLI owns process startup, stop commands, pid metadata, and logs. It passes
configured worker runtime details such as `idle_timeout_seconds` and ignore
paths into the launch prompt. The skill owns repo cleanup behavior and exits
normally when its configured idle timeout elapses.
