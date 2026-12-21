//! Repository automation. Run `cargo xtask help` for the commands.

mod bench;

use std::process::ExitCode;

const HELP: &str = "\
Usage: cargo xtask <command>

Commands:
  bench           Run the browser CLI benchmark and write raw results
  bench-report    Print the tables for one run, and check gate eligibility
  bench-compare   Check repeatability between two runs
  bench-cleanup   Finish the cleanup of an interrupted run
  fixtures        Serve the offline fixtures until interrupted
  help            Print this message

Run `cargo xtask <command> --help` for a command's options.";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "help".to_owned());
    let rest: Vec<String> = args.collect();
    let result = match command.as_str() {
        "bench" => bench::run(&rest),
        "bench-report" => bench::report(&rest),
        "bench-compare" => bench::compare(&rest),
        "bench-cleanup" => bench::cleanup(&rest),
        "fixtures" => bench::fixtures(&rest),
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown command `{other}`\n\n{HELP}")),
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}
