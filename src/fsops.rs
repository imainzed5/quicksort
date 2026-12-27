// Everything that touches the disk and might be slow lives here, and all of
// it runs on worker threads. Results come back to the UI as `Msg` values.

use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::Sender,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use eframe::egui;

use crate::{
    settings,
    transfer::{Outcome, PasteRequest, is_being_written},
    util,
};

pub struct Entry {
    pub name: String,
    pub name_lower: String,
    pub path: PathBuf,
    pub ext: String,
    /// A folder, or a link to one: it opens like any other.
    pub is_dir: bool,
    /// A link to a folder that is really somewhere else.
    pub is_link: bool,
    pub hidden: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// For search results: the folder it was found in, relative to where
    /// the search started. Empty in a normal listing.
    pub found_in: String,
    /// The texts of the date, type and size columns. They are written once,
    /// here on the worker, instead of for every visible row on every frame.
    pub modified_text: String,
    pub type_text: String,
    pub size_text: String,
    /// Which cached icon and thumbnail this entry uses (see `icons`).
    pub icon_key: String,
    pub thumb_key: String,
    /// How deep inside an opened-up folder this entry is (0 = in the folder
    /// being shown; see `spawn_children`).
    pub depth: u8,
}

/// One thing in the Recycle Bin, with what the bin page shows about it.
pub struct BinItem {
    pub item: trash::TrashItem,
    pub is_dir: bool,
    /// Bytes for a file; for a folder, how many items are directly inside.
    pub size: Option<u64>,
    /// When it was deleted, as the list shows it.
    pub deleted_text: String,
    pub icon_key: String,
}

pub enum Msg {
    /// Part of a folder listing, tagged with the load it belongs to.
    Batch(u64, Vec<Entry>),
    /// The listing finished (with an error message if it failed).
    Done(u64, Option<String>),
    /// Something the user should know about a listing: results were cut
    /// short, or some folders could not be read.
    Note(u64, String),
    Drives(Vec<DriveInfo>),
    /// Item count for each sidebar place (None if it couldn't be read).
    PlaceCounts(Vec<Option<usize>>),
    /// Usual places (Desktop, Music, ...) that don't exist on this computer.
    PlacesMissing(Vec<PathBuf>),
    RecentFiles(Vec<RecentFile>),
    /// Remembered recent folders that no longer exist.
    GoneDirs(Vec<PathBuf>),
    /// A delete, batch rename or undo finished; the text goes in the status
    /// bar and the folders on screen are listed again.
    OpDone(String),
    /// A queued copy, move, zip or unzip finished.
    JobDone(u64, Outcome),
    /// A paste would clash with these existing names; nothing was touched.
    /// The UI asks what to do and sends the request again with the answer.
    Conflict(u64, PasteRequest, Vec<String>),
    /// These were to go to the Recycle Bin, but the second list is where
    /// there is none; nothing was touched. The UI asks before those are
    /// deleted for good.
    NoRecycleBin(Vec<PathBuf>, Vec<PathBuf>),
    /// What a typed path turned out to be, for the tab that asked.
    Resolved(u64, PathBuf, PathKind),
    /// Another copy of the app was started with this path and handed it over
    /// (see `handoff`): show it in a tab.
    Show(PathBuf, PathKind),
    /// An icon or thumbnail is ready (or could not be made).
    Image(String, Option<crate::shell::Pixels>),
    /// The folder with this listing id changed on disk.
    DirChanged(u64),
    /// Something outside the app may have changed the current folder.
    Refresh,
    /// Contents of the Recycle Bin (or why it could not be read).
    TrashList(Result<Vec<BinItem>, String>),
    /// Computers on the network, or (with a server name) its shared folders.
    Network(Option<String>, Vec<String>),
    /// Text for the status bar; nothing changed on disk.
    Status(String),
    /// Whether folders anywhere in Windows open in this app, and what to say
    /// about it after a change (see `filemanager`).
    FileManager(crate::filemanager::State, Option<String>),
    /// News from the update check (see `update`).
    Update(crate::update::Event),
    /// Something finished that Ctrl+Z can take back.
    Undoable(UndoOp),
    /// A rename asked for by this tab worked (where it is now) or did not.
    Renamed(u64, Result<PathBuf, String>),
    /// A new folder or file was made for this tab; its name, so the tab can
    /// start renaming it straight away.
    Created(u64, Result<String, String>),
    /// Files read from the clipboard for this tab to paste, and whether they
    /// were cut rather than copied.
    Clipboard(u64, Vec<PathBuf>, bool),
    /// Folders matching what is being typed in the address bar, with the
    /// number of the request they answer.
    Suggest(u64, Vec<PathBuf>),
    /// The start of a file for the preview pane (None = it is not text).
    PreviewText(PathBuf, Option<String>),
    /// Total size and file count of a folder, for the preview pane.
    TreeInfo(PathBuf, u64, u64),
    /// Size of the folder at this row of this listing.
    FolderSize(u64, usize, u64),
    /// What is inside a folder opened up in the list, for this listing.
    Children(u64, PathBuf, Vec<Entry>),
}

