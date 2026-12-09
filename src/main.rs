#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use tiledock::app;
use tiledock::config;
use tiledock::desktop_icons;
use tiledock::types::CliCommand;

fn parse_cli_args<I, S>(args: I) -> CliCommand
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_ref() {
            "--worker" => return CliCommand::RunWorker,
            "--no-watchdog" => return CliCommand::RunDirect,
            "--snapshot" => {
                let dir = iter
                    .next()
                    .map(|s| PathBuf::from(s.as_ref()))
                    .unwrap_or_else(|| PathBuf::from("snapshots"));
                return CliCommand::Snapshot { out_dir: dir };
            }
            "--snapshot-demo" => {
                let dir = iter
                    .next()
                    .map(|s| PathBuf::from(s.as_ref()))
                    .unwrap_or_else(|| PathBuf::from("snapshots-demo"));
                return CliCommand::SnapshotDemo(dir);
            }
            "--restore-icons" => return CliCommand::RestoreIcons,
            _ => {}
        }
    }
    CliCommand::Run
}

fn parse_cli() -> CliCommand {
    parse_cli_args(std::env::args().skip(1))
}

fn main() {
    app::install_crash_hook();

    let res = match parse_cli() {
        CliCommand::Run => app::run_guardian(),
        CliCommand::RunWorker | CliCommand::RunDirect => app::run_app_worker(),
        CliCommand::Snapshot { out_dir } => app::run_snapshot(&out_dir),
        CliCommand::SnapshotDemo(out_dir) => app::run_snapshot_demo(&out_dir),
        CliCommand::RestoreIcons => app::run_restore_icons(),
    };

    if let Err(err) = res {
        desktop_icons::emergency_restore_listview_rgn();
        app::log_crash_message(&format!("fatal error in main: {err}"));
        config::append_event_log("fatal", &format!("fatal error in main: {err}"));
        eprintln!("tiledock error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cli_supports_guardian_worker_direct_and_utility_flags() {
        assert_eq!(parse_cli_args::<[&str; 0], &str>([]), CliCommand::Run);
        assert_eq!(parse_cli_args(["--worker"]), CliCommand::RunWorker);
        assert_eq!(parse_cli_args(["--no-watchdog"]), CliCommand::RunDirect);
        assert_eq!(parse_cli_args(["--restore-icons"]), CliCommand::RestoreIcons);
        assert_eq!(
            parse_cli_args(["--snapshot", "out"]),
            CliCommand::Snapshot {
                out_dir: PathBuf::from("out")
            }
        );
        assert_eq!(
            parse_cli_args(["--snapshot-demo", "demo"]),
            CliCommand::SnapshotDemo(PathBuf::from("demo"))
        );
    }
}
