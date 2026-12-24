//! Windows Explorer, through the Shell API. No command line is ever built.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILFree, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems,
    SHParseDisplayName, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, Result, w};

use super::Launcher;
use crate::diagnostics::note;
use crate::open_locally::failure::Failure;
use crate::open_locally::request::Mode;

pub struct Explorer;

impl Launcher for Explorer {
    fn launch(&self, target: &Path, mode: Mode) -> std::result::Result<(), Failure> {
        let (result, failure) = match mode {
            Mode::OpenFolder => (open_folder(target), Failure::FolderNotOpened),
            Mode::SelectFile => (select_file(target), Failure::FileNotSelected),
        };
        result.map_err(|error| {
            // Without the message, which may contain the path.
            note(format_args!("Explorer failed: {:#010x}", error.code().0));
            failure
        })
    }
}

fn open_folder(folder: &Path) -> Result<()> {
    let _com = Com::initialize()?;
    let folder = folder_name(folder);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // This thread has no message loop, so the call has to finish its work itself.
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(folder.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
}

fn select_file(file: &Path) -> Result<()> {
    let _com = Com::initialize()?;
    let item = ItemIdList::of(file)?;
    // Without a list of children this opens the parent folder and selects the item in it.
    unsafe { SHOpenFolderAndSelectItems(item.0, None, 0) }
}

/// The separator at the end makes sure that only a folder can be opened. Without it Windows
/// might add an extension and run a program: `Art.exe` next to the folder `Art`.
fn folder_name(folder: &Path) -> Vec<u16> {
    let mut name = wide(folder);
    name.pop();
    if name.last() != Some(&u16::from(b'\\')) {
        name.push(b'\\'.into());
    }
    name.push(0);
    name
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// COM on the current thread, for as long as the value lives.
struct Com;

impl Com {
    fn initialize() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct ItemIdList(*mut ITEMIDLIST);

impl ItemIdList {
    fn of(path: &Path) -> Result<Self> {
        let name = wide(path);
        let mut list = std::ptr::null_mut();
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &mut list, 0, None) }?;
        Ok(Self(list))
    }
}

impl Drop for ItemIdList {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    #[test]
    fn a_folder_name_always_ends_with_one_separator() {
        for path in [r"D:\Größe\My Art", r"D:\Größe\My Art\"] {
            let expected: Vec<_> = "D:\\Größe\\My Art\\\0".encode_utf16().collect();
            assert_eq!(folder_name(Path::new(path)), expected);
        }
    }

    /// Everything about selecting a file except the call that would open a window.
    #[test]
    fn the_shell_finds_existing_files_only() {
        let dir = TempDir::new("explorer-items");
        let file = dir.path().join("猫 #1 100%.png");
        std::fs::write(&file, "x").unwrap();
        // As in production, on a thread without COM.
        std::thread::spawn(move || {
            let _com = Com::initialize().unwrap();
            assert!(!ItemIdList::of(&file).unwrap().0.is_null());
            assert!(ItemIdList::of(&file.with_file_name("missing.png")).is_err());
        })
        .join()
        .unwrap();
    }
}
