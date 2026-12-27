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
    fn GetClipboardSequenceNumber() -> u32;
    fn LoadImageW(instance: HANDLE, name: *const u16, kind: u32, cx: i32, cy: i32, flags: u32) -> HANDLE;
    fn SendMessageW(hwnd: HANDLE, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn GetSystemMetrics(index: i32) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> HANDLE;
    fn GlobalLock(mem: HANDLE) -> *mut c_void;
    fn GlobalUnlock(mem: HANDLE) -> i32;
    fn GlobalFree(mem: HANDLE) -> HANDLE;
    fn GlobalSize(mem: HANDLE) -> usize;
    fn GetLogicalDrives() -> u32;
    fn GetModuleHandleW(name: *const u16) -> HANDLE;
    fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    fn ReadDirectoryChangesW(
        dir: HANDLE,
        buffer: *mut c_void,
        len: u32,
        subtree: i32,
        filter: u32,
        returned: *mut u32,
        overlapped: *mut OVERLAPPED,
        routine: *mut c_void,
    ) -> i32;
    fn GetOverlappedResult(file: HANDLE, overlapped: *mut OVERLAPPED, bytes: *mut u32, wait: i32) -> i32;
    fn CancelIoEx(file: HANDLE, overlapped: *mut OVERLAPPED) -> i32;
    fn CreateEventW(security: *mut c_void, manual_reset: i32, initial: i32, name: *const u16) -> HANDLE;
    fn ResetEvent(event: HANDLE) -> i32;
    fn WaitForMultipleObjects(count: u32, handles: *const HANDLE, wait_all: i32, millis: u32) -> u32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetVolumeInformationW(
        root: *const u16,
        name: *mut u16,
        name_len: u32,
        serial: *mut u32,
        max_component: *mut u32,
        flags: *mut u32,
        fs_name: *mut u16,
        fs_name_len: u32,
    ) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: HANDLE,
    ) -> HANDLE;
    fn GetFileSizeEx(file: HANDLE, size: *mut i64) -> i32;
    fn GetFileInformationByHandle(file: HANDLE, info: *mut BY_HANDLE_FILE_INFORMATION) -> i32;
    fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    fn CreateFileMappingW(
        file: HANDLE,
        security: *mut c_void,
        protect: u32,
        size_high: u32,
        size_low: u32,
        name: *const u16,
    ) -> HANDLE;
    fn MapViewOfFile(mapping: HANDLE, access: u32, offset_high: u32, offset_low: u32, bytes: usize) -> *mut c_void;
    fn CloseHandle(handle: HANDLE) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegGetValueW(
        key: HANDLE,
        subkey: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        len: *mut u32,
    ) -> i32;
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

#[repr(C)]
#[derive(Default)]
struct BY_HANDLE_FILE_INFORMATION {
    attributes: u32,
    created: [u32; 2],
    accessed: [u32; 2],
    written: [u32; 2],
    volume: u32,
    size: [u32; 2],
    links: u32,
    index: [u32; 2],
}

/// Which file or folder a path leads to, whatever the path looks like.
#[derive(Clone, Debug, PartialEq)]
pub enum ItemId {
    /// Its number on its drive (and when it was made, as a second check).
    Number { volume: u32, index: [u32; 2], created: [u32; 2] },
    /// Where it really is, for the few network drives that number nothing.
    Place(PathBuf),
}

