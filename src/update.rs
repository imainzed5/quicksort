// Keeping QuickSort up to date.
//
// Every release on GitHub carries a small text file, update.txt, that says
// which version it is and what its files are (see .github/workflows/
// release.yml). Once a day, and whenever asked, a worker reads that file from
// the newest release. If it names a newer version, the worker downloads what
// this copy needs, checks it against the SHA-256 given, and reports it ready.
// The window then offers a restart; nothing is replaced until it is clicked.
//
// How the new version goes in depends on how this copy got here:
// - installed with the setup program: the new setup runs silently, replaces
//   the files and starts QuickSort again;
// - unzipped from the portable zip: the running quicksort.exe is renamed
//   aside (Windows allows that), the new one is put in its place and started,
//   and the next start deletes the old one;
// - anywhere it can't change its own file: the button opens the download
//   page instead.
//
// Downloads go through WinHTTP and the checksum through CNG, both part of
// Windows, so there are no networking or crypto libraries of our own.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::Sender,
    thread,
    time::{Duration, SystemTime},
};

use eframe::egui;

use crate::{App, fsops::Msg, win};

/// This copy's version, from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// update.txt of the newest release: GitHub sends `latest` on to it.
const LATEST: &str = "https://github.com/imainzed5/quicksort/releases/latest/download/update.txt";

/// Where people download QuickSort themselves.
pub const RELEASES_PAGE: &str = "https://github.com/imainzed5/quicksort/releases/latest";

/// The setup program's AppId (installer/quicksort.iss). Windows files the
/// installed copy under it, which is how a copy knows it was installed.
const SETUP_APP_ID: &str = "{48C3B15F-E65D-4C0D-A7D5-EE0C9107CF57}";

/// How often to look for a new version while checking automatically.
pub const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// Nothing QuickSort downloads is bigger than this; a larger answer is wrong.
const MAX_MANIFEST: usize = 64 * 1024;
const MAX_DOWNLOAD: usize = 200 * 1024 * 1024;

// ---- versions and update.txt ----------------------------------------------

/// A version as "major.minor.patch". Anything else, such as "0.3.0-beta",
/// doesn't parse, so a pre-release is never offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u64; 3]);

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.');
        let mut numbers = [0; 3];
        for n in &mut numbers {
            let part = parts.next()?;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *n = part.parse().ok()?;
        }
        parts.next().is_none().then_some(Self(numbers))
    }

    pub fn current() -> Self {
        Self::parse(VERSION).expect("the version in Cargo.toml is major.minor.patch")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}

/// One file of a release, named in update.txt.
#[derive(Clone, Debug, PartialEq)]
struct Asset {
    name: String,
    sha256: [u8; 32],
}

/// What update.txt says, e.g.
///
/// ```text
/// version=0.2.0
/// setup=QuickSort-0.2.0-setup.exe
/// setup_sha256=3f5a…
/// portable=QuickSort-0.2.0-portable.zip
/// portable_sha256=9c41…
/// ```
#[derive(Debug, PartialEq)]
struct Manifest {
    version: Version,
    setup: Option<Asset>,
    portable: Option<Asset>,
}

fn parse_manifest(text: &str) -> Option<Manifest> {
    let mut version = None;
    let (mut setup, mut setup_sum, mut portable, mut portable_sum) = (None, None, None, None);
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        match key.trim() {
            "version" => version = Version::parse(value),
            "setup" => setup = plain_name(value),
            "setup_sha256" => setup_sum = parse_hex(value),
            "portable" => portable = plain_name(value),
            "portable_sha256" => portable_sum = parse_hex(value),
            _ => {}
        }
    }
    let asset = |name: Option<String>, sha256: Option<[u8; 32]>| Some(Asset { name: name?, sha256: sha256? });
    Some(Manifest { version: version?, setup: asset(setup, setup_sum), portable: asset(portable, portable_sum) })
}

/// A file name that is safe both at the end of a URL and as a file of our
/// own: letters, digits, '-', '_' and '.', and no ".." or leading dot.
fn plain_name(name: &str) -> Option<String> {
    let ok = !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.contains("..")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    ok.then(|| name.to_owned())
}

