#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use localmulti_setup_lib::install_ops::{perform_uninstall, silent_install};
use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--uninstall" => {
                if let Err(err) = perform_uninstall() {
                    eprintln!("Uninstall error: {err}");
                    std::process::exit(1);
                }
                return;
            }
            "--silent-install" => {
                let Some(dir) = args.next() else {
                    eprintln!("Missing target directory after --silent-install");
                    std::process::exit(1);
                };
                if let Err(err) = silent_install(&PathBuf::from(dir)) {
                    eprintln!("Silent install error: {err}");
                    std::process::exit(1);
                }
                return;
            }
            _ => {}
        }
    }

    localmulti_setup_lib::run();
}
