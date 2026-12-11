// Real Windows icons and thumbnails, fetched in the background.
//
// The list asks for a picture by key. If it isn't ready, the row draws a
// placeholder and a worker thread fetches it; the row picks it up on a later
// frame. Nothing here ever makes the window wait.
//
// Three things keep it light. Requests for rows that have scrolled out of
// sight are dropped instead of fetched. Icons and thumbnails have their own
// workers, so a slow video thumbnail never holds up plain icons. And the
// pictures kept in memory have a budget: when it is used up, the ones not
// looked at for longest go first.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc::Sender},
    thread,
    time::{Duration, Instant},
};

use eframe::egui;

use crate::{
    fsops::Msg,
    shell::{self, Fetch, Pixels},
};

/// Pixel size requested for list icons (drawn at 16 points; larger keeps
/// them sharp on high-DPI screens).
pub const ICON_PX: i32 = 32;
/// Pixel size requested for the large file icons on the Home page.
pub const BIG_ICON_PX: i32 = 64;
/// Pixel size requested for thumbnails in the grid.
pub const THUMB_PX: i32 = 160;
/// Pixel size requested for the picture in the preview pane.
pub const PREVIEW_PX: i32 = 512;

/// Memory the cached pictures may take before the least recently used go.
const BUDGET_BYTES: usize = 160 * 1024 * 1024;
/// Pixel data turned into textures per frame, so a screenful of thumbnails
/// arriving together doesn't cause one long frame.
const UPLOAD_BYTES_PER_FRAME: usize = 3 * 1024 * 1024;
/// How long to wait before asking again for a picture Windows could not make.
const RETRY_AFTER: Duration = Duration::from_secs(30);

struct Job {
    key: String,
    path: PathBuf,
    size: i32,
    fetch: Fetch,
}

enum Slot {
    /// Asked for; `wanted` is the last frame a row needed it.
    Pending { wanted: u64 },
    Ready { texture: egui::TextureHandle, bytes: usize, used: u64 },
    Failed { at: Instant },
}

/// Newest request last; workers take from the end so what is on screen now
/// is fetched before what was asked for earlier.
type Queue = Arc<(Mutex<Vec<Job>>, Condvar)>;

pub struct IconCache {
    slots: HashMap<String, Slot>,
    icon_queue: Queue,
    thumb_queue: Queue,
    /// Pictures that have arrived but are not textures yet.
    arrived: VecDeque<(String, Option<Pixels>)>,
    frame: u64,
    bytes: usize,
}

fn spawn_workers(count: usize, tx: &Sender<Msg>, ctx: &egui::Context) -> Queue {
    let queue = Queue::default();
    for _ in 0..count {
        let (queue, tx, ctx) = (queue.clone(), tx.clone(), ctx.clone());
        thread::spawn(move || {
            let _com = shell::ComInit::new();
            loop {
                let job = {
                    let (jobs, wake) = &*queue;
                    // A worker that panicked while holding the lock must not
                    // take the others (or the UI) down with it.
                    let mut jobs = jobs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    loop {
                        match jobs.pop() {
                            Some(job) => break job,
                            None => jobs = wake.wait(jobs).unwrap_or_else(|poisoned| poisoned.into_inner()),
                        }
                    }
                };
                let pixels = shell::load_image(&job.path, job.size, job.fetch);
                if tx.send(Msg::Image(job.key, pixels)).is_err() {
                    return; // The app has closed.
                }
                ctx.request_repaint();
            }
        });
    }
    queue
}

impl IconCache {
    pub fn new(tx: Sender<Msg>, ctx: egui::Context) -> Self {
        Self {
            slots: HashMap::new(),
            icon_queue: spawn_workers(2, &tx, &ctx),
            thumb_queue: spawn_workers(3, &tx, &ctx),
            arrived: VecDeque::new(),
            frame: 0,
            bytes: 0,
        }
    }

