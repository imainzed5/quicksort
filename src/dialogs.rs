// What comes and goes: the progress bars of running jobs, the questions
// the app asks (name clashes, permanent delete), the batch-rename window
// and the list of what went wrong, all in one card style (`Sheet`).

use std::{
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant},
};

use eframe::egui;

use crate::{
    App, Closing, Job,
    actions::Action,
    theme::{self, Palette, Tone, glyph},
    transfer::OnConflict,
    util,
};

impl App {
    /// The transfers hanging under the progress ring in the toolbar: what
    /// each job is, how far along, how fast, and buttons to pause or cancel
    /// it. Jobs run one at a time; the rest wait their turn.
    pub(crate) fn jobs_popover(&mut self, ctx: &egui::Context) {
        if self.jobs.is_empty() {
            self.jobs_open = false;
        }
        let Some(anchor) = self.jobs_anchor.filter(|_| self.jobs_open) else { return };
        let p = Palette::for_mode(ctx.global_style().visuals.dark_mode);
        let shown = egui::Area::new(egui::Id::new("jobs_popover"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(egui::pos2(anchor.max.x + 40.0, anchor.max.y + 8.0))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).inner_margin(egui::Margin::same(14)).show(ui, |ui| {
                    ui.set_width(340.0);
                    ui.label(egui::RichText::new("Transfers").font(theme::semibold(13.0)));
                    for (n, job) in self.jobs.iter_mut().enumerate() {
                        ui.add_space(8.0);
                        if n > 0 {
                            ui.separator();
                            ui.add_space(4.0);
                        }
                        job_row(ui, &p, job);
                    }
                });
            });
        // A click anywhere else closes it, like a menu.
        let clicked_away = ctx.input(|i| i.pointer.any_pressed())
            && ctx
                .pointer_interact_pos()
                .is_some_and(|at| !shown.response.rect.contains(at) && !anchor.contains(at));
        if clicked_away {
            self.jobs_open = false;
        }
    }

    /// Ask what to do when pasted names already exist at the destination:
    /// one answer for all of them, or a different one for some.
    pub(crate) fn conflict_dialog(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        // Several pastes can clash at once; they are asked about in turn.
        let Some(conflict) = self.conflicts.front_mut() else { return };
        let count = conflict.clashes.len();
        let title = if count == 1 {
            "An item with this name is already there".to_owned()
        } else {
            format!("{} names are already there", util::grouped(count as u64))
        };
        let folder = conflict.request.dest_dir.display().to_string();
        let verb = if conflict.request.cut { "moving" } else { "copying" };
        let text = format!("Some of what you are {verb} has the same name as what is in {}.", util::shorten(&folder, 60));
        let own = conflict.choices.iter().filter(|c| c.is_some()).count();
        let sheet = Sheet {
            id: "conflict",
            symbol: glyph::COPY,
            danger: false,
            title: &title,
            text: &text,
            width: 470.0,
            buttons: &[
                ("Cancel", Tone::Plain, true),
                ("Skip These", Tone::Plain, true),
                ("Replace", Tone::Plain, true),
                ("Keep Both", Tone::Primary, true),
            ],
            enter: Some(3),
        };
        let answer = sheet.show(ctx, |ui| {
            let p = Palette::of(ui);
            ui.add_space(8.0);
            egui::Frame::new().fill(well(&p)).corner_radius(8).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let row_height = ui.spacing().interact_size.y;
                egui::ScrollArea::vertical().max_height(200.0).show_rows(ui, row_height, count, |ui, range| {
                    for n in range {
                        ui.horizontal(|ui| {
                            let choice = &mut conflict.choices[n];
                            let label = |choice: Option<OnConflict>| match choice {
                                None => "Like the rest",
                                Some(OnConflict::KeepBoth) => "Keep both",
                                Some(OnConflict::Replace) => "Replace",
                                Some(_) => "Skip",
                            };
                            egui::ComboBox::from_id_salt(("clash", n)).width(118.0).selected_text(label(*choice)).show_ui(
                                ui,
                                |ui| {
                                    let options =
                                        [None, Some(OnConflict::KeepBoth), Some(OnConflict::Replace), Some(OnConflict::Skip)];
                                    for option in options {
                                        ui.selectable_value(choice, option, label(option));
                                    }
                                },
                            );
                            let name = egui::RichText::new(util::shorten(&conflict.clashes[n], 40)).font(theme::body(12.5));
                            ui.label(name.color(p.fg));
                        });
                    }
                });
            });
            ui.add_space(6.0);
            let rest = if own == 0 { "all of them".to_owned() } else { format!("the other {}", count - own) };
            let note = format!(
                "The buttons answer for {rest}. Keep Both adds the new ones as \"name (2)\"; Replace swaps the old \
                 files out (folders are merged), each only once its replacement has fully arrived."
            );
            ui.label(egui::RichText::new(note).font(theme::body(12.0)).color(p.muted));
        });
        let choice = match answer {
            Answer::Button(1) => Some(OnConflict::Skip),
            Answer::Button(2) => Some(OnConflict::Replace),
            Answer::Button(3) => Some(OnConflict::KeepBoth),
            Answer::Button(_) | Answer::Dismissed => None,
            Answer::None => return,
        };
        actions.push(Action::ResolveConflict(choice));
    }

    /// "Are you sure?" before deleting without the Recycle Bin: asked for,
    /// or because there is none where the items are.
    pub(crate) fn confirm_delete_dialog(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(confirm) = &self.confirm_delete else { return };
        // The items that will be gone for good.
        let forever = confirm.no_bin.as_ref().unwrap_or(&confirm.paths);
        let count = forever.len();
        let title = if count == 1 {
            "Delete this item permanently?".to_owned()
        } else {
            format!("Delete {} items permanently?", util::grouped(count as u64))
        };
        let (it, they) = if count == 1 { ("It", "it") } else { ("They", "they") };
        let text = match confirm.no_bin {
            None => format!("{it} won't go to the Recycle Bin, so {they} can't be put back."),
            Some(_) => {
                let mut text = format!(
                    "{it} {} on a network or removable drive, which has no Recycle Bin, so {they} can't be put back.",
                    if count == 1 { "is" } else { "are" }
                );
                let rest = confirm.paths.len() - count;
                match rest {
                    0 => {}
                    1 => text += " The other one still goes to the Recycle Bin.",
                    _ => text += &format!(" The other {} still go to the Recycle Bin.", util::grouped(rest as u64)),
                }
                text
            }
        };
        let names: Vec<String> =
            forever.iter().map(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
        let sheet = Sheet {
            id: "confirm_delete",
            symbol: glyph::DELETE,
            danger: true,
            title: &title,
            text: &text,
            width: 380.0,
            buttons: &[("Cancel", Tone::Plain, true), ("Delete Permanently", Tone::Danger, true)],
            // Escape is the safe answer; Enter deliberately does nothing.
            enter: None,
        };
        match sheet.show(ctx, |ui| name_list(ui, &names)) {
            Answer::Button(1) => actions.push(Action::ConfirmDelete(true)),
            Answer::Button(_) | Answer::Dismissed => actions.push(Action::ConfirmDelete(false)),
            Answer::None => {}
        }
    }

    /// Before folders anywhere in Windows open in this app.
    pub(crate) fn file_manager_dialog(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if !self.asking_file_manager {
            return;
        }
        let sheet = Sheet {
            id: "file_manager",
            symbol: glyph::FOLDER,
            danger: false,
            title: "Use QuickSort instead of Explorer?",
            text: "Win+E, and folders and drives you open on the desktop or from other programs, open in \
                   QuickSort. So does a folder you double-click in an Explorer window.\n\nThe desktop, the taskbar, \
                   Control Panel and the Open and Save windows stay as they are. Untick it in the More menu to go \
                   back.",
            width: 420.0,
            buttons: &[("Cancel", Tone::Plain, true), ("Use QuickSort", Tone::Primary, true)],
            enter: Some(1),
        };
        match sheet.show(ctx, |_| {}) {
            Answer::Button(1) => actions.push(Action::SetFileManager(true)),
            Answer::Button(_) | Answer::Dismissed => actions.push(Action::LeaveFileManager),
            Answer::None => {}
        }
    }

    /// The window was told to close while something was still being copied.
    pub(crate) fn closing_dialog(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let asking = match self.closing {
            Closing::Asked => true,
            Closing::Stopping => false,
            Closing::No | Closing::Now => return,
        };
        let labels: Vec<String> = self.jobs.iter().map(|job| job.label.clone()).collect();
        let sheet = if asking {
            Sheet {
                id: "closing",
                symbol: glyph::COPY,
                danger: false,
                title: if labels.len() == 1 { "A transfer is still running" } else { "Transfers are still running" },
                text: "If you stop, what has been copied so far is removed. What has already been moved stays \
                       where it is now, and the rest stays where it was.",
                width: 420.0,
                buttons: &[("Stop and Close", Tone::Plain, true), ("Keep Going", Tone::Primary, true)],
                enter: Some(1),
            }
        } else {
            Sheet {
                id: "closing",
                symbol: glyph::COPY,
                danger: false,
                title: "Finishing up…",
                text: "QuickSort closes by itself in a moment.",
                width: 420.0,
                buttons: &[("Close Now", Tone::Plain, true)],
                enter: None,
            }
        };
        match (sheet.show(ctx, |ui| name_list(ui, &labels)), asking) {
            (Answer::Button(0), true) => actions.push(Action::StopAndClose),
            (Answer::Button(_) | Answer::Dismissed, true) => actions.push(Action::KeepOpen),
            (Answer::Button(_), false) => actions.push(Action::CloseNow),
            _ => {}
        }
    }

    /// Rename several items in one go, with a preview of every new name.
    pub(crate) fn batch_rename_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(batch) = &mut self.batch else { return };
        let ready = batch.plan().is_ok();
        let title = format!("Rename {} items", util::grouped(batch.items.len() as u64));
        let sheet = Sheet {
            id: "batch_rename",
            symbol: glyph::RENAME,
            danger: false,
            title: &title,
            text: "{name} is the current name and {n} a running number. Extensions are kept.",
            width: 500.0,
            buttons: &[("Cancel", Tone::Plain, true), ("Rename", Tone::Primary, ready)],
            enter: Some(1),
        };
        let answer = sheet.show(ctx, |ui| {
            let p = Palette::of(ui);
            ui.add_space(10.0);
            egui::Grid::new("batch_rename_fields").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("Find");
                ui.add(egui::TextEdit::singleline(&mut batch.find).desired_width(300.0).hint_text("text to look for"));
                ui.end_row();
                ui.label("Replace with");
                ui.add(egui::TextEdit::singleline(&mut batch.replace).desired_width(300.0));
                ui.end_row();
                ui.label("New name");
                ui.add(egui::TextEdit::singleline(&mut batch.pattern).desired_width(300.0)).on_hover_text("Example: Holiday {n}");
                ui.end_row();
                ui.label("Numbers start at");
                ui.add(egui::DragValue::new(&mut batch.start).range(0..=999_999));
                ui.end_row();
            });
            ui.add_space(8.0);
            let plan = batch.plan();
            let count = batch.items.len();
            egui::Frame::new().fill(well(&p)).corner_radius(8).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let row_height = ui.text_style_height(&egui::TextStyle::Body) + 3.0;
                egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show_rows(
                    ui,
                    row_height,
                    count,
                    |ui, range| {
                        for n in range {
                            let new_name = batch.new_name(n);
                            let old_name = &batch.items[n].1;
                            ui.horizontal(|ui| {
                                let quiet = |text: String| egui::RichText::new(text).font(theme::body(12.5)).color(p.muted);
                                ui.label(quiet(util::shorten(old_name, 30)));
                                ui.label(quiet("→".to_owned()));
                                if new_name == *old_name {
                                    ui.label(quiet("unchanged".to_owned()));
                                } else {
                                    let text = egui::RichText::new(util::shorten(&new_name, 34)).font(theme::body(12.5));
                                    ui.label(text.color(p.fg));
                                }
                            });
                        }
                    },
                );
            });
            if let Err(problem) = plan {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(problem).font(theme::body(12.0)).color(p.warn));
            }
        });
        match answer {
            Answer::Button(1) => actions.push(Action::ApplyBatchRename),
            Answer::Button(_) | Answer::Dismissed => actions.push(Action::CancelBatchRename),
            Answer::None => {}
        }
    }

    /// Everything that went wrong in the last job, with the reasons, and a
    /// button to try just those items again.
    pub(crate) fn report_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(report) = &self.report else { return };
        let count = report.failures.len();
        let title = if count == 1 {
            "1 item could not be done".to_owned()
        } else {
            format!("{} items could not be done", util::grouped(count as u64))
        };
        let with_retry = [("Try These Again", Tone::Plain, true), ("Close", Tone::Primary, true)];
        let close_only = [("Close", Tone::Primary, true)];
        let buttons: &[(&str, Tone, bool)] = if report.retry.is_some() { &with_retry } else { &close_only };
        let sheet = Sheet {
            id: "job_report",
            symbol: glyph::WARNING,
            danger: true,
            title: &title,
            text: &report.title,
            width: 520.0,
            buttons,
            enter: Some(buttons.len() - 1),
        };
        let answer = sheet.show(ctx, |ui| {
            let p = Palette::of(ui);
            ui.add_space(8.0);
            egui::Frame::new().fill(well(&p)).corner_radius(8).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().max_height(240.0).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for failure in &report.failures {
                        let path = egui::RichText::new(failure.path.display().to_string()).font(theme::body(12.5));
                        ui.label(path.color(p.fg));
                        ui.label(egui::RichText::new(&failure.error).font(theme::body(12.0)).color(p.warn));
                        ui.add_space(4.0);
                    }
                });
            });
        });
        match answer {
            Answer::Button(0) if report.retry.is_some() => actions.push(Action::RetryFailed),
            Answer::Button(_) | Answer::Dismissed => actions.push(Action::CloseReport),
            Answer::None => {}
        }
    }

    /// Outline the folder a drag is currently over, so it is clear where the
    /// files will land. The mouse position comes from Windows, because the UI
    /// library gets no mouse movement while a file drag is in progress.
    pub(crate) fn drop_highlight(&self, ctx: &egui::Context) {
        if ctx.input(|i| i.raw.hovered_files.is_empty()) {
            return;
        }
        ctx.request_repaint();
        let Some(cursor) = self.cursor_pos(ctx) else { return };
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop_target")));
        let stroke = egui::Stroke::new(2.0, ctx.global_style().visuals.selection.bg_fill);
        if let Some((rect, _)) = self.drop_zones.iter().find(|(rect, _)| rect.contains(cursor)) {
            painter.rect_stroke(*rect, 4.0, stroke, egui::StrokeKind::Inside);
        } else if self.pane2.is_some()
            && let Some(pane) = self.pane_rects.iter().find(|rect| rect.contains(cursor))
        {
            // No folder under the mouse: the drop goes into the pane itself.
            painter.rect_stroke(*pane, 4.0, stroke, egui::StrokeKind::Inside);
        }
    }

    /// "Delete forever?" for the Recycle Bin page: the items picked there,
    /// or (emptying it) everything in it.
    pub(crate) fn bin_confirm_dialog(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(bin) = &self.trash else { return };
        let Some(everything) = bin.confirm else { return };
        let count = if everything { bin.items.len() } else { bin.selected.len() };
        let title = match (everything, count) {
            (true, _) => "Empty the Recycle Bin?".to_owned(),
            (false, 1) => "Delete this item forever?".to_owned(),
            (false, n) => format!("Delete {n} items forever?"),
        };
        let text = match (everything, count) {
            (true, 1) => "The one item in it will be deleted for good. This can't be undone.".to_owned(),
            (true, n) => format!("All {} items in it will be deleted for good. This can't be undone.", util::grouped(n as u64)),
            (false, _) => "It can't be put back afterwards. This can't be undone.".to_owned(),
        };
        let names: Vec<String> = if everything {
            Vec::new()
        } else {
            bin.items.iter().filter(|b| bin.selected.contains(&b.item.id)).map(|b| b.item.name.to_string_lossy().into_owned()).collect()
        };
        let delete = if everything { "Empty Bin" } else { "Delete Forever" };
        let sheet = Sheet {
            id: "bin_confirm",
            symbol: glyph::DELETE,
            danger: true,
            title: &title,
            text: &text,
            width: 380.0,
            buttons: &[("Cancel", Tone::Plain, true), (delete, Tone::Danger, true)],
            // Deleting for good is never what Enter does.
            enter: None,
        };
        match sheet.show(ctx, |ui| name_list(ui, &names)) {
            Answer::Button(1) => actions.push(Action::TrashPurge(everything)),
            Answer::Button(_) | Answer::Dismissed => {
                if let Some(bin) = &mut self.trash {
                    bin.confirm = None;
                }
            }
            Answer::None => {}
        }
    }
}