fn parse_hex(text: &str) -> Option<[u8; 32]> {
    let bytes = text.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0; 32];
    for (i, pair) in bytes.chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

/// `name` next to the file `url` points at.
fn sibling_url(url: &str, name: &str) -> String {
    let base = url.rfind('/').map_or(url, |slash| &url[..=slash]);
    format!("{base}{name}")
}

// ---- what the worker reports ----------------------------------------------

/// How the new version will go in.
#[derive(Clone, Debug)]
pub enum How {
    /// Run this downloaded setup program silently.
    Setup(PathBuf),
    /// Put this downloaded quicksort.exe in place of the running one.
    Portable(PathBuf),
    /// This copy can't replace itself: open the download page.
    Page,
}

#[derive(Clone, Debug)]
pub struct Ready {
    pub version: Version,
    pub how: How,
}

#[derive(Debug)]
pub enum Event {
    /// A newer version was found and is being downloaded.
    Downloading(Version),
    Ready(Ready),
    UpToDate,
    Failed(String),
    /// The new version was started (or why it couldn't be): this copy can
    /// close.
    Restarted(Result<(), String>),
}

/// Where the updates are in the window's eyes.
#[derive(Debug, Default)]
pub enum State {
    #[default]
    Idle,
    /// Checking or downloading. `manual` when asked for from the menu, so
    /// the outcome is worth a word in the status bar.
    Busy { manual: bool, downloading: Option<Version> },
    Ready(Ready),
    Restarting(Ready),
}

// ---- how this copy got here -----------------------------------------------

enum ThisCopy {
    Installed,
    Portable,
    /// A folder it can't write to, or a build from source.
    Fixed,
}

fn this_copy() -> ThisCopy {
    // A build being worked on is never replaced by a release.
    if cfg!(debug_assertions) {
        return ThisCopy::Fixed;
    }
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) else {
        return ThisCopy::Fixed;
    };
    if win::installed_folder(SETUP_APP_ID).is_some_and(|installed| same_folder(&installed, &dir)) {
        ThisCopy::Installed
    } else if can_write_in(&dir) {
        ThisCopy::Portable
    } else {
        ThisCopy::Fixed
    }
}

/// Whether this copy was put here by the setup program.
pub fn is_installed() -> bool {
    matches!(this_copy(), ThisCopy::Installed)
}

fn same_folder(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => {
            let plain = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
            plain(a) == plain(b)
        }
    }
}

fn can_write_in(dir: &Path) -> bool {
    let probe = dir.join(format!(".quicksort-update-{}", std::process::id()));
    let made = fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_ok();
    if made {
        let _ = fs::remove_file(&probe);
    }
    made
}

/// Downloads wait here until they are used.
fn download_folder() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("QuickSort").join("updates"))
}

/// Where the running exe is put aside while a portable copy is replaced.
fn put_aside(exe: &Path) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

// ---- the workers ----------------------------------------------------------

/// Look for a newer version on a worker. With `only_if_waiting`, look only
/// if a download from last time is waiting to be used, so a restart doesn't
/// lose a ready update. Exactly one of UpToDate, Ready or Failed follows.
pub fn spawn_check(only_if_waiting: bool, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let send = |event| {
            let _ = tx.send(Msg::Update(event));
            ctx.request_repaint();
        };
        let waiting = download_folder().and_then(|d| fs::read_dir(d).ok()).is_some_and(|mut d| d.next().is_some());
        if only_if_waiting && !waiting {
            send(Event::UpToDate);
            return;
        }
        match check(&send) {
            Ok(Some(ready)) => send(Event::Ready(ready)),
            Ok(None) => {
                send(Event::UpToDate);
                // Whatever an earlier update left. The setup program that has
                // just updated this copy may be finishing, so give it time.
                if let Some(dir) = download_folder().filter(|d| d.exists()) {
                    retry(|| fs::remove_dir_all(&dir).is_ok() || !dir.exists());
                }
            }
            Err(e) => send(Event::Failed(e)),
        }
    });
}

