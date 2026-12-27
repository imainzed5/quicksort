use super::*;
use std::sync::mpsc;

/// A fresh empty folder for one test, removed again when dropped.
struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("quicksort-test-{tag}-{}", std::process::id()));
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

#[test]
fn unique_dest_numbers_clashing_names() {
    let t = TempDir::new("unique");
    assert_eq!(unique_dest(&t.0, OsStr::new("a.txt")), t.0.join("a.txt"));
    fs::write(t.0.join("a.txt"), "x").unwrap();
    assert_eq!(unique_dest(&t.0, OsStr::new("a.txt")), t.0.join("a (2).txt"));
    fs::write(t.0.join("a (2).txt"), "x").unwrap();
    assert_eq!(unique_dest(&t.0, OsStr::new("a.txt")), t.0.join("a (3).txt"));
    fs::create_dir(t.0.join("New folder")).unwrap();
    assert_eq!(unique_dest(&t.0, OsStr::new("New folder")), t.0.join("New folder (2)"));
}

#[test]
fn listing_streams_every_entry_with_metadata() {
    let t = TempDir::new("list");
    fs::create_dir(t.0.join("Sub")).unwrap();
    fs::write(t.0.join("Big.TXT"), vec![0u8; 5000]).unwrap();
    fs::write(t.0.join("noext"), "").unwrap();

    let (tx, rx) = mpsc::channel();
    spawn_load(t.0.clone(), 7, Arc::new(AtomicU64::new(7)), tx, egui::Context::default());
    let mut entries = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("listing timed out") {
            Msg::Batch(7, mut b) => entries.append(&mut b),
            Msg::Done(7, err) => {
                assert!(err.is_none());
                break;
            }
            _ => panic!("unexpected message"),
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Big.TXT", "Sub", "noext"]);
    assert_eq!((entries[0].size, entries[0].ext.as_str(), entries[0].is_dir), (5000, "txt", false));
    assert!(entries[0].modified.is_some());
    assert!(entries[1].is_dir);
    assert_eq!(entries[2].ext, "");
}

#[test]
fn listing_missing_folder_reports_error() {
    let (tx, rx) = mpsc::channel();
    let missing = std::env::temp_dir().join("quicksort-test-does-not-exist");
    spawn_load(missing, 1, Arc::new(AtomicU64::new(1)), tx, egui::Context::default());
    let Ok(Msg::Done(1, Some(_))) = rx.recv_timeout(Duration::from_secs(10)) else { panic!("expected error") };
}

#[test]
fn stale_listing_stops_early() {
    let t = TempDir::new("stale");
    for i in 0..50 {
        fs::write(t.0.join(format!("{i}.txt")), "").unwrap();
    }
    let (tx, rx) = mpsc::channel();
    // The live generation is already 2, so load 1 is out of date.
    spawn_load(t.0.clone(), 1, Arc::new(AtomicU64::new(2)), tx, egui::Context::default());
    assert!(rx.recv_timeout(Duration::from_secs(10)).is_err(), "stale load should send nothing");
}

#[test]
fn recent_scan_skips_hidden_and_sorts_newest_first() {
    let t = TempDir::new("recent");
    fs::create_dir_all(t.0.join("a/b/c")).unwrap();
    fs::create_dir_all(t.0.join(".git")).unwrap();
    fs::write(t.0.join("old.txt"), "1").unwrap();
    fs::write(t.0.join(".git/config"), "1").unwrap();
    fs::write(t.0.join("a/b/c/too-deep.txt"), "1").unwrap();
    fs::write(t.0.join("shortcut.lnk"), "1").unwrap();
    thread::sleep(Duration::from_millis(50));
    fs::write(t.0.join("a/b/new.txt"), "22").unwrap();

    let (tx, rx) = mpsc::channel();
    let missing = t.0.join("deleted-folder");
    let remembered = vec![t.0.join("a"), missing.clone()];
    spawn_home_scan(vec![t.0.clone()], vec![t.0.clone()], remembered, tx, egui::Context::default());
    let Ok(Msg::GoneDirs(gone)) = rx.recv_timeout(Duration::from_secs(10)) else { panic!("no gone dirs") };
    assert_eq!(gone, [missing]);
    let Ok(Msg::PlaceCounts(counts)) = rx.recv_timeout(Duration::from_secs(10)) else { panic!("no counts") };
    assert_eq!(counts, [Some(4)]);
    let Ok(Msg::RecentFiles(files)) = rx.recv_timeout(Duration::from_secs(10)) else { panic!("no files") };
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["new.txt", "old.txt"]);
    assert_eq!(files[0].size, 2);
}

