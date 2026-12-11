// The app's own pages besides Home: the Recycle Bin, as a list with what
// can be done to it on a bar above, and the computers and shared folders
// found on the local network, as tiles. Each fills the pane like a folder.

use std::path::{Path, PathBuf};

use eframe::egui::{self, CornerRadius, Rect, Sense, Stroke, pos2, vec2};

use crate::{
    App, Page, TrashBin,
    actions::Action,
    fsops::BinItem,
    home, icons,
    list::{self, HEADER_H, PAD, ROW_H},
    shell::Fetch,
    theme::{self, Palette, Tone, glyph},
    util,
};

/// The Recycle Bin's columns, in order.
pub(crate) const BIN_LABELS: [&str; 4] = ["Name", "Original Location", "Date Deleted", "Size"];
/// Share of the width for each.
const BIN_SHARES: [f32; 4] = [0.34, 0.36, 0.18, 0.12];
const BAR_H: f32 = 46.0;
/// Where names start in the Name column (after the icon); its title too.
const NAME_INDENT: f32 = 28.0;

/// Which columns fit in this width: Name always, then Size, the date and
/// where it came from.
fn bin_columns(width: f32) -> [bool; 4] {
    [true, width >= 560.0, width >= 380.0, width >= 300.0]
}

/// Put the bin in the order its `sort` asks for.
pub(crate) fn sort_bin(bin: &mut TrashBin) {
    let name = |b: &BinItem| b.item.name.to_string_lossy().to_lowercase();
    match bin.sort.0 {
        0 => bin.items.sort_by_cached_key(name),
        1 => bin.items.sort_by_cached_key(|b| (b.item.original_parent.to_string_lossy().to_lowercase(), name(b))),
        2 => bin.items.sort_by_key(|b| b.item.time_deleted),
        // Folders (counted in items) apart from files (counted in bytes).
        _ => bin.items.sort_by_key(|b| (!b.is_dir, b.size)),
    }
    if !bin.sort.1 {
        bin.items.reverse();
    }
}

/// A click on row `row` (in the current order): picks it alone, with Ctrl
/// adds or removes it, with Shift picks the run from the last click. A row
/// past the end clears the selection.
pub(crate) fn click_bin_row(bin: &mut TrashBin, row: usize, mods: egui::Modifiers) {
    let Some(id) = bin.items.get(row).map(|b| b.item.id.clone()) else {
        bin.selected.clear();
        bin.anchor = None;
        return;
    };
    match bin.anchor.filter(|_| mods.shift) {
        Some(anchor) => {
            let anchor = anchor.min(bin.items.len() - 1);
            if !mods.command {
                bin.selected.clear();
            }
            let (from, to) = (anchor.min(row), anchor.max(row));
            bin.selected.extend(bin.items[from..=to].iter().map(|b| b.item.id.clone()));
        }
        None if mods.command => {
            if !bin.selected.remove(&id) {
                bin.selected.insert(id);
            }
            bin.anchor = Some(row);
        }
        None => {
            bin.selected.clear();
            bin.selected.insert(id);
            bin.anchor = Some(row);
        }
    }
}

/// The text a Recycle Bin item shows under Size.
fn bin_size(b: &BinItem) -> String {
    match (b.is_dir, b.size) {
        (_, None) => "--".to_owned(),
        (true, Some(1)) => "1 item".to_owned(),
        (true, Some(n)) => format!("{} items", util::grouped(n)),
        (false, Some(bytes)) => util::human_size(bytes),
    }
}

impl App {
    /// What a page holds, in a few words (under its title and in the status bar).
    pub(crate) fn page_summary(&self) -> String {
        match self.tab.page {
            Page::Bin => match &self.trash {
                Some(bin) if bin.loading && bin.items.is_empty() => "Loading…".to_owned(),
                Some(bin) if bin.items.is_empty() => "Empty".to_owned(),
                Some(bin) => {
                    let total = bin.items.len();
                    match bin.selected.len() {
                        0 if total == 1 => "1 item".to_owned(),
                        0 => format!("{} items", util::grouped(total as u64)),
                        picked => format!("{} of {} selected", util::grouped(picked as u64), util::grouped(total as u64)),
                    }
                }
                None => String::new(),
            },
            Page::Network => match self.network.as_ref().and_then(|net| net.servers.as_ref()) {
                None => "Looking for computers…".to_owned(),
                Some(found) if found.is_empty() => "None found".to_owned(),
                Some(found) if found.len() == 1 => "1 computer".to_owned(),
                Some(found) => format!("{} computers", found.len()),
            },
            Page::Home | Page::Folder => String::new(),
        }
    }

