// What QuickSort remembers between launches: the window, how files are
// shown, the open tabs and the folders pinned to the sidebar. It is a small
// "key=value" text file in %APPDATA%\QuickSort.

use crate::Place;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    thread,
};

/// How a tab at one of the app's own pages is written in the file ('*'
/// can't be in a path).
const HOME_MARK: &str = "*home*";
const BIN_MARK: &str = "*bin*";
const NETWORK_MARK: &str = "*network*";

/// How one tab shows its folders: sort order, and list or thumbnails.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabView {
    /// As `Settings::sort_key`.
    pub sort_key: u8,
    pub sort_asc: bool,
    pub grid: bool,
}

/// One open tab: where it is and, if known, how it shows things.
pub type SavedTab = (Place, Option<TabView>);

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
    /// The tab in use's sort and view, for tabs saved without their own:
    /// 0 = name, 1 = date modified, 2 = type, 3 = size.
    pub sort_key: u8,
    pub sort_asc: bool,
    pub show_hidden: bool,
    pub grid_view: bool,
    /// 0 = follow Windows, 1 = light, 2 = dark.
    pub theme: u8,
    pub zoom: f32,
    pub preview: bool,
    pub folder_sizes: bool,
    /// Open tabs in order.
    pub tabs: Vec<SavedTab>,
    pub active_tab: usize,
    /// The second pane's tab, if the window was split.
    pub second_pane: Option<SavedTab>,
    pub pinned: Vec<PathBuf>,
    /// Use the standard Windows title bar instead of the app's own.
    pub native_frame: bool,
    /// Share of the list's width for Name, Date Modified, Size and Kind.
    pub columns: [f32; 4],
    /// Look for a new version once a day.
    pub auto_update: bool,
    /// When that was last done, in seconds since 1970.
    pub update_checked: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            width: 1100.0,
            height: 700.0,
            maximized: false,
            sort_key: 0,
            sort_asc: true,
            show_hidden: false,
            grid_view: false,
            theme: 0,
            zoom: 1.0,
            preview: false,
            folder_sizes: false,
            tabs: Vec::new(),
            active_tab: 0,
            second_pane: None,
            pinned: Vec::new(),
            native_frame: false,
            columns: crate::list::DEFAULT_COLUMNS,
            auto_update: true,
            update_checked: 0,
        }
    }
}

/// Column shares as "0.460,0.240,0.120,0.180"; anything else, or a share
/// too small to see, gives the default widths.
fn parse_columns(text: &str) -> Option<[f32; 4]> {
    let parts: Vec<f32> = text.split(',').map(|p| p.trim().parse::<f32>()).collect::<Result<_, _>>().ok()?;
    let columns: [f32; 4] = parts.try_into().ok()?;
    columns.iter().all(|c| c.is_finite() && (0.03..=1.0).contains(c)).then_some(columns)
}

fn location_text(location: &Place) -> String {
    match location {
        Place::Folder(path) => path.display().to_string(),
        Place::Home => HOME_MARK.to_owned(),
        Place::Bin => BIN_MARK.to_owned(),
        Place::Network => NETWORK_MARK.to_owned(),
    }
}

/// A tab as "place|sort,rising,grid" ('|' can't be in a path).
fn tab_text((place, view): &SavedTab) -> String {
    let mut text = location_text(place);
    if let Some(v) = view {
        text += &format!("|{},{},{}", v.sort_key, u8::from(v.sort_asc), u8::from(v.grid));
    }
    text
}

fn parse_tab(text: &str) -> SavedTab {
    let (place, view) = match text.split_once('|') {
        Some((place, view)) => (place, view),
        None => (text, ""),
    };
    let numbers: Vec<u8> = view.split(',').filter_map(|n| n.trim().parse().ok()).collect();
    let view = match numbers[..] {
        [key, asc, grid] => Some(TabView { sort_key: key.min(3), sort_asc: asc != 0, grid: grid != 0 }),
        _ => None,
    };
    (parse_location(place), view)
}

