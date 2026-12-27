use super::*;
use std::{sync::mpsc, time::Duration};

/// A fresh empty folder for one test, removed again when dropped.
struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("quicksort-xfer-{tag}-{}", std::process::id()));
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

/// Paste one item. True if it was copied or moved, false if it was skipped.
fn paste(src: &Path, dest_dir: &Path, cut: bool, on_conflict: OnConflict) -> io::Result<bool> {
    let progress = Progress::default();
    let mut run = Run::new(&progress, false);
    let pasted = paste_item(src, dest_dir, cut, on_conflict, &mut run)?;
    assert!(run.failures.is_empty(), "unexpected failure: {}", run.failures[0].error);
    Ok(matches!(pasted, Pasted::Done { .. }))
}

fn request(sources: Vec<PathBuf>, dest_dir: &Path, cut: bool, on_conflict: OnConflict) -> PasteRequest {
    PasteRequest { on_conflict, ..PasteRequest::new(sources, dest_dir.to_path_buf(), cut) }
}

/// Queue a request the way the app does and wait for it to finish.
fn run_queued(id: u64, req: PasteRequest, progress: Arc<Progress>) -> Outcome {
    let (tx, rx) = mpsc::channel();
    let queue = start_queue(tx.clone(), egui::Context::default());
    spawn_paste(id, req, progress, &queue, tx, egui::Context::default());
    match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(Msg::JobDone(done, outcome)) if done == id => outcome,
        _ => panic!("the job did not finish"),
    }
}

/// The names in a folder, sorted.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        fs::read_dir(dir).unwrap().map(|item| item.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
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
    let queue = start_queue(tx.clone(), egui::Context::default());
    spawn_paste(9, req, Arc::new(Progress::default()), &queue, tx, egui::Context::default());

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
    let outcome = run_queued(1, req, progress.clone());

    assert_eq!(outcome.text, "Copied 2 item(s)");
    assert!(outcome.failures.is_empty());
    assert!(progress.started.load(Relaxed));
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

    let outcome = run_paste(&req, &progress);

    assert_eq!(outcome.text, "Cancelled — Moved 0 of 2");
    assert!(outcome.undo.is_none());
    assert!(t.0.join("a.txt").exists() && t.0.join("b.txt").exists());
    assert_eq!(fs::read_dir(t.0.join("dst")).unwrap().count(), 0);
}

#[test]
fn cancel_mid_file_leaves_no_partial_copy() {
    let t = TempDir::new("cancelmid");
    fs::create_dir(t.0.join("dst")).unwrap();
    let src = t.0.join("big.bin");
    fs::write(&src, vec![7u8; 48 * 1024 * 1024]).unwrap();
    // The cancel comes from inside the copy, at the first report of bytes
    // written, so it lands part-way through this file on every run.
    let progress = Progress::default();
    progress.cancel_at.store(1, Relaxed);

    let outcome = run_paste(&request(vec![src.clone()], &t.0.join("dst"), false, OnConflict::Ask), &progress);

    assert_eq!(outcome.text, "Cancelled — Copied 0 of 1");
    let done = progress.done_bytes.load(Relaxed);
    assert!(done > 0 && done < 48 * 1024 * 1024, "the cancel should land mid-file, not at {done} bytes");
    assert!(names_in(&t.0.join("dst")).is_empty(), "a partial file was left behind");
    assert_eq!(fs::metadata(&src).unwrap().len(), 48 * 1024 * 1024);
}

#[test]
fn cancelled_folder_copy_takes_back_what_it_made() {
    let t = TempDir::new("cancelfolder");
    fs::create_dir_all(t.0.join("tree/sub")).unwrap();
    fs::create_dir(t.0.join("dst")).unwrap();
    for n in 0..6 {
        fs::write(t.0.join(format!("tree/{n}.bin")), vec![1u8; 1000]).unwrap();
        fs::write(t.0.join(format!("tree/sub/{n}.bin")), vec![2u8; 1000]).unwrap();
    }
    fs::write(t.0.join("dst/already-here.txt"), "mine").unwrap();
    // Stop once a few of the twelve files have been copied.
    let progress = Progress::default();
    progress.cancel_at.store(3500, Relaxed);

    let outcome = run_paste(&request(vec![t.0.join("tree")], &t.0.join("dst"), false, OnConflict::Ask), &progress);

    assert_eq!(outcome.text, "Cancelled — Copied 0 of 1");
    assert_eq!(names_in(&t.0.join("dst")), ["already-here.txt"], "the half-made copy must be gone");
    assert_eq!(names_in(&t.0.join("tree")).len(), 7, "the source is untouched");
}