pub struct DriveInfo {
    pub path: PathBuf,
    pub total: u64,
    pub free: u64,
    /// The drive's own name ("Data"); empty if it has none.
    pub label: String,
    pub kind: crate::win::DriveKind,
}

impl DriveInfo {
    /// "C:" for the drive at "C:\".
    pub fn letter(&self) -> String {
        self.path.display().to_string().trim_end_matches('\\').to_owned()
    }

    /// What the sidebar and Home page call it: "Data (D:)", or a plain
    /// description when the drive has no name.
    pub fn display_name(&self) -> String {
        let name = if self.label.is_empty() { self.kind_text() } else { &self.label };
        format!("{name} ({})", self.letter())
    }

    pub fn kind_text(&self) -> &'static str {
        use crate::win::DriveKind;
        match self.kind {
            DriveKind::Fixed => "Local disk",
            DriveKind::Removable => "USB drive",
            DriveKind::Network => "Network drive",
            DriveKind::Optical => "CD/DVD drive",
            DriveKind::Other => "Drive",
        }
    }

    /// Share of the drive in use, 0 to 1 (0 if the size is unknown).
    pub fn used(&self) -> f32 {
        if self.total == 0 { 0.0 } else { self.total.saturating_sub(self.free) as f32 / self.total as f32 }
    }
}

pub struct RecentFile {
    pub name: String,
    pub path: PathBuf,
    pub modified: SystemTime,
    pub size: u64,
}

/// Something Ctrl+Z can take back.
pub enum UndoOp {
    /// Renamed or moved: (where each thing was, where it is now).
    Moved(Vec<(PathBuf, PathBuf)>),
    /// Created (copies, a new folder, an archive): undo sends them to the
    /// Recycle Bin, so even this can be taken back.
    Created(Vec<PathBuf>),
    /// Sent to the Recycle Bin from these paths.
    Trashed(Vec<PathBuf>),
}

impl UndoOp {
    /// What undoing this would do, for the menu and the status bar.
    pub fn label(&self) -> String {
        match self {
            Self::Moved(pairs) => format!("Move {} item(s) back", pairs.len()),
            Self::Created(paths) => format!("Remove {} new item(s)", paths.len()),
            Self::Trashed(paths) => format!("Restore {} item(s) from the Recycle Bin", paths.len()),
        }
    }
}

/// Whether something already has this path. Unlike `Path::exists`, a path
/// that can't be checked (no permission, share offline) counts as taken, so
/// it is never mistaken for free and written over.
pub fn taken(path: &Path) -> bool {
    !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// Delete a file even if it is marked read-only.
pub fn remove_file_force(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let mut permissions = fs::symlink_metadata(path)?.permissions();
            if !permissions.readonly() {
                return Err(e);
            }
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            fs::set_permissions(path, permissions)?;
            fs::remove_file(path)
        }
        other => other,
    }
}

