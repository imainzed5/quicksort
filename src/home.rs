// The Home page: the usual places as folders with their item counts, how
// full each drive is, the files changed lately as large icons, and the
// folders opened lately as chips. Its title and the date are in the
// toolbar, so the page starts straight with Favorites.

use eframe::egui::{self, Rect, Sense, pos2, vec2};

use crate::{
    App,
    actions::Action,
    icons,
    shell::Fetch,
    theme::{self, Palette, glyph},
    util,
    views::{drive_glyph, place_glyph},
};

/// Space on the left and right of the page.
pub(crate) const MARGIN: f32 = 28.0;

/// A section title. The first one sits a little closer to the top.
pub(crate) fn heading(ui: &mut egui::Ui, p: &Palette, title: &str, first: bool) {
    ui.add_space(if first { 22.0 } else { 26.0 });
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    theme::text_left(ui.painter(), rect.min.x, rect.center().y, title, theme::semibold(15.0), p.fg, rect.width());
    ui.add_space(10.0);
}

/// A quiet line of text where a section has nothing to show yet.
pub(crate) fn empty_note(ui: &mut egui::Ui, p: &Palette, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    theme::text_left(ui.painter(), rect.min.x, rect.center().y, text, theme::body(12.0), p.muted, rect.width());
}

/// How many columns at least `least` wide (with `gap` between them) fit in
/// `width`, at most `most`, and how wide each one then is.
fn columns(width: f32, least: f32, gap: f32, most: usize) -> (usize, f32) {
    let n = (((width + gap) / (least + gap)).floor() as usize).clamp(1, most.max(1));
    (n, (width - gap * (n - 1) as f32) / n as f32)
}

/// Lay out `count` cells of height `height` in rows of equal columns and
/// call `cell` with each one's index and rectangle. A few cells share out
/// the whole width.
fn grid(ui: &mut egui::Ui, count: usize, least: f32, gap: f32, height: f32, cell: impl FnMut(&mut egui::Ui, usize, Rect)) {
    grid_at_most(ui, count, least, gap, height, count, cell);
}

