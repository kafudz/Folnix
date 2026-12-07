#![forbid(unsafe_code)]

use std::{env, process};

use pcmanfm_rust::cli::{parse_args, CliAction, HELP};

fn main() {
    match parse_args(env::args_os().skip(1)) {
        Ok(CliAction::Help) => print!("{HELP}"),
        Ok(CliAction::Version) => println!("pcmanfm-rust {}", env!("CARGO_PKG_VERSION")),
        Ok(CliAction::Run(options)) => {
            if let Err(error) = pcmanfm_rust::ui::run(options) {
                eprintln!("pcmanfm-rust: {error}");
                process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("pcmanfm-rust: {}", error.0);
            eprintln!("Try 'pcmanfm-rust --help' for usage.");
            process::exit(2);
        }
    }
}
