// Our own title bar. The window keeps its normal Windows frame (so it still
// has a shadow, rounded corners, resizing, Snap and Aero Shake), but the
// caption strip at the top is removed and the app draws its toolbar there,
// with its own minimise, maximise and close buttons.
//
// This works by putting a function in front of the window's message handler:
// - WM_NCCALCSIZE: give the caption's space to the app.
// - WM_NCHITTEST: tell Windows which parts of the app's own toolbar act like
//   a caption (drag to move, double-click to maximise, right-click for the
//   window menu), where the top resize edge is, and where the maximise
//   button is, so that hovering it shows the Snap Layouts flyout.
// Everything else goes on to the handler that was there before.
//
// The toolbar reports where those parts are once per frame (`set_regions`).
#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::{
    ffi::c_void,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering},
    },
};

use eframe::egui;

type HWND = isize;
type LRESULT = isize;

#[repr(C)]
#[derive(Clone, Copy)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct NCCALCSIZE_PARAMS {
    rgrc: [RECT; 3],
    lppos: *mut c_void,
}

#[repr(C)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
struct TRACKMOUSEEVENT {
    cbSize: u32,
    dwFlags: u32,
    hwndTrack: HWND,
    dwHoverTime: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowLongPtrW(hwnd: HWND, index: i32, value: isize) -> isize;
    fn CallWindowProcW(prev: isize, hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> LRESULT;
    fn GetDpiForWindow(hwnd: HWND) -> u32;
    fn GetSystemMetricsForDpi(index: i32, dpi: u32) -> i32;
    fn IsZoomed(hwnd: HWND) -> i32;
    fn ScreenToClient(hwnd: HWND, point: *mut POINT) -> i32;
    fn GetClientRect(hwnd: HWND, rect: *mut RECT) -> i32;
    fn SetWindowPos(hwnd: HWND, after: HWND, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn ShowWindow(hwnd: HWND, cmd: i32) -> i32;
    fn TrackMouseEvent(track: *mut TRACKMOUSEEVENT) -> i32;
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(hwnd: HWND, attribute: u32, value: *const c_void, size: u32) -> i32;
}

const GWLP_WNDPROC: i32 = -4;
const WM_NCCALCSIZE: u32 = 0x0083;
const WM_NCHITTEST: u32 = 0x0084;
const WM_NCMOUSEMOVE: u32 = 0x00A0;
const WM_NCLBUTTONDOWN: u32 = 0x00A1;
const WM_NCLBUTTONUP: u32 = 0x00A2;
const WM_NCLBUTTONDBLCLK: u32 = 0x00A3;
const WM_NCMOUSELEAVE: u32 = 0x02A2;
const HTCLIENT: isize = 1;
const HTCAPTION: isize = 2;
const HTMAXBUTTON: isize = 9;
const HTTOP: isize = 12;
const HTTOPLEFT: isize = 13;
const HTTOPRIGHT: isize = 14;
const SM_CYFRAME: i32 = 33;
const SM_CXPADDEDBORDER: i32 = 92;
const SWP_NOSIZE: u32 = 0x1;
const SWP_NOMOVE: u32 = 0x2;
const SWP_NOZORDER: u32 = 0x4;
const SWP_NOACTIVATE: u32 = 0x10;
const SWP_FRAMECHANGED: u32 = 0x20;
const TME_LEAVE: u32 = 0x2;
const TME_NONCLIENT: u32 = 0x10;
const SW_MAXIMIZE: i32 = 3;
const SW_RESTORE: i32 = 9;
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;

/// The window's message handler from before ours (0 = ours is not in place).
static OLD_PROC: AtomicIsize = AtomicIsize::new(0);
static CTX: OnceLock<egui::Context> = OnceLock::new();
static MAX_HOVER: AtomicBool = AtomicBool::new(false);
static MAX_PRESSED: AtomicBool = AtomicBool::new(false);
/// How many pixels of caption and frame were taken off the top, the last
/// time Windows asked while the window was not maximised.
static REMOVED_TOP: AtomicI32 = AtomicI32::new(0);

/// Parts of the window in client pixels, as last reported by the toolbar.
#[derive(Default)]
struct Regions {
    /// Act like a caption...
    drag: Vec<RECT>,
    /// ...except where these are (buttons, tabs, the search field).
    holes: Vec<RECT>,
    max_button: Option<RECT>,
}

static REGIONS: Mutex<Regions> = Mutex::new(Regions { drag: Vec::new(), holes: Vec::new(), max_button: None });

fn contains(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn top_edge(hwnd: HWND) -> i32 {
    // SAFETY: plain queries about our own window.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

fn repaint() {
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> LRESULT {
    let old = OLD_PROC.load(Ordering::Relaxed);
    // SAFETY (whole function): Windows calls this on the window's own thread
    // with pointers that are valid for the message being handled.
    unsafe {
        match msg {
            WM_NCCALCSIZE if wparam != 0 => {
                let params = &mut *(lparam as *mut NCCALCSIZE_PARAMS);
                let top = params.rgrc[0].top;
                // Let Windows work out the left, right and bottom edges as
                // usual, then take back the caption at the top.
                let result = CallWindowProcW(old, hwnd, msg, wparam, lparam);
                if IsZoomed(hwnd) != 0 {
                    // A maximised window hangs over the screen's edges by its
                    // frame; keep the toolbar on screen.
                    params.rgrc[0].top = top + top_edge(hwnd);
                } else {
                    REMOVED_TOP.store(params.rgrc[0].top - top, Ordering::Relaxed);
                    params.rgrc[0].top = top;
                }
                return result;
            }
            WM_NCHITTEST => {
                let hit = CallWindowProcW(old, hwnd, msg, wparam, lparam);
                if hit != HTCLIENT {
                    return hit; // the left, right and bottom resize edges
                }
                let mut point = POINT { x: (lparam & 0xffff) as i16 as i32, y: ((lparam >> 16) & 0xffff) as i16 as i32 };
                ScreenToClient(hwnd, &mut point);
                let (x, y) = (point.x, point.y);
                if IsZoomed(hwnd) == 0 {
                    let edge = top_edge(hwnd);
                    if y < edge {
                        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                        GetClientRect(hwnd, &mut client);
                        return if x < edge * 2 {
                            HTTOPLEFT
                        } else if x >= client.right - edge * 2 {
                            HTTOPRIGHT
                        } else {
                            HTTOP
                        };
                    }
                }
                let regions = REGIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if regions.max_button.is_some_and(|r| contains(&r, x, y)) {
                    return HTMAXBUTTON;
                }
                if regions.holes.iter().any(|r| contains(r, x, y)) {
                    return HTCLIENT;
                }
                if regions.drag.iter().any(|r| contains(r, x, y)) {
                    return HTCAPTION;
                }
                return HTCLIENT;
            }
            WM_NCMOUSEMOVE => {
                let over = wparam as isize == HTMAXBUTTON;
                if over != MAX_HOVER.swap(over, Ordering::Relaxed) {
                    repaint();
                }
                if over {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut track);
                    // Not passed on: Windows would draw its own old button.
                    return 0;
                }
                MAX_PRESSED.store(false, Ordering::Relaxed);
            }
            WM_NCMOUSELEAVE => {
                MAX_HOVER.store(false, Ordering::Relaxed);
                MAX_PRESSED.store(false, Ordering::Relaxed);
                repaint();
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wparam as isize == HTMAXBUTTON => {
                MAX_PRESSED.store(true, Ordering::Relaxed);
                repaint();
                return 0;
            }
            WM_NCLBUTTONUP if wparam as isize == HTMAXBUTTON => {
                if MAX_PRESSED.swap(false, Ordering::Relaxed) {
                    toggle_maximized(hwnd);
                }
                repaint();
                return 0;
            }
            _ => {}
        }
        CallWindowProcW(old, hwnd, msg, wparam, lparam)
    }
}

/// Have Windows recalculate the frame (after ours went in or out).
fn frame_changed(hwnd: HWND) {
    // SAFETY: our own window; nothing moves or resizes but the frame.
    unsafe {
        SetWindowPos(hwnd, 0, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Take over the title bar. Returns false if it was already done.
pub fn install(hwnd: HWND, ctx: &egui::Context) -> bool {
    if hwnd == 0 || OLD_PROC.load(Ordering::Relaxed) != 0 {
        return false;
    }
    let _ = CTX.set(ctx.clone());
    // SAFETY: replacing our own window's handler with one that passes on
    // everything it does not handle to the one it replaced.
    let old = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, wndproc as *const () as isize) };
    if old == 0 {
        return false;
    }
    OLD_PROC.store(old, Ordering::Relaxed);
    frame_changed(hwnd);
    true
}

/// Give the title bar back to Windows.
pub fn uninstall(hwnd: HWND) {
    let old = OLD_PROC.swap(0, Ordering::Relaxed);
    if hwnd == 0 || old == 0 {
        return;
    }
    // SAFETY: putting back the handler that was there before ours.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, old) };
    REMOVED_TOP.store(0, Ordering::Relaxed);
    frame_changed(hwnd);
}

pub fn active() -> bool {
    OLD_PROC.load(Ordering::Relaxed) != 0
}

/// Where the caption-like parts, the holes in them and the maximise button
/// are this frame, in egui points (converted here to client pixels).
pub fn set_regions(drag: &[egui::Rect], holes: &[egui::Rect], max_button: Option<egui::Rect>, pixels_per_point: f32) {
    let px = |r: &egui::Rect| RECT {
        left: (r.min.x * pixels_per_point).floor() as i32,
        top: (r.min.y * pixels_per_point).floor() as i32,
        right: (r.max.x * pixels_per_point).ceil() as i32,
        bottom: (r.max.y * pixels_per_point).ceil() as i32,
    };
    let mut regions = REGIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    regions.drag = drag.iter().map(px).collect();
    regions.holes = holes.iter().map(px).collect();
    regions.max_button = max_button.as_ref().map(px);
}

pub fn max_hovered() -> bool {
    MAX_HOVER.load(Ordering::Relaxed)
}

pub fn max_pressed() -> bool {
    MAX_PRESSED.load(Ordering::Relaxed)
}

/// Pixels of caption taken off the top; the window is that much taller
/// inside than Windows was asked for, which saved sizes have to allow for.
pub fn removed_top_pixels() -> i32 {
    if active() { REMOVED_TOP.load(Ordering::Relaxed) } else { 0 }
}

pub fn toggle_maximized(hwnd: HWND) {
    // SAFETY: plain window commands on our own window.
    unsafe {
        let zoomed = IsZoomed(hwnd) != 0;
        ShowWindow(hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
    }
}

/// Dark or light window border, to go with the theme.
pub fn set_dark(hwnd: HWND, dark: bool) {
    if hwnd == 0 {
        return;
    }
    let value: i32 = dark.into();
    // SAFETY: the attribute takes a 4-byte BOOL, which `value` is. Older
    // Windows versions refuse the attribute, which is harmless.
    unsafe {
        DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&value as *const i32).cast(), 4);
    }
}
