//! Secret entry through the controlling terminal (NAA-WP7-B-D07): the only
//! channel through which the reconstruction's new operator password enters
//! the process. Never standard input, arguments, the environment or a file.
//!
//! The terminal (`/dev/tty`) is put in noncanonical mode with echo off, one
//! byte at a time, so the kernel's canonical line limit (4,095 bytes on
//! Linux) never truncates an entry silently; erase (DEL or backspace) and
//! line kill (`^U`) are handled here. Signal generation stays on: an
//! interrupt, quit, hangup or termination signal received while the
//! terminal is changed restores its saved state before the signal's default
//! action ends the process, and every ordinary exit restores it on drop. A
//! terminal stop request (`^Z`, `SIGTSTP`) cancels the entry instead of
//! suspending the process: its handler restores the saved state at once and
//! the interrupted read ends the entry ([`EntryError::Suspended`]), so no
//! stopped process ever holds the terminal with echo off. Entry happens
//! before the reconstruction commits anything, so a cancelled or interrupted
//! entry changes nothing durable. `SIGKILL` and `SIGSTOP` cannot be caught:
//! after either the terminal keeps the changed state (until the process
//! continues, for `SIGSTOP`), which the process cannot prevent; `stty sane`
//! restores it.
//!
//! An entry ends at a line feed or carriage return. End of input (`^D` on an
//! empty entry, or a closed terminal) cancels it. Its bytes are held in one
//! buffer reserved once at the supported credential-input bound and cleared
//! on release; an erased character's bytes and a killed line's are cleared
//! before they leave the entry, so none remains in the buffer's spare
//! capacity. More than the bound is refused as beyond it (a resource bound,
//! never a credential rule). Decoding as UTF-8 and the conversion to UTF-16
//! units for the password rules happen in the caller. Copies outside this
//! buffer (the kernel's terminal queues, compiler temporaries) are not
//! controlled here.

use std::os::fd::{AsRawFd as _, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use zeroize::Zeroizing;

/// Why an entry was not read. Nothing here carries input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryError {
    /// There is no controlling terminal to read from.
    NoTerminal(Errno),
    /// The terminal's state could not be read or changed.
    Mode(Errno),
    /// Reading or writing the terminal failed.
    Io(Errno),
    /// The entry was cancelled (end of input).
    Cancelled,
    /// The entry was cancelled by a terminal stop request (`^Z`).
    Suspended,
    /// The entry holds more bytes than the supported credential-input bound.
    Bound,
}

impl std::fmt::Display for EntryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EntryError::NoTerminal(errno) => write!(f, "no controlling terminal is available for the password ({errno}); it is never read from standard input, arguments, the environment or a file"),
            EntryError::Mode(errno) => write!(f, "the terminal's echo could not be controlled: {errno}"),
            EntryError::Io(errno) => write!(f, "the terminal could not be read: {errno}"),
            EntryError::Cancelled => f.write_str("the password entry was cancelled"),
            EntryError::Suspended => f.write_str("the password entry was cancelled by a stop request (^Z); the terminal was restored and nothing was changed"),
            EntryError::Bound => f.write_str("the entry exceeds the supported credential input bound"),
        }
    }
}

/// The terminal's descriptor and saved state, for the signal handler.
static TERMINAL_FD: AtomicI32 = AtomicI32::new(-1);
static SAVED_SET: AtomicBool = AtomicBool::new(false);
/// Written once before the handler is installed and only read by it.
static mut SAVED: std::mem::MaybeUninit<libc::termios> = std::mem::MaybeUninit::uninit();

