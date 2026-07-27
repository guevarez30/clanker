use std::env;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use comfy_table::presets::NOTHING;
use comfy_table::{Attribute, Cell, Color, ContentArrangement, Table};

const CLANKERS_DIR: &str = "clankers";
const LOGS_DIR: &str = "logs";
const DEFAULT_PROMPT: &str = "use clanker skill";
const DEFAULT_STARTUP_GRACE_MS: u64 = 750;
const DEFAULT_STOP_TIMEOUT_MS: u64 = 5_000;
const DEFAULT_SKILL: &str = include_str!("../skills/clanker/SKILL.md");
const DEFAULT_CONFIG: &str = r#"[logs]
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
"#;

#[derive(Debug, Clone)]
struct Clanker {
    id: String,
    pid: u32,
    cwd: PathBuf,
    log: PathBuf,
    started_at: u64,
    prompt: String,
}

#[derive(Debug, Clone)]
struct Config {
    state_dir: PathBuf,
    logs_dir: PathBuf,
    default_prompt: String,
    codex_bin: String,
    codex_args: Vec<String>,
    one_per_directory: bool,
    startup_grace_ms: u64,
    stop_timeout_ms: u64,
    kill_after_timeout: bool,
    idle_timeout_seconds: Option<u64>,
    log_max_age_seconds: Option<u64>,
    ignore: Vec<String>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("clanker: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    match Cli::parse().command {
        Commands::Start {
            dir,
            prompt,
            ignore,
        } => start(StartOptions {
            dir: resolve_optional_dir(dir)?,
            prompt: prompt.join(" "),
            ignore,
        }),
        Commands::List { dir } => list(resolve_optional_dir(dir)?),
        Commands::Logs { dir, follow, id } => logs(resolve_optional_dir(dir)?, &id, follow),
        Commands::Stop { dir, id } => stop(resolve_optional_dir(dir)?, id.as_deref()),
        Commands::Prune { dir } => prune(resolve_optional_dir(dir)?),
        Commands::Nuke => nuke(),
        Commands::Init => init(),
    }
}

#[derive(Parser)]
#[command(
    name = "clanker",
    version,
    arg_required_else_help = true,
    about = "Spawn, monitor, and maintain Codex Clanker workers",
    long_about = "Manage Codex workers that resolve CLANKER comments in repositories.\n\nConfig lives in your user config directory by default. State and logs live in your user state directory. Override with CLANKER_CONFIG or CLANKER_HOME.",
    after_help = "Examples:\n  clanker init\n  clanker start\n  clanker start -C /repo/app\n  clanker list\n  clanker logs -f clanker-d635\n  clanker stop\n  clanker stop -C /repo/app\n  clanker prune\n  clanker nuke"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Spawn one Clanker worker for a directory.
    Start {
        /// Repository directory. Defaults to current directory.
        #[arg(short = 'C', long = "dir", value_name = "DIR")]
        dir: Option<PathBuf>,

        /// Extra path to ignore while searching. Can be passed more than once.
        #[arg(long = "ignore", value_name = "PATH")]
        ignore: Vec<String>,

        /// Prompt passed to Codex. Defaults to clanker.toml prompt.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        prompt: Vec<String>,
    },

    /// Show all known Clanker workers, or filter by directory.
    #[command(alias = "ls")]
    List {
        /// Repository directory filter.
        #[arg(short = 'C', long = "dir", value_name = "DIR")]
        dir: Option<PathBuf>,
    },

    /// Print a Clanker log by id prefix. Use --follow to tail.
    #[command(alias = "log")]
    Logs {
        /// Repository directory filter.
        #[arg(short = 'C', long = "dir", value_name = "DIR")]
        dir: Option<PathBuf>,

        /// Follow new log lines.
        #[arg(short = 'f', long = "follow")]
        follow: bool,

        /// Clanker id or id prefix.
        id: String,
    },

    /// Stop Clanker workers and remove their metadata.
    Stop {
        /// Repository directory filter.
        #[arg(short = 'C', long = "dir", value_name = "DIR")]
        dir: Option<PathBuf>,

        /// Clanker id or id prefix. Omit to stop all matching workers.
        id: Option<String>,
    },

    /// Remove logs for stopped/stale Clankers only.
    Prune {
        /// Accepted for consistency; prune is global to configured log dir.
        #[arg(short = 'C', long = "dir", value_name = "DIR")]
        dir: Option<PathBuf>,
    },

    /// Stop every Clanker and remove all metadata and logs.
    Nuke,

    /// Create default config, state dirs, and Codex skill if missing.
    Init,
}