fn check(send: &dyn Fn(Event)) -> Result<Option<Ready>, String> {
    // A test server can stand in for GitHub.
    let url = std::env::var("QUICKSORT_UPDATE_URL").unwrap_or_else(|_| LATEST.to_owned());
    let text = http::get(&url, MAX_MANIFEST).map_err(|e| match e {
        http::Error::Status(404) => "no release was found".to_owned(),
        e => e.to_string(),
    })?;
    let manifest =
        String::from_utf8(text).ok().and_then(|t| parse_manifest(&t)).ok_or("the release's update.txt can't be read")?;
    if manifest.version <= Version::current() {
        return Ok(None);
    }
    let version = manifest.version;
    let (asset, setup) = match this_copy() {
        ThisCopy::Installed => (manifest.setup, true),
        ThisCopy::Portable => (manifest.portable, false),
        ThisCopy::Fixed => (None, false),
    };
    let Some(asset) = asset else { return Ok(Some(Ready { version, how: How::Page })) };
    let dir = download_folder().ok_or("there is no folder to download to")?;
    fs::create_dir_all(&dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    let file = dir.join(&asset.name);
    let have = fs::read(&file).ok().and_then(|bytes| sha256(&bytes)) == Some(asset.sha256);
    if !have {
        send(Event::Downloading(version));
        // Only one download is kept: the one wanted now.
        if let Ok(old) = fs::read_dir(&dir) {
            for entry in old.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
        let bytes = http::get(&sibling_url(&url, &asset.name), MAX_DOWNLOAD).map_err(|e| e.to_string())?;
        if sha256(&bytes) != Some(asset.sha256) {
            return Err("the download was damaged on the way (its checksum doesn't match)".to_owned());
        }
        let part = file.with_extension("part");
        fs::write(&part, &bytes)
            .and_then(|()| fs::rename(&part, &file))
            .map_err(|e| format!("can't save the download: {e}"))?;
    }
    let how = if setup { How::Setup(file) } else { How::Portable(unzip_exe(&file, version)?) };
    Ok(Some(Ready { version, how }))
}

/// Take quicksort.exe out of the portable zip, next to it.
fn unzip_exe(zip: &Path, version: Version) -> Result<PathBuf, String> {
    let damaged = |e: &dyn std::fmt::Display| format!("the portable zip can't be read: {e}");
    let mut archive = zip::ZipArchive::new(fs::File::open(zip).map_err(|e| damaged(&e))?).map_err(|e| damaged(&e))?;
    let index = (0..archive.len())
        .find(|&i| {
            archive.name_for_index(i).is_some_and(|name| {
                let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
                name.eq_ignore_ascii_case("quicksort.exe")
            })
        })
        .ok_or("the portable zip has no quicksort.exe in it")?;
    let out = zip.with_file_name(format!("quicksort-{version}.exe"));
    let mut entry = archive.by_index(index).map_err(|e| damaged(&e))?;
    let mut file = fs::File::create(&out).map_err(|e| format!("can't unzip the update: {e}"))?;
    std::io::copy(&mut entry, &mut file).map_err(|e| format!("can't unzip the update: {e}"))?;
    Ok(out)
}

/// Put the new version in and start it, on a worker. Restarted follows.
pub fn spawn_restart(how: How, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let result = restart(&how);
        let _ = tx.send(Msg::Update(Event::Restarted(result)));
        ctx.request_repaint();
    });
}

