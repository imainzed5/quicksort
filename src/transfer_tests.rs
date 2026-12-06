use super::*;
use std::{sync::mpsc, time::Duration};

/// A fresh empty folder for one test, removed again when dropped.
struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("quickfiles-xfer-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn paste(src: &Path, dest_dir: &Path, cut: bool, on_conflict: OnConflict) -> io::Result<bool> {
    paste_item(src, dest_dir, cut, on_conflict, &Progress::default())
}

fn request(sources: Vec<PathBuf>, dest_dir: &Path, cut: bool, on_conflict: OnConflict) -> PasteRequest {
    PasteRequest { sources, dest_dir: dest_dir.to_path_buf(), cut, on_conflict }
}

fn read(path: PathBuf) -> String {
    fs::read_to_string(path).unwrap()
}

/// src/f.txt = "new" and dst/f.txt = "old".
fn clash_setup(tag: &str) -> (TempDir, PathBuf, PathBuf) {
    let t = TempDir::new(tag);
    let (src_dir, dst_dir) = (t.0.join("src"), t.0.join("dst"));
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();
    fs::write(src_dir.join("f.txt"), "new").unwrap();
    fs::write(dst_dir.join("f.txt"), "old").unwrap();
    (t, src_dir, dst_dir)
}

#[test]
fn keep_both_never_overwrites() {
    let (_t, src_dir, dst_dir) = clash_setup("keepboth");
    assert!(paste(&src_dir.join("f.txt"), &dst_dir, false, OnConflict::KeepBoth).unwrap());
    assert_eq!(read(src_dir.join("f.txt")), "new");
    assert_eq!(read(dst_dir.join("f.txt")), "old");
    assert_eq!(read(dst_dir.join("f (2).txt")), "new");
}

#[test]
fn replace_overwrites_the_existing_file() {
    let (_t, src_dir, dst_dir) = clash_setup("replace");
    assert!(paste(&src_dir.join("f.txt"), &dst_dir, false, OnConflict::Replace).unwrap());
    assert_eq!(read(dst_dir.join("f.txt")), "new");
    assert!(!dst_dir.join("f (2).txt").exists());
    assert!(src_dir.join("f.txt").exists());
}

#[test]
fn skip_leaves_both_sides_alone() {
    let (_t, src_dir, dst_dir) = clash_setup("skip");
    assert!(!paste(&src_dir.join("f.txt"), &dst_dir, true, OnConflict::Skip).unwrap());
    assert_eq!(read(dst_dir.join("f.txt")), "old");
    assert_eq!(read(src_dir.join("f.txt")), "new");
}

#[test]
fn move_with_replace_overwrites_and_removes_source() {
    let (_t, src_dir, dst_dir) = clash_setup("movereplace");
    assert!(paste(&src_dir.join("f.txt"), &dst_dir, true, OnConflict::Replace).unwrap());
    assert_eq!(read(dst_dir.join("f.txt")), "new");
    assert!(!src_dir.join("f.txt").exists());
}

#[test]
fn replace_merges_folders() {
    let t = TempDir::new("merge");
    fs::create_dir_all(t.0.join("src/d/sub")).unwrap();
    fs::create_dir_all(t.0.join("dst/d")).unwrap();
    fs::write(t.0.join("src/d/same.txt"), "new").unwrap();
    fs::write(t.0.join("src/d/sub/added.txt"), "a").unwrap();
    fs::write(t.0.join("dst/d/same.txt"), "old").unwrap();
    fs::write(t.0.join("dst/d/kept.txt"), "k").unwrap();

    // Once as a copy, then the same thing again as a move.
    for cut in [false, true] {
        assert!(paste(&t.0.join("src/d"), &t.0.join("dst"), cut, OnConflict::Replace).unwrap());
        assert_eq!(read(t.0.join("dst/d/same.txt")), "new");
        assert_eq!(read(t.0.join("dst/d/kept.txt")), "k");
        assert_eq!(read(t.0.join("dst/d/sub/added.txt")), "a");
        assert_eq!(t.0.join("src/d").exists(), !cut);
    }
}