#[test]
fn cancelled_move_loses_nothing() {
    let t = TempDir::new("cancelmove");
    fs::create_dir_all(t.0.join("tree")).unwrap();
    fs::create_dir(t.0.join("dst")).unwrap();
    for n in 0..6 {
        fs::write(t.0.join(format!("tree/{n}.bin")), vec![1u8; 1000]).unwrap();
    }
    let progress = Progress::default();
    progress.cancel_at.store(2500, Relaxed);
    let req = request(vec![t.0.join("tree")], &t.0.join("dst"), true, OnConflict::Ask);

    // As if the destination were another drive: copy, then delete.
    run_paste_with(&req, &progress, true);

    // Every file is in exactly one of the two places.
    let (left, arrived) = (names_in(&t.0.join("tree")), names_in(&t.0.join("dst/tree")));
    assert!(!left.is_empty() && !arrived.is_empty(), "the cancel should land part-way");
    let mut all = [left, arrived].concat();
    all.sort();
    assert_eq!(all, ["0.bin", "1.bin", "2.bin", "3.bin", "4.bin", "5.bin"]);
}

#[test]
fn moving_to_another_drive_copies_then_removes() {
    let t = TempDir::new("crossdrive");
    fs::create_dir_all(t.0.join("src/d/sub")).unwrap();
    fs::create_dir(t.0.join("dst")).unwrap();
    fs::write(t.0.join("src/d/a.txt"), "a").unwrap();
    fs::write(t.0.join("src/d/sub/b.txt"), "b").unwrap();
    fs::write(t.0.join("src/f.txt"), "new").unwrap();
    fs::write(t.0.join("dst/f.txt"), "old").unwrap();
    let progress = Progress::default();
    let req = request(vec![t.0.join("src/d"), t.0.join("src/f.txt")], &t.0.join("dst"), true, OnConflict::Replace);

    let outcome = run_paste_with(&req, &progress, true);

    assert_eq!(outcome.text, "Moved 2 item(s)");
    assert_eq!(read(t.0.join("dst/d/a.txt")), "a");
    assert_eq!(read(t.0.join("dst/d/sub/b.txt")), "b");
    assert_eq!(read(t.0.join("dst/f.txt")), "new");
    assert!(names_in(&t.0.join("src")).is_empty(), "the originals must be gone");
    assert_eq!(names_in(&t.0.join("dst")), ["d", "f.txt"], "no temporary file may be left");
    assert_eq!(progress.done_bytes.load(Relaxed), 5);
    // Only the folder arrived somewhere empty; the file replaced another,
    // which undo could not bring back.
    let Some(UndoOp::Moved(pairs)) = outcome.undo else { panic!("the folder move can be undone") };
    assert_eq!(pairs, [(t.0.join("src/d"), t.0.join("dst/d"))]);
}

#[cfg(windows)]
#[test]
fn a_replace_that_fails_keeps_the_old_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_t, src_dir, dst_dir) = clash_setup("failreplace");
    // Held open with no sharing: nobody else can read it, so the copy fails.
    let _locked = fs::File::options().read(true).share_mode(0).open(src_dir.join("f.txt")).unwrap();

    // Once as a copy, once as a move to "another drive".
    for cut in [false, true] {
        let req = request(vec![src_dir.join("f.txt")], &dst_dir, cut, OnConflict::Replace);
        let outcome = run_paste_with(&req, &Progress::default(), cut);

        assert_eq!(outcome.failures.len(), 1, "{}", outcome.text);
        assert_eq!(outcome.failures[0].path, src_dir.join("f.txt"));
        assert_eq!(read(dst_dir.join("f.txt")), "old", "the file being replaced must survive");
        assert_eq!(names_in(&dst_dir), ["f.txt"], "no temporary file may be left");
        assert!(outcome.undo.is_none());
        let retry = outcome.retry.expect("a failed item can be tried again");
        assert_eq!(retry.sources, [src_dir.join("f.txt")]);
        assert_eq!(retry.on_conflict, OnConflict::Replace);
    }
}

