// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod console;

use oxeylyzer_repl::repl::ReplError;

fn main() -> Result<(), ReplError> {
    if std::env::args().any(|arg| arg == "--repl") {
        #[cfg(windows)]
        return console::run_repl();
        #[cfg(not(windows))]
        return oxeylyzer_repl::repl::Repl::run();
    }

    oxeylyzer_tauri_lib::run();
    Ok(())
}