struct StartOptions {
    dir: Option<PathBuf>,
    prompt: String,
    ignore: Vec<String>,
}

fn start(options: StartOptions) -> Result<(), String> {
    let config = Config::load()?;
    let cwd = options.dir.unwrap_or(resolve_dir(PathBuf::from("."))?);
    let state = State::new(&config);
    state.ensure_dirs()?;

    remove_stale_metadata(&state)?;
    if config.one_per_directory
        && let Some(running) = running_clanker(&state, &cwd)?
    {
        return Err(format!(
            "{} already running in {} (pid={}, log={})",
            running.id,
            cwd.display(),
            running.pid,
            running.log.display()
        ));
    }

    let id = make_id(&cwd);
    let log_path = state.logs_dir.join(format!("{id}.log"));
    let prompt = if options.prompt.is_empty() {
        config.default_prompt.clone()
    } else {
        options.prompt
    };
    let prompt = prompt_with_runtime(&prompt, config.idle_timeout_seconds);
    let prompt = prompt_with_ignores(&prompt, &config.ignore, &options.ignore);
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|err| format!("open log failed: {err}"))?;
    let log_err = log
        .try_clone()
        .map_err(|err| format!("clone log handle failed: {err}"))?;

    let child = Command::new(&config.codex_bin)
        .arg("exec")
        .args(&config.codex_args)
        .arg("-C")
        .arg(&cwd)
        .arg(&prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()
        .map_err(|err| format!("spawn `codex exec` failed: {err}"))?;

    let clanker = Clanker {
        id,
        pid: child.id(),
        cwd,
        log: log_path,
        started_at: epoch_secs(),
        prompt,
    };
    write_metadata(&state, &clanker)?;

    thread::sleep(Duration::from_millis(config.startup_grace_ms));
    if !process_alive(clanker.pid) {
        let _ = remove_metadata(&state, &clanker.id);
        return Err(format!(
            "codex exited during startup; see {}",
            clanker.log.display()
        ));
    }

    println!("✓ started {}", clanker.id);
    println!("  pid  {}", clanker.pid);
    println!("  dir  {}", clanker.cwd.display());
    println!("  log  {}", clanker.log.display());
    Ok(())
}

fn list(cwd: Option<PathBuf>) -> Result<(), String> {
    let config = Config::load()?;
    let state = State::new(&config);
    state.ensure_dirs()?;

    let clankers: Vec<Clanker> = read_all_metadata(&state)?
        .into_iter()
        .filter(|clanker| cwd.as_ref().is_none_or(|dir| clanker.cwd == *dir))
        .collect();
    if clankers.is_empty() {
        println!("○ no clankers");
        return Ok(());
    }

    let mut table = Table::new();
    table
        .load_preset(NOTHING)
        .set_content_arrangement(ContentArrangement::Disabled)
        .set_header(vec![
            Cell::new("state").add_attribute(Attribute::Bold),
            Cell::new("id").add_attribute(Attribute::Bold),
            Cell::new("pid").add_attribute(Attribute::Bold),
            Cell::new("age").add_attribute(Attribute::Bold),
            Cell::new("dir").add_attribute(Attribute::Bold),
        ]);

    for clanker in clankers {
        let alive = process_alive(clanker.pid);
        let age = age_label(clanker.started_at);
        let status = clanker_status(alive);
        table.add_row(vec![
            status_cell(status),
            Cell::new(clanker.id),
            Cell::new(clanker.pid),
            Cell::new(age),
            Cell::new(clanker.cwd.display()),
        ]);
    }
    println!("{table}");

    Ok(())
}

fn logs(cwd: Option<PathBuf>, id: &str, follow: bool) -> Result<(), String> {
    let config = Config::load()?;
    let state = State::new(&config);
    state.ensure_dirs()?;
    let matches = matching_clankers(&state, cwd.as_ref(), Some(id))?;

    let clanker = match matches.as_slice() {
        [] => return Err("no matching clanker".to_string()),
        [clanker] => clanker,
        _ => {
            for clanker in matches {
                eprintln!(
                    "{} pid={} dir={}",
                    clanker.id,
                    clanker.pid,
                    clanker.cwd.display()
                );
            }
            return Err("multiple matches; pass longer id or -C dir".to_string());
        }
    };

    print_log(&clanker.log, follow)
}

