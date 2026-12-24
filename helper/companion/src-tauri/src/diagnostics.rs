//! Diagnostic messages on standard error.

use std::fmt;
use std::io::Write;

/// Never pass a URL, credentials or page content: on Linux desktops this output usually
/// ends up in the system journal.
pub fn note(message: fmt::Arguments<'_>) {
    // `eprintln!` panics when standard error has been closed.
    let _ = writeln!(std::io::stderr(), "companion: {message}");
}