/// What `path` leads to, following links. One folder can be reached by many
/// paths (through a folder link, a mapped or `subst` drive, another name for
/// the same server), and those can only be told to be the same by asking.
/// `None` if it isn't there or can't be looked at.
pub fn item_id(path: &Path) -> Option<ItemId> {
    const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000; // needed to open a folder
    let wide = wide_path(path);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the name outlives the call, `info` is written by Windows, and
    // the handle is closed again. No access is asked for, so this works on
    // files other programs have open and never fetches one from the cloud.
    let known = unsafe {
        let file =
            CreateFileW(wide.as_ptr(), 0, FILE_SHARE_ALL, null_mut(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, null_mut());
        if file == -1isize as HANDLE {
            return None;
        }
        let known = GetFileInformationByHandle(file, &mut info) != 0;
        CloseHandle(file);
        known
    };
    if known && info.index != [0, 0] {
        Some(ItemId::Number { volume: info.volume, index: info.index, created: info.created })
    } else {
        std::fs::canonicalize(path).ok().map(ItemId::Place)
    }
}

/// Whether two paths lead to one and the same file or folder.
pub fn same_item(a: &Path, b: &Path) -> bool {
    item_id(a).is_some_and(|a| item_id(b) == Some(a))
}

/// Rename `from` to `to` on the same drive, but never over something that
/// is already there (`std::fs::rename` would replace it).
pub fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let (from, to) = (wide_path(from), wide_path(to));
    // SAFETY: both names are NUL-terminated and outlive the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// A whole file mapped read-only into memory for the rest of the run. Its
/// pages come from the file and are shared with every other program that
/// maps it, so unlike a copy read into the heap they cost this app next to
/// nothing (used for the system fonts, which Windows itself keeps mapped).
/// `None` if the file can't be opened or is empty.
pub fn map_file(path: &Path) -> Option<&'static [u8]> {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ_DELETE: u32 = 0x1 | 0x4;
    const OPEN_EXISTING: u32 = 3;
    const PAGE_READONLY: u32 = 0x02;
    const FILE_MAP_READ: u32 = 0x04;
    let invalid = -1isize as HANDLE;
    let wide = wide(path);
    // SAFETY: the name outlives the calls and every handle is closed once
    // used. The view stays mapped (never unmapped) and read-only, so a
    // 'static slice over it stays valid; the mapping it belongs to lives as
    // long as the view does, so its handle can be closed straight away.
    unsafe {
        let file = CreateFileW(wide.as_ptr(), GENERIC_READ, FILE_SHARE_READ_DELETE, null_mut(), OPEN_EXISTING, 0, null_mut());
        if file == invalid {
            return None;
        }
        let mut size = 0i64;
        let ok = GetFileSizeEx(file, &mut size) != 0 && size > 0 && usize::try_from(size).is_ok();
        let mapping = if ok { CreateFileMappingW(file, null_mut(), PAGE_READONLY, 0, 0, null_mut()) } else { null_mut() };
        CloseHandle(file);
        if mapping.is_null() {
            return None;
        }
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        CloseHandle(mapping);
        (!view.is_null()).then(|| std::slice::from_raw_parts(view as *const u8, size as usize))
    }
}

