//! Movable global memory, which both the clipboard and OLE use to hand over data.

use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::core::{Error, Owned, Result};

/// A new block with a copy of `bytes`. It is freed when dropped, so whoever passes it on has
/// to forget it.
pub fn copy_of(bytes: &[u8]) -> Result<Owned<HGLOBAL>> {
    // SAFETY: the block is new, at least as long as `bytes`, and only written while locked.
    unsafe {
        let memory = Owned::new(GlobalAlloc(GMEM_MOVEABLE, bytes.len())?);
        let target = GlobalLock(*memory);
        if target.is_null() {
            return Err(Error::from_thread());
        }
        target
            .cast::<u8>()
            .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        // Also "fails", but without an error code, when nothing holds the lock any more.
        if let Err(error) = GlobalUnlock(*memory)
            && error.code().is_err()
        {
            return Err(error);
        }
        Ok(memory)
    }
}