fn restart(how: &How) -> Result<(), String> {
    match how {
        How::Setup(setup) => {
            // /SILENT shows only a progress bar. The setup closes this copy
            // if it is still open by then, and starts the new one at the end.
            Command::new(setup)
                .args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CLOSEAPPLICATIONS"])
                .spawn()
                .map(drop)
                .map_err(|e| format!("The update couldn't start: {e}"))
        }
        How::Portable(new) => {
            let exe = std::env::current_exe().map_err(|e| format!("Can't tell where QuickSort is: {e}"))?;
            let old = put_aside(&exe);
            let _ = fs::remove_file(&old);
            fs::rename(&exe, &old).map_err(|e| format!("Can't update {}: {e}", exe.display()))?;
            if let Err(e) = fs::copy(new, &exe) {
                // Put things back as they were.
                let _ = fs::remove_file(&exe);
                let _ = fs::rename(&old, &exe);
                return Err(format!("Can't update {}: {e}", exe.display()));
            }
            let _ = fs::remove_file(new);
            // Or the new copy would hand over to this one, which is closing.
            crate::handoff::let_go();
            Command::new(&exe).spawn().map(drop).map_err(|e| {
                crate::handoff::take_back();
                format!("QuickSort was updated but couldn't start again ({e}); open it yourself")
            })
        }
        How::Page => Err("There is nothing downloaded to install".to_owned()),
    }
}

/// Open the download page in the browser, on a worker.
pub fn spawn_open_page(tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        if let Err(e) = open::that_detached(RELEASES_PAGE) {
            let _ = tx.send(Msg::Status(format!("Can't open the download page: {e}")));
            ctx.request_repaint();
        }
    });
}

/// Delete the exe a portable update put aside. The copy that used it may
/// still be closing, so this tries for a little while.
pub fn spawn_cleanup() {
    if cfg!(debug_assertions) {
        return;
    }
    thread::spawn(|| {
        if let Ok(exe) = std::env::current_exe() {
            let old = put_aside(&exe);
            if old.exists() {
                retry(|| fs::remove_file(&old).is_ok() || !old.exists());
            }
        }
    });
}

/// Try `done` up to six times, five seconds apart.
fn retry(mut done: impl FnMut() -> bool) {
    for attempt in 0..6 {
        if attempt > 0 {
            thread::sleep(Duration::from_secs(5));
        }
        if done() {
            return;
        }
    }
}

/// Whole seconds since 1970, as stored in the settings.
pub fn now() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

// ---- SHA-256, by Windows ----------------------------------------------------

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptHash(
        algorithm: usize,
        secret: *const u8,
        secret_len: u32,
        input: *const u8,
        input_len: u32,
        output: *mut u8,
        output_len: u32,
    ) -> i32;
}

/// BCRYPT_SHA256_ALG_HANDLE: a ready-made handle, nothing to open or close.
const SHA256: usize = 0x41;

fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    let len = u32::try_from(data.len()).ok()?;
    // SAFETY: `data` and `out` are valid for the lengths given; no secret.
    let status = unsafe { BCryptHash(SHA256, std::ptr::null(), 0, data.as_ptr(), len, out.as_mut_ptr(), 32) };
    (status == 0).then_some(out)
}

// ---- HTTPS, by Windows ------------------------------------------------------

// Named as in the Windows documentation.
#[allow(clippy::upper_case_acronyms)]
mod http {
    use std::{
        ffi::c_void,
        ptr::{null, null_mut},
    };

    use crate::win::wide;

    type HINTERNET = *mut c_void;

    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> HINTERNET;
        fn WinHttpSetTimeouts(handle: HINTERNET, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
        fn WinHttpConnect(session: HINTERNET, server: *const u16, port: u16, reserved: u32) -> HINTERNET;
        fn WinHttpOpenRequest(
            connect: HINTERNET,
            verb: *const u16,
            object: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept: *const *const u16,
            flags: u32,
        ) -> HINTERNET;
        fn WinHttpSendRequest(
            request: HINTERNET,
            headers: *const u16,
            headers_len: u32,
            optional: *const c_void,
            optional_len: u32,
            total_len: u32,
            context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(request: HINTERNET, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            request: HINTERNET,
            level: u32,
            name: *const u16,
            buffer: *mut c_void,
            len: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(request: HINTERNET, buffer: *mut c_void, to_read: u32, read: *mut u32) -> i32;
        fn WinHttpCloseHandle(handle: HINTERNET) -> i32;
    }

    /// Windows' own proxy settings, as the browser uses them.
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    #[derive(Debug)]
    pub enum Error {
        BadUrl,
        /// A WinHTTP error code.
        Network(u32),
        Status(u32),
        TooBig,
    }

    impl std::fmt::Display for Error {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::BadUrl => write!(f, "the address is not a web address"),
                Self::Network(12002) => write!(f, "the connection timed out"),
                Self::Network(12007) => write!(f, "GitHub can't be reached; is this computer online?"),
                Self::Network(12029 | 12030) => write!(f, "the connection to GitHub failed"),
                Self::Network(code @ 12157..=12175) => write!(f, "the secure connection failed (error {code})"),
                Self::Network(code) => write!(f, "network error {code}"),
                Self::Status(code) => write!(f, "the server answered {code}"),
                Self::TooBig => write!(f, "the server sent more than expected"),
            }
        }
    }