/// Set by a terminal stop request during entry.
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Signals whose handler restores the terminal and re-raises (the last,
/// `SIGTSTP`, cancels the entry instead: [`restore_and_cancel`]).
const SIGNALS: [libc::c_int; 5] = [libc::SIGINT, libc::SIGQUIT, libc::SIGHUP, libc::SIGTERM, libc::SIGTSTP];

/// Restores the saved terminal state. Only async-signal-safe calls.
fn restore_saved() {
    let fd = TERMINAL_FD.load(Ordering::SeqCst);
    if fd >= 0 && SAVED_SET.load(Ordering::SeqCst) {
        // SAFETY: SAVED was fully written before SAVED_SET was set and the
        // handler installed; tcsetattr is async-signal-safe.
        unsafe {
            libc::tcsetattr(fd, libc::TCSANOW, (&raw const SAVED).cast::<libc::termios>());
        }
    }
}

/// Restores the saved terminal state, then lets the signal take its default
/// action. Only async-signal-safe calls.
extern "C" fn restore_and_reraise(signal: libc::c_int) {
    restore_saved();
    // SAFETY: restoring the default disposition and re-raising the signal.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

/// `SIGTSTP`: restores the saved terminal state and marks the entry
/// cancelled; the process is not suspended. Installed without `SA_RESTART`,
/// so the read it interrupts returns `EINTR` and the entry ends. Only
/// async-signal-safe calls.
extern "C" fn restore_and_cancel(_: libc::c_int) {
    restore_saved();
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

/// The controlling terminal, changed for secret entry until dropped.
pub(crate) struct Terminal {
    fd: OwnedFd,
    saved: libc::termios,
    previous: [libc::sigaction; SIGNALS.len()],
}

/// Reinstates `previous` for the first `count` of [`SIGNALS`].
fn reinstate(previous: &[libc::sigaction; SIGNALS.len()], count: usize) {
    for (signal, previous) in SIGNALS.iter().zip(previous.iter()).take(count) {
        // SAFETY: reinstating the disposition that sigaction reported.
        unsafe {
            libc::sigaction(*signal, previous, std::ptr::null_mut());
        }
    }
}

/// Clears an erased character's bytes (its UTF-8 continuation bytes too)
/// before they leave `entry`, so none remains in its spare capacity.
fn erase_character(entry: &mut Vec<u8>) {
    while let Some(last) = entry.last_mut() {
        let byte = *last;
        zeroize::Zeroize::zeroize(last);
        entry.truncate(entry.len() - 1);
        if byte & 0xC0 != 0x80 {
            break;
        }
    }
}

fn last_errno() -> Errno {
    Errno::from_raw_os_error(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO))
}

impl Terminal {
    /// Opens the controlling terminal and turns echo and canonical input
    /// off, discarding any type-ahead.
    pub(crate) fn open() -> Result<Terminal, EntryError> {
        let fd = rustix::fs::open("/dev/tty", OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())
            .map_err(EntryError::NoTerminal)?;
        // SAFETY: a zeroed termios is valid storage that tcgetattr fills.
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: fd is an open terminal descriptor; saved is valid storage.
        if unsafe { libc::tcgetattr(fd.as_raw_fd(), &mut saved) } != 0 {
            return Err(EntryError::Mode(Errno::from_raw_os_error(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO))));
        }
        // SAFETY: written before SAVED_SET is set and the handlers are
        // installed; only one terminal is changed at a time in this process.
        unsafe {
            (*(&raw mut SAVED)).write(saved);
        }
        TERMINAL_FD.store(fd.as_raw_fd(), Ordering::SeqCst);
        SAVED_SET.store(true, Ordering::SeqCst);
        STOP_REQUESTED.store(false, Ordering::SeqCst);
        // SAFETY: zeroed sigaction structures are valid storage.
        let mut previous: [libc::sigaction; SIGNALS.len()] = unsafe { std::mem::zeroed() };
        for (index, signal) in SIGNALS.iter().enumerate() {
            let handler = if *signal == libc::SIGTSTP { restore_and_cancel as *const () as usize } else { restore_and_reraise as *const () as usize };
            // SAFETY: installing a handler that only restores the terminal
            // and re-raises or marks the entry cancelled; no SA_RESTART, so
            // a blocked read returns EINTR; the previous disposition is kept
            // to restore.
            let installed = unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = handler;
                libc::sigemptyset(&mut action.sa_mask);
                libc::sigaction(*signal, &action, &mut previous[index])
            };
            if installed != 0 {
                let errno = last_errno();
                reinstate(&previous, index);
                SAVED_SET.store(false, Ordering::SeqCst);
                TERMINAL_FD.store(-1, Ordering::SeqCst);
                return Err(EntryError::Mode(errno));
            }
        }
        let terminal = Terminal { fd, saved, previous };
        let mut changed = saved;
        changed.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON);
        changed.c_cc[libc::VMIN] = 1;
        changed.c_cc[libc::VTIME] = 0;
        // SAFETY: fd is the open terminal; changed is a valid termios.
        if unsafe { libc::tcsetattr(terminal.fd.as_raw_fd(), libc::TCSAFLUSH, &changed) } != 0 {
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            return Err(EntryError::Mode(Errno::from_raw_os_error(errno)));
        }
        Ok(terminal)
    }

    /// Writes `text` (nonsecret) to the terminal.
    pub(crate) fn say(&self, text: &str) -> Result<(), EntryError> {
        let mut rest = text.as_bytes();
        while !rest.is_empty() {
            stopped()?;
            match rustix::io::write(&self.fd, rest) {
                Ok(0) => return Err(EntryError::Io(Errno::IO)),
                Ok(n) => rest = &rest[n..],
                Err(Errno::INTR) => {}
                Err(errno) => return Err(EntryError::Io(errno)),
            }
        }
        Ok(())
    }

    /// Prompts with `prompt` and reads one entry of at most `bound` bytes,
    /// without echo, into a buffer reserved once for `bound + 1` bytes and
    /// cleared on release.
    pub(crate) fn entry(&self, prompt: &str, bound: usize) -> Result<Zeroizing<Vec<u8>>, EntryError> {
        self.say(prompt)?;
        let mut entry = Zeroizing::new(Vec::with_capacity(bound + 1));
        let mut byte = Zeroizing::new([0u8; 1]);
        loop {
            stopped()?;
            match rustix::io::read(&self.fd, byte.as_mut_slice()) {
                Ok(0) => return Err(EntryError::Cancelled),
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(errno) => return Err(EntryError::Io(errno)),
            }
            match byte[0] {
                b'\n' | b'\r' => break,
                // End of input on an empty entry.
                0x04 if entry.is_empty() => return Err(EntryError::Cancelled),
                // Erase one character: its UTF-8 continuation bytes too.
                0x7F | 0x08 => erase_character(&mut entry),
                // Line kill.
                0x15 => zeroize::Zeroize::zeroize(&mut *entry),
                value => {
                    if entry.len() == bound {
                        return Err(EntryError::Bound);
                    }
                    entry.push(value);
                }
            }
        }
        self.say("\n")?;
        Ok(entry)
    }
}

