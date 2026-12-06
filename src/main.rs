// QuickFiles: a small, fast file manager.
//
// Design rule: the UI thread never touches the disk for anything that can
// block. Folder listings, drive detection, copy/move/delete all run on
// worker threads and report back over a channel, and the file list only
// draws the rows that are actually visible.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod fsops;
mod icons;
mod shell;
mod transfer;
mod win;

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use eframe::egui;
use egui_extras::{Column, TableBuilder};

use fsops::{DriveInfo, Entry, Msg, PathKind, RecentFile};
use transfer::{OnConflict, PasteRequest, Progress};

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([600.0, 300.0])
            .with_title("QuickFiles"),
        ..Default::default()
    };
    eframe::run_native(
        "QuickFiles",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Modified,
    Type,
    Size,
}

/// The Recycle Bin window.
struct TrashBin {
    items: Vec<trash::TrashItem>,
    selected: HashSet<usize>,
    loading: bool,
    /// A "delete forever" waiting for a yes: Some(true) = empty the whole bin.
    confirm: Option<bool>,
}

/// The Network window.
struct NetworkView {
    /// None while still looking.
    servers: Option<Vec<String>>,
    open_server: Option<String>,
    shares: Option<Vec<String>>,
}

/// A copy or move in flight.
struct Job {
    id: u64,
    label: String,
    items: u64,
    progress: Arc<Progress>,
}

struct Rename {
    idx: usize,
    text: String,
    focus: bool,
}

enum Action {
    Click(usize, egui::Modifiers),
    SelectOnly(usize),
    Open(usize),
    OpenSelected,
    Go(PathBuf),
    GoHome,
    Up,
    Back,
    Forward,
    Refresh,
    Copy,
    Cut,
    Paste,
    Delete,
    StartRename,
    CommitRename,
    CancelRename,
    NewFolder,
    CopyPath,
    Reveal,
    SortBy(SortKey),
    SelectAll,
    MoveCursor(i64, bool),
    /// Open a new tab and switch to it (`None` = Home).
    /// Search the current folder and its subfolders for the filter text.
    Search,
    EndSearch,
    /// Windows Properties; `true` = for the folder being shown, not the selection.
    Properties(bool),
    /// The full Windows right-click menu; `true` as above.
    ShellMenu(bool),
    OpenWith,
    ClearSelection,
    /// Start dragging the selection out of the window.
    DragOut,
    OpenTrash,
    TrashRestore,
    /// Delete from the Recycle Bin for good; `true` = everything in it.
    TrashPurge(bool),
    OpenNetwork,
    /// Files dragged in from another program.
    DropIn(Vec<PathBuf>),
    /// The answer to a name-clash question (`None` = cancel the paste).
    ResolveConflict(Option<OnConflict>),
    NewTab(Option<PathBuf>),
    /// Open the selected folders as tabs without leaving this one.
    OpenInNewTabs,
    /// Open one folder as a tab without leaving this one.
    BackgroundTab(PathBuf),
    CloseTab(usize),
    SwitchTab(usize),
    CycleTab(isize),
}

/// Everything that belongs to one tab: where it is, where it has been, and
/// the listing and selection it is showing.
struct Tab {
    /// Stable identity, so each tab keeps its own scroll position.
    id: u64,
    /// True while the Home dashboard is showing instead of a folder.
    at_home: bool,
    cwd: PathBuf,
    /// Visited locations; `None` is the Home page.
    history: Vec<Option<PathBuf>>,
    hist_idx: usize,

    entries: Vec<Entry>,
    view: Vec<usize>,
    selected: HashSet<usize>,
    cursor: Option<usize>,
    anchor: Option<usize>,
    pending_scroll: Option<usize>,
    /// Jump the list back to the top (set when the folder changes).
    reset_scroll: bool,

    loading: bool,
    load_started: Instant,
    load_time: Option<Duration>,
    error: Option<String>,
    /// Id of the listing this tab is waiting for or showing.
    generation: u64,

    path_edit: String,
    filter: String,
    rename: Option<Rename>,
    /// Set while the list shows search results from `cwd` and below.
    search: Option<String>,

    /// The folder must be listed (again) when this tab is next shown: it was
    /// opened in the background, was mid-load, or files changed meanwhile.
    needs_reload: bool,
    /// Sort and hidden-file settings its `view` was built with.
    view_stamp: (SortKey, bool, bool),
}

impl Tab {
    /// A tab at `location` (`None` = Home). Nothing is listed until it is shown.
    fn new(id: u64, location: Option<PathBuf>, home_dir: &std::path::Path) -> Self {
        Self {
            id,
            at_home: location.is_none(),
            cwd: location.clone().unwrap_or_else(|| home_dir.to_path_buf()),
            history: vec![location],
            hist_idx: 0,
            entries: Vec::new(),
            view: Vec::new(),
            selected: HashSet::new(),
            cursor: None,
            anchor: None,
            pending_scroll: None,
            reset_scroll: false,
            loading: false,
            load_started: Instant::now(),
            load_time: None,
            error: None,
            generation: 0,
            path_edit: String::new(),
            filter: String::new(),
            rename: None,
            search: None,
            needs_reload: true,
            view_stamp: (SortKey::Name, true, false),
        }
    }

    fn title(&self) -> String {
        if self.at_home {
            return "🏠  Home".to_owned();
        }
        // A drive root has no file name; show "C:\" itself.
        let name = self
            .cwd
            .file_name()
            .map_or_else(|| self.cwd.display().to_string(), |n| n.to_string_lossy().into_owned());
        format!("📁  {}", shorten(&name, 24))
    }
}

struct App {
    /// The tab on screen. `tabs[active]` is only a placeholder while it is
    /// here; the two are swapped when switching (see `switch_tab`).
    tab: Tab,
    tabs: Vec<Tab>,
    active: usize,
    next_tab_id: u64,
    home_dir: PathBuf,

    /// Counter handing out listing ids; a listing older than the newest one
    /// stops itself.
    gen_counter: u64,
    live_generation: Arc<AtomicU64>,

    show_hidden: bool,
    sort: (SortKey, bool),
    rename_after_load: Option<String>,
    /// Deletes in flight (they have no progress to show, only a spinner).
    busy_ops: usize,
    /// Copies and moves in flight, drawn as progress bars.
    jobs: Vec<Job>,
    next_job_id: u64,
    /// A paste waiting for the user to choose what to do about name clashes.
    conflict: Option<(PasteRequest, Vec<String>)>,
    /// Whether Ctrl+V was already down last frame (so one press pastes once).
    paste_key_was_down: bool,

    /// Our window, as Windows knows it (0 until the first frame).
    hwnd: isize,
    icons: icons::IconCache,
    /// Large tiles with thumbnails instead of the detail list.
    grid_view: bool,
    grid_cols: usize,
    /// Folders on screen this frame that a drag can be dropped on.
    drop_zones: Vec<(egui::Rect, PathBuf)>,
    /// What we last dragged out ourselves and when the drag ended, to tell
    /// our own files coming back from files dropped by another program.
    own_drag: Option<(Vec<PathBuf>, Instant)>,
    /// After a drag the mouse button was released without the UI library
    /// seeing it; tell it on the next frame (see `raw_input_hook`).
    release_pointer: Option<egui::Pos2>,
    /// Names to select again once a refresh has finished.
    reselect: Vec<String>,
    watched: fsops::Watched,
    trash: Option<TrashBin>,
    network: Option<NetworkView>,
    status: String,

    places: Vec<(String, PathBuf)>,
    place_counts: Vec<Option<usize>>,
    drives: Vec<DriveInfo>,
    recent_dirs: Vec<PathBuf>,
    recent_files: Vec<RecentFile>,

    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = mpsc::channel();
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\"));

