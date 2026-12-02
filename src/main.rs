use anyhow::{Context, Result, ensure};
use beforeline::{FileRecord, Monitor, Vault, ask, compare, preview, restore, verify};
use clap::{Parser, Subcommand};
use serde::Serialize;
use std::{
    io::{self, Write},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

#[cfg(feature = "desktop")]
mod demo;
#[cfg(feature = "desktop")]
mod desktop;
#[cfg(feature = "desktop")]
mod theme;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    #[arg(long, global = false, conflicts_with = "demo")]
    vault: Option<PathBuf>,
    #[arg(long)]
    demo: bool,
    #[arg(long, hide = true)]
    capture: Option<PathBuf>,
    #[arg(long, hide = true, requires = "capture")]
    capture_history: bool,
    #[arg(long, hide = true, requires = "capture")]
    capture_compact: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Set up a vault outside the folder you want to protect.
    Init {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        vault: PathBuf,
    },
    /// Save the current versions of the folder's files.
    Checkpoint {
        #[arg(long)]
        vault: PathBuf,
        #[arg(long, default_value = "Manual checkpoint")]
        label: String,
        /// Save a named checkpoint even when the files are unchanged.
        #[arg(long)]
        force: bool,
    },
    /// List the saved checkpoints, newest first.
    History {
        #[arg(long)]
        vault: PathBuf,
    },
    /// Compare two checkpoints by file content and path.
    Diff {
        #[arg(long)]
        vault: PathBuf,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
    },
    /// Show a UTF-8 text diff for one path between two checkpoints.
    Preview {
        #[arg(long)]
        vault: PathBuf,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
        #[arg(long)]
        path: String,
    },
    /// Recover a checkpoint into a new folder inside the specified parent.
    Recover {
        #[arg(long)]
        vault: PathBuf,
        #[arg(long)]
        at: String,
        #[arg(long)]
        into: PathBuf,
        /// Limit recovery to these snapshot-relative paths.
        #[arg(long)]
        path: Vec<String>,
    },
    /// Watch for changes and print a JSON checkpoint record per saved version.
    Watch {
        #[arg(long)]
        vault: PathBuf,
        /// Stop after this many seconds. Omit to watch until interrupted.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=86_400))]
        for_seconds: Option<u64>,
    },
    /// Verify the bytes in the vault against their stored content hashes.
    Verify {
        #[arg(long)]
        vault: PathBuf,
    },
    /// Query saved changes, file locations, recovery, or vault integrity.
    Ask {
        #[arg(long)]
        vault: PathBuf,
        #[arg(long)]
        question: String,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
    },
}

fn main() -> Result<()> {
    let args = Args::parse();
    let Some(command) = args.command else {
        return open_desktop(
            args.vault,
            args.demo,
            args.capture,
            args.capture_history,
            args.capture_compact,
        );
    };
    ensure!(
        args.vault.is_none() && !args.demo && args.capture.is_none(),
        "Desktop options cannot be combined with a command. See `beforeline --help`."
    );
    match command {
        Command::Init { root, vault } => {
            let vault = Vault::create(&vault, &root)?;
            print_json(&serde_json::json!({"root": vault.root(), "vault": vault.location()}))
        }
        Command::Checkpoint {
            vault,
            label,
            force,
        } => print_json(&Vault::open(&vault)?.checkpoint(&label, force)?),
        Command::History { vault } => print_json(&Vault::open(&vault)?.history()?),
        Command::Diff { vault, from, to } => {
            let vault = Vault::open(&vault)?;
            print_json(&compare(&vault.snapshot(&from)?, &vault.snapshot(&to)?))
        }
        Command::Preview {
            vault,
            from,
            to,
            path,
        } => {
            let vault = Vault::open(&vault)?;
            let before = vault.snapshot(&from)?;
            let after = vault.snapshot(&to)?;
            let entry: (Option<&FileRecord>, Option<&FileRecord>) =
                (before.files.get(&path), after.files.get(&path));
            ensure!(
                entry.0.is_some() || entry.1.is_some(),
                "File is absent from both checkpoints: {path}"
            );
            print_json(&preview(&vault, entry.0, entry.1)?)
        }
        Command::Recover {
            vault,
            at,
            into,
            path,
        } => {
            let vault = Vault::open(&vault)?;
            print_json(&restore(&vault, &vault.snapshot(&at)?, &into, &path)?)
        }
        Command::Watch { vault, for_seconds } => watch(Vault::open(&vault)?, for_seconds),
        Command::Verify { vault } => {
            let report = verify(&Vault::open(&vault)?)?;
            print_json(&report)?;
            ensure!(
                report.issues.is_empty(),
                "Vault integrity check found errors."
            );
            Ok(())
        }
        Command::Ask {
            vault,
            question,
            from,
            to,
        } => {
            let vault = Vault::open(&vault)?;
            let history = vault.history()?;
            let after = to
                .as_deref()
                .or_else(|| history.first().map(|entry| entry.id.as_str()))
                .context("Save a checkpoint before searching file history.")?;
            let index = history
                .iter()
                .position(|entry| entry.id == after)
                .context("The selected comparison checkpoint is absent from the vault.")?;
            let before = from
                .as_deref()
                .or_else(|| history.get(index + 1).map(|entry| entry.id.as_str()));
            ensure!(
                before.is_none_or(|id| history.iter().any(|entry| entry.id == id)),
                "The selected reference checkpoint is absent from the vault."
            );
            print_json(&ask(&vault, &history, before, after, &question)?)
        }
    }
}

fn print_json(value: &impl Serialize) -> Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, value)?;
    output.write_all(b"\n").context("write output")?;
    output.flush().context("flush output")
}

fn watch(vault: Vault, seconds: Option<u64>) -> Result<()> {
    let monitor = Monitor::start(vault)?;
    let deadline = seconds.map(|seconds| Instant::now() + Duration::from_secs(seconds));
    loop {
        while let Some(event) = monitor.try_event() {
            match event {
                Ok(Some(checkpoint)) => print_json(&checkpoint)?,
                Ok(None) => {}
                Err(error) => eprintln!("{error}"),
            }
        }
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(feature = "desktop")]
fn open_desktop(
    vault: Option<PathBuf>,
    demo: bool,
    capture: Option<PathBuf>,
    capture_history: bool,
    capture_compact: bool,
) -> Result<()> {
    if demo {
        let (_fixture, vault) = demo::create()?;
        return desktop::run(Some(vault), capture, capture_history, capture_compact);
    }
    desktop::run(
        vault.as_deref().map(Vault::open).transpose()?,
        capture,
        capture_history,
        capture_compact,
    )
}

#[cfg(not(feature = "desktop"))]
fn open_desktop(_: Option<PathBuf>, _: bool, _: Option<PathBuf>, _: bool, _: bool) -> Result<()> {
    anyhow::bail!("Desktop support is disabled. Pass a command or rebuild with default features.");
}
