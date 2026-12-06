// Real Windows icons and thumbnails, fetched in the background.
//
// The list asks for a picture by key. If it isn't ready, the row draws a
// placeholder and two worker threads fetch it; the row picks it up on a later
// frame. Nothing here ever makes the window wait.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc::Sender},
    thread,
    time::UNIX_EPOCH,
};

use eframe::egui;

use crate::{
    fsops::{Entry, Msg},
    shell::{self, Pixels},
};

/// Pixel size requested for list icons (drawn at 16 points; larger keeps
/// them sharp on high-DPI screens).
pub const ICON_PX: i32 = 32;
/// Pixel size requested for thumbnails in the grid.
pub const THUMB_PX: i32 = 160;

struct Job {
    key: String,
    path: PathBuf,
    size: i32,
    icon_only: bool,
}

enum Slot {
    Pending,
    Ready(egui::TextureHandle),
    Failed,
}

pub struct IconCache {
    slots: HashMap<String, Slot>,
    /// Newest request last; workers take from the end so what is on screen
    /// now is fetched before what was scrolled past.
    queue: Arc<(Mutex<Vec<Job>>, Condvar)>,
}

impl IconCache {
    pub fn new(tx: Sender<Msg>, ctx: egui::Context) -> Self {
        let queue: Arc<(Mutex<Vec<Job>>, Condvar)> = Arc::default();
        for _ in 0..2 {
            let (queue, tx, ctx) = (queue.clone(), tx.clone(), ctx.clone());
            thread::spawn(move || {
                let _com = shell::ComInit::new();
                loop {
                    let job = {
                        let (jobs, wake) = &*queue;
                        let mut jobs = jobs.lock().unwrap();
                        loop {
                            match jobs.pop() {
                                Some(job) => break job,
                                None => jobs = wake.wait(jobs).unwrap(),
                            }
                        }
                    };
                    let pixels = shell::load_image(&job.path, job.size, job.icon_only);
                    if tx.send(Msg::Image(job.key, pixels)).is_err() {
                        return; // The app has closed.
                    }
                    ctx.request_repaint();
                }
            });
        }
        Self { slots: HashMap::new(), queue }
    }

    /// The picture for `key` if it is ready; otherwise it is requested (once).
    pub fn get(&mut self, key: String, path: &Path, size: i32, icon_only: bool) -> Option<egui::TextureHandle> {
        match self.slots.get(&key) {
            Some(Slot::Ready(texture)) => Some(texture.clone()),
            Some(Slot::Pending | Slot::Failed) => None,
            None => {
                let (jobs, wake) = &*self.queue;
                jobs.lock().unwrap().push(Job { key: key.clone(), path: path.to_path_buf(), size, icon_only });
                wake.notify_one();
                self.slots.insert(key, Slot::Pending);
                None
            }
        }
    }

    /// A worker finished: keep the picture as a texture the UI can draw.
    pub fn store(&mut self, ctx: &egui::Context, key: String, pixels: Option<Pixels>) {
        // Thumbnails add up; start again rather than grow without limit.
        if self.slots.len() > 6000 {
            self.slots.retain(|_, slot| matches!(slot, Slot::Pending));
        }
        let slot = match pixels {
            Some(p) => {
                let image = egui::ColorImage::from_rgba_premultiplied([p.width, p.height], &p.rgba);
                Slot::Ready(ctx.load_texture(&key, image, egui::TextureOptions::LINEAR))
            }
            None => Slot::Failed,
        };
        self.slots.insert(key, slot);
    }
}

/// Which icon a list row needs. Most files share one icon per type, so the
/// key is the extension; programs and shortcuts each carry their own.
pub fn icon_key(e: &Entry) -> String {
    if e.is_dir {
        "icon:folder".to_owned()
    } else if matches!(e.ext.as_str(), "exe" | "lnk" | "ico" | "url" | "msi" | "scr" | "cur" | "ani" | "appref-ms") {
        format!("icon:{}", e.path.display())
    } else {
        format!("icon:.{}", e.ext)
    }
}

/// Which thumbnail a grid cell needs: one per file, renewed when it changes.
pub fn thumb_key(e: &Entry) -> String {
    let stamp = e.modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    format!("thumb:{}:{stamp}", e.path.display())
}