/// The next message from a worker.
fn next(rx: &mpsc::Receiver<Msg>) -> Msg {
    rx.recv_timeout(Duration::from_secs(20)).expect("the worker did not answer")
}

#[test]
fn delete_goes_to_recycle_bin_and_undo_brings_it_back() {
    let t = TempDir::new("trash");
    let file = t.0.join(format!("quicksort-delete-test-{}.txt", std::process::id()));
    fs::write(&file, "bye").unwrap();
    let (tx, rx) = mpsc::channel();
    spawn_trash(vec![file.clone()], false, tx.clone(), egui::Context::default());
    let Msg::Undoable(undo) = next(&rx) else { panic!("a delete can be undone") };
    let Msg::OpDone(text) = next(&rx) else { panic!("no OpDone") };
    assert!(text.starts_with("Moved 1 item"), "{text}");
    assert!(!file.exists());

    spawn_undo(undo, tx.clone(), egui::Context::default());
    let Msg::OpDone(text) = next(&rx) else { panic!("no OpDone") };
    assert_eq!(text, "Undo: restored 1 item(s) from the Recycle Bin");
    assert_eq!(fs::read_to_string(&file).unwrap(), "bye");

    // Nothing of this test may stay behind in the user's Recycle Bin.
    let left: Vec<_> =
        trash::os_limited::list().unwrap().into_iter().filter(|item| item.original_path() == file).collect();
    assert!(left.is_empty(), "the test file is still in the Recycle Bin");
}

/// A network path has no Recycle Bin, and Windows would delete from it for
/// good without a word. This reaches the temp folder through the computer's
/// own administrative share (\\localhost\D$), where that is allowed.
#[test]
fn delete_where_there_is_no_recycle_bin_asks_first() {
    let t = TempDir::new("nobin");
    let local = t.0.join(format!("quicksort-nobin-local-{}.txt", std::process::id()));
    let remote = t.0.join("remote.txt");
    fs::write(&local, "stays local").unwrap();
    fs::write(&remote, "bye").unwrap();
    let text = remote.display().to_string();
    let shared = PathBuf::from(format!(r"\\localhost\{}${}", &text[..1], &text[2..]));
    if !text[1..].starts_with(r":\") || !shared.exists() {
        eprintln!("no administrative share to test with here; test skipped");
        return;
    }
    assert!(crate::win::has_recycle_bin(&local));
    assert!(!crate::win::has_recycle_bin(&shared));

    let (tx, rx) = mpsc::channel();
    let both = vec![local.clone(), shared.clone()];
    spawn_trash(both.clone(), false, tx.clone(), egui::Context::default());
    let Msg::NoRecycleBin(all, forever) = next(&rx) else { panic!("deleted without asking") };
    assert_eq!((all, forever), (both.clone(), vec![shared.clone()]));
    assert!(local.exists() && remote.exists(), "something was deleted before the answer");

    // Once the user agrees: the local file goes to the bin, the other for good.
    spawn_trash(both, true, tx, egui::Context::default());
    let Msg::Undoable(UndoOp::Trashed(undoable)) = next(&rx) else { panic!("the recycled part can be undone") };
    assert_eq!(undoable, std::slice::from_ref(&local));
    let Msg::OpDone(text) = next(&rx) else { panic!("no OpDone") };
    assert_eq!(text, "Moved 1 item(s) to the Recycle Bin · Permanently deleted 1 item(s)");
    assert!(!local.exists() && !remote.exists());

    let left: Vec<_> =
        trash::os_limited::list().unwrap().into_iter().filter(|item| item.original_path() == local).collect();
    assert_eq!(left.len(), 1, "the local file should be in the Recycle Bin");
    trash::os_limited::purge_all(left).unwrap();
}

#[test]
fn delete_forever_skips_the_recycle_bin_and_reports_what_it_could_not_delete() {
    let t = TempDir::new("forever");
    fs::create_dir_all(t.0.join("d/sub")).unwrap();
    fs::write(t.0.join("d/sub/x.txt"), "x").unwrap();
    fs::write(t.0.join("locked.txt"), "x").unwrap();
    let mut permissions = fs::metadata(t.0.join("locked.txt")).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(t.0.join("locked.txt"), permissions).unwrap();

    let (tx, rx) = mpsc::channel();
    let paths = vec![t.0.join("d"), t.0.join("locked.txt"), t.0.join("never-existed.txt")];
    spawn_delete_forever(paths, tx, egui::Context::default());
    let Msg::OpDone(text) = next(&rx) else { panic!("no OpDone") };
    assert!(text.starts_with("Permanently deleted 2 of 3"), "{text}");
    assert!(text.contains("never-existed.txt"), "{text}");
    assert!(!t.0.join("d").exists() && !t.0.join("locked.txt").exists());
}

