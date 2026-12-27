//! msfs2xp: the command line converter and a no-argument graphical front end.
//! Windows uses the original native UI; macOS uses the cross-platform GUI.

use clap::Parser;

mod gui;

fn main() {
    #[cfg(target_os = "macos")]
    {
        let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
        if gui::logic::wants_window(&args) {
            if let Err(err) = gui::macos::run() {
                eprintln!("could not start the MSFS2XP window: {err}");
                std::process::exit(1);
            }
            return;
        }
    }
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
        if gui::logic::wants_window(&args) {
            // The window has no use for the console it was started with (a
            // double-click shows one for a moment before this runs).
            // SAFETY: no arguments; detaches the process from its console.
            unsafe {
                winapi::um::wincon::FreeConsole();
            }
            gui::app::run();
            return;
        }
    }
    let cli = msfs2xp::cli::Cli::parse();
    msfs2xp::init_logging(cli.verbose);
    match msfs2xp::run(cli) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("error: {err:#}");
            std::process::exit(1);
        }
    }
}
