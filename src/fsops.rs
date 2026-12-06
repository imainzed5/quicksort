// Everything that touches the disk and might be slow lives here, and all of
// it runs on worker threads. Results come back to the UI as `Msg` values.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::Sender,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use eframe::egui;

use crate::transfer::PasteRequest;

pub struct Entry {
    pub name: String,
    pub name_lower: String,
    pub path: PathBuf,
    pub ext: String,
    pub is_dir: bool,
    pub hidden: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// For search results: the folder it was found in, relative to where
    /// the search started. Empty in a normal listing.
    pub found_in: String,
}

pub enum Msg {
    /// Part of a folder listing, tagged with the load it belongs to.
    Batch(u64, Vec<Entry>),
    /// The listing finished (with an error message if it failed).
    Done(u64, Option<String>),
    Drives(Vec<DriveInfo>),
    /// Item count for each sidebar place (None if it couldn't be read).
    PlaceCounts(Vec<Option<usize>>),
    RecentFiles(Vec<RecentFile>),
    /// Remembered recent folders that no longer exist.
    GoneDirs(Vec<PathBuf>),
    /// A copy/move/delete finished; the text goes in the status bar. The id
    /// is the progress job to remove, if it had one.
    OpDone(Option<u64>, String),
    /// A paste would clash with these existing names; nothing was touched.
    /// The UI asks what to do and sends the request again with the answer.
    Conflict(u64, PasteRequest, Vec<String>),
    /// What a typed path turned out to be, for the tab that asked.
    Resolved(u64, PathBuf, PathKind),
    /// An icon or thumbnail is ready (or could not be made).
    Image(String, Option<crate::shell::Pixels>),
    /// The folder with this listing id changed on disk.
    DirChanged(u64),
    /// Something outside the app may have changed the current folder.
    Refresh,
    /// Contents of the Recycle Bin (or why it could not be read).
    TrashList(Result<Vec<trash::TrashItem>, String>),
    /// Computers on the network, or (with a server name) its shared folders.
    Network(Option<String>, Vec<String>),
}

pub struct DriveInfo {
    pub path: PathBuf,
    pub total: u64,
    pub free: u64,
}

pub struct RecentFile {
    pub name: String,
    pub path: PathBuf,
    pub modified: SystemTime,
    pub size: u64,
}

#[cfg(windows)]
fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is NUL-terminated and the three out-pointers are valid.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0).then_some((total, avail))
}

#[cfg(not(windows))]
fn disk_space(_path: &Path) -> Option<(u64, u64)> {
    None
}

fn collect_recent(dir: &Path, depth: u32, budget: &mut usize, out: &mut Vec<RecentFile>) {
    let Ok(reader) = fs::read_dir(dir) else { return };
    for item in reader.flatten() {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let Ok(md) = item.metadata() else { continue };
        let name = item.file_name().to_string_lossy().into_owned();
        if is_hidden(&md, &name) || name.starts_with('.') {
            continue;
        }
        if md.is_dir() {
            if depth > 0 && name != "node_modules" && name != "target" {
                collect_recent(&item.path(), depth - 1, budget, out);
            }
        } else if let Ok(modified) = md.modified() {
            if !name.to_lowercase().ends_with(".lnk") {
                out.push(RecentFile { name, path: item.path(), modified, size: md.len() });
            }
        }
    }
}

/// Gather what the Home page shows: how many items each place holds, and the
/// most recently changed files in `recent_roots` (looking two folders deep,
/// with a cap on how much it will look at so it always finishes quickly).
pub fn spawn_home_scan(
    places: Vec<PathBuf>,
    recent_roots: Vec<PathBuf>,
    recent_dirs: Vec<PathBuf>,
    tx: Sender<Msg>,
    ctx: egui::Context,
) {
    thread::spawn(move || {
        // Remembered folders that have since been deleted or unplugged.
        let gone: Vec<PathBuf> = recent_dirs.into_iter().filter(|d| !d.is_dir()).collect();
        if !gone.is_empty() {
            let _ = tx.send(Msg::GoneDirs(gone));
        }

        let counts = places.iter().map(|p| fs::read_dir(p).ok().map(|r| r.count())).collect();
        let _ = tx.send(Msg::PlaceCounts(counts));
        ctx.request_repaint();

        let mut recent = Vec::new();
        let mut budget = 30_000;
        for root in &recent_roots {
            collect_recent(root, 2, &mut budget, &mut recent);
        }
        recent.sort_unstable_by(|a, b| b.modified.cmp(&a.modified));
        recent.truncate(14);
        let _ = tx.send(Msg::RecentFiles(recent));
        ctx.request_repaint();
    });
}

fn recent_dirs_file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("QuickFiles").join("recent.txt"))
}

