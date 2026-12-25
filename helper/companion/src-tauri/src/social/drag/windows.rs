use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_DVASPECT,
    DV_E_FORMATETC, DV_E_LINDEX, DV_E_TYMED, E_INVALIDARG, E_NOTIMPL, E_POINTER,
    S_OK,
};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
    IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop, IDropSource,
    IDropSource_Impl, OleInitialize, OleUninitialize,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
use windows::core::{BOOL, HRESULT, Ref, Result, implement};

use super::{DragOutcome, ValidatedFiles, drop_files};
use crate::social::global_memory;

/// Drags the files from where the pointer is now, and returns when the drag has ended.
///
/// Must run on the thread of the window, outside of WebView event handlers. The window stays
/// responsive because OLE keeps delivering its messages.
pub fn run(files: &ValidatedFiles) -> DragOutcome {
    // The page's report takes a moment. Without a button to wait for, OLE would drop the
    // files at once on whatever is below the pointer.
    if !primary_button_is_down() {
        return DragOutcome::Cancelled;
    }
    drag(files, DropSource.into())
}

fn drag(files: &ValidatedFiles, source: IDropSource) -> DragOutcome {
    let _ole = match Ole::initialize() {
        Ok(ole) => ole,
        Err(error) => return failed(error.code()),
    };
    let data: IDataObject = FileData::new(files).into();
    let mut effect = DROPEFFECT_NONE;
    // SAFETY: both objects and `effect` outlive the call, and OLE is initialised.
    let result = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
    classify(result, effect)
}

fn classify(result: HRESULT, effect: DROPEFFECT) -> DragOutcome {
    match result {
        DRAGDROP_S_CANCEL => DragOutcome::Cancelled,
        DRAGDROP_S_DROP if effect.contains(DROPEFFECT_COPY) => DragOutcome::Copied,
        DRAGDROP_S_DROP => DragOutcome::Rejected,
        error => failed(error),
    }
}

fn failed(error: HRESULT) -> DragOutcome {
    DragOutcome::Failed(format!("Windows reported error 0x{:08X}.", error.0))
}

/// Keeps OLE initialised on this thread.
struct Ole(PhantomData<*const ()>);

impl Ole {
    /// Fails on threads that joined the multithreaded apartment, which can't drag.
    fn initialize() -> Result<Self> {
        unsafe { OleInitialize(None)? };
        Ok(Self(PhantomData))
    }
}

impl Drop for Ole {
    fn drop(&mut self) {
        // SAFETY: balances the successful call above, on the same thread.
        unsafe { OleUninitialize() };
    }
}

fn is_down(key: VIRTUAL_KEY) -> bool {
    // The highest bit, which is the sign.
    unsafe { GetAsyncKeyState(key.0.into()) < 0 }
}

fn primary_button_is_down() -> bool {
    // `GetAsyncKeyState` tells physical buttons apart, whatever the user has assigned to them.
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    is_down(if swapped { VK_RBUTTON } else { VK_LBUTTON })
}

