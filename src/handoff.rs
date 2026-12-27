// One window for the whole app. Starting QuickSort while it is already open
// (from a shortcut, from Red Sun, from any program that opens a folder with
// it) doesn't open a second window: the new copy hands its path to the one
// that is open, which comes to the front and shows it in a tab, and ends.
//
// The first copy holds a named claim for as long as it is open, and listens
// on a small hidden window. What it hears is only ever a place to show:
// a file is selected in its folder, never opened, so another program can't
// use this to have something run.
//
// Copies with settings of their own (a test, a debug build) are apart.

use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicIsize, Ordering::SeqCst},
        mpsc::Sender,
    },
    time::{Duration, Instant},
};

use eframe::egui;

use crate::{
    fsops::{self, Msg},
    settings,
    win::{self, Sent},
};

/// How long to wait for a copy that is still opening or closing.
const PATIENCE: Duration = Duration::from_secs(5);

/// The claim this copy holds (0 = none).
static CLAIM: AtomicIsize = AtomicIsize::new(0);
/// Whether paths handed over are taken. One lock for both parts, so that a
/// path is never taken by a copy that has just decided to close.
static DOOR: Mutex<Door> = Mutex::new(Door { open: false, knocked: false });
/// The app's window, to bring it to the front (0 until it is there).
static WINDOW: AtomicIsize = AtomicIsize::new(0);

struct Door {
    open: bool,
    /// Something was handed over that the app hasn't drawn a frame for yet.
    knocked: bool,
}

fn door() -> std::sync::MutexGuard<'static, Door> {
    DOOR.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub enum Start {
    /// No other copy is open: this is the one others hand their paths to.
    First,
    /// The open copy has taken it from here; this one is done.
    HandedOver,
    /// Another copy is open but can't be reached (one started as
    /// administrator, or one that hangs): open a window all the same.
    Extra,
}

/// What this copy is claimed under: one name per settings folder.
fn name() -> String {
    let folder = settings::file("").unwrap_or_default().to_string_lossy().to_lowercase();
    // FNV-1a: short, and the same in every version of the app.
    let hash = folder.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    format!("QuickSort-{hash:016x}{}", if cfg!(debug_assertions) { "-debug" } else { "" })
}

fn claim() -> bool {
    let claim = win::claim_name(&name());
    CLAIM.store(claim, SeqCst);
    *door() = Door { open: claim != 0, knocked: false };
    claim != 0
}

/// Find out whether to open a window, handing `path` to the copy that has
/// one. Goes round again for a copy caught while opening or closing.
pub fn start(path: Option<&Path>) -> Start {
    let units: Vec<u16> = path.map(|p| p.as_os_str().encode_wide().collect()).unwrap_or_default();
    let give_up = Instant::now() + PATIENCE;
    loop {
        if claim() {
            return Start::First;
        }
        match win::send_units(&name(), &units) {
            Sent::Taken => return Start::HandedOver,
            Sent::Blocked => return Start::Extra,
            Sent::NotTaken if Instant::now() > give_up => return Start::Extra,
            Sent::NotTaken => std::thread::sleep(Duration::from_millis(40)),
        }
    }
}

/// Listen for paths from copies started later.
pub fn listen(tx: Sender<Msg>, ctx: egui::Context) {
    win::receive_units(&name(), move |units| {
        let mut door = door();
        if !door.open {
            return false;
        }
        door.knocked = true;
        drop(door);
        // In front first: a minimised window doesn't draw, nor act.
        let window = WINDOW.load(SeqCst);
        if window != 0 {
            win::bring_to_front(window);
        }
        let path = PathBuf::from(OsString::from_wide(&units));
        if path.is_absolute() {
            fsops::spawn_show(path, tx.clone(), ctx.clone());
        }
        ctx.request_repaint();
        true
    });
}

/// The app's window is there.
pub fn window_opened(hwnd: isize) {
    WINDOW.store(hwnd, SeqCst);
}

/// A frame is being drawn, and the window stays open.
pub fn seen() {
    door().knocked = false;
}

/// The window is about to close: stop taking paths. False if one came in
/// after the window was told to close; then it is wanted again, and stays.
/// A start that comes later waits for `let_go` and gets a window of its own.
pub fn may_close() -> bool {
    let mut door = door();
    door.open = std::mem::take(&mut door.knocked);
    !door.open
}

