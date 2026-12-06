use super::*;
use std::sync::mpsc;

/// A fresh empty folder for one test, removed again when dropped.
struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("quickfiles-test-{tag}-{}", std::process::id()));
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
    let missing = std::env::temp_dir().join("quickfiles-test-does-not-exist");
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

#[test]
fn delete_goes_to_recycle_bin() {
    let t = TempDir::new("trash");
    let file = t.0.join("quickfiles-delete-test.txt");
    fs::write(&file, "bye").unwrap();
    let (tx, rx) = mpsc::channel();
    spawn_trash(vec![file.clone()], tx, egui::Context::default());
    let Ok(Msg::OpDone(None, text)) = rx.recv_timeout(Duration::from_secs(20)) else { panic!("no OpDone") };
    assert!(text.starts_with("Moved 1 item"), "{text}");
    assert!(!file.exists());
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