/// Belongs to the thread that drags, so OLE has to call it there.
#[implement(IDropSource, Agile = false)]
struct DropSource;

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape_pressed: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        // While the WebView has keyboard focus, Escape goes to its process instead of the
        // loop inside `DoDragDrop`.
        if escape_pressed.as_bool() || is_down(VK_ESCAPE) {
            DRAGDROP_S_CANCEL
        } else if !keys.contains(MK_LBUTTON) {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

const FORMAT: FORMATETC = FORMATETC {
    cfFormat: CF_HDROP.0,
    ptd: std::ptr::null_mut(),
    dwAspect: DVASPECT_CONTENT.0,
    lindex: -1,
    tymed: TYMED_HGLOBAL.0 as u32,
};

#[implement(IDataObject, Agile = false)]
struct FileData {
    /// See [`drop_files`].
    content: Vec<u8>,
}

impl FileData {
    fn new(files: &ValidatedFiles) -> Self {
        let paths = files.0.iter().map(|file| file.as_os_str().encode_wide().collect());
        Self {
            content: drop_files(paths),
        }
    }
}

/// `format` must be null or point to a valid structure.
unsafe fn supports(format: *const FORMATETC) -> HRESULT {
    let Some(format) = (unsafe { format.as_ref() }) else {
        return E_POINTER;
    };
    if format.cfFormat != FORMAT.cfFormat {
        DV_E_FORMATETC
    } else if format.dwAspect != FORMAT.dwAspect {
        DV_E_DVASPECT
    } else if format.lindex != FORMAT.lindex {
        DV_E_LINDEX
    } else if format.tymed & FORMAT.tymed == 0 {
        DV_E_TYMED
    } else {
        S_OK
    }
}

// SAFETY of the pointers below: COM requires callers to pass valid ones.
impl IDataObject_Impl for FileData_Impl {
    fn GetData(&self, format: *const FORMATETC) -> Result<STGMEDIUM> {
        unsafe { supports(format) }.ok()?;
        // The caller frees it, so every call needs a block of its own.
        let memory = ManuallyDrop::new(global_memory::copy_of(&self.content)?);
        Ok(STGMEDIUM {
            tymed: FORMAT.tymed,
            u: STGMEDIUM_0 { hGlobal: **memory },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        unsafe { supports(format) }
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&[FORMAT]) }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, output: *mut FORMATETC) -> HRESULT {
        // The documentation asks for this even when the call fails.
        match unsafe { output.as_mut() } {
            Some(output) => {
                output.ptd = std::ptr::null_mut();
                E_NOTIMPL
            }
            None => E_INVALIDARG,
        }
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(E_NOTIMPL.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(E_NOTIMPL.into())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use windows::Win32::Foundation::{E_FAIL, HWND};
    use windows::Win32::System::Com::{DATADIR_SET, DVASPECT_ICON, TYMED_ISTREAM};
    use windows::Win32::System::Ole::{CF_UNICODETEXT, ReleaseStgMedium};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    use super::*;

    fn data(paths: &[&str]) -> IDataObject {
        FileData::new(&ValidatedFiles(paths.iter().map(PathBuf::from).collect())).into()
    }

    /// Reads the paths the way a drop target does.
    fn received(medium: &STGMEDIUM) -> Vec<String> {
        unsafe {
            let drop = HDROP(medium.u.hGlobal.0);
            (0..DragQueryFileW(drop, u32::MAX, None))
                .map(|index| {
                    let mut buffer = [0; 260];
                    let length = DragQueryFileW(drop, index, Some(&mut buffer));
                    String::from_utf16(&buffer[..length as usize]).unwrap()
                })
                .collect()
        }
    }

    #[test]
    fn windows_reads_the_files_in_order() {
        let paths = [r"C:\b\02-café-日本語-🎨.png", r"C:\a\01 first.png"];
        let data = data(&paths);
        unsafe {
            let mut first = data.GetData(&FORMAT).unwrap();
            let mut second = data.GetData(&FORMAT).unwrap();
            assert_ne!(first.u.hGlobal, second.u.hGlobal);
            assert_eq!(received(&first), paths);
            // Must not affect what another caller received.
            ReleaseStgMedium(&mut first);
            assert_eq!(received(&second), paths);
            ReleaseStgMedium(&mut second);
        }
    }

    #[test]
    fn only_the_file_format_is_offered() {
        let data = data(&[r"C:\a"]);
        for (format, expected) in [
            (FORMAT, S_OK),
            (
                FORMATETC {
                    tymed: (TYMED_HGLOBAL.0 | TYMED_ISTREAM.0) as u32,
                    ..FORMAT
                },
                S_OK,
            ),
            (
                FORMATETC {
                    cfFormat: CF_UNICODETEXT.0,
                    ..FORMAT
                },
                DV_E_FORMATETC,
            ),
            (
                FORMATETC {
                    dwAspect: DVASPECT_ICON.0,
                    ..FORMAT
                },
                DV_E_DVASPECT,
            ),
            (FORMATETC { lindex: 0, ..FORMAT }, DV_E_LINDEX),
            (
                FORMATETC {
                    tymed: TYMED_ISTREAM.0 as u32,
                    ..FORMAT
                },
                DV_E_TYMED,
            ),
        ] {
            unsafe {
                assert_eq!(data.QueryGetData(&format), expected);
                match data.GetData(&format) {
                    Ok(mut medium) => {
                        assert_eq!(expected, S_OK);
                        ReleaseStgMedium(&mut medium);
                    }
                    Err(error) => assert_eq!(error.code(), expected),
                }
            }
        }
        unsafe {
            let formats = data.EnumFormatEtc(DATADIR_GET.0 as u32).unwrap();
            let (mut found, mut count) = ([FORMATETC::default(); 2], 0);
            let _ = formats.Next(&mut found, Some(&mut count));
            assert_eq!((count, found[0]), (1, FORMAT));
            assert!(data.EnumFormatEtc(DATADIR_SET.0 as u32).is_err());
        }
    }

    #[test]
    fn results_are_told_apart() {
        for (result, effect, expected) in [
            (DRAGDROP_S_DROP, DROPEFFECT_COPY, DragOutcome::Copied),
            (DRAGDROP_S_DROP, DROPEFFECT_NONE, DragOutcome::Rejected),
            (DRAGDROP_S_CANCEL, DROPEFFECT_NONE, DragOutcome::Cancelled),
            (DRAGDROP_S_CANCEL, DROPEFFECT_COPY, DragOutcome::Cancelled),
            (
                E_FAIL,
                DROPEFFECT_COPY,
                DragOutcome::Failed("Windows reported error 0x80004005.".into()),
            ),
        ] {
            assert_eq!(classify(result, effect), expected);
        }
    }

    #[test]
    fn the_button_and_escape_end_the_drag() {
        let source: IDropSource = DropSource.into();
        let answer = |escape: bool, keys| unsafe { source.QueryContinueDrag(escape.into(), keys) };
        assert_eq!(answer(false, MK_LBUTTON), S_OK);
        assert_eq!(answer(false, MODIFIERKEYS_FLAGS(0)), DRAGDROP_S_DROP);
        assert_eq!(answer(true, MK_LBUTTON), DRAGDROP_S_CANCEL);
        assert_eq!(
            unsafe { source.GiveFeedback(DROPEFFECT_COPY) },
            DRAGDROP_S_USEDEFAULTCURSORS
        );
    }

    /// Never lets go of the files, wherever the pointer is.
    #[implement(IDropSource, Agile = false)]
    struct Cancelling;

    impl IDropSource_Impl for Cancelling_Impl {
        fn QueryContinueDrag(&self, _: BOOL, _: MODIFIERKEYS_FLAGS) -> HRESULT {
            DRAGDROP_S_CANCEL
        }

        fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    #[test]
    fn ole_runs_the_drag_and_lets_go_of_everything() {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_KEYDOWN};

        let files = ValidatedFiles(vec![std::env::current_exe().unwrap()]);
        for _ in 0..3 {
            // OLE asks the source only once there is input for this thread.
            let escape = WPARAM(VK_ESCAPE.0.into());
            unsafe { PostMessageW(None, WM_KEYDOWN, escape, LPARAM(0)) }.unwrap();
            let source: IDropSource = Cancelling.into();
            assert_eq!(drag(&files, source), DragOutcome::Cancelled);
            assert_eq!(unsafe { GetCapture() }, HWND::default());
        }
    }
}
