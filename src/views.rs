// What is on screen all the time: the sidebar, the toolbar (which is also
// the window's title bar), the tab strip, the path bar and the status line,
// plus the folder views, the Home page and the preview pane. Nothing here
// changes anything on disk; clicks become `Action`s.

use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use eframe::egui::{self, Rect, Sense, pos2, vec2};
use egui_extras::{Column, TableBuilder};

use crate::{
    App, Rename, SortKey,
    actions::Action,
    frame,
    fsops::{self, Entry},
    icons,
    theme::{self, Palette, glyph},
    util,
};

/// Height of the toolbar, which doubles as the window's title bar.
pub(crate) const TOOLBAR_H: f32 = 52.0;
pub(crate) const TABS_H: f32 = 28.0;
pub(crate) const PATH_BAR_H: f32 = 26.0;
pub(crate) const STATUS_H: f32 = 22.0;

/// A square icon button drawn by hand: a soft fill on hover, darker while
/// pressed. Its rect is noted in `holes` so it never drags the window.
fn tool_button(
    ui: &mut egui::Ui,
    holes: &mut Vec<Rect>,
    rect: Rect,
    id: impl std::hash::Hash + std::fmt::Debug,
    glyph: &str,
    size: f32,
    enabled: bool,
) -> egui::Response {
    holes.push(rect);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, ui.id().with(id), sense);
    let p = Palette::of(ui);
    if enabled && resp.is_pointer_button_down_on() {
        ui.painter().rect_filled(rect, 6.0, p.sidesel);
    } else if enabled && resp.hovered() {
        ui.painter().rect_filled(rect, 6.0, p.hover);
    }
    let color = if enabled { p.fg } else { p.muted.gamma_multiply(0.5) };
    theme::paint_icon(ui.painter(), rect.center(), glyph, size, color);
    resp
}

/// The name a folder goes by: its own name, or "C:\" for a drive.
fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// The sidebar symbol for one of the usual places, by its name.
fn place_glyph(index: usize, name: &str) -> &'static str {
    match name {
        _ if index == 0 => glyph::PERSON,
        "Desktop" => glyph::DESKTOP,
        "Documents" => glyph::DOCUMENT,
        "Downloads" => glyph::DOWNLOAD,
        "Pictures" => glyph::PICTURE,
        "Music" => glyph::AUDIO,
        "Videos" => glyph::VIDEO,
        _ => glyph::FOLDER,
    }
}

pub(crate) fn drive_glyph(kind: crate::win::DriveKind) -> &'static str {
    use crate::win::DriveKind;
    match kind {
        DriveKind::Removable => glyph::USB,
        DriveKind::Network => glyph::GLOBE,
        _ => glyph::DRIVE,
    }
}

impl App {
    // ---- toolbar (and title bar) -----------------------------------------

    pub(crate) fn toolbar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let p = Palette::of(ui);
        let bar = ui.max_rect();
        ui.allocate_rect(bar, Sense::hover());
        // All of it drags the window, except where `holes` says otherwise.
        self.caption.drag.push(bar);
        let mut holes = Vec::new();
        let y = bar.center().y;
        let mut x = bar.min.x + 10.0;

        let can_back = self.tab.hist_idx > 0;
        let can_fwd = self.tab.hist_idx + 1 < self.tab.history.len();
        let back = Rect::from_center_size(pos2(x + 14.0, y), vec2(28.0, 28.0));
        if tool_button(ui, &mut holes, back, "back", glyph::CHEVRON_LEFT, 13.0, can_back)
            .on_hover_text("Back (Alt+Left)")
            .clicked()
        {
            actions.push(Action::Back);
        }
        x += 30.0;
        let forward = Rect::from_center_size(pos2(x + 14.0, y), vec2(28.0, 28.0));
        if tool_button(ui, &mut holes, forward, "forward", glyph::CHEVRON_RIGHT, 13.0, can_fwd)
            .on_hover_text("Forward (Alt+Right)")
            .clicked()
        {
            actions.push(Action::Forward);
        }
        x += 40.0;

        // From the right edge inwards: window buttons, search, transfers,
        // the "more" menu, sorting and the list/thumbnail switch.
        let mut right = bar.max.x;
        if frame::active() {
            right -= self.window_buttons(ui, bar, &mut holes);
        }
        right -= 12.0;

        let search = Rect::from_min_max(pos2(right - 190.0, y - 14.0), pos2(right, y + 14.0));
        self.search_field(ui, search, &mut holes, actions);
        right = search.min.x - 10.0;

        self.jobs_anchor = None;
        if !self.jobs.is_empty() {
            let ring = Rect::from_center_size(pos2(right - 14.0, y), vec2(28.0, 28.0));
            self.transfers_ring(ui, ring, &mut holes);
            right = ring.min.x - 6.0;
        }

        let more = Rect::from_center_size(pos2(right - 14.0, y), vec2(28.0, 28.0));
        holes.push(more);
        let more_resp = ui.interact(more, ui.id().with("more"), Sense::click()).on_hover_text("More");
        let fill = if more_resp.hovered() { p.sidesel } else { p.seg };
        ui.painter().circle_filled(more.center(), 13.0, fill);
        theme::paint_icon(ui.painter(), more.center(), glyph::MORE, 12.0, p.fg);
        egui::Popup::menu(&more_resp).show(|ui| self.more_menu(ui, actions));
        right = more.min.x - 8.0;

        if !self.tab.at_home {
            let sort = Rect::from_min_max(pos2(right - 46.0, y - 14.0), pos2(right, y + 14.0));
            holes.push(sort);
            let sort_resp = ui.interact(sort, ui.id().with("sort"), Sense::click()).on_hover_text("Sort by");
            if sort_resp.hovered() || sort_resp.is_pointer_button_down_on() {
                ui.painter().rect_filled(sort, 6.0, p.hover);
            }
            theme::paint_icon(ui.painter(), pos2(sort.min.x + 16.0, y), glyph::SORT, 14.0, p.fg);
            theme::paint_icon(ui.painter(), pos2(sort.max.x - 12.0, y + 1.0), glyph::CHEVRON_DOWN, 8.0, p.muted);
            egui::Popup::menu(&sort_resp).show(|ui| self.sort_menu(ui, actions));
            right = sort.min.x - 8.0;

            let seg = Rect::from_min_max(pos2(right - 64.0, y - 13.0), pos2(right, y + 13.0));
            ui.painter().rect_filled(seg, 7.0, p.seg);
            for (i, (symbol, grid, tip)) in [(glyph::LIST, false, "List"), (glyph::GRID, true, "Thumbnails")].into_iter().enumerate() {
                let half = Rect::from_min_size(seg.min + vec2(2.0 + i as f32 * 30.0, 2.0), vec2(30.0, 22.0));
                holes.push(half);
                let resp = ui.interact(half, ui.id().with(("view_as", i)), Sense::click()).on_hover_text(tip);
                let on = self.grid_view == grid;
                if on {
                    let shadow = egui::Shadow { offset: [0, 1], blur: 3, spread: 0, color: egui::Color32::from_black_alpha(30) };
                    ui.painter().add(shadow.as_shape(half, 5));
                    ui.painter().rect_filled(half, 5.0, p.segon);
                } else if resp.hovered() {
                    ui.painter().rect_filled(half, 5.0, p.hover);
                }
                theme::paint_icon(ui.painter(), half.center(), symbol, 13.0, if on { p.fg } else { p.muted });
                if resp.clicked() {
                    self.grid_view = grid;
                }
            }
            right = seg.min.x - 12.0;
        }