fn stop(cwd: Option<PathBuf>, id: Option<&str>) -> Result<(), String> {
    let config = Config::load()?;
    let state = State::new(&config);
    state.ensure_dirs()?;
    let cwd = if cwd.is_none() && id.is_none() {
        Some(resolve_dir(PathBuf::from("."))?)
    } else {
        cwd
    };
    let clankers = matching_clankers(&state, cwd.as_ref(), id)?;

    if clankers.is_empty() {
        println!("○ no clankers");
        return Ok(());
    }

    for clanker in clankers {
        if process_alive(clanker.pid) {
            terminate_process(clanker.pid)?;
            wait_for_exit(clanker.pid, Duration::from_millis(config.stop_timeout_ms));
            if process_alive(clanker.pid) {
                if config.kill_after_timeout {
                    kill_process(clanker.pid)?;
                    wait_for_exit(clanker.pid, Duration::from_millis(500));
                    if process_alive(clanker.pid) {
                        println!(
                            "× still running {} pid={} (sent KILL)",
                            clanker.id, clanker.pid
                        );
                    } else {
                        println!("✓ killed {} pid={}", clanker.id, clanker.pid);
                    }
                } else {
                    println!(
                        "× still running {} pid={} (sent TERM)",
                        clanker.id, clanker.pid
                    );
                }
            } else {
                println!("✓ stopped {} pid={}", clanker.id, clanker.pid);
            }
        } else {
            println!("◌ removed stale {} pid={}", clanker.id, clanker.pid);
        }
        remove_metadata(&state, &clanker.id)?;
    }

    Ok(())
}

fn prune(_cwd: Option<PathBuf>) -> Result<(), String> {
    let config = Config::load()?;
    let state = State::new(&config);
    state.ensure_dirs()?;

    let live_logs = read_all_metadata(&state)?
        .into_iter()
        .filter(|clanker| process_alive(clanker.pid))
        .map(|clanker| clanker.log)
        .collect::<Vec<PathBuf>>();
    remove_stale_metadata(&state)?;

    let mut removed = 0usize;
    for entry in fs::read_dir(&state.logs_dir).map_err(|err| format!("read logs failed: {err}"))? {
        let entry = entry.map_err(|err| format!("read log entry failed: {err}"))?;
        let path = entry.path();
        if path.is_file()
            && !live_logs.iter().any(|log| log == &path)
            && should_prune_log(&path, config.log_max_age_seconds)?
        {
            fs::remove_file(&path)
                .map_err(|err| format!("remove {} failed: {err}", path.display()))?;
            removed += 1;
        }
    }

    println!("✓ pruned {removed} stopped/stale log file(s)");
    Ok(())
}

fn nuke() -> Result<(), String> {
    let config = Config::load()?;
    let state = State::new(&config);
    state.ensure_dirs()?;

    let clankers = read_all_metadata(&state)?;
    for clanker in clankers {
        if process_alive(clanker.pid) {
            terminate_process(clanker.pid)?;
            wait_for_exit(clanker.pid, Duration::from_millis(config.stop_timeout_ms));
            if process_alive(clanker.pid) {
                kill_process(clanker.pid)?;
                wait_for_exit(clanker.pid, Duration::from_millis(500));
            }
        }
        remove_metadata(&state, &clanker.id)?;
    }

    let mut removed = 0usize;
    for entry in fs::read_dir(&state.logs_dir).map_err(|err| format!("read logs failed: {err}"))? {
        let entry = entry.map_err(|err| format!("read log entry failed: {err}"))?;
        let path = entry.path();
        if path.is_file() {
            fs::remove_file(&path)
                .map_err(|err| format!("remove {} failed: {err}", path.display()))?;
            removed += 1;
        }
    }

    println!("⚠ nuked clankers and removed {removed} log file(s)");
    Ok(())
}

