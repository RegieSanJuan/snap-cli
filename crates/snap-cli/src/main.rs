use std::ffi::OsString;
use std::process::ExitCode;

mod browser;
mod platform;

const HELP: &str = "Usage: snap-cli [OPTION]\n\nOptions:\n  -h, --help     Print help\n  -V, --version  Print version";
const VERSION: &str = concat!("snap-cli ", env!("CARGO_PKG_VERSION"));

fn output(args: &[OsString]) -> Option<&'static str> {
    match args {
        [] => Some(HELP),
        [flag] => match flag.to_str() {
            Some("-h" | "--help") => Some(HELP),
            Some("-V" | "--version") => Some(VERSION),
            _ => None,
        },
        _ => None,
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match output(&args) {
        Some(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("Invalid arguments. Run snap-cli --help for usage.");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_version_flags_print_the_binary_name_and_package_version() {
        let expected = format!("snap-cli {}", env!("CARGO_PKG_VERSION"));
        for flag in ["--version", "-V"] {
            assert_eq!(output(&[flag.into()]), Some(expected.as_str()), "{flag}");
        }
    }
}