        // The title takes what is left; it drags the window like a caption.
        let room = (right - x).max(0.0);
        let painter = ui.painter();
        if self.tab.at_home {
            let title = theme::text_left(painter, x, y, "Home", theme::semibold(15.0), p.fg, room);
            let date = chrono::Local::now().format("%A, %-d %B").to_string();
            let left = room - title.width() - 10.0;
            if left > 40.0 {
                theme::text_left(painter, title.max.x + 10.0, y + 1.0, &date, theme::body(12.0), p.muted, left);
            }
        } else if let Some(query) = &self.tab.search {
            let title = theme::text_left(painter, x, y, &format!("“{query}”"), theme::semibold(15.0), p.fg, room);
            let left = room - title.width() - 10.0;
            if left > 40.0 {
                let place = format!("in {} and below", folder_name(&self.tab.cwd));
                theme::text_left(painter, title.max.x + 10.0, y + 1.0, &place, theme::body(12.0), p.muted, left);
            }
        } else {
            theme::text_left(painter, x, y, &folder_name(&self.tab.cwd), theme::semibold(15.0), p.fg, room);
        }
        self.caption.holes.extend(holes);
    }

    /// Minimise, maximise and close, in the top right corner. Returns the
    /// width they take. Windows itself hit-tests the maximise button (see
    /// `frame`), which is what makes Snap Layouts appear over it.
    fn window_buttons(&mut self, ui: &mut egui::Ui, bar: Rect, holes: &mut Vec<Rect>) -> f32 {
        let p = Palette::of(ui);
        let size = vec2(46.0, 32.0);
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        let close = Rect::from_min_size(pos2(bar.max.x - size.x, bar.min.y), size);
        let max = close.translate(vec2(-size.x, 0.0));
        let min = max.translate(vec2(-size.x, 0.0));

        holes.push(min);
        let resp = ui.interact(min, ui.id().with("win_min"), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(min, 0.0, if resp.is_pointer_button_down_on() { p.sidesel } else { p.hover });
        }
        theme::paint_icon(ui.painter(), min.center(), glyph::MINIMIZE, 10.0, p.fg);
        if resp.clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }

        self.caption.max_button = Some(max);
        let resp = ui.interact(max, ui.id().with("win_max"), Sense::click());
        if frame::max_pressed() {
            ui.painter().rect_filled(max, 0.0, p.sidesel);
        } else if frame::max_hovered() || resp.hovered() {
            ui.painter().rect_filled(max, 0.0, p.hover);
        }
        let symbol = if maximized { glyph::RESTORE } else { glyph::MAXIMIZE };
        theme::paint_icon(ui.painter(), max.center(), symbol, 10.0, p.fg);
        if resp.clicked() {
            frame::toggle_maximized(self.hwnd);
        }

        holes.push(close);
        let resp = ui.interact(close, ui.id().with("win_close"), Sense::click());
        let hot = resp.hovered();
        if hot {
            let red = theme::hex(0xc42b1c);
            ui.painter().rect_filled(close, 0.0, if resp.is_pointer_button_down_on() { red.gamma_multiply(0.85) } else { red });
        }
        let color = if hot { egui::Color32::WHITE } else { p.fg };
        theme::paint_icon(ui.painter(), close.center(), glyph::CLOSE, 10.0, color);
        if resp.clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        size.x * 3.0
    }

    /// The search field: typing filters the folder at once; Enter searches
    /// its subfolders too.
    fn search_field(&mut self, ui: &mut egui::Ui, rect: Rect, holes: &mut Vec<Rect>, actions: &mut Vec<Action>) {
        holes.push(rect);
        let p = Palette::of(ui);
        let id = egui::Id::new("filter_box");
        let enabled = !self.tab.at_home;
        ui.painter().rect_filled(rect, 8.0, p.seg);
        if ui.memory(|m| m.has_focus(id)) {
            let ring = egui::Stroke::new(2.0, p.accent.gamma_multiply(0.7));
            ui.painter().rect_stroke(rect.expand(1.0), 9.0, ring, egui::StrokeKind::Outside);
        }
        let muted = if enabled { p.muted } else { p.muted.gamma_multiply(0.5) };
        theme::paint_icon(ui.painter(), pos2(rect.min.x + 15.0, rect.center().y), glyph::SEARCH, 12.0, muted);
        let clearable = !self.tab.filter.is_empty() || self.tab.search.is_some();
        let text_rect = Rect::from_min_max(
            pos2(rect.min.x + 28.0, rect.min.y),
            pos2(rect.max.x - if clearable { 26.0 } else { 8.0 }, rect.max.y),
        );

        let before = self.tab.filter.clone();
        let edit = ui
            .add_enabled_ui(enabled, |ui| {
                ui.put(
                    text_rect,
                    egui::TextEdit::singleline(&mut self.tab.filter)
                        .id(id)
                        .frame(egui::Frame::NONE)
                        .margin(egui::Margin::ZERO)
                        .vertical_align(egui::Align::Center)
                        .font(theme::body(13.0))
                        .hint_text("Search"),
                )
            })
            .inner
            .on_hover_text("Type to filter this folder (Ctrl+F).\nPress Enter to search its subfolders too.");
        let changed = before != self.tab.filter;
        if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            actions.push(Action::Search);
        } else if changed && self.tab.search.is_some() {
            // The results no longer match what is typed: back to the plain
            // folder, filtered by the new text.
            self.tab.search = None;
            actions.push(Action::Refresh);
        }
        if changed {
            self.tab.selected.clear();
            self.rebuild_view();
        }

        if clearable {
            let clear = Rect::from_center_size(pos2(rect.max.x - 14.0, rect.center().y), vec2(18.0, 18.0));
            let resp = ui.interact(clear, ui.id().with("search_clear"), Sense::click());
            ui.painter().circle_filled(clear.center(), 7.0, if resp.hovered() { p.muted } else { p.muted.gamma_multiply(0.6) });
            theme::paint_icon(ui.painter(), clear.center(), glyph::CANCEL, 7.0, p.seg);
            if resp.clicked() {
                if self.tab.search.is_some() {
                    actions.push(Action::EndSearch);
                } else {
                    self.tab.filter.clear();
                    self.rebuild_view();
                }
            }
        }
    }

    /// A ring that fills as the copies and moves in the queue progress;
    /// clicking it shows them (see `jobs_popover`).
    fn transfers_ring(&mut self, ui: &mut egui::Ui, rect: Rect, holes: &mut Vec<Rect>) {
        use std::sync::atomic::Ordering::Relaxed;
        holes.push(rect);
        let p = Palette::of(ui);
        let resp = ui.interact(rect, ui.id().with("transfers"), Sense::click()).on_hover_text(format!(
            "{} transfer(s) — click to see them",
            self.jobs.len()
        ));
        if resp.hovered() || self.jobs_open {
            ui.painter().rect_filled(rect, 6.0, p.hover);
        }
        let (done, total) = self
            .jobs
            .iter()
            .filter(|j| j.progress.started.load(Relaxed))
            .map(|j| (j.progress.done_bytes.load(Relaxed), j.progress.total_bytes.load(Relaxed)))
            .fold((0u64, 0u64), |(d, t), (jd, jt)| (d + jd, t + jt));
        let center = rect.center();
        let radius = 8.0;
        ui.painter().circle_stroke(center, radius, egui::Stroke::new(2.2, p.line));
        // A known total fills the ring; otherwise a quarter of it turns.
        let (start, sweep) = if total > 0 {
            (-std::f32::consts::FRAC_PI_2, std::f32::consts::TAU * (done as f32 / total as f32).clamp(0.0, 1.0))
        } else {
            let t = ui.input(|i| i.time) as f32;
            (t * 4.0, std::f32::consts::FRAC_PI_2)
        };
        let steps = ((sweep / std::f32::consts::TAU) * 48.0).ceil().max(2.0) as usize;
        let points: Vec<egui::Pos2> = (0..=steps)
            .map(|k| {
                let a = start + sweep * k as f32 / steps as f32;
                center + vec2(a.cos(), a.sin()) * radius
            })
            .collect();
        ui.painter().add(egui::Shape::line(points, egui::Stroke::new(2.2, p.accent)));
        if resp.clicked() {
            self.jobs_open = !self.jobs_open;
        }
        self.jobs_anchor = Some(rect);
    }

    fn sort_menu(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let (key, asc) = self.sort;
        for (label, option) in
            [("Name", SortKey::Name), ("Date Modified", SortKey::Modified), ("Size", SortKey::Size), ("Kind", SortKey::Type)]
        {
            if ui.add(egui::Button::selectable(key == option, label)).clicked() {
                actions.push(Action::SetSort(option, asc));
                ui.close();
            }
        }
        ui.separator();
        if ui.add(egui::Button::selectable(asc, "Ascending")).clicked() {
            actions.push(Action::SetSort(key, true));
            ui.close();
        }
        if ui.add(egui::Button::selectable(!asc, "Descending")).clicked() {
            actions.push(Action::SetSort(key, false));
            ui.close();
        }
    }

    fn more_menu(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let mut pick = |ui: &mut egui::Ui, enabled: bool, label: &str, action: Action| {
            if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                actions.push(action);
                ui.close();
            }
        };
        let folder = !self.tab.at_home;
        pick(ui, folder, "New folder  (Ctrl+Shift+N)", Action::NewFolder);
        pick(ui, folder, "New text file", Action::NewFile);
        pick(ui, true, "New tab  (Ctrl+T)", Action::NewTab(None));
        ui.separator();
        let undo = match self.undo.last() {
            Some(op) => format!("Undo: {}  (Ctrl+Z)", op.label()),
            None => "Nothing to undo".to_owned(),
        };
        pick(ui, !self.undo.is_empty(), &undo, Action::Undo);
        pick(ui, true, "Refresh  (F5)", Action::Refresh);
        ui.separator();
        ui.checkbox(&mut self.show_hidden, "Hidden files");
        if ui
            .checkbox(&mut self.folder_sizes, "Folder sizes")
            .on_hover_text("Add up what is inside each folder and show it in the Size column")
            .changed()
        {
            actions.push(Action::Refresh);
        }
        ui.checkbox(&mut self.preview, "Preview pane  (Ctrl+P)");
        let mut dual = self.pane2.is_some();
        if ui
            .checkbox(&mut dual, "Two panes  (Ctrl+D)")
            .on_hover_text("Two folders side by side. F6 switches between them.")
            .changed()
        {
            actions.push(Action::ToggleDual);
            ui.close();
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Theme");
            for (number, name) in ["System", "Light", "Dark"].into_iter().enumerate() {
                if ui.add(egui::Button::selectable(self.theme as usize == number, name)).clicked() {
                    actions.push(Action::SetTheme(number as u8));
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Text size");
            if ui.button("−").on_hover_text("Smaller (Ctrl+Minus)").clicked() {
                actions.push(Action::Zoom(Some(-0.1)));
            }
            ui.label(format!("{:.0}%", ui.ctx().zoom_factor() * 100.0));
            if ui.button("+").on_hover_text("Larger (Ctrl+Plus)").clicked() {
                actions.push(Action::Zoom(Some(0.1)));
            }
            if ui.button("Reset").on_hover_text("Ctrl+0").clicked() {
                actions.push(Action::Zoom(None));
            }
        });
        let mut native = self.native_frame;
        if ui
            .checkbox(&mut native, "Windows title bar")
            .on_hover_text("Use the standard Windows title bar instead of the toolbar")
            .changed()
        {
            actions.push(Action::NativeFrame(native));
            ui.close();
        }
    }

    // ---- tab strip -------------------------------------------------------

    pub(crate) fn tab_bar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let p = Palette::of(ui);
        let strip = ui.max_rect();
        ui.allocate_rect(strip, Sense::hover());
        ui.painter().rect_filled(strip, 0.0, p.tabin);
        let plus_w = 30.0;
        let count = self.tabs.len();
        let tab_w = (strip.width() - plus_w) / count as f32;
        let closable = count > 1;
        let mut rects = Vec::with_capacity(count);
        let mut dragged = None;

        for i in 0..count {
            let is_active = i == self.active;
            // The tab's own id, not its position, so that a tab being dragged
            // stays the same widget as it changes places.
            let id = if is_active { self.tab.id } else { self.tabs[i].id };
            let rect = Rect::from_min_size(strip.min + vec2(i as f32 * tab_w, 0.0), vec2(tab_w, strip.height()));
            rects.push(rect);
            let resp = ui.interact(rect, ui.id().with(("tab", id)), Sense::click_and_drag());
            let pointer_in = ui.rect_contains_pointer(rect);
            if is_active {
                ui.painter().rect_filled(rect, 0.0, p.bar);
            } else if pointer_in {
                ui.painter().rect_filled(rect, 0.0, p.hover);
            }
            // A thin line between two tabs that are both in the background.
            if i > 0 && !is_active && i - 1 != self.active {
                ui.painter().vline(rect.min.x, rect.y_range().shrink(7.0), egui::Stroke::new(1.0, p.line));
            }

            let mut on_close = false;
            if closable && (is_active || pointer_in) {
                let close = Rect::from_center_size(pos2(rect.min.x + 15.0, rect.center().y), vec2(18.0, 18.0));
                let close_resp =
                    ui.interact(close, ui.id().with(("tab_close", id)), Sense::click()).on_hover_text("Close tab (Ctrl+W)");
                if close_resp.hovered() {
                    ui.painter().rect_filled(close, 4.0, p.sidesel);
                }
                theme::paint_icon(ui.painter(), close.center(), glyph::CANCEL, 8.0, p.muted);
                on_close = close_resp.hovered();
                if close_resp.clicked() {
                    actions.push(Action::CloseTab(i));
                }
            }

            let font = if is_active { theme::semibold(12.0) } else { theme::body(12.0) };
            let color = if is_active { p.fg } else { p.muted };
            let galley = theme::elided(ui.painter(), &self.tab_title(i), font, color, (tab_w - 64.0).max(8.0));
            ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);

            if resp.clicked() && !on_close {
                actions.push(Action::SwitchTab(i));
            }
            if resp.middle_clicked() {
                actions.push(Action::CloseTab(i));
            }
            if resp.dragged()
                && let Some(at) = resp.interact_pointer_pos()
            {
                dragged = Some((i, at));
            }
            resp.context_menu(|ui| {
                let mut pick = |ui: &mut egui::Ui, on: bool, text: &str, action: Action| {
                    if ui.add_enabled(on, egui::Button::new(text)).clicked() {
                        actions.push(action);
                        ui.close();
                    }
                };
                pick(ui, true, "Duplicate tab", Action::DuplicateTab(i));
                pick(ui, closable, "Close tab  (Ctrl+W)", Action::CloseTab(i));
                pick(ui, closable, "Close other tabs", Action::CloseOtherTabs(i));
                ui.separator();
                let any_closed = !self.closed_tabs.is_empty();
                pick(ui, any_closed, "Reopen closed tab  (Ctrl+Shift+T)", Action::ReopenTab);
            });
            resp.on_hover_text(format!("Ctrl+{} · drag to reorder · middle-click to close", i + 1));
        }

        // The line under the toolbar runs along the strip, broken by the
        // active tab, which joins the toolbar above it.
        let line = egui::Stroke::new(1.0, p.line);
        let top = strip.min.y + 0.5;
        match rects.get(self.active) {
            Some(active) => {
                ui.painter().hline(strip.min.x..=active.min.x, top, line);
                ui.painter().hline(active.max.x..=strip.max.x, top, line);
                if self.active > 0 {
                    ui.painter().vline(active.min.x, strip.y_range(), line);
                }
                ui.painter().vline(active.max.x, strip.y_range(), line);
            }
            None => {
                ui.painter().hline(strip.x_range(), top, line);
            }
        }

        let plus = Rect::from_min_max(pos2(strip.max.x - plus_w, strip.min.y), strip.max);
        let mut unused = Vec::new();
        if tool_button(ui, &mut unused, plus.shrink(3.0), "new_tab", glyph::ADD, 11.0, true)
            .on_hover_text("New tab (Ctrl+T)")
            .clicked()
        {
            actions.push(Action::NewTab(None));
        }

        // A dragged tab changes places with a neighbour once the mouse is
        // past that neighbour's middle.
        if let Some((from, at)) = dragged
            && let Some(to) = rects.iter().position(|r| r.x_range().contains(at.x))
            && to != from
        {
            let middle = rects[to].center().x;
            if (to < from && at.x < middle) || (to > from && at.x > middle) {
                actions.push(Action::MoveTab(from, to));
            }
        }
    }

    // ---- path bar --------------------------------------------------------

    /// The path bar under the folder: each folder on the way down as a
    /// clickable piece, ending in the selected item. A click on its empty
    /// part (or Ctrl+L) turns it into a text box for typing a path.
    pub(crate) fn path_bar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let bar = ui.max_rect();
        ui.allocate_rect(bar, Sense::hover());
        if self.addr_editing {
            self.address_edit(ui, bar, actions);
            return;
        }
        let p = Palette::of(ui);
        let background = ui.interact(bar, ui.id().with("path_bar"), Sense::click());
        let y = bar.center().y;
        let font = theme::body(12.0);
        let mut x = bar.min.x + 10.0;
        let selected = self.single_selection().map(|e| (e.name.clone(), e.is_dir));
        let zones = &mut self.drop_zones;

        // One piece: symbol and name. Clickable unless `target` is None.
        let mut piece = |ui: &mut egui::Ui, x: &mut f32, symbol: &str, name: &str, target: Option<&Path>, max_w: f32| {
            let galley = theme::elided(ui.painter(), name, font.clone(), p.fg, max_w);
            let rect = Rect::from_min_size(pos2(*x, y - 9.0), vec2(galley.size().x + 26.0, 18.0));
            if let Some(path) = target {
                let resp = ui
                    .interact(rect, ui.id().with(("crumb", path)), Sense::click())
                    .on_hover_text(path.display().to_string());
                if resp.hovered() {
                    ui.painter().rect_filled(rect, 4.0, p.hover);
                }
                if resp.clicked() {
                    actions.push(Action::Go(path.to_path_buf()));
                }
                if resp.middle_clicked() {
                    actions.push(Action::BackgroundTab(path.to_path_buf()));
                }
                zones.push((rect, path.to_path_buf()));
            }
            theme::paint_icon(ui.painter(), pos2(rect.min.x + 11.0, y), symbol, 12.0, p.accent);
            ui.painter().galley(pos2(rect.min.x + 22.0, y - galley.size().y / 2.0), galley, p.fg);
            *x = rect.max.x;
        };
        let chevron = |ui: &mut egui::Ui, x: &mut f32| {
            theme::paint_icon(ui.painter(), pos2(*x + 7.0, y + 0.5), glyph::CHEVRON_RIGHT, 8.0, p.muted);
            *x += 14.0;
        };

        if self.tab.at_home {
            piece(ui, &mut x, glyph::HOME, "Home", None, 200.0);
        } else {
            let mut steps: Vec<&Path> = self.tab.cwd.ancestors().collect();
            steps.reverse();
            let measure = |text: &str| ui.painter().layout_no_wrap(text.to_owned(), font.clone(), p.fg).size().x + 40.0;
            // If they don't all fit, the outermost folders give way.
            let mut room = bar.width() - 30.0 - selected.as_ref().map_or(0.0, |(name, _)| measure(name).min(260.0));
            let mut first = steps.len();
            while first > 0 {
                let needed = measure(&folder_name(steps[first - 1]));
                if needed > room && first < steps.len() {
                    break;
                }
                room -= needed;
                first -= 1;
            }
            if first > 0 {
                theme::text_left(ui.painter(), x, y, "…", font.clone(), p.muted, 20.0);
                x += 14.0;
                chevron(ui, &mut x);
            }
            for (n, step) in steps.iter().enumerate().skip(first) {
                if n > first {
                    chevron(ui, &mut x);
                }
                let symbol = if step.parent().is_none() { glyph::DRIVE } else { glyph::FOLDER };
                piece(ui, &mut x, symbol, &folder_name(step), Some(step), 260.0);
            }
            if let Some((name, is_dir)) = selected {
                chevron(ui, &mut x);
                let symbol = if is_dir { glyph::FOLDER } else { glyph::DOCUMENT };
                let room = (bar.max.x - x - 40.0).max(20.0);
                piece(ui, &mut x, symbol, &name, None, room);
            }
        }
        if background.on_hover_text("Click to type a path (Ctrl+L)").clicked() {
            self.addr_editing = true;
            self.addr_focus = true;
            self.tab.path_edit = if self.tab.at_home { String::new() } else { self.location_text() };
        }
    }

    fn address_edit(&mut self, ui: &mut egui::Ui, bar: Rect, actions: &mut Vec<Action>) {
        use egui::Key;
        let id = egui::Id::new("address_bar");
        let count = self.suggest.items.len();

        // Up and Down walk through the suggestions rather than the text.
        if count > 0 && ui.memory(|m| m.has_focus(id)) {
            let down = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowDown));
            let up = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowUp));
            if down || up {
                let next = match self.suggest.picked {
                    Some(n) if down => (n + 1) % count,
                    Some(n) => (n + count - 1) % count,
                    None if down => 0,
                    None => count - 1,
                };
                self.suggest.picked = Some(next);
            }
        }

        let field = bar.shrink2(vec2(8.0, 2.0));
        let edit = ui.put(
            field,
            egui::TextEdit::singleline(&mut self.tab.path_edit)
                .id(id)
                .vertical_align(egui::Align::Center)
                .font(theme::body(12.0))
                .hint_text("Type a path and press Enter"),
        );
        let just_opened = std::mem::take(&mut self.addr_focus);
        if just_opened {
            edit.request_focus();
            select_text(ui.ctx(), id, 0, self.tab.path_edit.chars().count());
        }
        if edit.changed() || just_opened {
            self.suggest.request += 1;
            self.suggest.picked = None;
            if self.tab.path_edit.trim().is_empty() {
                self.suggest.items.clear();
            } else {
                let typed = self.tab.path_edit.trim().trim_matches('"').to_owned();
                fsops::spawn_suggest(typed, self.suggest.request, self.tx.clone(), ui.ctx().clone());
            }
        }

        // The suggestions, in a list rising above the path bar.
        let mut chosen = None;
        self.suggest.rect = None;
        if !self.suggest.items.is_empty() {
            let shown = egui::Area::new(egui::Id::new("address_suggestions"))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::LEFT_BOTTOM)
                .fixed_pos(edit.rect.left_top() - vec2(0.0, 4.0))
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_min_width(edit.rect.width().min(480.0));
                        for (n, folder) in self.suggest.items.iter().enumerate() {
                            let text = egui::RichText::new(folder.display().to_string());
                            let row = ui.add(egui::Button::selectable(self.suggest.picked == Some(n), text));
                            if row.clicked() {
                                chosen = Some(folder.clone());
                            }
                        }
                    });
                });
            self.suggest.rect = Some(shown.response.rect);
        }
        let over_list =
            self.suggest.rect.is_some_and(|rect| ui.ctx().pointer_latest_pos().is_some_and(|at| rect.contains(at)));

        let mut close = false;
        if let Some(folder) = chosen {
            actions.push(Action::Go(folder));
            close = true;
        } else if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            let picked = self.suggest.picked.and_then(|n| self.suggest.items.get(n)).cloned();
            let typed = self.tab.path_edit.trim().trim_matches('"').to_owned();
            if let Some(folder) = picked {
                actions.push(Action::Go(folder));
            } else if !typed.is_empty() {
                actions.push(Action::Go(PathBuf::from(typed)));
            }
            close = true;
        } else if !edit.has_focus() && !just_opened && !over_list {
            close = true;
        }
        if close {
            self.addr_editing = false;
            self.suggest.items.clear();
            self.suggest.rect = None;
            self.tab.path_edit = self.location_text();
        }
    }

    // ---- sidebar ---------------------------------------------------------

    pub(crate) fn sidebar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let p = Palette::of(ui);
        let full = ui.max_rect();
        let (header, _) = ui.allocate_exact_size(vec2(full.width(), TOOLBAR_H), Sense::hover());
        self.caption.drag.push(header);
        let badge = Rect::from_center_size(pos2(header.min.x + 28.0, header.center().y), vec2(22.0, 22.0));
        ui.painter().rect_filled(badge, 6.0, p.accent_fill);
        theme::paint_icon(ui.painter(), badge.center(), glyph::FOLDER, 12.0, egui::Color32::WHITE);
        theme::text_left(
            ui.painter(),
            badge.max.x + 9.0,
            header.center().y,
            "QuickSort",
            theme::semibold(13.0),
            p.fg,
            header.max.x - badge.max.x - 16.0,
        );

        let at_home = self.tab.at_home;
        let cwd = self.tab.cwd.clone();
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let zones = &mut self.drop_zones;
            // One folder: click goes there, middle-click opens it in a tab.
            let mut place = |ui: &mut egui::Ui, symbol: &str, name: &str, detail: Option<String>, path: &PathBuf, pinned: bool| {
                let row = side_row(ui, &p, symbol, name, detail.as_deref(), !at_home && *path == cwd)
                    .on_hover_text(path.display().to_string());
                zones.push((row.rect, path.clone()));
                if row.clicked() {
                    actions.push(Action::Go(path.clone()));
                }
                if row.middle_clicked() {
                    actions.push(Action::BackgroundTab(path.clone()));
                }
                row.context_menu(|ui| {
                    if ui.button("Open in new tab").clicked() {
                        actions.push(Action::NewTab(Some(path.clone())));
                        ui.close();
                    }
                    if pinned && ui.button("Unpin").clicked() {
                        actions.push(Action::Unpin(path.clone()));
                        ui.close();
                    }
                });
            };

            side_section(ui, &p, "Favorites");
            let home = side_row(ui, &p, glyph::HOME, "Home", None, at_home);
            for (i, (name, path)) in self.places.iter().enumerate() {
                place(ui, place_glyph(i, name), name, None, path, false);
            }
            if !self.pinned.is_empty() {
                side_section(ui, &p, "Pinned");
                for path in &self.pinned {
                    place(ui, glyph::FOLDER, &folder_name(path), None, path, true);
                }
            }
            side_section(ui, &p, "Locations");
            for drive in &self.drives {
                let free = (drive.total > 0).then(|| util::human_size(drive.free));
                place(ui, drive_glyph(drive.kind), &drive.display_name(), free, &drive.path, false);
            }
            let network = side_row(ui, &p, glyph::NETWORK, "Network", None, self.network.is_some());
            let bin = side_row(ui, &p, glyph::DELETE, "Recycle Bin", None, self.trash.is_some());
            ui.add_space(12.0);
            for (row, action) in [(home, Action::GoHome), (network, Action::OpenNetwork), (bin, Action::OpenTrash)] {
                if row.clicked() {
                    actions.push(action);
                }
            }
        });
    }

    // ---- one pane --------------------------------------------------------

    /// One pane's contents: the Home page or a folder, as a list or as tiles.
    pub(crate) fn pane_ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>, dual: bool) {
        // Sorting and hidden files are settings for the whole window; a pane
        // catches up with a change the next time it is drawn.
        let stamp = (self.sort.0, self.sort.1, self.show_hidden);
        if !self.tab.at_home && self.tab.view_stamp != stamp {
            if self.tab.view_stamp.2 != stamp.2 {
                self.tab.selected.clear();
            }
            self.rebuild_view();
        }
        if dual {
            // With two panes, say where each one is and which is in use.
            let focused = self.in_right == self.focus_right;
            let top = ui.max_rect();
            if focused {
                let stroke = egui::Stroke::new(2.0, ui.visuals().selection.bg_fill);
                ui.painter().hline(top.x_range(), top.top() + 1.0, stroke);
            }
            ui.add_space(4.0);
            let text = egui::RichText::new(util::shorten(&self.location_text(), 64));
            let text = if focused { text.strong() } else { text.weak() };
            ui.add(egui::Label::new(text).selectable(false).truncate());
        }
        if let Some(note) = &self.tab.note {
            ui.weak(note);
        }
        if self.tab.at_home {
            self.dashboard(ui, actions);
        } else if self.grid_view {
            self.file_grid(ui, actions);
        } else {
            self.file_table(ui, actions, dual);
        }
    }

    fn file_table(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>, dual: bool) {
        if let Some(err) = &self.tab.error {
            ui.colored_label(ui.visuals().error_fg_color, format!("Can't read this folder: {err}"));
        }

        let mods = ui.input(|i| i.modifiers);
        let mut table = TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click_and_drag())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::remainder().at_least(if dual { 140.0 } else { 220.0 }).clip(true))
            .column(Column::initial(140.0).clip(true))
            .column(Column::initial(if dual { 80.0 } else { 110.0 }).clip(true))
            .column(Column::initial(90.0).clip(true))
            .min_scrolled_height(0.0)
            // Each tab keeps its own scroll position.
            .id_salt(self.tab.id);
        if std::mem::take(&mut self.tab.reset_scroll) {
            table = table.vertical_scroll_offset(0.0);
        }
        if let Some(pos) = self.tab.pending_scroll.take() {
            table = table.scroll_to_row(pos, None);
        }

        let menu = MenuInfo {
            has_clipboard: self.clipboard_has_files(),
            dual: self.pane2.is_some(),
            pinned: &self.pinned,
            cwd: &self.tab.cwd,
        };
        let entries = &self.tab.entries;
        let view = &self.tab.view;
        let selected = &self.tab.selected;
        let rename = &mut self.tab.rename;
        let icons = &mut self.icons;
        let zones = &mut self.drop_zones;
        let (sort_key, sort_asc) = self.sort;

        table
            .header(24.0, |mut header| {
                for (label, key) in [
                    ("Name", SortKey::Name),
                    ("Date modified", SortKey::Modified),
                    ("Type", SortKey::Type),
                    ("Size", SortKey::Size),
                ] {
                    header.col(|ui| {
                        let arrow = match (sort_key == key, sort_asc) {
                            (false, _) => "",
                            (true, true) => "  ⏶",
                            (true, false) => "  ⏷",
                        };
                        let text = egui::RichText::new(format!("{label}{arrow}")).strong();
                        if ui.add(egui::Button::new(text).frame(false)).clicked() {
                            actions.push(Action::SortBy(key));
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, view.len(), |mut row| {
                    let pos = row.index();
                    let idx = view[pos];
                    let e = &entries[idx];
                    let is_selected = selected.contains(&idx);
                    row.set_selected(is_selected);

                    row.col(|ui| {
                        // The real Windows icon once it has been fetched; a
                        // plain symbol until then.
                        match icons.get(&e.icon_key, &e.path, icons::ICON_PX, true) {
                            Some(icon) => {
                                let sized = egui::load::SizedTexture::new(icon.id(), [16.0, 16.0]);
                                ui.add(egui::Image::new(sized));
                            }
                            None => {
                                ui.label(if e.is_dir { "📁" } else { "📄" });
                            }
                        }
                        match rename.as_mut().filter(|r| r.idx == idx) {
                            Some(r) => rename_box(ui, r, e.is_dir, f32::INFINITY, actions),
                            None => {
                                let mut text = egui::RichText::new(&e.name);
                                if e.hidden {
                                    text = text.weak();
                                }
                                ui.add(egui::Label::new(text).selectable(false).truncate());
                                if !e.found_in.is_empty() {
                                    let place = egui::RichText::new(&e.found_in).small().weak();
                                    ui.add(egui::Label::new(place).selectable(false).truncate());
                                }
                            }
                        }
                    });
                    // The texts of these columns were written when the entry
                    // was read, not here on every frame.
                    row.col(|ui| {
                        ui.add(egui::Label::new(&e.modified_text).selectable(false));
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(&e.type_text).selectable(false).truncate());
                    });
                    row.col(|ui| {
                        if !e.size_text.is_empty() {
                            ui.add(egui::Label::new(&e.size_text).selectable(false));
                        }
                    });

                    let resp = row.response();
                    entry_interactions(&resp, e, idx, pos, is_selected, mods, &menu, actions, zones);
                });
            });

        // Empty space under the list.
        let rest = ui.available_rect_before_wrap();
        let bg = ui.interact(rest, ui.id().with("list_background"), egui::Sense::click());
        background_interactions(&bg, &menu, actions);
    }

    /// The same folder as large tiles with thumbnails.
    fn file_grid(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        if let Some(err) = &self.tab.error {
            ui.colored_label(ui.visuals().error_fg_color, format!("Can't read this folder: {err}"));
        }
        const CELL: egui::Vec2 = egui::vec2(116.0, 124.0);
        const PICTURE: f32 = 84.0;

        let mods = ui.input(|i| i.modifiers);
        let cols = ((ui.available_width() / CELL.x).floor() as usize).max(1);
        // The arrow keys move by this many; they belong to the pane in use.
        if self.in_right == self.focus_right {
            self.grid_cols = cols;
        }
        let count = self.tab.view.len();
        let rows = count.div_ceil(cols);

        let mut area = egui::ScrollArea::vertical().id_salt(("grid", self.tab.id)).auto_shrink(false);
        if std::mem::take(&mut self.tab.reset_scroll) {
            area = area.vertical_scroll_offset(0.0);
        }
        let scroll_to = self.tab.pending_scroll.take();

        let menu = MenuInfo {
            has_clipboard: self.clipboard_has_files(),
            dual: self.pane2.is_some(),
            pinned: &self.pinned,
            cwd: &self.tab.cwd,
        };
        let entries = &self.tab.entries;
        let view = &self.tab.view;
        let selected = &self.tab.selected;
        let rename = &mut self.tab.rename;
        let icons = &mut self.icons;
        let zones = &mut self.drop_zones;

        area.show_viewport(ui, |ui, viewport| {
            // Reserve the full height, but only build the tiles in view.
            ui.set_height(rows as f32 * CELL.y);
            ui.set_width(ui.available_width());
            let origin = ui.max_rect().min;
            let cell_rect = |pos: usize| {
                let (row, col) = (pos / cols, pos % cols);
                egui::Rect::from_min_size(origin + egui::vec2(col as f32 * CELL.x, row as f32 * CELL.y), CELL)
            };
            if let Some(pos) = scroll_to.filter(|&p| p < count) {
                ui.scroll_to_rect(cell_rect(pos), None);
            }

            let bg = ui.interact(
                viewport.translate(origin.to_vec2()),
                ui.id().with("grid_background"),
                egui::Sense::click(),
            );
            background_interactions(&bg, &menu, actions);

            let first_row = (viewport.min.y / CELL.y).floor().max(0.0) as usize;
            let last_row = ((viewport.max.y / CELL.y).ceil().max(0.0) as usize).min(rows);
            for pos in (first_row * cols)..(last_row * cols).min(count) {
                let idx = view[pos];
                let e = &entries[idx];
                let is_selected = selected.contains(&idx);
                let rect = cell_rect(pos);
                let resp = ui.interact(rect, ui.id().with(("cell", idx)), egui::Sense::click_and_drag());

                if is_selected {
                    ui.painter().rect_filled(rect.shrink(2.0), 6.0, ui.visuals().selection.bg_fill);
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect.shrink(2.0), 6.0, ui.visuals().faint_bg_color);
                }

                // Picture: a thumbnail of the contents where Windows can make
                // one, otherwise the file's icon.
                let picture_box = egui::Rect::from_center_size(
                    rect.center_top() + egui::vec2(0.0, 8.0 + PICTURE / 2.0),
                    egui::Vec2::splat(PICTURE),
                );
                match icons.get(&e.thumb_key, &e.path, icons::THUMB_PX, false) {
                    Some(picture) => {
                        let size = picture.size_vec2();
                        let fit = size * (PICTURE / size.x.max(size.y)).min(1.0);
                        let sized = egui::load::SizedTexture::new(picture.id(), fit);
                        egui::Image::new(sized).paint_at(ui, egui::Rect::from_center_size(picture_box.center(), fit));
                    }
                    None => {
                        ui.painter().text(
                            picture_box.center(),
                            egui::Align2::CENTER_CENTER,
                            if e.is_dir { "📁" } else { "📄" },
                            egui::FontId::proportional(40.0),
                            ui.visuals().weak_text_color(),
                        );
                    }
                }

                let name_rect = egui::Rect::from_min_max(
                    egui::pos2(rect.min.x + 4.0, picture_box.max.y + 4.0),
                    egui::pos2(rect.max.x - 4.0, rect.max.y - 4.0),
                );
                match rename.as_mut().filter(|r| r.idx == idx) {
                    Some(r) => {
                        ui.scope_builder(egui::UiBuilder::new().max_rect(name_rect), |ui| {
                            rename_box(ui, r, e.is_dir, name_rect.width(), actions);
                        });
                    }
                    None => {
                        let mut text = egui::RichText::new(&e.name);
                        if is_selected {
                            text = text.color(ui.visuals().selection.stroke.color);
                        } else if e.hidden {
                            text = text.weak();
                        }
                        ui.put(name_rect, egui::Label::new(text).selectable(false).truncate())
                            .on_hover_text(&e.name);
                    }
                }

                entry_interactions(&resp, e, idx, pos, is_selected, mods, &menu, actions, zones);
            }
        });
    }

    // ---- preview pane ----------------------------------------------------

    /// A closer look at the one selected item: its picture or the start of
    /// its text, and its details. For a folder, what is inside adds up to.
    pub(crate) fn preview_pane(&mut self, ui: &mut egui::Ui) {
        let Some(e) = self.single_selection() else {
            ui.add_space(12.0);
            let picked = self.tab.selected.len();
            if picked > 1 {
                let bytes: u64 =
                    self.tab.selected.iter().filter_map(|&i| self.tab.entries.get(i)).map(|e| e.size).sum();
                ui.strong(format!("{picked} items selected"));
                if bytes > 0 {
                    ui.weak(util::human_size(bytes));
                }
            } else {
                ui.weak("Select a file or folder to see it here.");
                ui.weak("Ctrl+P hides this pane.");
            }
            return;
        };
        let (path, name, is_dir) = (e.path.clone(), e.name.clone(), e.is_dir);
        let (kind, modified, size, picture_key) =
            (e.type_text.clone(), e.modified_text.clone(), e.size, format!("preview|{}", e.thumb_key));

        // Ask a worker for the slow parts, once per item.
        if self.preview_asked.as_ref() != Some(&path) {
            self.preview_asked = Some(path.clone());
            let ctx = ui.ctx().clone();
            if is_dir {
                let request = self.tree_request.fetch_add(1, Ordering::Relaxed) + 1;
                fsops::spawn_tree_info(path.clone(), request, self.tree_request.clone(), self.tx.clone(), ctx);
            } else {
                fsops::spawn_preview_text(path.clone(), self.tx.clone(), ctx);
            }
        }

        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(8.0);
            let text = self.preview_text.as_ref().filter(|(of, _)| *of == path).and_then(|(_, text)| text.as_deref());
            if text.is_none() {
                let side = ui.available_width().min(360.0);
                ui.vertical_centered(|ui| match self.icons.get(&picture_key, &path, icons::PREVIEW_PX, false) {
                    Some(picture) => {
                        let size = picture.size_vec2();
                        let fit = size * (side / size.x.max(size.y)).min(1.0);
                        ui.add(egui::Image::new(egui::load::SizedTexture::new(picture.id(), fit)));
                    }
                    None => {
                        ui.label(egui::RichText::new(if is_dir { "📁" } else { "📄" }).size(64.0));
                    }
                });
                ui.add_space(6.0);
            }
            ui.add(egui::Label::new(egui::RichText::new(&name).strong()).wrap());
            ui.weak(kind);
            ui.add_space(6.0);
            let detail = |ui: &mut egui::Ui, label: &str, value: String| {
                ui.horizontal_wrapped(|ui| {
                    ui.weak(label);
                    ui.label(value);
                });
            };
            if !modified.is_empty() {
                detail(ui, "Modified", modified);
            }
            if is_dir {
                match self.tree_info.as_ref().filter(|(of, _, _)| *of == path) {
                    Some((_, bytes, files)) => {
                        detail(ui, "Contains", format!("{files} file(s)"));
                        detail(ui, "Size", util::human_size(*bytes));
                    }
                    None => detail(ui, "Size", "adding up…".to_owned()),
                }
            } else {
                detail(ui, "Size", util::human_size(size));
            }
            detail(ui, "Path", path.display().to_string());

            if let Some(text) = text {
                ui.separator();
                let shown = egui::RichText::new(text).monospace().size(11.5);
                ui.add(egui::Label::new(shown).wrap());
            }
        });
    }

    // ---- status line -----------------------------------------------------

    /// One quiet line under the path bar: how many items, how many picked
    /// and the space left, in the middle; the latest message on the right.
    pub(crate) fn status_bar(&self, ui: &mut egui::Ui) {
        let p = Palette::of(ui);
        let bar = ui.max_rect();
        ui.allocate_rect(bar, Sense::hover());
        let y = bar.center().y;
        let font = theme::body(11.0);

        let free = self
            .drives
            .iter()
            .find(|d| self.tab.cwd.starts_with(&d.path))
            .filter(|d| d.total > 0)
            .map(|d| format!(", {} available", util::human_size(d.free)));
        let summary = if self.tab.at_home {
            let full = self.drives.iter().filter(|d| d.used() > 0.9).count();
            match (self.drives.len(), full) {
                (0, _) => "Looking for drives…".to_owned(),
                (1, 0) => "1 drive".to_owned(),
                (n, 0) => format!("{n} drives"),
                (n, f) => format!("{n} drive{}, {f} almost full", if n == 1 { "" } else { "s" }),
            }
        } else if self.tab.loading && self.tab.view.is_empty() {
            if self.tab.search.is_some() { "Searching… (Esc to stop)".to_owned() } else { "Loading…".to_owned() }
        } else {
            let shown = self.tab.view.len();
            let mut text = match (&self.tab.search, self.tab.selected.len()) {
                (Some(_), 0) => format!("{shown} result{}", if shown == 1 { "" } else { "s" }),
                (None, 0) if shown != self.tab.entries.len() => format!("{shown} of {} items", self.tab.entries.len()),
                (None, 0) => format!("{shown} item{}", if shown == 1 { "" } else { "s" }),
                (_, picked) => format!("{picked} of {shown} selected"),
            };
            text += free.as_deref().unwrap_or("");
            if self.tab.loading {
                text += if self.tab.search.is_some() { " · searching…" } else { " · loading…" };
            }
            text
        };
        let resp = ui.interact(bar, ui.id().with("status"), Sense::hover());
        let middle = ui.painter().text(pos2(bar.center().x, y), egui::Align2::CENTER_CENTER, &summary, font.clone(), p.muted);
        if let Some(t) = self.tab.load_time.filter(|_| !self.tab.at_home) {
            resp.on_hover_text(format!("Listed in {:.1} ms", t.as_secs_f64() * 1000.0));
        }
        if self.tab.loading || self.busy_ops > 0 {
            let spot = Rect::from_center_size(pos2(middle.min.x - 12.0, y), vec2(11.0, 11.0));
            egui::Spinner::new().size(11.0).color(p.muted).paint_at(ui, spot);
        }
        if !self.status.is_empty() {
            let room = bar.max.x - middle.max.x - 36.0;
            if room > 30.0 {
                theme::text_right(ui.painter(), bar.max.x - 12.0, y, &self.status, font, p.muted, room);
            }
        }
    }

    // ---- Home page -------------------------------------------------------

    fn dashboard(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Home").size(26.0).strong());
                ui.add_space(8.0);
                ui.weak(chrono::Local::now().format("%A, %B %-d").to_string());
            });

            section_title(ui, "DRIVES");
            if self.drives.is_empty() {
                ui.weak("Looking for drives…");
            }
            card_rows(ui, self.drives.len(), 230.0, |ui, i| {
                let drive = &self.drives[i];
                let clicked = card(ui, ("drive", &drive.path), 230.0, |ui| {
                    plain(ui, egui::RichText::new(format!("🖴  {}", drive.path.display())).size(15.0).strong());
                    ui.add_space(4.0);
                    if drive.total > 0 {
                        let used = drive.total.saturating_sub(drive.free) as f32 / drive.total as f32;
                        // Warn with colour as a drive fills up.
                        let fill = if used > 0.9 {
                            egui::Color32::from_rgb(214, 69, 65)
                        } else if used > 0.75 {
                            egui::Color32::from_rgb(222, 160, 50)
                        } else {
                            egui::Color32::from_rgb(64, 140, 230)
                        };
                        ui.add(egui::ProgressBar::new(used).desired_height(8.0).fill(fill));
                        ui.add_space(2.0);
                        plain(
                            ui,
                            egui::RichText::new(format!(
                                "{} free of {}  ·  {:.0}% used",
                                util::human_size(drive.free),
                                util::human_size(drive.total),
                                used * 100.0
                            ))
                            .weak(),
                        );
                    } else {
                        plain(ui, egui::RichText::new("Size unknown").weak());
                    }
                });
                if clicked {
                    actions.push(Action::Go(drive.path.clone()));
                }
            });

            section_title(ui, "QUICK ACCESS");
            card_rows(ui, self.places.len(), 130.0, |ui, i| {
                let (name, path) = &self.places[i];
                let clicked = card(ui, ("place", path), 130.0, |ui| {
                    plain(ui, egui::RichText::new(format!("📁  {name}")).strong());
                    let detail = match self.place_counts.get(i) {
                        Some(Some(1)) => "1 item".to_owned(),
                        Some(Some(n)) => format!("{n} items"),
                        Some(None) => "unavailable".to_owned(),
                        None => "…".to_owned(),
                    };
                    plain(ui, egui::RichText::new(detail).weak());
                });
                if clicked {
                    actions.push(Action::Go(path.clone()));
                }
            });

            ui.add_space(6.0);
            ui.columns(2, |cols| {
                let ui = &mut cols[0];
                section_title(ui, "RECENT FOLDERS");
                if self.recent_dirs.is_empty() {
                    ui.weak("Folders you open will show up here.");
                }
                for dir in &self.recent_dirs {
                    let name = dir
                        .file_name()
                        .map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned());
                    let parent = dir.parent().map(|p| p.display().to_string()).unwrap_or_default();
                    if list_row(ui, "📁", &name, &parent, &dir.display().to_string()) {
                        actions.push(Action::Go(dir.clone()));
                    }
                }

                let ui = &mut cols[1];
                section_title(ui, "RECENTLY CHANGED FILES");
                if self.recent_files.is_empty() {
                    ui.weak("Nothing recent in Desktop, Documents or Downloads.");
                }
                for file in &self.recent_files {
                    let detail = format!("{}  ·  {}", util::time_ago(file.modified), util::human_size(file.size));
                    if list_row(ui, "📄", &file.name, &detail, &file.path.display().to_string()) {
                        actions.push(Action::Go(file.path.clone()));
                    }
                }
            });
            ui.add_space(16.0);
        });
    }
}

