// Packing files into a .zip and unpacking one. Both run as jobs in the
// transfer queue, so they have the same progress bar, pause and cancel as a
// copy, and neither ever overwrites anything: a new archive or a new folder
// always gets a name that is free.

use std::{
    ffi::OsStr,
    fs,
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
};

use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{
    fsops::{UndoOp, tree_totals, unique_dest},
    transfer::{Failure, Outcome, Progress, cancelled},
};

const CHUNK: usize = 128 * 1024;

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Copy everything from `from` to `to`, counting bytes, waiting out pauses
/// and stopping with an "interrupted" error if the job is cancelled.
fn pump(from: &mut impl Read, to: &mut impl Write, progress: &Progress) -> io::Result<()> {
    let mut buffer = vec![0u8; CHUNK];
    loop {
        if progress.wait_if_paused() {
            return Err(cancelled());
        }
        let read = from.read(&mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        to.write_all(&buffer[..read])?;
        progress.done_bytes.fetch_add(read as u64, Relaxed);
    }
}

struct Packer<'a> {
    writer: ZipWriter<BufWriter<fs::File>>,
    progress: &'a Progress,
    failures: Vec<Failure>,
    files: usize,
}

impl Packer<'_> {
    /// Add `path` to the archive as `name` (folders with everything in them).
    /// A file that can't be read is noted and left out; only a cancel or a
    /// failure to write the archive itself stops the whole thing.
    fn add(&mut self, path: &Path, name: String) -> io::Result<()> {
        if self.progress.wait_if_paused() {
            return Err(cancelled());
        }
        let md = match fs::symlink_metadata(path) {
            Ok(md) => md,
            Err(e) => {
                self.failures.push(Failure { path: path.to_path_buf(), error: e.to_string() });
                return Ok(());
            }
        };
        if md.file_type().is_symlink() && path.is_dir() {
            return Ok(()); // A link to a folder is not followed (it may loop).
        }
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        if md.is_dir() {
            self.writer.add_directory(name.clone(), options)?;
            let reader = match fs::read_dir(path) {
                Ok(reader) => reader,
                Err(e) => {
                    self.failures.push(Failure { path: path.to_path_buf(), error: e.to_string() });
                    return Ok(());
                }
            };
            for item in reader.flatten() {
                // Names inside a zip always use forward slashes.
                self.add(&item.path(), format!("{name}/{}", item.file_name().to_string_lossy()))?;
            }
            return Ok(());
        }

        let mut file = match fs::File::open(path) {
            Ok(file) => file,
            Err(e) => {
                self.failures.push(Failure { path: path.to_path_buf(), error: e.to_string() });
                return Ok(());
            }
        };
        self.progress.set_current(path);
        self.writer.start_file(name, options.large_file(md.len() >= u32::MAX as u64))?;
        match pump(&mut file, &mut self.writer, self.progress) {
            Ok(()) => self.files += 1,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            Err(e) => {
                // Drop the half-written entry and carry on with the rest.
                self.writer.abort_file()?;
                self.failures.push(Failure { path: path.to_path_buf(), error: e.to_string() });
            }
        }
        Ok(())
    }
}