/// Folders visited in earlier sessions, most recent first.
pub fn load_recent_dirs() -> Vec<PathBuf> {
    recent_dirs_file()
        .and_then(|f| fs::read_to_string(f).ok())
        .map(|text| text.lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect())
        .unwrap_or_default()
}

pub fn save_recent_dirs(dirs: Vec<PathBuf>) {
    thread::spawn(move || {
        let Some(file) = recent_dirs_file() else { return };
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let text: String = dirs.iter().map(|d| format!("{}\n", d.display())).collect();
        let _ = fs::write(file, text);
    });
}

#[cfg(windows)]
fn is_hidden(md: &fs::Metadata, _name: &str) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    md.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(not(windows))]
fn is_hidden(_md: &fs::Metadata, name: &str) -> bool {
    name.starts_with('.')
}

fn make_entry(item: &fs::DirEntry, found_in: String) -> Entry {
    // On Windows this metadata comes with the directory listing itself, so
    // it costs no extra disk access per file.
    let md = item.metadata().ok();
    let name = item.file_name().to_string_lossy().into_owned();
    let path = item.path();
    let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
    let ext = if is_dir {
        String::new()
    } else {
        path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
    };
    Entry {
        name_lower: name.to_lowercase(),
        hidden: md.as_ref().is_some_and(|m| is_hidden(m, &name)),
        size: md.as_ref().map_or(0, |m| m.len()),
        modified: md.as_ref().and_then(|m| m.modified().ok()),
        name,
        path,
        ext,
        is_dir,
        found_in,
    }
}

/// Search `root` and everything under it for names containing `query`
/// (already lower-case). Results stream back exactly like a folder listing,
/// and the search stops as soon as the tab moves on to something else.
pub fn spawn_search(
    root: PathBuf,
    query: String,
    generation: u64,
    live: Arc<AtomicU64>,
    tx: Sender<Msg>,
    ctx: egui::Context,
) {
    thread::spawn(move || {
        let mut batch = Vec::new();
        let mut last_flush = Instant::now();
        let mut pending = vec![root.clone()];
        while let Some(dir) = pending.pop() {
            let Ok(reader) = fs::read_dir(&dir) else { continue };
            let found_in = dir.strip_prefix(&root).map(|p| p.display().to_string()).unwrap_or_default();
            for item in reader.flatten() {
                if live.load(Ordering::Relaxed) != generation {
                    return;
                }
                // `file_type` doesn't follow links, so a junction that points
                // back up the tree can't send the search round in circles.
                if item.file_type().is_ok_and(|t| t.is_dir()) {
                    pending.push(item.path());
                }
                if item.file_name().to_string_lossy().to_lowercase().contains(&query) {
                    let shown = if found_in.is_empty() { ".".to_owned() } else { found_in.clone() };
                    batch.push(make_entry(&item, shown));
                }
            }
            if !batch.is_empty() && last_flush.elapsed() > Duration::from_millis(80) {
                let _ = tx.send(Msg::Batch(generation, std::mem::take(&mut batch)));
                ctx.request_repaint();
                last_flush = Instant::now();
            }
        }
        if !batch.is_empty() {
            let _ = tx.send(Msg::Batch(generation, batch));
        }
        let _ = tx.send(Msg::Done(generation, None));
        ctx.request_repaint();
    });
}

pub enum PathKind {
    Folder,
    File,
    Missing,
}

/// Find out what a typed path is. A dead network path can take many seconds
/// to answer, so the window never waits for this directly.
pub fn spawn_resolve(path: PathBuf, tab_id: u64, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let kind = match fs::metadata(&path) {
            Ok(md) if md.is_dir() => PathKind::Folder,
            Ok(_) => PathKind::File,
            Err(_) => PathKind::Missing,
        };
        let _ = tx.send(Msg::Resolved(tab_id, path, kind));
        ctx.request_repaint();
    });
}

/// List `path` on a worker thread, streaming entries back in batches so a
/// huge folder starts showing rows immediately. If the user navigates away
/// (`live` moves past `generation`) the thread stops early.
pub fn spawn_load(path: PathBuf, generation: u64, live: Arc<AtomicU64>, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let finish = |err: Option<String>| {
            let _ = tx.send(Msg::Done(generation, err));
            ctx.request_repaint();
        };
        let reader = match fs::read_dir(&path) {
            Ok(r) => r,
            Err(e) => return finish(Some(e.to_string())),
        };

        let mut batch = Vec::with_capacity(512);
        let mut last_flush = Instant::now();
        for item in reader.flatten() {
            if live.load(Ordering::Relaxed) != generation {
                return;
            }
            batch.push(make_entry(&item, String::new()));

            if batch.len() >= 4000 || last_flush.elapsed() > Duration::from_millis(60) {
                let _ = tx.send(Msg::Batch(generation, std::mem::take(&mut batch)));
                ctx.request_repaint();
                last_flush = Instant::now();
            }
        }
        if !batch.is_empty() {
            let _ = tx.send(Msg::Batch(generation, batch));
        }
        finish(None);
    });
}