/// Select characters `from..to` of the text box with this id.
fn select_text(ctx: &egui::Context, id: egui::Id, from: usize, to: usize) {
    use egui::text::{CCursor, CCursorRange};
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(from), CCursor::new(to))));
    egui::TextEdit::store_state(ctx, id, state);
}

/// The text box used while renaming, in the list or the grid.
fn rename_box(ui: &mut egui::Ui, rename: &mut Rename, is_dir: bool, width: f32, actions: &mut Vec<Action>) {
    let edit = ui.add(egui::TextEdit::singleline(&mut rename.text).desired_width(width));
    if rename.focus {
        edit.request_focus();
        rename.focus = false;
        // Start with the name selected but not the extension, which is
        // rarely what is being changed.
        let stem = match rename.text.rfind('.') {
            Some(dot) if !is_dir && dot > 0 => rename.text[..dot].chars().count(),
            _ => rename.text.chars().count(),
        };
        select_text(ui.ctx(), edit.id, 0, stem);
    } else if edit.lost_focus() {
        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            actions.push(Action::CommitRename);
        } else {
            actions.push(Action::CancelRename);
        }
    }
}

/// What the right-click menus need to know about the pane they are in.
struct MenuInfo<'a> {
    has_clipboard: bool,
    /// The window is split, so "to other pane" makes sense.
    dual: bool,
    pinned: &'a [PathBuf],
    cwd: &'a Path,
}

