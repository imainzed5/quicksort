// The parts of Windows that are reached through COM: the full right-click
// menu with other programs' entries, dragging files out to other windows,
// and the icons and thumbnails Explorer shows.
//
// Other programs' menu add-ons and thumbnail readers are the classic reason
// Explorer freezes, so the menu and the images are only ever produced on
// worker threads; the window never waits for them.

use std::{
    cell::RefCell,
    ffi::c_void,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM},
        Graphics::Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
            GetDIBits, GetObjectW, HBITMAP,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IDataObject,
                IPersistFile, STGM_READ,
            },
            Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE},
            Threading::GetCurrentThreadId,
        },
        UI::{
            Shell::{Common::ITEMIDLIST, *},
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, Interface, PCSTR, PCWSTR, w},
};

/// COM set up for the current thread, torn down again on drop.
pub struct ComInit {
    /// Whether our own set-up call succeeded. If the thread was already set
    /// up differently by someone else, it failed, and then the matching
    /// tear-down is not ours to make.
    ours: bool,
}
impl ComInit {
    pub fn new() -> Self {
        // SAFETY: paired with CoUninitialize in Drop on the same thread.
        let ours = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        Self { ours }
    }
}
impl Drop for ComInit {
    fn drop(&mut self) {
        if self.ours {
            // SAFETY: see `new`.
            unsafe { CoUninitialize() };
        }
    }
}

/// Keep this thread's windows alive until they have all closed. Shell
/// commands open windows that belong to the thread that asked for them
/// (confirmations, Properties, Open with), and those need their messages
/// delivered for as long as the user keeps them open.
fn pump_until_windows_close() {
    let settle = Instant::now() + Duration::from_millis(1500);
    // SAFETY: an ordinary message loop for the current thread.
    unsafe {
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if Instant::now() > settle && !this_thread_has_a_window_open() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}

/// Open the Windows Properties window (`verb` "properties") or the "Open
/// with" chooser ("openas") for `path`, on a thread of its own. Both load
/// other programs' shell add-ons, the classic cause of a frozen Explorer, so
/// they are kept away from the window's own thread. `failed` is called if
/// Windows refuses.
pub fn spawn_verb(path: PathBuf, verb: &'static str, failed: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let _com = ComInit::new();
        if crate::win::shell_verb(&path, verb) {
            pump_until_windows_close();
        } else {
            failed();
        }
    });
}

/// The shell's own identifier for a path, freed on drop.
struct Pidl(*mut ITEMIDLIST);
impl Pidl {
    fn new(path: &Path) -> Option<Self> {
        let wide = crate::win::wide(path);
        // SAFETY: valid NUL-terminated string; a null result means "no such item".
        let pidl = unsafe { ILCreateFromPathW(PCWSTR(wide.as_ptr())) };
        (!pidl.is_null()).then_some(Self(pidl))
    }
}
impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: allocated by ILCreateFromPathW and not freed elsewhere.
        unsafe { ILFree(Some(self.0)) };
    }
}

/// The user's usual folders, as the sidebar names them, and how Windows
/// knows each.
pub const USUAL_PLACES: [(&str, windows::core::GUID); 6] = [
    ("Desktop", FOLDERID_Desktop),
    ("Documents", FOLDERID_Documents),
    ("Downloads", FOLDERID_Downloads),
    ("Pictures", FOLDERID_Pictures),
    ("Music", FOLDERID_Music),
    ("Videos", FOLDERID_Videos),
];

/// Where one of the user's usual folders really is. Often not in the
/// profile folder: OneDrive, or the user, can move them anywhere. Not checked
/// on disk (that could wait on a network share), so it may not exist.
pub fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    // SAFETY: on success Windows hands over a string that is ours to free,
    // and it is freed once copied.
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).ok()?;
        let path = PathBuf::from(std::ffi::OsString::from_wide(text.as_wide()));
        windows::Win32::System::Com::CoTaskMemFree(Some(text.0 as *const c_void));
        Some(path).filter(|path| path.is_absolute())
    }
}

