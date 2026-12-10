// What is on screen all the time: the tab strip, the toolbar with its
// address bar, the sidebar, the folder views, the Home page, the preview
// pane and the status bar. Nothing here changes anything on disk; clicks
// become `Action`s.

use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use eframe::egui;
use egui_extras::{Column, TableBuilder};

use crate::{
    App, Rename, SortKey,
    actions::Action,
    fsops::{self, Entry},
    icons, util,
};

impl App {
    // ---- tab strip -------------------------------------------------------

    pub(crate) fn tab_bar(&self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        egui::ScrollArea::horizontal().id_salt("tab_strip").show(ui, |ui| {
            ui.horizontal(|ui| {
                let closable = self.tabs.len() > 1;
                let mut rects = Vec::with_capacity(self.tabs.len());
                let mut dragged = None;
                for i in 0..self.tabs.len() {
                    let is_active = i == self.active;
                    // The tab's own id, not its position, so that a tab being
                    // dragged stays the same widget as it changes places.
                    let id = if is_active { self.tab.id } else { self.tabs[i].id };
                    let fill = if is_active { ui.visuals().selection.bg_fill } else { ui.visuals().faint_bg_color };
                    let shown = ui.push_id(("tab", id), |ui| {
                        egui::Frame::new()
                            .fill(fill)
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::symmetric(6, 2))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                let mut text = egui::RichText::new(self.tab_title(i));
                                if is_active {
                                    text = text.color(ui.visuals().selection.stroke.color);
                                }
                                let label =
                                    ui.add(egui::Button::new(text).frame(false).sense(egui::Sense::click_and_drag()));
                                if label.clicked() {
                                    actions.push(Action::SwitchTab(i));
                                }
                                if label.middle_clicked() {
                                    actions.push(Action::CloseTab(i));
                                }
                                if label.dragged()
                                    && let Some(at) = label.interact_pointer_pos()
                                {
                                    dragged = Some((i, at));
                                }
                                label.context_menu(|ui| {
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
                                label.on_hover_text(format!(
                                    "Ctrl+{} · drag to reorder · middle-click to close",
                                    i + 1
                                ));
                                if closable
                                    && ui
                                        .add(egui::Button::new("×").frame(false))
                                        .on_hover_text("Close tab (Ctrl+W)")
                                        .clicked()
                                {
                                    actions.push(Action::CloseTab(i));
                                }
                            })
                            .response
                            .rect
                    });
                    rects.push(shown.inner);
                }
                // A dragged tab changes places with a neighbour once the
                // mouse is past that neighbour's middle.
                if let Some((from, at)) = dragged
                    && let Some(to) = rects.iter().position(|r| r.x_range().contains(at.x))
                    && to != from
                {
                    let middle = rects[to].center().x;
                    if (to < from && at.x < middle) || (to > from && at.x > middle) {
                        actions.push(Action::MoveTab(from, to));
                    }
                }
                if ui.button("+").on_hover_text("New tab (Ctrl+T)").clicked() {
                    actions.push(Action::NewTab(None));
                }
            });
        });
    }

    // ---- toolbar ---------------------------------------------------------

    pub(crate) fn toolbar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            let can_back = self.tab.hist_idx > 0;
            let can_fwd = self.tab.hist_idx + 1 < self.tab.history.len();
            if ui.add_enabled(can_back, egui::Button::new("⬅")).on_hover_text("Back (Alt+Left)").clicked() {
                actions.push(Action::Back);
            }
            if ui.add_enabled(can_fwd, egui::Button::new("➡")).on_hover_text("Forward (Alt+Right)").clicked() {
                actions.push(Action::Forward);
            }
            if ui
                .add_enabled(!self.tab.at_home && self.tab.cwd.parent().is_some(), egui::Button::new("⬆"))
                .on_hover_text("Up (Backspace)")
                .clicked()
            {
                actions.push(Action::Up);
            }
            if ui.button("⟳").on_hover_text("Refresh (F5)").clicked() {
                actions.push(Action::Refresh);
            }
            if ui.add(egui::Button::new("🏠").selected(self.tab.at_home)).on_hover_text("Home (Alt+Home)").clicked() {
                actions.push(Action::GoHome);
            }

            let filter_w = 180.0;
            let right_side = filter_w + 190.0;
            let addr_w = (ui.available_width() - right_side).max(120.0);
            self.address_bar(ui, addr_w, actions);

            // These only make sense while a folder is showing.
            ui.add_enabled_ui(!self.tab.at_home, |ui| {
                let before = self.tab.filter.clone();
                let filter_box = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.tab.filter)
                            .id(egui::Id::new("filter_box"))
                            .desired_width(filter_w)
                            .hint_text("🔍 Filter · Enter searches subfolders"),
                    )
                    .on_hover_text("Type to filter this folder (Ctrl+F).\nPress Enter to search its subfolders too.");
                let changed = before != self.tab.filter;
                if filter_box.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    actions.push(Action::Search);
                } else if changed && self.tab.search.is_some() {
                    // The results no longer match what is typed: back to the
                    // plain folder, filtered by the new text.
                    self.tab.search = None;
                    actions.push(Action::Refresh);
                }
                if changed {
                    self.tab.selected.clear();
                    self.rebuild_view();
                }

                ui.menu_button("New", |ui| {
                    if ui.button("Folder  (Ctrl+Shift+N)").clicked() {
                        actions.push(Action::NewFolder);
                        ui.close();
                    }
                    if ui.button("Text file").clicked() {
                        actions.push(Action::NewFile);
                        ui.close();
                    }
                });
            });
            ui.menu_button("View", |ui| self.view_menu(ui, actions));
            let undo_hint = match self.undo.last() {
                Some(op) => format!("Undo: {} (Ctrl+Z)", op.label()),
                None => "Nothing to undo".to_owned(),
            };
            if ui.add_enabled(!self.undo.is_empty(), egui::Button::new("Undo")).on_hover_text(undo_hint).clicked() {
                actions.push(Action::Undo);
            }
        });
    }

    fn view_menu(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.checkbox(&mut self.grid_view, "Thumbnails").on_hover_text("Large tiles with picture and video previews");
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
                if ui.selectable_label(self.theme as usize == number, name).clicked() {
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
    }

    /// The address bar: the path as clickable pieces, or, after a click on
    /// its empty part (or Ctrl+L), a text box with folder suggestions.
    fn address_bar(&mut self, ui: &mut egui::Ui, width: f32, actions: &mut Vec<Action>) {
        if self.addr_editing {
            self.address_edit(ui, width, actions);
            return;
        }
        let height = ui.spacing().interact_size.y;
        let (rect, background) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
        let visuals = ui.visuals();
        ui.painter().rect_filled(rect, 4.0, visuals.extreme_bg_color);
        ui.painter().rect_stroke(rect, 4.0, visuals.widgets.noninteractive.bg_stroke, egui::StrokeKind::Inside);

        let inner = rect.shrink2(egui::vec2(4.0, 0.0));
        let layout = egui::Layout::left_to_right(egui::Align::Center);
        let mut crumbs = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(layout).id_salt("crumbs"));
        crumbs.set_clip_rect(inner.intersect(ui.clip_rect()));
        crumbs.spacing_mut().item_spacing.x = 1.0;
        if self.tab.at_home {
            crumbs.add(egui::Label::new("🏠  Home").selectable(false));
        } else {
            // Each folder on the way down, outermost first.
            let mut steps: Vec<&Path> = self.tab.cwd.ancestors().collect();
            steps.reverse();
            let name_of = |step: &Path| {
                step.file_name().map_or_else(|| step.display().to_string(), |n| n.to_string_lossy().into_owned())
            };
            // If they don't all fit, the outermost ones give way.
            let mut room = inner.width() - 24.0;
            let mut first = steps.len();
            while first > 0 {
                let needed = name_of(steps[first - 1]).chars().count() as f32 * 7.5 + 24.0;
                if needed > room && first < steps.len() {
                    break;
                }
                room -= needed;
                first -= 1;
            }
            if first > 0 {
                crumbs.weak("…");
            }
            for (n, step) in steps.iter().enumerate().skip(first) {
                if n > first {
                    crumbs.weak("›");
                }
                let piece = crumbs
                    .add(egui::Button::new(name_of(step)).frame(false))
                    .on_hover_text(step.display().to_string());
                self.drop_zones.push((piece.rect, step.to_path_buf()));
                if piece.clicked() {
                    actions.push(Action::Go(step.to_path_buf()));
                }
                if piece.middle_clicked() {
                    actions.push(Action::BackgroundTab(step.to_path_buf()));
                }
            }
        }
        if background.on_hover_text("Click to type a path (Ctrl+L)").clicked() {
            self.addr_editing = true;
            self.addr_focus = true;
            self.tab.path_edit = if self.tab.at_home { String::new() } else { self.location_text() };
        }
    }

    fn address_edit(&mut self, ui: &mut egui::Ui, width: f32, actions: &mut Vec<Action>) {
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

        let edit = ui.add(
            egui::TextEdit::singleline(&mut self.tab.path_edit).id(id).desired_width(width).hint_text("Path"),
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

        // The suggestions, in a list hanging under the box.
        let mut chosen = None;
        self.suggest.rect = None;
        if !self.suggest.items.is_empty() {
            let shown = egui::Area::new(egui::Id::new("address_suggestions"))
                .order(egui::Order::Foreground)
                .fixed_pos(edit.rect.left_bottom() + egui::vec2(0.0, 2.0))
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_min_width(edit.rect.width().min(420.0));
                        for (n, folder) in self.suggest.items.iter().enumerate() {
                            let text = format!("📁  {}", folder.display());
                            if ui.selectable_label(self.suggest.picked == Some(n), text).clicked() {
                                chosen = Some(folder.clone());
                            }
                        }
                    });
                });
            self.suggest.rect = Some(shown.response.rect);
        }
        let over_list = self.suggest.rect.is_some_and(|rect| ui.ctx().pointer_latest_pos().is_some_and(|at| rect.contains(at)));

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
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(4.0);
            if ui.selectable_label(self.tab.at_home, "🏠  Home").clicked() {
                actions.push(Action::GoHome);
            }
            let at_home = self.tab.at_home;
            let cwd = &self.tab.cwd;
            let zones = &mut self.drop_zones;
            // One clickable folder; `pinned` adds "Unpin" to its menu.
            let mut place = |ui: &mut egui::Ui, text: String, path: &PathBuf, pinned: bool| {
                let row = ui.selectable_label(!at_home && path == cwd, text).on_hover_text(path.display().to_string());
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

            if !self.pinned.is_empty() {
                ui.add_space(10.0);
                ui.weak("PINNED");
                for path in &self.pinned {
                    let name =
                        path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                    place(ui, format!("📌  {}", util::shorten(&name, 22)), path, true);
                }
            }
            ui.add_space(10.0);
            ui.weak("PLACES");
            for (name, path) in &self.places {
                place(ui, format!("📁  {name}"), path, false);
            }
            ui.add_space(10.0);
            ui.weak("DRIVES");
            for drive in &self.drives {
                place(ui, format!("🖴  {}", drive.path.display()), &drive.path, false);
            }
            ui.add_space(10.0);
            ui.weak("MORE");
            if ui.selectable_label(self.trash.is_some(), "🗑  Recycle Bin").clicked() {
                actions.push(Action::OpenTrash);
            }
            if ui.selectable_label(self.network.is_some(), "🌐  Network").clicked() {
                actions.push(Action::OpenNetwork);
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

    // ---- status bar ------------------------------------------------------

    pub(crate) fn status_bar(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.tab.at_home {
                ui.label("Home");
                if self.busy_ops > 0 {
                    ui.spinner();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(&self.status).truncate());
                });
                return;
            }
            let mut text = match &self.tab.search {
                Some(query) => format!("{} results for \"{query}\" in this folder and below", self.tab.view.len()),
                None => format!("{} items", self.tab.view.len()),
            };
            if self.tab.view.len() != self.tab.entries.len() {
                text += &format!(" (of {})", self.tab.entries.len());
            }
            if !self.tab.selected.is_empty() {
                let bytes: u64 = self
                    .tab
                    .selected
                    .iter()
                    .filter_map(|&i| self.tab.entries.get(i))
                    .filter(|e| !e.is_dir)
                    .map(|e| e.size)
                    .sum();
                text += &format!("   ·   {} selected", self.tab.selected.len());
                if bytes > 0 {
                    text += &format!(" ({})", util::human_size(bytes));
                }
            }
            ui.label(text);
            if self.tab.loading || self.busy_ops > 0 {
                ui.spinner();
            }
            if self.tab.loading {
                ui.weak(if self.tab.search.is_some() { "searching… (Esc to stop)" } else { "loading…" });
            } else if let Some(t) = self.tab.load_time {
                ui.weak(format!("listed in {:.1} ms", t.as_secs_f64() * 1000.0));
            }
            // Free space on the drive being shown, from the last drive scan.
            if let Some(drive) = self.drives.iter().find(|d| self.tab.cwd.starts_with(&d.path))
                && drive.total > 0
            {
                ui.weak(format!("·   {} free", util::human_size(drive.free)));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(&self.status).truncate());
            });
        });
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