fn init() -> Result<(), String> {
    let config_path = default_config_path()?;
    let config_dir = config_path
        .parent()
        .ok_or_else(|| format!("invalid config path {}", config_path.display()))?;
    fs::create_dir_all(config_dir)
        .map_err(|err| format!("create config dir {} failed: {err}", config_dir.display()))?;

    if config_path.exists() {
        println!("◌ config exists {}", config_path.display());
    } else {
        fs::write(&config_path, DEFAULT_CONFIG)
            .map_err(|err| format!("write config {} failed: {err}", config_path.display()))?;
        println!("✓ wrote config {}", config_path.display());
    }

    let config = Config::load()?;
    let state = State::new(&config);
    state.ensure_dirs()?;
    println!("✓ state {}", state.dir.display());
    println!("✓ logs  {}", state.logs_dir.display());

    let skill_path = codex_skill_path()?;
    let skill_dir = skill_path
        .parent()
        .ok_or_else(|| format!("invalid skill path {}", skill_path.display()))?;
    fs::create_dir_all(skill_dir)
        .map_err(|err| format!("create skill dir {} failed: {err}", skill_dir.display()))?;

    install_codex_skill(&skill_path)?;

    Ok(())
}

fn install_codex_skill(skill_path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(skill_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            fs::remove_file(skill_path)
                .map_err(|err| format!("remove symlink {} failed: {err}", skill_path.display()))?;
            fs::write(skill_path, DEFAULT_SKILL)
                .map_err(|err| format!("write skill {} failed: {err}", skill_path.display()))?;
            println!("✓ replaced symlinked skill {}", skill_path.display());
        }
        Ok(metadata) if metadata.is_file() => {
            println!("◌ skill exists {}", skill_path.display());
        }
        Ok(_) => {
            return Err(format!(
                "skill path exists but is not a file: {}",
                skill_path.display()
            ));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::write(skill_path, DEFAULT_SKILL)
                .map_err(|err| format!("write skill {} failed: {err}", skill_path.display()))?;
            println!("✓ wrote skill {}", skill_path.display());
        }
        Err(err) => return Err(format!("read skill {} failed: {err}", skill_path.display())),
    }

    Ok(())
}

fn print_log(path: &Path, follow: bool) -> Result<(), String> {
    let mut file =
        File::open(path).map_err(|err| format!("open {} failed: {err}", path.display()))?;
    io::copy(&mut file, &mut io::stdout()).map_err(|err| format!("read log failed: {err}"))?;

    if !follow {
        return Ok(());
    }

    let mut reader = BufReader::new(file);
    reader
        .seek(SeekFrom::End(0))
        .map_err(|err| format!("seek log failed: {err}"))?;

    loop {
        let mut line = String::new();
        let bytes = reader
            .read_line(&mut line)
            .map_err(|err| format!("read log failed: {err}"))?;
        if bytes == 0 {
            thread::sleep(Duration::from_millis(500));
            continue;
        }
        print!("{line}");
        io::stdout()
            .flush()
            .map_err(|err| format!("flush stdout failed: {err}"))?;
    }
}

fn resolve_dir(path: PathBuf) -> Result<PathBuf, String> {
    let path = if path.is_absolute() {
        path
    } else {
        env::current_dir()
            .map_err(|err| format!("read cwd failed: {err}"))?
            .join(path)
    };
    path.canonicalize()
        .map_err(|err| format!("resolve dir failed: {err}"))
}

fn resolve_optional_dir(dir: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    dir.map(resolve_dir).transpose()
}

#[derive(Clone, Copy)]
enum ClankerStatus {
    Running,
    Stale,
}

fn clanker_status(alive: bool) -> ClankerStatus {
    if alive {
        ClankerStatus::Running
    } else {
        ClankerStatus::Stale
    }
}

fn status_cell(status: ClankerStatus) -> Cell {
    match status {
        ClankerStatus::Running => Cell::new("● running").fg(Color::Green),
        ClankerStatus::Stale => Cell::new("○ stale").fg(Color::DarkGrey),
    }
}

fn default_config_path() -> Result<PathBuf, String> {
    if let Some(value) = env::var_os("CLANKER_CONFIG") {
        return Ok(PathBuf::from(value));
    }

    let config_dir = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or(home_dir()?.join(".config"))
        .join("clanker");
    Ok(config_dir.join("clanker.toml"))
}

fn default_state_dir() -> Result<PathBuf, String> {
    if let Some(value) = env::var_os("CLANKER_HOME") {
        return Ok(PathBuf::from(value));
    }

    let state_dir = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or(home_dir()?.join(".local/state"))
        .join("clanker");
    Ok(state_dir)
}

fn codex_skill_path() -> Result<PathBuf, String> {
    Ok(home_dir()?.join(".codex/skills/clanker/SKILL.md"))
}

