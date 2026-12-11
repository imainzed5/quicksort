// The two ways of showing a folder: the list, Finder-like (zebra rows, a
// solid accent selection, folders that open up in place under a triangle),
// and the grid of thumbnails. Both draw only what is in view, so a folder
// of a hundred thousand files costs no more per frame than one of fifty.

use eframe::egui::{self, CornerRadius, Rect, Sense, Stroke, pos2, vec2};

use crate::{
    App, SortKey,
    actions::Action,
    icons,
    shell::Fetch,
    theme::{self, Palette, glyph},
    views::{MenuInfo, background_interactions, entry_interactions, rename_box},
};

/// Share of the width for Name, Date Modified, Size and Kind, at the start.
pub(crate) const DEFAULT_COLUMNS: [f32; 4] = [0.46, 0.24, 0.12, 0.18];
pub(crate) const ROW_H: f32 = 24.0;
pub(crate) const HEADER_H: f32 = 26.0;
/// How far each level of an opened-up folder is pushed right.
const INDENT: f32 = 20.0;
pub(crate) const PAD: f32 = 10.0;

const KEYS: [SortKey; 4] = [SortKey::Name, SortKey::Modified, SortKey::Size, SortKey::Type];
const LABELS: [&str; 4] = ["Name", "Date Modified", "Size", "Kind"];

/// Which columns fit in this width: Name always; Kind and then the date
/// give way when the list gets narrow (as in a split window).
fn shown_columns(width: f32) -> [bool; 4] {
    [true, width >= 420.0, width >= 300.0, width >= 580.0]
}

/// The left and right edge of each column, in on-screen order.
pub(crate) fn column_edges(left: f32, width: f32, fractions: &[f32; 4], shown: [bool; 4]) -> [(f32, f32); 4] {
    let total: f32 = (0..4).filter(|&c| shown[c]).map(|c| fractions[c]).sum();
    let inner = width - 2.0 * PAD;
    let mut x = left + PAD;
    let mut edges = [(x, x); 4];
    for c in 0..4 {
        let w = if shown[c] { inner * fractions[c] / total } else { 0.0 };
        edges[c] = (x, x + w);
        x += w;
    }
    edges
}