/// NUL-terminated UTF-16, as Windows wants its strings.
pub fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Like `wide`, but marked so Windows accepts paths longer than 260
/// characters. Only for the low-level file functions; the shell rejects it.
pub fn wide_path(path: &Path) -> Vec<u16> {
    const SLASH: u16 = b'/' as u16;
    const BACK: u16 = b'\\' as u16;
    const DOT: u16 = b'.' as u16;
    // The long-path form is taken literally by Windows: it must use
    // backslashes and may not contain "." or ".." steps. The name stays in
    // the UTF-16 Windows gave us, so even an oddly encoded one is kept exact.
    let units: Vec<u16> = path.as_os_str().encode_wide().map(|u| if u == SLASH { BACK } else { u }).collect();
    let literal_ok = !units.split(|&u| u == BACK).any(|part| part == [DOT] || part == [DOT, DOT]);
    let already_marked = units.starts_with(&[BACK, BACK, b'?' as u16, BACK]);
    let mut out: Vec<u16> = Vec::with_capacity(units.len() + 9);
    let mut rest = &units[..];
    if already_marked || !path.is_absolute() || !literal_ok {
        // Leave it exactly as it is.
    } else if units.starts_with(&[BACK, BACK]) {
        out.extend(r"\\?\UNC\".encode_utf16());
        rest = &units[2..];
    } else {
        out.extend(r"\\?\".encode_utf16());
    }
    out.extend(rest);
    out.push(0);
    out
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

/// How handing something to another copy of the app went.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sent {
    Taken,
    /// Nobody is listening (yet, or any more), or it said no.
    NotTaken,
    /// Windows keeps the two apart: the other one runs as administrator.
    Blocked,
}

/// Marks what copies of the app send each other.
const HANDOFF: usize = 0x5153_0001;
/// More than any path is long.
const HANDOFF_MAX: usize = 64 * 1024;
const HANDOFF_CLASS: windows::core::PCWSTR = windows::core::w!("QuickSortHandoff");

type Heard = Box<dyn Fn(Vec<u16>) -> bool>;
thread_local! {
    static HEARD: std::cell::RefCell<Option<Heard>> = const { std::cell::RefCell::new(None) };
}

/// Claim `name` for this user's session. 0 if another program holds it.
pub fn claim_name(name: &str) -> isize {
    use windows::{
        Win32::{
            Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
            System::Threading::CreateMutexW,
        },
        core::PCWSTR,
    };
    let name = wide(format!("Local\\{name}"));
    // SAFETY: the name outlives the call. The error is read straight after,
    // and says whether the name was there before.
    unsafe {
        let Ok(handle) = CreateMutexW(None, false, PCWSTR(name.as_ptr())) else { return 0 };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            release_name(handle.0 as isize);
            return 0;
        }
        handle.0 as isize
    }
}

/// Give up a claim (0 is allowed, and does nothing).
pub fn release_name(claim: isize) {
    if claim != 0 {
        // SAFETY: a handle `claim_name` gave out, closed only here.
        unsafe { CloseHandle(claim as HANDLE) };
    }
}

/// Listen under `name` for what other copies of the app send, on a thread
/// of its own. `heard` answers whether it takes it.
pub fn receive_units(name: &str, heard: impl Fn(Vec<u16>) -> bool + Send + 'static) {
    use windows::{Win32::UI::WindowsAndMessaging::*, core::PCWSTR};
    let name = wide(name);
    std::thread::spawn(move || {
        HEARD.set(Some(Box::new(heard)));
        // SAFETY: an ordinary hidden, message-only window with a message
        // loop on the thread that made it; the strings outlive the calls.
        unsafe {
            let class = WNDCLASSW { lpfnWndProc: Some(handoff_proc), lpszClassName: HANDOFF_CLASS, ..Default::default() };
            RegisterClassW(&class);
            let made = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                HANDOFF_CLASS,
                PCWSTR(name.as_ptr()),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            );
            if made.is_err() {
                return;
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
        }
    });
}

unsafe extern "system" fn handoff_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::{
        Foundation::LRESULT,
        System::DataExchange::COPYDATASTRUCT,
        UI::WindowsAndMessaging::{DefWindowProcW, WM_COPYDATA},
    };
    if msg != WM_COPYDATA {
        // SAFETY: default handling for everything else.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: with WM_COPYDATA Windows passes a COPYDATASTRUCT whose data it
    // has copied into this program for the length of the call. It is checked
    // before it is read, as any program can send one, and read as bytes,
    // since nothing says it is aligned.
    let units = unsafe {
        let Some(data) = (lparam.0 as *const COPYDATASTRUCT).as_ref() else { return LRESULT(0) };
        let len = data.cbData as usize;
        if data.dwData != HANDOFF || len > HANDOFF_MAX || !len.is_multiple_of(2) || (len > 0 && data.lpData.is_null()) {
            return LRESULT(0);
        }
        let bytes = if len == 0 { &[] } else { std::slice::from_raw_parts(data.lpData as *const u8, len) };
        bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect()
    };
    let taken = HEARD.with_borrow(|heard| heard.as_ref().is_some_and(|heard| heard(units)));
    LRESULT(taken as isize)
}

/// Send `units` to the copy of the app that listens under `name`, and let
/// it come to the front.
pub fn send_units(name: &str, units: &[u16]) -> Sent {
    use windows::{
        Win32::{
            Foundation::{ERROR_ACCESS_DENIED, GetLastError, LPARAM, WPARAM},
            System::DataExchange::COPYDATASTRUCT,
            UI::WindowsAndMessaging::*,
        },
        core::PCWSTR,
    };
    let name = wide(name);
    let data = COPYDATASTRUCT {
        dwData: HANDOFF,
        cbData: std::mem::size_of_val(units) as u32,
        lpData: units.as_ptr() as *mut c_void,
    };
    let mut answer = 0usize;
    // SAFETY: every pointer outlives the calls, and the message is sent, not
    // posted, so `data` is only read while this waits.
    unsafe {
        let Ok(window) = FindWindowExW(Some(HWND_MESSAGE), None, HANDOFF_CLASS, PCWSTR(name.as_ptr())) else {
            return Sent::NotTaken;
        };
        // This copy was just started by the user, so it may choose who comes
        // to the front, and passes that on.
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        let _ = AllowSetForegroundWindow(process);
        let sent = SendMessageTimeoutW(
            window,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut answer),
        );
        if sent.0 == 0 && GetLastError() == ERROR_ACCESS_DENIED {
            return Sent::Blocked;
        }
        if sent.0 != 0 && answer == 1 { Sent::Taken } else { Sent::NotTaken }
    }
}

