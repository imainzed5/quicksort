// Noticing when a folder on screen changes on disk, so its list can refresh
// by itself.
//
// Windows reports changes the moment they happen (a file added, removed,
// renamed, written to or resized), so nothing is polled. Only a folder that
// can't be watched that way, as on some network shares, falls back to
// checking its "modified" stamp about once a second. Everything here runs
// on one thread of its own.

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc::Sender},
    thread,
    time::{Duration, Instant, SystemTime},
};

use eframe::egui;

use crate::{
    fsops::Msg,
    win::{ChangeWatch, wait_for_change},
};

/// The folders to keep an eye on: (tab id, folder, id of the listing that is
/// showing it). A tab with nothing to watch simply has no entry.
pub type Watched = Arc<Mutex<Vec<(u64, PathBuf, u64)>>>;

/// How long to let changes pile up before reporting them: a program writing
/// a thousand files should cause a few refreshes, not a thousand.
const QUIET: Duration = Duration::from_millis(350);
const POLL: Duration = Duration::from_millis(1200);

struct Watch {
    tab: u64,
    path: PathBuf,
    generation: u64,
    /// None if Windows would not watch this folder; then `stamp` is polled.
    handle: Option<ChangeWatch>,
    stamp: Option<SystemTime>,
    polled: Instant,
    /// A change has been seen and not yet reported.
    pending: bool,
    reported: Instant,
}

fn stamp_of(path: &std::path::Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

pub fn spawn_watcher(watched: Watched, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let mut watches: Vec<Watch> = Vec::new();
        loop {
            // Bring our list in line with what the UI wants watched.
            let wanted = watched.lock().map(|w| w.clone()).unwrap_or_default();
            watches.retain(|w| wanted.iter().any(|(tab, path, _)| *tab == w.tab && *path == w.path));
            for (tab, path, generation) in wanted {
                match watches.iter_mut().find(|w| w.tab == tab) {
                    Some(watch) => watch.generation = generation,
                    None => watches.push(Watch {
                        tab,
                        generation,
                        handle: ChangeWatch::new(&path),
                        stamp: stamp_of(&path),
                        path,
                        polled: Instant::now(),
                        pending: false,
                        reported: Instant::now(),
                    }),
                }
            }

            // Sleep until something changes, but never long, so a newly
            // opened folder is picked up promptly.
            let with_handle: Vec<usize> = (0..watches.len()).filter(|&i| watches[i].handle.is_some()).collect();
            let wait = if watches.iter().any(|w| w.pending) { 60 } else { 300 };
            let hit = {
                let handles: Vec<&ChangeWatch> =
                    with_handle.iter().filter_map(|&i| watches[i].handle.as_ref()).collect();
                let hit = wait_for_change(&handles, wait);
                if let Some(hit) = hit {
                    handles[hit].rearm();
                }
                hit
            };
            if let Some(hit) = hit {
                watches[with_handle[hit]].pending = true;
            }

            for watch in &mut watches {
                if watch.handle.is_none() && watch.polled.elapsed() > POLL {
                    watch.polled = Instant::now();
                    let stamp = stamp_of(&watch.path);
                    if stamp != watch.stamp {
                        watch.stamp = stamp;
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
        *watched.lock().unwrap() = vec![(1, dir.clone(), 41)];
        // Give the watcher a moment to pick the folder up.
        thread::sleep(Duration::from_millis(700));
        assert!(rx.try_recv().is_err(), "nothing has changed yet");

        fs::write(dir.join("new.txt"), "x").unwrap();
        assert_eq!(next_change(&rx, 5), Some(41), "a new file went unnoticed");

        // The listing was refreshed under a new id; an edit that changes a
        // file in place (which leaves the folder's own date alone) counts too.
        *watched.lock().unwrap() = vec![(1, dir.clone(), 42)];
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
}
