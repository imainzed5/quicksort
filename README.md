# QuickFiles

A fast, lightweight file manager for Windows, written in Rust.

QuickFiles exists because Windows Explorer gets slow and stops responding. Its one hard rule: **the window never waits on the disk.** Every folder listing, search, copy, thumbnail and network lookup runs on a background thread, so the interface stays responsive even when a drive or a network share does not.

## Features

- **Tabs** — each tab keeps its own folder, history, selection and sort order.
- **Home dashboard** — drives with free space, your usual places, recent folders and recent files at a glance.
- **List and thumbnail views** — real Windows file icons, plus image previews in thumbnail view.
- **File operations** — copy, cut, paste, rename, new folder, delete to the Recycle Bin.
- **Safe pasting** — a name clash stops and asks (Keep both / Replace / Skip / Cancel) before anything is touched.
- **Progress and cancel** — large copies show a progress bar and can be cancelled.
- **Windows clipboard** — copy in QuickFiles and paste in Explorer, or the other way round.
- **Drag and drop** — inside the app and to or from other windows.
- **Search** — filter the current folder as you type, or press Enter to search its subfolders.
- **Windows right-click menu on demand** — "More options…" opens the full shell menu (7-Zip, Send to, and so on) on its own thread, so slow shell add-ons cannot freeze the app. Properties and Open with are built in.
- **Recycle Bin** — browse, restore, delete forever, or empty it.
- **Network** — browse computers and shares, or type `\\server\share` in the address bar.
- **Auto-refresh** — the list updates when the folder changes on disk.

## Install

There is no installer yet. Build it (see below), then put `quickfiles.exe` anywhere you like and pin it to the Start Menu or taskbar. It is a single self-contained executable.

You can also open a folder directly:

```powershell
quickfiles.exe "C:\some\folder"
```

## Build

Requires [Rust](https://rustup.rs) 1.85 or newer (2024 edition) with the MSVC toolchain. Windows only.

```powershell
cargo build --release
```

The executable is written to `target\release\quickfiles.exe`.

Run the unit tests with:

```powershell
cargo test
```

## Keyboard shortcuts

| Keys | Action |
| --- | --- |
| `Ctrl+T` / `Ctrl+W` | New tab / close tab |
| `Ctrl+Tab`, `Ctrl+1`…`Ctrl+9` | Switch tabs |
| `Enter` | Open the selection |
| `Backspace`, `Alt+Up` | Go to the parent folder |
| `Alt+Left` / `Alt+Right` | Back / forward |
| `Alt+Home` | Home dashboard |
| `F5` | Refresh |
| `Ctrl+L` | Focus the address bar |
| `Ctrl+F` | Focus the filter box (Enter searches subfolders, `Esc` ends the search) |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` | Copy / cut / paste |
| `Ctrl+A` | Select all |
| `F2` | Rename |
| `Delete` | Move to the Recycle Bin |
| Arrow keys, `PageUp` / `PageDown`, `Home` / `End` | Move the cursor (hold `Shift` to extend the selection) |

## How it is built

- **UI:** [egui](https://github.com/emilk/egui) / eframe with the OpenGL (`glow`) renderer, chosen over wgpu for lower memory use and a smaller executable.
- **Threading:** workers send results to the UI over a channel and request a repaint. Each listing carries a generation number, so a result for a folder you have already left is dropped.
- **Windows integration:** the clipboard, copy engine, Properties dialog and network enumeration call Win32 directly; the shell menu, drag and drop, icons and thumbnails go through COM using the [`windows`](https://crates.io/crates/windows) crate.

| File | Purpose |
| --- | --- |
| `src/main.rs` | App state, tabs, views and input handling |
| `src/fsops.rs` | Folder listing, search, drive and home scans, folder watcher, Recycle Bin |
| `src/transfer.rs` | Copy and move engine with progress, cancel and conflict handling |
| `src/shell.rs` | Shell context menu, drag-out, icons and thumbnails (COM) |
| `src/icons.rs` | Icon and thumbnail cache with background loaders |
| `src/win.rs` | Raw Win32 helpers: clipboard, long paths, Properties, network |

## Status and known limits

QuickFiles is at an early stage (version 0.1.0).

- Windows only.
- Keyboard handling, the clipboard, name-clash handling, subfolder search and auto-refresh are covered by automated tests against the running app. Drag and drop, the Windows shell menu and the copy progress panel have had little testing so far.
- There is no separate "This PC" page; drives are shown on Home and in the sidebar.
- Video thumbnails appear only for formats Windows itself can preview.
- Open tabs are not restored between launches.
- The folder watcher polls, so an external change can take a second or two to appear.

## License

No license has been chosen yet, so all rights are reserved for now.