/// Bring our window to the front, out of the taskbar if it is there. Safe
/// to call from any thread.
pub fn bring_to_front(hwnd: isize) {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
    let window = HWND(hwnd as *mut c_void);
    // SAFETY: plain calls on our own window; nothing waits for its thread.
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindowAsync(window, SW_RESTORE);
        }
        let _ = SetForegroundWindow(window);
    }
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

/// A number Windows bumps whenever the clipboard's contents change. Asking
/// for it is instant, so it can be checked every frame to know when to look
/// at the clipboard again.
pub fn clipboard_sequence() -> u32 {
    // SAFETY: plain query.
    unsafe { GetClipboardSequenceNumber() }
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

/// Ask the shell to carry out `verb` on `path`: "properties" for the
/// Windows Properties window, "openas" for the "Open with" chooser. These
/// load other programs' shell add-ons, so call it from a worker thread (see
/// `shell::spawn_verb`), never from the window's own.
pub fn shell_verb(path: &Path, verb: &str) -> bool {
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

// ---- drives ---------------------------------------------------------------

/// The drive letters that exist right now, as "C:\" paths. One instant call,
/// instead of probing all 26 letters on the disk.
pub fn logical_drives() -> Vec<PathBuf> {
    // SAFETY: plain query returning one bit per letter.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|bit| mask & (1 << bit) != 0).map(|bit| PathBuf::from(format!("{}:\\", (b'A' + bit) as char))).collect()
}

/// What sort of drive a letter is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Other,
}

/// What sort of drive `root` ("C:\" or "\\server\share\") is.
pub fn drive_kind(root: &Path) -> DriveKind {
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;
    let wide = wide(root);
    // SAFETY: `wide` is NUL-terminated.
    match unsafe { GetDriveTypeW(wide.as_ptr()) } {
        DRIVE_FIXED => DriveKind::Fixed,
        DRIVE_REMOVABLE => DriveKind::Removable,
        DRIVE_REMOTE => DriveKind::Network,
        DRIVE_CDROM => DriveKind::Optical,
        _ => DriveKind::Other,
    }
}

/// Whether deleting `path` can go to a Recycle Bin. Only local hard drives
/// have one: from a network share, a USB stick or a memory card Windows
/// deletes for good, and says nothing about it.
pub fn has_recycle_bin(path: &Path) -> bool {
    // The drive or share the path is on: "C:\" or "\\server\share\".
    path.ancestors().last().is_some_and(|root| drive_kind(root) == DriveKind::Fixed)
}

/// The drive's name as Explorer shows it ("Data", or "" if it has none)
/// and what sort of drive it is. Asking a network drive can take seconds,
/// so this is only called from a worker.
pub fn volume_info(root: &Path) -> (String, DriveKind) {
    let kind = drive_kind(root);
    let wide = wide(root);
    let mut name = [0u16; 261];
    // SAFETY: the buffer and its length match; the other outputs are optional.
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        )
    };
    let label = if ok != 0 {
        let len = name.iter().position(|&u| u == 0).unwrap_or(name.len());
        String::from_utf16_lossy(&name[..len])
    } else {
        String::new()
    };
    (label, kind)
}

const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;

/// The accent colour picked in Windows Settings, as 0xRRGGBB.
pub fn accent_color() -> Option<u32> {
    const RRF_RT_REG_DWORD: u32 = 0x10;
    let key = wide(r"Software\Microsoft\Windows\DWM");
    let value = wide("AccentColor");
    let (mut data, mut len) = (0u32, 4u32);
    // SAFETY: names are NUL-terminated and `data` holds the 4 bytes asked for.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER as HANDLE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut data as *mut u32).cast(),
            &mut len,
        )
    };
    // Stored as 0xAABBGGRR.
    (status == 0).then_some(((data & 0xff) << 16) | (data & 0xff00) | ((data >> 16) & 0xff))
}