        let profile_name =
            home.file_name().map_or_else(|| "Profile".to_owned(), |n| n.to_string_lossy().into_owned());
        let mut places = vec![(profile_name, home.clone())];
        for name in ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos"] {
            let p = home.join(name);
            if p.is_dir() {
                places.push((name.to_owned(), p));
            }
        }

        // A folder given on the command line opens directly; otherwise Home.
        let start = std::env::args_os().nth(1).map(PathBuf::from).filter(|p| p.is_dir());

        let mut app = Self {
            tab: Tab::new(0, start, &home),
            // Placeholder for the slot the on-screen tab occupies.
            tabs: vec![Tab::new(u64::MAX, None, &home)],
            active: 0,
            next_tab_id: 1,
            home_dir: home,
            gen_counter: 0,
            live_generation: Arc::new(AtomicU64::new(0)),
            show_hidden: false,
            sort: (SortKey::Name, true),
            rename_after_load: None,
            busy_ops: 0,
            jobs: Vec::new(),
            next_job_id: 0,
            conflict: None,
            paste_key_was_down: false,
            hwnd: 0,
            icons: icons::IconCache::new(tx.clone(), cc.egui_ctx.clone()),
            grid_view: false,
            grid_cols: 1,
            drop_zones: Vec::new(),
            own_drag: None,
            release_pointer: None,
            reselect: Vec::new(),
            watched: fsops::Watched::default(),
            trash: None,
            network: None,
            status: String::new(),
            place_counts: Vec::new(),
            places,
            drives: Vec::new(),
            recent_dirs: fsops::load_recent_dirs(),
            recent_files: Vec::new(),
            tx,
            rx,
        };
        fsops::spawn_watcher(app.watched.clone(), app.tx.clone(), cc.egui_ctx.clone());
        if app.tab.at_home {
            app.enter_home(&cc.egui_ctx);
        } else {
            fsops::spawn_drive_scan(app.tx.clone(), cc.egui_ctx.clone());
            app.remember_dir(app.tab.cwd.clone());
            app.load(&cc.egui_ctx);
        }
        app
    }

    // ---- tabs ------------------------------------------------------------

    fn tab_title(&self, i: usize) -> String {
        if i == self.active { self.tab.title() } else { self.tabs[i].title() }
    }

    fn fresh_tab(&mut self, location: Option<PathBuf>) -> Tab {
        self.next_tab_id += 1;
        Tab::new(self.next_tab_id, location, &self.home_dir)
    }

    /// Put the on-screen tab back in its slot and bring tab `i` on screen.
    fn switch_tab(&mut self, i: usize, ctx: &egui::Context) {
        if i == self.active || i >= self.tabs.len() {
            return;
        }
        // A listing can only be received by the tab on screen, so a tab that
        // leaves mid-load has to list again when it comes back.
        self.tab.needs_reload |= self.tab.loading;
        self.tab.rename = None;
        self.tab.view_stamp = (self.sort.0, self.sort.1, self.show_hidden);
        self.rename_after_load = None;
        std::mem::swap(&mut self.tab, &mut self.tabs[self.active]);
        self.active = i;
        std::mem::swap(&mut self.tab, &mut self.tabs[i]);
        self.show_tab(ctx);
    }

    /// Bring the tab that just came on screen up to date.
    fn show_tab(&mut self, ctx: &egui::Context) {
        let reload = std::mem::take(&mut self.tab.needs_reload);
        if self.tab.at_home {
            if reload {
                self.enter_home(ctx);
            }
        } else if reload {
            self.load(ctx);
        } else if self.tab.view_stamp != (self.sort.0, self.sort.1, self.show_hidden) {
            self.rebuild_view();
        }
        self.tab.path_edit = self.location_text();
    }

    fn new_tab(&mut self, location: Option<PathBuf>, ctx: &egui::Context) {
        let tab = self.fresh_tab(location.clone());
        self.tabs.push(tab);
        if let Some(path) = location {
            self.remember_dir(path);
        }
        self.switch_tab(self.tabs.len() - 1, ctx);
    }

    fn background_tab(&mut self, path: PathBuf) {
        let tab = self.fresh_tab(Some(path));
        self.tabs.push(tab);
    }

    fn close_tab(&mut self, i: usize, ctx: &egui::Context) {
        if self.tabs.len() <= 1 || i >= self.tabs.len() {
            return; // The last tab stays.
        }
        if i == self.active {
            // Show a neighbour first, then drop the slot we just left.
            let neighbour = if i + 1 < self.tabs.len() { i + 1 } else { i - 1 };
            self.switch_tab(neighbour, ctx);
        }
        self.tabs.remove(i);
        if self.active > i {
            self.active -= 1;
        }
    }

    /// What the address bar shows when it isn't being edited.
    fn location_text(&self) -> String {
        if self.tab.at_home { "Home".to_owned() } else { self.tab.cwd.display().to_string() }
    }

    fn remember_dir(&mut self, path: PathBuf) {
        self.recent_dirs.retain(|p| *p != path);
        self.recent_dirs.insert(0, path);
        self.recent_dirs.truncate(12);
        fsops::save_recent_dirs(self.recent_dirs.clone());
    }

    /// Show the Home dashboard and refresh its figures in the background.
    fn enter_home(&mut self, ctx: &egui::Context) {
        self.tab.at_home = true;
        // Bumping the generation makes any folder listing still running stop.
        self.gen_counter += 1;
        self.tab.generation = self.gen_counter;
        self.live_generation.store(self.tab.generation, Ordering::Relaxed);
        self.tab.entries.clear();
        self.tab.view.clear();
        self.tab.selected.clear();
        self.tab.cursor = None;
        self.tab.anchor = None;
        self.tab.rename = None;
        self.tab.error = None;
        self.tab.loading = false;
        self.tab.load_time = None;
        self.tab.filter.clear();
        self.tab.search = None;
        self.tab.path_edit = self.location_text();
        if let Ok(mut watched) = self.watched.lock() {
            *watched = None;
        }

        fsops::spawn_drive_scan(self.tx.clone(), ctx.clone());
        let places: Vec<PathBuf> = self.places.iter().map(|(_, p)| p.clone()).collect();
        let recent_roots = self
            .places
            .iter()
            .filter(|(name, _)| matches!(name.as_str(), "Desktop" | "Documents" | "Downloads"))
            .map(|(_, p)| p.clone())
            .collect();
        fsops::spawn_home_scan(places, recent_roots, self.recent_dirs.clone(), self.tx.clone(), ctx.clone());
    }

    fn go_home(&mut self, ctx: &egui::Context) {
        if !self.tab.at_home {
            self.tab.history.truncate(self.tab.hist_idx + 1);
            self.tab.history.push(None);
            self.tab.hist_idx = self.tab.history.len() - 1;
        }
        self.enter_home(ctx);
    }

    // ---- navigation -----------------------------------------------------

    fn load(&mut self, ctx: &egui::Context) {
        self.gen_counter += 1;
        self.tab.generation = self.gen_counter;
        self.tab.needs_reload = false;
        self.live_generation.store(self.tab.generation, Ordering::Relaxed);
        self.tab.entries.clear();
        self.tab.view.clear();
        self.tab.selected.clear();
        self.tab.cursor = None;
        self.tab.anchor = None;
        self.tab.rename = None;
        self.tab.error = None;
        self.tab.loading = true;
        self.tab.load_started = Instant::now();
        self.tab.load_time = None;
        self.tab.path_edit = self.tab.cwd.display().to_string();
        let (cwd, generation, live) = (self.tab.cwd.clone(), self.tab.generation, self.live_generation.clone());
        if let Ok(mut watched) = self.watched.lock() {
            // Search results are not one folder, so there is nothing to watch.
            *watched = self.tab.search.is_none().then(|| (cwd.clone(), generation));
        }
        match &self.tab.search {
            Some(query) => fsops::spawn_search(cwd, query.to_lowercase(), generation, live, self.tx.clone(), ctx.clone()),
            None => fsops::spawn_load(cwd, generation, live, self.tx.clone(), ctx.clone()),
        }
    }

    /// Refresh the folder without disturbing the user: the selection and
    /// scroll position stay, and a rename in progress is left alone.
    fn soft_reload(&mut self, ctx: &egui::Context) {
        if self.tab.at_home || self.tab.loading || self.tab.rename.is_some() {
            return;
        }
        self.reselect =
            self.tab.selected.iter().filter_map(|&i| self.tab.entries.get(i)).map(|e| e.name.clone()).collect();
        self.load(ctx);
    }

    /// Start a copy or move and show it as a progress bar.
    fn start_paste(&mut self, request: PasteRequest, ctx: &egui::Context) {
        if request.sources.is_empty() {
            return;
        }
        self.next_job_id += 1;
        let progress = Arc::new(Progress::default());
        let verb = if request.cut { "Moving" } else { "Copying" };
        let folder = request.dest_dir.file_name().map_or_else(
            || request.dest_dir.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        self.jobs.push(Job {
            id: self.next_job_id,
            label: format!("{verb} {} item(s) to {folder}", request.sources.len()),
            items: request.sources.len() as u64,
            progress: progress.clone(),
        });
        transfer::spawn_paste(self.next_job_id, request, progress, self.tx.clone(), ctx.clone());
    }

    fn navigate(&mut self, path: PathBuf, ctx: &egui::Context) {
        if self.tab.at_home || path != self.tab.cwd {
            self.tab.history.truncate(self.tab.hist_idx + 1);
            self.tab.history.push(Some(path.clone()));
            self.tab.hist_idx = self.tab.history.len() - 1;
            self.tab.filter.clear();
            self.remember_dir(path.clone());
        }
        self.tab.at_home = false;
        self.tab.cwd = path;
        self.tab.search = None;
        self.tab.reset_scroll = true;
        self.load(ctx);
    }

    fn step_history(&mut self, delta: isize, ctx: &egui::Context) {
        let next = self.tab.hist_idx as isize + delta;
        if next < 0 || next as usize >= self.tab.history.len() {
            return;
        }
        self.tab.hist_idx = next as usize;
        self.tab.filter.clear();
        match self.tab.history[self.tab.hist_idx].clone() {
            None => self.enter_home(ctx),
            Some(path) => {
                self.tab.at_home = false;
                self.tab.cwd = path;
                self.tab.search = None;
                self.tab.reset_scroll = true;
                self.load(ctx);
            }
        }
    }

    // ---- view (filter + sort) -------------------------------------------

    fn rebuild_view(&mut self) {
        let filter = self.tab.filter.to_lowercase();
        let entries = &self.tab.entries;
        let show_hidden = self.show_hidden;
        let mut view: Vec<usize> = (0..entries.len())
            .filter(|&i| {
                let e = &entries[i];
                (show_hidden || !e.hidden) && (filter.is_empty() || e.name_lower.contains(&filter))
            })
            .collect();

        let (key, asc) = self.sort;
        view.sort_unstable_by(|&a, &b| {
            let (a, b) = (&entries[a], &entries[b]);
            // Folders always come first, whatever the sort direction.
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                let ord = match key {
                    SortKey::Name => a.name_lower.cmp(&b.name_lower),
                    SortKey::Modified => a.modified.cmp(&b.modified),
                    SortKey::Type => a.ext.cmp(&b.ext),
                    SortKey::Size => a.size.cmp(&b.size),
                }
                .then_with(|| a.name_lower.cmp(&b.name_lower));
                if asc { ord } else { ord.reverse() }
            })
        });
        self.tab.view = view;
        self.tab.view_stamp = (key, asc, show_hidden);
        self.tab.cursor = None;
        self.tab.anchor = None;
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        // Keep on-screen order so results are predictable.
        self.tab.view
            .iter()
            .filter(|i| self.tab.selected.contains(i))
            .map(|&i| self.tab.entries[i].path.clone())
            .collect()
    }

    // ---- background results ---------------------------------------------

    fn poll(&mut self, ctx: &egui::Context) {
        let mut dirty = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Batch(generation, mut batch) => {
                    if generation == self.tab.generation {
                        self.tab.entries.append(&mut batch);
                        dirty = true;
                    }
                }
                Msg::Done(generation, err) => {
                    if generation == self.tab.generation {
                        self.tab.loading = false;
                        self.tab.error = err;
                        self.tab.load_time = Some(self.tab.load_started.elapsed());
                        dirty = true;
                    }
                }
                Msg::Drives(drives) => self.drives = drives,
                Msg::PlaceCounts(counts) => self.place_counts = counts,
                Msg::RecentFiles(files) => self.recent_files = files,
                Msg::GoneDirs(gone) => {
                    self.recent_dirs.retain(|d| !gone.contains(d));
                    fsops::save_recent_dirs(self.recent_dirs.clone());
                }
                Msg::Image(key, pixels) => self.icons.store(ctx, key, pixels),
                Msg::DirChanged(generation) => {
                    if generation == self.tab.generation {
                        self.soft_reload(ctx);
                    }
                }
                Msg::Refresh => self.soft_reload(ctx),
                Msg::TrashList(listing) => {
                    if let Some(bin) = &mut self.trash {
                        bin.loading = false;
                        bin.selected.clear();
                        match listing {
                            Ok(items) => bin.items = items,
                            Err(e) => self.status = format!("Could not read the Recycle Bin: {e}"),
                        }
                    }
                }
                Msg::Network(server, found) => {
                    if let Some(net) = &mut self.network {
                        match server {
                            None => net.servers = Some(found),
                            Some(name) if net.open_server.as_deref() == Some(name.as_str()) => net.shares = Some(found),
                            Some(_) => {}
                        }
                    }
                }
                Msg::Conflict(job, request, clashes) => {
                    self.jobs.retain(|j| j.id != job);
                    self.conflict = Some((request, clashes));
                }
                Msg::Resolved(tab_id, path, kind) => {
                    // Only act if the tab that asked is still the one showing.
                    if tab_id == self.tab.id {
                        match kind {
                            PathKind::Folder => self.navigate(path, ctx),
                            PathKind::File => {
                                if let Err(err) = open::that_detached(&path) {
                                    self.status = format!("Could not open: {err}");
                                }
                            }
                            PathKind::Missing => self.status = format!("Not found: {}", path.display()),
                        }
                        if self.tab.path_edit != self.location_text() && !self.tab.loading {
                            self.tab.path_edit = self.location_text();
                        }
                    }
                }
                Msg::OpDone(job, text) => {
                    match job {
                        Some(id) => self.jobs.retain(|j| j.id != id),
                        None => self.busy_ops = self.busy_ops.saturating_sub(1),
                    }
                    self.status = text;
                    // Files changed on disk: other tabs may be out of date.
                    for (i, tab) in self.tabs.iter_mut().enumerate() {
                        tab.needs_reload |= i != self.active;
                    }
                    if !self.tab.at_home {
                        self.load(ctx);
                    }
                }
            }
        }
        if dirty {
            self.rebuild_view();
            if !self.tab.loading && !self.reselect.is_empty() {
                let names = std::mem::take(&mut self.reselect);
                self.tab.selected = (0..self.tab.entries.len())
                    .filter(|&i| names.contains(&self.tab.entries[i].name))
                    .collect();
            }
            if !self.tab.loading {
                if let Some(name) = self.rename_after_load.take() {
                    if let Some(pos) = self.tab.view.iter().position(|&i| self.tab.entries[i].name == name) {
                        let idx = self.tab.view[pos];
                        self.tab.selected = HashSet::from([idx]);
                        self.tab.cursor = Some(pos);
                        self.tab.anchor = Some(pos);
                        self.tab.pending_scroll = Some(pos);
                        self.tab.rename = Some(Rename { idx, text: name, focus: true });
                    }
                }
            }
        }
    }

    // ---- input -----------------------------------------------------------

    fn keyboard(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        use egui::{Key, PointerButton};

        // Tab shortcuts, as in a browser.
        ctx.input(|i| {
            if !i.modifiers.command {
                return;
            }
            if i.key_pressed(Key::T) {
                actions.push(Action::NewTab(None));
            }
            if i.key_pressed(Key::W) {
                actions.push(Action::CloseTab(self.active));
            }
            if i.key_pressed(Key::Tab) {
                actions.push(Action::CycleTab(if i.modifiers.shift { -1 } else { 1 }));
            }
            let digits =
                [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
            for (n, key) in digits.into_iter().enumerate() {
                if i.key_pressed(key) {
                    actions.push(Action::SwitchTab(n));
                }
            }
        });

        // Mouse thumb buttons and Alt+arrows work everywhere.
        ctx.input(|i| {
            if i.pointer.button_pressed(PointerButton::Extra1) {
                actions.push(Action::Back);
            }
            if i.pointer.button_pressed(PointerButton::Extra2) {
                actions.push(Action::Forward);
            }
            if i.modifiers.alt && i.key_pressed(Key::ArrowLeft) {
                actions.push(Action::Back);
            }
            if i.modifiers.alt && i.key_pressed(Key::ArrowRight) {
                actions.push(Action::Forward);
            }
            if i.modifiers.alt && i.key_pressed(Key::ArrowUp) {
                actions.push(Action::Up);
            }
            if i.modifiers.alt && i.key_pressed(Key::Home) {
                actions.push(Action::GoHome);
            }
            if i.key_pressed(Key::F5) {
                actions.push(Action::Refresh);
            }
        });
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::L)) {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("address_bar")));
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::F)) {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("filter_box")));
        }

        // Ctrl+V is asked of Windows directly (see `win::paste_keys`), on
        // every frame, whether or not it ends up being acted on.
        let (ctrl, v_down, v_tapped) = win::paste_keys();
        let paste_pressed =
            ctx.input(|i| i.focused) && ctrl && (v_tapped || (v_down && !self.paste_key_was_down));
        self.paste_key_was_down = v_down;

        // Everything below would fight with typing in a text field, or with
        // the name-clash question while it is waiting for an answer.
        if ctx.text_edit_focused() || self.conflict.is_some() {
            return;
        }
        if paste_pressed {
            actions.push(Action::Paste);
        }
        if self.tab.search.is_some() && ctx.input(|i| i.key_pressed(Key::Escape)) {
            actions.push(Action::EndSearch);
        }
        ctx.input(|i| {
            for ev in &i.events {
                match ev {
                    egui::Event::Copy => actions.push(Action::Copy),
                    egui::Event::Cut => actions.push(Action::Cut),
                    _ => {}
                }
            }
            let shift = i.modifiers.shift;
            if i.modifiers.command && i.key_pressed(Key::A) {
                actions.push(Action::SelectAll);
            }
            if i.key_pressed(Key::Enter) {
                actions.push(Action::OpenSelected);
            }
            if i.key_pressed(Key::Backspace) {
                actions.push(Action::Up);
            }
            if i.key_pressed(Key::Delete) {
                actions.push(Action::Delete);
            }
            if i.key_pressed(Key::F2) {
                actions.push(Action::StartRename);
            }
            if !i.modifiers.alt {
                // In the grid, up and down move a whole row of tiles.
                let grid = self.grid_view && !self.tab.at_home;
                let row = if grid { self.grid_cols.max(1) as i64 } else { 1 };
                if i.key_pressed(Key::ArrowDown) {
                    actions.push(Action::MoveCursor(row, shift));
                }
                if i.key_pressed(Key::ArrowUp) {
                    actions.push(Action::MoveCursor(-row, shift));
                }
                if grid && i.key_pressed(Key::ArrowRight) {
                    actions.push(Action::MoveCursor(1, shift));
                }
                if grid && i.key_pressed(Key::ArrowLeft) {
                    actions.push(Action::MoveCursor(-1, shift));
                }
                if i.key_pressed(Key::PageDown) {
                    actions.push(Action::MoveCursor(20, shift));
                }
                if i.key_pressed(Key::PageUp) {
                    actions.push(Action::MoveCursor(-20, shift));
                }
                if i.key_pressed(Key::Home) {
                    actions.push(Action::MoveCursor(i64::MIN / 2, shift));
                }
                if i.key_pressed(Key::End) {
                    actions.push(Action::MoveCursor(i64::MAX / 2, shift));
                }
            }
        });
    }

    fn select_range(&mut self, from: usize, to: usize) {
        let (lo, hi) = (from.min(to), from.max(to));
        self.tab.selected = self.tab.view[lo..=hi].iter().copied().collect();
    }

    fn apply(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::Click(pos, mods) => {
                let Some(&idx) = self.tab.view.get(pos) else { return };
                if mods.shift {
                    let from = self.tab.anchor.unwrap_or(pos);
                    self.select_range(from, pos);
                } else if mods.command {
                    if !self.tab.selected.remove(&idx) {
                        self.tab.selected.insert(idx);
                    }
                    self.tab.anchor = Some(pos);
                } else {
                    self.tab.selected = HashSet::from([idx]);
                    self.tab.anchor = Some(pos);
                }
                self.tab.cursor = Some(pos);
            }
            Action::SelectOnly(pos) => {
                if let Some(&idx) = self.tab.view.get(pos) {
                    self.tab.selected = HashSet::from([idx]);
                    self.tab.cursor = Some(pos);
                    self.tab.anchor = Some(pos);
                }
            }
            Action::MoveCursor(delta, shift) => {
                if self.tab.view.is_empty() {
                    return;
                }
                let last = self.tab.view.len() as i64 - 1;
                let pos = match self.tab.cursor {
                    Some(c) => (c as i64).saturating_add(delta).clamp(0, last) as usize,
                    // Nothing selected yet: Down picks the first row, End the
                    // last, Page Down a page in; anything upward the first.
                    None => (delta - 1).clamp(0, last) as usize,
                };
                if shift {
                    let from = self.tab.anchor.unwrap_or(pos);
                    self.select_range(from, pos);
                } else {
                    self.tab.selected = HashSet::from([self.tab.view[pos]]);
                    self.tab.anchor = Some(pos);
                }
                self.tab.cursor = Some(pos);
                self.tab.pending_scroll = Some(pos);
            }
            Action::SelectAll => self.tab.selected = self.tab.view.iter().copied().collect(),
            Action::NewTab(location) => self.new_tab(location, ctx),
            Action::BackgroundTab(path) => self.background_tab(path),
            Action::OpenInNewTabs => {
                let folders: Vec<PathBuf> = self
                    .tab
                    .view
                    .iter()
                    .filter(|i| self.tab.selected.contains(i))
                    .map(|&i| &self.tab.entries[i])
                    .filter(|e| e.is_dir)
                    .map(|e| e.path.clone())
                    .take(10)
                    .collect();
                for path in folders {
                    self.background_tab(path);
                }
            }
            Action::CloseTab(i) => self.close_tab(i, ctx),
            Action::SwitchTab(i) => self.switch_tab(i, ctx),
            Action::CycleTab(step) => {
                let count = self.tabs.len() as isize;
                let next = (self.active as isize + step).rem_euclid(count) as usize;
                self.switch_tab(next, ctx);
            }
            Action::Open(idx) => {
                let Some(e) = self.tab.entries.get(idx) else { return };
                if e.is_dir {
                    let path = e.path.clone();
                    self.navigate(path, ctx);
                } else if let Err(err) = open::that_detached(&e.path) {
                    self.status = format!("Could not open {}: {err}", e.name);
                }
            }
            Action::OpenSelected => {
                let idxs: Vec<usize> = self.tab.view.iter().copied().filter(|i| self.tab.selected.contains(i)).collect();
                // One folder: go into it. Otherwise open the files (capped so a
                // slip of the finger can't launch hundreds of programs).
                if let [idx] = idxs[..] {
                    self.apply(Action::Open(idx), ctx);
                } else {
                    let files: Vec<usize> =
                        idxs.into_iter().filter(|&i| !self.tab.entries[i].is_dir).take(15).collect();
                    for idx in files {
                        self.apply(Action::Open(idx), ctx);
                    }
                }
            }
            Action::Go(path) => {
                if path.as_os_str().eq_ignore_ascii_case("home") {
                    self.go_home(ctx);
                } else {
                    // Checking the path can stall on a dead network location,
                    // so a worker does it and reports back as Msg::Resolved.
                    self.status = format!("Opening {}…", path.display());
                    fsops::spawn_resolve(path, self.tab.id, self.tx.clone(), ctx.clone());
                }
            }
            Action::GoHome => self.go_home(ctx),
            Action::Up => {
                if self.tab.at_home {
                    return;
                }
                if let Some(parent) = self.tab.cwd.parent() {
                    self.navigate(parent.to_path_buf(), ctx);
                }
            }
            Action::Back => self.step_history(-1, ctx),
            Action::Forward => self.step_history(1, ctx),
            Action::Refresh => {
                if self.tab.at_home {
                    self.enter_home(ctx);
                } else {
                    self.load(ctx);
                }
            }
            Action::Search => {
                let query = self.tab.filter.trim().to_owned();
                if !self.tab.at_home && !query.is_empty() {
                    self.tab.search = Some(query);
                    self.tab.reset_scroll = true;
                    self.load(ctx);
                }
            }
            Action::EndSearch => {
                if self.tab.search.take().is_some() {
                    self.tab.filter.clear();
                    self.load(ctx);
                }
            }
            Action::Properties(for_folder) => {
                let picked = if for_folder { None } else { self.selected_paths().into_iter().next() };
                let target = picked.unwrap_or_else(|| self.tab.cwd.clone());
                if !win::show_properties(&target) {
                    self.status = "Could not open Properties".to_owned();
                }
            }
            Action::ShellMenu(for_folder) => {
                let mut paths = if for_folder { Vec::new() } else { self.selected_paths() };
                if paths.is_empty() {
                    paths.push(self.tab.cwd.clone());
                }
                // On its own thread: other programs' menu add-ons load here,
                // and a slow one must not be able to freeze the window.
                let (tx, ctx) = (self.tx.clone(), ctx.clone());
                std::thread::spawn(move || {
                    if shell::run_shell_menu(&paths) {
                        let _ = tx.send(Msg::Refresh);
                        ctx.request_repaint();
                    }
                });
            }
            Action::ClearSelection => {
                self.tab.selected.clear();
                self.tab.cursor = None;
                self.tab.anchor = None;
            }
            Action::DragOut => {
                let paths = self.selected_paths();
                if paths.is_empty() || self.hwnd == 0 {
                    return;
                }
                // Hands the mouse to Windows until the button is released.
                shell::drag_out(self.hwnd, &paths);
                self.own_drag = Some((paths, Instant::now()));
                self.release_pointer = Some(ctx.pointer_latest_pos().unwrap_or_default());
                ctx.request_repaint();
            }
            Action::OpenTrash => {
                let bin = self.trash.get_or_insert_with(|| TrashBin {
                    items: Vec::new(),
                    selected: HashSet::new(),
                    loading: true,
                    confirm: None,
                });
                bin.loading = true;
                fsops::spawn_trash_list(self.tx.clone(), ctx.clone());
            }
            Action::TrashRestore | Action::TrashPurge(_) => {
                let Some(bin) = &mut self.trash else { return };
                let everything = matches!(action, Action::TrashPurge(true));
                let purge = matches!(action, Action::TrashPurge(_));
                let items: Vec<trash::TrashItem> = bin
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| everything || bin.selected.contains(i))
                    .map(|(_, item)| item.clone())
                    .collect();
                if items.is_empty() {
                    return;
                }
                bin.selected.clear();
                bin.loading = true;
                self.busy_ops += 1;
                fsops::spawn_trash_action(items, purge, self.tx.clone(), ctx.clone());
            }
            Action::OpenNetwork => {
                if self.network.is_none() {
                    self.network = Some(NetworkView { servers: None, open_server: None, shares: None });
                    fsops::spawn_network_scan(None, self.tx.clone(), ctx.clone());
                }
            }
            Action::OpenWith => {
                if let Some(target) = self.selected_paths().into_iter().next() {
                    win::open_with(&target);
                }
            }
            Action::DropIn(paths) => {
                // A folder under the mouse (a row, a tile, a sidebar place)
                // takes the drop, unless it is one of the things being dragged.
                let target = self.cursor_pos(ctx).and_then(|cursor| {
                    self.drop_zones
                        .iter()
                        .find(|(rect, path)| rect.contains(cursor) && !paths.contains(path))
                        .map(|(_, path)| path.clone())
                });
                let ours = self
                    .own_drag
                    .take()
                    .is_some_and(|(dragged, ended)| dragged == paths && ended.elapsed() < Duration::from_secs(2));
                let (dest_dir, cut) = match (ours, target) {
                    // Our own files dropped on a folder: move (hold Ctrl to copy).
                    (true, Some(folder)) => (folder, !win::ctrl_down()),
                    // Our own files dropped back where they came from: nothing to do.
                    (true, None) => return,
                    (false, Some(folder)) => (folder, false),
                    (false, None) if !self.tab.at_home => (self.tab.cwd.clone(), false),
                    (false, None) => return,
                };
                self.start_paste(PasteRequest { sources: paths, dest_dir, cut, on_conflict: OnConflict::Ask }, ctx);
            }
            Action::ResolveConflict(choice) => {
                if let (Some((mut request, _)), Some(choice)) = (self.conflict.take(), choice) {
                    request.on_conflict = choice;
                    self.start_paste(request, ctx);
                }
            }
            Action::Copy | Action::Cut => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    return;
                }
                let cut = matches!(action, Action::Cut);
                // The real Windows file clipboard, shared with Explorer and
                // every other program.
                self.status = if win::clipboard_set_files(&paths, cut) {
                    format!("{} {} item(s)", if cut { "Cut" } else { "Copied" }, paths.len())
                } else {
                    "Could not use the clipboard (another program is holding it)".to_owned()
                };
            }
            Action::Paste => {
                if self.tab.at_home {
                    return;
                }
                let Some((sources, cut)) = win::clipboard_get_files() else { return };
                if cut {
                    // Once moved, the files are no longer where the clipboard says.
                    win::clipboard_clear();
                }
                self.start_paste(
                    PasteRequest { sources, dest_dir: self.tab.cwd.clone(), cut, on_conflict: OnConflict::Ask },
                    ctx,
                );
            }
            Action::Delete => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    return;
                }
                self.busy_ops += 1;
                self.status = format!("Moving {} item(s) to the Recycle Bin…", paths.len());
                fsops::spawn_trash(paths, self.tx.clone(), ctx.clone());
            }
            Action::StartRename => {
                if self.tab.selected.len() == 1 {
                    let idx = *self.tab.selected.iter().next().unwrap();
                    self.tab.rename = Some(Rename { idx, text: self.tab.entries[idx].name.clone(), focus: true });
                }
            }
            Action::CommitRename => {
                let Some(r) = self.tab.rename.take() else { return };
                let Some(e) = self.tab.entries.get(r.idx) else { return };
                let new_name = r.text.trim();
                if new_name.is_empty() || new_name == e.name {
                    return;
                }
                if new_name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
                    self.status = "A name can't contain \\ / : * ? \" < > |".to_owned();
                    return;
                }
                // Next to the original (in search results that is not `cwd`).
                let target = e.path.parent().unwrap_or(&self.tab.cwd).join(new_name);
                if target.exists() && !new_name.eq_ignore_ascii_case(&e.name) {
                    self.status = format!("\"{new_name}\" already exists");
                    return;
                }
                match std::fs::rename(&e.path, &target) {
                    Ok(()) => {
                        self.status = format!("Renamed to {new_name}");
                        self.load(ctx);
                    }
                    Err(err) => self.status = format!("Rename failed: {err}"),
                }
            }
            Action::CancelRename => self.tab.rename = None,
            Action::NewFolder => {
                if self.tab.at_home {
                    return;
                }
                let target = fsops::unique_dest(&self.tab.cwd, std::ffi::OsStr::new("New folder"));
                match std::fs::create_dir(&target) {
                    Ok(()) => {
                        self.rename_after_load =
                            target.file_name().map(|n| n.to_string_lossy().into_owned());
                        self.tab.filter.clear();
                        self.load(ctx);
                    }
                    Err(err) => self.status = format!("Could not create folder: {err}"),
                }
            }
            Action::CopyPath => {
                let paths = self.selected_paths();
                let text = if paths.is_empty() {
                    self.tab.cwd.display().to_string()
                } else {
                    paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\r\n")
                };
                ctx.copy_text(text);
                self.status = "Path copied".to_owned();
            }
            Action::Reveal => {
                let target = self.selected_paths().into_iter().next();
                let mut cmd = std::process::Command::new("explorer");
                match target {
                    Some(p) => cmd.arg(format!("/select,{}", p.display())),
                    None => cmd.arg(&self.tab.cwd),
                };
                let _ = cmd.spawn();
            }
            Action::SortBy(key) => {
                self.sort = if self.sort.0 == key { (key, !self.sort.1) } else { (key, true) };
                self.rebuild_view();
            }
        }
    }

    // ---- UI --------------------------------------------------------------

    fn toolbar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            let can_back = self.tab.hist_idx > 0;
            let can_fwd = self.tab.hist_idx + 1 < self.tab.history.len();
            if ui.add_enabled(can_back, egui::Button::new("⬅")).on_hover_text("Back (Alt+Left)").clicked() {
                actions.push(Action::Back);
            }
            if ui.add_enabled(can_fwd, egui::Button::new("➡")).on_hover_text("Forward (Alt+Right)").clicked() {
                actions.push(Action::Forward);
            }
            if ui
                .add_enabled(!self.tab.at_home && self.tab.cwd.parent().is_some(), egui::Button::new("⬆"))
                .on_hover_text("Up (Backspace)")
                .clicked()
            {
                actions.push(Action::Up);
            }
            if ui.button("⟳").on_hover_text("Refresh (F5)").clicked() {
                actions.push(Action::Refresh);
            }
            if ui.add(egui::Button::new("🏠").selected(self.tab.at_home)).on_hover_text("Home (Alt+Home)").clicked() {
                actions.push(Action::GoHome);
            }

            let filter_w = 180.0;
            let right_side = filter_w + 300.0;
            let addr_w = (ui.available_width() - right_side).max(120.0);
            let addr = ui.add(
                egui::TextEdit::singleline(&mut self.tab.path_edit)
                    .id(egui::Id::new("address_bar"))
                    .desired_width(addr_w)
                    .hint_text("Path"),
            );
            if addr.lost_focus() {
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    let typed = self.tab.path_edit.trim().trim_matches('"').to_owned();
                    if !typed.is_empty() {
                        actions.push(Action::Go(PathBuf::from(typed)));
                    }
                } else {
                    self.tab.path_edit = self.location_text();
                }
            }

            // These only make sense while a folder is showing.
            ui.add_enabled_ui(!self.tab.at_home, |ui| {
                let before = self.tab.filter.clone();
                let filter_box = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.tab.filter)
                            .id(egui::Id::new("filter_box"))
                            .desired_width(filter_w)
                            .hint_text("🔍 Filter · Enter searches subfolders"),
                    )
                    .on_hover_text("Type to filter this folder (Ctrl+F).\nPress Enter to search its subfolders too.");
                let mut changed = before != self.tab.filter;
                if filter_box.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    actions.push(Action::Search);
                } else if changed && self.tab.search.is_some() {
                    // The results no longer match what is typed: back to the
                    // plain folder, filtered by the new text.
                    self.tab.search = None;
                    actions.push(Action::Refresh);
                }

                if ui.button("New folder").clicked() {
                    actions.push(Action::NewFolder);
                }
                changed |= ui.checkbox(&mut self.show_hidden, "Hidden").changed();
                ui.toggle_value(&mut self.grid_view, "Thumbnails")
                    .on_hover_text("Large tiles with picture and video previews");
                if changed {
                    self.tab.selected.clear();
                    self.rebuild_view();
                }
            });
        });
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(4.0);
            if ui.selectable_label(self.tab.at_home, "🏠  Home").clicked() {
                actions.push(Action::GoHome);
            }
            ui.add_space(10.0);
            ui.weak("PLACES");
            for (name, path) in &self.places {
                let here = !self.tab.at_home && *path == self.tab.cwd;
                let row = ui.selectable_label(here, format!("📁  {name}"));
                self.drop_zones.push((row.rect, path.clone()));
                if row.clicked() {
                    actions.push(Action::Go(path.clone()));
                }
            }
            ui.add_space(10.0);
            ui.weak("DRIVES");
            for drive in &self.drives {
                let label = format!("🖴  {}", drive.path.display());
                let here = !self.tab.at_home && drive.path == self.tab.cwd;
                let row = ui.selectable_label(here, label);
                self.drop_zones.push((row.rect, drive.path.clone()));
                if row.clicked() {
                    actions.push(Action::Go(drive.path.clone()));
                }
            }
            ui.add_space(10.0);
            ui.weak("MORE");
            if ui.selectable_label(self.trash.is_some(), "🗑  Recycle Bin").clicked() {
                actions.push(Action::OpenTrash);
            }
            if ui.selectable_label(self.network.is_some(), "🌐  Network").clicked() {
                actions.push(Action::OpenNetwork);
            }
        });
    }

    fn dashboard(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Home").size(26.0).strong());
                ui.add_space(8.0);
                ui.weak(chrono::Local::now().format("%A, %B %-d").to_string());
            });

            section_title(ui, "DRIVES");
            if self.drives.is_empty() {
                ui.weak("Looking for drives…");
            }
            card_rows(ui, self.drives.len(), 230.0, |ui, i| {
                {
                    let drive = &self.drives[i];
                    let clicked = card(ui, ("drive", &drive.path), 230.0, |ui| {
                        plain(ui, egui::RichText::new(format!("🖴  {}", drive.path.display())).size(15.0).strong());
                        ui.add_space(4.0);
                        if drive.total > 0 {
                            let used = (drive.total - drive.free) as f32 / drive.total as f32;
                            // Warn with colour as a drive fills up.
                            let fill = if used > 0.9 {
                                egui::Color32::from_rgb(214, 69, 65)
                            } else if used > 0.75 {
                                egui::Color32::from_rgb(222, 160, 50)
                            } else {
                                egui::Color32::from_rgb(64, 140, 230)
                            };
                            ui.add(egui::ProgressBar::new(used).desired_height(8.0).fill(fill));
                            ui.add_space(2.0);
                            plain(
                                ui,
                                egui::RichText::new(format!(
                                    "{} free of {}  ·  {:.0}% used",
                                    human_size(drive.free),
                                    human_size(drive.total),
                                    used * 100.0
                                ))
                                .weak(),
                            );
                        } else {
                            plain(ui, egui::RichText::new("Size unknown").weak());
                        }
                    });
                    if clicked {
                        actions.push(Action::Go(drive.path.clone()));
                    }
                }
            });

            section_title(ui, "QUICK ACCESS");
            card_rows(ui, self.places.len(), 130.0, |ui, i| {
                {
                    let (name, path) = &self.places[i];
                    let clicked = card(ui, ("place", path), 130.0, |ui| {
                        plain(ui, egui::RichText::new(format!("📁  {name}")).strong());
                        let detail = match self.place_counts.get(i) {
                            Some(Some(1)) => "1 item".to_owned(),
                            Some(Some(n)) => format!("{n} items"),
                            Some(None) => "unavailable".to_owned(),
                            None => "…".to_owned(),
                        };
                        plain(ui, egui::RichText::new(detail).weak());
                    });
                    if clicked {
                        actions.push(Action::Go(path.clone()));
                    }
                }
            });

            ui.add_space(6.0);
            ui.columns(2, |cols| {
                let ui = &mut cols[0];
                section_title(ui, "RECENT FOLDERS");
                if self.recent_dirs.is_empty() {
                    ui.weak("Folders you open will show up here.");
                }
                for dir in &self.recent_dirs {
                    let name = dir
                        .file_name()
                        .map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned());
                    let parent = dir.parent().map(|p| p.display().to_string()).unwrap_or_default();
                    if list_row(ui, "📁", &name, &parent, &dir.display().to_string()) {
                        actions.push(Action::Go(dir.clone()));
                    }
                }

                let ui = &mut cols[1];
                section_title(ui, "RECENTLY CHANGED FILES");
                if self.recent_files.is_empty() {
                    ui.weak("Nothing recent in Desktop, Documents or Downloads.");
                }
                for file in &self.recent_files {
                    let detail = format!("{}  ·  {}", time_ago(file.modified), human_size(file.size));
                    if list_row(ui, "📄", &file.name, &detail, &file.path.display().to_string()) {
                        actions.push(Action::Go(file.path.clone()));
                    }
                }
            });
            ui.add_space(16.0);
        });
    }

    fn jobs_panel(&self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering::Relaxed;
        for job in &self.jobs {
            let p = &job.progress;
            let (done, total) = (p.done_bytes.load(Relaxed), p.total_bytes.load(Relaxed));
            ui.horizontal(|ui| {
                ui.label(&job.label);
                if total > 0 {
                    let bar = egui::ProgressBar::new(done as f32 / total as f32).desired_width(220.0).desired_height(10.0);
                    ui.add(bar);
                    ui.weak(format!("{} of {}", human_size(done), human_size(total)));
                } else {
                    ui.spinner();
                    ui.weak(format!("{} of {} items", p.done_items.load(Relaxed), job.items));
                }
                if let Ok(current) = p.current.lock() {
                    ui.weak(shorten(&current, 40));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if p.cancel.load(Relaxed) {
                        ui.weak("cancelling…");
                    } else if ui.button("Cancel").clicked() {
                        p.cancel.store(true, Relaxed);
                    }
                });
            });
        }
    }

    /// Ask what to do when pasted names already exist at the destination.
    fn conflict_dialog(&self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some((request, clashes)) = &self.conflict else { return };
        egui::Window::new("Some names already exist")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                let count = clashes.len();
                ui.label(format!(
                    "{count} of the {} item(s) you are {} already exist{} in:",
                    request.sources.len(),
                    if request.cut { "moving" } else { "copying" },
                    if count == 1 { "s" } else { "" },
                ));
                ui.weak(request.dest_dir.display().to_string());
                ui.add_space(6.0);
                for name in clashes.iter().take(6) {
                    ui.label(format!("•  {}", shorten(name, 60)));
                }
                if count > 6 {
                    ui.weak(format!("…and {} more", count - 6));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let mut choose = |ui: &mut egui::Ui, label: &str, hint: &str, choice| {
                        if ui.button(label).on_hover_text(hint).clicked() {
                            actions.push(Action::ResolveConflict(choice));
                        }
                    };
                    choose(ui, "Keep both", "Add the new ones as \"name (2)\"", Some(OnConflict::KeepBoth));
                    choose(ui, "Replace", "Overwrite the existing files; folders are merged", Some(OnConflict::Replace));
                    choose(ui, "Skip these", "Copy only the ones that don't clash", Some(OnConflict::Skip));
                    choose(ui, "Cancel", "Don't paste anything", None);
                });
            });
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.tab.at_home {
                ui.label("Home");
                if self.busy_ops > 0 {
                    ui.spinner();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(&self.status);
                });
                return;
            }
            let mut text = match &self.tab.search {
                Some(query) => format!("{} results for \"{query}\" in this folder and below", self.tab.view.len()),
                None => format!("{} items", self.tab.view.len()),
            };
            if self.tab.view.len() != self.tab.entries.len() {
                text += &format!(" (of {})", self.tab.entries.len());
            }
            if !self.tab.selected.is_empty() {
                let bytes: u64 = self
                    .tab
                    .selected
                    .iter()
                    .filter_map(|&i| self.tab.entries.get(i))
                    .filter(|e| !e.is_dir)
                    .map(|e| e.size)
                    .sum();
                text += &format!("   ·   {} selected", self.tab.selected.len());
                if bytes > 0 {
                    text += &format!(" ({})", human_size(bytes));
                }
            }
            ui.label(text);
            if self.tab.loading || self.busy_ops > 0 {
                ui.spinner();
            }
            if self.tab.loading {
                ui.weak(if self.tab.search.is_some() { "searching… (Esc to stop)" } else { "loading…" });
            } else if let Some(t) = self.tab.load_time {
                ui.weak(format!("listed in {:.1} ms", t.as_secs_f64() * 1000.0));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(&self.status);
            });
        });
    }

    fn tab_bar(&self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        egui::ScrollArea::horizontal().id_salt("tab_strip").show(ui, |ui| {
            ui.horizontal(|ui| {
                let closable = self.tabs.len() > 1;
                for i in 0..self.tabs.len() {
                    let is_active = i == self.active;
                    let fill = if is_active { ui.visuals().selection.bg_fill } else { ui.visuals().faint_bg_color };
                    egui::Frame::new()
                        .fill(fill)
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            let mut text = egui::RichText::new(self.tab_title(i));
                            if is_active {
                                text = text.color(ui.visuals().selection.stroke.color);
                            }
                            let label = ui
                                .add(egui::Button::new(text).frame(false))
                                .on_hover_text(format!("Ctrl+{} · middle-click to close", i + 1));
                            if label.clicked() {
                                actions.push(Action::SwitchTab(i));
                            }
                            if label.middle_clicked() {
                                actions.push(Action::CloseTab(i));
                            }
                            if closable
                                && ui.add(egui::Button::new("×").frame(false)).on_hover_text("Close tab (Ctrl+W)").clicked()
                            {
                                actions.push(Action::CloseTab(i));
                            }
                        });
                }
                if ui.button("+").on_hover_text("New tab (Ctrl+T)").clicked() {
                    actions.push(Action::NewTab(None));
                }
            });
        });
    }

    fn file_table(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        if let Some(err) = &self.tab.error {
            ui.colored_label(ui.visuals().error_fg_color, format!("Can't read this folder: {err}"));
        }

        let mods = ui.input(|i| i.modifiers);
        let mut table = TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click_and_drag())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::remainder().at_least(220.0).clip(true))
            .column(Column::initial(140.0).clip(true))
            .column(Column::initial(110.0).clip(true))
            .column(Column::initial(90.0).clip(true))
            .min_scrolled_height(0.0)
            // Each tab keeps its own scroll position.
            .id_salt(self.tab.id);
        if std::mem::take(&mut self.tab.reset_scroll) {
            table = table.vertical_scroll_offset(0.0);
        }
        if let Some(pos) = self.tab.pending_scroll.take() {
            table = table.scroll_to_row(pos, None);
        }

        let entries = &self.tab.entries;
        let view = &self.tab.view;
        let selected = &self.tab.selected;
        let rename = &mut self.tab.rename;
        let icons = &mut self.icons;
        let zones = &mut self.drop_zones;
        let has_clipboard = win::clipboard_has_files();
        let (sort_key, sort_asc) = self.sort;

        table
            .header(24.0, |mut header| {
                for (label, key) in [
                    ("Name", SortKey::Name),
                    ("Date modified", SortKey::Modified),
                    ("Type", SortKey::Type),
                    ("Size", SortKey::Size),
                ] {
                    header.col(|ui| {
                        let arrow = match (sort_key == key, sort_asc) {
                            (false, _) => "",
                            (true, true) => "  ⏶",
                            (true, false) => "  ⏷",
                        };
                        let text = egui::RichText::new(format!("{label}{arrow}")).strong();
                        if ui.add(egui::Button::new(text).frame(false)).clicked() {
                            actions.push(Action::SortBy(key));
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, view.len(), |mut row| {
                    let pos = row.index();
                    let idx = view[pos];
                    let e = &entries[idx];
                    let is_selected = selected.contains(&idx);
                    row.set_selected(is_selected);

                    row.col(|ui| {
                        // The real Windows icon once it has been fetched; a
                        // plain symbol until then.
                        match icons.get(icons::icon_key(e), &e.path, icons::ICON_PX, true) {
                            Some(icon) => {
                                let sized = egui::load::SizedTexture::new(icon.id(), [16.0, 16.0]);
                                ui.add(egui::Image::new(sized));
                            }
                            None => {
                                ui.label(if e.is_dir { "📁" } else { "📄" });
                            }
                        }
                        match rename.as_mut().filter(|r| r.idx == idx) {
                            Some(r) => rename_box(ui, r, f32::INFINITY, actions),
                            None => {
                                let mut text = egui::RichText::new(&e.name);
                                if e.hidden {
                                    text = text.weak();
                                }
                                ui.add(egui::Label::new(text).selectable(false).truncate());
                                if !e.found_in.is_empty() {
                                    let place = egui::RichText::new(&e.found_in).small().weak();
                                    ui.add(egui::Label::new(place).selectable(false).truncate());
                                }
                            }
                        }
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(format_time(e.modified)).selectable(false));
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(type_label(e)).selectable(false).truncate());
                    });
                    row.col(|ui| {
                        if !e.is_dir {
                            ui.add(egui::Label::new(human_size(e.size)).selectable(false));
                        }
                    });

                    let resp = row.response();
                    entry_interactions(&resp, e, idx, pos, is_selected, mods, has_clipboard, actions, zones);
                });
            });

        // Empty space under the list.
        let rest = ui.available_rect_before_wrap();
        let bg = ui.interact(rest, ui.id().with("list_background"), egui::Sense::click());
        background_interactions(&bg, has_clipboard, actions);
    }

    /// The same folder as large tiles with thumbnails.
    fn file_grid(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        if let Some(err) = &self.tab.error {
            ui.colored_label(ui.visuals().error_fg_color, format!("Can't read this folder: {err}"));
        }
        const CELL: egui::Vec2 = egui::vec2(116.0, 124.0);
        const PICTURE: f32 = 84.0;

        let mods = ui.input(|i| i.modifiers);
        let cols = ((ui.available_width() / CELL.x).floor() as usize).max(1);
        self.grid_cols = cols;
        let count = self.tab.view.len();
        let rows = count.div_ceil(cols);

        let mut area = egui::ScrollArea::vertical().id_salt(("grid", self.tab.id)).auto_shrink(false);
        if std::mem::take(&mut self.tab.reset_scroll) {
            area = area.vertical_scroll_offset(0.0);
        }
        let scroll_to = self.tab.pending_scroll.take();

        let entries = &self.tab.entries;
        let view = &self.tab.view;
        let selected = &self.tab.selected;
        let rename = &mut self.tab.rename;
        let icons = &mut self.icons;
        let zones = &mut self.drop_zones;
        let has_clipboard = win::clipboard_has_files();

        area.show_viewport(ui, |ui, viewport| {
            // Reserve the full height, but only build the tiles in view.
            ui.set_height(rows as f32 * CELL.y);
            ui.set_width(ui.available_width());
            let origin = ui.max_rect().min;
            let cell_rect = |pos: usize| {
                let (row, col) = (pos / cols, pos % cols);
                egui::Rect::from_min_size(origin + egui::vec2(col as f32 * CELL.x, row as f32 * CELL.y), CELL)
            };
            if let Some(pos) = scroll_to.filter(|&p| p < count) {
                ui.scroll_to_rect(cell_rect(pos), None);
            }

            let bg = ui.interact(
                viewport.translate(origin.to_vec2()),
                ui.id().with("grid_background"),
                egui::Sense::click(),
            );
            background_interactions(&bg, has_clipboard, actions);

            let first_row = (viewport.min.y / CELL.y).floor().max(0.0) as usize;
            let last_row = ((viewport.max.y / CELL.y).ceil().max(0.0) as usize).min(rows);
            for pos in (first_row * cols)..(last_row * cols).min(count) {
                let idx = view[pos];
                let e = &entries[idx];
                let is_selected = selected.contains(&idx);
                let rect = cell_rect(pos);
                let resp = ui.interact(rect, ui.id().with(("cell", idx)), egui::Sense::click_and_drag());

                if is_selected {
                    ui.painter().rect_filled(rect.shrink(2.0), 6.0, ui.visuals().selection.bg_fill);
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect.shrink(2.0), 6.0, ui.visuals().faint_bg_color);
                }

                // Picture: a thumbnail of the contents where Windows can make
                // one, otherwise the file's icon.
                let picture_box =
                    egui::Rect::from_center_size(rect.center_top() + egui::vec2(0.0, 8.0 + PICTURE / 2.0), egui::Vec2::splat(PICTURE));
                match icons.get(icons::thumb_key(e), &e.path, icons::THUMB_PX, false) {
                    Some(picture) => {
                        let size = picture.size_vec2();
                        let fit = size * (PICTURE / size.x.max(size.y)).min(1.0);
                        let sized = egui::load::SizedTexture::new(picture.id(), fit);
                        egui::Image::new(sized).paint_at(ui, egui::Rect::from_center_size(picture_box.center(), fit));
                    }
                    None => {
                        ui.painter().text(
                            picture_box.center(),
                            egui::Align2::CENTER_CENTER,
                            if e.is_dir { "📁" } else { "📄" },
                            egui::FontId::proportional(40.0),
                            ui.visuals().weak_text_color(),
                        );
                    }
                }

                let name_rect = egui::Rect::from_min_max(
                    egui::pos2(rect.min.x + 4.0, picture_box.max.y + 4.0),
                    egui::pos2(rect.max.x - 4.0, rect.max.y - 4.0),
                );
                match rename.as_mut().filter(|r| r.idx == idx) {
                    Some(r) => {
                        ui.scope_builder(egui::UiBuilder::new().max_rect(name_rect), |ui| {
                            rename_box(ui, r, name_rect.width(), actions);
                        });
                    }
                    None => {
                        let mut text = egui::RichText::new(&e.name);
                        if is_selected {
                            text = text.color(ui.visuals().selection.stroke.color);
                        } else if e.hidden {
                            text = text.weak();
                        }
                        ui.put(name_rect, egui::Label::new(text).selectable(false).truncate())
                            .on_hover_text(&e.name);
                    }
                }

                entry_interactions(&resp, e, idx, pos, is_selected, mods, has_clipboard, actions, zones);
            }
        });
    }

    /// Outline the folder a drag is currently over, so it is clear where the
    /// files will land. The mouse position comes from Windows, because the UI
    /// library gets no mouse movement while a file drag is in progress.
    fn drop_highlight(&self, ctx: &egui::Context) {
        if ctx.input(|i| i.raw.hovered_files.is_empty()) {
            return;
        }
        ctx.request_repaint();
        let Some(cursor) = self.cursor_pos(ctx) else { return };
        if let Some((rect, _)) = self.drop_zones.iter().find(|(rect, _)| rect.contains(cursor)) {
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop_target")));
            let stroke = egui::Stroke::new(2.0, ctx.global_style().visuals.selection.bg_fill);
            painter.rect_stroke(*rect, 4.0, stroke, egui::StrokeKind::Inside);
        }
    }

    fn cursor_pos(&self, ctx: &egui::Context) -> Option<egui::Pos2> {
        let (x, y) = shell::cursor_in_window(self.hwnd)?;
        Some(egui::pos2(x, y) / ctx.pixels_per_point())
    }

    /// The Recycle Bin as a window: what is in it, restore, delete for good.
    fn trash_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(bin) = &mut self.trash else { return };
        let mut open = true;
        egui::Window::new("Recycle Bin").open(&mut open).default_size([640.0, 420.0]).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let picked = bin.selected.len();
                if ui.add_enabled(picked > 0, egui::Button::new(format!("Restore ({picked})"))).clicked() {
                    actions.push(Action::TrashRestore);
                }
                if ui.add_enabled(picked > 0, egui::Button::new("Delete forever…")).clicked() {
                    bin.confirm = Some(false);
                }
                if ui.add_enabled(!bin.items.is_empty(), egui::Button::new("Empty Recycle Bin…")).clicked() {
                    bin.confirm = Some(true);
                }
                if ui.button("Refresh").clicked() {
                    actions.push(Action::OpenTrash);
                }
                if bin.loading {
                    ui.spinner();
                }
            });
            if let Some(everything) = bin.confirm {
                let count = if everything { bin.items.len() } else { bin.selected.len() };
                ui.horizontal(|ui| {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("Permanently delete {count} item(s)? This cannot be undone."),
                    );
                    if ui.button("Delete forever").clicked() {
                        actions.push(Action::TrashPurge(everything));
                        bin.confirm = None;
                    }
                    if ui.button("Keep").clicked() {
                        bin.confirm = None;
                    }
                });
            }
            ui.separator();
            if bin.items.is_empty() && !bin.loading {
                ui.weak("The Recycle Bin is empty.");
            }
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, 20.0, bin.items.len(), |ui, range| {
                for i in range {
                    let item = &bin.items[i];
                    ui.horizontal(|ui| {
                        let mut on = bin.selected.contains(&i);
                        if ui.checkbox(&mut on, shorten(&item.name.to_string_lossy(), 44)).changed() {
                            if on {
                                bin.selected.insert(i);
                            } else {
                                bin.selected.remove(&i);
                            }
                        }
                        let deleted = UNIX_EPOCH + Duration::from_secs(item.time_deleted.max(0) as u64);
                        ui.weak(format!(
                            "{}  ·  from {}",
                            format_time(Some(deleted)),
                            shorten(&item.original_parent.display().to_string(), 50)
                        ));
                    });
                }
            });
        });
        if !open {
            self.trash = None;
        }
    }

    /// Computers and shared folders found on the local network.
    fn network_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(net) = &mut self.network else { return };
        let mut open = true;
        let mut ask_shares = None;
        egui::Window::new("Network").open(&mut open).default_size([420.0, 360.0]).show(ctx, |ui| {
            ui.weak("You can also type a path such as \\\\server\\share in the address bar.");
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match &net.servers {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Looking for computers… this can take a while.");
                    });
                }
                Some(servers) if servers.is_empty() => {
                    ui.label("No computers found. Network discovery may be turned off in Windows.");
                }
                Some(servers) => {
                    for server in servers {
                        let is_open = net.open_server.as_deref() == Some(server.as_str());
                        if ui.selectable_label(is_open, format!("🖥  {server}")).clicked() {
                            ask_shares = Some(server.clone());
                        }
                        if is_open {
                            ui.indent(server, |ui| match &net.shares {
                                None => {
                                    ui.spinner();
                                }
                                Some(shares) if shares.is_empty() => {
                                    ui.weak("No shared folders visible.");
                                }
                                Some(shares) => {
                                    for share in shares {
                                        if ui.selectable_label(false, format!("📁  {share}")).clicked() {
                                            actions.push(Action::Go(PathBuf::from(share)));
                                        }
                                    }
                                }
                            });
                        }
                    }
                }
            });
        });
        if let Some(server) = ask_shares {
            net.open_server = Some(server.clone());
            net.shares = None;
            fsops::spawn_network_scan(Some(server), self.tx.clone(), ctx.clone());
        }
        if !open {
            self.network = None;
        }
    }
}