/// Total bytes and number of files under `root`, not following links.
/// `None` if `keep_going` said to stop.
pub fn tree_totals(root: &Path, keep_going: &dyn Fn() -> bool) -> Option<(u64, u64)> {
    let (mut bytes, mut files) = (0u64, 0u64);
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(reader) = fs::read_dir(&dir) else { continue };
        for item in reader.flatten() {
            if !keep_going() {
                return None;
            }
            let Ok(md) = item.metadata() else { continue };
            if md.is_dir() {
                pending.push(item.path());
            } else if !md.file_type().is_symlink() {
                bytes += md.len();
                files += 1;
            }
        }
    }
    Some((bytes, files))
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
        } else if let Ok(modified) = md.modified()
            && !name.to_lowercase().ends_with(".lnk")
        {
            out.push(RecentFile { name, path: item.path(), modified, size: md.len() });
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
        recent.sort_unstable_by_key(|r| std::cmp::Reverse(r.modified));
        recent.truncate(14);
        let _ = tx.send(Msg::RecentFiles(recent));
        ctx.request_repaint();
    });
}

/// Find out which of the usual places don't exist here. The sidebar shows
/// them all at once and drops the missing ones when this reports back, so the
/// window never waits on a profile folder that lives on a slow share.
pub fn spawn_places_check(places: Vec<PathBuf>, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let missing: Vec<PathBuf> = places.into_iter().filter(|p| !p.is_dir()).collect();
        if !missing.is_empty() {
            let _ = tx.send(Msg::PlacesMissing(missing));
            ctx.request_repaint();
        }
    });
}

/// Folders visited in earlier sessions, most recent first.
pub fn load_recent_dirs() -> Vec<PathBuf> {
    settings::file("recent.txt")
        .and_then(|f| fs::read_to_string(f).ok())
        .map(|text| text.lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect())
        .unwrap_or_default()
}

pub fn save_recent_dirs(dirs: &[PathBuf]) {
    static SAVES: AtomicU64 = AtomicU64::new(0);
    let Some(file) = settings::file("recent.txt") else { return };
    let text: String = dirs.iter().map(|d| format!("{}\n", d.display())).collect();
    settings::write_in_background(file, text, &SAVES);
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

/// Whether something listed is a link to a folder (a junction or a symbolic
/// link). Windows says so in the listing itself; where it leads isn't looked
/// at, as that could be a server that is off.
fn is_folder_link(kind: fs::FileType) -> bool {
    use std::os::windows::fs::FileTypeExt;
    kind.is_symlink_dir()
}

fn make_entry(item: &fs::DirEntry, name: String, name_lower: String, found_in: String) -> Entry {
    // On Windows this metadata comes with the directory listing itself, so
    // it costs no extra disk access per file.
    let md = item.metadata().ok();
    let path = item.path();
    let is_link = md.as_ref().is_some_and(|m| is_folder_link(m.file_type()));
    let is_dir = is_link || md.as_ref().is_some_and(|m| m.is_dir());
    let ext = if is_dir {
        String::new()
    } else {
        path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
    };
    let size = md.as_ref().map_or(0, |m| m.len());
    let modified = md.as_ref().and_then(|m| m.modified().ok());
    let stamp = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    Entry {
        hidden: md.as_ref().is_some_and(|m| is_hidden(m, &name)),
        modified_text: util::friendly_time(modified),
        type_text: if is_link { "Folder link".to_owned() } else { util::type_label(is_dir, &ext) },
        size_text: if is_dir { String::new() } else { util::human_size(size) },
        icon_key: crate::icons::icon_key(is_dir, &ext, &path),
        thumb_key: crate::icons::thumb_key(&path, stamp),
        name_lower,
        size,
        modified,
        name,
        path,
        ext,
        is_dir,
        is_link,
        found_in,
        depth: 0,
    }
}

/// A search stops collecting at this many matches: more than anyone will
/// scroll through, and each one costs memory.
pub const SEARCH_CAP: usize = 10_000;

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
        let (mut found, mut unreadable) = (0usize, 0usize);
        'walk: while let Some(dir) = pending.pop() {
            let Ok(reader) = fs::read_dir(&dir) else {
                unreadable += 1;
                continue;
            };
            let found_in = dir.strip_prefix(&root).map(|p| p.display().to_string()).unwrap_or_default();
            let shown = if found_in.is_empty() { ".".to_owned() } else { found_in };
            for item in reader.flatten() {
                if live.load(Ordering::Relaxed) != generation {
                    return;
                }
                // `file_type` doesn't follow links, so a junction that points
                // back up the tree can't send the search round in circles.
                if item.file_type().is_ok_and(|t| t.is_dir()) {
                    pending.push(item.path());
                }
                let name = item.file_name().to_string_lossy().into_owned();
                let lower = name.to_lowercase();
                if lower.contains(&query) && !is_being_written(&name) {
                    batch.push(make_entry(&item, name, lower, shown.clone()));
                    found += 1;
                    if found >= SEARCH_CAP {
                        break 'walk;
                    }
                }
                // Inside the loop, so one enormous folder still shows its
                // matches as they are found.
                if !batch.is_empty() && last_flush.elapsed() > Duration::from_millis(80) {
                    let _ = tx.send(Msg::Batch(generation, std::mem::take(&mut batch)));
                    ctx.request_repaint();
                    last_flush = Instant::now();
                }
            }
        }
        if !batch.is_empty() {
            let _ = tx.send(Msg::Batch(generation, batch));
        }
        let mut notes = Vec::new();
        if found >= SEARCH_CAP {
            notes.push(format!("showing the first {SEARCH_CAP} matches"));
        }
        if unreadable > 0 {
            notes.push(format!("{unreadable} folder(s) could not be read"));
        }
        if !notes.is_empty() {
            let _ = tx.send(Msg::Note(generation, notes.join(" · ")));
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

fn path_kind(path: &Path) -> PathKind {
    match fs::metadata(path) {
        Ok(md) if md.is_dir() => PathKind::Folder,
        Ok(_) => PathKind::File,
        Err(_) => PathKind::Missing,
    }
}

/// Find out what a typed path is. A dead network path can take many seconds
/// to answer, so the window never waits for this directly.
pub fn spawn_resolve(path: PathBuf, tab_id: u64, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let kind = path_kind(&path);
        let _ = tx.send(Msg::Resolved(tab_id, path, kind));
        ctx.request_repaint();
    });
}

