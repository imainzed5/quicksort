// What the user can do, as values, and what each one does.
//
// Drawing code and the keyboard never change anything themselves: they push
// an `Action`, and after the frame is drawn the actions are carried out here,
// one by one. Anything that touches the disk is handed to a worker.

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use eframe::egui;

use crate::{
    App, BatchRename, Closing, ConfirmDelete, Page, Place, Rename, SortKey,
    fsops::{self, Msg},
    shell,
    transfer::{OnConflict, PasteRequest, Work},
    util, win,
};

pub(crate) enum Action {
    Click(usize, egui::Modifiers),
    SelectOnly(usize),
    Open(usize),
    OpenSelected,
    Go(PathBuf),
    GoHome,
    Up,
    Back,
    Forward,
    Refresh,
    Copy,
    Cut,
    Paste,
    /// Send the selection to the Recycle Bin.
    Delete,
    /// Ask before deleting the selection for good.
    DeleteForever,
    /// The answer to that question.
    ConfirmDelete(bool),
    /// Rename the selection: in place for one item, in a window for several.
    StartRename,
    CommitRename,
    CancelRename,
    ApplyBatchRename,
    CancelBatchRename,
    NewFolder,
    NewFile,
    CopyPath,
    Reveal,
    /// Open a terminal in the selected folder, or the one being shown.
    Terminal,
    SortBy(SortKey),
    /// Sort by this key, in this direction (true = ascending).
    SetSort(SortKey, bool),
    SelectAll,
    MoveCursor(i64, bool),
    /// Jump to the next name starting with these letters.
    TypeAhead(String),
    /// Open up the folder at this entry in the list, or close it again.
    ToggleFolder(usize),
    /// Right arrow (true) or Left arrow (false) in the list: open up or
    /// close the folder at the cursor, or step into or out of one.
    Disclose(bool),
    /// Search the current folder and its subfolders for the filter text.
    Search,
    EndSearch,
    /// Windows Properties; `true` = for the folder being shown, not the selection.
    Properties(bool),
    /// The full Windows right-click menu; `true` as above.
    ShellMenu(bool),
    OpenWith,
    ClearSelection,
    /// Open or close Quick Look on the selected item.
    QuickLook,
    /// Start dragging the selection out of the window.
    DragOut,
    OpenTrash,
    TrashRestore,
    /// Ask before deleting from the Recycle Bin for good; `true` = empty it.
    TrashAsk(bool),
    /// Delete from the Recycle Bin for good (asked already); `true` = everything in it.
    TrashPurge(bool),
    /// Click on row `n` of the Recycle Bin page, in its current order.
    TrashClick(usize, egui::Modifiers),
    TrashSelectAll,
    /// Sort the Recycle Bin by column `n` (again to reverse).
    TrashSort(usize),
    OpenNetwork,
    /// Show the folders one computer on the network shares.
    OpenServer(String),
    /// Files dragged in from another program.
    DropIn(Vec<PathBuf>),
    /// The answer to a name-clash question (`None` = cancel the paste).
    ResolveConflict(Option<OnConflict>),
    /// Pack the selection into a .zip file.
    Compress,
    /// Unpack the selected .zip files.
    Extract,
    /// Copy (or with `true`, move) the selection to the other pane's folder.
    ToOtherPane(bool),
    Pin(PathBuf),
    Unpin(PathBuf),
    Undo,
    /// Try the items of the last job that failed once more.
    RetryFailed,
    CloseReport,
    SetTheme(u8),
    /// Use the standard Windows title bar (true) or the app's own.
    NativeFrame(bool),
    /// Change the zoom by this much; `None` = back to 100%.
    Zoom(Option<f32>),

    // ---- tabs and panes (see `is_global`) ----
    /// Open a new tab and switch to it (`None` = Home).
    NewTab(Option<PathBuf>),
    /// Open the selected folders as tabs without leaving this one.
    OpenInNewTabs,
    /// Open one folder as a tab without leaving this one.
    BackgroundTab(PathBuf),
    CloseTab(usize),
    CloseOtherTabs(usize),
    DuplicateTab(usize),
    /// Move a tab from one position in the strip to another.
    MoveTab(usize, usize),
    ReopenTab,
    SwitchTab(usize),
    CycleTab(isize),
    /// Split the window into two panes, or go back to one.
    ToggleDual,
    /// Work in the other pane.
    SwitchPane,
    /// Keep the window open after all: the transfers go on.
    KeepOpen,
    /// Cancel the transfers and close once they have stopped.
    StopAndClose,
    /// Close now, without waiting for them.
    CloseNow,
    /// Ask before folders anywhere in Windows open here.
    AskFileManager,
    /// Have them open here, or give them back to Explorer.
    SetFileManager(bool),
    /// The answer to that question was no.
    LeaveFileManager,
    /// Look for a new version now, from the menu.
    CheckForUpdates,
    /// Restart into the downloaded version (or open its download page).
    InstallUpdate,
}

