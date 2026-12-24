//! Diagnostic messages on standard error.

use std::fmt;
#[cfg(not(test))]
use std::io::Write;

/// Never pass a URL, credentials or page content: on Linux desktops this output usually
/// ends up in the system journal.
pub fn note(message: fmt::Arguments<'_>) {
    #[cfg(test)]
    LOGGED.lock().unwrap().push(message.to_string());
    // `eprintln!` panics when standard error has been closed.
    #[cfg(not(test))]
    let _ = writeln!(std::io::stderr(), "companion: {message}");
}

#[cfg(test)]
static LOGGED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Every message of the tests that have run so far.
#[cfg(test)]
pub fn logged() -> Vec<String> {
    LOGGED.lock().unwrap().clone()
}