/// The same for a path handed over by another copy of the app.
pub fn spawn_show(path: PathBuf, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let kind = path_kind(&path);
        let _ = tx.send(Msg::Show(path, kind));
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
            let name = item.file_name().to_string_lossy().into_owned();
            if is_being_written(&name) {
                continue;
            }
            let lower = name.to_lowercase();
            batch.push(make_entry(&item, name, lower, String::new()));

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

/// List one folder opened up inside the list (its triangle clicked). The
/// entries are `depth` levels in and arrive in one go; the tab drops them if
/// it has moved on to another listing.
pub fn spawn_children(
    folder: PathBuf,
    depth: u8,
    generation: u64,
    live: Arc<AtomicU64>,
    tx: Sender<Msg>,
    ctx: egui::Context,
) {
    thread::spawn(move || {
        let mut found = Vec::new();
        if let Ok(reader) = fs::read_dir(&folder) {
            for item in reader.flatten() {
                if live.load(Ordering::Relaxed) != generation {
                    return;
                }
                let name = item.file_name().to_string_lossy().into_owned();
                if is_being_written(&name) {
                    continue;
                }
                let lower = name.to_lowercase();
                let mut entry = make_entry(&item, name, lower, String::new());
                entry.depth = depth;
                found.push(entry);
            }
        }
        let _ = tx.send(Msg::Children(generation, folder, found));
        ctx.request_repaint();
    });
}

/// Work out how big each folder of a listing is, one after the other, and
/// report each as it is known. Stops when the tab moves on.
pub fn spawn_folder_sizes(
    folders: Vec<(usize, PathBuf)>,
    generation: u64,
    live: Arc<AtomicU64>,
    tx: Sender<Msg>,
    ctx: egui::Context,
) {
    thread::spawn(move || {
        let keep_going = || live.load(Ordering::Relaxed) == generation;
        let mut last_paint = Instant::now();
        for (row, path) in folders {
            let Some((bytes, _)) = tree_totals(&path, &keep_going) else { return };
            if tx.send(Msg::FolderSize(generation, row, bytes)).is_err() {
                return;
            }
            if last_paint.elapsed() > Duration::from_millis(120) {
                ctx.request_repaint();
                last_paint = Instant::now();
            }
        }
        ctx.request_repaint();
    });
}

/// Size and file count of one folder for the preview pane. `wanted` holds
/// the number of the newest request; an older one gives up.
pub fn spawn_tree_info(path: PathBuf, request: u64, wanted: Arc<AtomicU64>, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let keep_going = || wanted.load(Ordering::Relaxed) == request;
        if let Some((bytes, files)) = tree_totals(&path, &keep_going) {
            let _ = tx.send(Msg::TreeInfo(path, bytes, files));
            ctx.request_repaint();
        }
    });
}

