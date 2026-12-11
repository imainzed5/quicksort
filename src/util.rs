// Small helpers shared by the workers and the UI: how sizes, dates and names
// are written, the rules for a valid Windows file name, and the "natural"
// name order that puts file2 before file10.

use std::{cmp::Ordering, time::SystemTime};

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn format_time(time: Option<SystemTime>) -> String {
    match time {
        Some(t) => chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

/// A count with its thousands marked: 6348 becomes "6,348".
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A date the way people say it: "Today, 10:22", "Yesterday, 16:41", or
/// "8 Dec 2026, 20:03" for anything older.
pub fn friendly_time(time: Option<SystemTime>) -> String {
    let Some(time) = time else { return String::new() };
    let local = chrono::DateTime::<chrono::Local>::from(time);
    let today = chrono::Local::now().date_naive();
    let day = local.date_naive();
    let clock = local.format("%H:%M");
    if day == today {
        format!("Today, {clock}")
    } else if today.pred_opt() == Some(day) {
        format!("Yesterday, {clock}")
    } else {
        format!("{}, {clock}", local.format("%-d %b %Y"))
    }
}

pub fn time_ago(time: SystemTime) -> String {
    let secs = SystemTime::now().duration_since(time).map_or(0, |d| d.as_secs());
    match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        86_400..604_800 => format!("{} d ago", secs / 86_400),
        _ => friendly_time(Some(time)),
    }
}

/// "12 s", "3 min", "1 h 20 min": how long something still has to run.
pub fn human_duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs.div_ceil(60)),
        _ => format!("{} h {} min", secs / 3600, (secs % 3600) / 60),
    }
}

/// What sort of thing a file is, in words: "PNG image", "PDF document".
pub fn type_label(is_dir: bool, ext: &str) -> String {
    if is_dir {
        return "Folder".to_owned();
    }
    let whole = match ext {
        "" => "File",
        "pdf" => "PDF document",
        "txt" | "log" => "Plain text",
        "md" => "Markdown",
        "doc" | "docx" => "Word document",
        "xls" | "xlsx" => "Excel workbook",
        "ppt" | "pptx" => "PowerPoint",
        "exe" => "Application",
        "msi" => "Installer",
        "lnk" => "Shortcut",
        "url" => "Web shortcut",
        "html" | "htm" => "Web page",
        _ => "",
    };
    if !whole.is_empty() {
        return whole.to_owned();
    }
    let kind = match ext {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "heic" | "tif" | "tiff" | "ico" | "svg" | "avif" => "image",
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "wma" | "opus" => "audio",
        "mp4" | "mov" | "mkv" | "avi" | "wmv" | "webm" | "m4v" => "video",
        "zip" | "7z" | "rar" | "gz" | "tar" | "tgz" | "bz2" | "xz" => "archive",
        "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "cs" | "java" | "go" | "rb" | "php" | "swift" | "kt" => "source",
        _ => "file",
    };
    format!("{} {kind}", ext.to_uppercase())
}

/// Shorten a long name in the middle, keeping the start and the extension.
pub fn shorten(name: &str, max: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= max {
        return name.to_owned();
    }
    let tail = 10.min(max / 3);
    let head = max - tail - 1;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// Order names the way people read them: runs of digits compare as numbers,
/// so "file2" comes before "file10". Expects both sides already lower-cased.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < x.len() && j < y.len() {
        if x[i].is_ascii_digit() && y[j].is_ascii_digit() {
            let (start_i, start_j) = (i, j);
            while i < x.len() && x[i].is_ascii_digit() {
                i += 1;
            }
            while j < y.len() && y[j].is_ascii_digit() {
                j += 1;
            }
            // Without leading zeros, a longer number is a larger number.
            let strip = |digits: &[u8]| {
                let zeros = digits.iter().take_while(|&&d| d == b'0').count();
                digits.len().min(zeros)
            };
            let (n, m) = (&x[start_i..i], &y[start_j..j]);
            let (n, m) = (&n[strip(n)..], &m[strip(m)..]);
            let ord = n.len().cmp(&m.len()).then_with(|| n.cmp(m));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            if x[i] != y[j] {
                return x[i].cmp(&y[j]);
            }
            i += 1;
            j += 1;
        }
    }
    // One is a prefix of the other, or they differ only in leading zeros.
    (x.len() - i).cmp(&(y.len() - j)).then_with(|| a.cmp(b))
}

/// Whether Windows will accept `name` for a file or folder; the error is
/// worded for the status bar.
pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("A name can't be empty".to_owned());
    }
    if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || name.chars().any(|c| (c as u32) < 32) {
        return Err("A name can't contain \\ / : * ? \" < > |".to_owned());
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err("A name can't end with a dot or a space".to_owned());
    }
    // Device names are reserved with or without an extension ("NUL.txt").
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit() && n != "0")
    };
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT") {
        return Err(format!("\"{stem}\" is a name Windows keeps for itself"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order_reads_numbers_as_numbers() {
        let mut names = vec!["file10.txt", "file2.txt", "file1.txt", "file02.txt", "a", "file", "file20b", "file20a"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, ["a", "file", "file1.txt", "file02.txt", "file2.txt", "file10.txt", "file20a", "file20b"]);
        assert_eq!(natural_cmp("same", "same"), Ordering::Equal);
        // Huge numbers must not overflow anything.
        assert_eq!(natural_cmp("n99999999999999999999999999", "n100000000000000000000000000"), Ordering::Less);
    }

    #[test]
    fn names_windows_refuses_are_caught() {
        assert!(validate_name("report.txt").is_ok());
        assert!(validate_name("console.txt").is_ok());
        assert!(validate_name("COM10").is_ok());
        for bad in ["", "a/b", "a:b", "what?", "trailing.", "trailing ", "CON", "nul.txt", "com1", "LPT9.log", "tab\there"] {
            assert!(validate_name(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn sizes_and_durations_are_readable() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(300 * 1024 * 1024), "300 MB");
        assert_eq!(human_duration(45), "45 s");
        assert_eq!(human_duration(61), "2 min");
        assert_eq!(human_duration(3700), "1 h 1 min");
        assert_eq!(shorten("a-very-long-file-name.txt", 12), "a-very-….txt");
    }

    #[test]
    fn dates_and_kinds_read_naturally() {
        let now = SystemTime::now();
        assert!(friendly_time(Some(now)).starts_with("Today, "));
        let two_days = std::time::Duration::from_secs(2 * 86_400 + 60);
        let older = friendly_time(Some(now - two_days));
        assert!(!older.starts_with("Today") && !older.starts_with("Yesterday") && older.contains(", "));
        assert_eq!(friendly_time(None), "");
        assert_eq!(type_label(false, "png"), "PNG image");
        assert_eq!(type_label(false, "pdf"), "PDF document");
        assert_eq!(type_label(false, "xyz"), "XYZ file");
        assert_eq!(type_label(false, ""), "File");
        assert_eq!(type_label(true, ""), "Folder");
    }

    #[test]
    fn counts_get_thousands_separators() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(6348), "6,348");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }
}
