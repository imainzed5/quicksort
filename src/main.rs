// QuickSort: a small, fast file manager.
//
// Design rule: the UI thread never touches the disk for anything that can
// block. Folder listings, drive detection, copy/move/delete, renames and
// even the clipboard all run on worker threads and report back over a
// channel, and the file list only draws the rows that are actually visible.
//
// This file holds the app's state and the plumbing: tabs, the two panes,
// navigation, and receiving results from the workers. What the user sees
// is in `views` and `dialogs`, what they press in `input`, and what those
// presses do in `actions`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod archive;
mod dialogs;
mod filemanager;
mod frame;
mod home;
mod fsops;
mod handoff;
mod icons;
mod input;
mod list;
mod pages;
mod quicklook;
mod settings;
mod shell;
mod theme;
mod transfer;
mod update;
mod util;
mod views;
mod watch;
mod win;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use eframe::egui;

use actions::Action;
use fsops::{DriveInfo, Entry, Msg, PathKind, RecentFile, UndoOp};
use settings::{SavedTab, Settings, TabView};
use transfer::{Failure, OnConflict, PasteRequest, Progress, Work};

fn main() -> eframe::Result {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == filemanager::GIVE_BACK) {
        filemanager::give_back();
        return Ok(());
    }
    let path = handoff::path_given(std::env::args_os().skip(1));
    let first = match handoff::start(path.as_deref()) {
        handoff::Start::HandedOver => return Ok(()),
        handoff::Start::First => true,
        handoff::Start::Extra => false,
    };
    // The one thing read before the window exists: its size has to be known.
    let saved = Settings::load();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([saved.width, saved.height])
            .with_min_inner_size([600.0, 300.0])
            .with_maximized(saved.maximized)
            .with_title("QuickSort")
            // An empty icon keeps eframe from putting its own egui logo on the
            // window; the app's icon comes from the exe (win::set_window_icon).
            .with_icon(egui::IconData::default()),
        ..Default::default()
    };
    eframe::run_native("QuickSort", options, Box::new(move |cc| Ok(Box::new(App::new(cc, saved, path, first)))))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Modified,
    Type,
    Size,
}

impl SortKey {
    const ALL: [Self; 4] = [Self::Name, Self::Modified, Self::Type, Self::Size];

    fn index(self) -> u8 {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(0) as u8
    }
}

/// What a tab shows: a folder, or one of the app's own pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Folder,
    Home,
    Bin,
    Network,
}

/// Where a tab is, as its history, the closed tabs and the settings keep it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Place {
    Folder(PathBuf),
    Home,
    Bin,
    Network,
}

impl Place {
    fn page(&self) -> Page {
        match self {
            Place::Folder(_) => Page::Folder,
            Place::Home => Page::Home,
            Place::Bin => Page::Bin,
            Place::Network => Page::Network,
        }
    }

    /// The name a tab or a pane shows for one of the app's own pages.
    pub(crate) fn page_title(page: Page) -> &'static str {
        match page {
            Page::Folder => "",
            Page::Home => "Home",
            Page::Bin => "Recycle Bin",
            Page::Network => "Network",
        }
    }
}

/// The Recycle Bin page's contents and what is picked in it. One for the
/// whole window: every tab that shows the bin shows the same one.
pub(crate) struct TrashBin {
    pub(crate) items: Vec<fsops::BinItem>,
    /// Picked items, by their id in the bin (it survives a re-sort).
    pub(crate) selected: HashSet<std::ffi::OsString>,
    /// Where a Shift-click range starts, as a row in the current order.
    pub(crate) anchor: Option<usize>,
    /// Column it is sorted by (see `pages::BIN_LABELS`) and whether rising.
    pub(crate) sort: (usize, bool),
    pub(crate) loading: bool,
    /// A "delete forever" waiting for a yes: Some(true) = empty the whole bin.
    pub(crate) confirm: Option<bool>,
}

/// The Network page: computers found, and the shares of the one opened.
pub(crate) struct NetworkView {
    /// None while still looking.
    pub(crate) servers: Option<Vec<String>>,
    pub(crate) open_server: Option<String>,
    pub(crate) shares: Option<Vec<String>>,
}

/// A copy, move, zip or unzip that is waiting in the queue or running.
struct Job {
    id: u64,
    label: String,
    items: u64,
    progress: Arc<Progress>,
    /// When the speed was last worked out, and how many bytes were done then.
    sampled: (Instant, u64),
    /// Bytes per second, smoothed so the figure doesn't jump about.
    speed: f64,
}

struct Rename {
    idx: usize,
    text: String,
    focus: bool,
}

/// A paste waiting for the user to say what to do about name clashes.
struct Conflict {
    request: PasteRequest,
    clashes: Vec<String>,
    /// An answer for one name on its own; `None` = whatever button is pressed
    /// for the rest.
    choices: Vec<Option<OnConflict>>,
}

/// Items to delete for good, once the user says yes.
struct ConfirmDelete {
    paths: Vec<PathBuf>,
    /// Set when they were meant for the Recycle Bin, but these of them are
    /// where there is none. Only these are deleted for good; the rest still
    /// go to the bin.
    no_bin: Option<Vec<PathBuf>>,
}

/// Everything that went wrong in the last job, with a way to try again.
struct Report {
    title: String,
    failures: Vec<Failure>,
    retry: Option<PasteRequest>,
}

/// The "rename several at once" window.
struct BatchRename {
    /// Each item's path, current name and whether it is a folder.
    items: Vec<(PathBuf, String, bool)>,
    find: String,
    replace: String,
    /// The new name without its extension: `{name}` is the current name
    /// (after find and replace), `{n}` a running number.
    pattern: String,
    start: u32,
}

impl BatchRename {
    fn new(items: Vec<(PathBuf, String, bool)>) -> Self {
        Self { items, find: String::new(), replace: String::new(), pattern: "{name}".to_owned(), start: 1 }
    }

    /// What item `index` would be called. A file keeps its extension.
    fn new_name(&self, index: usize) -> String {
        let (_, name, is_dir) = &self.items[index];
        let (stem, ext) = match name.rfind('.') {
            Some(dot) if !*is_dir && dot > 0 => name.split_at(dot),
            _ => (name.as_str(), ""),
        };
        let stem = if self.find.is_empty() { stem.to_owned() } else { stem.replace(&self.find, &self.replace) };
        // Pad the numbers to the same width so the results sort in order.
        let last = self.start as usize + self.items.len().saturating_sub(1);
        let width = last.to_string().len();
        let number = format!("{:0width$}", self.start as usize + index);
        format!("{}{ext}", self.pattern.replace("{name}", &stem).replace("{n}", &number))
    }

    /// The renames to carry out, or why they can't be.
    fn plan(&self) -> Result<Vec<(PathBuf, PathBuf)>, String> {
        let mut seen = HashSet::new();
        let mut pairs = Vec::new();
        for (index, (path, name, _)) in self.items.iter().enumerate() {
            let new_name = self.new_name(index);
            util::validate_name(&new_name).map_err(|e| format!("\"{new_name}\": {e}"))?;
            let folder = path.parent().unwrap_or(Path::new(""));
            if !seen.insert((folder.to_path_buf(), new_name.to_lowercase())) {
                return Err(format!("Two items would both be called \"{new_name}\""));
            }
            if new_name != *name {
                pairs.push((path.clone(), folder.join(&new_name)));
            }
        }
        if pairs.is_empty() {
            return Err("Nothing would change".to_owned());
        }
        Ok(pairs)
    }
}

/// Folder suggestions under the address bar while a path is being typed.
#[derive(Default)]
struct Suggest {
    /// Number of the newest request; older answers are ignored.
    request: u64,
    items: Vec<PathBuf>,
    /// The one picked with the arrow keys.
    picked: Option<usize>,
    /// Where the list was drawn last frame, to tell a click on it from a
    /// click elsewhere.
    rect: Option<egui::Rect>,
}

/// Everything that belongs to one tab: where it is, where it has been, and
/// the listing and selection it is showing.
struct Tab {
    /// Stable identity, so each tab keeps its own scroll position.
    id: u64,
    /// What it shows. `cwd` is kept while a page is showing, so the folder
    /// is still known (and is where a new folder would go) on the way back.
    page: Page,
    cwd: PathBuf,
    /// Visited places, oldest first.
    history: Vec<Place>,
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
    /// Something to mention about the listing (search cut short and the like).
    note: Option<String>,
    /// Id of the listing this tab is waiting for or showing.
    generation: u64,
    /// The listing its worker should still be producing. A worker whose id
    /// no longer matches stops by itself.
    live: Arc<AtomicU64>,

    path_edit: String,
    filter: String,
    rename: Option<Rename>,
    /// Set while the list shows search results from `cwd` and below.
    search: Option<String>,

    /// The folder must be listed (again) when this tab is next shown: it was
    /// opened in the background, was mid-load, or files changed meanwhile.
    needs_reload: bool,
    /// The folder changed while it was being listed; list it once more.
    reload_again: bool,
    /// How it sorts (key, rising) and whether it shows thumbnails: each
    /// tab its own, as in Finder.
    sort: (SortKey, bool),
    grid: bool,
    /// Sort and hidden-file settings its `view` was built with.
    view_stamp: (SortKey, bool, bool),
    /// When `view` was last sorted, and whether entries have arrived since.
    sorted_at: Instant,
    view_stale: bool,
    /// Things to select again once a refresh has finished (and, for those
    /// inside opened-up folders, once those folders are read again).
    reselect: Vec<PathBuf>,
    /// A newly made item to start renaming once it shows up in the list.
    rename_after_load: Option<String>,
    /// Folders opened up in the list (their triangle clicked), so that what
    /// is inside shows indented under them.
    expanded: HashSet<PathBuf>,
    /// Folders whose contents this listing has asked a worker for (asked
    /// once per listing; a refresh starts over).
    requested: HashSet<PathBuf>,
    /// A refresh being read while the listing on screen stays; it takes the
    /// listing's place in one go once complete (see `finish_refresh`).
    refresh: Option<Refresh>,
}