/// Clicks, drags and the right-click menu for one entry, shared by the list
/// and the grid. Folders are also noted as places a drag can be dropped.
#[allow(clippy::too_many_arguments)]
fn entry_interactions(
    resp: &egui::Response,
    e: &Entry,
    idx: usize,
    pos: usize,
    is_selected: bool,
    mods: egui::Modifiers,
    menu: &MenuInfo,
    actions: &mut Vec<Action>,
    zones: &mut Vec<(egui::Rect, PathBuf)>,
) {
    if e.is_dir {
        zones.push((resp.rect, e.path.clone()));
    }
    if resp.double_clicked() {
        actions.push(Action::Open(idx));
    } else if resp.clicked() {
        actions.push(Action::Click(pos, mods));
    }
    if resp.secondary_clicked() && !is_selected {
        actions.push(Action::SelectOnly(pos));
    }
    if resp.middle_clicked() && e.is_dir {
        actions.push(Action::BackgroundTab(e.path.clone()));
    }
    if resp.drag_started_by(egui::PointerButton::Primary) {
        // Dragging something that isn't selected drags just that item.
        if !is_selected {
            actions.push(Action::SelectOnly(pos));
        }
        actions.push(Action::DragOut);
    }
    resp.context_menu(|ui| {
        let mut pick = |ui: &mut egui::Ui, label: &str, action: Action| {
            if ui.button(label).clicked() {
                actions.push(action);
                ui.close();
            }
        };
        pick(ui, "Open", Action::OpenSelected);
        if e.is_dir {
            pick(ui, "Open in new tab", Action::OpenInNewTabs);
            pick(ui, "Open terminal here", Action::Terminal);
            if menu.pinned.contains(&e.path) {
                pick(ui, "Unpin from sidebar", Action::Unpin(e.path.clone()));
            } else {
                pick(ui, "Pin to sidebar", Action::Pin(e.path.clone()));
            }
        } else {
            pick(ui, "Open with…", Action::OpenWith);
        }
        ui.separator();
        pick(ui, "Cut", Action::Cut);
        pick(ui, "Copy", Action::Copy);
        if menu.has_clipboard {
            pick(ui, "Paste here", Action::Paste);
        }
        if menu.dual {
            pick(ui, "Copy to other pane", Action::ToOtherPane(false));
            pick(ui, "Move to other pane", Action::ToOtherPane(true));
        }
        ui.separator();
        pick(ui, "Rename  (F2)", Action::StartRename);
        pick(ui, "Delete (Recycle Bin)", Action::Delete);
        pick(ui, "Delete permanently…  (Shift+Del)", Action::DeleteForever);
        ui.separator();
        pick(ui, "Compress to .zip", Action::Compress);
        if !e.is_dir && e.ext == "zip" {
            pick(ui, "Extract here", Action::Extract);
        }
        ui.separator();
        pick(ui, "Copy path", Action::CopyPath);
        pick(ui, "Properties  (Alt+Enter)", Action::Properties(false));
        pick(ui, "Show in Windows Explorer", Action::Reveal);
        ui.separator();
        // Loads other programs' menu entries (7-Zip, Send to, ...), which is
        // what makes Explorer's own menu slow, so only on request.
        pick(ui, "More options… (Windows menu)", Action::ShellMenu(false));
    });
}

