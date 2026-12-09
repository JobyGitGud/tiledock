#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use tiledock::app;
use tiledock::types::CliCommand;

fn parse_cli() -> CliCommand {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--snapshot" => {
                let dir = args
                    .next()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("snapshots"));
                return CliCommand::Snapshot { out_dir: dir };
            }
            "--snapshot-demo" => {
                let dir = args
                    .next()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("snapshots-demo"));
                return CliCommand::SnapshotDemo(dir);
            }
            "--restore-icons" => return CliCommand::RestoreIcons,
            _ => {}
        }
    }
    CliCommand::Run
}

fn main() {
    app::install_crash_hook();

    let res = match parse_cli() {
        CliCommand::Run => app::run_app(),
        CliCommand::Snapshot { out_dir } => app::run_snapshot(&out_dir),
        CliCommand::SnapshotDemo(out_dir) => app::run_snapshot_demo(&out_dir),
        CliCommand::RestoreIcons => app::run_restore_icons(),
    };

    if let Err(err) = res {
        app::log_crash_message(&format!("fatal error in main: {err}"));
        eprintln!("tiledock error: {err}");
        std::process::exit(1);
    }
}
