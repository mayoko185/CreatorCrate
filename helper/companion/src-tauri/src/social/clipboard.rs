//! Puts text on the clipboard exactly as it is, including line endings and outer spaces.

use std::fmt;

use tauri::AppHandle;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardError {
    /// Other applications would only receive the text before this character.
    ContainsNul,
    /// Another application kept the clipboard open.
    #[cfg_attr(not(windows), allow(dead_code))]
    Busy,
    Unavailable,
}

impl fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ContainsNul => "The text contains a NUL character, which can’t be copied.",
            Self::Busy => "Another app is using the clipboard. Try again.",
            Self::Unavailable => "The clipboard isn’t available. Try again.",
        })
    }
}

/// Copies from an async command. Must not be awaited on the main thread, which it may need.
pub async fn copy(app: &AppHandle, text: String) -> Result<(), ClipboardError> {
    // Waiting for another application must not hold up the windows.
    #[cfg(windows)]
    let copied = {
        let _ = app;
        tauri::async_runtime::spawn_blocking(move || set_unicode_text(&text)).await
    };
    #[cfg(target_os = "linux")]
    let copied = {
        let (sender, copied) = tokio::sync::oneshot::channel();
        let _ = app.run_on_main_thread(move || {
            let _ = sender.send(set_unicode_text(&text));
        });
        copied.await
    };
    copied.unwrap_or(Err(ClipboardError::Unavailable))
}

/// Blocks for a moment if another application is using the clipboard.
///
/// On Linux this must run on the main thread. The clipboard then belongs to Companion: once
/// Companion ends, its content only remains if the desktop has a clipboard manager.
pub fn set_unicode_text(text: &str) -> Result<(), ClipboardError> {
    if text.contains('\0') {
        return Err(ClipboardError::ContainsNul);
    }
    system::set(text)
}