    /// The Recycle Bin: a bar with Put Back, Delete Forever and Empty, then
    /// the list of what is in it, newest first unless sorted otherwise.
    pub(crate) fn bin_page(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let p = Palette::of(ui);
        let Some(bin) = &self.trash else { return };
        let full = ui.available_rect_before_wrap();
        let idle = !bin.loading;
        let picked = bin.selected.len();

        let (bar, _) = ui.allocate_exact_size(vec2(full.width(), BAR_H), Sense::hover());
        ui.painter().hline(bar.x_range(), bar.max.y - 0.5, Stroke::new(1.0, p.line));
        let y = bar.center().y;
        let buttons = [
            ("Put Back", picked > 0 && idle, Action::TrashRestore),
            ("Delete Forever…", picked > 0 && idle, Action::TrashAsk(false)),
            ("Empty Bin…", !bin.items.is_empty() && idle, Action::TrashAsk(true)),
        ];
        let mut right = bar.max.x - PAD - 6.0;
        for (n, (label, enabled, action)) in buttons.into_iter().enumerate().rev() {
            let width = theme::push_button_width(ui.painter(), label);
            let rect = Rect::from_min_max(pos2(right - width, y - 14.0), pos2(right, y + 14.0));
            right = rect.min.x - 8.0;
            if theme::push_button(ui, rect, ui.id().with(("bin_bar", n)), label, Tone::Plain, enabled).clicked() {
                actions.push(action);
            }
        }
        let left = bar.min.x + PAD + 6.0;
        let note = "Deleted items stay here until the bin is emptied.";
        theme::text_left(ui.painter(), left, y, note, theme::body(12.0), p.muted, right - left - 12.0);

        let full = ui.available_rect_before_wrap();
        let shown = bin_columns(full.width());
        let edges = list::column_edges(full.min.x, full.width(), &BIN_SHARES, shown);
        if let Some(column) = bin_header(ui, &p, full.width(), shown, edges, bin.sort) {
            actions.push(Action::TrashSort(column));
        }

        if bin.items.is_empty() {
            let rest = ui.available_rect_before_wrap();
            let (rest, bg) = ui.allocate_exact_size(rest.size(), Sense::click());
            let c = rest.center() - vec2(0.0, 30.0);
            if idle {
                theme::paint_icon(ui.painter(), c, glyph::DELETE, 44.0, p.muted.gamma_multiply(0.6));
                theme::text_center(ui.painter(), c.x, c.y + 44.0, "The Recycle Bin is empty", theme::semibold(14.0), p.fg, rest.width());
            } else {
                egui::Spinner::new().size(18.0).color(p.muted).paint_at(ui, Rect::from_center_size(c, vec2(18.0, 18.0)));
            }
            bg.context_menu(|ui| {
                theme::menu_look(ui);
                if theme::menu_item(ui, "Refresh  (F5)", true) {
                    actions.push(Action::Refresh);
                    ui.close();
                }
            });
            return;
        }

        let in_use = ui.input(|i| i.focused) && (self.pane2.is_none() || self.in_right == self.focus_right);
        let (sel_fill, sel_text) = if in_use { (p.accent_fill, p.on_accent) } else { (p.sel_inactive, p.fg) };
        let mods = ui.input(|i| i.modifiers);
        let icons = &mut self.icons;
        let items = &bin.items;
        let selected = &bin.selected;

        egui::ScrollArea::vertical().id_salt(("bin", self.tab.id)).auto_shrink(false).show_viewport(ui, |ui, viewport| {
            let count = items.len();
            let height = (count as f32 * ROW_H).max(viewport.height());
            ui.set_height(height);
            ui.set_width(ui.available_width());
            let origin = ui.max_rect().min;
            let width = ui.max_rect().width();
            let row_rect = |pos: usize| Rect::from_min_size(origin + vec2(0.0, pos as f32 * ROW_H), vec2(width, ROW_H));

            let background = ui.interact(Rect::from_min_size(origin, vec2(width, height)), ui.id().with("bin_bg"), Sense::click());
            if background.clicked() {
                actions.push(Action::TrashClick(usize::MAX, egui::Modifiers::NONE));
            }
            background.context_menu(|ui| {
                theme::menu_look(ui);
                if theme::menu_item(ui, "Empty Recycle Bin…", idle) {
                    actions.push(Action::TrashAsk(true));
                    ui.close();
                }
                if theme::menu_item(ui, "Refresh  (F5)", true) {
                    actions.push(Action::Refresh);
                    ui.close();
                }
            });

            let first = (viewport.min.y / ROW_H).floor().max(0.0) as usize;
            let last = (viewport.max.y / ROW_H).ceil().max(0.0) as usize;
            for row in (first..last).filter(|row| row % 2 == 1) {
                ui.painter().rect_filled(row_rect(row), 0.0, p.zebra);
            }
            let is_picked = |pos: usize| items.get(pos).is_some_and(|b| selected.contains(&b.item.id));

            for (pos, b) in items.iter().enumerate().take(last.min(count)).skip(first) {
                let rect = row_rect(pos);
                let picked_here = is_picked(pos);
                let resp = ui.interact(rect, ui.id().with(("bin_row", pos)), Sense::click());
                let band = rect.shrink2(vec2(6.0, 0.0));
                if picked_here {
                    let (above, below) = (pos > 0 && is_picked(pos - 1), is_picked(pos + 1));
                    let round = |yes: bool| if yes { 6 } else { 0 };
                    let corners = CornerRadius { nw: round(!above), ne: round(!above), sw: round(!below), se: round(!below) };
                    ui.painter().rect_filled(band, corners, sel_fill);
                } else if resp.hovered() {
                    ui.painter().rect_filled(band, 6.0, p.hover);
                }
                let (fg, muted) = if picked_here { (sel_text, sel_text.gamma_multiply(0.82)) } else { (p.fg, p.muted) };
                let y = rect.center().y;

                let (a, b_edge) = edges[0];
                let icon = Rect::from_center_size(pos2(a + 14.0, y), vec2(16.0, 16.0));
                if b.is_dir {
                    let folder = Rect::from_center_size(icon.center(), vec2(16.0, 13.0));
                    theme::tinted_folder(ui.painter(), folder, p.accent_fill, p.dark, None);
                } else {
                    match icons.get(&b.icon_key, Path::new(&b.item.id), icons::ICON_PX, Fetch::Icon) {
                        Some(texture) => {
                            egui::Image::new(egui::load::SizedTexture::new(texture.id(), [16.0, 16.0])).paint_at(ui, icon);
                        }
                        None => theme::paint_icon(ui.painter(), icon.center(), glyph::DOCUMENT, 13.0, muted),
                    }
                }
                let x = a + NAME_INDENT;
                let name = b.item.name.to_string_lossy();
                theme::text_left(ui.painter(), x, y, &name, theme::body(13.0), fg, b_edge - x - 4.0);

                let small = theme::body(12.0);
                if shown[1] {
                    let (a, e) = edges[1];
                    let from = b.item.original_parent.display().to_string();
                    theme::text_left(ui.painter(), a + 6.0, y, &from, small.clone(), muted, e - a - 12.0);
                }
                if shown[2] {
                    let (a, e) = edges[2];
                    theme::text_left(ui.painter(), a + 6.0, y, &b.deleted_text, small.clone(), muted, e - a - 12.0);
                }
                if shown[3] {
                    let (a, e) = edges[3];
                    theme::text_right(ui.painter(), e - 6.0, y, &bin_size(b), small, muted, e - a - 12.0);
                }

                if resp.clicked() {
                    actions.push(Action::TrashClick(pos, mods));
                }
                if resp.secondary_clicked() && !picked_here {
                    actions.push(Action::TrashClick(pos, egui::Modifiers::NONE));
                }
                resp.context_menu(|ui| {
                    theme::menu_look(ui);
                    if theme::menu_item(ui, "Put Back", idle) {
                        actions.push(Action::TrashRestore);
                        ui.close();
                    }
                    if theme::menu_item(ui, "Delete Forever…  (Del)", idle) {
                        actions.push(Action::TrashAsk(false));
                        ui.close();
                    }
                });
                resp.on_hover_text(b.item.original_parent.join(&b.item.name).display().to_string());
            }
        });
    }