/// The text box used while renaming, in the list or the grid.
fn rename_box(ui: &mut egui::Ui, rename: &mut Rename, width: f32, actions: &mut Vec<Action>) {
    let edit = ui.add(egui::TextEdit::singleline(&mut rename.text).desired_width(width));
    if rename.focus {
        edit.request_focus();
        rename.focus = false;
    } else if edit.lost_focus() {
        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            actions.push(Action::CommitRename);
        } else {
            actions.push(Action::CancelRename);
        }
    }
}

/// Clicks, drags and the right-click menu for one entry, shared by the list
/// and the grid. Folders are also noted as places a drag can be dropped.
#[allow(clippy::too_many_arguments)]
fn entry_interactions(
    resp: &egui::Response,
    e: &Entry,
    idx: usize,
    pos: usize,
    is_selected: bool,
    mods: egui::Modifiers,
    has_clipboard: bool,
    actions: &mut Vec<Action>,
    zones: &mut Vec<(egui::Rect, PathBuf)>,
) {
    if e.is_dir {
        zones.push((resp.rect, e.path.clone()));
    }
    if resp.double_clicked() {
        actions.push(Action::Open(idx));
    } else if resp.clicked() {
        actions.push(Action::Click(pos, mods));
    }
    if resp.secondary_clicked() && !is_selected {
        actions.push(Action::SelectOnly(pos));
    }
    if resp.middle_clicked() && e.is_dir {
        actions.push(Action::BackgroundTab(e.path.clone()));
    }
    if resp.drag_started_by(egui::PointerButton::Primary) {
        // Dragging something that isn't selected drags just that item.
        if !is_selected {
            actions.push(Action::SelectOnly(pos));
        }
        actions.push(Action::DragOut);
    }
    resp.context_menu(|ui| {
        let mut pick = |ui: &mut egui::Ui, label: &str, action: Action| {
            if ui.button(label).clicked() {
                actions.push(action);
                ui.close();
            }
        };
        pick(ui, "Open", Action::OpenSelected);
        if e.is_dir {
            pick(ui, "Open in new tab", Action::OpenInNewTabs);
        } else {
            pick(ui, "Open with…", Action::OpenWith);
        }
        ui.separator();
        pick(ui, "Cut", Action::Cut);
        pick(ui, "Copy", Action::Copy);
        if has_clipboard {
            pick(ui, "Paste here", Action::Paste);
        }
        ui.separator();
        pick(ui, "Rename", Action::StartRename);
        pick(ui, "Delete (Recycle Bin)", Action::Delete);
        ui.separator();
        pick(ui, "Copy path", Action::CopyPath);
        pick(ui, "Properties", Action::Properties(false));
        pick(ui, "Show in Windows Explorer", Action::Reveal);
        ui.separator();
        // Loads other programs' menu entries (7-Zip, Send to, ...), which is
        // what makes Explorer's own menu slow, so only on request.
        pick(ui, "More options… (Windows menu)", Action::ShellMenu(false));
    });
}

