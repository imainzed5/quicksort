// Copying and moving files: with live progress, pause and cancel, and a
// choice about what to do when a name already exists at the destination.
//
// Three rules keep it safe. A file only gets its name once it is completely
// written: until then it has a temporary one beside it, so whatever stops the
// copy (a cancel, a crash, the power going) never leaves a broken file that
// looks whole, and never costs the file it was to replace. A copy that is
// cancelled removes what it had created so far, leaving no half-copied
// folders behind. And nothing is ever put in place of itself: one folder can
// be reached by several paths, so it is Windows that is asked whether two
// paths lead to the same thing, not their spelling.
//
// Like everything slow, it runs on a worker thread: jobs wait in one queue
// and run one after the other, so two big copies don't fight over the disk.

use std::{
    ffi::{OsStr, c_void},
    fmt::Display,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, Sender},
    },
    thread,
    time::Duration,
};

use eframe::egui;

use crate::{
    fsops::{Msg, UndoOp, remove_file_force, taken, unique_dest},
    util::human_size,
    win::{self, ItemId, item_id, same_item},
};

/// Why an item is left alone that was to replace itself.
const SAME_ITEM: &str = "it is already there: both paths lead to this same item";

/// Shared between the worker (which updates it) and the UI (which draws it
/// and may set `cancel` or `paused`).
#[derive(Default)]
pub struct Progress {
    /// Bytes to copy in total; 0 while unknown (still counting, or a move
    /// that is just a rename).
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    /// Top-level items finished so far.
    pub done_items: AtomicU64,
    pub cancel: AtomicBool,
    pub paused: AtomicBool,
    /// Set once the job has left the queue and begun.
    pub started: AtomicBool,
    /// Name of the file being copied right now.
    pub current: Mutex<String>,
    /// Tests only: cancel by itself once this many bytes are done (0 =
    /// never), so that a cancel lands at an exact point every time.
    #[cfg(test)]
    pub cancel_at: AtomicU64,
}

impl Progress {
    /// Sit out a pause. Returns true if the job has been cancelled.
    pub fn wait_if_paused(&self) -> bool {
        #[cfg(test)]
        {
            let at = self.cancel_at.load(Relaxed);
            if at > 0 && self.done_bytes.load(Relaxed) >= at {
                self.cancel.store(true, Relaxed);
            }
        }
        while self.paused.load(Relaxed) && !self.cancel.load(Relaxed) {
            thread::sleep(Duration::from_millis(40));
        }
        self.cancel.load(Relaxed)
    }