    /// The Network page: the computers found as tiles; a click on one shows
    /// the folders it shares underneath, and a click on a share opens it.
    pub(crate) fn network_page(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let p = Palette::of(ui);
        let Some(net) = &self.network else { return };
        egui::ScrollArea::vertical().id_salt(("network", self.tab.id)).auto_shrink(false).show(ui, |ui| {
            let margin = home::MARGIN as i8;
            egui::Frame::new().inner_margin(egui::Margin { left: margin, right: margin, top: 0, bottom: 24 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                home::heading(ui, &p, "Computers", true);
                match &net.servers {
                    None => waiting(ui, &p, "Looking for computers… this can take a while."),
                    Some(found) if found.is_empty() => {
                        home::empty_note(ui, &p, "No computers found. Network discovery may be turned off in Windows.");
                    }
                    Some(found) => {
                        home::grid_at_most(ui, found.len(), 104.0, 12.0, 100.0, 64, |ui, i, cell| {
                            let server = &found[i];
                            let open = net.open_server.as_deref() == Some(server.as_str());
                            let resp = ui.interact(cell, ui.id().with(("server", i)), Sense::click());
                            if open {
                                ui.painter().rect_filled(cell, 8.0, p.sidesel);
                            } else if resp.hovered() {
                                ui.painter().rect_filled(cell, 8.0, p.hover);
                            }
                            let screen = Rect::from_center_size(pos2(cell.center().x, cell.min.y + 36.0), vec2(56.0, 40.0));
                            computer(ui.painter(), screen, &p);
                            let name = server.trim_start_matches('\\');
                            theme::text_center(ui.painter(), cell.center().x, cell.min.y + 78.0, name, theme::body(13.0), p.fg, cell.width() - 8.0);
                            if resp.clicked() {
                                actions.push(Action::OpenServer(server.clone()));
                            }
                            resp.on_hover_text(format!("\\\\{name}"));
                        });
                    }
                }

                if let Some(server) = &net.open_server {
                    let name = server.trim_start_matches('\\');
                    home::heading(ui, &p, &format!("Shared on {name}"), false);
                    match &net.shares {
                        None => waiting(ui, &p, &format!("Asking {name} what it shares…")),
                        Some(shares) if shares.is_empty() => home::empty_note(ui, &p, "No shared folders visible."),
                        Some(shares) => {
                            home::grid_at_most(ui, shares.len(), 96.0, 12.0, 96.0, 64, |ui, i, cell| {
                                let path = PathBuf::from(&shares[i]);
                                let resp = ui.interact(cell, ui.id().with(("share", i)), Sense::click());
                                if resp.hovered() {
                                    ui.painter().rect_filled(cell, 8.0, p.hover);
                                }
                                let folder = Rect::from_center_size(pos2(cell.center().x, cell.min.y + 34.0), vec2(60.0, 48.0));
                                theme::tinted_folder(ui.painter(), folder, p.accent_fill, p.dark, Some(glyph::NETWORK));
                                let label = shares[i].rsplit('\\').find(|part| !part.is_empty()).unwrap_or(&shares[i]);
                                theme::text_center(ui.painter(), cell.center().x, folder.max.y + 14.0, label, theme::body(13.0), p.fg, cell.width() - 8.0);
                                if resp.clicked() {
                                    actions.push(Action::Go(path.clone()));
                                }
                                if resp.middle_clicked() {
                                    actions.push(Action::BackgroundTab(path.clone()));
                                }
                                resp.on_hover_text(&shares[i]);
                            });
                        }
                    }
                }
                ui.add_space(22.0);
                home::empty_note(ui, &p, "You can also type a path such as \\\\server\\share in the address bar.");
            });
        });
    }
}

