// Quick Look, as in Finder: Space shows the selected item large, in a panel
// floating over the folder. It follows the selection as the arrow keys or
// the mouse move it, and Space or Esc puts it away. Text files show their
// text; pictures, PDFs, videos and the like a large thumbnail; folders how
// much they hold.

use std::sync::atomic::Ordering;

use eframe::egui::{self, Rect, Sense, Stroke, pos2, vec2};

use crate::{
    App,
    actions::Action,
    fsops,
    shell::Fetch,
    theme::{self, Palette, Tone, glyph},
    util,
};

/// Pixel size asked of Windows for the large picture.
const PICTURE_PX: i32 = 768;
const TITLE_H: f32 = 48.0;

impl App {
    /// The item Quick Look shows: the one at the cursor if it is selected,
    /// else the only one selected.
    pub(crate) fn quick_look_item(&self) -> Option<usize> {
        let tab = &self.tab;
        if !tab.in_folder() {
            return None;
        }
        let only = (tab.selected.len() == 1).then(|| tab.selected.iter().next().copied()).flatten();
        tab.cursor.filter(|c| tab.selected.contains(c)).or(only).filter(|&i| i < tab.entries.len())
    }

    /// The Quick Look panel, over the pane in use, while it is open.
    pub(crate) fn quick_look(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if !self.quick_look {
            return;
        }
        let Some(idx) = self.quick_look_item() else {
            self.quick_look = false; // Nothing selected any more.
            return;
        };
        let e = &self.tab.entries[idx];
        let (path, name, is_dir) = (e.path.clone(), e.name.clone(), e.is_dir);
        let mut facts = vec![e.type_text.clone()];
        if !is_dir {
            facts.push(util::human_size(e.size));
        }
        if !e.modified_text.is_empty() {
            facts.push(e.modified_text.clone());
        }
        let picture_key = format!("quicklook|{}", e.thumb_key);

        // The slow parts come from workers, asked once per item; the
        // preview pane asks for the same and shares the answers.
        if self.preview_asked.as_ref() != Some(&path) {
            self.preview_asked = Some(path.clone());
            if is_dir {
                let request = self.tree_request.fetch_add(1, Ordering::Relaxed) + 1;
                fsops::spawn_tree_info(path.clone(), request, self.tree_request.clone(), self.tx.clone(), ctx.clone());
            } else {
                fsops::spawn_preview_text(path.clone(), self.tx.clone(), ctx.clone());
            }
        }
        let tree = self.tree_info.as_ref().filter(|(of, _, _)| *of == path).map(|(_, bytes, files)| (*bytes, *files));
        let text = self.preview_text.as_ref().filter(|(of, _)| *of == path).map(|(_, text)| text.clone());
        // Only a file that is not text gets the (larger) picture.
        let picture = match &text {
            Some(None) => self.icons.get(&picture_key, &path, PICTURE_PX, Fetch::Thumbnail),
            _ => None,
        };

        let visuals = ctx.global_style().visuals.clone();
        let p = Palette::for_mode(visuals.dark_mode);
        let over = match self.pane_rects[self.focus_right as usize] {
            rect if rect.is_positive() => rect,
            _ => ctx.content_rect(),
        };
        let size = vec2((over.width() - 56.0).clamp(300.0, 920.0), (over.height() - 48.0).clamp(240.0, 700.0));
        let panel = Rect::from_center_size(over.center(), size);

        egui::Area::new(egui::Id::new("quick_look"))
            .order(egui::Order::Foreground)
            .fixed_pos(panel.min)
            .show(ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(visuals.window_fill)
                    .stroke(Stroke::new(1.0, p.line))
                    .corner_radius(12)
                    .shadow(visuals.window_shadow);
                frame.show(ui, |ui| {
                    // The whole panel takes the clicks, so none reach the list under it.
                    let (full, _) = ui.allocate_exact_size(size, Sense::click());
                    let painter = ui.painter().clone();

                    // Title bar: close on the left, the name in the middle, Open on the right.
                    let bar = Rect::from_min_size(full.min, vec2(size.x, TITLE_H));
                    painter.hline(bar.x_range(), bar.max.y - 0.5, Stroke::new(1.0, p.line));
                    let close = Rect::from_center_size(pos2(bar.min.x + 24.0, bar.center().y), vec2(26.0, 26.0));
                    let close_resp = ui.interact(close, ui.id().with("ql_close"), Sense::click()).on_hover_text("Close (Space)");
                    if close_resp.hovered() {
                        painter.circle_filled(close.center(), 13.0, p.hover);
                    }
                    theme::paint_icon(&painter, close.center(), glyph::CANCEL, 11.0, p.fg);
                    if close_resp.clicked() {
                        self.quick_look = false;
                    }
                    let open_w = theme::push_button_width(&painter, "Open");
                    let open = Rect::from_min_max(
                        pos2(bar.max.x - 14.0 - open_w, bar.center().y - 14.0),
                        pos2(bar.max.x - 14.0, bar.center().y + 14.0),
                    );
                    if theme::push_button(ui, open, ui.id().with("ql_open"), "Open", Tone::Plain, true).clicked() {
                        actions.push(Action::OpenSelected);
                    }
                    let room = (size.x - 2.0 * (open_w + 30.0)).max(60.0);
                    let cx = bar.center().x;
                    theme::text_center(&painter, cx, bar.center().y - 8.0, &name, theme::semibold(13.0), p.fg, room);
                    theme::text_center(&painter, cx, bar.center().y + 9.0, &facts.join("  ·  "), theme::body(11.0), p.muted, room);

                    let body = Rect::from_min_max(pos2(full.min.x, bar.max.y), full.max);
                    let middle = body.center();
                    if is_dir {
                        let folder = Rect::from_center_size(middle - vec2(0.0, 24.0), vec2(150.0, 122.0));
                        theme::tinted_folder(&painter, folder, p.accent_fill, p.dark, None);
                        let amount = match tree {
                            Some((bytes, files)) => {
                                format!("{} · {} file{}", util::human_size(bytes), util::grouped(files), if files == 1 { "" } else { "s" })
                            }
                            None => "Adding up…".to_owned(),
                        };
                        theme::text_center(&painter, middle.x, folder.max.y + 22.0, &amount, theme::body(13.0), p.muted, body.width());
                    } else if let Some(Some(text)) = &text {
                        let inner = body.shrink2(vec2(18.0, 12.0));
                        ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                            egui::ScrollArea::both().id_salt(("ql_text", &path)).auto_shrink(false).show(ui, |ui| {
                                let mono = egui::FontId::monospace(12.5);
                                ui.label(egui::RichText::new(text.as_str()).font(mono).color(p.fg));
                            });
                        });
                    } else if let Some(picture) = picture {
                        let room = body.shrink(18.0).size();
                        let natural = picture.size_vec2();
                        // Small pictures (icons) are shown a little larger, never past 2x.
                        let scale = (room.x / natural.x).min(room.y / natural.y).min(2.0);
                        let fit = natural * scale;
                        let sized = egui::load::SizedTexture::new(picture.id(), fit);
                        egui::Image::new(sized).paint_at(ui, Rect::from_center_size(middle, fit));
                    } else {
                        let sheet = Rect::from_center_size(middle, vec2(120.0, 152.0));
                        theme::page(&painter, sheet, &p, true);
                        if text.is_none() || self.icons.is_pending(&picture_key) {
                            let spot = Rect::from_center_size(pos2(middle.x, sheet.max.y + 22.0), vec2(16.0, 16.0));
                            egui::Spinner::new().size(16.0).color(p.muted).paint_at(ui, spot);
                        }
                    }
                });
            });
    }
}