/// How a dialog was answered this frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Answer {
    /// Not yet.
    None,
    /// The button at this place in `Sheet::buttons` (or Enter, for `enter`).
    Button(usize),
    /// Escape.
    Dismissed,
}

/// The card every question is asked in, centred over the dimmed window:
/// a symbol, a title and a line or two of text, then what the dialog adds,
/// then its answer buttons on the right, as in a Mac alert.
pub(crate) struct Sheet<'a> {
    pub id: &'a str,
    pub symbol: &'a str,
    /// A red symbol: the question is about losing something.
    pub danger: bool,
    pub title: &'a str,
    pub text: &'a str,
    pub width: f32,
    /// The answers, left to right: (label, tone, enabled).
    pub buttons: &'a [(&'a str, Tone, bool)],
    /// The button Enter presses, if any.
    pub enter: Option<usize>,
}

impl Sheet<'_> {
    pub(crate) fn show(self, ctx: &egui::Context, add: impl FnOnce(&mut egui::Ui)) -> Answer {
        let visuals = ctx.global_style().visuals.clone();
        let p = Palette::for_mode(visuals.dark_mode);
        let frame = egui::Frame::new()
            .fill(visuals.window_fill)
            .stroke(egui::Stroke::new(1.0, p.line))
            .corner_radius(12)
            .inner_margin(egui::Margin::same(20))
            .shadow(visuals.window_shadow);
        let mut clicked = None;
        let shown = egui::Modal::new(egui::Id::new(self.id))
            .frame(frame)
            .backdrop_color(egui::Color32::from_black_alpha(if p.dark { 110 } else { 50 }))
            .show(ctx, |ui| {
                ui.set_width(self.width);
                ui.horizontal_top(|ui| {
                    let (badge, _) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
                    let tint = if self.danger { p.warn } else { p.accent };
                    ui.painter().rect_filled(badge, 10.0, tint.gamma_multiply(0.16));
                    theme::paint_icon(ui.painter(), badge.center(), self.symbol, 19.0, tint);
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.set_width(self.width - 54.0);
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.add_space(1.0);
                        ui.label(egui::RichText::new(self.title).font(theme::semibold(15.0)).color(p.fg));
                        if !self.text.is_empty() {
                            ui.label(egui::RichText::new(self.text).font(theme::body(13.0)).color(p.muted));
                        }
                        add(ui);
                    });
                });
                ui.add_space(18.0);
                clicked = theme::button_row(ui, self.buttons);
            });
        if let Some(n) = clicked {
            return Answer::Button(n);
        }
        if !shown.is_top_modal || shown.any_popup_open {
            return Answer::None;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            return Answer::Dismissed;
        }
        match self.enter {
            Some(n) if self.buttons.get(n).is_some_and(|b| b.2) && ctx.input(|i| i.key_pressed(egui::Key::Enter)) => {
                Answer::Button(n)
            }
            _ => Answer::None,
        }
    }
}