    pub fn set_current(&self, path: &Path) {
        if let Ok(mut current) = self.current.lock() {
            *current = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OnConflict {
    /// Don't touch anything if a name clashes; report back and let the user choose.
    Ask,
    /// Keep the existing item and add the new one as "name (2)".
    KeepBoth,
    /// Replace existing files; merge into existing folders.
    Replace,
    /// Leave the existing item and don't copy that one.
    Skip,
}

#[derive(Clone)]
pub struct PasteRequest {
    pub sources: Vec<PathBuf>,
    pub dest_dir: PathBuf,
    pub cut: bool,
    pub on_conflict: OnConflict,
    /// Names the user answered for one by one, where that differs from
    /// `on_conflict`.
    pub per_item: Vec<(String, OnConflict)>,
    /// The sources were cut to the Windows clipboard. They stay on it until
    /// they have actually been moved (see `release_clipboard`), so a paste
    /// that is cancelled or skipped loses nothing.
    pub from_clipboard: bool,
}

impl PasteRequest {
    pub fn new(sources: Vec<PathBuf>, dest_dir: PathBuf, cut: bool) -> Self {
        Self { sources, dest_dir, cut, on_conflict: OnConflict::Ask, per_item: Vec::new(), from_clipboard: false }
    }

    fn choice_for(&self, name: &OsStr) -> OnConflict {
        let name = name.to_string_lossy();
        self.per_item.iter().find(|(n, _)| *n == name).map_or(self.on_conflict, |(_, choice)| *choice)
    }

    fn may_replace(&self) -> bool {
        self.on_conflict == OnConflict::Replace || self.per_item.iter().any(|(_, c)| *c == OnConflict::Replace)
    }
}

/// One file or folder that could not be copied, and why.
#[derive(Clone)]
pub struct Failure {
    pub path: PathBuf,
    pub error: String,
}

/// What a finished job has to say for itself.
pub struct Outcome {
    /// For the status bar.
    pub text: String,
    /// Everything that went wrong, not just the first problem.
    pub failures: Vec<Failure>,
    /// The request to run to try the failed items again.
    pub retry: Option<PasteRequest>,
    /// How to take the job back, when that can be done cleanly.
    pub undo: Option<UndoOp>,
}

impl Outcome {
    pub fn message(text: impl Into<String>) -> Self {
        Self { text: text.into(), failures: Vec::new(), retry: None, undo: None }
    }
}

pub(crate) fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

/// The copy was cancelled part-way (as opposed to a file failing, which is
/// noted and passed over).
struct Cancelled;

/// What one top-level item needs while it is being copied.
struct Run<'a> {
    progress: &'a Progress,
    failures: Vec<Failure>,
    /// Links to folders that were left out (see `copy_tree`).
    skipped_links: usize,
    /// Files and folders made for the item in hand, oldest first, so a
    /// cancelled copy can take them away again.
    created: Vec<PathBuf>,
    /// The item in hand replaced or merged into something that was already
    /// there, so undoing it would not give back what was there before.
    replaced: bool,
    /// The folder being pasted into and every folder it is in, looked up
    /// once (see `dest_line`).
    dest_line: Option<Vec<ItemId>>,
    /// Never use a rename to move: behave as if the destination were on
    /// another drive. Lets the tests reach the copy-then-delete path.
    no_rename: bool,
}

impl<'a> Run<'a> {
    fn new(progress: &'a Progress, no_rename: bool) -> Self {
        Self {
            progress,
            failures: Vec::new(),
            skipped_links: 0,
            created: Vec::new(),
            replaced: false,
            dest_line: None,
            no_rename,
        }
    }

    /// What `dest_dir` (the same for the whole job) really is, followed by
    /// every folder above it, however its path is written.
    fn dest_line(&mut self, dest_dir: &Path) -> &[ItemId] {
        self.dest_line.get_or_insert_with(|| {
            let real = fs::canonicalize(dest_dir).unwrap_or_else(|_| dest_dir.to_path_buf());
            real.ancestors().filter_map(item_id).collect()
        })
    }

    fn fail(&mut self, path: &Path, error: impl Display) {
        self.failures.push(Failure { path: path.to_path_buf(), error: error.to_string() });
    }

    /// Remove what the item in hand has created, newest first. Folders only
    /// go if they are empty, so nothing that was there before is touched.
    fn roll_back(&mut self) {
        for path in self.created.drain(..).rev() {
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                let _ = fs::remove_dir(&path);
            } else {
                let _ = remove_file_force(&path);
            }
        }
    }
}

/// Total size of the files under `path`, not following links.
fn tree_size(path: &Path, progress: &Progress) -> u64 {
    if progress.cancel.load(Relaxed) {
        return 0;
    }
    let Ok(md) = fs::symlink_metadata(path) else { return 0 };
    if md.is_dir() {
        fs::read_dir(path)
            .map(|rd| rd.flatten().map(|item| tree_size(&item.path(), progress)).sum())
            .unwrap_or(0)
    } else {
        md.len()
    }
}

/// Copy one file, reporting bytes as they are written, waiting while
/// `progress.paused` is set and stopping part-way if `progress.cancel` is.
/// Windows does the copying itself here, so timestamps and attributes are
/// preserved and a cancelled copy leaves no half-written file behind.
#[cfg(windows)]
fn copy_file(src: &Path, dst: &Path, progress: &Progress) -> io::Result<()> {
    type Callback =
        unsafe extern "system" fn(i64, i64, i64, i64, u32, u32, *mut c_void, *mut c_void, *const c_void) -> u32;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CopyFileExW(
            src: *const u16,
            dst: *const u16,
            callback: Option<Callback>,
            data: *const c_void,
            cancel: *mut i32,
            flags: u32,
        ) -> i32;
    }
    struct State<'a> {
        progress: &'a Progress,
        seen: u64,
    }
    unsafe extern "system" fn on_progress(
        _total: i64,
        transferred: i64,
        _stream_size: i64,
        _stream_transferred: i64,
        _stream: u32,
        _reason: u32,
        _src: *mut c_void,
        _dst: *mut c_void,
        data: *const c_void,
    ) -> u32 {
        // SAFETY: `data` is the `State` passed to CopyFileExW below, which
        // outlives the call and is only touched from this callback meanwhile.
        let state = unsafe { &mut *(data as *mut State) };
        let now = transferred.max(0) as u64;
        state.progress.done_bytes.fetch_add(now.saturating_sub(state.seen), Relaxed);
        state.seen = now;
        // A pause is simply waited out here, between two chunks.
        // 1 = PROGRESS_CANCEL, 0 = PROGRESS_CONTINUE
        u32::from(state.progress.wait_if_paused())
    }

    let (src_w, dst_w) = (crate::win::wide_path(src), crate::win::wide_path(dst));
    let mut state = State { progress, seen: 0 };
    // SAFETY: both strings are NUL-terminated and live across the call; the
    // callback and its state are described above.
    let ok = unsafe {
        CopyFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            Some(on_progress),
            &mut state as *mut State as *const c_void,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        return Err(if progress.cancel.load(Relaxed) { cancelled() } else { err });
    }
    // Make sure the whole file is counted even if the last callback was early.
    let len = fs::metadata(dst).map_or(state.seen, |m| m.len());
    progress.done_bytes.fetch_add(len.saturating_sub(state.seen), Relaxed);
    Ok(())
}