/// The names in a folder exactly as they are spelled on disk.
fn spelled(dir: &Path) -> Vec<String> {
    fs::read_dir(dir).unwrap().map(|item| item.unwrap().file_name().to_string_lossy().into_owned()).collect()
}

#[test]
fn an_opened_folder_lists_its_contents_one_level_in() {
    let t = TempDir::new("children");
    fs::create_dir(t.0.join("sub")).unwrap();
    fs::write(t.0.join("sub").join("one.txt"), "1").unwrap();
    fs::create_dir(t.0.join("sub").join("two")).unwrap();
    let (tx, rx) = mpsc::channel();
    let live = Arc::new(AtomicU64::new(7));

    spawn_children(t.0.join("sub"), 2, 7, live, tx, egui::Context::default());
    let Msg::Children(7, folder, mut found) = next(&rx) else { panic!("no Children") };
    assert_eq!(folder, t.0.join("sub"));
    found.sort_by(|a, b| a.name.cmp(&b.name));
    let seen: Vec<(&str, bool, u8)> = found.iter().map(|e| (e.name.as_str(), e.is_dir, e.depth)).collect();
    assert_eq!(seen, [("one.txt", false, 2), ("two", true, 2)]);
}

#[test]
fn rename_refuses_a_name_in_use_but_allows_new_capitals() {
    let t = TempDir::new("rename");
    fs::write(t.0.join("a.txt"), "a").unwrap();
    fs::write(t.0.join("b.txt"), "b").unwrap();
    let (tx, rx) = mpsc::channel();

    spawn_rename(t.0.join("a.txt"), t.0.join("b.txt"), 5, tx.clone(), egui::Context::default());
    let Msg::Renamed(5, Err(problem)) = next(&rx) else { panic!("the clash must be refused") };
    assert_eq!(problem, "\"b.txt\" already exists");
    assert_eq!(fs::read_to_string(t.0.join("b.txt")).unwrap(), "b");

    spawn_rename(t.0.join("a.txt"), t.0.join("A.TXT"), 5, tx.clone(), egui::Context::default());
    let Msg::Undoable(undo) = next(&rx) else { panic!("a rename can be undone") };
    let Msg::Renamed(5, Ok(now)) = next(&rx) else { panic!("changing capitals is fine") };
    assert_eq!(now, t.0.join("A.TXT"));
    assert!(spelled(&t.0).contains(&"A.TXT".to_owned()), "{:?}", spelled(&t.0));

    spawn_undo(undo, tx, egui::Context::default());
    let Msg::OpDone(text) = next(&rx) else { panic!("no OpDone") };
    assert_eq!(text, "Undo: moved 1 item(s) back");
    assert!(spelled(&t.0).contains(&"a.txt".to_owned()), "{:?}", spelled(&t.0));
}

#[test]
fn batch_rename_does_what_it_can_and_says_what_it_could_not() {
    let t = TempDir::new("batch");
    for name in ["1.txt", "2.txt", "taken.txt"] {
        fs::write(t.0.join(name), name).unwrap();
    }
    let pairs = vec![(t.0.join("1.txt"), t.0.join("one.txt")), (t.0.join("2.txt"), t.0.join("taken.txt"))];
    let (tx, rx) = mpsc::channel();
    spawn_batch_rename(pairs, tx, egui::Context::default());
    let Msg::Undoable(UndoOp::Moved(done)) = next(&rx) else { panic!("no undo") };
    assert_eq!(done, [(t.0.join("1.txt"), t.0.join("one.txt"))]);
    let Msg::OpDone(text) = next(&rx) else { panic!("no OpDone") };
    assert!(text.starts_with("Renamed 1 of 2"), "{text}");
    assert_eq!(fs::read_to_string(t.0.join("taken.txt")).unwrap(), "taken.txt");
    assert!(t.0.join("2.txt").exists());
}

#[test]
fn new_items_get_a_free_name() {
    let t = TempDir::new("create");
    let (tx, rx) = mpsc::channel();
    for (folder, expected) in
        [(true, "New folder"), (true, "New folder (2)"), (false, "New file.txt"), (false, "New file (2).txt")]
    {
        spawn_create(t.0.clone(), folder, 3, tx.clone(), egui::Context::default());
        let Msg::Undoable(UndoOp::Created(made)) = next(&rx) else { panic!("no undo") };
        assert_eq!(made, [t.0.join(expected)]);
        let Msg::Created(3, Ok(name)) = next(&rx) else { panic!("not created") };
        assert_eq!(name, expected);
        assert_eq!(t.0.join(expected).is_dir(), folder);
    }
}