/// Clicks and the right-click menu on the empty part of a folder view.
fn background_interactions(bg: &egui::Response, has_clipboard: bool, actions: &mut Vec<Action>) {
    if bg.clicked() {
        actions.push(Action::ClearSelection);
    }
    bg.context_menu(|ui| {
        let mut pick = |ui: &mut egui::Ui, label: &str, action: Action| {
            if ui.button(label).clicked() {
                actions.push(action);
                ui.close();
            }
        };
        pick(ui, "New folder", Action::NewFolder);
        if has_clipboard {
            pick(ui, "Paste", Action::Paste);
        }
        pick(ui, "Refresh", Action::Refresh);
        pick(ui, "Copy folder path", Action::CopyPath);
        pick(ui, "Properties", Action::Properties(true));
        ui.separator();
        pick(ui, "More options… (Windows menu)", Action::ShellMenu(true));
    });
}

impl eframe::App for App {
    /// After a file drag, Windows swallowed the mouse-button release. Tell the
    /// UI library the button is up, or it would think a drag is still going.
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if let Some(pos) = self.release_pointer.take() {
            raw_input.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.hwnd == 0 {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = frame.window_handle()
                && let RawWindowHandle::Win32(window) = handle.as_raw()
            {
                self.hwnd = window.hwnd.get();
            }
        }
        self.drop_zones.clear();
        self.poll(&ctx);

        let mut actions = Vec::new();
        self.keyboard(&ctx, &mut actions);

        egui::Panel::top("tabs").show(ui, |ui| {
            ui.add_space(4.0);
            self.tab_bar(ui, &mut actions);
            ui.add_space(2.0);
        });
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            self.toolbar(ui, &mut actions);
            ui.add_space(4.0);
        });
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if !self.jobs.is_empty() {
            egui::Panel::bottom("jobs").show(ui, |ui| self.jobs_panel(ui));
            // Keep the bars moving while nothing else is causing redraws.
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.conflict_dialog(&ctx, &mut actions);

        // Files dragged in from Explorer or another program.
        let dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !dropped.is_empty() {
            actions.push(Action::DropIn(dropped));
        }
        egui::Panel::left("sidebar")
            .default_size(170.0)
            .show(ui, |ui| self.sidebar(ui, &mut actions));
        egui::CentralPanel::default().show(ui, |ui| {
            if self.tab.at_home {
                self.dashboard(ui, &mut actions);
            } else if self.grid_view {
                self.file_grid(ui, &mut actions);
            } else {
                self.file_table(ui, &mut actions);
            }
        });
        self.trash_window(&ctx, &mut actions);
        self.network_window(&ctx, &mut actions);
        self.drop_highlight(&ctx);

        // Actions change state after this frame was drawn, so draw another one
        // right away; otherwise the result only shows on the next input.
        if !actions.is_empty() {
            ctx.request_repaint();
        }
        for action in actions {
            self.apply(action, &ctx);
        }
    }
}