/// A value from the registry, as it is there: its kind (1 = text, 2 = text
/// with %NAMES% in it, ...) and its bytes, so it can be put back exactly.
#[derive(Clone, Debug, PartialEq)]
pub struct RegValue {
    pub kind: u32,
    pub data: Vec<u8>,
}

impl RegValue {
    pub fn from_text(text: &str) -> Self {
        Self { kind: 1, data: wide(text).iter().flat_map(|unit| unit.to_le_bytes()).collect() }
    }

    /// What it says, if it is text.
    pub fn text(&self) -> Option<String> {
        let units: Vec<u16> = self.data.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        let text = String::from_utf16_lossy(&units);
        matches!(self.kind, 1 | 2).then(|| text.trim_end_matches('\0').to_owned())
    }
}

fn reg_result(error: windows::Win32::Foundation::WIN32_ERROR) -> std::io::Result<()> {
    if error.0 == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(error.0 as i32)) }
}

/// Read a value of this user's part of the registry ("" is a key's own).
pub fn reg_read(key: &str, name: &str) -> Option<RegValue> {
    use windows::{Win32::System::Registry::*, core::PCWSTR};
    let (key, name) = (wide(key), wide(name));
    let (key, name) = (PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()));
    let (mut kind, mut len) = (REG_VALUE_TYPE(0), 0u32);
    // SAFETY: the names outlive the calls; the second one is given a buffer
    // of the size the first one asked for, and says how much it used.
    unsafe {
        let flags = RRF_RT_ANY | RRF_NOEXPAND;
        reg_result(RegGetValueW(HKEY_CURRENT_USER, key, name, flags, Some(&mut kind), None, Some(&mut len))).ok()?;
        let mut data = vec![0u8; len as usize];
        let into = Some(data.as_mut_ptr().cast());
        reg_result(RegGetValueW(HKEY_CURRENT_USER, key, name, flags, Some(&mut kind), into, Some(&mut len))).ok()?;
        data.truncate(len as usize);
        Some(RegValue { kind: kind.0, data })
    }
}

/// Write a value, making its key if need be.
pub fn reg_write(key: &str, name: &str, value: &RegValue) -> std::io::Result<()> {
    use windows::{Win32::System::Registry::*, core::PCWSTR};
    let (key, name) = (wide(key), wide(name));
    // SAFETY: the names and the bytes outlive the call.
    reg_result(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            value.kind,
            Some(value.data.as_ptr().cast()),
            value.data.len() as u32,
        )
    })
}

/// Take a value out. One that isn't there is fine.
pub fn reg_delete_value(key: &str, name: &str) -> std::io::Result<()> {
    use windows::{Win32::System::Registry::*, core::PCWSTR};
    let (key, name) = (wide(key), wide(name));
    // SAFETY: the names outlive the call.
    match reg_result(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr())) }) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// How many keys and values are directly in a key; `None` if it isn't there.
fn reg_count(key: &str) -> Option<(u32, u32)> {
    use windows::{Win32::System::Registry::*, core::PCWSTR};
    let key = wide(key);
    let (mut open, mut keys, mut values) = (HKEY::default(), 0, 0);
    // SAFETY: the name outlives the call, and the key opened is closed.
    unsafe {
        reg_result(RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), None, KEY_READ, &mut open)).ok()?;
        let asked = RegQueryInfoKeyW(
            open,
            None,
            None,
            None,
            Some(&mut keys),
            None,
            None,
            Some(&mut values),
            None,
            None,
            None,
            None,
        );
        let _ = RegCloseKey(open);
        reg_result(asked).ok()?;
    }
    Some((keys, values))
}

/// Delete `key` if there is nothing in it, then the one it was in, and so
/// on, stopping below `top`.
pub fn reg_prune(key: &str, top: &str) {
    use windows::{Win32::System::Registry::*, core::PCWSTR};
    let mut key = key;
    while key.len() > top.len() && key.starts_with(top) {
        match reg_count(key) {
            Some((0, 0)) => {
                let name = wide(key);
                // SAFETY: the name outlives the call. A key with others in
                // it is refused by Windows, should one appear meanwhile.
                if unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(name.as_ptr())) }.0 != 0 {
                    return;
                }
            }
            Some(_) => return,
            None => {} // Gone already: go on with the one it was in.
        }
        let Some((above, _)) = key.rsplit_once('\\') else { return };
        key = above;
    }
}

