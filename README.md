# <img src="assets/icon/quicksort.svg" width="44" height="44" alt="" align="top"> QuickSort

A fast, lightweight file manager for Windows, written in Rust.

QuickSort exists because Windows Explorer gets slow and stops responding. Its one hard rule: **the window never waits on the disk.** Every folder listing, search, copy, rename, thumbnail, clipboard and network lookup runs on a background thread, so the interface stays responsive even when a drive or a network share does not.

![QuickSort showing a folder in the list view, with a Markdown file selected and the preview pane open](docs/screenshots/list.png)

## Screenshots

| | |
| --- | --- |
| ![The Home page: usual places, drives, recent files and recent folders](docs/screenshots/home.png) | ![A folder of pictures in the thumbnail view](docs/screenshots/thumbnails.png) |
| **Home** — your usual places, each drive and how full it is, recently changed files and recent folders. | **Thumbnail view** — picture previews; each tab keeps its own list or thumbnail view. |
| ![The dark theme with two panes, and a folder opened in place in the left one](docs/screenshots/dark-two-panes.png) | ![Quick Look showing a picture large over the list](docs/screenshots/quick-look.png) |
| **Dark theme and two panes** — two folders side by side; folders open in place under the triangle. | **Quick Look** — press `Space` to see the selected item large. |

## Features

**The window**

- **A calm, Finder-like look** — a full-height sidebar, a toolbar with the folder name as its title, tabs, and a path bar and status line along the bottom. Segoe UI, Windows' own Fluent icons and your Windows accent colour, in light or dark.
- **The app's own title bar** — the toolbar doubles as the title bar. Resizing from every edge, Snap Layouts on the maximise button, dragging by empty space and the window menu all still work. "Windows title bar" in the More menu brings back the standard one.
- **One window** — starting QuickSort again, or opening a folder with it from another program, brings the open window to the front and shows the folder in a tab.
- **Instead of Explorer, if you like** — tick "Open folders and Win+E here" in the More menu, and `Win+E` and the folders and drives you open on the desktop or from other programs open in QuickSort. Untick it to go back; uninstalling does that too. Only for a copy installed with the setup program.
- **Updates itself** — once a day it looks on GitHub for a new version and downloads it in the background. A **Restart to update** button then appears in the toolbar; after the restart your tabs are back where they were. "Check for updates" in the More menu looks straight away, and the automatic check can be turned off there.

**Getting around**

- **Sidebar** — Favorites (Home and your usual folders), Pinned folders, and Locations: each drive with its name and free space, Network and the Recycle Bin.
- **Tabs** — each tab keeps its own folder, history, selection, sort order and list or thumbnail view, as in Finder. Drag to reorder, duplicate, reopen a closed tab. Open tabs come back the next time you start, each as you left it.
- **Two panes** — two folders side by side (`Ctrl+D`), each with a header naming its folder; the one in use is underlined in the accent. "Copy / Move to other pane" and drag and drop work between them.
- **Path bar** — along the bottom: click any part of the path to jump there; click the empty part (or `Ctrl+L`) to type a path, with folder suggestions as you type.
- **Home** — your usual places as folders with how many items each holds, a card per drive showing how full it is (in red, with a warning, once it is over 90%), recently changed files with their large icons, and recent folders.
- **Pinned folders** — pin any folder to the sidebar.
- **Search** — filter the current folder as you type, or press Enter to search its subfolders. Typing over the list jumps to the name you type.
- **Network** — a page of its own, in a tab like any folder: computers as tiles, click one for its shares. Or type `\\server\share` in the address bar.

**Looking at files**