// ---- dashboard building blocks ------------------------------------------

/// Text that doesn't swallow clicks, so the card or row under it gets them.
fn plain(ui: &mut egui::Ui, text: egui::RichText) {
    ui.add(egui::Label::new(text).selectable(false).truncate());
}

fn section_title(ui: &mut egui::Ui, title: &str) {
    ui.add_space(18.0);
    ui.label(egui::RichText::new(title).small().weak());
    ui.add_space(4.0);
}

/// A clickable panel of fixed width. Returns true when clicked.
fn card(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, width: f32, add: impl FnOnce(&mut egui::Ui)) -> bool {
    let frame = egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(8.0)
        .inner_margin(egui::Margin::same(12));
    let rect = frame
        .show(ui, |ui| {
            ui.set_width(width);
            ui.vertical(add);
        })
        .response
        .rect;
    let resp = ui.interact(rect, ui.id().with(id), egui::Sense::click());
    if resp.hovered() {
        let stroke = egui::Stroke::new(1.5, ui.visuals().selection.bg_fill);
        ui.painter().rect_stroke(rect, 8.0, stroke, egui::StrokeKind::Inside);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// Lay out `count` cards of the given inner width in as many rows as needed
/// for the space available, so they wrap instead of running off the edge.
fn card_rows(ui: &mut egui::Ui, count: usize, card_width: f32, mut add: impl FnMut(&mut egui::Ui, usize)) {
    const GAP: f32 = 10.0;
    let outer = card_width + 26.0; // inner margin and border on both sides
    let per_row = (((ui.available_width() + GAP) / (outer + GAP)).floor() as usize).max(1);
    let mut i = 0;
    while i < count {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for j in i..(i + per_row).min(count) {
                add(ui, j);
            }
        });
        ui.add_space(GAP - ui.spacing().item_spacing.y);
        i += per_row;
    }
}