/// A refresh on its way.
struct Refresh {
    /// What has been read so far.
    entries: Vec<Entry>,
    /// Once the folder itself has been read: the folders opened up in it
    /// that are still being read again.
    awaiting: Option<HashSet<PathBuf>>,
    error: Option<String>,
    note: Option<String>,
}

impl Tab {
    /// A tab at `location`. Nothing is listed until it is shown.
    fn new(id: u64, location: Place, home_dir: &Path) -> Self {
        Self {
            id,
            page: location.page(),
            cwd: match &location {
                Place::Folder(path) => path.clone(),
                _ => home_dir.to_path_buf(),
            },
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
            note: None,
            generation: 0,
            live: Arc::new(AtomicU64::new(0)),
            path_edit: String::new(),
            filter: String::new(),
            rename: None,
            search: None,
            needs_reload: true,
            reload_again: false,
            sort: (SortKey::Name, true),
            grid: false,
            view_stamp: (SortKey::Name, true, false),
            sorted_at: Instant::now(),
            view_stale: false,
            reselect: Vec::new(),
            rename_after_load: None,
            expanded: HashSet::new(),
            requested: HashSet::new(),
            refresh: None,
        }
    }

    /// The tab as the settings file keeps it.
    fn saved(&self) -> SavedTab {
        let view = TabView { sort_key: self.sort.0.index(), sort_asc: self.sort.1, grid: self.grid };
        (self.location(), Some(view))
    }

    /// Sort and show like `view`.
    fn with_view(mut self, view: TabView) -> Self {
        self.sort = (SortKey::ALL[view.sort_key as usize % 4], view.sort_asc);
        self.grid = view.grid;
        self
    }

    fn location(&self) -> Place {
        match self.page {
            Page::Folder => Place::Folder(self.cwd.clone()),
            Page::Home => Place::Home,
            Page::Bin => Place::Bin,
            Page::Network => Place::Network,
        }
    }

    fn in_folder(&self) -> bool {
        self.page == Page::Folder
    }

    /// The folder it shows, if it is showing one.
    fn folder(&self) -> Option<PathBuf> {
        self.in_folder().then(|| self.cwd.clone())
    }

    fn title(&self) -> String {
        if !self.in_folder() {
            return Place::page_title(self.page).to_owned();
        }
        // A drive root has no file name; show "C:\" itself.
        let name = self
            .cwd
            .file_name()
            .map_or_else(|| self.cwd.display().to_string(), |n| n.to_string_lossy().into_owned());
        util::shorten(&name, 40)
    }

    /// Stop whatever listing is still running for this tab.
    fn stop_listing(&self) {
        self.live.store(u64::MAX, Ordering::Relaxed);
    }

    /// Whether to show that the folder is being read. A refresh happens
    /// behind the listing on screen, and says so only if it takes a while.
    fn shows_loading(&self) -> bool {
        self.loading && (self.refresh.is_none() || self.load_started.elapsed() >= QUIET_REFRESH)
    }
}

/// Parts of the window that act as its title bar this frame, collected while
/// drawing and handed to `frame` afterwards.
#[derive(Default)]
struct Caption {
    drag: Vec<egui::Rect>,
    /// Buttons and fields inside `drag` that must stay clickable.
    holes: Vec<egui::Rect>,
    max_button: Option<egui::Rect>,
}

/// While a big folder is still streaming in, its rows are sorted at most
/// this often rather than once for every batch that arrives.
const SORT_PAUSE: Duration = Duration::from_millis(150);

/// A refresh shorter than this goes unmentioned in the status bar.
const QUIET_REFRESH: Duration = Duration::from_millis(500);

/// Closing the window while something is still being copied.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Closing {
    No,
    /// The user is being asked whether to stop it.
    Asked,
    /// It is being stopped (or is about to finish); then the window closes.
    Stopping,
    /// Close without waiting any longer.
    Now,
}

struct App {
    /// The tab in the pane being worked in. Normally that is the left pane's
    /// active tab; `tabs[active]` is only a placeholder while it is here (see
    /// `switch_tab`). While the right pane is being drawn or acted on it is
    /// that pane's tab instead (see `in_pane`).
    tab: Tab,
    tabs: Vec<Tab>,
    active: usize,
    next_tab_id: u64,
    home_dir: PathBuf,
    /// Recently closed tabs, for "reopen closed tab".
    closed_tabs: Vec<Place>,

    /// The second pane's tab while the window is split in two.
    pane2: Option<Tab>,
    /// Which pane the keyboard, the toolbar and the sidebar act on.
    focus_right: bool,
    /// True while `tab` and `pane2` are swapped (see `in_pane`).
    in_right: bool,
    /// Where the two panes were drawn last frame.
    pane_rects: [egui::Rect; 2],

    /// Counter handing out listing ids.
    gen_counter: u64,

    show_hidden: bool,
    grid_cols: usize,
    /// Share of the list's width for Name, Date Modified, Size and Kind.
    columns: [f32; 4],
    /// 0 = follow Windows, 1 = light, 2 = dark.
    theme: u8,
    preview: bool,
    folder_sizes: bool,

    /// Deletes, renames and undos in flight (no progress to show, only a spinner).
    busy_ops: usize,
    /// Copies and moves queued or in flight, drawn as progress bars.
    jobs: Vec<Job>,
    next_job_id: u64,
    closing: Closing,
    queue: transfer::Queue,
    /// Pastes waiting for an answer about name clashes, asked one at a time.
    conflicts: VecDeque<Conflict>,
    /// A move of files cut to the clipboard that has been started and not
    /// finished yet: its job and its files (see `PasteRequest::from_clipboard`).
    clipboard_move: Option<(u64, Vec<PathBuf>)>,
    report: Option<Report>,
    /// Things Ctrl+Z can take back, newest last.
    undo: Vec<UndoOp>,
    /// A permanent delete waiting for a yes.
    confirm_delete: Option<ConfirmDelete>,
    batch: Option<BatchRename>,
    /// Whether Ctrl+V was already down last frame (so one press pastes once).
    paste_key_was_down: bool,
    /// The clipboard's change counter when it was last looked at, and
    /// whether it held files then.
    clipboard: (u32, bool),

    /// Our window, as Windows knows it (0 until the first frame).
    hwnd: isize,
    /// Use the standard Windows title bar instead of our own.
    native_frame: bool,
    caption: Caption,
    /// Whether the window border was last made dark (None = not yet set).
    frame_dark: Option<bool>,
    /// The list of transfers under the progress ring is open, and where the
    /// ring was drawn this frame.
    jobs_open: bool,
    jobs_anchor: Option<egui::Rect>,
    icons: icons::IconCache,
    /// Folders on screen this frame that a drag can be dropped on.
    drop_zones: Vec<(egui::Rect, PathBuf)>,
    /// What we last dragged out ourselves, when the drag ended and which tab
    /// it came from, to tell our own files coming back from files dropped by
    /// another program.
    own_drag: Option<(Vec<PathBuf>, Instant, u64)>,
    /// After a drag the mouse button was released without the UI library
    /// seeing it; tell it on the next frame (see `raw_input_hook`).
    release_pointer: Option<egui::Pos2>,
    watched: watch::Watched,
    trash: Option<TrashBin>,
    network: Option<NetworkView>,
    status: String,
    /// Check for new versions by itself, when it last did, and how that is
    /// going (see `update`).
    auto_update: bool,
    update_checked: i64,
    update: update::State,
    /// Whether folders anywhere in Windows open here (`None` until looked
    /// up), and whether the user is being asked about it.
    file_manager: Option<filemanager::State>,
    asking_file_manager: bool,

    /// The address bar is a text box right now rather than breadcrumbs.
    addr_editing: bool,
    addr_focus: bool,
    suggest: Suggest,
    /// Letters typed over the list to jump to a name, and when the last one came.
    typeahead: (String, Instant),

    /// The text file shown in the preview pane (None inside = not text).
    preview_text: Option<(PathBuf, Option<String>)>,
    /// What the preview pane has already asked a worker about.
    preview_asked: Option<PathBuf>,
    /// Size and file count of the folder in the preview pane.
    tree_info: Option<(PathBuf, u64, u64)>,
    /// The Quick Look panel is open (Space).
    quick_look: bool,
    tree_request: Arc<AtomicU64>,
    /// Folder sizes worked out so far, and when, so a refresh doesn't start
    /// counting from nothing.
    size_cache: HashMap<PathBuf, (u64, Instant)>,

    places: Vec<(String, PathBuf)>,
    place_counts: Vec<Option<usize>>,
    pinned: Vec<PathBuf>,
    drives: Vec<DriveInfo>,
    recent_dirs: Vec<PathBuf>,
    recent_files: Vec<RecentFile>,

    /// A path given on the command line that is still being looked at.
    startup_path: Option<PathBuf>,
    /// The window's size and state as last seen, for saving.
    window_size: [f32; 2],
    maximized: bool,
    zoom: f32,
    /// The settings as last written, and when they were last compared.
    saved_text: String,
    saved_at: Instant,
    /// Whether to save them at all. A second window (see `handoff`) doesn't,
    /// or the last one closed would undo what the other one had saved.
    keeps_settings: bool,

    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
}

/// The folders opened up in `folder`'s list that can be seen: every folder
/// between it and them is open too.
fn open_folders(folder: &Path, expanded: &HashSet<PathBuf>) -> Vec<PathBuf> {
    let mut open: Vec<PathBuf> = expanded
        .iter()
        .filter(|p| p.starts_with(folder) && p.as_path() != folder)
        .filter(|p| p.ancestors().skip(1).take_while(|a| *a != folder).all(|a| expanded.contains(a)))
        .cloned()
        .collect();
    open.sort();
    open
}