#[test]
fn replace_gets_past_a_read_only_file() {
    let (_t, src_dir, dst_dir) = clash_setup("readonly");
    let mut permissions = fs::metadata(dst_dir.join("f.txt")).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(dst_dir.join("f.txt"), permissions).unwrap();

    assert!(paste(&src_dir.join("f.txt"), &dst_dir, false, OnConflict::Replace).unwrap());
    assert_eq!(read(dst_dir.join("f.txt")), "new");
    assert_eq!(names_in(&dst_dir), ["f.txt"]);
}

#[test]
fn every_failure_is_listed_and_the_rest_still_goes() {
    let t = TempDir::new("pastemsg");
    fs::write(t.0.join("ok.txt"), "x").unwrap();
    let dst = t.0.join("dst");
    fs::create_dir(&dst).unwrap();
    let sources = vec![t.0.join("missing-1.txt"), t.0.join("ok.txt"), t.0.join("missing-2.txt")];
    let outcome = run_paste(&request(sources, &dst, false, OnConflict::Ask), &Progress::default());

    assert!(outcome.text.starts_with("Copied 1 of 3"), "{}", outcome.text);
    assert!(outcome.text.ends_with("(and 1 more)"), "{}", outcome.text);
    assert!(dst.join("ok.txt").exists());
    let failed: Vec<&PathBuf> = outcome.failures.iter().map(|f| &f.path).collect();
    assert_eq!(failed, [&t.0.join("missing-1.txt"), &t.0.join("missing-2.txt")]);
    assert_eq!(outcome.retry.unwrap().sources, [t.0.join("missing-1.txt"), t.0.join("missing-2.txt")]);
    // What did arrive can still be undone.
    let Some(UndoOp::Created(made)) = outcome.undo else { panic!("no undo") };
    assert_eq!(made, [dst.join("ok.txt")]);
}

#[cfg(windows)]
#[test]
fn folder_links_are_left_out_and_said_so() {
    let t = TempDir::new("links");
    fs::create_dir_all(t.0.join("tree")).unwrap();
    fs::create_dir_all(t.0.join("elsewhere")).unwrap();
    fs::create_dir(t.0.join("dst")).unwrap();
    fs::write(t.0.join("tree/real.txt"), "r").unwrap();
    fs::write(t.0.join("elsewhere/far.txt"), "f").unwrap();
    // A junction needs no special rights, unlike a symbolic link.
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(t.0.join("tree").join("link"))
        .arg(t.0.join("elsewhere"))
        .output();
    if !made.is_ok_and(|out| out.status.success()) {
        eprintln!("could not make a folder link here; test skipped");
        return;
    }

    let req = request(vec![t.0.join("tree")], &t.0.join("dst"), false, OnConflict::Ask);
    let outcome = run_paste(&req, &Progress::default());

    assert_eq!(outcome.text, "Copied 1 item(s) · 1 folder link(s) left out");
    assert_eq!(names_in(&t.0.join("dst/tree")), ["real.txt"]);
    assert!(t.0.join("elsewhere/far.txt").exists());
}

#[test]
fn copying_onto_itself_is_noticed_whatever_the_capitals() {
    let t = TempDir::new("samecase");
    fs::write(t.0.join("f.txt"), "data").unwrap();
    let shouted = PathBuf::from(t.0.to_string_lossy().to_uppercase());
    assert!(paste(&t.0.join("f.txt"), &shouted, false, OnConflict::Replace).unwrap());
    assert_eq!(read(t.0.join("f.txt")), "data");
    assert_eq!(read(t.0.join("f (2).txt")), "data");
    // And a folder can't be put inside itself by spelling it differently.
    fs::create_dir(t.0.join("d")).unwrap();
    assert!(paste(&t.0.join("d"), &shouted.join("D"), false, OnConflict::KeepBoth).is_err());
}