    /// The picture for `key` if it is ready; otherwise it is requested.
    pub fn get(&mut self, key: &str, path: &Path, size: i32, fetch: Fetch) -> Option<egui::TextureHandle> {
        match self.slots.get_mut(key) {
            Some(Slot::Ready { texture, used, .. }) => {
                *used = self.frame;
                return Some(texture.clone());
            }
            Some(Slot::Pending { wanted }) => {
                *wanted = self.frame;
                return None;
            }
            Some(Slot::Failed { at }) if at.elapsed() < RETRY_AFTER => return None,
            Some(Slot::Failed { .. }) | None => {}
        }
        let queue = if fetch == Fetch::Icon { &self.icon_queue } else { &self.thumb_queue };
        queue
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Job { key: key.to_owned(), path: path.to_path_buf(), size, fetch });
        queue.1.notify_one();
        self.slots.insert(key.to_owned(), Slot::Pending { wanted: self.frame });
        None
    }

    /// Whether the picture for `key` has been asked for and is still on its way.
    pub fn is_pending(&self, key: &str) -> bool {
        matches!(self.slots.get(key), Some(Slot::Pending { .. }))
    }

    /// A worker finished a picture. It becomes a texture on a later frame.
    pub fn arrived(&mut self, key: String, pixels: Option<Pixels>) {
        self.arrived.push_back((key, pixels));
    }

    /// Once per frame, before anything is drawn: turn arrived pictures into
    /// textures (a limited amount each frame), forget requests nobody is
    /// waiting for any more, and keep within the memory budget.
    pub fn begin_frame(&mut self, ctx: &egui::Context) {
        self.frame += 1;

        let mut uploaded = 0;
        while uploaded < UPLOAD_BYTES_PER_FRAME {
            let Some((key, pixels)) = self.arrived.pop_front() else { break };
            let slot = match pixels {
                Some(p) => {
                    let bytes = p.rgba.len();
                    uploaded += bytes;
                    self.bytes += bytes;
                    let image = egui::ColorImage::from_rgba_premultiplied([p.width, p.height], &p.rgba);
                    let texture = ctx.load_texture(&key, image, egui::TextureOptions::LINEAR);
                    Slot::Ready { texture, bytes, used: self.frame }
                }
                None => Slot::Failed { at: Instant::now() },
            };
            if let Some(Slot::Ready { bytes, .. }) = self.slots.insert(key, slot) {
                self.bytes -= bytes;
            }
        }
        if !self.arrived.is_empty() {
            ctx.request_repaint();
        }

        self.drop_stale_requests();
        if self.bytes > BUDGET_BYTES {
            self.evict();
        }
    }

    /// Take requests out of the queues if no row has needed them for a couple
    /// of frames: the user has scrolled past, or left the folder.
    fn drop_stale_requests(&mut self) {
        let frame = self.frame;
        for queue in [&self.icon_queue, &self.thumb_queue] {
            let mut jobs = queue.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if jobs.is_empty() {
                continue;
            }
            let slots = &mut self.slots;
            jobs.retain(|job| {
                let fresh = matches!(slots.get(&job.key), Some(Slot::Pending { wanted }) if wanted + 2 >= frame);
                if !fresh {
                    // Forgotten entirely, so it is simply asked for again if
                    // it ever comes back into view.
                    slots.remove(&job.key);
                }
                fresh
            });
        }
    }

    /// Let go of the pictures not drawn for longest until a quarter of the
    /// budget is free again. Anything on screen right now is kept.
    fn evict(&mut self) {
        let mut idle: Vec<(u64, usize, String)> = self
            .slots
            .iter()
            .filter_map(|(key, slot)| match slot {
                Slot::Ready { used, bytes, .. } if *used + 1 < self.frame => Some((*used, *bytes, key.clone())),
                _ => None,
            })
            .collect();
        idle.sort_unstable();
        for (_, bytes, key) in idle {
            if self.bytes <= BUDGET_BYTES / 4 * 3 {
                break;
            }
            self.slots.remove(&key);
            self.bytes -= bytes;
        }
    }

    #[cfg(test)]
    fn queued(&self) -> usize {
        self.icon_queue.0.lock().unwrap().len() + self.thumb_queue.0.lock().unwrap().len()
    }
}

/// Which icon a list row needs. Most files share one icon per type, so the
/// key is the extension; programs and shortcuts each carry their own.
pub fn icon_key(is_dir: bool, ext: &str, path: &Path) -> String {
    if is_dir {
        "icon:folder".to_owned()
    } else if matches!(ext, "exe" | "lnk" | "ico" | "url" | "msi" | "scr" | "cur" | "ani" | "appref-ms") {
        format!("icon:{}", path.display())
    } else {
        format!("icon:.{ext}")
    }
}

