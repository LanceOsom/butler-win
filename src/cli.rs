//! Zero-dependency CLI mode for setup, config validation, dry-run preview, and undo.

use crate::config::{AppPaths, Config, Preset};
use crate::engine::Engine;
use crate::instance::{mutex_name_for, SingleInstanceGuard};
use crate::journal::Journal;
use crate::preview;
use std::path::PathBuf;
use std::time::SystemTime;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn attach_parent_console() {
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };
    // Keep redirected pipes (e.g. automated tests or shell redirection) untouched.
    // SAFETY: GetStdHandle only reads the process handle table.
    let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if out.is_null() {
        // SAFETY: safe best-effort attach to parent console for interactive Windows GUI subsystem runs.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

fn help_text() -> &'static str {
    concat!(
        "Butler ",
        env!("CARGO_PKG_VERSION"),
        " — lightweight, crash-safe file organizer for Windows\n",
        "\n",
        "Usage:\n",
        "  butler                              Start the system tray app\n",
        "  butler --help                       Show this help message\n",
        "  butler --version                    Show version information\n",
        "  butler --init [--preset NAME]       Write starter rules.toml (never overwrites)\n",
        "                                      Presets: minimal, standard (default), organized\n",
        "  butler --check-config [--config P]  Validate rules.toml without moving files\n",
        "  butler --preview [--config P]       Print a read-only sorting preview\n",
        "  butler --undo                       Undo the most recent batch of moves\n",
        "\n",
        "Environment:\n",
        "  BUTLER_WIN_HOME                     Isolated state directory (default: %APPDATA%\\ButlerWin)\n"
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Init { preset: Preset },
    CheckConfig { config: Option<PathBuf> },
    Preview { config: Option<PathBuf> },
    Undo,
}

fn parse_args(args: &[String]) -> Result<Option<Command>, String> {
    if args.is_empty() {
        return Ok(None);
    }
    let mut i = 0;
    let mut cmd: Option<Command> = None;
    let mut preset: Option<Preset> = None;
    let mut config: Option<PathBuf> = None;

    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(Some(Command::Help)),
            "-V" | "--version" => return Ok(Some(Command::Version)),
            "--init" => {
                cmd = Some(Command::Init {
                    preset: Preset::Standard,
                })
            }
            "--check-config" => cmd = Some(Command::CheckConfig { config: None }),
            "--preview" => cmd = Some(Command::Preview { config: None }),
            "--undo" => cmd = Some(Command::Undo),
            "--preset" => {
                i += 1;
                let val = args.get(i).ok_or("missing value for --preset")?;
                preset = Some(Preset::parse(val).ok_or_else(|| {
                    format!("unknown preset '{val}' (expected minimal, standard, or organized)")
                })?);
            }
            "--config" => {
                i += 1;
                let val = args.get(i).ok_or("missing value for --config")?;
                config = Some(PathBuf::from(val));
            }
            other => {
                return Err(format!(
                    "unknown argument: {other}\nRun 'butler --help' for usage."
                ))
            }
        }
        i += 1;
    }

    match cmd {
        Some(Command::Init { .. }) => Ok(Some(Command::Init {
            preset: preset.unwrap_or(Preset::Standard),
        })),
        Some(Command::CheckConfig { .. }) => Ok(Some(Command::CheckConfig { config })),
        Some(Command::Preview { .. }) => Ok(Some(Command::Preview { config })),
        Some(other) => Ok(Some(other)),
        None => Err("no command specified\nRun 'butler --help' for usage.".into()),
    }
}

fn paths_with_override(config: Option<PathBuf>) -> Result<AppPaths, String> {
    let mut paths = AppPaths::resolve()?;
    if let Some(p) = config {
        paths.rules = p;
    }
    Ok(paths)
}

/// If CLI arguments were passed, runs the command and returns its exit code.
/// Returns `None` when invoked with no arguments (start the tray app).
pub fn maybe_run() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return None;
    }
    attach_parent_console();
    let cmd = match parse_args(&args) {
        Ok(Some(c)) => c,
        Ok(None) => return None,
        Err(e) => {
            eprintln!("error: {e}");
            return Some(2);
        }
    };
    let code = match execute(cmd) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    };
    Some(code)
}

fn execute(cmd: Command) -> Result<(), String> {
    match cmd {
        Command::Help => {
            print!("{}", help_text());
            Ok(())
        }
        Command::Version => {
            println!("butler {VERSION}");
            Ok(())
        }
        Command::Init { preset } => {
            let paths = AppPaths::resolve()?;
            Config::init_file(&paths, preset)?;
            println!(
                "Created starter config (Preview Mode enabled, no files will move until you opt in):\n{}",
                paths.rules.display()
            );
            Ok(())
        }
        Command::CheckConfig { config } => {
            let paths = paths_with_override(config)?;
            let cfg = Config::load_existing(&paths)?;
            let enabled: Vec<&str> = cfg
                .folders
                .iter()
                .filter(|f| f.enabled)
                .map(|f| f.name.as_str())
                .collect();
            let mode = if cfg.general.dry_run {
                "preview (dry_run = true)"
            } else {
                "live (dry_run = false)"
            };
            println!("Config OK: {}", paths.rules.display());
            println!("Mode: {mode}");
            println!(
                "Enabled folders: {}",
                if enabled.is_empty() {
                    "none".to_string()
                } else {
                    enabled.join(", ")
                }
            );
            println!(
                "Custom rules: {} | Focus profiles: {}",
                cfg.rules.len(),
                cfg.profiles.len()
            );
            Ok(())
        }
        Command::Preview { config } => {
            let paths = paths_with_override(config)?;
            let cfg = Config::load_existing(&paths)?;
            let engine =
                Engine::new(cfg, paths).map_err(|e| format!("could not open journal: {e}"))?;
            let report = preview::build_report(&engine, SystemTime::now());
            print!("{}", preview::format_report(&report));
            Ok(())
        }
        Command::Undo => {
            let paths = AppPaths::resolve()?;
            let mutex_name = mutex_name_for(&paths.dir, paths.is_sandboxed);
            let _guard = SingleInstanceGuard::acquire(&mutex_name).ok_or_else(|| {
                "Butler is already running — use 'Undo Last Move' in the system tray, or quit Butler first".to_string()
            })?;
            let mut journal =
                Journal::open(&paths).map_err(|e| format!("could not open journal: {e}"))?;
            let report = journal.undo_last()?;
            for p in &report.restored {
                println!("Restored: {}", p.display());
            }
            for (p, why) in &report.blocked {
                println!("Blocked: {} ({why})", p.display());
            }
            Ok(())
        }
    }
}