/// A spinner and what is being waited for.
fn waiting(ui: &mut egui::Ui, p: &Palette, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    let spot = Rect::from_center_size(pos2(rect.min.x + 7.0, rect.center().y), vec2(13.0, 13.0));
    egui::Spinner::new().size(13.0).color(p.muted).paint_at(ui, spot);
    theme::text_left(ui.painter(), rect.min.x + 22.0, rect.center().y, text, theme::body(12.0), p.muted, rect.width() - 22.0);
}

/// A computer as a little monitor on a stand, in the accent's tints.
fn computer(painter: &egui::Painter, screen: Rect, p: &Palette) {
    let frame = theme::mix(p.accent_fill, egui::Color32::WHITE, if p.dark { 0.3 } else { 0.4 });
    let glass = theme::mix(p.accent_fill, egui::Color32::WHITE, if p.dark { 0.55 } else { 0.7 });
    painter.rect_filled(screen, 5.0, frame);
    painter.rect_filled(screen.shrink(3.5), 2.5, glass);
    let neck = Rect::from_min_size(pos2(screen.center().x - 4.0, screen.max.y), vec2(8.0, 5.0));
    painter.rect_filled(neck, 0.0, frame);
    let foot = Rect::from_center_size(pos2(screen.center().x, neck.max.y + 1.5), vec2(24.0, 3.0));
    painter.rect_filled(foot, 1.5, frame);
}

