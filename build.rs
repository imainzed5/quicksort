// Gives quicksort.exe its icon and version details. Windows reads both from
// the file itself: Explorer, the taskbar, Task Manager and the installer.

fn main() {
    println!("cargo:rerun-if-changed=assets/quicksort.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    // Icon id 1: the one Windows shows for the file, and the one the window
    // asks for by number (see `win::set_window_icon`).
    res.set_icon("assets/quicksort.ico")
        // Task Manager lists the process by its description.
        .set("FileDescription", "QuickSort")
        .set("ProductName", "QuickSort")
        .set("OriginalFilename", "quicksort.exe")
        .set("LegalCopyright", "MIT License");
    if let Err(e) = res.compile() {
        panic!("could not add the icon and version details to the executable: {e}");
    }
}