#[test]
fn a_path_that_cannot_be_checked_counts_as_taken() {
    let t = TempDir::new("taken");
    assert!(!taken(&t.0.join("free.txt")));
    fs::write(t.0.join("here.txt"), "").unwrap();
    assert!(taken(&t.0.join("here.txt")));
    // A name Windows can't even look up is not "free to write to".
    assert!(taken(&t.0.join("bad\0name")));
}

#[test]
fn tree_totals_adds_up_and_can_be_stopped() {
    let t = TempDir::new("totals");
    fs::create_dir_all(t.0.join("a/b")).unwrap();
    fs::write(t.0.join("top.bin"), vec![0u8; 100]).unwrap();
    fs::write(t.0.join("a/b/deep.bin"), vec![0u8; 23]).unwrap();
    assert_eq!(tree_totals(&t.0, &|| true), Some((123, 2)));
    assert_eq!(tree_totals(&t.0, &|| false), None);

    let (tx, rx) = mpsc::channel();
    let folders = vec![(4, t.0.join("a")), (9, t.0.clone())];
    spawn_folder_sizes(folders, 6, Arc::new(AtomicU64::new(6)), tx, egui::Context::default());
    let Msg::FolderSize(6, 4, 23) = next(&rx) else { panic!("wrong size for the first folder") };
    let Msg::FolderSize(6, 9, 123) = next(&rx) else { panic!("wrong size for the second folder") };
}

#[test]
fn address_bar_suggestions_complete_folder_names() {
    let t = TempDir::new("suggest");
    for name in ["Photos 10", "photos 2", "Other"] {
        fs::create_dir(t.0.join(name)).unwrap();
    }
    fs::write(t.0.join("photos.txt"), "").unwrap();
    let (tx, rx) = mpsc::channel();
    let typed = t.0.join("pho").display().to_string();
    spawn_suggest(typed, 12, tx.clone(), egui::Context::default());
    let Msg::Suggest(12, found) = next(&rx) else { panic!("no suggestions") };
    // Folders only, whatever the capitals, numbers in counting order.
    assert_eq!(found, [t.0.join("photos 2"), t.0.join("Photos 10")]);

    spawn_suggest(format!("{}\\", t.0.display()), 13, tx, egui::Context::default());
    let Msg::Suggest(13, all) = next(&rx) else { panic!("no suggestions") };
    assert_eq!(all.len(), 3);
}

#[test]
fn preview_shows_text_and_declines_anything_else() {
    let t = TempDir::new("preview");
    fs::write(t.0.join("notes.txt"), "hello\nworld").unwrap();
    fs::write(t.0.join("blob.bin"), [1u8, 0, 2, 0]).unwrap();
    let (tx, rx) = mpsc::channel();
    spawn_preview_text(t.0.join("notes.txt"), tx.clone(), egui::Context::default());
    let Msg::PreviewText(_, Some(text)) = next(&rx) else { panic!("text should preview") };
    assert_eq!(text, "hello\nworld");
    spawn_preview_text(t.0.join("blob.bin"), tx, egui::Context::default());
    let Msg::PreviewText(_, None) = next(&rx) else { panic!("binary data is not text") };
}

#[cfg(windows)]
#[test]
fn drive_scan_finds_a_drive_with_space_figures() {
    let (tx, rx) = mpsc::channel();
    spawn_drive_scan(tx, egui::Context::default());
    let Ok(Msg::Drives(drives)) = rx.recv_timeout(Duration::from_secs(30)) else { panic!("no drives") };
    assert!(!drives.is_empty());
    assert!(drives.iter().any(|d| d.total > 0 && d.free <= d.total));
}

#[test]
fn search_finds_matches_in_subfolders_with_where_they_were_found() {
    let t = TempDir::new("search");
    fs::create_dir_all(t.0.join("a/Report-old")).unwrap();
    fs::write(t.0.join("report.txt"), "").unwrap();
    fs::write(t.0.join("a/Annual REPORT.pdf"), "").unwrap();
    fs::write(t.0.join("a/Report-old/notes.txt"), "").unwrap();

    let (tx, rx) = mpsc::channel();
    spawn_search(t.0.clone(), "report".to_owned(), 3, Arc::new(AtomicU64::new(3)), tx, egui::Context::default());
    let mut found = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("search timed out") {
            Msg::Batch(3, mut b) => found.append(&mut b),
            Msg::Done(3, None) => break,
            _ => panic!("unexpected message"),
        }
    }
    let mut got: Vec<(String, String, bool)> =
        found.into_iter().map(|e| (e.name, e.found_in, e.is_dir)).collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("Annual REPORT.pdf".to_owned(), "a".to_owned(), false),
            ("Report-old".to_owned(), "a".to_owned(), true),
            ("report.txt".to_owned(), ".".to_owned(), false),
        ]
    );
}