#[cfg(test)]
pub fn reg_exists(key: &str) -> bool {
    reg_count(key).is_some()
}

#[cfg(test)]
pub fn reg_delete_tree(key: &str) {
    use windows::{Win32::System::Registry::*, core::PCWSTR};
    assert!(key.contains("QuickSort-test-"), "not a test's own key: {key}");
    let key = wide(key);
    // SAFETY: the name outlives the call.
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())) };
}

/// Tell Windows that what opens what has changed, so that it looks again.
pub fn associations_changed() {
    use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
    // SAFETY: this notice carries no data.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// The folder the setup program with this AppId installed into for this
/// user, as it noted under Settings > Apps.
pub fn installed_folder(app_id: &str) -> Option<PathBuf> {
    const RRF_RT_REG_SZ: u32 = 0x2;
    let key = wide(format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{app_id}_is1"));
    let value = wide("InstallLocation");
    let mut buffer = vec![0u16; 1024];
    for _ in 0..2 {
        let mut len = (buffer.len() * 2) as u32;
        // SAFETY: names are NUL-terminated; `len` is the buffer's size in bytes.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER as HANDLE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut len,
            )
        };
        const ERROR_MORE_DATA: i32 = 234;
        match status {
            0 => {
                let text = &buffer[..(len as usize / 2).saturating_sub(1)];
                let text = std::ffi::OsString::from_wide(text);
                return (!text.is_empty()).then(|| PathBuf::from(text));
            }
            ERROR_MORE_DATA => buffer.resize(len as usize / 2 + 1, 0),
            _ => return None,
        }
    }
    None
}

/// Give the window the app's own icon (icon 1 in the executable, see
/// build.rs), at the sizes Windows uses for the title bar and the taskbar.
pub fn set_window_icon(hwnd: isize) {
    const IMAGE_ICON: u32 = 1;
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    const SM_CXICON: i32 = 11;
    const SM_CXSMICON: i32 = 49;
    // SAFETY: icon 1 is looked up in this executable by number (the usual
    // MAKEINTRESOURCE); a missing one gives null, which is skipped. The icons
    // are kept for the life of the window.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        for (which, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            let size = GetSystemMetrics(metric);
            let icon = LoadImageW(module, std::ptr::without_provenance(1), IMAGE_ICON, size, size, 0);
            if !icon.is_null() {
                SendMessageW(hwnd as HANDLE, WM_SETICON, which, icon as isize);
            }
        }
    }
}

/// (total bytes, bytes free to this user) for the drive holding `path`.
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    let wide = wide(path);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is NUL-terminated and the three out-pointers are valid.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0).then_some((total, avail))
}

// ---- change notifications -------------------------------------------------

/// Windows tells us through this when anything in a folder or the folders
/// inside it changes: files added, removed, renamed, written to or resized.
/// Only the folder itself is held open, so the folders inside it can still
/// be renamed, moved and deleted. Closed again on drop.
pub struct DirWatch {
    dir: HANDLE,
    // Boxed: Windows writes into these while a read is pending, so they
    // must stay where they are.
    overlapped: Box<OVERLAPPED>,
    buffer: Box<[u32]>,
    /// A read is pending.
    armed: bool,
}
// SAFETY: the handles may be used from any thread, and the boxes go with them.
unsafe impl Send for DirWatch {}

#[repr(C)]
struct OVERLAPPED {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: HANDLE,
}

/// What a folder watch saw.
#[derive(Debug, PartialEq)]
pub enum Seen {
    /// These items changed: paths from the watched folder, such as "a.txt"
    /// or "sub\b.txt".
    Items(Vec<PathBuf>),
    /// More changed than Windows could list: anything may have.
    Lots,
}