/// Clicks and the right-click menu on the empty part of a folder view.
fn background_interactions(bg: &egui::Response, menu: &MenuInfo, actions: &mut Vec<Action>) {
    if bg.clicked() {
        actions.push(Action::ClearSelection);
    }
    bg.context_menu(|ui| {
        let mut pick = |ui: &mut egui::Ui, label: &str, action: Action| {
            if ui.button(label).clicked() {
                actions.push(action);
                ui.close();
            }
        };
        pick(ui, "New folder  (Ctrl+Shift+N)", Action::NewFolder);
        pick(ui, "New text file", Action::NewFile);
        if menu.has_clipboard {
            pick(ui, "Paste", Action::Paste);
        }
        ui.separator();
        pick(ui, "Refresh", Action::Refresh);
        pick(ui, "Copy folder path", Action::CopyPath);
        pick(ui, "Open terminal here", Action::Terminal);
        if menu.pinned.iter().any(|p| p == menu.cwd) {
            pick(ui, "Unpin this folder", Action::Unpin(menu.cwd.to_path_buf()));
        } else {
            pick(ui, "Pin this folder to the sidebar", Action::Pin(menu.cwd.to_path_buf()));
        }
        pick(ui, "Properties", Action::Properties(true));
        ui.separator();
        pick(ui, "More options… (Windows menu)", Action::ShellMenu(true));
    });
}