impl Action {
    /// Tab and pane actions rearrange what `App::in_pane` swaps around, so
    /// they are never carried out from inside it.
    pub(crate) fn is_global(&self) -> bool {
        matches!(
            self,
            Self::NewTab(_)
                | Self::BackgroundTab(_)
                | Self::CloseTab(_)
                | Self::CloseOtherTabs(_)
                | Self::DuplicateTab(_)
                | Self::MoveTab(..)
                | Self::ReopenTab
                | Self::SwitchTab(_)
                | Self::CycleTab(_)
                | Self::ToggleDual
                | Self::SwitchPane
                | Self::CheckForUpdates
                | Self::InstallUpdate
        )
    }
}

impl App {
    fn select_range(&mut self, from: usize, to: usize) {
        let (lo, hi) = (from.min(to), from.max(to));
        if let Some(rows) = self.tab.view.get(lo..=hi) {
            self.tab.selected = rows.iter().copied().collect();
        }
    }

    fn select_row(&mut self, pos: usize) {
        if let Some(&idx) = self.tab.view.get(pos) {
            self.tab.selected = HashSet::from([idx]);
            self.tab.cursor = Some(pos);
            self.tab.anchor = Some(pos);
        }
    }

    /// Something a worker thread can call to put a line in the status bar.
    fn status_from_worker(&self, ctx: &egui::Context, text: &'static str) -> impl FnOnce() + Send + 'static {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        move || {
            let _ = tx.send(Msg::Status(text.to_owned()));
            ctx.request_repaint();
        }
    }

    pub(crate) fn apply(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            // ---- selection ------------------------------------------------
            Action::Click(pos, mods) => {
                let Some(&idx) = self.tab.view.get(pos) else { return };
                if mods.shift {
                    let from = self.tab.anchor.unwrap_or(pos);
                    self.select_range(from, pos);
                } else if mods.command {
                    if !self.tab.selected.remove(&idx) {
                        self.tab.selected.insert(idx);
                    }
                    self.tab.anchor = Some(pos);
                } else {
                    self.tab.selected = HashSet::from([idx]);
                    self.tab.anchor = Some(pos);
                }
                self.tab.cursor = Some(pos);
            }
            Action::SelectOnly(pos) => self.select_row(pos),
            Action::MoveCursor(delta, shift) => {
                if self.tab.view.is_empty() {
                    return;
                }
                let last = self.tab.view.len() as i64 - 1;
                let pos = match self.tab.cursor {
                    Some(c) => (c as i64).saturating_add(delta).clamp(0, last) as usize,
                    // Nothing selected yet: Down picks the first row, End the
                    // last, Page Down a page in; anything upward the first.
                    None => (delta - 1).clamp(0, last) as usize,
                };
                if shift {
                    let from = self.tab.anchor.unwrap_or(pos);
                    self.select_range(from, pos);
                } else {
                    self.tab.selected = HashSet::from([self.tab.view[pos]]);
                    self.tab.anchor = Some(pos);
                }
                self.tab.cursor = Some(pos);
                self.tab.pending_scroll = Some(pos);
            }
            Action::TypeAhead(typed) => {
                let count = self.tab.view.len();
                if count == 0 || typed.is_empty() {
                    return;
                }
                // The same letter over and over steps through the names that
                // start with it; anything else is a prefix to find.
                let first = typed.chars().next().unwrap_or_default();
                let letters = typed.chars().count();
                let repeated = letters > 1 && typed.chars().all(|c| c == first);
                let (prefix, start) = if repeated || letters == 1 {
                    (first.to_string(), self.tab.cursor.map_or(0, |c| c + 1))
                } else {
                    (typed, self.tab.cursor.unwrap_or(0))
                };
                let found = (0..count)
                    .map(|step| (start + step) % count)
                    .find(|&pos| self.tab.entries[self.tab.view[pos]].name_lower.starts_with(&prefix));
                if let Some(pos) = found {
                    self.select_row(pos);
                    self.tab.pending_scroll = Some(pos);
                }
            }
            Action::ToggleFolder(idx) => self.toggle_folder(idx, ctx),
            Action::Disclose(open) => {
                let Some(pos) = self.tab.cursor else { return };
                let Some(&idx) = self.tab.view.get(pos) else { return };
                let e = &self.tab.entries[idx];
                let is_open = e.is_dir && self.tab.expanded.contains(&e.path);
                let depth = e.depth;
                match (open, is_open) {
                    (true, false) if e.is_dir => self.toggle_folder(idx, ctx),
                    // Already open: step onto the first thing inside, if any.
                    (true, true) => {
                        if self.tab.view.get(pos + 1).is_some_and(|&next| self.tab.entries[next].depth > depth) {
                            self.apply(Action::MoveCursor(1, false), ctx);
                        }
                    }
                    (false, true) => self.toggle_folder(idx, ctx),
                    // Inside an opened folder: step back up onto it.
                    (false, false) if depth > 0 => {
                        let parent = (0..pos).rev().find(|&p| self.tab.entries[self.tab.view[p]].depth < depth);
                        if let Some(parent) = parent {
                            self.select_row(parent);
                            self.tab.pending_scroll = Some(parent);
                        }
                    }
                    _ => {}
                }
            }
            Action::SelectAll => self.tab.selected = self.tab.view.iter().copied().collect(),
            Action::QuickLook => self.quick_look = !self.quick_look && self.quick_look_item().is_some(),
            Action::ClearSelection => {
                self.tab.selected.clear();
                self.tab.cursor = None;
                self.tab.anchor = None;
            }

            // ---- tabs and panes -------------------------------------------
            Action::NewTab(location) => {
                if let Some(path) = &location {
                    self.remember_dir(path.clone());
                }
                self.new_tab(location.map_or(Place::Home, Place::Folder), ctx);
            }
            Action::BackgroundTab(path) => self.background_tab(path),
            Action::OpenInNewTabs => {
                let folders: Vec<PathBuf> = self
                    .tab
                    .view
                    .iter()
                    .filter(|i| self.tab.selected.contains(i))
                    .map(|&i| &self.tab.entries[i])
                    .filter(|e| e.is_dir)
                    .map(|e| e.path.clone())
                    .collect();
                if folders.len() > 10 {
                    self.status = format!("Opened the first 10 of {} folders as tabs", folders.len());
                }
                // New tabs always go to the tab strip, which the left pane
                // owns: whichever pane asked, `tabs` is the same list.
                for path in folders.into_iter().take(10) {
                    self.background_tab(path);
                }
            }
            Action::CloseTab(i) => self.close_tab(i, ctx),
            Action::CloseOtherTabs(keep) => {
                self.switch_tab(keep, ctx);
                for i in (0..self.tabs.len()).rev() {
                    if i != self.active {
                        self.close_tab(i, ctx);
                    }
                }
            }
            Action::DuplicateTab(i) => {
                let source = if i == self.active { &self.tab } else { self.tabs.get(i).unwrap_or(&self.tab) };
                let (location, sort, grid) = (source.location(), source.sort, source.grid);
                let mut tab = self.fresh_tab(location);
                (tab.sort, tab.grid) = (sort, grid);
                self.tabs.push(tab);
                self.move_tab(self.tabs.len() - 1, i + 1);
            }
            Action::MoveTab(from, to) => self.move_tab(from, to),
            Action::ReopenTab => self.reopen_tab(ctx),
            Action::SwitchTab(i) => self.switch_tab(i, ctx),
            Action::CycleTab(step) => {
                let count = self.tabs.len() as isize;
                let next = (self.active as isize + step).rem_euclid(count) as usize;
                self.switch_tab(next, ctx);
            }
            Action::ToggleDual => self.toggle_dual(ctx),
            Action::KeepOpen => self.closing = Closing::No,
            Action::StopAndClose => {
                for job in &self.jobs {
                    job.progress.cancel.store(true, Ordering::Relaxed);
                }
                self.closing = Closing::Stopping;
            }
            Action::CloseNow => {
                self.closing = Closing::Now;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Action::AskFileManager => self.asking_file_manager = true,
            Action::LeaveFileManager => self.asking_file_manager = false,
            Action::SetFileManager(on) => {
                self.asking_file_manager = false;
                crate::filemanager::spawn_set(on, self.tx.clone(), ctx.clone());
            }
            Action::CheckForUpdates => self.check_for_updates(true, ctx),
            Action::InstallUpdate => self.install_update(ctx),
            Action::SwitchPane => {
                if self.pane2.is_some() {
                    self.focus_right = !self.focus_right;
                    self.addr_editing = false;
                }
            }

            // ---- going places ---------------------------------------------
            Action::Open(idx) => {
                let Some(e) = self.tab.entries.get(idx) else { return };
                let path = e.path.clone();
                if e.is_dir {
                    self.navigate(path, ctx);
                } else {
                    fsops::spawn_open(path, self.tab.id, self.tx.clone(), ctx.clone());
                }
            }
            Action::OpenSelected => {
                let idxs: Vec<usize> = self.tab.view.iter().copied().filter(|i| self.tab.selected.contains(i)).collect();
                // One item: go into the folder or open the file. Several:
                // open the files (capped so a slip of the finger can't launch
                // hundreds of programs).
                if let [idx] = idxs[..] {
                    self.apply(Action::Open(idx), ctx);
                } else {
                    let files: Vec<usize> = idxs.into_iter().filter(|&i| !self.tab.entries[i].is_dir).collect();
                    if files.len() > 15 {
                        self.status = format!("Opened the first 15 of {} files", files.len());
                    }
                    for idx in files.into_iter().take(15) {
                        self.apply(Action::Open(idx), ctx);
                    }
                }
            }
            Action::Go(path) => {
                // The pages' names, typed in the address bar, go to them.
                let typed = path.as_os_str();
                let page = [("home", Page::Home), ("recycle bin", Page::Bin), ("network", Page::Network)]
                    .into_iter()
                    .find(|(name, _)| typed.eq_ignore_ascii_case(name));
                if let Some((_, page)) = page {
                    self.go_to_page(page, ctx);
                } else {
                    // Checking the path can stall on a dead network location,
                    // so a worker does it and reports back as Msg::Resolved.
                    self.status = format!("Opening {}…", path.display());
                    fsops::spawn_resolve(path, self.tab.id, self.tx.clone(), ctx.clone());
                }
            }
            Action::GoHome => self.go_to_page(Page::Home, ctx),
            Action::Up => {
                if !self.tab.in_folder() {
                    return;
                }
                if let Some(parent) = self.tab.cwd.parent() {
                    // Arrive with the folder we came out of selected.
                    let came_from = self.tab.cwd.clone();
                    self.navigate(parent.to_path_buf(), ctx);
                    self.tab.reselect = vec![came_from];
                }
            }
            Action::Back => self.step_history(-1, ctx),
            Action::Forward => self.step_history(1, ctx),
            Action::Refresh => {
                if self.tab.page == Page::Network {
                    self.network = None; // Look for computers again.
                }
                self.enter_page(self.tab.page, ctx);
            }
            Action::Search => {
                let query = self.tab.filter.trim().to_owned();
                if self.tab.in_folder() && !query.is_empty() {
                    self.tab.search = Some(query);
                    self.tab.reset_scroll = true;
                    self.load(ctx);
                }
            }
            Action::EndSearch => {
                if self.tab.search.take().is_some() {
                    self.tab.filter.clear();
                    self.load(ctx);
                }
            }
            Action::SortBy(key) => {
                // The lists re-sort themselves when they see the setting change.
                self.tab.sort = if self.tab.sort.0 == key { (key, !self.tab.sort.1) } else { (key, true) };
            }
            Action::SetSort(key, asc) => self.tab.sort = (key, asc),

            // ---- Windows itself -------------------------------------------
            Action::Properties(for_folder) => {
                let picked = if for_folder { None } else { self.selected_paths().into_iter().next() };
                let target = picked.unwrap_or_else(|| self.tab.cwd.clone());
                shell::spawn_verb(target, "properties", self.status_from_worker(ctx, "Could not open Properties"));
            }
            Action::OpenWith => {
                if let Some(target) = self.selected_paths().into_iter().next() {
                    shell::spawn_verb(target, "openas", self.status_from_worker(ctx, "Could not open the chooser"));
                }
            }
            Action::ShellMenu(for_folder) => {
                let mut paths = if for_folder { Vec::new() } else { self.selected_paths() };
                if paths.is_empty() {
                    paths.push(self.tab.cwd.clone());
                }
                // On its own thread: other programs' menu add-ons load here,
                // and a slow one must not be able to freeze the window.
                let (tx, ctx) = (self.tx.clone(), ctx.clone());
                std::thread::spawn(move || {
                    if shell::run_shell_menu(&paths) {
                        let _ = tx.send(Msg::Refresh);
                        ctx.request_repaint();
                    }
                });
            }
            Action::Reveal => {
                let target = self.selected_paths().into_iter().next();
                fsops::spawn_reveal(target, self.tab.cwd.clone(), self.tx.clone(), ctx.clone());
            }
            Action::Terminal => {
                if !self.tab.in_folder() {
                    return;
                }
                let folder = self.single_selection().filter(|e| e.is_dir).map(|e| e.path.clone());
                fsops::spawn_terminal(folder.unwrap_or_else(|| self.tab.cwd.clone()), self.tx.clone(), ctx.clone());
            }
            Action::CopyPath => {
                let paths = self.selected_paths();
                let text = if paths.is_empty() {
                    self.tab.cwd.display().to_string()
                } else {
                    paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\r\n")
                };
                ctx.copy_text(text);
                self.status = "Path copied".to_owned();
            }
            Action::DragOut => {
                let paths = self.selected_paths();
                if paths.is_empty() || self.hwnd == 0 {
                    return;
                }
                // Hands the mouse to Windows until the button is released.
                // (A drag has to start on the window's own thread.)
                shell::drag_out(self.hwnd, &paths);
                self.own_drag = Some((paths, Instant::now(), self.tab.id));
                self.release_pointer = Some(ctx.pointer_latest_pos().unwrap_or_default());
                ctx.request_repaint();
            }
            Action::DropIn(paths) => {
                // A folder under the mouse (a row, a tile, a sidebar place)
                // takes the drop, unless it is one of the things being dragged.
                let target = self.cursor_pos(ctx).and_then(|cursor| {
                    self.drop_zones
                        .iter()
                        .find(|(rect, path)| rect.contains(cursor) && !paths.contains(path))
                        .map(|(_, path)| path.clone())
                });
                // Ours if it is what we just dragged out; and then, which
                // pane it was dragged from.
                let from_tab = self
                    .own_drag
                    .take()
                    .filter(|(dragged, ended, _)| *dragged == paths && ended.elapsed() < Duration::from_secs(2))
                    .map(|(_, _, tab)| tab);
                let ours = from_tab.is_some();
                let (dest_dir, cut) = match (ours, target) {
                    // Our own files dropped on a folder: move (hold Ctrl to copy).
                    (true, Some(folder)) => (folder, !win::ctrl_down()),
                    // Our own files dropped on the other pane: the same, into
                    // the folder it shows.
                    (true, None) if self.tab.in_folder() && from_tab != Some(self.tab.id) => {
                        (self.tab.cwd.clone(), !win::ctrl_down())
                    }
                    // Our own files dropped back where they came from: nothing to do.
                    (true, None) => return,
                    (false, Some(folder)) => (folder, false),
                    (false, None) if self.tab.in_folder() => (self.tab.cwd.clone(), false),
                    (false, None) => return,
                };
                self.start_paste(PasteRequest::new(paths, dest_dir, cut), ctx);
            }

            // ---- Recycle Bin and network windows --------------------------
            Action::OpenTrash => self.go_to_page(Page::Bin, ctx),
            Action::TrashAsk(everything) => {
                if let Some(bin) = &mut self.trash
                    && (if everything { !bin.items.is_empty() } else { !bin.selected.is_empty() })
                {
                    bin.confirm = Some(everything);
                }
            }
            Action::TrashRestore | Action::TrashPurge(_) => {
                let Some(bin) = &mut self.trash else { return };
                bin.confirm = None;
                let everything = matches!(action, Action::TrashPurge(true));
                let purge = matches!(action, Action::TrashPurge(_));
                let items: Vec<trash::TrashItem> = bin
                    .items
                    .iter()
                    .filter(|b| everything || bin.selected.contains(&b.item.id))
                    .map(|b| b.item.clone())
                    .collect();
                if items.is_empty() {
                    return;
                }
                bin.selected.clear();
                bin.anchor = None;
                bin.loading = true;
                self.busy_ops += 1;
                fsops::spawn_trash_action(items, purge, self.tx.clone(), ctx.clone());
            }
            Action::TrashClick(row, mods) => {
                if let Some(bin) = &mut self.trash {
                    crate::pages::click_bin_row(bin, row, mods);
                }
            }
            Action::TrashSelectAll => {
                if let Some(bin) = &mut self.trash {
                    bin.selected = bin.items.iter().map(|b| b.item.id.clone()).collect();
                }
            }
            Action::TrashSort(column) => {
                if let Some(bin) = &mut self.trash {
                    bin.sort = if bin.sort.0 == column { (column, !bin.sort.1) } else { (column, column != 2) };
                    bin.anchor = None;
                    crate::pages::sort_bin(bin);
                }
            }
            Action::OpenNetwork => self.go_to_page(Page::Network, ctx),
            Action::OpenServer(server) => {
                if let Some(net) = &mut self.network {
                    if net.open_server.as_deref() == Some(server.as_str()) {
                        net.open_server = None; // A second click closes it again.
                        return;
                    }
                    net.open_server = Some(server.clone());
                    net.shares = None;
                    fsops::spawn_network_scan(Some(server), self.tx.clone(), ctx.clone());
                }
            }

            // ---- copy, move, delete ---------------------------------------
            Action::Copy | Action::Cut => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    return;
                }
                // The real Windows file clipboard, shared with Explorer and
                // every other program.
                fsops::spawn_clipboard_set(paths, matches!(action, Action::Cut), self.tx.clone(), ctx.clone());
            }
            Action::Paste => {
                if self.tab.in_folder() {
                    fsops::spawn_clipboard_get(self.tab.id, self.tx.clone(), ctx.clone());
                }
            }
            Action::ToOtherPane(cut) => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    return;
                }
                match self.other_pane_dir() {
                    Some(dest_dir) => self.start_paste(PasteRequest::new(paths, dest_dir, cut), ctx),
                    None => self.status = "The other pane is not showing a folder".to_owned(),
                }
            }
            Action::ResolveConflict(choice) => {
                // The question on screen is the oldest; the next one follows.
                let Some(conflict) = self.conflicts.pop_front() else { return };
                let Some(choice) = choice else {
                    // Cancelled: a cut is still on the clipboard, to paste again.
                    if conflict.request.from_clipboard {
                        self.clipboard_move = None;
                    }
                    return;
                };
                let mut request = conflict.request;
                request.on_conflict = choice;
                request.per_item = conflict
                    .clashes
                    .into_iter()
                    .zip(conflict.choices)
                    .filter_map(|(name, own)| own.map(|own| (name, own)))
                    .collect();
                self.start_paste(request, ctx);
            }
            Action::RetryFailed => {
                if let Some(request) = self.report.take().and_then(|report| report.retry) {
                    self.start_paste(request, ctx);
                }
            }
            Action::CloseReport => self.report = None,
            Action::Delete => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    return;
                }
                self.busy_ops += 1;
                self.status = format!("Moving {} item(s) to the Recycle Bin…", paths.len());
                fsops::spawn_trash(paths, false, self.tx.clone(), ctx.clone());
            }
            Action::DeleteForever => {
                let paths = self.selected_paths();
                if !paths.is_empty() {
                    self.confirm_delete = Some(ConfirmDelete { paths, no_bin: None });
                }
            }
            Action::ConfirmDelete(yes) => {
                if let Some(ConfirmDelete { paths, no_bin }) = self.confirm_delete.take()
                    && yes
                {
                    self.busy_ops += 1;
                    self.status = format!("Deleting {} item(s)…", paths.len());
                    match no_bin {
                        // Asked because some had no Recycle Bin: the rest still go there.
                        Some(_) => fsops::spawn_trash(paths, true, self.tx.clone(), ctx.clone()),
                        None => fsops::spawn_delete_forever(paths, self.tx.clone(), ctx.clone()),
                    }
                }
            }
            Action::Undo => match self.undo.pop() {
                Some(op) => {
                    self.busy_ops += 1;
                    self.status = format!("Undo: {}…", op.label());
                    fsops::spawn_undo(op, self.tx.clone(), ctx.clone());
                }
                None => self.status = "Nothing to undo".to_owned(),
            },
            Action::Compress => {
                let paths = self.selected_paths();
                let Some(first) = paths.first() else { return };
                // Next to the first item (in search results that is not `cwd`).
                let dest_dir = first.parent().unwrap_or(&self.tab.cwd).to_path_buf();
                let label = format!("Compressing {} item(s)", paths.len());
                self.start_job(label, paths.len(), Work::Zip(paths, dest_dir), ctx);
            }
            Action::Extract => {
                let archives: Vec<PathBuf> = self
                    .tab
                    .view
                    .iter()
                    .filter(|i| self.tab.selected.contains(i))
                    .map(|&i| &self.tab.entries[i])
                    .filter(|e| !e.is_dir && e.ext == "zip")
                    .map(|e| e.path.clone())
                    .collect();
                let Some(first) = archives.first() else { return };
                let dest_dir = first.parent().unwrap_or(&self.tab.cwd).to_path_buf();
                let label = format!("Extracting {} archive(s)", archives.len());
                self.start_job(label, archives.len(), Work::Unzip(archives, dest_dir), ctx);
            }

            // ---- names ----------------------------------------------------
            Action::StartRename => {
                if let Some(e) = self.single_selection() {
                    let text = e.name.clone();
                    let idx = *self.tab.selected.iter().next().unwrap_or(&0);
                    self.tab.rename = Some(Rename { idx, text, focus: true });
                } else if self.tab.selected.len() > 1 {
                    let items = self
                        .tab
                        .view
                        .iter()
                        .filter(|i| self.tab.selected.contains(i))
                        .map(|&i| &self.tab.entries[i])
                        .map(|e| (e.path.clone(), e.name.clone(), e.is_dir))
                        .collect();
                    self.batch = Some(BatchRename::new(items));
                }
            }
            Action::CommitRename => {
                let Some(r) = self.tab.rename.take() else { return };
                let Some(e) = self.tab.entries.get(r.idx) else { return };
                let new_name = r.text.trim();
                if new_name.is_empty() || new_name == e.name {
                    return;
                }
                if let Err(problem) = util::validate_name(new_name) {
                    self.status = problem;
                    return;
                }
                // Next to the original (in search results that is not `cwd`).
                let target = e.path.parent().unwrap_or(&self.tab.cwd).join(new_name);
                fsops::spawn_rename(e.path.clone(), target, self.tab.id, self.tx.clone(), ctx.clone());
            }
            Action::CancelRename => self.tab.rename = None,
            Action::ApplyBatchRename => {
                let Some(batch) = &self.batch else { return };
                match batch.plan() {
                    Ok(pairs) => {
                        self.batch = None;
                        self.busy_ops += 1;
                        self.status = format!("Renaming {} item(s)…", pairs.len());
                        fsops::spawn_batch_rename(pairs, self.tx.clone(), ctx.clone());
                    }
                    Err(problem) => self.status = problem,
                }
            }
            Action::CancelBatchRename => self.batch = None,
            Action::NewFolder | Action::NewFile => {
                if self.tab.in_folder() {
                    let folder = matches!(action, Action::NewFolder);
                    fsops::spawn_create(self.tab.cwd.clone(), folder, self.tab.id, self.tx.clone(), ctx.clone());
                }
            }

            // ---- settings -------------------------------------------------
            Action::Pin(path) => {
                if !self.pinned.contains(&path) {
                    self.pinned.push(path);
                }
            }
            Action::Unpin(path) => self.pinned.retain(|p| *p != path),
            Action::NativeFrame(native) => {
                self.native_frame = native;
                if native {
                    crate::frame::uninstall(self.hwnd);
                } else {
                    crate::frame::install(self.hwnd, ctx);
                }
            }
            Action::SetTheme(theme) => {
                self.theme = theme;
                ctx.set_theme(crate::theme_preference(theme));
            }
            Action::Zoom(change) => {
                let zoom = change.map_or(1.0, |by| (ctx.zoom_factor() + by).clamp(0.5, 3.0));
                ctx.set_zoom_factor(zoom);
            }
        }
    }
}