/// Which thumbnail a grid cell needs: one per file, renewed when the file's
/// modified time (`stamp`, in seconds) changes.
pub fn thumb_key(path: &Path, stamp: u64) -> String {
    format!("thumb:{}:{stamp}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn pixels(side: usize) -> Option<Pixels> {
        Some(Pixels { width: side, height: side, rgba: vec![255; side * side * 4] })
    }

    /// A cache whose workers never get anything to do (nothing is queued by
    /// the tests that use it), so results can be fed in by hand.
    fn cache() -> (IconCache, egui::Context) {
        let (tx, _rx) = mpsc::channel();
        let ctx = egui::Context::default();
        (IconCache::new(tx, ctx.clone()), ctx)
    }

    #[test]
    fn keys_share_icons_by_type_but_not_for_programs() {
        let doc = Path::new(r"C:\a\notes.txt");
        assert_eq!(icon_key(false, "txt", doc), "icon:.txt");
        assert_eq!(icon_key(true, "", Path::new(r"C:\a")), "icon:folder");
        assert_eq!(icon_key(false, "exe", Path::new(r"C:\a\app.exe")), r"icon:C:\a\app.exe");
        assert_ne!(thumb_key(doc, 1), thumb_key(doc, 2), "a changed file needs a new thumbnail");
    }

    #[test]
    fn the_least_recently_used_pictures_go_when_the_budget_is_full() {
        let (mut cache, ctx) = cache();
        // Each picture is 4 MB, so the budget fits 40 of them.
        let side = 1024;
        for i in 0..60 {
            cache.arrived(format!("pic{i}"), pixels(side));
            // Keep the very first one in use the whole time.
            cache.begin_frame(&ctx);
            if let Some(Slot::Ready { used, .. }) = cache.slots.get_mut("pic0") {
                *used = cache.frame;
            }
        }
        assert!(cache.bytes <= BUDGET_BYTES, "over budget: {} bytes", cache.bytes);
        assert!(matches!(cache.slots.get("pic0"), Some(Slot::Ready { .. })), "a picture in use was dropped");
        assert!(matches!(cache.slots.get("pic59"), Some(Slot::Ready { .. })), "the newest picture was dropped");
        assert!(!cache.slots.contains_key("pic1"), "the oldest idle picture should have gone first");
        let counted: usize = cache.slots.values().map(|s| if let Slot::Ready { bytes, .. } = s { *bytes } else { 0 }).sum();
        assert_eq!(counted, cache.bytes, "the running total drifted from the truth");
    }

    #[test]
    fn requests_nobody_wants_any_more_are_dropped() {
        let (tx, _rx) = mpsc::channel::<Msg>();
        let ctx = egui::Context::default();
        // No workers here, so the queue can be inspected at leisure.
        let mut cache = IconCache {
            slots: HashMap::new(),
            icon_queue: Queue::default(),
            thumb_queue: Queue::default(),
            arrived: VecDeque::new(),
            frame: 0,
            bytes: 0,
        };
        drop(tx);
        cache.begin_frame(&ctx);
        assert!(cache.get("icon:.a", Path::new("a.a"), ICON_PX, Fetch::Icon).is_none());
        assert!(cache.get("thumb:b", Path::new("b.png"), THUMB_PX, Fetch::Thumbnail).is_none());
        assert_eq!(cache.queued(), 2);

        // The icon's row stays on screen; the thumbnail's row scrolls away.
        for _ in 0..4 {
            cache.begin_frame(&ctx);
            cache.get("icon:.a", Path::new("a.a"), ICON_PX, Fetch::Icon);
        }
        assert_eq!(cache.queued(), 1, "the scrolled-away request should be gone");
        assert!(!cache.slots.contains_key("thumb:b"));
        // Coming back into view asks for it again.
        cache.get("thumb:b", Path::new("b.png"), THUMB_PX, Fetch::Thumbnail);
        assert_eq!(cache.queued(), 2);
    }

    #[test]
    fn a_picture_that_failed_is_not_asked_for_again_straight_away() {
        let (mut cache, ctx) = cache();
        cache.arrived("icon:.zzz".to_owned(), None);
        cache.begin_frame(&ctx);
        assert!(cache.get("icon:.zzz", Path::new("x.zzz"), ICON_PX, Fetch::Icon).is_none());
        assert!(matches!(cache.slots.get("icon:.zzz"), Some(Slot::Failed { .. })));
    }
}