- **List view** — zebra rows and a selection in the accent colour; columns Name, Date Modified, Size and Kind, which you can resize by dragging (the widths are remembered). Dates read "Today, 10:22"; kinds read "PNG image" or "PDF document". Names sort the way people read them (`file2` before `file10`).
- **Folders open in place** — click the triangle before a folder (or press `Right`) to show what is inside, indented under it, as deep as you like; `Left` closes it again. Opened folders stay open after a refresh, and are kept up to date like the folder itself.
- **Folder links and shortcuts** — a link to a folder (a junction or symbolic link) opens like any folder, and is marked "Folder link"; a shortcut to a folder opens here too, not in Explorer.
- **Thumbnail view** — picture previews where Windows can make them, folders drawn in the accent colour.
- **Quick Look** (`Space`) — the selected item large, in a panel over the list: text files as text, pictures, PDFs and videos as a large preview, folders with how much they hold. It follows the selection as you move it; `Space` or `Esc` puts it away.
- **Preview pane** (`Ctrl+P`) — the picture, name and kind, an Information list (modified, exact size, the folder it is in), buttons for Open, Copy path, Zip and more, and the start of a text file. For a folder, how much is inside.
- **Folder sizes** — optionally add up the contents of each folder in the Size column.
- **Theme and text size** — light, dark or follow Windows; zoom with `Ctrl +` / `Ctrl -`.
- **Auto-refresh** — the list updates when the folder, or a folder opened up in it, changes on disk.

**Working with files**

- **File operations** — copy, cut, paste, rename, new folder, new file, delete to the Recycle Bin, delete permanently. Network shares and USB sticks have no Recycle Bin, so deleting there asks first instead of quietly deleting for good.
- **Undo** (`Ctrl+Z`) — takes back the last move, rename, new item, copy or delete.
- **Batch rename** — select several items and press `F2`: find and replace, plus a pattern with a running number, with a preview of every new name.
- **Zip** — compress the selection to a `.zip`, or extract one, from the right-click menu.
- **Windows clipboard** — copy in QuickSort and paste in Explorer, or the other way round.
- **Drag and drop** — inside the app and to or from other windows.
- **Open terminal here**, **Copy path**, **Properties**, **Open with**.
- **Right-click menus** with their shortcuts alongside; **"More options…"** opens the full Windows shell menu (7-Zip, Send to, and so on) on its own thread, so slow shell add-ons cannot freeze the app.
- **Recycle Bin** — a page of its own, sortable like a folder: put items back, delete them forever, or empty the bin, with a question before anything is gone for good.

**Copying safely**

- **A name clash stops and asks** before anything is touched: Keep both / Replace / Skip, for all of them or name by name.
- **A file gets its name only once it is complete.** Until then it is written beside its place under a temporary name (`~qs-….tmp`), so nothing that stops a copy, not even a crash or a power cut, leaves a broken file that looks whole. A file being replaced stays as it was until that moment.
- **Nothing is put in place of itself.** One folder can be reached by several paths (a folder link, a mapped drive); QuickSort asks Windows whether two paths lead to the same thing before it moves or replaces anything.
- **Closing asks first** while something is still being copied: keep going, or stop and close.
- **Queue, pause and cancel** — jobs run one at a time; a progress ring in the toolbar opens their list, where each shows progress, speed and time remaining, and can be paused or cancelled. A cancelled copy removes what it had made so far.
- **Free space is checked first**, not discovered an hour in.
- **Every problem is listed** — one locked file does not stop the rest, and the items that failed can be retried on their own.

## Install