/// Shorten a long name in the middle, keeping the start and the extension.
fn shorten(name: &str, max: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= max {
        return name.to_owned();
    }
    let tail = 10.min(max / 3);
    let head = max - tail - 1;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// One line in a dashboard list: a clickable name plus a quiet detail.
fn list_row(ui: &mut egui::Ui, icon: &str, title: &str, detail: &str, hover: &str) -> bool {
    let title = &shorten(title, 38);
    ui.horizontal(|ui| {
        let clicked = ui.selectable_label(false, format!("{icon}  {title}")).on_hover_text(hover).clicked();
        plain(ui, egui::RichText::new(detail).small().weak());
        clicked
    })
    .inner
}

fn time_ago(time: SystemTime) -> String {
    let secs = SystemTime::now().duration_since(time).map_or(0, |d| d.as_secs());
    match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        86_400..604_800 => format!("{} d ago", secs / 86_400),
        _ => format_time(Some(time)),
    }
}

// ---- formatting helpers -------------------------------------------------

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn format_time(time: Option<SystemTime>) -> String {
    match time {
        Some(t) => chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

fn type_label(e: &Entry) -> String {
    if e.is_dir {
        "Folder".to_owned()
    } else if e.ext.is_empty() {
        "File".to_owned()
    } else {
        format!("{} file", e.ext.to_uppercase())
    }
}