#[test]
fn one_name_can_get_its_own_answer() {
    let (_t, src_dir, dst_dir) = clash_setup("peritem");
    fs::write(src_dir.join("g.txt"), "new g").unwrap();
    fs::write(dst_dir.join("g.txt"), "old g").unwrap();
    let mut req = request(vec![src_dir.join("f.txt"), src_dir.join("g.txt")], &dst_dir, false, OnConflict::Skip);
    req.per_item = vec![("g.txt".to_owned(), OnConflict::Replace)];

    let outcome = run_paste(&req, &Progress::default());

    assert_eq!(outcome.text, "Copied 1 item(s), skipped 1");
    assert_eq!(read(dst_dir.join("f.txt")), "old");
    assert_eq!(read(dst_dir.join("g.txt")), "new g");
}

#[test]
fn running_out_of_room_is_found_out_before_copying() {
    let t = TempDir::new("space");
    assert!(check_space(&t.0, 0).is_ok());
    let err = check_space(&t.0, u64::MAX).unwrap_err();
    assert!(err.to_string().starts_with("not enough space"), "{err}");
}

#[test]
fn a_paused_job_waits_and_the_queue_keeps_its_order() {
    let t = TempDir::new("queue");
    fs::create_dir_all(t.0.join("dst1")).unwrap();
    fs::create_dir_all(t.0.join("dst2")).unwrap();
    fs::write(t.0.join("a.txt"), "a").unwrap();
    let (tx, rx) = mpsc::channel();
    let queue = start_queue(tx.clone(), egui::Context::default());

    let first = Arc::new(Progress::default());
    first.paused.store(true, Relaxed);
    let second = Arc::new(Progress::default());
    for (id, dst, progress) in [(1, "dst1", &first), (2, "dst2", &second)] {
        let req = request(vec![t.0.join("a.txt")], &t.0.join(dst), false, OnConflict::Ask);
        queue.send(Queued { id, work: Work::Paste(req), progress: progress.clone() }).unwrap();
    }

    // Wait for the queue to pick the first job up, however busy the machine is.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !first.started.load(Relaxed) {
        assert!(std::time::Instant::now() < deadline, "the queue never started the first job");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "nothing may finish while the first is paused");
    assert!(!second.started.load(Relaxed), "the second job must wait for the first");
    assert!(!t.0.join("dst1/a.txt").exists() && !t.0.join("dst2/a.txt").exists());

    first.paused.store(false, Relaxed);
    for expected in [1, 2] {
        let Ok(Msg::JobDone(id, outcome)) = rx.recv_timeout(Duration::from_secs(20)) else { panic!("no result") };
        assert_eq!((id, outcome.text.as_str()), (expected, "Copied 1 item(s)"));
    }
    assert!(t.0.join("dst1/a.txt").exists() && t.0.join("dst2/a.txt").exists());
}

#[test]
fn undoing_a_move_puts_things_back() {
    let t = TempDir::new("moveback");
    fs::create_dir_all(t.0.join("src/d")).unwrap();
    fs::create_dir(t.0.join("dst")).unwrap();
    fs::write(t.0.join("src/d/x.txt"), "x").unwrap();
    let req = request(vec![t.0.join("src/d")], &t.0.join("dst"), true, OnConflict::Ask);
    let Some(UndoOp::Moved(pairs)) = run_paste(&req, &Progress::default()).undo else { panic!("no undo") };
    assert!(!t.0.join("src/d").exists());

    for (original, now) in &pairs {
        move_path(now, original).unwrap();
    }
    assert_eq!(read(t.0.join("src/d/x.txt")), "x");
    assert!(names_in(&t.0.join("dst")).is_empty());
}

// ---- one folder, reached by two paths -----------------------------------