impl Drop for Terminal {
    /// Restores the saved state and the previous signal dispositions.
    fn drop(&mut self) {
        // SAFETY: restoring the state saved at opening on the same open
        // terminal, then the dispositions replaced at opening.
        unsafe {
            libc::tcsetattr(self.fd.as_raw_fd(), libc::TCSAFLUSH, &self.saved);
        }
        SAVED_SET.store(false, Ordering::SeqCst);
        TERMINAL_FD.store(-1, Ordering::SeqCst);
        reinstate(&self.previous, SIGNALS.len());
    }
}

/// The entry's cancellation by a stop request, once one arrived.
fn stopped() -> Result<(), EntryError> {
    if STOP_REQUESTED.load(Ordering::SeqCst) { Err(EntryError::Suspended) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// N4: erased bytes, a multibyte character's included, are cleared
    /// before they leave the entry; none remains in the spare capacity.
    #[test]
    fn erased_password_bytes_are_cleared_before_removal() {
        let mut entry: Vec<u8> = Vec::with_capacity(16);
        entry.extend_from_slice("pwé€".as_bytes());
        let written = entry.len();
        erase_character(&mut entry);
        assert_eq!(entry, "pwé".as_bytes());
        erase_character(&mut entry);
        assert_eq!(entry, b"pw");
        erase_character(&mut entry);
        assert_eq!(entry, b"p");
        let spare = entry.spare_capacity_mut();
        // SAFETY: every byte read was written (initialized) before it was
        // erased; only those are read.
        let cleared: Vec<u8> = spare[..written - 1].iter().map(|byte| unsafe { byte.assume_init_read() }).collect();
        assert!(cleared.iter().all(|byte| *byte == 0), "{cleared:?}");
        erase_character(&mut entry);
        erase_character(&mut entry);
        assert!(entry.is_empty());
        // SAFETY: as above.
        assert_eq!(unsafe { entry.spare_capacity_mut()[0].assume_init_read() }, 0);
        // A killed line is cleared in place and through the spare capacity.
        let mut line: Vec<u8> = Vec::with_capacity(8);
        line.extend_from_slice(b"secret");
        zeroize::Zeroize::zeroize(&mut line);
        assert!(line.is_empty());
        // SAFETY: as above.
        assert!(line.spare_capacity_mut()[..6].iter().all(|byte| unsafe { byte.assume_init_read() } == 0));
    }
}