/// Read the start of a file for the preview pane, if it looks like text.
pub fn spawn_preview_text(path: PathBuf, tx: Sender<Msg>, ctx: egui::Context) {
    const LIMIT: u64 = 48 * 1024;
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let text = fs::File::open(&path)
            .and_then(|file| file.take(LIMIT).read_to_end(&mut bytes))
            .ok()
            // A zero byte is the classic sign of a file that is not text.
            .filter(|_| !bytes.contains(&0))
            .map(|_| {
                let mut text = String::from_utf8_lossy(&bytes).into_owned();
                if bytes.len() as u64 == LIMIT {
                    text.push_str("\n…");
                }
                text
            });
        let _ = tx.send(Msg::PreviewText(path, text));
        ctx.request_repaint();
    });
}

/// Folders that complete what is being typed in the address bar: for
/// "C:\Us" the folders in C:\ whose names start with "us".
pub fn spawn_suggest(typed: String, request: u64, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let path = PathBuf::from(&typed);
        let (dir, prefix) = if typed.ends_with(['\\', '/']) {
            (path, String::new())
        } else {
            let Some(parent) = path.parent() else { return };
            let prefix = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            (parent.to_path_buf(), prefix)
        };
        if !dir.is_absolute() {
            return;
        }
        let Ok(reader) = fs::read_dir(&dir) else { return };
        let mut found: Vec<PathBuf> = reader
            .flatten()
            .take(20_000)
            .filter(|item| item.file_type().is_ok_and(|t| t.is_dir() || is_folder_link(t)))
            .filter(|item| item.file_name().to_string_lossy().to_lowercase().starts_with(&prefix))
            .map(|item| item.path())
            .collect();
        found.sort_by(|a, b| {
            util::natural_cmp(&a.to_string_lossy().to_lowercase(), &b.to_string_lossy().to_lowercase())
        });
        found.truncate(10);
        let _ = tx.send(Msg::Suggest(request, found));
        ctx.request_repaint();
    });
}

/// Every drive Windows knows about, with its size. Asking for a drive's free
/// space can hang for seconds on a dead network drive, so it never happens
/// on the UI thread.
pub fn spawn_drive_scan(tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let drives: Vec<DriveInfo> = crate::win::logical_drives()
            .into_iter()
            .map(|path| {
                let (total, free) = crate::win::disk_space(&path).unwrap_or((0, 0));
                let (label, kind) = crate::win::volume_info(&path);
                DriveInfo { path, total, free, label, kind }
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
    if !taken(&first) {
        return first;
    }
    let as_path = Path::new(name);
    let stem = as_path.file_stem().unwrap_or(name).to_string_lossy().into_owned();
    let ext = as_path.extension().map(|e| e.to_string_lossy().into_owned());
    let numbered = |n: u32| match &ext {
        Some(ext) => dir.join(format!("{stem} ({n}).{ext}")),
        None => dir.join(format!("{stem} ({n})")),
    };
    // If nothing in the folder can be checked at all, give up counting; the
    // caller then gets a proper error when it tries to write.
    (2..10_000).map(numbered).find(|candidate| !taken(candidate)).unwrap_or_else(|| numbered(10_000))
}

/// Move `paths` to the Recycle Bin. Where there is none (a network share, a
/// USB stick) Windows would quietly delete for good instead, so unless
/// `forever_ok` nothing is touched and the request comes back as
/// `Msg::NoRecycleBin` for the UI to ask about first.
pub fn spawn_trash(paths: Vec<PathBuf>, forever_ok: bool, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        // Asked once per drive or share, not once per item.
        let mut drives: HashMap<PathBuf, bool> = HashMap::new();
        let (binned, unbinned): (Vec<PathBuf>, Vec<PathBuf>) = paths.iter().cloned().partition(|path| {
            let root = path.ancestors().last().unwrap_or(path).to_path_buf();
            *drives.entry(root).or_insert_with(|| crate::win::has_recycle_bin(path))
        });
        if !unbinned.is_empty() && !forever_ok {
            let _ = tx.send(Msg::NoRecycleBin(paths, unbinned));
            ctx.request_repaint();
            return;
        }
        // Never both kinds in one go: given a single item that has no
        // Recycle Bin, Windows deletes every item of the request for good.
        let mut said = Vec::new();
        if !binned.is_empty() {
            said.push(match trash::delete_all(&binned) {
                Ok(()) => {
                    let text = format!("Moved {} item(s) to the Recycle Bin", binned.len());
                    let _ = tx.send(Msg::Undoable(UndoOp::Trashed(binned)));
                    text
                }
                Err(e) => format!("Delete failed: {e}"),
            });
        }
        if !unbinned.is_empty() {
            said.push(delete_forever(&unbinned));
        }
        let _ = tx.send(Msg::OpDone(said.join(" · ")));
        ctx.request_repaint();
    });
}

