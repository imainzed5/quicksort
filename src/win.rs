// Talking to Windows itself: the file clipboard that Explorer and other
// programs share, and the shell's own dialogs (Properties, Open with).
//
// The plain functions here are declared by hand: they are a small, stable
// part of the Windows API.
#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::{
    ffi::c_void,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr::null_mut,
};

type HANDLE = *mut c_void;

const CF_HDROP: u32 = 15;
const GHND: u32 = 0x42; // movable + zero-filled
const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;
const DROPEFFECT_LINK: u32 = 4;

#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(owner: HANDLE) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, data: HANDLE) -> HANDLE;
    fn GetClipboardData(format: u32) -> HANDLE;
    fn IsClipboardFormatAvailable(format: u32) -> i32;
    fn RegisterClipboardFormatW(name: *const u16) -> u32;
    fn GetAsyncKeyState(key: i32) -> i16;
    fn GetActiveWindow() -> HANDLE;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> HANDLE;
    fn GlobalLock(mem: HANDLE) -> *mut c_void;
    fn GlobalUnlock(mem: HANDLE) -> i32;
    fn GlobalFree(mem: HANDLE) -> HANDLE;
    fn GlobalSize(mem: HANDLE) -> usize;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn DragQueryFileW(drop: HANDLE, index: u32, buffer: *mut u16, len: u32) -> u32;
    fn ShellExecuteExW(info: *mut SHELLEXECUTEINFOW) -> i32;
}

#[repr(C)]
struct SHELLEXECUTEINFOW {
    cbSize: u32,
    fMask: u32,
    hwnd: HANDLE,
    lpVerb: *const u16,
    lpFile: *const u16,
    lpParameters: *const u16,
    lpDirectory: *const u16,
    nShow: i32,
    hInstApp: HANDLE,
    lpIDList: *mut c_void,
    lpClass: *const u16,
    hkeyClass: HANDLE,
    dwHotKey: u32,
    hIconOrMonitor: HANDLE,
    hProcess: HANDLE,
}

/// NUL-terminated UTF-16, as Windows wants its strings.
pub fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Like `wide`, but marked so Windows accepts paths longer than 260
/// characters. Only for the low-level file functions; the shell rejects it.
pub fn wide_path(path: &Path) -> Vec<u16> {
    // The long-path form is taken literally by Windows: it must use
    // backslashes and may not contain "." or ".." steps.
    let text = path.as_os_str().to_string_lossy().replace('/', r"\");
    let literal_ok = !text.split('\\').any(|part| part == "." || part == "..");
    let long = if text.starts_with(r"\\?\") || !path.is_absolute() || !literal_ok {
        text
    } else if let Some(unc) = text.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{unc}")
    } else {
        format!(r"\\?\{text}")
    };
    wide(long)
}