Download the newest version from the [Releases page](https://github.com/imainzed5/quicksort/releases/latest). Either:

- **`QuickSort-x.y.z-setup.exe`** — installs QuickSort for your user account only, so it doesn't need administrator rights. It adds a Start Menu entry (and a desktop shortcut if you want one), and it can be removed under Settings > Apps.
- **`QuickSort-x.y.z-portable.zip`** — nothing to install. Unzip it anywhere and run `quicksort.exe`, a single self-contained executable.

Both kinds update themselves (see Features). A portable copy replaces its own `quicksort.exe`, so keep it in a folder you can write to; in one you can't, the update button opens the download page instead.

The releases aren't code-signed yet, so the first time you run the setup program or `quicksort.exe`, Windows SmartScreen may say it "protected your PC". Choose **More info**, then **Run anyway**.

You can also open a folder directly, or give it a file to show that file selected in its folder (the file itself is not opened):

```powershell
quicksort.exe "C:\some\folder"
```

If QuickSort is already open, the folder opens there in a tab. This is also how another program can use it as its file manager. The setup program registers the name, so `quicksort` alone works from `Win+R`.

Settings (window size, view options, open tabs, pinned folders) are kept in `%APPDATA%\QuickSort`, and downloaded updates wait in `%LOCALAPPDATA%\QuickSort\updates` until they are installed.

## Build

Requires a recent stable [Rust](https://rustup.rs) (2024 edition) with the MSVC toolchain. Windows only.

```powershell
cargo build --release
```

The executable is written to `target\release\quicksort.exe`.

Run the unit tests with:

```powershell
cargo test
```

### Making a release

Releases are built by GitHub Actions ([`.github/workflows/release.yml`](.github/workflows/release.yml)). Set the new version in `Cargo.toml`, commit it, then push a tag with the same number:

```powershell
git tag v0.2.0
```

```powershell
git push origin v0.2.0
```

The workflow tests and builds QuickSort, makes the setup program with [Inno Setup](https://jrsoftware.org/isinfo.php) ([`installer/quicksort.iss`](installer/quicksort.iss)) and the portable zip, and publishes them as a release with `update.txt`, a small file that gives the version and each file's SHA-256. Copies already installed read that file to find the update. Every other push runs the same build without publishing anything: the setup program and the zip are kept with the run on the Actions tab, under Artifacts.

## Keyboard shortcuts

| Keys | Action |
| --- | --- |
| `Ctrl+T` / `Ctrl+W` | New tab / close tab |
| `Ctrl+Shift+T` | Reopen the last closed tab |
| `Ctrl+Tab`, `Ctrl+1`…`Ctrl+9` | Switch tabs |
| `Ctrl+D` / `F6` | Two panes on or off / switch pane |
| `Ctrl+P` | Preview pane on or off |
| `Enter` | Open the selection |
| `Space` | Quick Look on or off |
| `Alt+Enter` | Properties |
| `Backspace`, `Alt+Up` | Go to the parent folder |
| `Alt+Left` / `Alt+Right` | Back / forward |
| `Alt+Home` | Home |
| `F5` | Refresh |
| `Ctrl+L` | Type a path in the path bar |
| `Ctrl+F` | Focus the search field (Enter searches subfolders, `Esc` ends the search) |
| `Right` / `Left` | In the list: open up or close the folder at the cursor, or step into or out of one |
| Letters | Jump to the name that starts with what you type |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` | Copy / cut / paste |
| `Ctrl+Z` | Undo |
| `Ctrl+A` | Select all |
| `Ctrl+Shift+N` | New folder |
| `F2` | Rename (several selected: batch rename) |
| `Delete` / `Shift+Delete` | Move to the Recycle Bin / delete permanently |
| `Ctrl +` / `Ctrl -` / `Ctrl+0` | Text size |
| Arrow keys, `PageUp` / `PageDown`, `Home` / `End` | Move the cursor (hold `Shift` to extend the selection) |

## How it is built

- **UI:** [egui](https://github.com/emilk/egui) / eframe with the OpenGL (`glow`) renderer, chosen over wgpu for lower memory use and a smaller executable.
- **Threading:** workers send results to the UI over a channel and request a repaint. Each listing carries a generation number, so a result for a folder you have already left is dropped.
- **Drawing only what is needed:** only visible rows are built; column texts are written once when a folder is read; a folder still streaming in is re-sorted a few times a second rather than once per batch; icons and thumbnails live in a cache with a memory budget.
- **One window:** the first copy holds a named mutex and listens on a hidden message window; a later one sends it its path (`WM_COPYDATA`) and ends. A path that arrives this way is only ever shown, never opened or run.
- **Instead of Explorer:** a few entries for this user under `HKCU\Software\Classes` (`Directory`, `Drive` and the one for `Win+E`); nothing of Windows itself is changed. What another program had there is kept in `HKCU\Software\QuickSort` and put back.
- **Windows integration:** the clipboard, copy engine, change notifications and network enumeration call Win32 directly; the shell menu, drag and drop, icons and thumbnails go through COM using the [`windows`](https://crates.io/crates/windows) crate.
- **Updates:** the newest release's `update.txt` is fetched through WinHTTP and the download is checked against its SHA-256 with Windows' own CNG, so there are no networking or crypto libraries. An installed copy runs the new setup program silently. A portable copy renames its running executable aside (Windows allows that), puts the new one in its place, and deletes the old one at the next start.
- **Look:** fonts come from the Windows font folder (Segoe UI, Segoe Fluent Icons, with egui's own fonts as a fallback), mapped into memory rather than read in, and the accent colour from the registry. Questions are centred cards with the default button in the accent. The title bar is the app's own: a small hook in front of the window's message handler removes the Windows caption but keeps the frame, so resizing and Snap behave as usual.

| File | Purpose |
| --- | --- |
| `src/main.rs` | App state, tabs, the two panes, navigation, receiving worker results |
| `src/actions.rs` | Everything the user can do, as values, and what each one does |
| `src/filemanager.rs` | Opening folders and `Win+E` here instead of in Explorer, and giving them back |
| `src/handoff.rs` | One window: a second start hands its path to the copy that is open |
| `src/input.rs` | Keyboard and mouse-button shortcuts |
| `src/views.rs` | Sidebar, toolbar, tab strip, path bar, status line, preview pane |
| `src/list.rs` | The folder list (with folders opened in place) and the thumbnail grid |
| `src/home.rs` | The Home page |
| `src/pages.rs` | The Recycle Bin and Network pages |
| `src/quicklook.rs` | Quick Look |
| `src/theme.rs` | Fonts, icons, colours (light, dark, the Windows accent) and drawing helpers |
| `src/frame.rs` | The app's own title bar: resize edges, dragging, Snap Layouts |
| `src/dialogs.rs` | Transfers list, and the question cards: name clash, delete, batch rename, what went wrong, emptying the bin |
| `src/fsops.rs` | Folder listing, search, rename, create, delete, undo, drive and home scans |
| `src/transfer.rs` | Copy and move engine: queue, pause, cancel, safe replace, error list |
| `src/archive.rs` | Zip and unzip |
| `src/watch.rs` | Folder watcher: the folder and those opened up in it (change notifications, with polling as a fallback) |
| `src/shell.rs` | Shell context menu, Properties, drag-out, icons and thumbnails (COM) |
| `src/icons.rs` | Icon and thumbnail cache with background loaders |
| `src/settings.rs` | Saved settings and session |
| `src/update.rs` | Looking for, downloading and installing new versions |
| `src/util.rs` | Sizes, dates, kinds of file, natural sorting, name checks |
| `src/win.rs` | Raw Win32 helpers: clipboard, long paths, drives and their names, change notifications, network, accent colour, the window icon |
| `build.rs` | Puts the icon (`assets/quicksort.ico`) and version details into the executable |
| `assets/icon/` | The icon's drawings (SVG, with the small sizes drawn again pixel by pixel) and `make_ico.py`, which makes `assets/quicksort.ico` from them |
| `.cargo/config.toml` | Builds the C runtime into the executable, so it runs without the Visual C++ Redistributable |
| `installer/quicksort.iss` | The setup program (Inno Setup) |
| `.github/workflows/release.yml` | Builds, tests and publishes a release when a version tag is pushed |

## Status and known limits

QuickSort is at an early stage (version 0.1.3).

- Windows only.
- The copy engine, undo, rename, zip, folder watcher, settings and icon cache are covered by unit tests (`cargo test`). The newer parts of the interface — the app's own title bar, folders opened in place, two panes, tab dragging, batch rename, the per-name clash choices, the pause button, Quick Look and the Recycle Bin and Network pages — have had only light hands-on testing so far.
- Undo cannot bring back a file that was replaced or deleted permanently. Undoing a copy or a new item sends it to the Recycle Bin.
- A folder link is not copied: it is left out, and the status line says so. What is inside a folder link opened up in the list refreshes with `F5`, not by itself.
- After a crash or a power cut in the middle of a copy, a `~qs-….tmp` file can stay behind. It is safe to delete.
- With QuickSort in place of Explorer, some programs' "Show in folder" still opens Explorer, because they ask for it by name. The desktop, the taskbar and the Open and Save windows are always Explorer's.
- Zip only: other archive formats, and password-protected zips, are not supported.
- There is no separate "This PC" page; drives are shown on Home and in the sidebar.
- Video thumbnails appear only for formats Windows itself can preview.
- Showing hidden files applies to the whole window, not per tab.

## License

Released under the [MIT License](LICENSE).