/// Pack `sources` into one new .zip file in `dest_dir`.
pub fn zip(sources: &[PathBuf], dest_dir: &Path, progress: &Progress) -> Outcome {
    let Some(first) = sources.first() else { return Outcome::message("Nothing to compress") };
    // One thing: name the archive after it. Several: after their folder.
    let stem = if sources.len() > 1 {
        dest_dir.file_name()
    } else if first.is_dir() {
        first.file_name()
    } else {
        first.file_stem()
    };
    let stem = stem.map_or_else(|| "Archive".to_owned(), |s| s.to_string_lossy().into_owned());
    let target = unique_dest(dest_dir, OsStr::new(&format!("{stem}.zip")));

    let keep_going = || !progress.cancel.load(Relaxed);
    let total: u64 = sources
        .iter()
        .map(|src| match fs::symlink_metadata(src) {
            Ok(md) if md.is_dir() => tree_totals(src, &keep_going).map_or(0, |(bytes, _)| bytes),
            Ok(md) => md.len(),
            Err(_) => 0,
        })
        .sum();
    progress.total_bytes.store(total, Relaxed);

    let packed = (|| {
        // `create_new`: never write over a file that appeared meanwhile.
        let file = fs::File::options().write(true).create_new(true).open(&target)?;
        let mut packer = Packer { writer: ZipWriter::new(BufWriter::new(file)), progress, failures: Vec::new(), files: 0 };
        for src in sources {
            packer.add(src, name_of(src))?;
            progress.done_items.fetch_add(1, Relaxed);
        }
        packer.writer.finish()?.flush()?;
        Ok::<_, io::Error>((packer.files, packer.failures))
    })();

    match packed {
        Ok((files, failures)) => {
            let mut text = format!("Compressed {files} file(s) into {}", name_of(&target));
            if !failures.is_empty() {
                text += &format!(" — {} could not be read", failures.len());
            }
            Outcome { text, failures, retry: None, undo: Some(UndoOp::Created(vec![target])) }
        }
        Err(e) => {
            // The archive is new and ours, so an unfinished one is removed.
            let _ = fs::remove_file(&target);
            if e.kind() == io::ErrorKind::Interrupted {
                Outcome::message("Cancelled — no archive was made")
            } else {
                Outcome::message(format!("Could not create {}: {e}", name_of(&target)))
            }
        }
    }
}

/// Unpack one archive into the new, empty folder `out`. Returns how many
/// files came out.
fn unpack(archive: &Path, out: &Path, progress: &Progress, failures: &mut Vec<Failure>) -> io::Result<usize> {
    let mut zip = ZipArchive::new(BufReader::new(fs::File::open(archive)?))?;
    let size = zip.decompressed_size().map_or(0, |bytes| bytes.min(u64::MAX as u128) as u64);
    progress.total_bytes.fetch_add(size, Relaxed);
    let mut files = 0;
    for index in 0..zip.len() {
        if progress.wait_if_paused() {
            return Err(cancelled());
        }
        let mut entry = match zip.by_index(index) {
            Ok(entry) => entry,
            Err(e) => {
                // Typically an entry protected by a password.
                failures.push(Failure { path: archive.to_path_buf(), error: format!("entry {}: {e}", index + 1) });
                continue;
            }
        };
        // An archive must not be able to write outside its own folder
        // ("..\..\Windows\..."): such a name is refused, not obeyed.
        let Some(inside) = entry.enclosed_name() else {
            failures.push(Failure { path: archive.to_path_buf(), error: format!("unsafe path refused: {}", entry.name()) });
            continue;
        };
        let target = out.join(inside);
        let written = if entry.is_dir() {
            fs::create_dir_all(&target)
        } else {
            (|| {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                progress.set_current(&target);
                let mut file = fs::File::create(&target)?;
                pump(&mut entry, &mut file, progress)?;
                files += 1;
                Ok(())
            })()
        };
        match written {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            Err(e) => failures.push(Failure { path: target, error: e.to_string() }),
        }
    }
    Ok(files)
}