// ---- dashboard building blocks ------------------------------------------

/// Text that doesn't swallow clicks, so the card or row under it gets them.
fn plain(ui: &mut egui::Ui, text: egui::RichText) {
    ui.add(egui::Label::new(text).selectable(false).truncate());
}

fn section_title(ui: &mut egui::Ui, title: &str) {
    ui.add_space(18.0);
    ui.label(egui::RichText::new(title).small().weak());
    ui.add_space(4.0);
}

/// A clickable panel of fixed width. Returns true when clicked.
fn card(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, width: f32, add: impl FnOnce(&mut egui::Ui)) -> bool {
    let frame = egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(8.0)
        .inner_margin(egui::Margin::same(12));
    let rect = frame
        .show(ui, |ui| {
            ui.set_width(width);
            ui.vertical(add);
        })
        .response
        .rect;
    let resp = ui.interact(rect, ui.id().with(id), egui::Sense::click());
    if resp.hovered() {
        let stroke = egui::Stroke::new(1.5, ui.visuals().selection.bg_fill);
        ui.painter().rect_stroke(rect, 8.0, stroke, egui::StrokeKind::Inside);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// Lay out `count` cards of the given inner width in as many rows as needed
/// for the space available, so they wrap instead of running off the edge.
fn card_rows(ui: &mut egui::Ui, count: usize, card_width: f32, mut add: impl FnMut(&mut egui::Ui, usize)) {
    const GAP: f32 = 10.0;
    let outer = card_width + 26.0; // inner margin and border on both sides
    let per_row = (((ui.available_width() + GAP) / (outer + GAP)).floor() as usize).max(1);
    let mut i = 0;
    while i < count {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for j in i..(i + per_row).min(count) {
                add(ui, j);
            }
        });
        ui.add_space(GAP - ui.spacing().item_spacing.y);
        i += per_row;
    }
}

