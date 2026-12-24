# QuickSort

A fast, lightweight file manager for Windows, in Rust with egui/eframe. The folder is called `quickfiles`; the app, crate
and GitHub repo are all `quicksort`.

`README.md` covers every feature and shortcut. Its "How it is built" section says what each source file is for.

## Commands

Windows only: needs stable Rust (2024 edition) with the MSVC toolchain. It does not build on Linux, so not in a Linux
cloud session either; pushing a branch runs the tests and build on GitHub.

```
cargo run
cargo test
cargo clippy
cargo build --release    # target\release\quicksort.exe
```

GitHub skips three tests that need a signed-in Windows user (two Recycle Bin, one thumbnail). Run the full `cargo test`
on a PC.

## Rules

- **The window never waits on the disk.** Listing, search, copying, thumbnails, clipboard and network work all run on a
  background thread, which sends its result to the UI over a channel (`Msg` in `src/fsops.rs`) and requests a repaint.
- Results carry a generation number, so one for a folder the user has left is dropped. Keep that for new work.
- **Never lose a file.** Replace writes the new file beside the old one and swaps it in only when complete. Deleting goes to
  the Recycle Bin, and asks first where there is none. Add tests for changes to `transfer.rs` or `fsops.rs`.
- Something the user can do is an `Action` in `src/actions.rs`, not logic inside a view.
- Keep it small and light: build only visible rows, stay on the `glow` renderer, and ask before adding a dependency.
  Raw Win32 calls go in `src/win.rs`, and shell/COM work in `src/shell.rs`.
- When a feature or shortcut changes, update `README.md`.

## Git and releases

- **Pushing a `v*.*.*` tag publishes a release, and installed copies update themselves to it.** Only when asked, and the tag
  must match the version in `Cargo.toml`.
- Commit messages carry no co-author or AI attribution lines. Commit or push only when asked.