/// Delete for good, skipping the Recycle Bin. Carries on past anything that
/// can't be deleted and says how many were left.
pub fn spawn_delete_forever(paths: Vec<PathBuf>, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let text = delete_forever(&paths);
        let _ = tx.send(Msg::OpDone(text));
        ctx.request_repaint();
    });
}

/// Delete `paths` for good, and say how that went.
fn delete_forever(paths: &[PathBuf]) -> String {
    let mut first_error = None;
    let mut failed = 0;
    for path in paths {
        let result = match fs::symlink_metadata(path) {
            Ok(md) if md.is_dir() => fs::remove_dir_all(path),
            // A link to a folder is removed as a link, leaving its target alone.
            Ok(md) if md.file_type().is_symlink() => fs::remove_dir(path).or_else(|_| remove_file_force(path)),
            Ok(_) => remove_file_force(path),
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            failed += 1;
            first_error.get_or_insert_with(|| format!("{}: {e}", path.display()));
        }
    }
    let done = paths.len() - failed;
    match first_error {
        None => format!("Permanently deleted {done} item(s)"),
        Some(e) => format!("Permanently deleted {done} of {} — could not delete {e}", paths.len()),
    }
}

/// Rename one file or folder, refusing to land on a name that is in use.
pub fn spawn_rename(from: PathBuf, to: PathBuf, tab_id: u64, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let result = match rename_checked(&from, &to) {
            Ok(()) => {
                let _ = tx.send(Msg::Undoable(UndoOp::Moved(vec![(from, to.clone())])));
                Ok(to)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(format!("\"{name}\" already exists")),
            Err(e) => Err(format!("Rename failed: {e}")),
        };
        let _ = tx.send(Msg::Renamed(tab_id, result));
        ctx.request_repaint();
    });
}

/// Rename `from` to `to` unless something else already has that name.
/// Changing only the capitals of a name is fine.
pub(crate) fn rename_checked(from: &Path, to: &Path) -> io::Result<()> {
    let same_item = from.parent() == to.parent()
        && from.file_name().zip(to.file_name()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
    if !same_item && taken(to) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "that name is already in use"));
    }
    fs::rename(from, to)
}

/// Rename many things in one go: (current path, new path) pairs.
pub fn spawn_batch_rename(pairs: Vec<(PathBuf, PathBuf)>, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let total = pairs.len();
        let mut done = Vec::new();
        let mut first_error = None;
        for (from, to) in pairs {
            match rename_checked(&from, &to) {
                Ok(()) => done.push((from, to)),
                Err(e) => {
                    first_error.get_or_insert_with(|| format!("{}: {e}", from.display()));
                }
            }
        }
        let text = match first_error {
            None => format!("Renamed {} item(s)", done.len()),
            Some(e) => format!("Renamed {} of {total} — could not rename {e}", done.len()),
        };
        if !done.is_empty() {
            let _ = tx.send(Msg::Undoable(UndoOp::Moved(done)));
        }
        let _ = tx.send(Msg::OpDone(text));
        ctx.request_repaint();
    });
}

