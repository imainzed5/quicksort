// Noticing when a folder on screen changes on disk, so its list can refresh
// by itself: the folder, and the folders opened up inside it in the list.
//
// Windows reports changes the moment they happen (a file added, removed,
// renamed, written to or resized), so nothing is polled. One watch per tab
// covers its folder and everything inside it; changes in folders that are
// not on screen (say a build churning away in a closed-up folder) are
// passed over. Only a folder that can't be watched that way, as on some
// network shares, falls back to checking the "modified" stamps of what is
// on screen about once a second. Everything here runs on one thread of its own.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc::Sender},
    thread,
    time::{Duration, Instant, SystemTime},
};

use eframe::egui;

use crate::{
    fsops::Msg,
    win::{DirWatch, Seen, wait_for_change},
};

/// What one tab is showing: its folder, the folders opened up inside it
/// that can be seen, and the id of the listing showing them.
#[derive(Clone, Debug, PartialEq)]
pub struct Wanted {
    pub tab: u64,
    pub folder: PathBuf,
    pub open: Vec<PathBuf>,
    pub generation: u64,
}

/// The folders to keep an eye on. A tab with nothing to watch simply has
/// no entry.
pub type Watched = Arc<Mutex<Vec<Wanted>>>;

/// How long to let changes pile up before reporting them: a program writing
/// a thousand files should cause a few refreshes, not a thousand.
const QUIET: Duration = Duration::from_millis(350);
const POLL: Duration = Duration::from_millis(1200);

struct Watch {
    tab: u64,
    path: PathBuf,
    /// The folders opened up inside it, as paths from it ("sub", "sub\\deeper").
    open: BTreeSet<PathBuf>,
    generation: u64,
    /// None if Windows would not watch this folder; then `stamps` are polled.
    handle: Option<DirWatch>,
    stamps: Vec<Option<SystemTime>>,
    polled: Instant,
    /// A change has been seen and not yet reported.
    pending: bool,
    reported: Instant,
}

impl Watch {
    /// Whether a change to `item` (a path from the folder) shows on screen:
    /// it is in the folder itself or in one opened up inside it.
    fn shows(&self, item: &Path) -> bool {
        match item.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => self.open.contains(parent),
            _ => true,
        }
    }

    /// The "modified" stamps of the folder and the folders open inside it.
    fn read_stamps(&self) -> Vec<Option<SystemTime>> {
        let folders = std::iter::once(self.path.clone()).chain(self.open.iter().map(|o| self.path.join(o)));
        folders.map(|f| fs::metadata(f).and_then(|m| m.modified()).ok()).collect()
    }
}

/// The open folders of `wanted` as paths from its folder.
fn open_inside(wanted: &Wanted) -> BTreeSet<PathBuf> {
    wanted.open.iter().filter_map(|o| o.strip_prefix(&wanted.folder).ok()).map(Path::to_path_buf).collect()
}