/// Unpack each of `archives` into a folder of its own inside `dest_dir`.
pub fn unzip(archives: &[PathBuf], dest_dir: &Path, progress: &Progress) -> Outcome {
    let mut failures = Vec::new();
    let mut made = Vec::new();
    let mut files = 0;
    for archive in archives {
        let stem = archive.file_stem().unwrap_or(OsStr::new("Extracted"));
        let out = unique_dest(dest_dir, stem);
        if let Err(e) = fs::create_dir(&out) {
            failures.push(Failure { path: archive.clone(), error: e.to_string() });
            continue;
        }
        match unpack(archive, &out, progress, &mut failures) {
            Ok(count) => {
                files += count;
                made.push(out);
            }
            Err(e) => {
                // The folder is new and ours, so a half-filled one is removed.
                let _ = fs::remove_dir_all(&out);
                if e.kind() == io::ErrorKind::Interrupted {
                    break;
                }
                failures.push(Failure { path: archive.clone(), error: e.to_string() });
            }
        }
        progress.done_items.fetch_add(1, Relaxed);
    }

    let mut text = if progress.cancel.load(Relaxed) {
        format!("Cancelled — extracted {} of {} archive(s)", made.len(), archives.len())
    } else if let [only] = &made[..] {
        format!("Extracted {files} file(s) to {}", name_of(only))
    } else {
        format!("Extracted {files} file(s) from {} archive(s)", made.len())
    };
    if !failures.is_empty() {
        text += &format!(" — {} problem(s)", failures.len());
    }
    let undo = (!made.is_empty()).then_some(UndoOp::Created(made));
    Outcome { text, failures, retry: None, undo }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("quicksort-zip-{tag}-{}", std::process::id()));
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
    fn a_folder_survives_being_zipped_and_unzipped() {
        let t = TempDir::new("roundtrip");
        let src = t.0.join("Photos");
        fs::create_dir_all(src.join("2024/empty")).unwrap();
        fs::write(src.join("a.txt"), "alpha").unwrap();
        fs::write(src.join("2024/b.bin"), vec![9u8; 300_000]).unwrap();

        let progress = Progress::default();
        let packed = zip(std::slice::from_ref(&src), &t.0, &progress);
        assert_eq!(packed.text, "Compressed 2 file(s) into Photos.zip");
        assert!(packed.failures.is_empty());
        assert_eq!(progress.done_bytes.load(Relaxed), 300_005);
        let archive = t.0.join("Photos.zip");
        assert!(fs::metadata(&archive).unwrap().len() < 300_000, "the data should have been compressed");

        // "Photos" exists, so the extracted copy must not land on top of it.
        let unpacked = unzip(&[archive], &t.0, &Progress::default());
        assert_eq!(unpacked.text, "Extracted 2 file(s) to Photos (2)");
        let out = t.0.join("Photos (2)/Photos");
        assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "alpha");
        assert_eq!(fs::read(out.join("2024/b.bin")).unwrap(), vec![9u8; 300_000]);
        assert!(out.join("2024/empty").is_dir());
    }

    #[test]
    fn a_second_archive_never_overwrites_the_first() {
        let t = TempDir::new("unique");
        fs::write(t.0.join("note.txt"), "one").unwrap();
        zip(&[t.0.join("note.txt")], &t.0, &Progress::default());
        fs::write(t.0.join("note.txt"), "two, and longer").unwrap();
        let second = zip(&[t.0.join("note.txt")], &t.0, &Progress::default());
        assert_eq!(second.text, "Compressed 1 file(s) into note (2).zip");
        assert!(t.0.join("note.zip").exists() && t.0.join("note (2).zip").exists());
    }

    #[test]
    fn a_cancelled_zip_leaves_no_archive() {
        let t = TempDir::new("cancel");
        fs::write(t.0.join("big.bin"), vec![1u8; 1_000_000]).unwrap();
        let progress = Progress::default();
        progress.cancel.store(true, Relaxed);
        let outcome = zip(&[t.0.join("big.bin")], &t.0, &progress);
        assert!(outcome.text.starts_with("Cancelled"), "{}", outcome.text);
        assert!(!t.0.join("big.zip").exists());
    }

    #[test]
    fn an_archive_cannot_write_outside_its_folder() {
        let t = TempDir::new("slip");
        let archive = t.0.join("evil.zip");
        let mut writer = ZipWriter::new(fs::File::create(&archive).unwrap());
        writer.start_file("../escaped.txt", SimpleFileOptions::default()).unwrap();
        writer.write_all(b"out").unwrap();
        writer.start_file("fine.txt", SimpleFileOptions::default()).unwrap();
        writer.write_all(b"in").unwrap();
        writer.finish().unwrap();

        let outcome = unzip(&[archive], &t.0, &Progress::default());
        assert!(!t.0.join("escaped.txt").exists(), "a file escaped the extraction folder");
        assert_eq!(fs::read_to_string(t.0.join("evil/fine.txt")).unwrap(), "in");
        assert_eq!(outcome.failures.len(), 1);
    }

    #[test]
    fn a_file_that_is_not_an_archive_is_reported_and_leaves_no_folder() {
        let t = TempDir::new("notzip");
        fs::write(t.0.join("fake.zip"), "this is not a zip file").unwrap();
        let outcome = unzip(&[t.0.join("fake.zip")], &t.0, &Progress::default());
        assert_eq!(outcome.failures.len(), 1);
        assert!(!t.0.join("fake").exists());
    }
}
