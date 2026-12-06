// Copying and moving files: with live progress, a cancel switch, and a
// choice about what to do when a name already exists at the destination.
// Like everything slow, it runs on a worker thread.

use std::{
    ffi::c_void,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::Sender,
    },
    thread,
};

use eframe::egui;

use crate::fsops::{Msg, unique_dest};

/// Shared between the worker (which updates it) and the UI (which draws it
/// and may set `cancel`).
#[derive(Default)]
pub struct Progress {
    /// Bytes to copy in total; 0 while unknown (still counting, or a move
    /// that is just a rename).
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    /// Top-level items finished so far.
    pub done_items: AtomicU64,
    pub cancel: AtomicBool,
    /// Name of the file being copied right now.
    pub current: Mutex<String>,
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
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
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

/// Copy one file, reporting bytes as they are written and stopping part-way
/// if `progress.cancel` is set. Windows does the copying itself here, so
/// timestamps and attributes are preserved and a cancelled copy leaves no
/// half-written file behind.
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
        // 1 = PROGRESS_CANCEL, 0 = PROGRESS_CONTINUE
        u32::from(state.progress.cancel.load(Relaxed))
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

fn copy_tree(src: &Path, dst: &Path, progress: &Progress) -> io::Result<()> {
    if progress.cancel.load(Relaxed) {
        return Err(cancelled());
    }
    let md = fs::symlink_metadata(src)?;
    if md.is_dir() {
        fs::create_dir_all(dst)?;
        for item in fs::read_dir(src)? {
            let item = item?;
            copy_tree(&item.path(), &dst.join(item.file_name()), progress)?;
        }
        Ok(())
    } else if md.file_type().is_symlink() && src.is_dir() {
        // A link to a folder: skipped rather than followed, since it may
        // point back up the tree and never end.
        Ok(())
    } else {
        if let Ok(mut current) = progress.current.lock() {
            *current = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        }
        copy_file(src, dst, progress)
    }
}

/// Copy or move one top-level item into `dest_dir`.
/// Returns Ok(false) if it was skipped because of a name clash.
pub(crate) fn paste_item(
    src: &Path,
    dest_dir: &Path,
    cut: bool,
    on_conflict: OnConflict,
    progress: &Progress,
) -> io::Result<bool> {
    let name = src.file_name().ok_or_else(|| io::Error::other("can't copy a drive root"))?;
    if dest_dir.starts_with(src) {
        return Err(io::Error::other("can't put a folder inside itself"));
    }
    let same_folder = src.parent() == Some(dest_dir);
    if cut && same_folder {
        return Ok(true); // Moving something to where it already is.
    }

    let plain = dest_dir.join(name);
    let dst = if same_folder {
        unique_dest(dest_dir, name) // Copy next to itself: always a new name.
    } else if plain.exists() {
        match on_conflict {
            OnConflict::Skip => return Ok(false),
            OnConflict::Replace => plain,
            OnConflict::KeepBoth | OnConflict::Ask => unique_dest(dest_dir, name),
        }
    } else {
        plain
    };

    if !cut {
        copy_tree(src, &dst, progress)?;
        return Ok(true);
    }

    // Moving. Replacing a file: clear it out of the way first.
    if dst.is_file() {
        fs::remove_file(&dst)?;
    }
    // A rename is instant on the same drive. It fails across drives (and
    // when merging into an existing folder), so then copy and delete.
    if !dst.exists() && fs::rename(src, &dst).is_ok() {
        return Ok(true);
    }
    progress.total_bytes.fetch_add(tree_size(src, progress), Relaxed);
    copy_tree(src, &dst, progress)?;
    if fs::symlink_metadata(src)?.is_dir() { fs::remove_dir_all(src)? } else { fs::remove_file(src)? }
    Ok(true)
}

/// Names in the request that already exist at the destination.
pub(crate) fn find_clashes(req: &PasteRequest) -> Vec<String> {
    req.sources
        .iter()
        .filter(|src| src.parent() != Some(req.dest_dir.as_path()))
        .filter_map(|src| src.file_name())
        .filter(|name| req.dest_dir.join(name).exists())
        .map(|name| name.to_string_lossy().into_owned())
        .collect()
}

/// Do the whole request on the calling thread; returns the status-bar text.
pub(crate) fn run_paste(req: &PasteRequest, progress: &Progress) -> String {
    let verb = if req.cut { "Moved" } else { "Copied" };
    if !req.cut {
        let total: u64 = req.sources.iter().map(|src| tree_size(src, progress)).sum();
        progress.total_bytes.store(total, Relaxed);
    }

    let (mut ok, mut skipped) = (0, 0);
    let mut first_err = None;
    for src in &req.sources {
        if progress.cancel.load(Relaxed) {
            break;
        }
        match paste_item(src, &req.dest_dir, req.cut, req.on_conflict, progress) {
            Ok(true) => ok += 1,
            Ok(false) => skipped += 1,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => break,
            Err(e) => {
                first_err.get_or_insert_with(|| format!("{}: {e}", src.display()));
            }
        }
        progress.done_items.fetch_add(1, Relaxed);
    }

    let total = req.sources.len();
    if progress.cancel.load(Relaxed) {
        return format!("Cancelled — {verb} {ok} of {total}");
    }
    match first_err {
        None if skipped == 0 => format!("{verb} {ok} item(s)"),
        None => format!("{verb} {ok} item(s), skipped {skipped}"),
        Some(e) => format!("{verb} {ok} of {total} — failed on {e}"),
    }
}

/// Run a paste on a worker thread. With `OnConflict::Ask` and a name clash,
/// nothing is copied: the request comes back as `Msg::Conflict` so the UI can
/// ask and start it again with the answer.
pub fn spawn_paste(job_id: u64, req: PasteRequest, progress: Arc<Progress>, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        if req.on_conflict == OnConflict::Ask {
            let clashes = find_clashes(&req);
            if !clashes.is_empty() {
                let _ = tx.send(Msg::Conflict(job_id, req, clashes));
                ctx.request_repaint();
                return;
            }
        }
        let text = run_paste(&req, &progress);
        let _ = tx.send(Msg::OpDone(Some(job_id), text));
        ctx.request_repaint();
    });
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