    /// Closes the handle when dropped.
    struct Handle(HINTERNET);

    impl Handle {
        fn new(raw: HINTERNET) -> Result<Self, Error> {
            if raw.is_null() { Err(last_error()) } else { Ok(Self(raw)) }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a handle WinHTTP gave us, closed once.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }

    fn last_error() -> Error {
        Error::Network(std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32)
    }

    fn check(ok: i32) -> Result<(), Error> {
        if ok != 0 { Ok(()) } else { Err(last_error()) }
    }

    /// (https, host, port, path and query)
    pub(super) fn split_url(url: &str) -> Option<(bool, &str, u16, &str)> {
        let (secure, rest) = match url.strip_prefix("https://") {
            Some(rest) => (true, rest),
            None => (false, url.strip_prefix("http://")?),
        };
        let (authority, path) = rest.find('/').map_or((rest, "/"), |slash| rest.split_at(slash));
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (authority, if secure { 443 } else { 80 }),
        };
        (!host.is_empty()).then_some((secure, host, port, path))
    }

    /// GET `url`, following redirects, and return the body. Blocks: call it
    /// on a worker.
    pub fn get(url: &str, max: usize) -> Result<Vec<u8>, Error> {
        let (secure, host, port, path) = split_url(url).ok_or(Error::BadUrl)?;
        let agent = wide(format!("QuickSort/{}", super::VERSION));
        // SAFETY: every string is NUL-terminated and outlives the call that
        // reads it; each handle is used only while it is open.
        unsafe {
            let session =
                Handle::new(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
            check(WinHttpSetTimeouts(session.0, 15_000, 15_000, 15_000, 30_000))?;
            let connect = Handle::new(WinHttpConnect(session.0, wide(host).as_ptr(), port, 0))?;
            let flags = if secure { WINHTTP_FLAG_SECURE } else { 0 };
            let request = Handle::new(WinHttpOpenRequest(
                connect.0,
                wide("GET").as_ptr(),
                wide(path).as_ptr(),
                null(),
                null(),
                null(),
                flags,
            ))?;
            check(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
            check(WinHttpReceiveResponse(request.0, null_mut()))?;
            let (mut status, mut len) = (0u32, 4u32);
            check(WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut status as *mut u32).cast(),
                &mut len,
                null_mut(),
            ))?;
            if status != 200 {
                return Err(Error::Status(status));
            }
            let mut body = Vec::new();
            let mut chunk = vec![0u8; 64 * 1024];
            loop {
                let mut read = 0u32;
                check(WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut read))?;
                if read == 0 {
                    return Ok(body);
                }
                body.extend_from_slice(&chunk[..read as usize]);
                if body.len() > max {
                    return Err(Error::TooBig);
                }
            }
        }
    }

}

// ---- in the window ----------------------------------------------------------

impl App {
    /// Called once at start: tidy up after an update, and pick up a
    /// download that is still waiting from last time.
    pub(crate) fn start_updates(&mut self, ctx: &egui::Context) {
        spawn_cleanup();
        if self.auto_update && !cfg!(debug_assertions) && !self.update_due() {
            self.update = State::Busy { manual: false, downloading: None };
            spawn_check(true, self.tx.clone(), ctx.clone());
        }
    }

    fn update_due(&self) -> bool {
        let since = now() - self.update_checked;
        !(0..CHECK_EVERY.as_secs() as i64).contains(&since)
    }