/// One line in a dashboard list: a clickable name plus a quiet detail.
fn list_row(ui: &mut egui::Ui, icon: &str, title: &str, detail: &str, hover: &str) -> bool {
    let title = &util::shorten(title, 38);
    ui.horizontal(|ui| {
        let clicked = ui.selectable_label(false, format!("{icon}  {title}")).on_hover_text(hover).clicked();
        plain(ui, egui::RichText::new(detail).small().weak());
        clicked
    })
    .inner
}

// ---- sidebar building blocks ---------------------------------------------

fn side_section(ui: &mut egui::Ui, p: &Palette, title: &str) {
    ui.add_space(10.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    theme::text_left(ui.painter(), rect.min.x + 18.0, rect.center().y + 1.0, title, theme::semibold(11.0), p.muted, rect.width() - 24.0);
}

/// One sidebar row: an accent symbol, a name and, optionally, a quiet
/// detail on the right (the free space of a drive).
fn side_row(ui: &mut egui::Ui, p: &Palette, symbol: &str, name: &str, detail: Option<&str>, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
    let row = rect.shrink2(vec2(10.0, 1.0));
    if selected {
        ui.painter().rect_filled(row, 6.0, p.sidesel);
    } else if resp.hovered() {
        ui.painter().rect_filled(row, 6.0, p.hover);
    }
    let y = row.center().y;
    theme::paint_icon(ui.painter(), pos2(row.min.x + 15.0, y), symbol, 14.0, p.accent);
    let mut room = row.width() - 38.0;
    if let Some(detail) = detail {
        let galley = theme::elided(ui.painter(), detail, theme::body(11.0), p.muted, 70.0);
        let width = galley.size().x;
        ui.painter().galley(pos2(row.max.x - 8.0 - width, y - galley.size().y / 2.0), galley, p.muted);
        room -= width + 10.0;
    }
    let font = if selected { theme::semibold(13.0) } else { theme::body(13.0) };
    theme::text_left(ui.painter(), row.min.x + 30.0, y, name, font, p.fg, room);
    resp
}