/// Ctrl+V state straight from Windows: (Ctrl is involved, V is down now, V
/// was pressed since the last call). The UI library only reports Ctrl+V when
/// the clipboard holds text, so pasting files has to ask Windows; and the
/// "since the last call" part catches a tap too quick to still be down when
/// the next frame runs. Call it every frame so that part stays fresh.
pub fn paste_keys() -> (bool, bool, bool) {
    const VK_CONTROL: i32 = 0x11;
    const VK_V: i32 = 0x56;
    // SAFETY: plain key-state queries. The top bit means "down now", the
    // lowest bit "pressed since this was last asked".
    unsafe {
        let (ctrl, v) = (GetAsyncKeyState(VK_CONTROL), GetAsyncKeyState(VK_V));
        (ctrl < 0 || ctrl & 1 != 0, v < 0, v & 1 != 0)
    }
}
/// Closes the clipboard again when dropped, whatever happens in between.
struct Clipboard;
impl Clipboard {
    fn open() -> Option<Self> {
        // Another program may hold the clipboard for a moment; retry briefly.
        for _ in 0..5 {
            // SAFETY: a null owner is allowed.
            if unsafe { OpenClipboard(null_mut()) } != 0 {
                return Some(Self);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: we opened it.
        unsafe { CloseClipboard() };
    }
}

fn drop_effect_format() -> u32 {
    // SAFETY: valid NUL-terminated string.
    unsafe { RegisterClipboardFormatW(wide("Preferred DropEffect").as_ptr()) }
}

/// Copy `bytes` into a block the clipboard can own. Null on failure.
unsafe fn global_from(bytes: &[u8]) -> HANDLE {
    unsafe {
        let mem = GlobalAlloc(GHND, bytes.len());
        if mem.is_null() {
            return mem;
        }
        let dst = GlobalLock(mem) as *mut u8;
        if dst.is_null() {
            GlobalFree(mem);
            return null_mut();
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        GlobalUnlock(mem);
        mem
    }
}

/// Put files on the clipboard the way Explorer does, so they can be pasted
/// into Explorer, an email, a chat window and so on. `cut` marks them as a
/// move rather than a copy.
pub fn clipboard_set_files(paths: &[PathBuf], cut: bool) -> bool {
    if paths.is_empty() {
        return false;
    }
    // DROPFILES header (20 bytes: offset to the list, a point, two flags)
    // followed by the paths, each NUL-terminated, with one more NUL to end.
    let mut data: Vec<u8> = Vec::new();
    data.extend(20u32.to_le_bytes()); // pFiles
    data.extend([0u8; 12]); // pt, fNC
    data.extend(1u32.to_le_bytes()); // fWide
    for path in paths {
        for unit in path.as_os_str().encode_wide().chain(Some(0)) {
            data.extend(unit.to_le_bytes());
        }
    }
    data.extend([0u8; 2]);
    let effect = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_LINK };

    let Some(_clipboard) = Clipboard::open() else { return false };
    // SAFETY: the clipboard is open; each block is handed to the clipboard on
    // success (which then owns it) and freed by us on failure.
    unsafe {
        EmptyClipboard();
        let files = global_from(&data);
        if files.is_null() || SetClipboardData(CF_HDROP, files).is_null() {
            GlobalFree(files);
            return false;
        }
        let pref = global_from(&effect.to_le_bytes());
        if !pref.is_null() && SetClipboardData(drop_effect_format(), pref).is_null() {
            GlobalFree(pref);
        }
    }
    true
}

pub fn clipboard_has_files() -> bool {
    // SAFETY: plain query; the clipboard need not be open.
    unsafe { IsClipboardFormatAvailable(CF_HDROP) != 0 }
}

/// Files on the clipboard (from us, Explorer or anything else), and whether
/// they were cut rather than copied.
pub fn clipboard_get_files() -> Option<(Vec<PathBuf>, bool)> {
    if !clipboard_has_files() {
        return None;
    }
    let _clipboard = Clipboard::open()?;
    // SAFETY: the clipboard is open, so the handles it returns stay valid
    // until `_clipboard` is dropped; we only read from them.
    unsafe {
        let drop = GetClipboardData(CF_HDROP);
        if drop.is_null() {
            return None;
        }
        let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(drop, i, null_mut(), 0) as usize;
            let mut buf = vec![0u16; len + 1];
            let got = DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
            paths.push(PathBuf::from(std::ffi::OsString::from_wide(&buf[..got.min(len)])));
        }

        let mut cut = false;
        let pref = GetClipboardData(drop_effect_format());
        if !pref.is_null() && GlobalSize(pref) >= 4 {
            let p = GlobalLock(pref) as *const u32;
            if !p.is_null() {
                cut = p.read_unaligned() == DROPEFFECT_MOVE;
                GlobalUnlock(pref);
            }
        }
        (!paths.is_empty()).then_some((paths, cut))
    }
}

/// Take everything off the clipboard (after a cut has been pasted, the files
/// are no longer where the clipboard says they are).
pub fn clipboard_clear() {
    if let Some(_clipboard) = Clipboard::open() {
        // SAFETY: the clipboard is open.
        unsafe { EmptyClipboard() };
    }
}

fn shell_verb(path: &Path, verb: &str) -> bool {
    const SEE_MASK_INVOKEIDLIST: u32 = 0xC;
    const SW_SHOWNORMAL: i32 = 1;
    let (verb_w, file_w) = (wide(verb), wide(path));
    // SAFETY: an all-zero SHELLEXECUTEINFOW is valid; the strings outlive the call.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_INVOKEIDLIST;
        info.hwnd = GetActiveWindow();
        info.lpVerb = verb_w.as_ptr();
        info.lpFile = file_w.as_ptr();
        info.nShow = SW_SHOWNORMAL;
        ShellExecuteExW(&mut info) != 0
    }
}

/// The standard Windows Properties window for a file, folder or drive.
pub fn show_properties(path: &Path) -> bool {
    shell_verb(path, "properties")
}

/// The Windows "Open with" chooser.
pub fn open_with(path: &Path) -> bool {
    shell_verb(path, "openas")
}

// ---- network browsing ---------------------------------------------------

#[repr(C)]
struct NETRESOURCEW {
    dwScope: u32,
    dwType: u32,
    dwDisplayType: u32,
    dwUsage: u32,
    lpLocalName: *mut u16,
    lpRemoteName: *mut u16,
    lpComment: *mut u16,
    lpProvider: *mut u16,
}