pub fn spawn_watcher(watched: Watched, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let mut watches: Vec<Watch> = Vec::new();
        loop {
            // Bring our list in line with what the UI wants watched.
            let wanted = watched.lock().map(|w| w.clone()).unwrap_or_default();
            watches.retain(|w| wanted.iter().any(|x| x.tab == w.tab && x.folder == w.path));
            for x in &wanted {
                let open = open_inside(x);
                match watches.iter_mut().find(|w| w.tab == x.tab) {
                    Some(watch) => {
                        watch.generation = x.generation;
                        if watch.open != open {
                            watch.open = open;
                            watch.stamps = watch.read_stamps();
                        }
                    }
                    None => {
                        let mut watch = Watch {
                            tab: x.tab,
                            path: x.folder.clone(),
                            open,
                            generation: x.generation,
                            handle: DirWatch::new(&x.folder),
                            stamps: Vec::new(),
                            polled: Instant::now(),
                            pending: false,
                            reported: Instant::now(),
                        };
                        watch.stamps = watch.read_stamps();
                        watches.push(watch);
                    }
                }
            }

            // Sleep until something changes, but never long, so a newly
            // opened folder is picked up promptly.
            let with_handle: Vec<usize> = (0..watches.len()).filter(|&i| watches[i].handle.is_some()).collect();
            let wait = if watches.iter().any(|w| w.pending) { 60 } else { 300 };
            let hit = {
                let handles: Vec<&DirWatch> = with_handle.iter().filter_map(|&i| watches[i].handle.as_ref()).collect();
                wait_for_change(&handles, wait)
            };
            if let Some(hit) = hit {
                let watch = &mut watches[with_handle[hit]];
                match watch.handle.as_mut().and_then(DirWatch::take) {
                    Some(Seen::Items(items)) => watch.pending |= items.iter().any(|item| watch.shows(item)),
                    Some(Seen::Lots) => watch.pending = true,
                    // The folder itself went away or can no longer be
                    // watched: refresh, and keep an eye on it by its stamps.
                    None => {
                        watch.handle = None;
                        watch.stamps = watch.read_stamps();
                        watch.pending = true;
                    }
                }
            }

            for watch in &mut watches {
                if watch.handle.is_none() && watch.polled.elapsed() > POLL {
                    watch.polled = Instant::now();
                    let stamps = watch.read_stamps();
                    if stamps != watch.stamps {
                        watch.stamps = stamps;
                        watch.pending = true;
                    }
                }
                if watch.pending && watch.reported.elapsed() > QUIET {
                    watch.pending = false;
                    watch.reported = Instant::now();
                    if tx.send(Msg::DirChanged(watch.generation)).is_err() {
                        return; // The app has closed.
                    }
                    ctx.request_repaint();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn wanted(dir: &Path, open: &[&str], generation: u64) -> Wanted {
        let open = open.iter().map(|o| dir.join(o)).collect();
        Wanted { tab: 1, folder: dir.to_path_buf(), open, generation }
    }

    fn append(file: &Path) {
        use std::io::Write;
        fs::OpenOptions::new().append(true).open(file).and_then(|mut f| f.write_all(b"more")).unwrap();
    }

    fn next_change(rx: &mpsc::Receiver<Msg>, secs: u64) -> Option<u64> {
        match rx.recv_timeout(Duration::from_secs(secs)) {
            Ok(Msg::DirChanged(generation)) => Some(generation),
            _ => None,
        }
    }

    #[test]
    fn adding_and_editing_files_is_reported_for_the_watched_folder() {
        let dir = std::env::temp_dir().join(format!("quicksort-watcher-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("old.txt"), "1").unwrap();

        let watched = Watched::default();
        let (tx, rx) = mpsc::channel();
        spawn_watcher(watched.clone(), tx, egui::Context::default());
        *watched.lock().unwrap() = vec![wanted(&dir, &[], 41)];
        // Give the watcher a moment to pick the folder up.
        thread::sleep(Duration::from_millis(700));
        assert!(rx.try_recv().is_err(), "nothing has changed yet");

        fs::write(dir.join("new.txt"), "x").unwrap();
        assert_eq!(next_change(&rx, 5), Some(41), "a new file went unnoticed");

        // The listing was refreshed under a new id; an edit that changes a
        // file in place (which leaves the folder's own date alone) counts too.
        *watched.lock().unwrap() = vec![wanted(&dir, &[], 42)];
        thread::sleep(Duration::from_millis(700));
        while rx.try_recv().is_ok() {}
        fs::write(dir.join("old.txt"), "a longer text than before").unwrap();
        assert_eq!(next_change(&rx, 5), Some(42), "an edited file went unnoticed");

        // Once nothing is watched, nothing is reported.
        watched.lock().unwrap().clear();
        thread::sleep(Duration::from_millis(700));
        while rx.try_recv().is_ok() {}
        fs::write(dir.join("ignored.txt"), "x").unwrap();
        assert_eq!(next_change(&rx, 1), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn changes_count_in_opened_up_folders_only() {
        let dir = std::env::temp_dir().join(format!("quicksort-watcher-open-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("open").join("deeper")).unwrap();
        fs::create_dir_all(dir.join("closed")).unwrap();
        fs::write(dir.join("closed").join("x.txt"), "1").unwrap();
        fs::write(dir.join("open").join("deeper").join("x.txt"), "1").unwrap();

        let watched = Watched::default();
        let (tx, rx) = mpsc::channel();
        spawn_watcher(watched.clone(), tx, egui::Context::default());
        *watched.lock().unwrap() = vec![wanted(&dir, &["open"], 7)];
        thread::sleep(Duration::from_millis(700));
        while rx.try_recv().is_ok() {}

        // A file growing inside a folder that is closed up, or one level
        // below an open one: nothing on screen changes. (A file added or
        // replaced there changes that folder's own entry, which is on screen.)
        append(&dir.join("closed").join("x.txt"));
        append(&dir.join("open").join("deeper").join("x.txt"));
        assert_eq!(next_change(&rx, 1), None, "a change out of sight was reported");

        // In the opened-up folder: its rows change.
        fs::write(dir.join("open").join("new.txt"), "x").unwrap();
        assert_eq!(next_change(&rx, 5), Some(7), "a change in an opened-up folder went unnoticed");

        // Opening up the deeper folder brings it in sight too.
        *watched.lock().unwrap() = vec![wanted(&dir, &["open", "open\\deeper"], 8)];
        thread::sleep(Duration::from_millis(700));
        while rx.try_recv().is_ok() {}
        append(&dir.join("open").join("deeper").join("x.txt"));
        assert_eq!(next_change(&rx, 5), Some(8), "a change two levels down went unnoticed");
        watched.lock().unwrap().clear();
        thread::sleep(Duration::from_millis(500));
        let _ = fs::remove_dir_all(&dir);
    }
}