/// Make `link` a folder link (a junction, which needs no special rights) to `to`.
fn folder_link(link: &Path, to: &Path) {
    // `cmd` takes a "/" in a path for one of its switches.
    let plain = |path: &Path| path.display().to_string().replace('/', "\\");
    let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J", &plain(link), &plain(to)]).output().unwrap();
    assert!(made.status.success(), "could not make a folder link");
}

/// real/photos/a.txt = "only copy", and `link`, a folder link to `real`.
fn linked_setup(tag: &str) -> (TempDir, PathBuf, PathBuf) {
    let t = TempDir::new(tag);
    let (real, link) = (t.0.join("real"), t.0.join("link"));
    fs::create_dir_all(real.join("photos")).unwrap();
    fs::write(real.join("photos/a.txt"), "only copy").unwrap();
    folder_link(&link, &real);
    (t, real, link)
}

#[test]
fn moving_a_folder_onto_itself_through_a_link_loses_nothing() {
    let (_t, real, link) = linked_setup("self-move");
    for no_rename in [false, true] {
        let req = request(vec![link.join("photos")], &real, true, OnConflict::Replace);
        assert!(find_clashes(&req).is_empty(), "it is already there, so there is nothing to ask");
        let outcome = run_paste_with(&req, &Progress::default(), no_rename);
        assert!(outcome.failures.is_empty(), "{}", outcome.text);
        assert_eq!(read(real.join("photos/a.txt")), "only copy");
        assert_eq!(names_in(&real), ["photos"]);
    }
}

#[test]
fn accents_in_another_case_are_the_same_folder() {
    let t = TempDir::new("accents");
    let real = t.0.join("\u{c9}t\u{e9}");
    fs::create_dir_all(real.join("photos")).unwrap();
    fs::write(real.join("photos/a.txt"), "only copy").unwrap();
    let other = t.0.join("\u{e9}T\u{c9}");
    let req = request(vec![other.join("photos")], &real, true, OnConflict::Replace);
    assert!(find_clashes(&req).is_empty());
    run_paste(&req, &Progress::default());
    assert_eq!(read(real.join("photos/a.txt")), "only copy");
}

#[test]
fn copying_next_to_itself_through_a_link_gets_a_new_name() {
    let (_t, real, link) = linked_setup("self-copy");
    let outcome = run_paste(&request(vec![link.join("photos")], &real, false, OnConflict::Replace), &Progress::default());
    assert!(outcome.failures.is_empty(), "{}", outcome.text);
    assert_eq!(names_in(&real), ["photos", "photos (2)"]);
    assert_eq!(read(real.join("photos/a.txt")), "only copy");
    assert_eq!(read(real.join("photos (2)/a.txt")), "only copy");
}

#[test]
fn merging_leaves_alone_what_a_link_further_in_leads_back_to() {
    // dst/photos/sub is a link to src/photos/sub: replacing the files "there"
    // and then removing the originals would remove the only ones.
    for cut in [false, true] {
        let t = TempDir::new(if cut { "inner-move" } else { "inner-copy" });
        let (src, dst) = (t.0.join("src/photos"), t.0.join("dst/photos"));
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("sub/a.txt"), "only copy").unwrap();
        fs::write(src.join("b.txt"), "b").unwrap();
        folder_link(&dst.join("sub"), &src.join("sub"));
        let outcome = run_paste(&request(vec![src.clone()], &t.0.join("dst"), cut, OnConflict::Replace), &Progress::default());
        assert_eq!(outcome.failures.len(), 1, "{}", outcome.text);
        assert_eq!(read(src.join("sub/a.txt")), "only copy");
        assert_eq!(read(dst.join("b.txt")), "b", "the rest still goes");
    }
}

#[test]
fn a_folder_cannot_go_inside_itself_through_a_link() {
    let (_t, real, link) = linked_setup("inside");
    for cut in [false, true] {
        let outcome = run_paste(&request(vec![real.clone()], &link.join("photos"), cut, OnConflict::Ask), &Progress::default());
        assert_eq!(outcome.failures.len(), 1, "{}", outcome.text);
        assert_eq!(names_in(&real.join("photos")), ["a.txt"]);
    }
}