impl App {
    pub(crate) fn file_list(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let p = Palette::of(ui);
        if let Some(err) = &self.tab.error {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                ui.colored_label(p.warn, format!("Can't read this folder: {err}"));
            });
        }
        let full = ui.available_rect_before_wrap();
        let shown = shown_columns(full.width());
        let edges = column_edges(full.min.x, full.width(), &self.columns, shown);
        self.list_header(ui, &p, full, shown, edges, actions);

        let mut area = egui::ScrollArea::vertical().id_salt(("list", self.tab.id)).auto_shrink(false);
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
        // A selection in the window and pane in use is the accent colour;
        // otherwise it greys out, as in Finder.
        let in_use = ui.input(|i| i.focused) && (self.pane2.is_none() || self.in_right == self.focus_right);
        let (sel_fill, sel_text) = if in_use { (p.accent_fill, p.on_accent) } else { (p.sel_inactive, p.fg) };
        let searching = self.tab.search.is_some();
        let mods = ui.input(|i| i.modifiers);
        let entries = &self.tab.entries;
        let view = &self.tab.view;
        let selected = &self.tab.selected;
        let expanded = &self.tab.expanded;
        let rename = &mut self.tab.rename;
        let icons = &mut self.icons;
        let zones = &mut self.drop_zones;

        area.show_viewport(ui, |ui, viewport| {
            let count = view.len();
            let height = (count as f32 * ROW_H).max(viewport.height());
            ui.set_height(height);
            ui.set_width(ui.available_width());
            let origin = ui.max_rect().min;
            let width = ui.max_rect().width();
            let row_rect = |pos: usize| Rect::from_min_size(origin + vec2(0.0, pos as f32 * ROW_H), vec2(width, ROW_H));
            if let Some(pos) = scroll_to.filter(|&pos| pos < count) {
                ui.scroll_to_rect(row_rect(pos), None);
            }

            // The empty part clears the selection and has a menu of its own.
            let background = Rect::from_min_size(origin, vec2(width, height));
            let bg = ui.interact(background, ui.id().with("list_background"), Sense::click());
            background_interactions(&bg, &menu, actions);

            let first = (viewport.min.y / ROW_H).floor().max(0.0) as usize;
            let last = (viewport.max.y / ROW_H).ceil().max(0.0) as usize;
            // The stripes go on below the last row, as in Finder.
            for row in (first..last).filter(|row| row % 2 == 1) {
                ui.painter().rect_filled(row_rect(row), 0.0, p.zebra);
            }

            for (pos, &idx) in view.iter().enumerate().take(last.min(count)).skip(first) {
                let e = &entries[idx];
                let rect = row_rect(pos);
                let is_selected = selected.contains(&idx);
                let resp = ui.interact(rect, ui.id().with(("row", idx)), Sense::click_and_drag());

                // Selected rows next to each other join into one block.
                let band = rect.shrink2(vec2(6.0, 0.0));
                if is_selected {
                    let above = pos > 0 && selected.contains(&view[pos - 1]);
                    let below = pos + 1 < count && selected.contains(&view[pos + 1]);
                    let round = |yes: bool| if yes { 6 } else { 0 };
                    let corners = CornerRadius { nw: round(!above), ne: round(!above), sw: round(!below), se: round(!below) };
                    ui.painter().rect_filled(band, corners, sel_fill);
                } else if resp.hovered() {
                    ui.painter().rect_filled(band, 6.0, p.hover);
                }
                let (fg, muted) = if is_selected { (sel_text, sel_text.gamma_multiply(0.82)) } else { (p.fg, p.muted) };
                let y = rect.center().y;

                // Name: the triangle of a folder, its icon, its name.
                let (name_left, name_right) = edges[0];
                let mut x = name_left + e.depth as f32 * INDENT;
                let mut toggled = false;
                if e.is_dir && !searching {
                    let open = expanded.contains(&e.path);
                    let triangle = Rect::from_center_size(pos2(x + 7.0, y), vec2(16.0, ROW_H));
                    let hit = ui.interact(triangle, ui.id().with(("disclose", idx)), Sense::click());
                    let symbol = if open { glyph::CHEVRON_DOWN } else { glyph::CHEVRON_RIGHT };
                    theme::paint_icon(ui.painter(), triangle.center(), symbol, 8.0, if hit.hovered() { fg } else { muted });
                    toggled = hit.clicked();
                }
                x += 16.0;
                let icon = Rect::from_center_size(pos2(x + 8.0, y), vec2(16.0, 16.0));
                if e.is_dir {
                    let folder = Rect::from_center_size(icon.center(), vec2(16.0, 13.0));
                    theme::tinted_folder(ui.painter(), folder, p.accent_fill, p.dark, None);
                } else {
                    match icons.get(&e.icon_key, &e.path, icons::ICON_PX, Fetch::Icon) {
                        Some(texture) => {
                            let sized = egui::load::SizedTexture::new(texture.id(), [16.0, 16.0]);
                            egui::Image::new(sized).paint_at(ui, icon);
                        }
                        None => theme::paint_icon(ui.painter(), icon.center(), glyph::DOCUMENT, 13.0, muted),
                    }
                }
                x += 22.0;
                match rename.as_mut().filter(|r| r.idx == idx) {
                    Some(r) => {
                        let field = Rect::from_min_max(pos2(x - 4.0, rect.min.y + 1.0), pos2(name_right, rect.max.y - 1.0));
                        ui.scope_builder(egui::UiBuilder::new().max_rect(field), |ui| {
                            rename_box(ui, r, e.is_dir, field.width(), actions);
                        });
                    }
                    None => {
                        let color = if e.hidden && !is_selected { muted } else { fg };
                        let name = theme::text_left(ui.painter(), x, y, &e.name, theme::body(13.0), color, name_right - x - 4.0);
                        // In search results: where it was found.
                        let room = name_right - name.max.x - 12.0;
                        if !e.found_in.is_empty() && room > 30.0 {
                            theme::text_left(ui.painter(), name.max.x + 8.0, y, &e.found_in, theme::body(11.0), muted, room);
                        }
                    }
                }

                let small = theme::body(12.0);
                if shown[1] {
                    let (a, b) = edges[1];
                    theme::text_left(ui.painter(), a + 6.0, y, &e.modified_text, small.clone(), muted, b - a - 12.0);
                }
                if shown[2] {
                    let (a, b) = edges[2];
                    let size = if e.is_dir && e.size_text.is_empty() { "--" } else { e.size_text.as_str() };
                    theme::text_right(ui.painter(), b - 6.0, y, size, small.clone(), muted, b - a - 12.0);
                }
                if shown[3] {
                    let (a, b) = edges[3];
                    theme::text_left(ui.painter(), a + 6.0, y, &e.type_text, small, muted, b - a - 12.0);
                }

                entry_interactions(&resp, e, idx, pos, is_selected, mods, &menu, actions, zones);
                if toggled {
                    actions.push(Action::ToggleFolder(idx));
                }
            }
        });
    }

    /// Column titles: click one to sort by it (again to reverse); drag the
    /// gap between two to share the width differently.
    fn list_header(
        &mut self,
        ui: &mut egui::Ui,
        p: &Palette,
        full: Rect,
        shown: [bool; 4],
        edges: [(f32, f32); 4],
        actions: &mut Vec<Action>,
    ) {
        let (header, _) = ui.allocate_exact_size(vec2(full.width(), HEADER_H), Sense::hover());
        ui.painter().hline(header.x_range(), header.max.y - 0.5, Stroke::new(1.0, p.line));
        let (sort_key, sort_asc) = self.tab.sort;
        let font = theme::body(11.5);
        for c in (0..4).filter(|&c| shown[c]) {
            let (a, b) = edges[c];
            let cell = Rect::from_x_y_ranges(a..=b, header.y_range());
            let resp = ui.interact(cell, ui.id().with(("column", c)), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(cell.shrink2(vec2(1.0, 3.0)), 4.0, p.hover);
            }
            let sorted = sort_key == KEYS[c];
            let color = if sorted { p.fg } else { p.muted };
            let y = cell.center().y;
            let arrow = if sort_asc { glyph::CHEVRON_UP } else { glyph::CHEVRON_DOWN };
            // Size lines up on the right, like its numbers.
            if c == 2 {
                let label = theme::elided(ui.painter(), LABELS[c], font.clone(), color, b - a - 24.0);
                let left = b - 6.0 - label.size().x;
                ui.painter().galley(pos2(left, y - label.size().y / 2.0), label, color);
                if sorted {
                    theme::paint_icon(ui.painter(), pos2(left - 9.0, y), arrow, 7.0, p.muted);
                }
            } else {
                let indent = if c == 0 { 22.0 } else { 6.0 };
                let label = theme::text_left(ui.painter(), a + indent, y, LABELS[c], font.clone(), color, b - a - indent - 18.0);
                if sorted {
                    theme::paint_icon(ui.painter(), pos2(label.max.x + 9.0, y), arrow, 7.0, p.muted);
                }
            }
            if c > 0 {
                ui.painter().vline(a, header.y_range().shrink(7.0), Stroke::new(1.0, p.line));
            }
            if resp.clicked() {
                actions.push(Action::SortBy(KEYS[c]));
            }
        }

        let order: Vec<usize> = (0..4).filter(|&c| shown[c]).collect();
        let total: f32 = order.iter().map(|&c| self.columns[c]).sum();
        let inner = (full.width() - 2.0 * PAD).max(1.0);
        for pair in order.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let handle = Rect::from_center_size(pos2(edges[a].1, header.center().y), vec2(8.0, HEADER_H));
            let resp = ui.interact(handle, ui.id().with(("column_edge", a)), Sense::drag());
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if resp.dragged() {
                let delta = resp.drag_delta().x / inner * total;
                let least = 0.07 * total;
                let (wa, wb) = (self.columns[a] + delta, self.columns[b] - delta);
                if wa >= least && wb >= least {
                    self.columns[a] = wa;
                    self.columns[b] = wb;
                }
            }
        }
    }

    /// The same folder as large tiles: thumbnails where Windows can make
    /// them, the file's icon otherwise, and folders drawn in the accent.
    pub(crate) fn file_grid(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let p = Palette::of(ui);
        if let Some(err) = &self.tab.error {
            ui.colored_label(p.warn, format!("Can't read this folder: {err}"));
        }
        const CELL: egui::Vec2 = egui::vec2(112.0, 122.0);
        const PICTURE: f32 = 72.0;

        let mods = ui.input(|i| i.modifiers);
        let cols = (((ui.available_width() - 2.0 * PAD) / CELL.x).floor() as usize).max(1);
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
        let in_use = ui.input(|i| i.focused) && (self.pane2.is_none() || self.in_right == self.focus_right);
        let (sel_fill, sel_text) = if in_use { (p.accent_fill, p.on_accent) } else { (p.sel_inactive, p.fg) };
        let entries = &self.tab.entries;
        let view = &self.tab.view;
        let selected = &self.tab.selected;
        let rename = &mut self.tab.rename;
        let icons = &mut self.icons;
        let zones = &mut self.drop_zones;

        area.show_viewport(ui, |ui, viewport| {
            // Reserve the full height, but only build the tiles in view.
            ui.set_height(rows as f32 * CELL.y + 2.0 * PAD);
            ui.set_width(ui.available_width());
            let origin = ui.max_rect().min + vec2(PAD, PAD);
            let cell_rect = |pos: usize| {
                let (row, col) = (pos / cols, pos % cols);
                Rect::from_min_size(origin + vec2(col as f32 * CELL.x, row as f32 * CELL.y), CELL)
            };
            if let Some(pos) = scroll_to.filter(|&pos| pos < count) {
                ui.scroll_to_rect(cell_rect(pos), None);
            }

            let bg = ui.interact(
                viewport.translate(ui.max_rect().min.to_vec2()),
                ui.id().with("grid_background"),
                Sense::click(),
            );
            background_interactions(&bg, &menu, actions);

            let first_row = ((viewport.min.y - PAD) / CELL.y).floor().max(0.0) as usize;
            let last_row = (((viewport.max.y - PAD) / CELL.y).ceil().max(0.0) as usize).min(rows);
            for (pos, &idx) in view.iter().enumerate().take((last_row * cols).min(count)).skip(first_row * cols) {
                let e = &entries[idx];
                let is_selected = selected.contains(&idx);
                let rect = cell_rect(pos);
                let resp = ui.interact(rect, ui.id().with(("cell", idx)), Sense::click_and_drag());

                let picture_box = Rect::from_center_size(rect.center_top() + vec2(0.0, 8.0 + PICTURE / 2.0), egui::Vec2::splat(PICTURE));
                if is_selected {
                    ui.painter().rect_filled(picture_box.expand(6.0), 8.0, p.sidesel);
                } else if resp.hovered() {
                    ui.painter().rect_filled(picture_box.expand(6.0), 8.0, p.hover);
                }
                if e.is_dir {
                    let folder = Rect::from_center_size(picture_box.center(), vec2(64.0, 52.0));
                    theme::tinted_folder(ui.painter(), folder, p.accent_fill, p.dark, None);
                } else {
                    match icons.get(&e.thumb_key, &e.path, icons::THUMB_PX, Fetch::Thumbnail) {
                        Some(picture) => {
                            let size = picture.size_vec2();
                            let fit = size * (PICTURE / size.x.max(size.y)).min(1.0);
                            let sized = egui::load::SizedTexture::new(picture.id(), fit);
                            egui::Image::new(sized).paint_at(ui, Rect::from_center_size(picture_box.center(), fit));
                        }
                        None => {
                            let sheet = Rect::from_center_size(picture_box.center(), vec2(46.0, 58.0));
                            theme::page(ui.painter(), sheet, &p, true);
                        }
                    }
                }

                // The name: up to two lines, centred; a selected one sits in
                // an accent pill.
                let top = picture_box.max.y + 10.0;
                match rename.as_mut().filter(|r| r.idx == idx) {
                    Some(r) => {
                        let field = Rect::from_min_max(pos2(rect.min.x + 4.0, top - 2.0), pos2(rect.max.x - 4.0, top + 20.0));
                        ui.scope_builder(egui::UiBuilder::new().max_rect(field), |ui| {
                            rename_box(ui, r, e.is_dir, field.width(), actions);
                        });
                    }
                    None => {
                        let color = if is_selected { sel_text } else if e.hidden { p.muted } else { p.fg };
                        let mut job = egui::text::LayoutJob::simple(e.name.clone(), theme::body(12.0), color, CELL.x - 14.0);
                        job.wrap.max_rows = 2;
                        job.wrap.break_anywhere = true;
                        job.wrap.overflow_character = Some('…');
                        job.halign = egui::Align::Center;
                        let galley = ui.painter().layout_job(job);
                        let bounds = galley.rect;
                        let pos = pos2(rect.center().x - bounds.center().x, top - bounds.min.y);
                        if is_selected {
                            let pill = bounds.translate(pos.to_vec2()).expand2(vec2(5.0, 1.0));
                            ui.painter().rect_filled(pill, 4.0, sel_fill);
                        }
                        ui.painter().galley(pos, galley, color);
                    }
                }

                let resp = if e.name.chars().count() > 26 { resp.on_hover_text(&e.name) } else { resp };
                entry_interactions(&resp, e, idx, pos, is_selected, mods, &menu, actions, zones);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_share_the_width_and_give_way_when_narrow() {
        let edges = column_edges(0.0, 1020.0, &DEFAULT_COLUMNS, shown_columns(1020.0));
        assert_eq!(edges[0].0, PAD);
        assert!((edges[3].1 - (1020.0 - PAD)).abs() < 0.01, "the last column ends at the right padding");
        for c in 1..4 {
            assert!((edges[c].0 - edges[c - 1].1).abs() < 0.01, "columns touch");
        }
        let narrow = shown_columns(350.0);
        assert_eq!(narrow, [true, false, true, false]);
        let edges = column_edges(0.0, 350.0, &DEFAULT_COLUMNS, narrow);
        assert_eq!(edges[1].0, edges[1].1, "a hidden column takes no room");
    }
}