/// Make "New folder" or "New file.txt" in `dir` under a name that is free.
pub fn spawn_create(dir: PathBuf, folder: bool, tab_id: u64, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let target = unique_dest(&dir, OsStr::new(if folder { "New folder" } else { "New file.txt" }));
        let made = if folder {
            fs::create_dir(&target)
        } else {
            // `create_new` never truncates something that appeared meanwhile.
            fs::File::options().write(true).create_new(true).open(&target).map(|_| ())
        };
        let result = match made {
            Ok(()) => {
                let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let _ = tx.send(Msg::Undoable(UndoOp::Created(vec![target])));
                Ok(name)
            }
            Err(e) => Err(format!("Could not create {}: {e}", if folder { "the folder" } else { "the file" })),
        };
        let _ = tx.send(Msg::Created(tab_id, result));
        ctx.request_repaint();
    });
}

/// Take back the last thing done (see `UndoOp`).
pub fn spawn_undo(op: UndoOp, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let text = match op {
            UndoOp::Moved(pairs) => {
                let total = pairs.len();
                let mut back = 0;
                let mut first_error = None;
                // Newest first, in case one move depended on an earlier one.
                for (original, now) in pairs.iter().rev() {
                    let result = if taken(original) && !original.eq(now) && !same_item_other_case(original, now) {
                        Err(io::Error::other("something else has that name now"))
                    } else {
                        crate::transfer::move_path(now, original)
                    };
                    match result {
                        Ok(()) => back += 1,
                        Err(e) => {
                            first_error.get_or_insert_with(|| format!("{}: {e}", now.display()));
                        }
                    }
                }
                match first_error {
                    None => format!("Undo: moved {back} item(s) back"),
                    Some(e) => format!("Undo: moved {back} of {total} back — {e}"),
                }
            }
            UndoOp::Created(paths) => {
                let existing: Vec<&PathBuf> = paths.iter().filter(|p| taken(p)).collect();
                match trash::delete_all(&existing) {
                    Ok(()) => format!("Undo: sent {} new item(s) to the Recycle Bin", existing.len()),
                    Err(e) => format!("Undo failed: {e}"),
                }
            }
            UndoOp::Trashed(paths) => match restore_from_bin(&paths) {
                Ok(count) => format!("Undo: restored {count} item(s) from the Recycle Bin"),
                Err(e) => format!("Undo failed: {e}"),
            },
        };
        let _ = tx.send(Msg::OpDone(text));
        ctx.request_repaint();
    });
}

fn same_item_other_case(a: &Path, b: &Path) -> bool {
    a.parent() == b.parent() && a.file_name().zip(b.file_name()).is_some_and(|(x, y)| x.eq_ignore_ascii_case(y))
}

/// Put back the most recently deleted item for each of `paths`.
fn restore_from_bin(paths: &[PathBuf]) -> Result<usize, String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    let picked: Vec<trash::TrashItem> = paths
        .iter()
        .filter_map(|path| items.iter().filter(|item| item.original_path() == *path).max_by_key(|item| item.time_deleted))
        .cloned()
        .collect();
    if picked.is_empty() {
        return Err("the items are no longer in the Recycle Bin".to_owned());
    }
    let count = picked.len();
    trash::os_limited::restore_all(picked).map_err(|e| e.to_string())?;
    Ok(count)
}

/// Put files on the Windows clipboard. Another program may be holding the
/// clipboard, which makes this wait a moment, so it is not done on the UI
/// thread.
pub fn spawn_clipboard_set(paths: Vec<PathBuf>, cut: bool, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let text = if crate::win::clipboard_set_files(&paths, cut) {
            format!("{} {} item(s)", if cut { "Cut" } else { "Copied" }, paths.len())
        } else {
            "Could not use the clipboard (another program is holding it)".to_owned()
        };
        let _ = tx.send(Msg::Status(text));
        ctx.request_repaint();
    });
}