fn home_dir() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "could not determine home directory".to_string())
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut prev_escape = false;
    for (idx, ch) in line.char_indices() {
        if ch == '"' && !prev_escape {
            in_string = !in_string;
        }
        if ch == '#' && !in_string {
            return &line[..idx];
        }
        prev_escape = ch == '\\' && !prev_escape;
        if ch != '\\' {
            prev_escape = false;
        }
    }
    line
}

fn parse_string(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.starts_with('"') && value.ends_with('"') && value.len() >= 2 {
        Ok(value[1..value.len() - 1].replace("\\\"", "\""))
    } else {
        Err(format!("expected quoted string, got `{value}`"))
    }
}

fn parse_string_array(value: &str) -> Result<Vec<String>, String> {
    let value = value.trim();
    if !value.starts_with('[') || !value.ends_with(']') {
        return Err(format!("expected string array, got `{value}`"));
    }

    let inner = &value[1..value.len() - 1];
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }

    inner
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(parse_string)
        .collect()
}

fn prompt_with_runtime(base: &str, idle_timeout_seconds: Option<u64>) -> String {
    let Some(seconds) = idle_timeout_seconds else {
        return base.to_string();
    };

    let checks = seconds.div_ceil(10).max(1);
    let mut prompt = base.to_string();
    prompt.push_str("\n\nClanker continuous-mode runtime:");
    prompt.push_str("\n- idle_timeout_seconds: ");
    prompt.push_str(&seconds.to_string());
    prompt.push_str("\n- idle_check_interval_seconds: 10");
    prompt.push_str("\n- required_idle_checks: ");
    prompt.push_str(&checks.to_string());
    prompt.push_str("\n- on idle timeout: print CLANKER idle-timeout and exit normally");
    prompt
}

fn prompt_with_ignores(base: &str, config_ignores: &[String], cli_ignores: &[String]) -> String {
    let mut ignores = Vec::new();
    for ignore in config_ignores.iter().chain(cli_ignores.iter()) {
        if !ignore.trim().is_empty() && !ignores.contains(ignore) {
            ignores.push(ignore.clone());
        }
    }

    if ignores.is_empty() {
        return base.to_string();
    }

    let mut prompt = base.to_string();
    prompt.push_str("\n\nIgnore these paths while searching for Clanker work:");
    for ignore in ignores {
        prompt.push_str("\n- ");
        prompt.push_str(&ignore);
    }
    prompt
}

fn parse_u64(value: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .map_err(|err| format!("expected integer `{value}`: {err}"))
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("expected bool, got `{value}`")),
    }
}

fn parse_path(value: &str, base_dir: &Path) -> Result<PathBuf, String> {
    let path = PathBuf::from(parse_string(value)?);
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(base_dir.join(path))
    }
}

fn matching_clankers(
    state: &State,
    cwd: Option<&PathBuf>,
    id: Option<&str>,
) -> Result<Vec<Clanker>, String> {
    Ok(read_all_metadata(state)?
        .into_iter()
        .filter(|clanker| cwd.is_none_or(|dir| clanker.cwd == *dir))
        .filter(|clanker| id.is_none_or(|id| clanker.id == id || clanker.id.starts_with(id)))
        .collect())
}

struct State {
    dir: PathBuf,
    clankers_dir: PathBuf,
    logs_dir: PathBuf,
}

impl State {
    fn new(config: &Config) -> Self {
        let dir = config.state_dir.clone();
        Self {
            dir,
            clankers_dir: config.state_dir.join(CLANKERS_DIR),
            logs_dir: config.logs_dir.clone(),
        }
    }

    fn ensure_dirs(&self) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|err| format!("create state dir failed: {err}"))?;
        fs::create_dir_all(&self.clankers_dir)
            .map_err(|err| format!("create clankers dir failed: {err}"))?;
        fs::create_dir_all(&self.logs_dir)
            .map_err(|err| format!("create logs dir failed: {err}"))?;
        Ok(())
    }
}