/// The column titles of the bin. Returns the one clicked.
fn bin_header(ui: &mut egui::Ui, p: &Palette, width: f32, shown: [bool; 4], edges: [(f32, f32); 4], sort: (usize, bool)) -> Option<usize> {
    let (header, _) = ui.allocate_exact_size(vec2(width, HEADER_H), Sense::hover());
    ui.painter().hline(header.x_range(), header.max.y - 0.5, Stroke::new(1.0, p.line));
    let font = theme::body(11.5);
    let mut clicked = None;
    for c in (0..4).filter(|&c| shown[c]) {
        let (a, b) = edges[c];
        let cell = Rect::from_x_y_ranges(a..=b, header.y_range());
        let resp = ui.interact(cell, ui.id().with(("bin_column", c)), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(cell.shrink2(vec2(1.0, 3.0)), 4.0, p.hover);
        }
        let sorted = sort.0 == c;
        let color = if sorted { p.fg } else { p.muted };
        let y = cell.center().y;
        let arrow = if sort.1 { glyph::CHEVRON_UP } else { glyph::CHEVRON_DOWN };
        if c == 3 {
            let label = theme::elided(ui.painter(), BIN_LABELS[c], font.clone(), color, b - a - 24.0);
            let left = b - 6.0 - label.size().x;
            ui.painter().galley(pos2(left, y - label.size().y / 2.0), label, color);
            if sorted {
                theme::paint_icon(ui.painter(), pos2(left - 9.0, y), arrow, 7.0, p.muted);
            }
        } else {
            let indent = if c == 0 { NAME_INDENT } else { 6.0 };
            let label = theme::text_left(ui.painter(), a + indent, y, BIN_LABELS[c], font.clone(), color, b - a - indent - 18.0);
            if sorted {
                theme::paint_icon(ui.painter(), pos2(label.max.x + 9.0, y), arrow, 7.0, p.muted);
            }
        }
        if c > 0 {
            ui.painter().vline(a, header.y_range().shrink(7.0), Stroke::new(1.0, p.line));
        }
        if resp.clicked() {
            clicked = Some(c);
        }
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashSet, ffi::OsString};

    fn bin(names: &[&str]) -> TrashBin {
        let items = names
            .iter()
            .enumerate()
            .map(|(n, name)| BinItem {
                item: trash::TrashItem {
                    id: OsString::from(format!("id{n}")),
                    name: OsString::from(name),
                    original_parent: PathBuf::from(r"C:\old"),
                    time_deleted: n as i64,
                },
                is_dir: false,
                size: Some(10 * n as u64),
                deleted_text: String::new(),
                icon_key: String::new(),
            })
            .collect();
        TrashBin { items, selected: HashSet::new(), anchor: None, sort: (2, false), loading: false, confirm: None }
    }

    fn picked(bin: &TrashBin) -> Vec<String> {
        let mut names: Vec<String> = bin
            .items
            .iter()
            .filter(|b| bin.selected.contains(&b.item.id))
            .map(|b| b.item.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn clicks_pick_like_in_a_folder() {
        let mut bin = bin(&["a", "b", "c", "d", "e"]);
        let (none, ctrl, shift) = (
            egui::Modifiers::NONE,
            egui::Modifiers { command: true, ctrl: true, ..Default::default() },
            egui::Modifiers { shift: true, ..Default::default() },
        );
        click_bin_row(&mut bin, 1, none);
        assert_eq!(picked(&bin), ["b"]);
        click_bin_row(&mut bin, 3, shift);
        assert_eq!(picked(&bin), ["b", "c", "d"]);
        click_bin_row(&mut bin, 0, ctrl);
        assert_eq!(picked(&bin), ["a", "b", "c", "d"]);
        click_bin_row(&mut bin, 2, ctrl);
        assert_eq!(picked(&bin), ["a", "b", "d"]);
        click_bin_row(&mut bin, usize::MAX, none);
        assert!(bin.selected.is_empty());
    }

    #[test]
    fn sorting_keeps_what_is_picked() {
        let mut bin = bin(&["delta", "alpha", "charlie", "bravo"]);
        click_bin_row(&mut bin, 0, egui::Modifiers::NONE); // "delta"
        bin.sort = (0, true);
        sort_bin(&mut bin);
        let order: Vec<_> = bin.items.iter().map(|b| b.item.name.to_string_lossy().into_owned()).collect();
        assert_eq!(order, ["alpha", "bravo", "charlie", "delta"]);
        assert_eq!(picked(&bin), ["delta"]);
        bin.sort = (2, false);
        sort_bin(&mut bin);
        assert_eq!(bin.items[0].item.name, "bravo", "newest first");
    }
}