/// This copy has saved everything and is closing, or is about to start the
/// next version: another one may take its place.
pub fn let_go() {
    door().open = false;
    win::release_name(CLAIM.swap(0, SeqCst));
}

/// It stays open after all.
pub fn take_back() {
    if CLAIM.load(SeqCst) == 0 {
        claim();
    }
}

/// The folder or file given on the command line, as a full path.
pub fn path_given(mut args: impl Iterator<Item = OsString>) -> Option<PathBuf> {
    let given = args.next().filter(|arg| !arg.is_empty())?;
    let path = match given.to_str() {
        // Programs put quotes around a path, and in "C:\" the backslash makes
        // the closing quote part of it: what arrives is `C:"`.
        Some(text) if text.ends_with('"') => PathBuf::from(format!("{}\\", text.trim_end_matches('"'))),
        // On its own this means "where that drive was last", never wanted here.
        Some(text) if text.len() == 2 && text.ends_with(':') => PathBuf::from(format!("{text}\\")),
        _ => PathBuf::from(given),
    };
    // By its parts, so without a "\" at the end (except a drive's own).
    Some(std::path::absolute(path).ok()?.components().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(arg: &str) -> Option<String> {
        path_given([OsString::from(arg)].into_iter()).map(|p| p.display().to_string())
    }

    #[test]
    fn paths_arrive_whole_however_they_are_written() {
        assert_eq!(given(r"C:\Users").as_deref(), Some(r"C:\Users"));
        assert_eq!(given(r"C:\Users\").as_deref(), Some(r"C:\Users"));
        assert_eq!(given("C:/Users/me").as_deref(), Some(r"C:\Users\me"));
        assert_eq!(given(r"C:\").as_deref(), Some(r"C:\"));
        // `"C:\"` and `"C:\Users\"` as Windows passes them on.
        assert_eq!(given("C:\"").as_deref(), Some(r"C:\"));
        assert_eq!(given("C:\\Users\"").as_deref(), Some(r"C:\Users"));
        assert_eq!(given("C:").as_deref(), Some(r"C:\"));
        assert_eq!(given(r"\\server\share").as_deref(), Some(r"\\server\share\"));
        assert_eq!(given(""), None);
        assert_eq!(path_given(std::iter::empty()), None);
        let here = std::env::current_dir().unwrap();
        assert_eq!(given("."), Some(here.display().to_string()));
        assert_eq!(given("src"), Some(here.join("src").display().to_string()));
    }

    #[test]
    fn a_path_that_comes_while_closing_keeps_the_window_open() {
        // (The one test that uses the door, which the whole app shares.)
        *door() = Door { open: true, knocked: false };
        door().knocked = true; // Handed over...
        seen(); // ...and shown, before the window is closed.
        assert!(may_close());
        assert!(!door().open, "nothing is taken once it closes");

        *door() = Door { open: true, knocked: true };
        assert!(!may_close(), "wanted again, so it stays");
        assert!(door().open);
        assert!(may_close(), "and the next time it closes");
    }

    #[test]
    fn a_name_is_claimed_once_and_free_again_after() {
        let name = format!("QuickSort-test-claim-{}", std::process::id());
        let first = win::claim_name(&name);
        assert_ne!(first, 0);
        assert_eq!(win::claim_name(&name), 0, "claimed twice");
        win::release_name(first);
        let again = win::claim_name(&name);
        assert_ne!(again, 0, "not free after release");
        win::release_name(again);
    }

    #[test]
    fn a_path_reaches_the_copy_that_listens() {
        let name = format!("QuickSort-test-send-{}", std::process::id());
        let units: Vec<u16> = r"C:\Caf\u{e9}\\u{1f4c1} x".encode_utf16().collect();
        assert_eq!(win::send_units(&name, &units), Sent::NotTaken, "nobody listens yet");

        let (tx, rx) = std::sync::mpsc::channel();
        win::receive_units(&name, move |heard| {
            let take = !heard.is_empty();
            tx.send(heard).unwrap();
            take
        });
        let give_up = Instant::now() + Duration::from_secs(5);
        while win::send_units(&name, &units) != Sent::Taken {
            assert!(Instant::now() < give_up, "never taken");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(rx.recv().unwrap(), units);
        // Nothing to show is passed on too, and a "no" comes back as one.
        assert_eq!(win::send_units(&name, &[]), Sent::NotTaken);
        assert_eq!(rx.recv().unwrap(), Vec::<u16>::new());
    }
}
