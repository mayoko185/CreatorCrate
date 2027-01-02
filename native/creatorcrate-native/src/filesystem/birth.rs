//! A file's time of birth, asked of the kernel itself.
//!
//! `std::fs::Metadata::created` answers `Unsupported` in every build for a
//! musl target, whatever the kernel and the filesystem know: the standard
//! library reads `statx` only through glibc. The worker is such a build, so
//! its evidence and provenance ask here instead.

use std::os::fd::AsFd;

use rustix::fs::{AtFlags, StatxFlags};

const NANOSECONDS: u32 = 1_000_000_000;

/// The nanoseconds from the Unix epoch to the birth of the open `file`:
/// `None` where the kernel or the filesystem does not tell it
/// (`STATX_BTIME` missing from the answer), or tells a time before the
/// epoch, which no record holds.
pub fn birth_ns(file: impl AsFd) -> Option<u128> {
    let found = rustix::fs::statx(file, c"", AtFlags::EMPTY_PATH, StatxFlags::BTIME).ok()?;
    since_epoch(found.stx_mask, found.stx_btime.tv_sec, found.stx_btime.tv_nsec)
}

fn since_epoch(mask: u32, seconds: i64, nanoseconds: u32) -> Option<u128> {
    if mask & StatxFlags::BTIME.bits() == 0 || nanoseconds >= NANOSECONDS {
        return None;
    }
    let seconds = u128::try_from(seconds).ok()?;
    Some(seconds * u128::from(NANOSECONDS) + u128::from(nanoseconds))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use super::*;

    /// The birth time of the file at `path`, whose filesystem must tell it:
    /// a test of recorded births proves nothing where it does not.
    pub(crate) fn birth_of(path: &Path) -> u128 {
        birth_ns(std::fs::File::open(path).unwrap())
            .unwrap_or_else(|| panic!("the filesystem of {} tells no time of birth", path.display()))
    }

    #[test]
    fn a_birth_is_told_only_where_the_kernel_answered_with_one() {
        let told = StatxFlags::BTIME.bits();
        assert_eq!(since_epoch(told, 1_700_000_000, 123_456_789), Some(1_700_000_000_123_456_789));
        assert_eq!(since_epoch(told | StatxFlags::MTIME.bits(), 0, 1), Some(1));
        assert_eq!(since_epoch(told, i64::MAX, 999_999_999), Some(9_223_372_036_854_775_807_999_999_999));
        // Not answered: whatever the fields hold is not a birth.
        assert_eq!(since_epoch(0, 1_700_000_000, 1), None);
        assert_eq!(since_epoch(StatxFlags::BASIC_STATS.bits(), 1_700_000_000, 1), None);
        // Before the epoch, or no nanoseconds at all.
        assert_eq!(since_epoch(told, -1, 999_999_999), None);
        assert_eq!(since_epoch(told, 1, NANOSECONDS), None);
    }

    /// A file's birth stays as its contents and times change, and another
    /// file put at its name has its own.
    #[test]
    fn the_birth_of_a_file_is_its_own() {
        let scratch = crate::filesystem::workspace::tests::Scratch::new();
        let path = scratch.path.join("a");
        std::fs::write(&path, b"first").unwrap();
        let born = birth_of(&path);
        assert!(born > 0);
        std::fs::write(&path, b"second, longer").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(birth_of(&path), born);
        let other = scratch.path.join("b");
        loop {
            std::fs::write(&other, b"another").unwrap();
            if birth_of(&other) != born {
                break;
            }
            // The clock a filesystem stamps files with is coarse.
            std::fs::remove_file(&other).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::fs::rename(&other, &path).unwrap();
        assert_ne!(birth_of(&path), born);
    }
}