/// What a shortcut (.lnk) points to. `None` for one that points to
/// something other than a file or folder, such as a page of the Settings app.
pub fn shortcut_target(shortcut: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let _com = ComInit::new();
    let wide = crate::win::wide(shortcut);
    let mut target = [0u16; 1024];
    // SAFETY: the strings outlive the calls, and both interfaces are let go
    // of before `_com` is.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        link.GetPath(&mut target, std::ptr::null_mut(), 0).ok()?;
    }
    let len = target.iter().position(|&u| u == 0)?;
    (len > 0).then(|| PathBuf::from(std::ffi::OsString::from_wide(&target[..len])))
}

// ---- the full Windows right-click menu --------------------------------

thread_local! {
    // The menu being shown on this thread, so its owner window can pass on
    // the messages that fill in sub-menus such as "Send to" and "Open with".
    static MENU2: RefCell<Option<IContextMenu2>> = const { RefCell::new(None) };
    static MENU3: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
}

unsafe extern "system" fn menu_owner_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        if let Some(menu) = MENU3.with(|m| m.borrow().clone()) {
            let mut result = LRESULT(0);
            // SAFETY: forwarding the message unchanged to the menu's owner.
            if unsafe { menu.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result)) }.is_ok() {
                return result;
            }
        } else if let Some(menu) = MENU2.with(|m| m.borrow().clone()) {
            // SAFETY: as above.
            if unsafe { menu.HandleMenuMsg(msg, wparam, lparam) }.is_ok() {
                return LRESULT(if msg == WM_INITMENUPOPUP { 0 } else { 1 });
            }
        }
    }
    // SAFETY: default handling for everything else.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn note_visible_window(hwnd: HWND, found: LPARAM) -> BOOL {
    // SAFETY: `found` is the &mut bool passed to EnumThreadWindows below.
    unsafe {
        if IsWindowVisible(hwnd).as_bool() {
            *(found.0 as *mut bool) = true;
            return BOOL(0); // stop looking
        }
    }
    BOOL(1)
}

fn this_thread_has_a_window_open() -> bool {
    let mut found = false;
    // SAFETY: the callback only writes through the pointer during this call.
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(note_visible_window), LPARAM(&mut found as *mut bool as isize));
    }
    found
}

/// Show the real Windows context menu for `paths` at the mouse pointer and
/// carry out whatever is picked. Blocks until the menu (and any dialog the
/// chosen command opened, such as Properties) has closed, so call it on a
/// thread of its own. Returns true if a command was chosen.
pub fn run_shell_menu(paths: &[PathBuf]) -> bool {
    let _com = ComInit::new();
    // One menu serves items of one folder: use those next to the first.
    let parent = paths.first().and_then(|p| p.parent());
    let pidls: Vec<Pidl> = paths.iter().filter(|p| p.parent() == parent).filter_map(|p| Pidl::new(p)).collect();
    let Some(first) = pidls.first() else { return false };

    // SAFETY: every pointer handed to the shell below stays alive until the
    // end of this function (`pidls`, `menu`, `hmenu`, `owner`).
    unsafe {
        let Ok(folder) = SHBindToParent::<IShellFolder>(first.0, None) else { return false };
        let children: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| ILFindLastID(p.0) as *const ITEMIDLIST).collect();

        // A hidden window to own the menu and receive its messages.
        let Ok(owner) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        ) else {
            return false;
        };
        let _ = SetWindowSubclass(owner, Some(menu_owner_proc), 1, 0);

        let mut chosen = false;
        if let (Ok(menu), Ok(hmenu)) =
            (folder.GetUIObjectOf::<IContextMenu>(owner, &children, None), CreatePopupMenu())
        {
            let _ = menu.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL | CMF_EXPLORE);
            MENU2.with(|m| *m.borrow_mut() = menu.cast().ok());
            MENU3.with(|m| *m.borrow_mut() = menu.cast().ok());

            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            // The owner must be in front or the menu won't close on an outside click.
            let _ = SetForegroundWindow(owner);
            let command =
                TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, at.x, at.y, owner, None).0;

            MENU2.with(|m| *m.borrow_mut() = None);
            MENU3.with(|m| *m.borrow_mut() = None);

            if command > 0 {
                chosen = true;
                let info = CMINVOKECOMMANDINFO {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                    hwnd: owner,
                    // A command is named by its number, passed in place of a string.
                    lpVerb: PCSTR((command - 1) as usize as *const u8),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                };
                let _ = menu.InvokeCommand(&info);

                // Commands may open windows that live on this thread
                // (confirmations, Properties). Keep it alive until they close.
                pump_until_windows_close();
            }
            let _ = DestroyMenu(hmenu);
        }
        let _ = RemoveWindowSubclass(owner, Some(menu_owner_proc), 1);
        let _ = DestroyWindow(owner);
        chosen
    }
}