impl DirWatch {
    pub fn new(folder: &Path) -> Option<Self> {
        const FILE_LIST_DIRECTORY: u32 = 1;
        const SHARE_ALL: u32 = 1 | 2 | 4;
        const OPEN_EXISTING: u32 = 3;
        const BACKUP_SEMANTICS: u32 = 0x0200_0000; // needed to open a folder
        const OVERLAPPED_IO: u32 = 0x4000_0000;
        let wide = wide(folder);
        // SAFETY: valid NUL-terminated string; each handle is checked, and
        // closed by Drop once it is in the struct.
        unsafe {
            let flags = BACKUP_SEMANTICS | OVERLAPPED_IO;
            let dir = CreateFileW(wide.as_ptr(), FILE_LIST_DIRECTORY, SHARE_ALL, null_mut(), OPEN_EXISTING, flags, null_mut());
            if dir as isize == -1 {
                return None;
            }
            let event = CreateEventW(null_mut(), 1, 0, null_mut());
            if event.is_null() {
                CloseHandle(dir);
                return None;
            }
            let overlapped = Box::new(OVERLAPPED { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event });
            // 32 KB: well under the 64 KB a network share allows.
            let buffer = vec![0u32; 8 * 1024].into_boxed_slice();
            let mut watch = Self { dir, overlapped, buffer, armed: false };
            watch.arm().then_some(watch)
        }
    }

    /// Ask Windows for the next batch of changes.
    fn arm(&mut self) -> bool {
        const NAMES: u32 = 0x1 | 0x2; // file names and folder names
        const SIZE: u32 = 0x8;
        const LAST_WRITE: u32 = 0x10;
        let bytes = (self.buffer.len() * 4) as u32;
        // SAFETY: the handles are open, and the buffer and OVERLAPPED are
        // boxed and outlive the read (Drop waits for it to end).
        unsafe {
            ResetEvent(self.overlapped.event);
            let (buffer, overlapped) = (self.buffer.as_mut_ptr().cast(), &mut *self.overlapped as *mut OVERLAPPED);
            let filter = NAMES | SIZE | LAST_WRITE;
            self.armed = ReadDirectoryChangesW(self.dir, buffer, bytes, 1, filter, null_mut(), overlapped, null_mut()) != 0;
        }
        self.armed
    }

    /// Once `wait_for_change` has picked this watch: what changed. Listens
    /// for the next change too. None if the folder can no longer be watched
    /// (it was deleted, say).
    pub fn take(&mut self) -> Option<Seen> {
        let mut bytes = 0u32;
        // SAFETY: the read has completed (its event fired), so the buffer is ours.
        let done = unsafe { GetOverlappedResult(self.dir, &mut *self.overlapped, &mut bytes, 0) } != 0;
        self.armed = false;
        if !done {
            return None;
        }
        let seen = match bytes as usize {
            0 => Seen::Lots,
            len => {
                // SAFETY: a u32 slice seen as the bytes it is made of.
                let raw = unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), self.buffer.len() * 4) };
                Seen::Items(changed_names(&raw[..len.min(raw.len())]))
            }
        };
        self.arm().then_some(seen)
    }
}

impl Drop for DirWatch {
    fn drop(&mut self) {
        // SAFETY: the handles were opened in new() and are closed only here.
        // A pending read is cancelled and waited for first, so Windows is
        // done with the buffer before it is freed.
        unsafe {
            if self.armed {
                CancelIoEx(self.dir, &mut *self.overlapped);
                let mut bytes = 0u32;
                GetOverlappedResult(self.dir, &mut *self.overlapped, &mut bytes, 1);
            }
            CloseHandle(self.overlapped.event);
            CloseHandle(self.dir);
        }
    }
}

/// The names in a list of FILE_NOTIFY_INFORMATION records: each is the
/// offset of the next one, what happened, the name's length in bytes, then
/// the name in UTF-16.
fn changed_names(raw: &[u8]) -> Vec<PathBuf> {
    let word = |at: usize| raw.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let mut names = Vec::new();
    let mut at = 0;
    while let (Some(next), Some(len)) = (word(at), word(at + 8)) {
        let Some(name) = raw.get(at + 12..at + 12 + len) else { break };
        let units: Vec<u16> = name.as_chunks::<2>().0.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
        names.push(PathBuf::from(std::ffi::OsString::from_wide(&units)));
        if next == 0 {
            break;
        }
        at += next;
    }
    names
}