#[cfg(windows)]
mod system {
    use std::mem::ManuallyDrop;
    use std::thread;
    use std::time::Duration;

    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
    };
    use windows::core::w;

    use super::ClipboardError;
    use crate::social::global_memory;

    const ATTEMPTS: u32 = 10;
    const PAUSE: Duration = Duration::from_millis(25);

    /// An invisible window, because emptying the clipboard hands it over to a window, and
    /// setting its content is only documented to work for that owner.
    struct Owner(HWND);

    impl Owner {
        fn create() -> windows::core::Result<Self> {
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    None,
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
            }
            .map(Self)
        }
    }

    impl Drop for Owner {
        fn drop(&mut self) {
            // The content stays on the clipboard.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    pub struct Clipboard;

    impl Clipboard {
        pub fn open(owner: Option<HWND>) -> Result<Self, ClipboardError> {
            for attempt in 0..ATTEMPTS {
                if attempt > 0 {
                    thread::sleep(PAUSE);
                }
                if unsafe { OpenClipboard(owner) }.is_ok() {
                    return Ok(Self);
                }
            }
            Err(ClipboardError::Busy)
        }
    }

    impl Drop for Clipboard {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }

    pub fn set(text: &str) -> Result<(), ClipboardError> {
        let unavailable = |_| ClipboardError::Unavailable;
        let content: Vec<u8> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        // Before emptying the clipboard, so that a failure leaves its content alone.
        let memory = global_memory::copy_of(&content).map_err(unavailable)?;
        // Declared first so that it is destroyed after the clipboard is closed.
        let owner = Owner::create().map_err(unavailable)?;
        let _clipboard = Clipboard::open(Some(owner.0))?;
        unsafe {
            EmptyClipboard().map_err(unavailable)?;
            SetClipboardData(CF_UNICODETEXT.0.into(), Some(HANDLE(memory.0)))
                .map_err(unavailable)?;
        }
        // It belongs to the system now.
        let _ = ManuallyDrop::new(memory);
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod system {
    use gtk::{Clipboard, TargetEntry, TargetFlags, gdk};
    use webkit2gtk::glib::translate::ToGlibPtr;

    use super::ClipboardError;

    /// Everything that means UTF-8, and plain `text/plain`, the only one that some older
    /// editors, terminals and tools ask for. `STRING` and `COMPOUND_TEXT` can't hold every
    /// character.
    const FORMATS: [&str; 3] = ["UTF8_STRING", "text/plain;charset=utf-8", "text/plain"];

    pub fn set(text: &str) -> Result<(), ClipboardError> {
        if !gtk::is_initialized_main_thread() {
            return Err(ClipboardError::Unavailable);
        }
        let clipboard = match gdk::Display::default() {
            Some(display) => Clipboard::for_display(&display, &gdk::SELECTION_CLIPBOARD),
            None => Clipboard::get(&gdk::SELECTION_CLIPBOARD),
        };
        let formats = FORMATS.map(|format| TargetEntry::new(format, TargetFlags::empty(), 0));
        let text = text.to_owned();
        // GTK's `set_text` would turn every line ending into CRLF for applications that ask
        // for `text/plain`, which most do on Wayland.
        let set = clipboard.set_with_data(&formats, move |_, selection, _| {
            selection.set(&selection.target(), 8, text.as_bytes());
        });
        if !set {
            return Err(ClipboardError::Unavailable);
        }
        // Asks a clipboard manager to keep the text after Companion has ended. The safe
        // binding lacks the first function, for which no list means every format from above.
        // SAFETY: this is the main thread, and `clipboard` is valid.
        unsafe {
            gtk::ffi::gtk_clipboard_set_can_store(clipboard.to_glib_none().0, std::ptr::null(), 0);
        }
        clipboard.store();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_that_would_be_cut_off_is_refused() {
        assert_eq!(set_unicode_text("a\0b"), Err(ClipboardError::ContainsNul));
    }

    #[cfg(windows)]
    mod windows_clipboard {
        use std::sync::{Mutex, MutexGuard, PoisonError};

        use windows::Win32::Foundation::HGLOBAL;
        use windows::Win32::System::DataExchange::GetClipboardData;
        use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
        use windows::Win32::System::Ole::CF_UNICODETEXT;

        use super::super::*;

        static CLIPBOARD: Mutex<()> = Mutex::new(());

        /// Keeps other tests away from the clipboard and puts the user's text back.
        struct Borrowed {
            text: Option<Vec<u16>>,
            _guard: MutexGuard<'static, ()>,
        }

        impl Borrowed {
            fn new() -> Self {
                let guard = CLIPBOARD.lock().unwrap_or_else(PoisonError::into_inner);
                Self {
                    text: read(),
                    _guard: guard,
                }
            }
        }

        impl Drop for Borrowed {
            fn drop(&mut self) {
                if let Some(text) = self.text.take().and_then(|text| String::from_utf16(&text).ok())
                {
                    let _ = set_unicode_text(&text);
                }
            }
        }

        /// The code units on the clipboard, without the terminator.
        fn read() -> Option<Vec<u16>> {
            let _clipboard = system::Clipboard::open(None).unwrap();
            unsafe {
                let memory = HGLOBAL(GetClipboardData(CF_UNICODETEXT.0.into()).ok()?.0);
                let units = GlobalLock(memory).cast::<u16>();
                let content = std::slice::from_raw_parts(units, GlobalSize(memory) / 2);
                let end = content.iter().position(|unit| *unit == 0).unwrap();
                let content = content[..end].to_vec();
                let _ = GlobalUnlock(memory);
                Some(content)
            }
        }

        #[test]
        fn text_survives_unchanged() {
            let _borrowed = Borrowed::new();
            for text in [
                "plain ASCII",
                "one\r\ntwo\nthree\rfour\r\n\r\n\n",
                "\n\n  \t leading and trailing \u{a0}  \r\n\r\n",
                "日本語 中文 한국어",
                "e\u{301} vs é, עברית‏ العربية",
                "🎨🚀👨‍👩‍👧‍👦",
                " ",
                "",
            ] {
                assert_eq!(set_unicode_text(text), Ok(()));
                let expected: Vec<u16> = text.encode_utf16().collect();
                assert_eq!(read(), Some(expected), "{text:?}");
            }
            let long = "🎨\r\n".repeat(100_000);
            assert_eq!(set_unicode_text(&long), Ok(()));
            assert_eq!(read(), Some(long.encode_utf16().collect()));
        }

        #[test]
        fn a_clipboard_in_use_is_reported_and_works_again_later() {
            let _borrowed = Borrowed::new();
            set_unicode_text("before").unwrap();
            let in_use = system::Clipboard::open(None).unwrap();
            let blocked = std::thread::spawn(|| set_unicode_text("blocked"));
            assert_eq!(blocked.join().unwrap(), Err(ClipboardError::Busy));
            drop(in_use);
            assert_eq!(read(), Some("before".encode_utf16().collect()));
            assert_eq!(set_unicode_text("after"), Ok(()));
            assert_eq!(read(), Some("after".encode_utf16().collect()));
        }
    }
}
