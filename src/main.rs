#![forbid(unsafe_code)]

use std::{env, process};

use folnix::cli::{parse_args, CliAction, HELP};

fn main() {
    match parse_args(env::args_os().skip(1)) {
        Ok(CliAction::Help) => print!("{HELP}"),
        Ok(CliAction::Version) => println!("folnix {}", env!("CARGO_PKG_VERSION")),
        Ok(CliAction::FileManagerService) => {
            if let Err(error) = folnix::filemanager1::serve() {
                eprintln!("folnix: {error}");
                process::exit(1);
            }
        }
        Ok(CliAction::SetDefault) => match folnix::filemanager1::set_default() {
            Ok(message) => println!("{message}"),
            Err(error) => {
                eprintln!("folnix: {error}");
                process::exit(1);
            }
        },
        Ok(CliAction::Run(options)) => {
            if let Err(error) = folnix::ui::run(options) {
                eprintln!("folnix: {error}");
                process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("folnix: {}", error.0);
            eprintln!("Try 'folnix --help' for usage.");
            process::exit(2);
        }
    }
}