    /// Every frame: start the daily check when it is due.
    pub(crate) fn keep_up_to_date(&mut self, ctx: &egui::Context) {
        if self.auto_update && !cfg!(debug_assertions) && matches!(self.update, State::Idle) && self.update_due() {
            self.check_for_updates(false, ctx);
        }
    }

    pub(crate) fn check_for_updates(&mut self, manual: bool, ctx: &egui::Context) {
        match &self.update {
            State::Idle => {}
            State::Busy { manual: was_manual, downloading } => {
                // Already under way: from now on, say how it ends.
                if manual && !was_manual {
                    self.status = "Checking for updates…".to_owned();
                    self.update = State::Busy { manual, downloading: *downloading };
                }
                return;
            }
            State::Ready(_) | State::Restarting(_) => return,
        }
        self.update_checked = now();
        self.update = State::Busy { manual, downloading: None };
        if manual {
            self.status = "Checking for updates…".to_owned();
        }
        spawn_check(false, self.tx.clone(), ctx.clone());
    }

    pub(crate) fn update_event(&mut self, event: Event, ctx: &egui::Context) {
        let manual = matches!(self.update, State::Busy { manual: true, .. });
        match event {
            Event::Downloading(version) => {
                self.update = State::Busy { manual, downloading: Some(version) };
                if manual {
                    self.status = format!("Downloading QuickSort {version}…");
                }
            }
            Event::Ready(ready) => {
                if manual {
                    self.status = match ready.how {
                        How::Page => format!("QuickSort {} is out", ready.version),
                        _ => format!("QuickSort {} is ready: restart to update", ready.version),
                    };
                }
                self.update = State::Ready(ready);
            }
            Event::UpToDate => {
                self.update = State::Idle;
                if manual {
                    self.status = format!("QuickSort {VERSION} is up to date");
                }
            }
            Event::Failed(error) => {
                self.update = State::Idle;
                if manual {
                    self.status = format!("Couldn't check for updates: {error}");
                }
            }
            Event::Restarted(Ok(())) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Event::Restarted(Err(error)) => {
                if let State::Restarting(ready) = std::mem::take(&mut self.update) {
                    self.update = State::Ready(ready);
                }
                self.status = error;
            }
        }
    }

    /// The update button was clicked.
    pub(crate) fn install_update(&mut self, ctx: &egui::Context) {
        let State::Ready(ready) = &self.update else { return };
        if matches!(ready.how, How::Page) {
            spawn_open_page(self.tx.clone(), ctx.clone());
            return;
        }
        if !self.jobs.is_empty() || self.busy_ops > 0 {
            self.status = "Wait for the copying to finish, then restart to update".to_owned();
            return;
        }
        // Written now, so the new version opens the same tabs.
        self.snapshot().save_now();
        let ready = ready.clone();
        self.status = format!("Updating to QuickSort {}…", ready.version);
        spawn_restart(ready.how.clone(), self.tx.clone(), ctx.clone());
        self.update = State::Restarting(ready);
    }

