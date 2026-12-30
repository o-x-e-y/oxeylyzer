use std::os::windows::io::AsRawHandle;

use oxeylyzer_repl::repl::{Repl, ReplError};
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType},
    System::Console::{
        AllocConsole, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, SetConsoleMode,
    },
};

/// Runs the REPL in a new console window, unless its input is a pipe or a file.
///
/// Attaching to the console of the terminal doesn't work: terminals don't wait for programs with
/// `windows_subsystem = "windows"`, so the shell would read the same input as the REPL.
pub fn run_repl() -> Result<(), ReplError> {
    let input_type = unsafe { GetFileType(std::io::stdin().as_raw_handle()) };
    if matches!(input_type, FILE_TYPE_DISK | FILE_TYPE_PIPE) || unsafe { AllocConsole() } == 0 {
        return Repl::run();
    }
    enable_colors();

    match std::panic::catch_unwind(Repl::run) {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(e)) => println!("Error: {e}"),
        Err(_) => {}
    }

    // The window closes together with the program, and the error with it
    println!("Press Enter to close this window.");
    let _ = std::io::stdin().read_line(&mut String::new());
    std::process::exit(1);
}

/// They are off in a new console, and rustyline only turns them on while it reads a line.
fn enable_colors() {
    let stdout = std::io::stdout().as_raw_handle();
    let mut mode = 0;
    unsafe {
        if GetConsoleMode(stdout, &mut mode) != 0 {
            SetConsoleMode(stdout, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}