/// Probing drive letters can hang for seconds on a dead network drive, so it
/// never happens on the UI thread.
pub fn spawn_drive_scan(tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let drives: Vec<DriveInfo> = (b'A'..=b'Z')
            .map(|letter| PathBuf::from(format!("{}:\\", letter as char)))
            .filter(|p| p.exists())
            .map(|path| {
                let (total, free) = disk_space(&path).unwrap_or((0, 0));
                DriveInfo { path, total, free }
            })
            .collect();
        let _ = tx.send(Msg::Drives(drives));
        ctx.request_repaint();
    });
}

/// A path inside `dir` for `name` that doesn't exist yet:
/// "report.txt" -> "report (2).txt" -> "report (3).txt" ...
pub fn unique_dest(dir: &Path, name: &OsStr) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let as_path = Path::new(name);
    let stem = as_path.file_stem().unwrap_or(name).to_string_lossy().into_owned();
    let ext = as_path.extension().map(|e| e.to_string_lossy().into_owned());
    for n in 2.. {
        let candidate = match &ext {
            Some(ext) => dir.join(format!("{stem} ({n}).{ext}")),
            None => dir.join(format!("{stem} ({n})")),
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

pub fn spawn_trash(paths: Vec<PathBuf>, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let text = match trash::delete_all(&paths) {
            Ok(()) => format!("Moved {} item(s) to the Recycle Bin", paths.len()),
            Err(e) => format!("Delete failed: {e}"),
        };
        let _ = tx.send(Msg::OpDone(None, text));
        ctx.request_repaint();
    });
}

/// What the folder watcher should keep an eye on: a folder and the id of the
/// listing currently showing it. `None` while there is nothing to watch.
pub type Watched = Arc<std::sync::Mutex<Option<(PathBuf, u64)>>>;

/// Notice when the folder on screen changes on disk (something was added,
/// removed or renamed by any program) so the list can refresh by itself.
/// It checks the folder's own "modified" stamp about once a second, which
/// costs one tiny query and nothing at all on the UI thread.
pub fn spawn_watcher(watched: Watched, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let mut last: Option<(u64, Option<SystemTime>)> = None;
        loop {
            thread::sleep(Duration::from_millis(1200));
            let Some((path, generation)) = watched.lock().ok().and_then(|w| w.clone()) else {
                last = None;
                continue;
            };
            let stamp = fs::metadata(&path).and_then(|m| m.modified()).ok();
            match last {
                Some((seen, old)) if seen == generation => {
                    if old != stamp {
                        if tx.send(Msg::DirChanged(generation)).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                }
                _ => {}
            }
            last = Some((generation, stamp));
        }
    });
}

pub fn spawn_trash_list(tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let listing = trash::os_limited::list().map_err(|e| e.to_string()).map(|mut items| {
            items.sort_by(|a, b| b.time_deleted.cmp(&a.time_deleted)); // newest first
            items
        });
        let _ = tx.send(Msg::TrashList(listing));
        ctx.request_repaint();
    });
}

/// Put Recycle Bin items back where they came from, or (`purge`) delete them
/// for good; then send the bin's new contents.
pub fn spawn_trash_action(items: Vec<trash::TrashItem>, purge: bool, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let count = items.len();
        let result = if purge { trash::os_limited::purge_all(items) } else { trash::os_limited::restore_all(items) };
        let text = match (result, purge) {
            (Ok(()), true) => format!("Permanently deleted {count} item(s)"),
            (Ok(()), false) => format!("Restored {count} item(s)"),
            (Err(e), true) => format!("Could not delete: {e}"),
            (Err(e), false) => format!("Could not restore: {e}"),
        };
        let _ = tx.send(Msg::OpDone(None, text));
        let _ = tx.send(Msg::TrashList(trash::os_limited::list().map_err(|e| e.to_string())));
        ctx.request_repaint();
    });
}

/// Look for computers on the network (`server` = None) or for the folders one
/// computer shares. Windows can take a long time over this.
pub fn spawn_network_scan(server: Option<String>, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let found = match &server {
            None => crate::win::network_servers(),
            Some(name) => crate::win::network_shares(name),
        };
        let _ = tx.send(Msg::Network(server, found));
        ctx.request_repaint();
    });
}

#[cfg(test)]
#[path = "fsops_tests.rs"]mod tests;
