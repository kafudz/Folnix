use std::{env, process};

use pcmanfm_rust::cli::{parse_args, CliAction, HELP};

fn main() {
    match parse_args(env::args_os().skip(1)) {
        Ok(CliAction::Help) => print!("{HELP}"),
        Ok(CliAction::Version) => println!("pcmanfm-rust {}", env!("CARGO_PKG_VERSION")),
        Ok(CliAction::Run(_options)) => {
            eprintln!(
                "pcmanfm-rust: this build contains the Rust core, but its GTK window manager, \
                 desktop manager, and VFS integration are not implemented yet."
            );
            process::exit(69);
        }
        Err(error) => {
            eprintln!("pcmanfm-rust: {}", error.0);
            eprintln!("Try 'pcmanfm-rust --help' for usage.");
            process::exit(2);
        }
    }
}