// ---- dragging files out to other programs -------------------------------

/// Start a real Windows drag of `paths` from our window, so they can be
/// dropped on Explorer, the desktop, an email and so on. Blocks until the
/// mouse button is released; must be called on the window's own thread.
/// Returns true if the files were moved away by whoever received them.
pub fn drag_out(hwnd: isize, paths: &[PathBuf]) -> bool {
    let pidls: Vec<Pidl> = paths.iter().filter_map(|p| Pidl::new(p)).collect();
    if pidls.is_empty() {
        return false;
    }
    let raw: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0 as *const ITEMIDLIST).collect();
    // SAFETY: `pidls` outlives the calls; the window handle is our own.
    unsafe {
        let Ok(items) = SHCreateShellItemArrayFromIDLists(&raw) else { return false };
        let Ok(data) = items.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) else { return false };
        let allowed = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        match SHDoDragDrop(Some(HWND(hwnd as *mut c_void)), &data, None, allowed) {
            Ok(effect) => effect == DROPEFFECT_MOVE,
            Err(_) => false,
        }
    }
}

/// Where the mouse is, in pixels from the top-left of our window's contents.
pub fn cursor_in_window(hwnd: isize) -> Option<(f32, f32)> {
    let mut at = POINT::default();
    // SAFETY: plain queries writing into `at`.
    unsafe {
        GetCursorPos(&mut at).ok()?;
        if !windows::Win32::Graphics::Gdi::ScreenToClient(HWND(hwnd as *mut c_void), &mut at).as_bool() {
            return None;
        }
    }
    Some((at.x as f32, at.y as f32))
}

// ---- icons and thumbnails -------------------------------------------------

pub struct Pixels {
    pub width: usize,
    pub height: usize,
    /// RGBA, colour already multiplied by alpha.
    pub rgba: Vec<u8>,
}

/// Which picture of a file to ask Windows for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fetch {
    /// Its icon.
    Icon,
    /// A thumbnail of its contents where Windows can make one, else its icon.
    Thumbnail,
}

/// The picture Explorer would show for `path` at `size` pixels (see
/// `Fetch`). Needs COM on the calling thread (`ComInit`). Can be slow; never
/// call it from the UI thread.
pub fn load_image(path: &Path, size: i32, fetch: Fetch) -> Option<Pixels> {
    let mut pixels = load_image_once(path, size, fetch);
    // In a program that has only just started, Windows now and then refuses
    // a request while it is still setting its icon machinery up (seen when
    // several threads ask at the same moment). Ask again before giving up
    // on a file that is plainly there.
    for pause in [60, 250] {
        if pixels.is_some() || std::fs::symlink_metadata(path).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(pause));
        pixels = load_image_once(path, size, fetch);
    }
    pixels
}

fn load_image_once(path: &Path, size: i32, fetch: Fetch) -> Option<Pixels> {
    let wide = crate::win::wide(path);
    // SAFETY: the string outlives the call; the bitmap is deleted before returning.
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let flags = if fetch == Fetch::Icon { SIIGBF_ICONONLY } else { SIIGBF_RESIZETOFIT };
        let bitmap = factory.GetImage(SIZE { cx: size, cy: size }, flags).ok()?;
        let pixels = bitmap_pixels(bitmap);
        let _ = DeleteObject(bitmap.into());
        pixels
    }
}