#[test]
fn a_file_is_never_replaced_by_a_link_to_itself() {
    // Two names for one file, as a hard link gives. (A symbolic link acts
    // the same but needs special rights to make.)
    let t = TempDir::new("hardlink");
    fs::create_dir_all(t.0.join("one")).unwrap();
    fs::create_dir_all(t.0.join("two")).unwrap();
    fs::write(t.0.join("one/f.txt"), "only copy").unwrap();
    fs::hard_link(t.0.join("one/f.txt"), t.0.join("two/f.txt")).unwrap();
    let outcome = run_paste(&request(vec![t.0.join("one/f.txt")], &t.0.join("two"), true, OnConflict::Replace), &Progress::default());
    assert_eq!(outcome.failures.len(), 1, "{}", outcome.text);
    assert_eq!(read(t.0.join("one/f.txt")), "only copy");
    assert_eq!(read(t.0.join("two/f.txt")), "only copy");
}

#[test]
fn a_copied_folder_link_is_counted_as_skipped() {
    let (t, _real, link) = linked_setup("link-itself");
    let dst = t.0.join("dst");
    fs::create_dir(&dst).unwrap();
    let outcome = run_paste(&request(vec![link], &dst, false, OnConflict::Ask), &Progress::default());
    assert!(outcome.text.starts_with("Copied 0 item(s), skipped 1"), "{}", outcome.text);
    assert!(outcome.undo.is_none());
}

// ---- a file has its name only once it is whole --------------------------

#[test]
fn a_file_being_copied_has_a_temporary_name_until_it_is_whole() {
    let t = TempDir::new("temp-name");
    let (src, dst) = (t.0.join("big.bin"), t.0.join("dst"));
    fs::create_dir(&dst).unwrap();
    fs::write(&src, vec![7u8; 24 << 20]).unwrap();
    let progress = Arc::new(Progress::default());
    progress.paused.store(true, Relaxed);
    let copying = {
        let (progress, req) = (progress.clone(), request(vec![src], &dst, false, OnConflict::Ask));
        thread::spawn(move || {
            // Past the pause before the item, so that it stops inside the file.
            let mut run = Run::new(&progress, false);
            copy_file_safely(&req.sources[0], &req.dest_dir.join("big.bin"), false, &mut run)
        })
    };
    let part = (0..500).find_map(|_| {
        thread::sleep(Duration::from_millis(10));
        names_in(&dst).pop()
    });
    let part = part.expect("the copy never began");
    assert!(is_being_written(&part), "a half-written file is called {part}");
    progress.paused.store(false, Relaxed);
    copying.join().unwrap().unwrap();
    assert_eq!(names_in(&dst), ["big.bin"]);
    assert_eq!(fs::metadata(dst.join("big.bin")).unwrap().len(), 24 << 20);
}

#[test]
fn a_file_that_turns_up_during_the_copy_is_not_overwritten() {
    let t = TempDir::new("turns-up");
    fs::write(t.0.join("src.txt"), "copy").unwrap();
    fs::write(t.0.join("dst.txt"), "someone else's").unwrap();
    let progress = Progress::default();
    let mut run = Run::new(&progress, false);
    // `replacing` false: the name was free when the copy began.
    let result = copy_file_safely(&t.0.join("src.txt"), &t.0.join("dst.txt"), false, &mut run);
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(names_in(&t.0), ["dst.txt", "src.txt"]);
    assert_eq!(read(t.0.join("dst.txt")), "someone else's");
}

#[test]
fn only_our_own_unfinished_files_are_left_out_of_lists() {
    let ours = temp_beside(Path::new(r"C:\x\a.txt"));
    assert!(is_being_written(&ours.file_name().unwrap().to_string_lossy()));
    assert!(!is_being_written(&format!("~qs-{}-0.tmp", std::process::id() + 1)), "left by another run: show it");
    assert!(!is_being_written("~qs-notes.txt"));
    assert!(!is_being_written("a.txt"));
}
