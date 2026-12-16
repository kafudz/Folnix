#![forbid(unsafe_code)]

use std::{env, process};

use rustfm::cli::{parse_args, CliAction, HELP};

fn main() {
    match parse_args(env::args_os().skip(1)) {
        Ok(CliAction::Help) => print!("{HELP}"),
        Ok(CliAction::Version) => println!("rustfm {}", env!("CARGO_PKG_VERSION")),
        Ok(CliAction::Run(options)) => {
            if let Err(error) = rustfm::ui::run(options) {
                eprintln!("rustfm: {error}");
                process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("rustfm: {}", error.0);
            eprintln!("Try 'rustfm --help' for usage.");
            process::exit(2);
        }
    }
}