#[test]
fn copy_folder_is_recursive() {
    let t = TempDir::new("copydir");
    let src = t.0.join("tree");
    fs::create_dir_all(src.join("a/b")).unwrap();
    fs::write(src.join("top.txt"), "1").unwrap();
    fs::write(src.join("a/b/deep.txt"), "2").unwrap();
    let dst_dir = t.0.join("out");
    fs::create_dir(&dst_dir).unwrap();

    assert!(paste(&src, &dst_dir, false, OnConflict::Ask).unwrap());

    assert_eq!(read(dst_dir.join("tree/top.txt")), "1");
    assert_eq!(read(dst_dir.join("tree/a/b/deep.txt")), "2");
    assert!(src.join("a/b/deep.txt").exists());
}

#[test]
fn move_removes_source() {
    let t = TempDir::new("move");
    let dst_dir = t.0.join("dst");
    fs::create_dir(&dst_dir).unwrap();
    fs::create_dir_all(t.0.join("folder/in")).unwrap();
    fs::write(t.0.join("folder/in/x.txt"), "x").unwrap();
    fs::write(t.0.join("f.txt"), "data").unwrap();

    assert!(paste(&t.0.join("f.txt"), &dst_dir, true, OnConflict::Ask).unwrap());
    assert!(paste(&t.0.join("folder"), &dst_dir, true, OnConflict::Ask).unwrap());

    assert!(!t.0.join("f.txt").exists());
    assert!(!t.0.join("folder").exists());
    assert_eq!(read(dst_dir.join("f.txt")), "data");
    assert_eq!(read(dst_dir.join("folder/in/x.txt")), "x");
}

#[test]
fn copy_next_to_itself_gets_a_new_name_and_move_does_nothing() {
    let t = TempDir::new("same");
    fs::write(t.0.join("f.txt"), "data").unwrap();
    // Even "Replace" must not destroy a file by copying it onto itself.
    assert!(paste(&t.0.join("f.txt"), &t.0, false, OnConflict::Replace).unwrap());
    assert_eq!(read(t.0.join("f (2).txt")), "data");
    assert!(paste(&t.0.join("f.txt"), &t.0, true, OnConflict::Replace).unwrap());
    assert_eq!(read(t.0.join("f.txt")), "data");
    assert!(!t.0.join("f (3).txt").exists());
}

#[test]
fn folder_cannot_go_inside_itself() {
    let t = TempDir::new("self");
    let dir = t.0.join("d");
    fs::create_dir_all(dir.join("child")).unwrap();
    assert!(paste(&dir, &dir, false, OnConflict::KeepBoth).is_err());
    assert!(paste(&dir, &dir.join("child"), true, OnConflict::Replace).is_err());
    assert!(dir.join("child").exists());
}

#[test]
fn asking_reports_clashes_and_touches_nothing() {
    let (_t, src_dir, dst_dir) = clash_setup("ask");
    fs::write(src_dir.join("free.txt"), "x").unwrap();
    let req = request(vec![src_dir.join("f.txt"), src_dir.join("free.txt")], &dst_dir, false, OnConflict::Ask);
    let (tx, rx) = mpsc::channel();
    spawn_paste(9, req, Arc::new(Progress::default()), tx, egui::Context::default());

    let Ok(Msg::Conflict(9, back, clashes)) = rx.recv_timeout(Duration::from_secs(10)) else {
        panic!("expected a conflict report")
    };
    assert_eq!(clashes, ["f.txt"]);
    assert_eq!(back.sources.len(), 2);
    assert_eq!(read(dst_dir.join("f.txt")), "old");
    assert!(!dst_dir.join("free.txt").exists(), "nothing may be copied before the user answers");
}