/// The background of a box set into a dialog (a list of names and the like).
fn well(p: &Palette) -> egui::Color32 {
    if p.dark { p.surf } else { p.card }
}

/// Up to six names, one a line, and how many more there are.
fn name_list(ui: &mut egui::Ui, names: &[String]) {
    if names.is_empty() {
        return;
    }
    let p = Palette::of(ui);
    ui.add_space(6.0);
    egui::Frame::new().fill(well(&p)).corner_radius(8).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 3.0;
        for name in names.iter().take(6) {
            ui.label(egui::RichText::new(util::shorten(name, 48)).font(theme::body(12.5)).color(p.fg));
        }
        if names.len() > 6 {
            ui.label(egui::RichText::new(format!("and {} more", names.len() - 6)).font(theme::body(12.0)).color(p.muted));
        }
    });
}

/// One job in the transfers list.
fn job_row(ui: &mut egui::Ui, p: &Palette, job: &mut Job) {
    let progress = &job.progress;
    let (done, total) = (progress.done_bytes.load(Relaxed), progress.total_bytes.load(Relaxed));
    let (started, paused) = (progress.started.load(Relaxed), progress.paused.load(Relaxed));

    // Work out the speed about twice a second, smoothed a little.
    let since = job.sampled.0.elapsed();
    if !started || paused {
        job.sampled = (Instant::now(), done);
    } else if since >= Duration::from_millis(500) {
        let rate = done.saturating_sub(job.sampled.1) as f64 / since.as_secs_f64();
        job.speed = if job.speed == 0.0 { rate } else { job.speed * 0.7 + rate * 0.3 };
        job.sampled = (Instant::now(), done);
    }

    ui.horizontal(|ui| {
        let cancelling = progress.cancel.load(Relaxed);
        let buttons = if cancelling { 0.0 } else if started { 56.0 } else { 28.0 };
        let label = egui::RichText::new(&job.label).font(theme::semibold(12.0));
        ui.add_sized([ui.available_width() - buttons, 20.0], egui::Label::new(label).truncate());
        if cancelling {
            return;
        }
        let small = |ui: &mut egui::Ui, symbol: &str, tip: &str| {
            ui.add(egui::Button::new(theme::icon(symbol, 10.0)).frame(false).min_size(egui::vec2(22.0, 20.0)))
                .on_hover_text(tip)
                .clicked()
        };
        if started && small(ui, if paused { glyph::PLAY } else { glyph::PAUSE }, if paused { "Resume" } else { "Pause" }) {
            progress.paused.store(!paused, Relaxed);
        }
        if small(ui, glyph::CANCEL, "Cancel") {
            progress.cancel.store(true, Relaxed);
            // A paused job has to wake up to notice.
            progress.paused.store(false, Relaxed);
        }
    });

    // The bar: a thin track that fills with the accent.
    let (bar, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 6.0), egui::Sense::hover());
    ui.painter().rect_filled(bar, 3.0, p.seg);
    if started && total > 0 {
        let fraction = (done as f32 / total as f32).clamp(0.0, 1.0);
        let filled = egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * fraction, bar.height()));
        ui.painter().rect_filled(filled, 3.0, p.accent);
    }

    let detail = if progress.cancel.load(Relaxed) {
        "Cancelling…".to_owned()
    } else if !started {
        "Waiting for its turn".to_owned()
    } else if total == 0 {
        format!("{} of {} items", progress.done_items.load(Relaxed), job.items)
    } else {
        let mut text = format!("{} of {}", util::human_size(done), util::human_size(total));
        if paused {
            text += " · paused";
        } else if job.speed > 1.0 {
            let left = (total.saturating_sub(done) as f64 / job.speed) as u64;
            text += &format!(" · {}/s · about {} left", util::human_size(job.speed as u64), util::human_duration(left));
        }
        text
    };
    ui.label(egui::RichText::new(detail).font(theme::body(11.0)).color(p.muted));
    if started && let Ok(current) = progress.current.lock() {
        let name = egui::RichText::new(util::shorten(&current, 52)).font(theme::body(11.0)).color(p.muted);
        ui.add(egui::Label::new(name).truncate());
    }
}