unsafe fn bitmap_pixels(bitmap: HBITMAP) -> Option<Pixels> {
    unsafe {
        let mut desc = BITMAP::default();
        let got = GetObjectW(
            bitmap.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut desc as *mut BITMAP as *mut c_void),
        );
        if got == 0 || desc.bmWidth <= 0 || desc.bmHeight == 0 {
            return None;
        }
        let (width, height) = (desc.bmWidth, desc.bmHeight.abs());

        // Ask for plain 32-bit pixels, top row first.
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let rows =
            GetDIBits(dc, bitmap, 0, height as u32, Some(rgba.as_mut_ptr() as *mut c_void), &mut info, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        if rows == 0 {
            return None;
        }

        // Windows gives blue-green-red; and pictures without transparency
        // often come with the alpha channel left at zero.
        let no_alpha = rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0);
        for p in rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            if no_alpha {
                p[3] = 255;
            }
        }
        Some(Pixels { width: width as usize, height: height as usize, rgba })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("quicksort-shell-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn windows_says_where_the_usual_folders_are() {
        for (name, id) in USUAL_PLACES {
            let path = known_folder(&id).unwrap_or_else(|| panic!("no path for {name}"));
            assert!(path.is_absolute(), "{name}: {}", path.display());
        }
        // The Desktop, at least, is always there.
        assert!(known_folder(&FOLDERID_Desktop).unwrap().is_dir());
    }

    #[test]
    fn icon_for_a_text_file_has_visible_pixels() {
        let _com = ComInit::new();
        let file = temp_file("note.txt", b"hello");
        let icon = load_image(&file, 32, Fetch::Icon).expect("Windows gave no icon");
        assert_eq!(icon.rgba.len(), icon.width * icon.height * 4);
        assert!(icon.rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 0), "icon is fully transparent");
    }

    #[test]
    fn thumbnail_of_a_red_picture_is_red() {
        let _com = ComInit::new();
        // A 32x32 solid red 24-bit BMP, written by hand.
        let (side, row) = (32u32, 32 * 3);
        let mut bmp = Vec::new();
        bmp.extend(b"BM");
        bmp.extend((54 + row * side).to_le_bytes());
        bmp.extend([0u8; 4]);
        bmp.extend(54u32.to_le_bytes());
        bmp.extend(40u32.to_le_bytes());
        bmp.extend(side.to_le_bytes());
        bmp.extend(side.to_le_bytes());
        bmp.extend(1u16.to_le_bytes());
        bmp.extend(24u16.to_le_bytes());
        bmp.extend([0u8; 24]);
        for _ in 0..side * side {
            bmp.extend([0u8, 0, 255]); // blue, green, red
        }
        let file = temp_file("red.bmp", &bmp);

        let picture = load_image(&file, 64, Fetch::Thumbnail).expect("Windows gave no thumbnail");
        let middle = (picture.height / 2 * picture.width + picture.width / 2) * 4;
        let p = &picture.rgba[middle..middle + 4];
        assert!(p[0] > 200 && p[1] < 60 && p[2] < 60 && p[3] == 255, "middle pixel is {p:?}, expected red");
    }

    #[test]
    fn icons_load_from_several_threads_at_once() {
        // The icon cache has more than one worker; in a process that has
        // not touched the shell yet they all start at the same moment.
        let files = [temp_file("a.zip", b"PK"), temp_file("b.txt", b"x"), temp_file("c.bin", b"x")];
        let folder = files[0].parent().unwrap().to_path_buf();
        let workers: Vec<_> = files
            .into_iter()
            .chain([folder])
            .map(|path| {
                std::thread::spawn(move || {
                    let _com = ComInit::new();
                    (load_image(&path, 32, Fetch::Icon).is_some(), path)
                })
            })
            .collect();
        for worker in workers {
            let (loaded, path) = worker.join().unwrap();
            assert!(loaded, "no icon for {}", path.display());
        }
    }

    #[test]
    fn missing_file_gives_no_image() {
        let _com = ComInit::new();
        assert!(load_image(Path::new(r"C:\quicksort-no-such-file.xyz"), 32, Fetch::Icon).is_none());
    }
}