impl Config {
    fn load() -> Result<Self, String> {
        let config_path = default_config_path()?;
        let config_dir = config_path
            .parent()
            .ok_or_else(|| format!("invalid config path {}", config_path.display()))?;
        let mut config = Self::default_with_config_dir(config_dir)?;

        let data = match fs::read_to_string(&config_path) {
            Ok(data) => data,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(config),
            Err(err) => return Err(format!("read {} failed: {err}", config_path.display())),
        };

        let mut section = String::new();
        let mut pending_key: Option<String> = None;
        let mut pending_value = String::new();
        for raw_line in data.lines() {
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }

            if let Some(key) = pending_key.as_ref() {
                pending_value.push(' ');
                pending_value.push_str(line);
                if line.ends_with(']') {
                    config.apply(&section, key, &pending_value, config_dir)?;
                    pending_key = None;
                    pending_value.clear();
                }
                continue;
            }

            if let Some(name) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                section = name.trim().to_string();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            if value.starts_with('[') && !value.ends_with(']') {
                pending_key = Some(key.to_string());
                pending_value = value.to_string();
                continue;
            }
            config.apply(&section, key, value, config_dir)?;
        }

        if let Some(key) = pending_key {
            return Err(format!("unterminated array for `{key}`"));
        }

        Ok(config)
    }

    fn default_with_config_dir(_config_dir: &Path) -> Result<Self, String> {
        let state_dir = default_state_dir()?;
        Ok(Self {
            logs_dir: state_dir.join(LOGS_DIR),
            state_dir,
            default_prompt: DEFAULT_PROMPT.to_string(),
            codex_bin: "codex".to_string(),
            codex_args: Vec::new(),
            one_per_directory: true,
            startup_grace_ms: DEFAULT_STARTUP_GRACE_MS,
            stop_timeout_ms: DEFAULT_STOP_TIMEOUT_MS,
            kill_after_timeout: false,
            idle_timeout_seconds: None,
            log_max_age_seconds: None,
            ignore: Vec::new(),
        })
    }

    fn apply(
        &mut self,
        section: &str,
        key: &str,
        value: &str,
        config_dir: &Path,
    ) -> Result<(), String> {
        match (section, key) {
            ("state", "dir") => {
                self.state_dir = parse_path(value, config_dir)?;
                if self.logs_dir.ends_with(LOGS_DIR) {
                    self.logs_dir = self.state_dir.join(LOGS_DIR);
                }
            }
            ("logs", "dir") => self.logs_dir = parse_path(value, config_dir)?,
            ("logs", "max_age_seconds") => self.log_max_age_seconds = Some(parse_u64(value)?),
            ("process", "one_per_directory") => self.one_per_directory = parse_bool(value)?,
            ("process", "startup_grace_ms") => self.startup_grace_ms = parse_u64(value)?,
            ("process", "stop_timeout_ms") => self.stop_timeout_ms = parse_u64(value)?,
            ("process", "kill_after_timeout") => self.kill_after_timeout = parse_bool(value)?,
            ("clanker", "prompt") => self.default_prompt = parse_string(value)?,
            ("clanker", "codex_bin") => self.codex_bin = parse_string(value)?,
            ("clanker", "codex_args") => self.codex_args = parse_string_array(value)?,
            ("clanker", "idle_timeout_seconds") => {
                self.idle_timeout_seconds = Some(parse_u64(value)?)
            }
            ("clanker", "ttl_seconds") => self.idle_timeout_seconds = Some(parse_u64(value)?),
            ("clanker", "ignore") => self.ignore = parse_string_array(value)?,
            _ => {}
        }
        Ok(())
    }
}

fn write_metadata(state: &State, clanker: &Clanker) -> Result<(), String> {
    let path = metadata_path(state, &clanker.id);
    let mut file =
        File::create(&path).map_err(|err| format!("write {} failed: {err}", path.display()))?;
    writeln!(file, "id={}", clanker.id).map_err(write_err)?;
    writeln!(file, "pid={}", clanker.pid).map_err(write_err)?;
    writeln!(file, "cwd={}", clanker.cwd.display()).map_err(write_err)?;
    writeln!(file, "log={}", clanker.log.display()).map_err(write_err)?;
    writeln!(file, "started_at={}", clanker.started_at).map_err(write_err)?;
    writeln!(file, "prompt={}", clanker.prompt).map_err(write_err)?;
    Ok(())
}

