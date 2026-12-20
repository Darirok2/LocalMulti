#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use localmulti_setup_lib::install_ops::{
    perform_uninstall_with_options, silent_install_with_options,
};
use std::path::PathBuf;

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let mut idx = 0usize;
    while idx < raw_args.len() {
        match raw_args[idx].as_str() {
            "--uninstall" => {
                if let Err(err) = perform_uninstall_with_options(true, None) {
                    eprintln!("Uninstall error: {err}");
                    std::process::exit(1);
                }
                return;
            }
            "--silent-uninstall" => {
                if let Err(err) = perform_uninstall_with_options(false, None) {
                    eprintln!("Silent uninstall error: {err}");
                    std::process::exit(1);
                }
                return;
            }
            "--silent-install" => {
                let Some(dir) = raw_args.get(idx + 1).filter(|d| !d.starts_with('-')) else {
                    eprintln!("Missing target directory after --silent-install");
                    std::process::exit(1);
                };
                let relaunch = raw_args.iter().any(|a| a == "--relaunch");
                if let Err(err) = silent_install_with_options(&PathBuf::from(dir), relaunch) {
                    eprintln!("Silent install error: {err}");
                    std::process::exit(1);
                }
                return;
            }
            _ => {}
        }
        idx += 1;
    }

    let launched_as_uninstaller = std::env::current_exe()
        .ok()
        .and_then(|p| {
            p.file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
        })
        .is_some_and(|stem| stem.contains("uninstall"));
    if launched_as_uninstaller {
        if let Err(err) = perform_uninstall_with_options(true, None) {
            eprintln!("Uninstall error: {err}");
            std::process::exit(1);
        }
        return;
    }

    localmulti_setup_lib::run();
}