// ---- links to folders ---------------------------------------------------

/// dir/real/inside.txt, and dir/jump, a folder link to dir/real.
fn with_folder_link(tag: &str) -> TempDir {
    let t = TempDir::new(tag);
    fs::create_dir(t.0.join("real")).unwrap();
    fs::write(t.0.join("real").join("inside.txt"), "x").unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([t.0.join("jump"), t.0.join("real")])
        .output()
        .unwrap();
    assert!(made.status.success(), "could not make a folder link");
    t
}

/// Everything a listing of `dir` gives.
fn list(dir: &Path) -> Vec<Entry> {
    let (tx, rx) = mpsc::channel();
    spawn_load(dir.to_path_buf(), 1, Arc::new(AtomicU64::new(1)), tx, egui::Context::default());
    let mut entries = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("listing timed out") {
            Msg::Batch(_, mut batch) => entries.append(&mut batch),
            Msg::Done(_, error) => {
                assert!(error.is_none());
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                return entries;
            }
            _ => panic!("unexpected message"),
        }
    }
}

#[test]
fn a_folder_link_is_a_folder_in_the_list() {
    let t = with_folder_link("link-list");
    let entries = list(&t.0);
    let seen: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.is_dir, e.is_link, e.type_text.as_str())).collect();
    assert_eq!(seen, [("jump", true, true, "Folder link"), ("real", true, false, "Folder")]);
    // It opens, with what it leads to inside.
    let inside = list(&t.0.join("jump"));
    assert_eq!(inside.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["inside.txt"]);
}

#[test]
fn deleting_a_folder_link_for_good_leaves_the_folder() {
    let t = with_folder_link("link-delete");
    delete_forever(&[t.0.join("jump")]);
    assert!(!taken(&t.0.join("jump")));
    assert!(t.0.join("real").join("inside.txt").exists());
}

#[test]
fn files_still_being_copied_are_not_listed() {
    let t = TempDir::new("unfinished");
    fs::write(t.0.join("done.txt"), "x").unwrap();
    fs::write(t.0.join(format!("~qs-{}-1.tmp", std::process::id())), "half").unwrap();
    assert_eq!(list(&t.0).iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["done.txt"]);
}

/// A shortcut made the way Windows' own programs make one.
fn shortcut(at: &Path, to: &str) {
    let script = format!(
        "$l = (New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $l.TargetPath = '{to}'; $l.Save()",
        at.display()
    );
    let made = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &script]).output().unwrap();
    assert!(made.status.success() && at.exists(), "could not make a shortcut");
}

#[test]
fn a_shortcut_to_a_folder_opens_here() {
    let t = TempDir::new("shortcut");
    let folder = t.0.join("Caf\u{e9} files");
    fs::create_dir(&folder).unwrap();
    let link = t.0.join("go.LNK");
    shortcut(&link, &folder.display().to_string());
    assert!(crate::win::same_item(&crate::shell::shortcut_target(&link).unwrap(), &folder));

    let (tx, rx) = mpsc::channel();
    spawn_open(link, 5, tx, egui::Context::default());
    match rx.recv_timeout(Duration::from_secs(10)).expect("nothing came back") {
        Msg::Resolved(5, path, PathKind::Folder) => assert!(crate::win::same_item(&path, &folder)),
        _ => panic!("the shortcut was not shown as a folder"),
    }
    assert!(crate::shell::shortcut_target(&t.0.join("missing.lnk")).is_none());
}

#[test]
fn a_path_handed_over_is_looked_at_first() {
    let t = TempDir::new("handed");
    fs::write(t.0.join("a.txt"), "x").unwrap();
    let kind_of = |path: PathBuf| {
        let (tx, rx) = mpsc::channel();
        spawn_show(path.clone(), tx, egui::Context::default());
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            Msg::Show(shown, kind) if shown == path => kind,
            _ => panic!("unexpected message"),
        }
    };
    assert!(matches!(kind_of(t.0.clone()), PathKind::Folder));
    assert!(matches!(kind_of(t.0.join("a.txt")), PathKind::File));
    assert!(matches!(kind_of(t.0.join("nope")), PathKind::Missing));
}