fn parse_location(text: &str) -> Place {
    match text {
        HOME_MARK => Place::Home,
        BIN_MARK => Place::Bin,
        NETWORK_MARK => Place::Network,
        path => Place::Folder(PathBuf::from(path)),
    }
}

impl Settings {
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let mut line = |key: &str, value: String| {
            out.push_str(key);
            out.push('=');
            out.push_str(&value);
            out.push('\n');
        };
        line("width", self.width.round().to_string());
        line("height", self.height.round().to_string());
        line("maximized", self.maximized.to_string());
        line("sort_key", self.sort_key.to_string());
        line("sort_asc", self.sort_asc.to_string());
        line("show_hidden", self.show_hidden.to_string());
        line("grid_view", self.grid_view.to_string());
        line("theme", self.theme.to_string());
        line("zoom", format!("{:.2}", self.zoom));
        line("preview", self.preview.to_string());
        line("folder_sizes", self.folder_sizes.to_string());
        line("native_frame", self.native_frame.to_string());
        line("columns", self.columns.map(|c| format!("{c:.3}")).join(","));
        line("auto_update", self.auto_update.to_string());
        line("update_checked", self.update_checked.to_string());
        for tab in &self.tabs {
            line("tab", tab_text(tab));
        }
        line("active_tab", self.active_tab.to_string());
        if let Some(tab) = &self.second_pane {
            line("second_pane", tab_text(tab));
        }
        for path in &self.pinned {
            line("pin", path.display().to_string());
        }
        out
    }

    /// Read settings text. Anything missing or unreadable keeps its default,
    /// so an old or damaged file can never stop the app from starting.
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let flag = value == "true";
            match key {
                "width" => s.width = value.parse().unwrap_or(s.width),
                "height" => s.height = value.parse().unwrap_or(s.height),
                "maximized" => s.maximized = flag,
                "sort_key" => s.sort_key = value.parse().unwrap_or(0),
                "sort_asc" => s.sort_asc = flag,
                "show_hidden" => s.show_hidden = flag,
                "grid_view" => s.grid_view = flag,
                "theme" => s.theme = value.parse().unwrap_or(0),
                "zoom" => s.zoom = value.parse().unwrap_or(1.0),
                "preview" => s.preview = flag,
                "folder_sizes" => s.folder_sizes = flag,
                "native_frame" => s.native_frame = flag,
                "columns" => s.columns = parse_columns(value).unwrap_or(s.columns),
                "auto_update" => s.auto_update = flag,
                "update_checked" => s.update_checked = value.parse().unwrap_or(0),
                "tab" if !value.is_empty() => s.tabs.push(parse_tab(value)),
                "active_tab" => s.active_tab = value.parse().unwrap_or(0),
                "second_pane" if !value.is_empty() => s.second_pane = Some(parse_tab(value)),
                "pin" if !value.is_empty() => s.pinned.push(PathBuf::from(value)),
                _ => {}
            }
        }
        // Keep everything inside sensible limits whatever the file said.
        s.width = s.width.clamp(600.0, 10_000.0);
        s.height = s.height.clamp(300.0, 10_000.0);
        s.zoom = s.zoom.clamp(0.5, 3.0);
        s.sort_key = s.sort_key.min(3);
        s.theme = s.theme.min(2);
        s.tabs.truncate(40);
        s.active_tab = s.active_tab.min(s.tabs.len().saturating_sub(1));
        s
    }

    /// Read the saved settings. This is the one read that happens before the
    /// window exists (its size has to be known first); the file is tiny and
    /// lives on the local profile.
    pub fn load() -> Self {
        file("settings.txt").and_then(|f| fs::read_to_string(f).ok()).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    /// Write now, on the calling thread: only for when the app is closing.
    pub fn save_now(&self) {
        if let Some(path) = file("settings.txt") {
            write_file(&path, &self.to_text());
        }
    }
}

/// A file in QuickSort's own settings folder.
pub fn file(name: &str) -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("QuickSort").join(name))
}