#[test]
fn progress_counts_every_byte_and_item() {
    let t = TempDir::new("progress");
    fs::create_dir_all(t.0.join("src/d")).unwrap();
    fs::create_dir(t.0.join("dst")).unwrap();
    fs::write(t.0.join("src/a.bin"), vec![1u8; 300_000]).unwrap();
    fs::write(t.0.join("src/d/b.bin"), vec![2u8; 70_000]).unwrap();
    fs::write(t.0.join("src/d/empty"), "").unwrap();

    let req = request(vec![t.0.join("src/a.bin"), t.0.join("src/d")], &t.0.join("dst"), false, OnConflict::Ask);
    let progress = Arc::new(Progress::default());
    let (tx, rx) = mpsc::channel();
    spawn_paste(1, req, progress.clone(), tx, egui::Context::default());
    let Ok(Msg::OpDone(Some(1), text)) = rx.recv_timeout(Duration::from_secs(20)) else { panic!("no OpDone") };

    assert_eq!(text, "Copied 2 item(s)");
    assert_eq!(progress.total_bytes.load(Relaxed), 370_000);
    assert_eq!(progress.done_bytes.load(Relaxed), 370_000);
    assert_eq!(progress.done_items.load(Relaxed), 2);
    assert_eq!(fs::read(t.0.join("dst/d/b.bin")).unwrap(), vec![2u8; 70_000]);
}

#[test]
fn copy_keeps_the_modified_time() {
    let t = TempDir::new("mtime");
    fs::create_dir(t.0.join("dst")).unwrap();
    let src = t.0.join("f.txt");
    fs::write(&src, "x").unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(86_400 * 30);
    fs::File::options().write(true).open(&src).unwrap().set_modified(old).unwrap();

    assert!(paste(&src, &t.0.join("dst"), false, OnConflict::Ask).unwrap());

    let copied = fs::metadata(t.0.join("dst/f.txt")).unwrap().modified().unwrap();
    let original = fs::metadata(&src).unwrap().modified().unwrap();
    assert_eq!(copied, original);
}

#[test]
fn cancel_stops_before_copying_anything_more() {
    let t = TempDir::new("cancel");
    fs::create_dir(t.0.join("dst")).unwrap();
    fs::write(t.0.join("a.txt"), "a").unwrap();
    fs::write(t.0.join("b.txt"), "b").unwrap();
    let req = request(vec![t.0.join("a.txt"), t.0.join("b.txt")], &t.0.join("dst"), true, OnConflict::Ask);
    let progress = Progress::default();
    progress.cancel.store(true, Relaxed);

    let text = run_paste(&req, &progress);

    assert_eq!(text, "Cancelled — Moved 0 of 2");
    assert!(t.0.join("a.txt").exists() && t.0.join("b.txt").exists());
    assert_eq!(fs::read_dir(t.0.join("dst")).unwrap().count(), 0);
}

#[test]
fn cancel_mid_file_leaves_no_partial_copy() {
    let t = TempDir::new("cancelmid");
    fs::create_dir(t.0.join("dst")).unwrap();
    let src = t.0.join("big.bin");
    fs::write(&src, vec![7u8; 64 * 1024 * 1024]).unwrap();
    let progress = Arc::new(Progress::default());

    // Flip the switch as soon as the first bytes have been written.
    let watcher = {
        let progress = progress.clone();
        thread::spawn(move || {
            while progress.done_bytes.load(Relaxed) == 0 && !progress.cancel.load(Relaxed) {
                thread::yield_now();
            }
            progress.cancel.store(true, Relaxed);
        })
    };
    let result = paste_item(&src, &t.0.join("dst"), false, OnConflict::Ask, &progress);
    progress.cancel.store(true, Relaxed);
    watcher.join().unwrap();

    // Either the cancel landed mid-copy (the usual case) or the disk was so
    // fast the copy finished first; a half-written file is never acceptable.
    match result {
        Err(e) => {
            assert_eq!(e.kind(), io::ErrorKind::Interrupted);
            assert!(!t.0.join("dst/big.bin").exists(), "partial file left behind");
        }
        Ok(_) => assert_eq!(fs::metadata(t.0.join("dst/big.bin")).unwrap().len(), 64 * 1024 * 1024),
    }
    assert!(src.exists());
}

#[test]
fn failures_are_named_in_the_status_text() {
    let t = TempDir::new("pastemsg");
    fs::write(t.0.join("ok.txt"), "x").unwrap();
    let dst = t.0.join("dst");
    fs::create_dir(&dst).unwrap();
    let req = request(vec![t.0.join("ok.txt"), t.0.join("missing.txt")], &dst, false, OnConflict::Ask);
    let text = run_paste(&req, &Progress::default());
    assert!(text.starts_with("Copied 1 of 2"), "{text}");
    assert!(dst.join("ok.txt").exists());
}