#[cfg(not(windows))]
fn copy_file(src: &Path, dst: &Path, progress: &Progress) -> io::Result<()> {
    let bytes = fs::copy(src, dst)?;
    progress.done_bytes.fetch_add(bytes, Relaxed);
    Ok(())
}

/// A name next to `dst` that nothing else uses, for writing a file before it
/// takes `dst`'s place.
fn temp_beside(dst: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    dst.with_file_name(format!("~qs-{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Relaxed)))
}

/// Whether `name` is a file this running copy of the app is still writing.
/// Lists leave those out. One left behind by a crash does show, so that it
/// can be deleted.
pub(crate) fn is_being_written(name: &str) -> bool {
    name.strip_prefix("~qs-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(id, _)| id.parse() == Ok(std::process::id()))
}

/// Do `rename`, trying again for a moment if the file is in use: a virus
/// scanner likes to open a file the instant it has been written.
fn when_let_go(mut rename: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    for pause in [20, 80, 200] {
        match rename() {
            Err(e) if matches!(e.raw_os_error(), Some(ACCESS_DENIED | SHARING_VIOLATION)) => {
                thread::sleep(Duration::from_millis(pause));
            }
            done => return done,
        }
    }
    rename()
}

/// Put the finished `tmp` where `dst` is, in one step.
fn swap_in(tmp: &Path, dst: &Path) -> io::Result<()> {
    when_let_go(|| match fs::rename(tmp, dst) {
        // A read-only file can't be replaced until that mark is taken off.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let mut permissions = fs::symlink_metadata(dst)?.permissions();
            if !permissions.readonly() {
                return Err(e);
            }
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            fs::set_permissions(dst, permissions)?;
            fs::rename(tmp, dst)
        }
        other => other,
    })
}

/// Copy `src` to `dst` without ever leaving `dst` damaged or half written:
/// the copy is made beside it under a temporary name and gets its real one
/// only once it is complete. `replacing` says whether a file is there now;
/// if not, one that turns up meanwhile is left alone and this fails.
fn copy_file_safely(src: &Path, dst: &Path, replacing: bool, run: &mut Run) -> io::Result<()> {
    let tmp = temp_beside(dst);
    let result = copy_file(src, &tmp, run.progress).and_then(|()| {
        if replacing { swap_in(&tmp, dst) } else { when_let_go(|| win::rename_new(&tmp, dst)) }
    });
    if result.is_err() {
        let _ = remove_file_force(&tmp);
    } else if replacing {
        run.replaced = true;
    } else {
        run.created.push(dst.to_path_buf());
    }
    result
}

/// Copy `src` (a file or a whole folder) to `dst`; when `moving`, each file's
/// original is removed as soon as its copy is safely in place.
///
/// A file that can't be copied is noted in `run.failures` and passed over,
/// so one locked file doesn't stop a large copy. Only a cancel ends it early.
fn copy_tree(src: &Path, dst: &Path, moving: bool, run: &mut Run) -> Result<(), Cancelled> {
    if run.progress.wait_if_paused() {
        return Err(Cancelled);
    }
    let md = match fs::symlink_metadata(src) {
        Ok(md) => md,
        Err(e) => {
            run.fail(src, e);
            return Ok(());
        }
    };
    if md.file_type().is_symlink() && src.is_dir() {
        // A link to a folder: left out rather than followed, since it may
        // point back up the tree and never end. It is counted, so the user
        // is told instead of finding out later.
        run.skipped_links += 1;
        return Ok(());
    }
    let there = taken(dst);
    if there && same_item(src, dst) {
        // Reached by another path, or by a folder link further in. Going on
        // would swap a copy in and then remove "the original": the same file.
        run.fail(src, SAME_ITEM);
        return Ok(());
    }
    if md.is_dir() {
        if !there {
            if let Err(e) = fs::create_dir(dst) {
                run.fail(src, e);
                return Ok(());
            }
            run.created.push(dst.to_path_buf());
        } else if dst.is_dir() {
            run.replaced = true; // merging into a folder that was already there
        } else {
            run.fail(src, "a file with this name is in the way");
            return Ok(());
        }
        let reader = match fs::read_dir(src) {
            Ok(reader) => reader,
            Err(e) => {
                run.fail(src, e);
                return Ok(());
            }
        };
        for item in reader {
            match item {
                Ok(item) => copy_tree(&item.path(), &dst.join(item.file_name()), moving, run)?,
                Err(e) => run.fail(src, e),
            }
        }
        if moving {
            // Goes only if everything inside was moved out.
            let _ = fs::remove_dir(src);
        }
        return Ok(());
    }

    if there && dst.is_dir() {
        run.fail(src, "a folder with this name is in the way");
        return Ok(());
    }
    run.progress.set_current(src);
    match copy_file_safely(src, dst, there, run) {
        Ok(()) => {
            if moving && let Err(e) = remove_file_force(src) {
                run.fail(src, format!("copied, but the original could not be removed: {e}"));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(Cancelled),
        Err(e) => run.fail(src, e),
    }
    Ok(())
}

/// Whether two paths are written the same, ignoring upper and lower case.
/// Two that are not may still lead to the same place (see `win::same_item`).
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    a.components().count() == b.components().count() && is_inside(a, b)
}

/// Whether `inner` is `outer` itself or somewhere beneath it, ignoring upper
/// and lower case (Windows treats "C:\Data" and "c:\data" as one folder).
fn is_inside(inner: &Path, outer: &Path) -> bool {
    let mut inner = inner.components();
    outer.components().all(|step| inner.next().is_some_and(|i| i.as_os_str().eq_ignore_ascii_case(step.as_os_str())))
}

fn check_space(dest_dir: &Path, needed: u64) -> io::Result<()> {
    match crate::win::disk_space(dest_dir) {
        Some((_, free)) if needed > free => Err(io::Error::other(format!(
            "not enough space: {} needed, {} free",
            human_size(needed),
            human_size(free)
        ))),
        _ => Ok(()),
    }
}

/// Move `from` to `to` (which must be free), across drives if need be.
/// Used to undo a move or a rename.
pub(crate) fn move_path(from: &Path, to: &Path) -> io::Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let progress = Progress::default();
    let mut run = Run::new(&progress, false);
    match copy_tree(from, to, true, &mut run) {
        Err(Cancelled) => Err(cancelled()),
        Ok(()) => match run.failures.first() {
            None => Ok(()),
            Some(failure) => Err(io::Error::other(failure.error.clone())),
        },
    }
}

/// How one top-level item ended up.
#[derive(Debug)]
pub(crate) enum Pasted {
    /// Left out because of a name clash, or because it is a link to a folder.
    Skipped,
    /// Copied or moved to `dst`. `clean` means nothing that existed before
    /// was replaced or merged into, so it can be undone exactly.
    Done { dst: PathBuf, clean: bool },
}

/// Copy or move one top-level item into `dest_dir`.
///
/// An error means the item as a whole could not be done (or the job was
/// cancelled). Trouble with single files inside a folder is added to
/// `run.failures` instead, and the rest of the folder still goes.
fn paste_item(src: &Path, dest_dir: &Path, cut: bool, on_conflict: OnConflict, run: &mut Run) -> io::Result<Pasted> {
    let name = src.file_name().ok_or_else(|| io::Error::other("can't copy a drive root"))?;
    let is_folder = fs::symlink_metadata(src)?.is_dir();
    let inside_itself = is_inside(dest_dir, src)
        || (is_folder && item_id(src).is_some_and(|id| run.dest_line(dest_dir).contains(&id)));
    if inside_itself {
        return Err(io::Error::other("can't put a folder inside itself"));
    }
    let same_folder = src.parent().is_some_and(|parent| {
        same_path(parent, dest_dir) || item_id(parent).is_some_and(|id| run.dest_line(dest_dir).first() == Some(&id))
    });
    if cut && same_folder {
        // Moving something to where it already is.
        return Ok(Pasted::Done { dst: src.to_path_buf(), clean: false });
    }

    let plain = dest_dir.join(name);
    let dst = if same_folder {
        unique_dest(dest_dir, name) // Copy next to itself: always a new name.
    } else if taken(&plain) {
        match on_conflict {
            OnConflict::Skip => return Ok(Pasted::Skipped),
            OnConflict::Replace => plain,
            OnConflict::KeepBoth | OnConflict::Ask => unique_dest(dest_dir, name),
        }
    } else {
        plain
    };
    let fresh = !taken(&dst);
    if !fresh && same_item(src, &dst) {
        return Err(io::Error::other(SAME_ITEM));
    }
    run.created.clear();
    run.replaced = false;
    let problems_before = run.failures.len();

    if cut {
        // On the same drive a rename is instant, and it replaces an existing
        // file in a single step: the old file is there until the new one is.
        // (A folder can't be renamed over a folder; that is merged below.)
        let can_rename = fresh || (!is_folder && dst.is_file());
        if !run.no_rename && can_rename && fs::rename(src, &dst).is_ok() {
            return Ok(Pasted::Done { dst, clean: fresh });
        }
        // Another drive: it has to be copied over and then removed here.
        let size = tree_size(src, run.progress);
        run.progress.total_bytes.fetch_add(size, Relaxed);
        if fresh {
            check_space(dest_dir, size)?;
        }
    }

    let links_before = run.skipped_links;
    match copy_tree(src, &dst, cut, run) {
        // The item itself is a link to a folder, and was left out.
        Ok(()) if !is_folder && run.skipped_links > links_before => return Ok(Pasted::Skipped),
        Ok(()) => {}
        Err(Cancelled) => {
            // A cancelled copy takes back what it made. A cancelled move
            // can't: the files already moved are gone from the source, so
            // they stay where they are and the rest stays behind, with
            // nothing lost.
            if !cut {
                run.roll_back();
            }
            return Err(cancelled());
        }
    }
    let clean = fresh && !run.replaced && run.failures.len() == problems_before;
    Ok(Pasted::Done { dst, clean })
}

/// Names in the request that already exist at the destination.
pub(crate) fn find_clashes(req: &PasteRequest) -> Vec<String> {
    // What is already in the destination folder doesn't clash with itself.
    // The items mostly come from one folder, so that is looked at only once.
    let dest = item_id(&req.dest_dir);
    let mut last: Option<(&Path, bool)> = None;
    let mut clashes = Vec::new();
    for src in &req.sources {
        let (Some(parent), Some(name)) = (src.parent(), src.file_name()) else { continue };
        let at_home = match last {
            Some((known, answer)) if known == parent => answer,
            _ => same_path(parent, &req.dest_dir) || (dest.is_some() && item_id(parent) == dest),
        };
        last = Some((parent, at_home));
        if !at_home && taken(&req.dest_dir.join(name)) {
            clashes.push(name.to_string_lossy().into_owned());
        }
    }
    clashes
}

/// Do the whole request on the calling thread.
pub(crate) fn run_paste(req: &PasteRequest, progress: &Progress) -> Outcome {
    run_paste_with(req, progress, false)
}

fn run_paste_with(req: &PasteRequest, progress: &Progress, no_rename: bool) -> Outcome {
    let verb = if req.cut { "Moved" } else { "Copied" };
    let total = req.sources.len();
    if !req.cut {
        let bytes: u64 = req.sources.iter().map(|src| tree_size(src, progress)).sum();
        progress.total_bytes.store(bytes, Relaxed);
        // Find out now, not after an hour of copying. (When files are being
        // replaced the space they free isn't known, so that case is let through.)
        if !req.may_replace()
            && !progress.cancel.load(Relaxed)
            && let Err(e) = check_space(&req.dest_dir, bytes)
        {
            return Outcome {
                text: format!("Nothing copied — {e} on the destination drive"),
                failures: Vec::new(),
                retry: Some(req.clone()),
                undo: None,
            };
        }
    }

    let mut run = Run::new(progress, no_rename);
    let (mut ok, mut skipped) = (0, 0);
    let mut failed_sources = Vec::new();
    let mut clean_pairs = Vec::new();
    for src in &req.sources {
        if progress.wait_if_paused() {
            break;
        }
        let problems_before = run.failures.len();
        let choice = src.file_name().map_or(req.on_conflict, |name| req.choice_for(name));
        match paste_item(src, &req.dest_dir, req.cut, choice, &mut run) {
            Ok(Pasted::Skipped) => skipped += 1,
            Ok(Pasted::Done { dst, clean }) => {
                if run.failures.len() > problems_before {
                    failed_sources.push(src.clone());
                } else {
                    ok += 1;
                    if clean {
                        clean_pairs.push((src.clone(), dst));
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => break,
            Err(e) => {
                run.fail(src, e);
                failed_sources.push(src.clone());
            }
        }
        progress.done_items.fetch_add(1, Relaxed);
    }

    let mut text = if progress.cancel.load(Relaxed) {
        format!("Cancelled — {verb} {ok} of {total}")
    } else {
        match run.failures.first() {
            None if skipped == 0 => format!("{verb} {ok} item(s)"),
            None => format!("{verb} {ok} item(s), skipped {skipped}"),
            Some(first) => {
                let more = run.failures.len() - 1;
                let and_more = if more > 0 { format!(" (and {more} more)") } else { String::new() };
                format!("{verb} {ok} of {total} — failed on {}: {}{and_more}", first.path.display(), first.error)
            }
        }
    };
    if run.skipped_links > 0 {
        text += &format!(" · {} folder link(s) left out", run.skipped_links);
    }

    let undo = if clean_pairs.is_empty() {
        None
    } else if req.cut {
        Some(UndoOp::Moved(clean_pairs))
    } else {
        Some(UndoOp::Created(clean_pairs.into_iter().map(|(_, dst)| dst).collect()))
    };
    let retry = (!failed_sources.is_empty()).then(|| PasteRequest { sources: failed_sources, ..req.clone() });
    Outcome { text, failures: run.failures, retry, undo }
}

// ---- the queue ------------------------------------------------------------

/// What a queued job is to do.
pub enum Work {
    Paste(PasteRequest),
    /// Pack these into one new .zip file in the folder.
    Zip(Vec<PathBuf>, PathBuf),
    /// Unpack each of these .zip files into a folder of its own in the folder.
    Unzip(Vec<PathBuf>, PathBuf),
}

pub struct Queued {
    pub id: u64,
    pub work: Work,
    pub progress: Arc<Progress>,
}

pub type Queue = Sender<Queued>;

/// Start the one thread that works through the queue, a job at a time.
pub fn start_queue(tx: Sender<Msg>, ctx: egui::Context) -> Queue {
    let (queue, jobs) = mpsc::channel::<Queued>();
    thread::spawn(move || {
        for job in jobs {
            job.progress.started.store(true, Relaxed);
            ctx.request_repaint();
            let outcome = if job.progress.wait_if_paused() {
                Outcome::message("Cancelled")
            } else {
                match &job.work {
                    Work::Paste(req) => {
                        let outcome = run_paste(req, &job.progress);
                        release_clipboard(req);
                        outcome
                    }
                    Work::Zip(sources, dest_dir) => crate::archive::zip(sources, dest_dir, &job.progress),
                    Work::Unzip(archives, dest_dir) => crate::archive::unzip(archives, dest_dir, &job.progress),
                }
            };
            if tx.send(Msg::JobDone(job.id, outcome)).is_err() {
                return; // The app has closed.
            }
            ctx.request_repaint();
        }
    });
    queue
}

/// After a move of files cut to the clipboard: what has gone is no longer
/// where the clipboard says, so it comes off, and only what is still to be
/// moved (skipped, failed, or left by a cancel) stays on as a cut. The
/// clipboard is left alone if something else has been put on it meanwhile.
fn release_clipboard(req: &PasteRequest) {
    if !req.cut || !req.from_clipboard {
        return;
    }
    let left: Vec<PathBuf> = req.sources.iter().filter(|src| fs::symlink_metadata(src).is_ok()).cloned().collect();
    if left.len() == req.sources.len()
        || !crate::win::clipboard_get_files().is_some_and(|(files, cut)| cut && files == req.sources)
    {
        return;
    }
    if left.is_empty() {
        crate::win::clipboard_clear();
    } else {
        crate::win::clipboard_set_files(&left, true);
    }
}

/// Get a paste ready on a thread of its own, then put it in the queue. With
/// `OnConflict::Ask` and a name clash, nothing is queued: the request comes
/// back as `Msg::Conflict` so the UI can ask and send it again with answers.
pub fn spawn_paste(
    job_id: u64,
    req: PasteRequest,
    progress: Arc<Progress>,
    queue: &Queue,
    tx: Sender<Msg>,
    ctx: egui::Context,
) {
    let queue = queue.clone();
    thread::spawn(move || {
        if req.on_conflict == OnConflict::Ask {
            let clashes = find_clashes(&req);
            if !clashes.is_empty() {
                let _ = tx.send(Msg::Conflict(job_id, req, clashes));
                ctx.request_repaint();
                return;
            }
        }
        let _ = queue.send(Queued { id: job_id, work: Work::Paste(req), progress });
    });
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