fn read_all_metadata(state: &State) -> Result<Vec<Clanker>, String> {
    let mut clankers = Vec::new();
    let entries = match fs::read_dir(&state.clankers_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(clankers),
        Err(err) => return Err(format!("read state failed: {err}")),
    };

    for entry in entries {
        let entry = entry.map_err(|err| format!("read state entry failed: {err}"))?;
        let path = entry.path();
        if path.extension() != Some(OsStr::new("state")) {
            continue;
        }
        match read_metadata(&path) {
            Ok(clanker) => clankers.push(clanker),
            Err(err) => eprintln!("skip {}: {err}", path.display()),
        }
    }

    clankers.sort_by_key(|clanker| clanker.started_at);
    Ok(clankers)
}

fn running_clanker(state: &State, cwd: &Path) -> Result<Option<Clanker>, String> {
    Ok(read_all_metadata(state)?
        .into_iter()
        .find(|clanker| clanker.cwd == cwd && process_alive(clanker.pid)))
}

fn remove_stale_metadata(state: &State) -> Result<(), String> {
    for clanker in read_all_metadata(state)? {
        if !process_alive(clanker.pid) {
            remove_metadata(state, &clanker.id)?;
        }
    }
    Ok(())
}

fn read_metadata(path: &Path) -> Result<Clanker, String> {
    let mut data = String::new();
    File::open(path)
        .map_err(|err| format!("open failed: {err}"))?
        .read_to_string(&mut data)
        .map_err(|err| format!("read failed: {err}"))?;

    let mut id = None;
    let mut pid = None;
    let mut cwd = None;
    let mut log = None;
    let mut started_at = None;
    let mut prompt = None;

    for line in data.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "id" => id = Some(value.to_string()),
            "pid" => pid = value.parse::<u32>().ok(),
            "cwd" => cwd = Some(PathBuf::from(value)),
            "log" => log = Some(PathBuf::from(value)),
            "started_at" => started_at = value.parse::<u64>().ok(),
            "prompt" => prompt = Some(value.to_string()),
            _ => {}
        }
    }

    Ok(Clanker {
        id: id.ok_or_else(|| "missing id".to_string())?,
        pid: pid.ok_or_else(|| "missing pid".to_string())?,
        cwd: cwd.ok_or_else(|| "missing cwd".to_string())?,
        log: log.ok_or_else(|| "missing log".to_string())?,
        started_at: started_at.ok_or_else(|| "missing started_at".to_string())?,
        prompt: prompt.unwrap_or_else(|| DEFAULT_PROMPT.to_string()),
    })
}

fn remove_metadata(state: &State, id: &str) -> Result<(), String> {
    let path = metadata_path(state, id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("remove {} failed: {err}", path.display())),
    }
}

fn metadata_path(state: &State, id: &str) -> PathBuf {
    state.clankers_dir.join(format!("{id}.state"))
}

fn process_alive(pid: u32) -> bool {
    Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn terminate_process(pid: u32) -> Result<(), String> {
    let status = Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status()
        .map_err(|err| format!("run kill failed: {err}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("kill -TERM {pid} failed"))
    }
}

fn kill_process(pid: u32) -> Result<(), String> {
    let status = Command::new("kill")
        .arg("-KILL")
        .arg(pid.to_string())
        .status()
        .map_err(|err| format!("run kill failed: {err}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("kill -KILL {pid} failed"))
    }
}

fn should_prune_log(path: &Path, max_age_seconds: Option<u64>) -> Result<bool, String> {
    let Some(max_age_seconds) = max_age_seconds else {
        return Ok(true);
    };
    let metadata = fs::metadata(path)
        .map_err(|err| format!("read {} metadata failed: {err}", path.display()))?;
    let modified = metadata
        .modified()
        .map_err(|err| format!("read {} mtime failed: {err}", path.display()))?;
    Ok(SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default()
        .as_secs()
        > max_age_seconds)
}

fn wait_for_exit(pid: u32, timeout: Duration) {
    let start = SystemTime::now();
    loop {
        if !process_alive(pid) {
            return;
        }
        if start.elapsed().unwrap_or_default() >= timeout {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn make_id(cwd: &Path) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("clanker-{}-{millis}", short_hash(cwd))
}

fn short_hash(path: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    format!("{:08x}", hasher.finish() as u32)
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn age_label(started_at: u64) -> String {
    let elapsed = epoch_secs().saturating_sub(started_at);
    if elapsed < 60 {
        format!("{elapsed}s")
    } else if elapsed < 3600 {
        format!("{}m", elapsed / 60)
    } else {
        format!("{}h", elapsed / 3600)
    }
}

fn write_err(err: io::Error) -> String {
    format!("write metadata failed: {err}")
}