#[link(name = "mpr")]
unsafe extern "system" {
    fn WNetOpenEnumW(scope: u32, kind: u32, usage: u32, resource: *const NETRESOURCEW, handle: *mut HANDLE) -> u32;
    fn WNetEnumResourceW(handle: HANDLE, count: *mut u32, buffer: *mut c_void, size: *mut u32) -> u32;
    fn WNetCloseEnum(handle: HANDLE) -> u32;
}

const RESOURCE_GLOBALNET: u32 = 2;
const RESOURCETYPE_DISK: u32 = 1;
const RESOURCEUSAGE_CONTAINER: u32 = 2;
const RESOURCEDISPLAYTYPE_SERVER: u32 = 2;
const RESOURCEDISPLAYTYPE_SHARE: u32 = 3;

unsafe fn text_at(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe {
        let len = (0..).take_while(|&i| *ptr.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

/// Walk one level of the network tree under `parent` (null = the top),
/// collecting names of the wanted kind and descending into containers.
unsafe fn walk_network(parent: *const NETRESOURCEW, want: u32, depth: u32, out: &mut Vec<String>) {
    unsafe {
        let mut handle: HANDLE = null_mut();
        if WNetOpenEnumW(RESOURCE_GLOBALNET, RESOURCETYPE_DISK, 0, parent, &mut handle) != 0 {
            return;
        }
        // u64 storage keeps the buffer aligned for the structures Windows writes into it.
        let mut buffer = vec![0u64; 16 * 1024 / 8];
        loop {
            let mut count = u32::MAX;
            let mut size = (buffer.len() * 8) as u32;
            if WNetEnumResourceW(handle, &mut count, buffer.as_mut_ptr() as *mut c_void, &mut size) != 0 {
                break; // no more items, or an error
            }
            let items = std::slice::from_raw_parts(buffer.as_ptr() as *const NETRESOURCEW, count as usize);
            for item in items {
                if item.dwDisplayType == want {
                    out.push(text_at(item.lpRemoteName));
                } else if item.dwUsage & RESOURCEUSAGE_CONTAINER != 0 && depth > 0 {
                    walk_network(item, want, depth - 1, out);
                }
            }
        }
        WNetCloseEnum(handle);
    }
}

/// Computers Windows can see on the network, as "\\NAME". May take a while,
/// and is empty when network discovery is switched off.
pub fn network_servers() -> Vec<String> {
    let mut found = Vec::new();
    // SAFETY: a null parent means "start at the top".
    unsafe { walk_network(std::ptr::null(), RESOURCEDISPLAYTYPE_SERVER, 3, &mut found) };
    found.sort();
    found.dedup();
    found
}

/// Folders shared by `server` ("\\NAME"), as full "\\NAME\share" paths.
pub fn network_shares(server: &str) -> Vec<String> {
    let mut name = wide(server);
    let resource = NETRESOURCEW {
        dwScope: RESOURCE_GLOBALNET,
        dwType: RESOURCETYPE_DISK,
        dwDisplayType: RESOURCEDISPLAYTYPE_SERVER,
        dwUsage: RESOURCEUSAGE_CONTAINER,
        lpLocalName: null_mut(),
        lpRemoteName: name.as_mut_ptr(),
        lpComment: null_mut(),
        lpProvider: null_mut(),
    };
    let mut found = Vec::new();
    // SAFETY: `resource` and the name it points to outlive the call.
    unsafe { walk_network(&resource, RESOURCEDISPLAYTYPE_SHARE, 0, &mut found) };
    found.sort();
    found
}

pub fn ctrl_down() -> bool {
    // SAFETY: plain key-state query (0x11 = Ctrl).
    unsafe { GetAsyncKeyState(0x11) < 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(units: Vec<u16>) -> String {
        String::from_utf16_lossy(&units[..units.len() - 1])
    }

    #[test]
    fn long_path_form_is_literal_and_backslashed() {
        assert_eq!(text(wide_path(Path::new(r"C:\a\b.txt"))), r"\\?\C:\a\b.txt");
        assert_eq!(text(wide_path(Path::new("C:/a/b.txt"))), r"\\?\C:\a\b.txt");
        assert_eq!(text(wide_path(Path::new(r"\\server\share\f"))), r"\\?\UNC\server\share\f");
        assert_eq!(text(wide_path(Path::new(r"\\?\C:\a"))), r"\\?\C:\a");
        // Not safe to mark: relative, or containing ".." steps.
        assert_eq!(text(wide_path(Path::new(r"a\b"))), r"a\b");
        assert_eq!(text(wide_path(Path::new(r"C:\a\..\b"))), r"C:\a\..\b");
    }
}
