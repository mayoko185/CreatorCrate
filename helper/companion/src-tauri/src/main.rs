#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    // Must come first: an installer waits for this, whether or not Companion is running.
    if let Some(finished) = creatorcrate_companion::maintain() {
        return finished;
    }
    if let Err(error) = creatorcrate_companion::run() {
        eprintln!("CreatorCrate Companion could not start: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