/// Wait up to `millis` for any of `watches` to report a change; returns the
/// index of one that did.
pub fn wait_for_change(watches: &[&DirWatch], millis: u32) -> Option<usize> {
    if watches.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(millis as u64));
        return None;
    }
    let handles: Vec<HANDLE> = watches.iter().take(64).map(|w| w.overlapped.event).collect();
    // SAFETY: every handle is open for the length of the call.
    let hit = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, millis) };
    ((hit as usize) < handles.len()).then_some(hit as usize)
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

    /// FILE_NOTIFY_INFORMATION records as Windows writes them: each starts
    /// on a 4-byte boundary.
    fn records(names: &[&str]) -> Vec<u8> {
        let mut raw = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let utf16: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let size = (12 + utf16.len()).next_multiple_of(4);
            let next = if i + 1 == names.len() { 0 } else { size };
            raw.extend((next as u32).to_le_bytes());
            raw.extend(1u32.to_le_bytes());
            raw.extend((utf16.len() as u32).to_le_bytes());
            raw.extend(&utf16);
            raw.resize(raw.len().next_multiple_of(4), 0);
        }
        raw
    }

    #[test]
    fn change_records_read_back_as_names() {
        let names = ["a.txt", "sub\\deeper\\naïve résumé.docx", "x"];
        let found = changed_names(&records(&names));
        assert_eq!(found, names.iter().map(PathBuf::from).collect::<Vec<_>>());
        // A record cut short ends the list instead of reading past it.
        let mut cut = records(&names);
        cut.truncate(30);
        assert_eq!(changed_names(&cut), vec![PathBuf::from("a.txt")]);
        assert!(changed_names(&[]).is_empty());
    }

    #[test]
    fn a_watched_folder_reports_changes_inside_it_and_stays_movable() {
        let dir = std::env::temp_dir().join(format!("quicksort-dirwatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
        let mut watch = DirWatch::new(&dir).expect("a folder can be watched");

        std::fs::write(dir.join("a").join("b").join("new.txt"), "x").unwrap();
        let mut seen = Vec::new();
        while let Some(0) = wait_for_change(&[&watch], 1000) {
            match watch.take() {
                Some(Seen::Items(items)) => seen.extend(items),
                other => panic!("unexpected {other:?}"),
            }
            if seen.contains(&PathBuf::from("a\\b\\new.txt")) {
                break;
            }
        }
        assert!(seen.contains(&PathBuf::from("a\\b\\new.txt")), "saw only {seen:?}");

        // Only the watched folder is held open: what is inside it can still
        // be renamed and deleted.
        std::fs::rename(dir.join("a"), dir.join("c")).expect("a folder inside can be renamed");
        std::fs::remove_dir_all(dir.join("c")).expect("a folder inside can be deleted");
        drop(watch);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_mapped_file_reads_like_the_file() {
        let dir = std::env::temp_dir().join(format!("quicksort-map-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (full, empty) = (dir.join("full.bin"), dir.join("empty.bin"));
        let bytes: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&full, &bytes).unwrap();
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(map_file(&full), Some(&bytes[..]));
        assert_eq!(map_file(&empty), None);
        assert_eq!(map_file(&dir.join("missing.bin")), None);
        // The mapping does not stop the file from being deleted.
        std::fs::remove_file(&full).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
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

    #[test]
    fn long_path_form_keeps_oddly_encoded_names_exact() {
        // A lone surrogate is legal in a Windows file name but not in UTF-8.
        let odd = std::ffi::OsString::from_wide(&[b'C' as u16, b':' as u16, b'\\' as u16, 0xD800, b'x' as u16]);
        let wide = wide_path(Path::new(&odd));
        assert_eq!(&wide[wide.len() - 3..], [0xD800, b'x' as u16, 0]);
    }

    #[test]
    fn drives_and_space_are_reported() {
        let drives = logical_drives();
        assert!(!drives.is_empty());
        assert!(drives.iter().any(|d| disk_space(d).is_some_and(|(total, free)| total > 0 && free <= total)));
    }

    #[test]
    fn a_change_in_a_watched_folder_is_noticed() {
        let dir = std::env::temp_dir().join(format!("quicksort-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut watch = DirWatch::new(&dir).expect("could not watch a temp folder");
        assert_eq!(wait_for_change(&[&watch], 50), None, "nothing has changed yet");
        std::fs::write(dir.join("new.txt"), "x").unwrap();
        assert_eq!(wait_for_change(&[&watch], 5000), Some(0));
        assert!(matches!(watch.take(), Some(Seen::Items(items)) if items.contains(&PathBuf::from("new.txt"))));
        drop(watch);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