/// `grid`, but with at least `most` columns' room for each cell, so a
/// few cells keep their size instead of spreading across the width.
pub(crate) fn grid_at_most(
    ui: &mut egui::Ui,
    count: usize,
    least: f32,
    gap: f32,
    height: f32,
    most: usize,
    mut cell: impl FnMut(&mut egui::Ui, usize, Rect),
) {
    let width = ui.available_width();
    let (cols, col_w) = columns(width, least, gap, most.max(count.min(1)));
    for row in 0..count.div_ceil(cols) {
        if row > 0 {
            ui.add_space(gap);
        }
        let (band, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        for col in 0..cols {
            let i = row * cols + col;
            if i >= count {
                break;
            }
            let x = band.min.x + col as f32 * (col_w + gap);
            cell(ui, i, Rect::from_min_size(pos2(x, band.min.y), vec2(col_w, height)));
        }
    }
}

impl App {
    pub(crate) fn dashboard(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let p = Palette::of(ui);
        egui::ScrollArea::vertical().id_salt(("home", self.tab.id)).auto_shrink(false).show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin { left: MARGIN as i8, right: MARGIN as i8, top: 0, bottom: 24 })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.favorites(ui, &p, actions);
                    self.storage(ui, &p, actions);
                    self.recent_files(ui, &p, actions);
                    self.recent_folders(ui, &p, actions);
                });
        });
    }

    /// The usual places as tinted folders, each with what it holds.
    fn favorites(&mut self, ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
        heading(ui, p, "Favorites", true);
        let places = &self.places;
        let counts = &self.place_counts;
        grid(ui, places.len(), 96.0, 12.0, 104.0, |ui, i, cell| {
            let (name, path) = &places[i];
            let resp = ui.interact(cell, ui.id().with(("place", i)), Sense::click());
            let painter = ui.painter();
            if resp.hovered() {
                painter.rect_filled(cell, 8.0, p.hover);
            }
            let folder = Rect::from_center_size(pos2(cell.center().x, cell.min.y + 8.0 + 26.0), vec2(64.0, 52.0));
            theme::tinted_folder(painter, folder, p.accent_fill, p.dark, Some(place_glyph(i, name)));
            let x = cell.center().x;
            let room = cell.width() - 8.0;
            theme::text_center(painter, x, folder.max.y + 14.0, name, theme::body(13.0), p.fg, room);
            let detail = match counts.get(i) {
                Some(Some(1)) => "1 item".to_owned(),
                Some(Some(n)) => format!("{} items", util::grouped(*n as u64)),
                Some(None) => "Unavailable".to_owned(),
                None => String::new(),
            };
            theme::text_center(painter, x, folder.max.y + 31.0, &detail, theme::body(11.0), p.muted, room);
            if resp.clicked() {
                actions.push(Action::Go(path.clone()));
            }
            if resp.middle_clicked() {
                actions.push(Action::BackgroundTab(path.clone()));
            }
            resp.on_hover_text(path.display().to_string());
        });
    }

    /// One card per drive: its name and kind, a bar of how full it is
    /// (red, with a warning, past 90%) and the space left.
    fn storage(&mut self, ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
        heading(ui, p, "Storage", false);
        if self.drives.is_empty() {
            empty_note(ui, p, "Looking for drives…");
            return;
        }
        let drives = &self.drives;
        grid(ui, drives.len(), 230.0, 14.0, 104.0, |ui, i, card| {
            let drive = &drives[i];
            let resp = ui.interact(card, ui.id().with(("drive", i)), Sense::click());
            let painter = ui.painter();
            painter.rect_filled(card, 12.0, p.card);
            if resp.hovered() {
                painter.rect_filled(card, 12.0, p.hover);
            }
            let used = drive.used();
            let full = drive.total > 0 && used > 0.9;
            let tint = if full { p.warn } else { p.accent };
            let inner = card.shrink2(vec2(16.0, 14.0));

            let top = inner.min.y + 16.0;
            theme::paint_icon(painter, pos2(inner.min.x + 14.0, top), drive_glyph(drive.kind), 24.0, tint);
            let text_x = inner.min.x + 38.0;
            let room = inner.max.x - text_x;
            theme::text_left(painter, text_x, top - 8.0, &drive.display_name(), theme::semibold(13.0), p.fg, room);
            if full {
                theme::paint_icon(painter, pos2(text_x + 6.0, top + 9.0), glyph::WARNING, 11.0, p.warn);
                theme::text_left(painter, text_x + 16.0, top + 9.0, "Almost full", theme::body(12.0), p.warn, room - 16.0);
            } else {
                theme::text_left(painter, text_x, top + 9.0, drive.kind_text(), theme::body(12.0), p.muted, room);
            }

            let bar = Rect::from_min_size(pos2(inner.min.x, inner.min.y + 42.0), vec2(inner.width(), 8.0));
            painter.rect_filled(bar, 4.0, p.line);
            let summary = if drive.total > 0 {
                let filled = Rect::from_min_size(bar.min, vec2((bar.width() * used).max(8.0), bar.height()));
                painter.rect_filled(filled, 4.0, if full { p.warn } else { p.accent_fill });
                format!("{} available of {}", util::human_size(drive.free), util::human_size(drive.total))
            } else {
                "Size unknown".to_owned()
            };
            theme::text_left(painter, inner.min.x, bar.max.y + 18.0, &summary, theme::body(12.0), p.muted, inner.width());
            if resp.clicked() {
                actions.push(Action::Go(drive.path.clone()));
            }
        });
    }

    /// The files changed lately in Desktop, Documents and Downloads, as a
    /// gallery: their thumbnail where Windows can make one, a page if not.
    fn recent_files(&mut self, ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
        heading(ui, p, "Recent files", false);
        if self.recent_files.is_empty() {
            empty_note(ui, p, "Nothing changed lately in Desktop, Documents or Downloads.");
            return;
        }
        let files = &self.recent_files;
        let icons = &mut self.icons;
        grid(ui, files.len(), 110.0, 14.0, 134.0, |ui, i, cell| {
            let file = &files[i];
            let resp = ui.interact(cell, ui.id().with(("recent_file", i)), Sense::click());
            let tile = Rect::from_min_size(cell.min, vec2(cell.width(), 96.0));
            ui.painter().rect_filled(tile, 10.0, p.card);
            if resp.hovered() {
                ui.painter().rect_filled(tile, 10.0, p.hover);
            }
            // Large file icons, not thumbnails of the contents: asking Windows
            // for thumbnails loads its whole thumbnail machinery, about 5 MB,
            // for the page the app opens on. Grid view and the preview pane
            // still show real thumbnails when they are asked for.
            let ext = file.path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            let key = format!("big-{}", icons::icon_key(false, &ext, &file.path));
            match icons.get(&key, &file.path, icons::BIG_ICON_PX, Fetch::Icon) {
                Some(picture) => {
                    let size = picture.size_vec2().min(vec2(56.0, 56.0));
                    let sized = egui::load::SizedTexture::new(picture.id(), size);
                    egui::Image::new(sized).paint_at(ui, Rect::from_center_size(tile.center(), size));
                }
                None => theme::page(ui.painter(), Rect::from_center_size(tile.center(), vec2(52.0, 68.0)), p, true),
            }
            let x = cell.center().x;
            let room = cell.width() - 4.0;
            theme::text_center(ui.painter(), x, tile.max.y + 15.0, &file.name, theme::body(12.0), p.fg, room);
            let when = util::time_ago(file.modified);
            theme::text_center(ui.painter(), x, tile.max.y + 31.0, &when, theme::body(11.0), p.muted, room);
            if resp.clicked() {
                actions.push(Action::Go(file.path.clone()));
            }
            resp.on_hover_text(format!("{}\n{}", file.path.display(), util::human_size(file.size)));
        });
    }

    /// The folders opened lately, as chips that wrap onto more lines.
    fn recent_folders(&mut self, ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
        heading(ui, p, "Recent folders", false);
        if self.recent_dirs.is_empty() {
            empty_note(ui, p, "Folders you open will show up here.");
            return;
        }
        const H: f32 = 30.0;
        const GAP: f32 = 8.0;
        let width = ui.available_width();
        let font = theme::body(13.0);
        // Measure first, then place the chips line by line.
        let chips: Vec<(String, f32)> = self
            .recent_dirs
            .iter()
            .map(|dir| {
                let name = dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned());
                let text = theme::elided(ui.painter(), &name, font.clone(), p.fg, 220.0).size().x;
                (name, (12.0 + 16.0 + 6.0 + text + 14.0).min(width))
            })
            .collect();
        let mut lines: Vec<Vec<usize>> = vec![Vec::new()];
        let mut x = 0.0;
        for (i, (_, w)) in chips.iter().enumerate() {
            if x > 0.0 && x + w > width {
                lines.push(Vec::new());
                x = 0.0;
            }
            lines.last_mut().unwrap().push(i);
            x += w + GAP;
        }
        for (n, line) in lines.iter().enumerate() {
            if n > 0 {
                ui.add_space(GAP);
            }
            let (band, _) = ui.allocate_exact_size(vec2(width, H), Sense::hover());
            let mut x = band.min.x;
            for &i in line {
                let (name, w) = &chips[i];
                let dir = &self.recent_dirs[i];
                let chip = Rect::from_min_size(pos2(x, band.min.y), vec2(*w, H));
                x += w + GAP;
                let resp = ui.interact(chip, ui.id().with(("recent_dir", i)), Sense::click());
                let painter = ui.painter();
                painter.rect_filled(chip, H / 2.0, p.card);
                if resp.hovered() {
                    painter.rect_filled(chip, H / 2.0, p.hover);
                }
                let folder = Rect::from_center_size(pos2(chip.min.x + 12.0 + 8.0, chip.center().y), vec2(16.0, 13.0));
                theme::tinted_folder(painter, folder, p.accent_fill, p.dark, None);
                let text_x = folder.max.x + 6.0;
                theme::text_left(painter, text_x, chip.center().y, name, font.clone(), p.fg, chip.max.x - text_x - 12.0);
                if resp.clicked() {
                    actions.push(Action::Go(dir.clone()));
                }
                if resp.middle_clicked() {
                    actions.push(Action::BackgroundTab(dir.clone()));
                }
                resp.on_hover_text(dir.display().to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_fill_the_width_without_going_under_their_least_width() {
        let (n, w) = columns(1000.0, 96.0, 12.0, 7);
        assert_eq!(n, 7, "no more columns than cells");
        assert!((w * 7.0 + 12.0 * 6.0 - 1000.0).abs() < 0.01);
        let (n, w) = columns(500.0, 230.0, 14.0, 3);
        assert_eq!(n, 2);
        assert!(w >= 230.0);
        assert_eq!(columns(50.0, 96.0, 12.0, 4).0, 1, "always at least one column");
    }
}