/// The rows of a folder with what is inside its opened-up folders: each
/// one's contents, sorted by `order`, go straight under it, and so on
/// further down. `top` is already sorted; `inner` are the rows inside.
fn nest_rows(
    entries: &[Entry],
    top: Vec<usize>,
    inner: Vec<usize>,
    expanded: &HashSet<PathBuf>,
    order: &dyn Fn(&usize, &usize) -> std::cmp::Ordering,
) -> Vec<usize> {
    let mut inside: HashMap<&Path, Vec<usize>> = HashMap::new();
    for i in inner {
        if let Some(parent) = entries[i].path.parent() {
            inside.entry(parent).or_default().push(i);
        }
    }
    for rows in inside.values_mut() {
        rows.sort_unstable_by(order);
    }
    let mut view = Vec::with_capacity(entries.len());
    let mut stack: Vec<usize> = top.into_iter().rev().collect();
    while let Some(i) = stack.pop() {
        view.push(i);
        let e = &entries[i];
        if e.is_dir
            && expanded.contains(&e.path)
            && let Some(rows) = inside.get(e.path.as_path())
        {
            stack.extend(rows.iter().rev());
        }
    }
    view
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, saved: Settings, mut startup_path: Option<PathBuf>, first: bool) -> Self {
        let ctx = &cc.egui_ctx;
        let (tx, rx) = mpsc::channel();
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\"));

        // The usual places are all listed at once; a worker then reports the
        // ones this computer doesn't have, and they drop out.
        let profile_name =
            home.file_name().map_or_else(|| "Profile".to_owned(), |n| n.to_string_lossy().into_owned());
        let mut places = vec![(profile_name, home.clone())];
        for (name, id) in shell::USUAL_PLACES {
            // Ask Windows where each is: OneDrive moves them out of the profile.
            places.push((name.to_owned(), shell::known_folder(&id).unwrap_or_else(|| home.join(name))));
        }
        fsops::spawn_places_check(places.iter().skip(1).map(|(_, p)| p.clone()).collect(), tx.clone(), ctx.clone());

        // The tabs from last time, or a single Home tab.
        let mut next_tab_id = 0;
        // Tabs saved before each had its own view take the window's.
        let default_view = TabView { sort_key: saved.sort_key, sort_asc: saved.sort_asc, grid: saved.grid_view };
        let mut make_tab = |(location, view): SavedTab| {
            next_tab_id += 1;
            Tab::new(next_tab_id, location, &home).with_view(view.unwrap_or(default_view))
        };
        let mut tabs: Vec<Tab> = saved.tabs.iter().cloned().map(&mut make_tab).collect();
        if tabs.is_empty() {
            tabs.push(make_tab((Place::Home, None)));
        }
        let mut active = saved.active_tab.min(tabs.len() - 1);
        // A path on the command line opens in a tab of its own. What it is
        // (a folder, a file, nothing) is found out by a worker.
        if let Some(path) = &startup_path {
            match tabs.iter().position(|tab| tab.folder().as_ref() == Some(path)) {
                // Already open from last time: show that tab, don't add a twin.
                Some(open) => {
                    active = open;
                    startup_path = None;
                }
                None => {
                    tabs.push(make_tab((Place::Home, None)));
                    active = tabs.len() - 1;
                }
            }
        }
        let placeholder = Tab::new(u64::MAX, Place::Home, &home);
        let tab = std::mem::replace(&mut tabs[active], placeholder);
        let pane2 = saved.second_pane.clone().map(&mut make_tab);

        theme::install(ctx);
        ctx.set_theme(theme_preference(saved.theme));
        ctx.set_zoom_factor(saved.zoom);

        let mut app = Self {
            tab,
            tabs,
            active,
            next_tab_id,
            home_dir: home,
            closed_tabs: Vec::new(),
            pane2,
            focus_right: false,
            in_right: false,
            pane_rects: [egui::Rect::NOTHING; 2],
            gen_counter: 0,
            show_hidden: saved.show_hidden,
            grid_cols: 1,
            columns: saved.columns,
            theme: saved.theme,
            preview: saved.preview,
            folder_sizes: saved.folder_sizes,
            busy_ops: 0,
            jobs: Vec::new(),
            next_job_id: 0,
            closing: Closing::No,
            queue: transfer::start_queue(tx.clone(), ctx.clone()),
            conflicts: VecDeque::new(),
            clipboard_move: None,
            report: None,
            undo: Vec::new(),
            confirm_delete: None,
            batch: None,
            paste_key_was_down: false,
            clipboard: (0, false),
            hwnd: 0,
            native_frame: saved.native_frame,
            caption: Caption::default(),
            frame_dark: None,
            jobs_open: false,
            jobs_anchor: None,
            icons: icons::IconCache::new(tx.clone(), ctx.clone()),
            drop_zones: Vec::new(),
            own_drag: None,
            release_pointer: None,
            watched: watch::Watched::default(),
            trash: None,
            network: None,
            status: String::new(),
            auto_update: saved.auto_update,
            update_checked: saved.update_checked,
            update: update::State::Idle,
            file_manager: None,
            asking_file_manager: false,
            addr_editing: false,
            addr_focus: false,
            suggest: Suggest::default(),
            typeahead: (String::new(), Instant::now()),
            preview_text: None,
            preview_asked: None,
            tree_info: None,
            quick_look: false,
            tree_request: Arc::new(AtomicU64::new(0)),
            size_cache: HashMap::new(),
            place_counts: Vec::new(),
            places,
            pinned: saved.pinned.clone(),
            drives: Vec::new(),
            recent_dirs: fsops::load_recent_dirs(),
            recent_files: Vec::new(),
            startup_path,
            window_size: [saved.width, saved.height],
            maximized: saved.maximized,
            zoom: saved.zoom,
            saved_text: saved.to_text(),
            saved_at: Instant::now(),
            keeps_settings: first,
            tx,
            rx,
        };
        if first {
            handoff::listen(app.tx.clone(), ctx.clone());
        }
        watch::spawn_watcher(app.watched.clone(), app.tx.clone(), ctx.clone());
        fsops::spawn_drive_scan(app.tx.clone(), ctx.clone());
        filemanager::spawn_look(app.tx.clone(), ctx.clone());
        app.show_tab(ctx);
        app.in_second_pane(|app| app.show_tab(ctx));
        if let Some(path) = app.startup_path.clone() {
            fsops::spawn_resolve(path, app.tab.id, app.tx.clone(), ctx.clone());
        }
        app.start_updates(ctx);
        app
    }

    // ---- settings ----------------------------------------------------------

    /// Everything worth remembering, as it is right now.
    fn snapshot(&self) -> Settings {
        // Only called between frames, when `tab` is the left pane's tab.
        let tabs = (0..self.tabs.len())
            .map(|i| if i == self.active { self.tab.saved() } else { self.tabs[i].saved() })
            .collect();
        Settings {
            width: self.window_size[0],
            height: self.window_size[1],
            maximized: self.maximized,
            sort_key: self.tab.sort.0.index(),
            sort_asc: self.tab.sort.1,
            show_hidden: self.show_hidden,
            grid_view: self.tab.grid,
            theme: self.theme,
            zoom: self.zoom,
            preview: self.preview,
            folder_sizes: self.folder_sizes,
            tabs,
            active_tab: self.active,
            second_pane: self.pane2.as_ref().map(Tab::saved),
            pinned: self.pinned.clone(),
            native_frame: self.native_frame,
            columns: self.columns,
            auto_update: self.auto_update,
            update_checked: self.update_checked,
        }
    }

    /// Note the window's size and write the settings if they have changed.
    /// The check runs every couple of seconds and the write on a worker, so
    /// a crash loses next to nothing and the window never waits for the disk.
    fn keep_settings(&mut self, ctx: &egui::Context) {
        self.zoom = ctx.zoom_factor();
        let (rect, maximized, minimized) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.maximized.unwrap_or(false), v.minimized.unwrap_or(false))
        });
        self.maximized = maximized;
        if let Some(rect) = rect
            && !maximized
            && !minimized
            && rect.width() > 100.0
        {
            // Remembered at 100% zoom, which is how the size is given back
            // to Windows on the next launch. Without the caption the window
            // is taller inside than Windows was asked for; that part is
            // left out, or the window would grow at every launch.
            let scale = ctx.input(|i| i.viewport().native_pixels_per_point).unwrap_or(1.0);
            let caption = frame::removed_top_pixels() as f32 / scale;
            self.window_size = [rect.width() * self.zoom, rect.height() * self.zoom - caption];
        }
        if self.keeps_settings && self.saved_at.elapsed() > Duration::from_secs(2) {
            self.saved_at = Instant::now();
            let text = self.snapshot().to_text();
            if text != self.saved_text
                && let Some(file) = settings::file("settings.txt")
            {
                static SAVES: AtomicU64 = AtomicU64::new(0);
                settings::write_in_background(file, text.clone(), &SAVES);
                self.saved_text = text;
            }
        }
    }

    // ---- closing -----------------------------------------------------------

    /// The window was told to close, or is waiting to: not in the middle of
    /// a copy without asking.
    fn watch_closing(&mut self, ctx: &egui::Context) {
        if ctx.current_pass_index() > 0 {
            return; // The same frame drawn over: decided already.
        }
        let busy = !self.jobs.is_empty() || self.busy_ops > 0;
        if ctx.input(|i| i.viewport().close_requested()) {
            if busy && self.closing != Closing::Now {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if self.closing == Closing::No {
                    // Deletes and renames are over in a moment, and can't be
                    // stopped half-way: those are only waited for.
                    self.closing = if self.jobs.is_empty() { Closing::Stopping } else { Closing::Asked };
                }
                // Closed from the taskbar, the question would go unseen.
                win::bring_to_front(self.hwnd);
                return;
            }
            if self.keeps_settings {
                if !handoff::may_close() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.closing = Closing::No;
                    return;
                }
                // Closing for good. Saved first: another start of the app
                // takes over from here, and reads the settings.
                self.snapshot().save_now();
                handoff::let_go();
            }
            return;
        }
        handoff::seen();
        if !busy {
            match self.closing {
                Closing::No | Closing::Now => {}
                // Something went wrong at the last moment: that is worth
                // seeing, so the window stays.
                _ if self.report.is_some() => self.closing = Closing::No,
                Closing::Asked | Closing::Stopping => {
                    self.closing = Closing::Now;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    // ---- the two panes -----------------------------------------------------

    /// Run `f` with `self.tab` being the tab of the wanted pane. Nearly all of
    /// the app works on "the tab", so this is what lets the same code serve
    /// either pane. Nothing inside `f` may open, close or switch tabs or
    /// panes: those actions are carried out between frames (`Action::is_global`).
    fn in_pane<R>(&mut self, right: bool, f: impl FnOnce(&mut Self) -> R) -> R {
        if !right || self.in_right {
            return f(self);
        }
        let Some(other) = self.pane2.as_mut() else { return f(self) };
        std::mem::swap(&mut self.tab, other);
        self.in_right = true;
        let out = f(self);
        self.in_right = false;
        if let Some(other) = self.pane2.as_mut() {
            std::mem::swap(&mut self.tab, other);
        }
        out
    }

    /// Run `f` for the second pane, if the window is split.
    fn in_second_pane(&mut self, f: impl FnOnce(&mut Self)) {
        if self.pane2.is_some() {
            self.in_pane(true, f);
        }
    }

    /// The tab of one pane, by side. Only for use between frames.
    fn pane_mut(&mut self, right: bool) -> &mut Tab {
        match (&mut self.pane2, right) {
            (Some(tab), true) => tab,
            _ => &mut self.tab,
        }
    }

    /// Which pane (false = left, true = right) is showing this listing.
    fn side_of_listing(&self, generation: u64) -> Option<bool> {
        if generation == self.tab.generation {
            Some(false)
        } else {
            self.pane2.as_ref().is_some_and(|t| t.generation == generation).then_some(true)
        }
    }

    fn side_of_tab(&self, id: u64) -> Option<bool> {
        if id == self.tab.id { Some(false) } else { self.pane2.as_ref().is_some_and(|t| t.id == id).then_some(true) }
    }

    /// The folder showing in the pane that is not being worked in.
    fn other_pane_dir(&self) -> Option<PathBuf> {
        self.pane2.as_ref().and_then(Tab::folder)
    }

    fn toggle_dual(&mut self, ctx: &egui::Context) {
        match self.pane2.take() {
            Some(gone) => {
                gone.stop_listing();
                if let Ok(mut watched) = self.watched.lock() {
                    watched.retain(|w| w.tab != gone.id);
                }
                self.focus_right = false;
            }
            None => {
                // Start the second pane where the first one is.
                let tab = self.fresh_tab(self.tab.location());
                self.pane2 = Some(tab);
                self.in_pane(true, |app| app.show_tab(ctx));
                self.focus_right = true;
            }
        }
    }

    /// Tell the folder watcher what this tab is showing (None = nothing).
    /// Along with the folder, the folders opened up inside it are watched.
    fn watch(&self, folder: Option<PathBuf>) {
        let open = folder.as_deref().map(|f| open_folders(f, &self.tab.expanded)).unwrap_or_default();
        if let Ok(mut watched) = self.watched.lock() {
            watched.retain(|w| w.tab != self.tab.id);
            if let Some(folder) = folder {
                watched.push(watch::Wanted { tab: self.tab.id, folder, open, generation: self.tab.generation });
            }
        }
    }

    // ---- tabs ------------------------------------------------------------

    fn tab_title(&self, i: usize) -> String {
        if i == self.active { self.tab.title() } else { self.tabs[i].title() }
    }

    /// A new tab at `location`, sorting and showing like the tab in use.
    fn fresh_tab(&mut self, location: Place) -> Tab {
        self.next_tab_id += 1;
        let mut tab = Tab::new(self.next_tab_id, location, &self.home_dir);
        (tab.sort, tab.grid) = (self.tab.sort, self.tab.grid);
        tab
    }

    /// Put the on-screen tab back in its slot and bring tab `i` on screen.
    fn switch_tab(&mut self, i: usize, ctx: &egui::Context) {
        if i == self.active || i >= self.tabs.len() {
            return;
        }
        // A listing can only be received by a tab on screen, so a tab that
        // leaves mid-load has to list again when it comes back.
        self.tab.needs_reload |= self.tab.loading;
        self.tab.stop_listing();
        self.watch(None);
        self.tab.rename = None;
        self.tab.rename_after_load = None;
        self.tab.view_stamp = (self.tab.sort.0, self.tab.sort.1, self.show_hidden);
        self.addr_editing = false;
        std::mem::swap(&mut self.tab, &mut self.tabs[self.active]);
        self.active = i;
        std::mem::swap(&mut self.tab, &mut self.tabs[i]);
        self.show_tab(ctx);
    }

    /// Bring the tab that just came on screen up to date.
    fn show_tab(&mut self, ctx: &egui::Context) {
        let reload = std::mem::take(&mut self.tab.needs_reload);
        if !self.tab.in_folder() {
            if reload {
                self.enter_page(self.tab.page, ctx);
            }
        } else if reload {
            self.remember_dir(self.tab.cwd.clone());
            self.load(ctx);
        } else {
            if self.tab.view_stamp != (self.tab.sort.0, self.tab.sort.1, self.show_hidden) {
                self.rebuild_view();
            }
            self.watch(self.tab.search.is_none().then(|| self.tab.cwd.clone()));
            // Its listing counts as current again (leaving the screen marked
            // it stopped), so folder sizes that were cut short can go on.
            self.tab.live.store(self.tab.generation, Ordering::Relaxed);
            if self.folder_sizes && self.tab.search.is_none() {
                self.start_folder_sizes(0, ctx);
            }
        }
        self.tab.path_edit = self.location_text();
    }

    fn new_tab(&mut self, location: Place, ctx: &egui::Context) {
        let tab = self.fresh_tab(location);
        self.tabs.push(tab);
        self.switch_tab(self.tabs.len() - 1, ctx);
    }

    fn background_tab(&mut self, path: PathBuf) {
        let tab = self.fresh_tab(Place::Folder(path));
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
        let closed = self.tabs.remove(i);
        self.closed_tabs.push(closed.location());
        if self.closed_tabs.len() > 20 {
            self.closed_tabs.remove(0);
        }
        if self.active > i {
            self.active -= 1;
        }
    }

    fn reopen_tab(&mut self, ctx: &egui::Context) {
        if let Some(location) = self.closed_tabs.pop() {
            self.new_tab(location, ctx);
        }
    }

    /// Move the tab in slot `from` to slot `to`, keeping track of which slot
    /// is the one on screen.
    fn move_tab(&mut self, from: usize, to: usize) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = if self.active == from {
            to
        } else if from < self.active && to >= self.active {
            self.active - 1
        } else if from > self.active && to <= self.active {
            self.active + 1
        } else {
            self.active
        };
    }

    /// What the address bar shows when it isn't being edited.
    fn location_text(&self) -> String {
        match self.tab.page {
            Page::Folder => self.tab.cwd.display().to_string(),
            page => Place::page_title(page).to_owned(),
        }
    }

    fn remember_dir(&mut self, path: PathBuf) {
        if self.recent_dirs.first() == Some(&path) {
            return;
        }
        self.recent_dirs.retain(|p| *p != path);
        self.recent_dirs.insert(0, path);
        self.recent_dirs.truncate(12);
        fsops::save_recent_dirs(&self.recent_dirs);
    }

    /// Show one of the app's own pages and bring what it shows up to date
    /// in the background.
    fn enter_page(&mut self, page: Page, ctx: &egui::Context) {
        if page == Page::Folder {
            self.load(ctx);
            return;
        }
        self.tab.page = page;
        self.tab.needs_reload = false;
        // A new listing id makes any folder listing still running stop.
        self.gen_counter += 1;
        self.tab.generation = self.gen_counter;
        self.tab.live.store(self.tab.generation, Ordering::Relaxed);
        self.tab.entries.clear();
        self.tab.view.clear();
        self.tab.selected.clear();
        self.tab.cursor = None;
        self.tab.anchor = None;
        self.tab.rename = None;
        self.tab.error = None;
        self.tab.note = None;
        self.tab.loading = false;
        self.tab.refresh = None;
        self.tab.load_time = None;
        self.tab.filter.clear();
        self.tab.search = None;
        self.tab.path_edit = self.location_text();
        self.watch(None);

        match page {
            Page::Home => self.refresh_home(ctx),
            Page::Bin => {
                let bin = self.trash.get_or_insert_with(|| TrashBin {
                    items: Vec::new(),
                    selected: HashSet::new(),
                    anchor: None,
                    sort: (2, false),
                    loading: true,
                    confirm: None,
                });
                bin.loading = true;
                fsops::spawn_trash_list(self.tx.clone(), ctx.clone());
            }
            Page::Network => {
                // Looking for computers is slow, so what was found is kept;
                // Refresh on the page forgets it and looks again.
                if self.network.is_none() {
                    self.network = Some(NetworkView { servers: None, open_server: None, shares: None });
                    fsops::spawn_network_scan(None, self.tx.clone(), ctx.clone());
                }
            }
            Page::Folder => {}
        }
    }

    /// Ask the workers for Home's figures again.
    fn refresh_home(&mut self, ctx: &egui::Context) {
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

    /// Go to one of the app's own pages, as a step in the tab's history.
    fn go_to_page(&mut self, page: Page, ctx: &egui::Context) {
        if self.tab.page != page {
            let place = match page {
                Page::Home => Place::Home,
                Page::Bin => Place::Bin,
                Page::Network => Place::Network,
                Page::Folder => Place::Folder(self.tab.cwd.clone()),
            };
            self.tab.history.truncate(self.tab.hist_idx + 1);
            self.tab.history.push(place);
            self.tab.hist_idx = self.tab.history.len() - 1;
        }
        self.enter_page(page, ctx);
    }

    // ---- navigation -----------------------------------------------------

    /// List the folder from scratch: the list empties and fills up again as
    /// the folder is read.
    fn load(&mut self, ctx: &egui::Context) {
        self.tab.entries.clear();
        self.tab.view.clear();
        self.tab.selected.clear();
        self.tab.cursor = None;
        self.tab.anchor = None;
        self.tab.rename = None;
        self.tab.error = None;
        self.tab.note = None;
        self.tab.refresh = None;
        self.tab.view_stale = false;
        self.tab.load_time = None;
        self.tab.path_edit = self.tab.cwd.display().to_string();
        self.start_listing(ctx);
    }

    /// Start reading the tab's folder (or searching it) under a new listing id.
    fn start_listing(&mut self, ctx: &egui::Context) {
        self.gen_counter += 1;
        self.tab.generation = self.gen_counter;
        self.tab.needs_reload = false;
        self.tab.reload_again = false;
        self.tab.live.store(self.tab.generation, Ordering::Relaxed);
        self.tab.loading = true;
        self.tab.requested.clear();
        self.tab.load_started = Instant::now();
        let (cwd, generation, live) = (self.tab.cwd.clone(), self.tab.generation, self.tab.live.clone());
        // Search results are not one folder, so there is nothing to watch.
        self.watch(self.tab.search.is_none().then(|| cwd.clone()));
        match &self.tab.search {
            Some(query) => fsops::spawn_search(cwd, query.to_lowercase(), generation, live, self.tx.clone(), ctx.clone()),
            None => fsops::spawn_load(cwd, generation, live, self.tx.clone(), ctx.clone()),
        }
    }

    /// Refresh the folder without disturbing the user: the list stays on
    /// screen until the new one is complete, and the selection, cursor and
    /// scroll position stay with it.
    fn soft_reload(&mut self, ctx: &egui::Context) {
        if !self.tab.in_folder() {
            self.tab.reload_again = false;
            return;
        }
        if self.tab.loading || self.tab.rename.is_some() {
            // Something changed while the folder was being read (the listing
            // in flight may have missed it), or while a new name is being
            // typed: read it once more afterwards.
            self.tab.reload_again = true;
            return;
        }
        self.tab.refresh = Some(Refresh { entries: Vec::new(), awaiting: None, error: None, note: None });
        self.start_listing(ctx);
        // If it takes a while, the status bar says so.
        ctx.request_repaint_after(QUIET_REFRESH);
    }

    /// A refresh has read the folder itself. The folders opened up in it are
    /// read again before anything changes on screen, so that they do not
    /// close and open again.
    fn refresh_read(&mut self, ctx: &egui::Context) {
        let failed = self.tab.refresh.as_ref().is_none_or(|r| r.error.is_some());
        let open = if failed { Vec::new() } else { self.folders_to_reopen() };
        let mut awaiting = HashSet::new();
        for (folder, depth) in open {
            awaiting.insert(folder.clone());
            self.list_children(folder, depth, ctx);
        }
        let complete = awaiting.is_empty();
        if let Some(refresh) = &mut self.tab.refresh {
            refresh.awaiting = Some(awaiting);
        }
        if complete {
            self.finish_refresh(ctx);
        }
    }

    /// Put a completed refresh on screen in place of the old listing, with
    /// the selection, the cursor and a rename in progress kept on the same
    /// items.
    fn finish_refresh(&mut self, ctx: &egui::Context) {
        let Some(Refresh { entries, error, note, .. }) = self.tab.refresh.take() else { return };
        let tab = &mut self.tab;
        let old = std::mem::replace(&mut tab.entries, entries);
        let path_at = |pos: Option<usize>| pos.and_then(|p| tab.view.get(p)).map(|&i| old[i].path.clone());
        let (cursor, anchor) = (path_at(tab.cursor), path_at(tab.anchor));
        let selected: HashSet<&Path> = tab.selected.iter().filter_map(|&i| old.get(i)).map(|e| e.path.as_path()).collect();
        tab.selected = (0..tab.entries.len()).filter(|&i| selected.contains(tab.entries[i].path.as_path())).collect();
        tab.rename = tab.rename.take().and_then(|mut rename| {
            let path = &old.get(rename.idx)?.path;
            rename.idx = tab.entries.iter().position(|e| e.path == *path)?;
            Some(rename)
        });
        (tab.cursor, tab.anchor) = (None, None);
        tab.error = error;
        tab.note = note;
        tab.loading = false;
        tab.load_time = Some(tab.load_started.elapsed());
        self.listing_changed(ctx);

        // The cursor and anchor back on their items, unless something (a
        // rename, a new item) has put them elsewhere meanwhile.
        let tab = &mut self.tab;
        let pos_of = |path: Option<PathBuf>| path.and_then(|p| tab.view.iter().position(|&i| tab.entries[i].path == p));
        if tab.cursor.is_none() {
            tab.cursor = pos_of(cursor);
        }
        if tab.anchor.is_none() {
            tab.anchor = pos_of(anchor);
        }
    }

    /// Files changed on disk through something we did: bring every folder
    /// on screen up to date and mark the tabs out of sight as stale.
    fn files_changed(&mut self, ctx: &egui::Context) {
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            tab.needs_reload |= i != self.active;
        }
        self.soft_reload(ctx);
        self.in_second_pane(|app| app.soft_reload(ctx));
    }

    /// Put a job in the queue and show it as a progress bar.
    fn start_job(&mut self, label: String, items: usize, work: Work, ctx: &egui::Context) {
        self.next_job_id += 1;
        self.jobs_open = true;
        let progress = Arc::new(Progress::default());
        self.jobs.push(Job {
            id: self.next_job_id,
            label,
            items: items as u64,
            progress: progress.clone(),
            sampled: (Instant::now(), 0),
            speed: 0.0,
        });
        match work {
            // A paste first checks for name clashes, on a thread of its own.
            Work::Paste(request) => {
                transfer::spawn_paste(self.next_job_id, request, progress, &self.queue, self.tx.clone(), ctx.clone());
            }
            work => {
                let _ = self.queue.send(transfer::Queued { id: self.next_job_id, work, progress });
            }
        }
    }

    /// Start a copy or move.
    fn start_paste(&mut self, request: PasteRequest, ctx: &egui::Context) {
        if request.sources.is_empty() {
            return;
        }
        let verb = if request.cut { "Moving" } else { "Copying" };
        let folder = request.dest_dir.file_name().map_or_else(
            || request.dest_dir.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let label = format!("{verb} {} item(s) to {folder}", request.sources.len());
        let cut_files = (request.cut && request.from_clipboard).then(|| request.sources.clone());
        self.start_job(label, request.sources.len(), Work::Paste(request), ctx);
        if let Some(files) = cut_files {
            self.clipboard_move = Some((self.next_job_id, files));
        }
    }

    fn push_undo(&mut self, op: UndoOp) {
        self.undo.push(op);
        if self.undo.len() > 30 {
            self.undo.remove(0);
        }
    }

    fn navigate(&mut self, path: PathBuf, ctx: &egui::Context) {
        if !self.tab.in_folder() || path != self.tab.cwd {
            self.tab.history.truncate(self.tab.hist_idx + 1);
            self.tab.history.push(Place::Folder(path.clone()));
            self.tab.hist_idx = self.tab.history.len() - 1;
            self.tab.filter.clear();
            self.remember_dir(path.clone());
        }
        self.tab.page = Page::Folder;
        self.tab.cwd = path;
        self.tab.search = None;
        self.tab.reset_scroll = true;
        self.tab.reselect.clear();
        self.tab.expanded.clear();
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
            Place::Folder(path) => {
                self.tab.page = Page::Folder;
                self.tab.cwd = path;
                self.tab.search = None;
                self.tab.reset_scroll = true;
                self.tab.reselect.clear();
                self.tab.expanded.clear();
                self.load(ctx);
            }
            place => self.enter_page(place.page(), ctx),
        }
    }

    /// A typed path has been looked at by a worker.
    fn resolved(&mut self, path: PathBuf, kind: PathKind, ctx: &egui::Context) {
        let from_command_line = self.startup_path.as_ref() == Some(&path);
        if from_command_line {
            self.startup_path = None;
        }
        match kind {
            PathKind::Folder => self.navigate(path, ctx),
            // A file given on the command line: show the folder it is in.
            PathKind::File if from_command_line => {
                if let Some(parent) = path.parent() {
                    self.navigate(parent.to_path_buf(), ctx);
                    self.tab.reselect = vec![path];
                }
            }
            PathKind::File => fsops::spawn_open(path, self.tab.id, self.tx.clone(), ctx.clone()),
            PathKind::Missing => self.status = format!("Not found: {}", path.display()),
        }
        if self.tab.path_edit != self.location_text() && !self.tab.loading {
            self.tab.path_edit = self.location_text();
        }
    }

    /// Show a path handed over by another start of the app: in the tab that
    /// has the folder open, or else in a new one. A file is selected in its
    /// folder, and never opened (see `handoff`).
    fn show_path(&mut self, path: PathBuf, kind: PathKind, ctx: &egui::Context) {
        let (folder, item) = match kind {
            PathKind::Folder => (path, None),
            PathKind::File => match path.parent() {
                Some(parent) => (parent.to_path_buf(), Some(path)),
                None => return,
            },
            PathKind::Missing => {
                self.status = format!("Not found: {}", path.display());
                return;
            }
        };
        // Tabs belong to the left pane.
        self.focus_right = false;
        let shows = |tab: &Tab| tab.search.is_none() && tab.folder().is_some_and(|f| transfer::same_path(&f, &folder));
        let open = (0..self.tabs.len()).find(|&i| shows(if i == self.active { &self.tab } else { &self.tabs[i] }));
        match open {
            Some(i) => self.switch_tab(i, ctx),
            None => self.new_tab(Place::Folder(folder), ctx),
        }
        if let Some(item) = item {
            self.tab.filter.clear();
            self.tab.selected.clear();
            self.tab.reselect = vec![item];
            if open.is_some() {
                // It may be newer than the list on screen.
                self.soft_reload(ctx);
            }
        }
    }

    // ---- view (filter + sort) -------------------------------------------

    fn rebuild_view(&mut self) {
        let filter = self.tab.filter.to_lowercase();
        let entries = &self.tab.entries;
        let show_hidden = self.show_hidden;
        let visible = |e: &Entry| (show_hidden || !e.hidden) && (filter.is_empty() || e.name_lower.contains(&filter));
        // The rows the cursor and the anchor were on, to find them again.
        let cursor = self.tab.cursor.and_then(|pos| self.tab.view.get(pos).copied());
        let anchor = self.tab.anchor.and_then(|pos| self.tab.view.get(pos).copied());

        let (key, asc) = self.tab.sort;
        let order = |&a: &usize, &b: &usize| {
            let (a, b) = (&entries[a], &entries[b]);
            // Folders always come first, whatever the sort direction.
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                let by_name = || util::natural_cmp(&a.name_lower, &b.name_lower);
                let ord = match key {
                    SortKey::Name => by_name(),
                    SortKey::Modified => a.modified.cmp(&b.modified).then_with(by_name),
                    SortKey::Type => a.ext.cmp(&b.ext).then_with(by_name),
                    SortKey::Size => a.size.cmp(&b.size).then_with(by_name),
                };
                if asc { ord } else { ord.reverse() }
            })
        };

        let mut top: Vec<usize> = (0..entries.len()).filter(|&i| entries[i].depth == 0 && visible(&entries[i])).collect();
        top.sort_unstable_by(order);
        let view = if self.tab.expanded.is_empty() || self.tab.search.is_some() {
            top
        } else {
            let inner = (0..entries.len()).filter(|&i| entries[i].depth > 0 && visible(&entries[i])).collect();
            nest_rows(entries, top, inner, &self.tab.expanded, &order)
        };
        self.tab.cursor = cursor.and_then(|idx| view.iter().position(|&i| i == idx));
        self.tab.anchor = anchor.and_then(|idx| view.iter().position(|&i| i == idx));
        self.tab.view = view;
        self.tab.view_stamp = (key, asc, show_hidden);
        self.tab.sorted_at = Instant::now();
        self.tab.view_stale = false;
    }

    /// Open up a folder in the list, or close it again.
    fn toggle_folder(&mut self, idx: usize, ctx: &egui::Context) {
        let Some(e) = self.tab.entries.get(idx).filter(|e| e.is_dir) else { return };
        if self.tab.search.is_some() {
            return;
        }
        let (path, depth) = (e.path.clone(), e.depth);
        if self.tab.expanded.remove(&path) {
            // Whatever was selected inside goes out of sight, so it is no
            // longer selected either.
            let entries = &self.tab.entries;
            self.tab.selected.retain(|&i| i == idx || !entries[i].path.starts_with(&path));
        } else {
            self.tab.expanded.insert(path.clone());
            self.list_children(path, depth + 1, ctx);
        }
        self.rebuild_view();
        self.watch(Some(self.tab.cwd.clone()));
    }

    fn list_children(&mut self, folder: PathBuf, depth: u8, ctx: &egui::Context) {
        if self.tab.requested.insert(folder.clone()) {
            let (generation, live) = (self.tab.generation, self.tab.live.clone());
            fsops::spawn_children(folder, depth, generation, live, self.tx.clone(), ctx.clone());
        }
    }

    /// Entries arrived for this tab, or its listing finished.
    fn listing_changed(&mut self, ctx: &egui::Context) {
        // The first rows show at once; after that a folder still streaming in
        // is re-sorted a few times a second, not once per batch.
        if self.tab.loading && !self.tab.view.is_empty() && self.tab.sorted_at.elapsed() < SORT_PAUSE {
            self.tab.view_stale = true;
            ctx.request_repaint_after(SORT_PAUSE);
            return;
        }
        self.rebuild_view();
        if self.tab.loading {
            return;
        }

        self.apply_reselect();
        if let Some(name) = self.tab.rename_after_load.take()
            && let Some(pos) = self.tab.view.iter().position(|&i| {
                let e = &self.tab.entries[i];
                e.depth == 0 && e.name == name
            })
        {
            let idx = self.tab.view[pos];
            self.tab.selected = HashSet::from([idx]);
            self.tab.cursor = Some(pos);
            self.tab.anchor = Some(pos);
            self.tab.pending_scroll = Some(pos);
            self.tab.rename = Some(Rename { idx, text: name, focus: true });
        }
        if std::mem::take(&mut self.tab.reload_again) {
            self.soft_reload(ctx);
            return;
        }
        // Folders that were opened up before a refresh open up again.
        for (folder, depth) in self.folders_to_reopen() {
            self.list_children(folder, depth, ctx);
        }
        if self.folder_sizes && self.tab.search.is_none() {
            self.start_folder_sizes(0, ctx);
        }
    }

    /// Folders opened up in the list whose contents this listing has not
    /// asked for yet, with how deep inside the folder each is.
    fn folders_to_reopen(&self) -> Vec<(PathBuf, u8)> {
        if self.tab.search.is_some() {
            return Vec::new();
        }
        let cwd = &self.tab.cwd;
        self.tab
            .expanded
            .iter()
            .filter(|path| !self.tab.requested.contains(*path))
            .filter_map(|path| {
                let levels = path.strip_prefix(cwd).ok()?.components().count();
                (levels > 0).then(|| (path.clone(), levels.min(255) as u8))
            })
            .collect()
    }

    /// Select again what was selected before a refresh, as it shows up.
    fn apply_reselect(&mut self) {
        if self.tab.reselect.is_empty() {
            return;
        }
        let wanted = std::mem::take(&mut self.tab.reselect);
        let single = wanted.len() == 1;
        let entries = &self.tab.entries;
        let mut missing = Vec::new();
        for path in wanted {
            // One given on the command line may have other capitals.
            let found = entries
                .iter()
                .position(|e| e.path == path)
                .or_else(|| entries.iter().position(|e| single && transfer::same_path(&e.path, &path)));
            match found {
                Some(idx) => {
                    self.tab.selected.insert(idx);
                }
                // Inside an opened-up folder still being read: try again
                // when its contents arrive.
                None if path.parent().is_some_and(|dir| self.tab.requested.contains(dir)) => missing.push(path),
                None => {}
            }
        }
        self.tab.reselect = missing;
        // A single item asked for (just renamed, or given on the command
        // line) is also scrolled to.
        if single
            && let Some(pos) = self.tab.view.iter().position(|i| self.tab.selected.contains(i))
        {
            self.tab.cursor = Some(pos);
            self.tab.anchor = Some(pos);
            self.tab.pending_scroll = Some(pos);
        }
    }

    /// What is inside a folder opened up in the list has been read.
    fn children_arrived(&mut self, folder: PathBuf, mut found: Vec<Entry>, ctx: &egui::Context) {
        // Asked for once per listing, so never a second copy.
        if !self.tab.requested.contains(&folder) {
            return;
        }
        // Part of a refresh: kept until the whole of it can be shown.
        if let Some(refresh) = &mut self.tab.refresh {
            refresh.entries.append(&mut found);
            if let Some(awaiting) = &mut refresh.awaiting
                && awaiting.remove(&folder)
                && awaiting.is_empty()
            {
                self.finish_refresh(ctx);
            }
            return;
        }
        if found.is_empty() {
            return;
        }
        let first_new = self.tab.entries.len();
        self.tab.entries.append(&mut found);
        self.rebuild_view();
        self.apply_reselect();
        if self.folder_sizes {
            self.start_folder_sizes(first_new, ctx);
        }
    }

    /// Fill in folder sizes (of the folders listed from row `from` on): at
    /// once for those worked out recently, and by a worker for the rest.
    fn start_folder_sizes(&mut self, from: usize, ctx: &egui::Context) {
        let mut todo = Vec::new();
        for (row, e) in self.tab.entries.iter_mut().enumerate().skip(from).filter(|(_, e)| e.is_dir && !e.is_link) {
            match self.size_cache.get(&e.path) {
                Some((bytes, at)) => {
                    e.size = *bytes;
                    e.size_text = util::human_size(*bytes);
                    if at.elapsed() > Duration::from_secs(60) {
                        todo.push((row, e.path.clone()));
                    }
                }
                None => todo.push((row, e.path.clone())),
            }
        }
        if !todo.is_empty() {
            let (generation, live) = (self.tab.generation, self.tab.live.clone());
            fsops::spawn_folder_sizes(todo, generation, live, self.tx.clone(), ctx.clone());
        }
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        // Keep on-screen order so results are predictable.
        self.tab.view
            .iter()
            .filter(|i| self.tab.selected.contains(i))
            .map(|&i| self.tab.entries[i].path.clone())
            .collect()
    }

    /// The one selected entry, if exactly one is selected.
    fn single_selection(&self) -> Option<&Entry> {
        let mut picked = self.tab.selected.iter();
        match (picked.next(), picked.next()) {
            (Some(&idx), None) => self.tab.entries.get(idx),
            _ => None,
        }
    }

    // ---- background results ---------------------------------------------

    fn poll(&mut self, ctx: &egui::Context) {
        // [left pane, right pane]: its rows need sorting again.
        let mut dirty = [false, false];
        for right in [false, true] {
            let waiting = if right { self.pane2.as_ref() } else { Some(&self.tab) };
            dirty[right as usize] = waiting.is_some_and(|t| t.view_stale && t.sorted_at.elapsed() >= SORT_PAUSE);
        }

        // The same, but only the order changed, not what is listed.
        let mut resort = [false, false];

        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Batch(generation, mut batch) => {
                    if let Some(right) = self.side_of_listing(generation) {
                        let tab = self.pane_mut(right);
                        match &mut tab.refresh {
                            // Shown once the refresh is complete.
                            Some(refresh) => refresh.entries.append(&mut batch),
                            None => {
                                tab.entries.append(&mut batch);
                                dirty[right as usize] = true;
                            }
                        }
                    }
                }
                Msg::Done(generation, err) => {
                    if let Some(right) = self.side_of_listing(generation) {
                        let tab = self.pane_mut(right);
                        if let Some(refresh) = &mut tab.refresh {
                            refresh.error = err;
                            self.in_pane(right, |app| app.refresh_read(ctx));
                        } else {
                            tab.loading = false;
                            tab.error = err;
                            tab.load_time = Some(tab.load_started.elapsed());
                            dirty[right as usize] = true;
                        }
                    }
                }
                Msg::Note(generation, text) => {
                    if let Some(right) = self.side_of_listing(generation) {
                        let tab = self.pane_mut(right);
                        match &mut tab.refresh {
                            Some(refresh) => refresh.note = Some(text),
                            None => tab.note = Some(text),
                        }
                    }
                }
                Msg::FolderSize(generation, row, bytes) => {
                    if let Some(right) = self.side_of_listing(generation)
                        && let Some(e) = self.pane_mut(right).entries.get_mut(row)
                        && e.is_dir
                    {
                        e.size = bytes;
                        e.size_text = util::human_size(bytes);
                        let path = e.path.clone();
                        self.size_cache.insert(path, (bytes, Instant::now()));
                        // Sorted by size, the folder now belongs elsewhere.
                        resort[right as usize] = self.pane_mut(right).sort.0 == SortKey::Size;
                    }
                }
                Msg::Drives(drives) => self.drives = drives,
                Msg::PlaceCounts(counts) => self.place_counts = counts,
                Msg::PlacesMissing(missing) => {
                    self.places.retain(|(_, path)| !missing.contains(path));
                    self.place_counts.clear();
                }
                Msg::RecentFiles(files) => self.recent_files = files,
                Msg::GoneDirs(gone) => {
                    self.recent_dirs.retain(|d| !gone.contains(d));
                    fsops::save_recent_dirs(&self.recent_dirs);
                }
                Msg::Image(key, pixels) => self.icons.arrived(key, pixels),
                Msg::DirChanged(generation) => {
                    if let Some(right) = self.side_of_listing(generation) {
                        self.in_pane(right, |app| app.soft_reload(ctx));
                    }
                }
                Msg::Refresh => self.files_changed(ctx),
                Msg::TrashList(listing) => {
                    if let Some(bin) = &mut self.trash {
                        bin.loading = false;
                        match listing {
                            Ok(items) => {
                                // What was picked and is still there stays picked.
                                let TrashBin { items: kept, selected, anchor, .. } = bin;
                                *kept = items;
                                let ids: HashSet<&std::ffi::OsString> = kept.iter().map(|b| &b.item.id).collect();
                                selected.retain(|id| ids.contains(id));
                                *anchor = None;
                                pages::sort_bin(bin);
                            }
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
                    let choices = vec![None; clashes.len()];
                    self.conflicts.push_back(Conflict { request, clashes, choices });
                }
                Msg::NoRecycleBin(paths, forever) => {
                    self.busy_ops = self.busy_ops.saturating_sub(1);
                    self.status.clear();
                    self.confirm_delete = Some(ConfirmDelete { paths, no_bin: Some(forever) });
                }
                Msg::Resolved(tab_id, path, kind) => {
                    // Only act if the tab that asked is still on screen.
                    if let Some(right) = self.side_of_tab(tab_id) {
                        self.in_pane(right, |app| app.resolved(path, kind, ctx));
                    }
                }
                Msg::Show(path, kind) => self.show_path(path, kind, ctx),
                Msg::OpDone(text) => {
                    self.busy_ops = self.busy_ops.saturating_sub(1);
                    self.status = text;
                    self.files_changed(ctx);
                }
                Msg::JobDone(id, outcome) => {
                    let label = self.jobs.iter().find(|j| j.id == id).map(|j| j.label.clone()).unwrap_or_default();
                    self.jobs.retain(|j| j.id != id);
                    if self.clipboard_move.as_ref().is_some_and(|(job, _)| *job == id) {
                        self.clipboard_move = None;
                    }
                    self.status = outcome.text;
                    if let Some(op) = outcome.undo {
                        self.push_undo(op);
                    }
                    if !outcome.failures.is_empty() {
                        self.report = Some(Report { title: label, failures: outcome.failures, retry: outcome.retry });
                    }
                    self.files_changed(ctx);
                }
                Msg::Status(text) => self.status = text,
                Msg::FileManager(state, said) => {
                    self.file_manager = Some(state);
                    if let Some(said) = said {
                        self.status = said;
                    }
                }
                Msg::Update(event) => self.update_event(event, ctx),
                Msg::Undoable(op) => self.push_undo(op),
                Msg::Renamed(tab_id, result) => match result {
                    Ok(path) => {
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        self.status = format!("Renamed to {name}");
                        if let Some(right) = self.side_of_tab(tab_id) {
                            self.pane_mut(right).reselect = vec![path];
                        }
                        self.files_changed(ctx);
                    }
                    Err(e) => self.status = e,
                },
                Msg::Created(tab_id, result) => match result {
                    Ok(name) => {
                        if let Some(right) = self.side_of_tab(tab_id) {
                            let tab = self.pane_mut(right);
                            tab.rename_after_load = Some(name);
                            tab.filter.clear();
                        }
                        self.files_changed(ctx);
                    }
                    Err(e) => self.status = e,
                },
                Msg::Clipboard(tab_id, sources, cut) => {
                    // A cut stays on the clipboard until it has been moved, so
                    // pasting it again meanwhile would move the same files twice.
                    if cut && self.clipboard_move.as_ref().is_some_and(|(_, moving)| *moving == sources) {
                        self.status = "Those items are already being moved".to_owned();
                    } else if let Some(right) = self.side_of_tab(tab_id)
                        && let Some(dest_dir) = self.pane_mut(right).folder()
                    {
                        let mut request = PasteRequest::new(sources, dest_dir, cut);
                        request.from_clipboard = cut;
                        self.start_paste(request, ctx);
                    }
                }
                Msg::Suggest(request, items) => {
                    if request == self.suggest.request {
                        self.suggest.items = items;
                        self.suggest.picked = None;
                    }
                }
                Msg::PreviewText(path, text) => self.preview_text = Some((path, text)),
                Msg::Children(generation, folder, found) => {
                    if let Some(right) = self.side_of_listing(generation) {
                        self.in_pane(right, |app| app.children_arrived(folder, found, ctx));
                    }
                }
                Msg::TreeInfo(path, bytes, files) => {
                    self.size_cache.insert(path.clone(), (bytes, Instant::now()));
                    self.tree_info = Some((path, bytes, files));
                }
            }
        }
        for right in [false, true] {
            if dirty[right as usize] {
                self.in_pane(right, |app| app.listing_changed(ctx));
            } else if resort[right as usize] {
                self.in_pane(right, |app| app.rebuild_view());
            }
        }
        // A refresh put off while a new name was being typed, now that the
        // typing is over.
        for right in [false, true] {
            self.in_pane(right, |app| {
                if app.tab.reload_again && !app.tab.loading && app.tab.rename.is_none() {
                    app.soft_reload(ctx);
                }
            });
        }
    }

    /// Whether the clipboard holds files, looked up again only when Windows
    /// says the clipboard has changed.
    fn clipboard_has_files(&mut self) -> bool {
        let sequence = win::clipboard_sequence();
        if sequence != self.clipboard.0 || sequence == 0 {
            self.clipboard = (sequence, win::clipboard_has_files());
        }
        self.clipboard.1
    }

    fn cursor_pos(&self, ctx: &egui::Context) -> Option<egui::Pos2> {
        let (x, y) = shell::cursor_in_window(self.hwnd)?;
        Some(egui::pos2(x, y) / ctx.pixels_per_point())
    }
}