/// Read the files on the Windows clipboard for `tab_id` to paste. A cut
/// stays on the clipboard until the files have been moved (see
/// `PasteRequest::from_clipboard`).
pub fn spawn_clipboard_get(tab_id: u64, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let Some((sources, cut)) = crate::win::clipboard_get_files() else { return };
        let _ = tx.send(Msg::Clipboard(tab_id, sources, cut));
        ctx.request_repaint();
    });
}

/// Open a file with whatever program Windows uses for it. Starting a program
/// can take a moment (and a broken file association much longer).
/// (A shortcut to a folder is shown in tab `tab_id` instead: Windows would
/// open it in Explorer.)
pub fn spawn_open(path: PathBuf, tab_id: u64, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
            && let Some(target) = crate::shell::shortcut_target(&path)
            && target.is_dir()
        {
            let _ = tx.send(Msg::Resolved(tab_id, target, PathKind::Folder));
            ctx.request_repaint();
            return;
        }
        if let Err(e) = open::that_detached(&path) {
            let _ = tx.send(Msg::Status(format!("Could not open {}: {e}", path.display())));
            ctx.request_repaint();
        }
    });
}

/// Show `target` selected in Windows Explorer, or just open `folder` there.
pub fn spawn_reveal(target: Option<PathBuf>, folder: PathBuf, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let mut cmd = std::process::Command::new("explorer");
        match target {
            Some(p) => cmd.arg(format!("/select,{}", p.display())),
            None => cmd.arg(&folder),
        };
        if let Err(e) = cmd.spawn() {
            let _ = tx.send(Msg::Status(format!("Could not start Windows Explorer: {e}")));
            ctx.request_repaint();
        }
    });
}

/// Open a terminal in `dir`: Windows Terminal if it is installed, otherwise
/// a PowerShell window.
pub fn spawn_terminal(dir: PathBuf, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x10;
        if std::process::Command::new("wt.exe").arg("-d").arg(&dir).spawn().is_ok() {
            return;
        }
        let fallback = std::process::Command::new("powershell.exe")
            .arg("-NoExit")
            .current_dir(&dir)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn();
        if let Err(e) = fallback {
            let _ = tx.send(Msg::Status(format!("Could not open a terminal: {e}")));
            ctx.request_repaint();
        }
    });
}

pub fn spawn_trash_list(tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let _ = tx.send(Msg::TrashList(trash_listing()));
        ctx.request_repaint();
    });
}

/// What is in the Recycle Bin, with each item's kind and size.
fn trash_listing() -> Result<Vec<BinItem>, String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    Ok(items
        .into_iter()
        .map(|item| {
            // The item's own copy in the bin says what it is. (Windows'
            // view of the bin counts a .zip as a folder.)
            let (is_dir, size) = match fs::metadata(Path::new(&item.id)) {
                Ok(md) if md.is_dir() => (true, fs::read_dir(Path::new(&item.id)).ok().map(|dir| dir.count() as u64)),
                Ok(md) => (false, Some(md.len())),
                Err(_) => match trash::os_limited::metadata(&item).map(|m| m.size) {
                    Ok(trash::TrashItemSize::Bytes(bytes)) => (false, Some(bytes)),
                    Ok(trash::TrashItemSize::Entries(n)) => (true, Some(n as u64)),
                    Err(_) => (false, None),
                },
            };
            let deleted = UNIX_EPOCH + Duration::from_secs(item.time_deleted.max(0) as u64);
            let name = item.name.to_string_lossy();
            let ext = Path::new(name.as_ref()).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            // The item's own file in the bin is where its icon comes from.
            let icon_key = crate::icons::icon_key(is_dir, &ext, Path::new(&item.id));
            BinItem { is_dir, size, deleted_text: util::friendly_time(Some(deleted)), icon_key, item }
        })
        .collect())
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
        let _ = tx.send(Msg::OpDone(text));
        let _ = tx.send(Msg::TrashList(trash_listing()));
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
#[path = "fsops_tests.rs"]
mod tests;
