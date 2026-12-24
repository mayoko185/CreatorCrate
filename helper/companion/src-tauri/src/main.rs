#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Err(error) = creatorcrate_companion::run() {
        eprintln!("CreatorCrate Companion could not start: {error}");
        std::process::exit(1);
    }
}
