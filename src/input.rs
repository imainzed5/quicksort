// Keyboard and mouse-button shortcuts, turned into actions.

use std::time::{Duration, Instant};

use eframe::egui;

use crate::{App, Closing, Page, actions::Action, win};

/// Letters typed over the list within this long of each other are one word
/// to jump to; after a longer pause a new word starts.
const TYPEAHEAD_PAUSE: Duration = Duration::from_millis(900);

impl App {
    pub(crate) fn keyboard(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        use egui::{Key, PointerButton};

        // Tab shortcuts, as in a browser.
        ctx.input(|i| {
            if !i.modifiers.command {
                return;
            }
            if i.key_pressed(Key::T) {
                actions.push(if i.modifiers.shift { Action::ReopenTab } else { Action::NewTab(None) });
            }
            if i.key_pressed(Key::W) {
                actions.push(Action::CloseTab(self.active));
            }
            if i.key_pressed(Key::Tab) {
                actions.push(Action::CycleTab(if i.modifiers.shift { -1 } else { 1 }));
            }
            let digits =
                [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
            for (n, key) in digits.into_iter().enumerate() {
                if i.key_pressed(key) {
                    actions.push(Action::SwitchTab(n));
                }
            }
        });

        // Mouse thumb buttons, Alt+arrows and the function keys work everywhere.
        ctx.input(|i| {
            if i.pointer.button_pressed(PointerButton::Extra1) {
                actions.push(Action::Back);
            }
            if i.pointer.button_pressed(PointerButton::Extra2) {
                actions.push(Action::Forward);
            }
            if i.modifiers.alt && i.key_pressed(Key::ArrowLeft) {
                actions.push(Action::Back);
            }
            if i.modifiers.alt && i.key_pressed(Key::ArrowRight) {
                actions.push(Action::Forward);
            }
            if i.modifiers.alt && i.key_pressed(Key::ArrowUp) {
                actions.push(Action::Up);
            }
            if i.modifiers.alt && i.key_pressed(Key::Home) {
                actions.push(Action::GoHome);
            }
            if i.key_pressed(Key::F5) {
                actions.push(Action::Refresh);
            }
            if i.key_pressed(Key::F6) {
                actions.push(Action::SwitchPane);
            }
            if i.modifiers.command && i.key_pressed(Key::D) {
                actions.push(Action::ToggleDual);
            }
        });
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::P)) {
            self.preview = !self.preview;
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::L)) {
            self.addr_editing = true;
            self.addr_focus = true;
            self.tab.path_edit = if self.tab.in_folder() { self.location_text() } else { String::new() };
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::F)) {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("filter_box")));
        }

        // Ctrl+V is asked of Windows directly (see `win::paste_keys`), on
        // every frame, whether or not it ends up being acted on.
        let (ctrl, v_down, v_tapped) = win::paste_keys();
        let paste_pressed =
            ctx.input(|i| i.focused) && ctrl && (v_tapped || (v_down && !self.paste_key_was_down));
        self.paste_key_was_down = v_down;

        // Everything below would fight with typing in a text field, or with
        // a question that is waiting for an answer.
        let asking = !self.conflicts.is_empty()
            || self.confirm_delete.is_some()
            || self.batch.is_some()
            || self.report.is_some()
            || self.closing != Closing::No
            || self.asking_file_manager
            || self.trash.as_ref().is_some_and(|bin| bin.confirm.is_some());
        if ctx.text_edit_focused() || asking {
            self.typeahead.0.clear();
            return;
        }
        // The Recycle Bin page has keys of its own; the other pages need none
        // of the folder keys below.
        match self.tab.page {
            Page::Folder => {}
            Page::Bin => {
                ctx.input(|i| {
                    if i.modifiers.command && i.key_pressed(Key::A) {
                        actions.push(Action::TrashSelectAll);
                    }
                    if i.key_pressed(Key::Delete) {
                        actions.push(Action::TrashAsk(false));
                    }
                    if i.key_pressed(Key::Escape) {
                        actions.push(Action::TrashClick(usize::MAX, egui::Modifiers::NONE));
                    }
                });
                return;
            }
            Page::Home | Page::Network => {
                self.typeahead.0.clear();
                return;
            }
        }
        if paste_pressed {
            actions.push(Action::Paste);
        }
        // Quick Look: Space opens and closes it (unless it is part of a name
        // being typed to jump to), Esc closes it.
        let typing_name = !self.typeahead.0.trim().is_empty() && self.typeahead.1.elapsed() < TYPEAHEAD_PAUSE;
        let quick_look_key = !typing_name && ctx.input(|i| i.key_pressed(Key::Space) && !i.modifiers.any());
        if quick_look_key {
            actions.push(Action::QuickLook);
        }
        if self.quick_look && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            self.quick_look = false;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if self.tab.search.is_some() {
                actions.push(Action::EndSearch);
            }
            self.typeahead.0.clear();
        }

        let mut typed = String::new();
        ctx.input(|i| {
            for ev in &i.events {
                match ev {
                    egui::Event::Copy => actions.push(Action::Copy),
                    egui::Event::Cut => actions.push(Action::Cut),
                    egui::Event::Text(text) if quick_look_key && text == " " => {}
                    egui::Event::Text(text) if !i.modifiers.command && !i.modifiers.alt => typed.push_str(text),
                    _ => {}
                }
            }
            let shift = i.modifiers.shift;
            let command = i.modifiers.command;
            if command && i.key_pressed(Key::A) {
                actions.push(Action::SelectAll);
            }
            if command && i.key_pressed(Key::Z) {
                actions.push(Action::Undo);
            }
            if command && shift && i.key_pressed(Key::N) {
                actions.push(Action::NewFolder);
            }
            if i.key_pressed(Key::Enter) {
                actions.push(if i.modifiers.alt { Action::Properties(false) } else { Action::OpenSelected });
            }
            if i.key_pressed(Key::Backspace) {
                actions.push(Action::Up);
            }
            if i.key_pressed(Key::Delete) {
                actions.push(if shift { Action::DeleteForever } else { Action::Delete });
            }
            if i.key_pressed(Key::F2) {
                actions.push(Action::StartRename);
            }
            if !i.modifiers.alt {
                // In the grid, up and down move a whole row of tiles.
                let grid = self.tab.grid;
                let row = if grid { self.grid_cols.max(1) as i64 } else { 1 };
                // Counted, not just noticed: a held key can repeat more than
                // once between two frames, and every repeat is a step.
                let mut arrow = |key, step: i64| {
                    for _ in 0..i.num_presses(key) {
                        actions.push(Action::MoveCursor(step, shift));
                    }
                };
                arrow(Key::ArrowDown, row);
                arrow(Key::ArrowUp, -row);
                if grid {
                    arrow(Key::ArrowRight, 1);
                    arrow(Key::ArrowLeft, -1);
                } else {
                    if i.key_pressed(Key::ArrowRight) {
                        actions.push(Action::Disclose(true));
                    }
                    if i.key_pressed(Key::ArrowLeft) {
                        actions.push(Action::Disclose(false));
                    }
                }
                if i.key_pressed(Key::PageDown) {
                    actions.push(Action::MoveCursor(20, shift));
                }
                if i.key_pressed(Key::PageUp) {
                    actions.push(Action::MoveCursor(-20, shift));
                }
                if i.key_pressed(Key::Home) {
                    actions.push(Action::MoveCursor(i64::MIN / 2, shift));
                }
                if i.key_pressed(Key::End) {
                    actions.push(Action::MoveCursor(i64::MAX / 2, shift));
                }
            }
        });

        // Typing over the list jumps to the name that starts with it.
        if !typed.is_empty() {
            if self.typeahead.1.elapsed() > TYPEAHEAD_PAUSE {
                self.typeahead.0.clear();
            }
            self.typeahead.0.push_str(&typed.to_lowercase());
            self.typeahead.1 = Instant::now();
            // A name can contain spaces, but none starts with one.
            if !self.typeahead.0.trim_start().is_empty() {
                actions.push(Action::TypeAhead(self.typeahead.0.trim_start().to_owned()));
            }
        }
    }
}