fn theme_preference(theme: u8) -> egui::ThemePreference {
    match theme {
        1 => egui::ThemePreference::Light,
        2 => egui::ThemePreference::Dark,
        _ => egui::ThemePreference::System,
    }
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

    /// Runs before every frame, and unlike `ui` also while the window is
    /// minimised: what must not wait until it is seen again goes here.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Results first, so a picture that has just arrived is uploaded and
        // drawn in this same frame rather than waiting for the next one.
        self.poll(ctx);
        self.watch_closing(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.hwnd == 0 {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = frame.window_handle()
                && let RawWindowHandle::Win32(window) = handle.as_raw()
            {
                self.hwnd = window.hwnd.get();
                win::set_window_icon(self.hwnd);
                if self.keeps_settings {
                    handoff::window_opened(self.hwnd);
                }
                if !self.native_frame {
                    frame::install(self.hwnd, &ctx);
                }
            }
        }
        let dark = ctx.global_style().visuals.dark_mode;
        if self.frame_dark != Some(dark) && self.hwnd != 0 {
            frame::set_dark(self.hwnd, dark);
            self.frame_dark = Some(dark);
        }
        self.drop_zones.clear();
        self.caption = Caption::default();
        self.icons.begin_frame(&ctx);

        if self.pane2.is_none() {
            self.focus_right = false;
        }
        // Actions are collected per pane and carried out after drawing.
        let focus = self.focus_right;
        let mut actions: [Vec<Action>; 2] = [Vec::new(), Vec::new()];
        let focused = focus as usize;

        self.in_pane(focus, |app| app.keyboard(&ctx, &mut actions[focused]));

        let p = theme::Palette::for_mode(dark);
        // The sidebar first, so that it runs the full height of the window.
        egui::Panel::left("sidebar")
            .frame(egui::Frame::new().fill(p.side))
            .default_size(220.0)
            .size_range(170.0..=340.0)
            .show(ui, |ui| self.in_pane(focus, |app| app.sidebar(ui, &mut actions[focused])));
        egui::Panel::top("toolbar")
            .frame(egui::Frame::new().fill(p.bar))
            .exact_size(views::TOOLBAR_H)
            .show_separator_line(false)
            .show(ui, |ui| self.in_pane(focus, |app| app.toolbar(ui, &mut actions[focused])));
        egui::Panel::top("tabs")
            .frame(egui::Frame::new().fill(p.tabin))
            .exact_size(views::TABS_H)
            .show(ui, |ui| self.tab_bar(ui, &mut actions[0]));
        egui::Panel::bottom("status")
            .frame(egui::Frame::new().fill(p.bar))
            .exact_size(views::STATUS_H)
            .show_separator_line(false)
            .show(ui, |ui| self.in_pane(focus, |app| app.status_bar(ui)));
        egui::Panel::bottom("path_bar")
            .frame(egui::Frame::new().fill(p.bar))
            .exact_size(views::PATH_BAR_H)
            .show(ui, |ui| self.in_pane(focus, |app| app.path_bar(ui, &mut actions[focused])));
        if !self.jobs.is_empty() {
            // Keep the ring moving while nothing else is causing redraws.
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        self.jobs_popover(&ctx);
        self.conflict_dialog(&ctx, &mut actions[focused]);
        self.confirm_delete_dialog(&ctx, &mut actions[focused]);
        self.batch_rename_window(&ctx, &mut actions[focused]);
        self.report_window(&ctx, &mut actions[focused]);
        self.file_manager_dialog(&ctx, &mut actions[focused]);
        self.closing_dialog(&ctx, &mut actions[focused]);

        // Files dragged in from Explorer or another program land in the pane
        // they were dropped on.
        let dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !dropped.is_empty() {
            let on_right =
                self.pane2.is_some() && self.cursor_pos(&ctx).is_some_and(|at| self.pane_rects[1].contains(at));
            actions[on_right as usize].push(Action::DropIn(dropped));
        }
        if self.preview {
            egui::Panel::right("preview")
                .frame(egui::Frame::new().fill(p.surf).inner_margin(egui::Margin::same(14)))
                .default_size(260.0)
                .min_size(200.0)
                .show(ui, |ui| self.in_pane(focus, |app| app.preview_pane(ui, &mut actions[focus as usize])));
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(p.surf)).show(ui, |ui| {
            if self.pane2.is_none() {
                self.pane_rects = [ui.max_rect(), egui::Rect::NOTHING];
                self.pane_ui(ui, &mut actions[0], false);
                return;
            }
            // Two panes side by side, with a little air between them.
            let full = ui.available_rect_before_wrap();
            let middle = full.center().x;
            let left = egui::Rect::from_min_max(full.min, egui::pos2(middle - 4.0, full.max.y));
            let right = egui::Rect::from_min_max(egui::pos2(middle + 4.0, full.min.y), full.max);
            self.pane_rects = [left, right];
            for (side, rect) in [left, right].into_iter().enumerate() {
                ui.scope_builder(egui::UiBuilder::new().max_rect(rect).id_salt(("pane", side)), |ui| {
                    ui.set_clip_rect(rect.intersect(ui.clip_rect()));
                    // Clicking anywhere in a pane makes it the one in use.
                    if ui.rect_contains_pointer(rect) && ui.input(|i| i.pointer.any_pressed()) {
                        self.focus_right = side == 1;
                    }
                    self.in_pane(side == 1, |app| app.pane_ui(ui, &mut actions[side], true));
                });
            }
            ui.painter().vline(middle, full.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);
        });
        self.in_pane(focus, |app| app.quick_look(&ctx, &mut actions[focused]));
        self.bin_confirm_dialog(&ctx, &mut actions[focused]);
        self.drop_highlight(&ctx);

        // Actions change state after this frame was drawn, so draw another one
        // right away; otherwise the result only shows on the next input.
        if actions.iter().any(|list| !list.is_empty()) {
            ctx.request_repaint();
        }
        for (side, list) in actions.into_iter().enumerate() {
            for action in list {
                if action.is_global() {
                    self.apply(action, &ctx);
                } else {
                    self.in_pane(side == 1, |app| app.apply(action, &ctx));
                }
            }
        }
        if frame::active() {
            let caption = &self.caption;
            frame::set_regions(&caption.drag, &caption.holes, caption.max_button, ctx.pixels_per_point());
        }
        self.keep_up_to_date(&ctx);
        self.keep_settings(&ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(names: &[&str]) -> BatchRename {
        BatchRename::new(names.iter().map(|n| (PathBuf::from(r"C:\dir").join(n), (*n).to_owned(), false)).collect())
    }

    #[test]
    fn only_folders_in_sight_count_as_open() {
        let dir = PathBuf::from(r"C:\work");
        let expanded: HashSet<PathBuf> =
            [r"C:\work\a", r"C:\work\a\b", r"C:\work\c\d", r"C:\other\e"].iter().map(PathBuf::from).collect();
        // c\d is open, but c is closed, so d is out of sight.
        assert_eq!(open_folders(&dir, &expanded), vec![dir.join("a"), dir.join(r"a\b")]);
        assert!(open_folders(&dir, &HashSet::new()).is_empty());
    }

    #[test]
    fn batch_rename_numbers_replaces_and_keeps_extensions() {
        let mut b = batch(&["IMG_1.jpg", "IMG_2.jpg", "notes"]);
        b.find = "IMG_".to_owned();
        b.replace = "Holiday ".to_owned();
        assert_eq!(b.new_name(0), "Holiday 1.jpg");
        assert_eq!(b.new_name(2), "notes");

        b.pattern = "Trip {n} - {name}".to_owned();
        b.start = 9;
        // 9, 10, 11: padded to two digits so they sort in order.
        assert_eq!(b.new_name(0), "Trip 09 - Holiday 1.jpg");
        assert_eq!(b.new_name(1), "Trip 10 - Holiday 2.jpg");
        let plan = b.plan().unwrap();
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].1, PathBuf::from(r"C:\dir\Trip 09 - Holiday 1.jpg"));
    }

    #[test]
    fn batch_rename_refuses_clashes_bad_names_and_no_ops() {
        let mut b = batch(&["a.txt", "b.txt"]);
        assert!(b.plan().is_err(), "nothing would change");
        b.pattern = "same".to_owned();
        assert!(b.plan().unwrap_err().contains("both be called"));
        b.pattern = "what?{n}".to_owned();
        assert!(b.plan().is_err(), "an invalid name must be refused");
        // A folder's dots are part of its name, not an extension.
        let mut dirs = BatchRename::new(vec![(PathBuf::from(r"C:\d\v1.2"), "v1.2".to_owned(), true)]);
        dirs.pattern = "{name}-old".to_owned();
        assert_eq!(dirs.new_name(0), "v1.2-old");
    }

    fn entry(path: &str, is_dir: bool, depth: u8) -> Entry {
        let path = PathBuf::from(path);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        Entry {
            name_lower: name.to_lowercase(),
            name,
            path,
            ext: String::new(),
            is_dir,
            is_link: false,
            hidden: false,
            size: 0,
            modified: None,
            found_in: String::new(),
            modified_text: String::new(),
            type_text: String::new(),
            size_text: String::new(),
            icon_key: String::new(),
            thumb_key: String::new(),
            depth,
        }
    }

    #[test]
    fn opened_folders_show_their_contents_sorted_underneath() {
        let entries = vec![
            entry(r"C:\d\b", true, 0),
            entry(r"C:\d\a", true, 0),
            entry(r"C:\d\z.txt", false, 0),
            entry(r"C:\d\a\y.txt", false, 1),
            entry(r"C:\d\a\inner", true, 1),
            entry(r"C:\d\a\inner\deep.txt", false, 2),
            entry(r"C:\d\b\x.txt", false, 1),
        ];
        let by_name = |a: &usize, b: &usize| entries[*a].name_lower.cmp(&entries[*b].name_lower);
        let top = vec![1, 0, 2];
        let inner = vec![3, 4, 5, 6];
        let names = |view: Vec<usize>| view.into_iter().map(|i| entries[i].name.as_str()).collect::<Vec<_>>();

        // Only `a` is open: its contents, sorted, sit under it; `b`'s stay hidden.
        let open = HashSet::from([PathBuf::from(r"C:\d\a")]);
        assert_eq!(names(nest_rows(&entries, top.clone(), inner.clone(), &open, &by_name)), ["a", "inner", "y.txt", "b", "z.txt"]);

        // Opening `inner` too shows its file one level further in.
        let open = HashSet::from([PathBuf::from(r"C:\d\a"), PathBuf::from(r"C:\d\a\inner")]);
        assert_eq!(
            names(nest_rows(&entries, top.clone(), inner.clone(), &open, &by_name)),
            ["a", "inner", "deep.txt", "y.txt", "b", "z.txt"]
        );

        // A folder inside a closed one stays hidden even when marked open.
        let open = HashSet::from([PathBuf::from(r"C:\d\a\inner"), PathBuf::from(r"C:\d\b")]);
        assert_eq!(names(nest_rows(&entries, top, inner, &open, &by_name)), ["a", "b", "x.txt", "z.txt"]);
    }

    #[test]
    fn sort_keys_round_trip_through_their_saved_number() {
        for key in SortKey::ALL {
            assert!(SortKey::ALL[key.index() as usize] == key);
        }
    }
}