    /// The toolbar's update button: its text, its tooltip and whether it
    /// can be clicked. None while there is nothing to offer.
    pub(crate) fn update_button(&self) -> Option<(&'static str, String, bool)> {
        match &self.update {
            State::Ready(Ready { version, how: How::Page }) => {
                Some(("Update available", format!("QuickSort {version} is out. Click to open its download page."), true))
            }
            State::Ready(Ready { version, .. }) => Some((
                "Restart to update",
                format!("QuickSort {version} is downloaded. Click to restart QuickSort with it; your tabs stay open."),
                true,
            )),
            State::Restarting(Ready { version, .. }) => Some(("Updating…", format!("Starting QuickSort {version}"), false)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        let v = |t| Version::parse(t).unwrap();
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.99.99"));
        assert_eq!(v("v0.2.1"), v("0.2.1"));
        assert_eq!(v(" 0.2.1\r"), v("0.2.1"));
        assert_eq!(v("0.2.1").to_string(), "0.2.1");
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "0.3.0-beta", "1..2", "1.2.+3", "-1.2.3"] {
            assert_eq!(Version::parse(bad), None, "{bad:?}");
        }
        assert_eq!(Version::current().to_string(), VERSION);
    }

    #[test]
    fn update_txt_is_read_and_checked() {
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let text = format!(
            "version=0.2.0\r\nsetup=QuickSort-0.2.0-setup.exe\r\nsetup_sha256={sum}\r\n\
             portable=QuickSort-0.2.0-portable.zip\r\nportable_sha256={}\r\nsomething_new=ignored\r\n",
            sum.to_uppercase()
        );
        let m = parse_manifest(&text).unwrap();
        assert_eq!(m.version, Version::parse("0.2.0").unwrap());
        assert_eq!(m.setup.as_ref().unwrap().name, "QuickSort-0.2.0-setup.exe");
        assert_eq!(m.setup.as_ref().unwrap().sha256, m.portable.as_ref().unwrap().sha256);
        assert_eq!(m.setup.unwrap().sha256[..3], [0xba, 0x78, 0x16]);

        // A file without its checksum, or with an odd name, is left out.
        let m = parse_manifest(&format!("version=0.2.0\nsetup=x.exe\nportable=..\\evil.exe\nportable_sha256={sum}")).unwrap();
        assert_eq!((m.setup, m.portable), (None, None));
        for name in ["", ".hidden", "a/b.exe", "a\\b.exe", "a..b", "c:x.exe", "x y.exe"] {
            assert_eq!(plain_name(name), None, "{name:?}");
        }
        assert_eq!(parse_hex(&sum[1..]), None);
        assert_eq!(parse_hex(&format!("{}zz", &sum[2..])), None);
        // No version, no update.
        assert_eq!(parse_manifest(&format!("setup=a.exe\nsetup_sha256={sum}")), None);
        assert_eq!(parse_manifest("<!DOCTYPE html>"), None);
    }

    #[test]
    fn windows_works_out_sha256() {
        assert_eq!(sha256(b"abc"), parse_hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert_eq!(sha256(b""), parse_hex("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"));
    }

    #[test]
    fn web_addresses_are_split_and_joined() {
        assert_eq!(
            http::split_url(LATEST),
            Some((true, "github.com", 443, "/imainzed5/quicksort/releases/latest/download/update.txt"))
        );
        assert_eq!(http::split_url("http://127.0.0.1:8765/u.txt?x=1"), Some((false, "127.0.0.1", 8765, "/u.txt?x=1")));
        assert_eq!(http::split_url("https://example.com"), Some((true, "example.com", 443, "/")));
        for bad in ["ftp://x/y", "https://", "https://host:port/", "github.com/x"] {
            assert_eq!(http::split_url(bad), None, "{bad:?}");
        }
        assert_eq!(
            sibling_url(LATEST, "QuickSort-0.2.0-setup.exe"),
            "https://github.com/imainzed5/quicksort/releases/latest/download/QuickSort-0.2.0-setup.exe"
        );
    }

    #[test]
    fn the_portable_zip_gives_up_its_exe() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("quicksort-update-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("QuickSort-9.9.9-portable.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&zip_path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("README.md", options).unwrap();
        zip.write_all(b"read me").unwrap();
        zip.start_file("QuickSort/QuickSort.EXE", options).unwrap();
        zip.write_all(b"MZ new version").unwrap();
        zip.finish().unwrap();
        let exe = unzip_exe(&zip_path, Version::parse("9.9.9").unwrap()).unwrap();
        assert_eq!(exe, dir.join("quicksort-9.9.9.exe"));
        assert_eq!(fs::read(&exe).unwrap(), b"MZ new version");

        let empty = dir.join("empty.zip");
        zip::ZipWriter::new(fs::File::create(&empty).unwrap()).finish().unwrap();
        assert!(unzip_exe(&empty, Version::parse("9.9.9").unwrap()).unwrap_err().contains("no quicksort.exe"));
        let _ = fs::remove_dir_all(&dir);
    }
}