/// Write the whole file through a temporary one, so a crash or a full disk
/// can't leave half a file behind.
fn write_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, text).is_ok() && fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Save `text` to `path` on a worker thread. `latest` counts the saves asked
/// for so far for this file: if a newer one was asked for before this one got
/// its turn, this one steps aside, so an old copy can never land last.
pub fn write_in_background(path: PathBuf, text: String, latest: &'static AtomicU64) {
    let mine = latest.fetch_add(1, SeqCst) + 1;
    thread::spawn(move || {
        let _turn = WRITE_LOCK.lock();
        if latest.load(SeqCst) == mine {
            write_file(&path, &text);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_a_round_trip() {
        let s = Settings {
            width: 1280.0,
            height: 720.0,
            maximized: true,
            sort_key: 3,
            sort_asc: false,
            show_hidden: true,
            grid_view: true,
            theme: 2,
            zoom: 1.25,
            preview: true,
            folder_sizes: true,
            tabs: vec![
                (Place::Home, None),
                (
                    Place::Folder(PathBuf::from(r"C:\Users\me\My = odd folder")),
                    Some(TabView { sort_key: 1, sort_asc: false, grid: true }),
                ),
                (Place::Folder(PathBuf::from(r"\\nas\share")), Some(TabView { sort_key: 3, sort_asc: true, grid: false })),
                (Place::Bin, None),
                (Place::Network, None),
            ],
            active_tab: 1,
            second_pane: Some((Place::Folder(PathBuf::from(r"D:\")), Some(TabView { sort_key: 0, sort_asc: true, grid: true }))),
            pinned: vec![PathBuf::from(r"D:\Work")],
            native_frame: true,
            columns: [0.5, 0.2, 0.125, 0.175],
            auto_update: false,
            update_checked: 1_797_000_000,
        };
        assert_eq!(Settings::parse(&s.to_text()), s);
        let home_pane = Settings { second_pane: Some((Place::Home, None)), ..Settings::default() };
        assert_eq!(Settings::parse(&home_pane.to_text()), home_pane);
    }

    #[test]
    fn a_tab_saved_before_it_had_a_view_of_its_own_still_opens() {
        let s = Settings::parse("tab=C:\\Work\ntab=*home*\ntab=D:\\Photos|9,1,1\ntab=E:\\x|garbage\n");
        assert_eq!(s.tabs[0], (Place::Folder(PathBuf::from(r"C:\Work")), None));
        assert_eq!(s.tabs[1], (Place::Home, None));
        assert_eq!(s.tabs[2], (Place::Folder(PathBuf::from(r"D:\Photos")), Some(TabView { sort_key: 3, sort_asc: true, grid: true })));
        assert_eq!(s.tabs[3], (Place::Folder(PathBuf::from(r"E:\x")), None));
    }

    #[test]
    fn a_damaged_file_falls_back_to_safe_values() {
        let s = Settings::parse("width=banana\nheight=5\nzoom=99\nsort_key=200\nactive_tab=7\nnonsense\ntheme=9\n");
        assert_eq!((s.width, s.height), (1100.0, 300.0));
        assert_eq!((s.zoom, s.sort_key, s.theme, s.active_tab), (3.0, 3, 2, 0));
        assert_eq!(Settings::parse(""), Settings::default());
        for bad in ["columns=0.5,0.2", "columns=a,b,c,d", "columns=0.5,0.2,0.0,0.3", "columns=NaN,0.2,0.2,0.2"] {
            assert_eq!(Settings::parse(bad).columns, crate::list::DEFAULT_COLUMNS, "{bad}");
        }
    }

    #[test]
    fn only_the_newest_background_save_is_written() {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("quicksort-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("recent.txt");
        // Hold the lock so every save is queued before any of them runs.
        let turn = WRITE_LOCK.lock().unwrap();
        for i in 0..20 {
            write_in_background(path.clone(), format!("save {i}"), &COUNT);
        }
        drop(turn);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while fs::read_to_string(&path).ok().as_deref() != Some("save 19") {
            assert!(std::time::Instant::now() < deadline, "the newest save never landed");
            thread::sleep(std::time::Duration::from_millis(10));
        }
        thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(fs::read_to_string(&path).unwrap(), "save 19");
        let _ = fs::remove_dir_all(&dir);
    }
}
