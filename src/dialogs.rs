// What comes and goes: the progress bars of running jobs, the questions
// the app asks (name clashes, permanent delete), the batch-rename window,
// the list of what went wrong, and the Recycle Bin and Network windows.

use std::{
    path::PathBuf,
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant, UNIX_EPOCH},
};

use eframe::egui;

use crate::{
    App, Job,
    actions::Action,
    fsops,
    theme::{self, Palette, glyph},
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
        let Some(conflict) = &mut self.conflict else { return };
        egui::Window::new("Some names already exist")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                let count = conflict.clashes.len();
                ui.label(format!(
                    "{count} of the {} item(s) you are {} already exist{} in:",
                    conflict.request.sources.len(),
                    if conflict.request.cut { "moving" } else { "copying" },
                    if count == 1 { "s" } else { "" },
                ));
                ui.weak(conflict.request.dest_dir.display().to_string());
                ui.add_space(6.0);

                let row_height = ui.spacing().interact_size.y;
                egui::ScrollArea::vertical().max_height(220.0).show_rows(ui, row_height, count, |ui, range| {
                    for n in range {
                        ui.horizontal(|ui| {
                            let choice = &mut conflict.choices[n];
                            let label = |choice: Option<OnConflict>| match choice {
                                None => "Same as the rest",
                                Some(OnConflict::KeepBoth) => "Keep both",
                                Some(OnConflict::Replace) => "Replace",
                                Some(_) => "Skip",
                            };
                            egui::ComboBox::from_id_salt(("clash", n)).width(130.0).selected_text(label(*choice)).show_ui(
                                ui,
                                |ui| {
                                    let options =
                                        [None, Some(OnConflict::KeepBoth), Some(OnConflict::Replace), Some(OnConflict::Skip)];
                                    for option in options {
                                        ui.selectable_value(choice, option, label(option));
                                    }
                                },
                            );
                            ui.label(util::shorten(&conflict.clashes[n], 52));
                        });
                    }
                });
                ui.add_space(10.0);
                let own = conflict.choices.iter().filter(|c| c.is_some()).count();
                ui.weak(if own == 0 {
                    "For all of them:".to_owned()
                } else {
                    format!("For the other {}:", count - own)
                });
                ui.horizontal(|ui| {
                    let mut choose = |ui: &mut egui::Ui, label: &str, hint: &str, choice| {
                        if ui.button(label).on_hover_text(hint).clicked() {
                            actions.push(Action::ResolveConflict(choice));
                        }
                    };
                    choose(ui, "Keep both", "Add the new ones as \"name (2)\"", Some(OnConflict::KeepBoth));
                    choose(
                        ui,
                        "Replace",
                        "Replace the existing files; folders are merged. An existing file is only \
                         removed once its replacement has arrived in full.",
                        Some(OnConflict::Replace),
                    );
                    choose(ui, "Skip these", "Copy only the ones that don't clash", Some(OnConflict::Skip));
                    choose(ui, "Cancel", "Don't paste anything", None);
                });
            });
    }

    /// "Are you sure?" before deleting without the Recycle Bin.
    pub(crate) fn confirm_delete_dialog(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(paths) = &self.confirm_delete else { return };
        egui::Window::new("Delete permanently?")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("{} item(s) will be deleted for good, not sent to the Recycle Bin.", paths.len()),
                );
                ui.label("This cannot be undone.");
                ui.add_space(6.0);
                for path in paths.iter().take(6) {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ui.label(format!("•  {}", util::shorten(&name, 60)));
                }
                if paths.len() > 6 {
                    ui.weak(format!("…and {} more", paths.len() - 6));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Delete forever").clicked() {
                        actions.push(Action::ConfirmDelete(true));
                    }
                    // Escape is the safe answer; Enter deliberately does nothing.
                    if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        actions.push(Action::ConfirmDelete(false));
                    }
                });
            });
    }

    /// Rename several items in one go, with a preview of every new name.
    pub(crate) fn batch_rename_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(batch) = &mut self.batch else { return };
        let mut open = true;
        egui::Window::new(format!("Rename {} items", batch.items.len()))
            .id(egui::Id::new("batch_rename"))
            .open(&mut open)
            .collapsible(false)
            .default_size([520.0, 420.0])
            .show(ctx, |ui| {
                egui::Grid::new("batch_rename_fields").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                    ui.label("Find");
                    ui.add(egui::TextEdit::singleline(&mut batch.find).desired_width(280.0).hint_text("text to look for"));
                    ui.end_row();
                    ui.label("Replace with");
                    ui.add(egui::TextEdit::singleline(&mut batch.replace).desired_width(280.0));
                    ui.end_row();
                    ui.label("New name");
                    ui.add(egui::TextEdit::singleline(&mut batch.pattern).desired_width(280.0)).on_hover_text(
                        "{name} is the current name (after find and replace).\n{n} is a running number.\n\
                         Example: Holiday {n}",
                    );
                    ui.end_row();
                    ui.label("Numbers start at");
                    ui.add(egui::DragValue::new(&mut batch.start).range(0..=999_999));
                    ui.end_row();
                });
                ui.weak("{name} = current name   ·   {n} = running number   ·   extensions are kept");
                ui.separator();

                let plan = batch.plan();
                let row_height = ui.text_style_height(&egui::TextStyle::Body);
                let count = batch.items.len();
                egui::ScrollArea::vertical().max_height(240.0).auto_shrink(false).show_rows(
                    ui,
                    row_height,
                    count,
                    |ui, range| {
                        for n in range {
                            let new_name = batch.new_name(n);
                            let old_name = &batch.items[n].1;
                            ui.horizontal(|ui| {
                                ui.weak(util::shorten(old_name, 34));
                                ui.weak("→");
                                if new_name == *old_name {
                                    ui.weak("(unchanged)");
                                } else {
                                    ui.label(util::shorten(&new_name, 40));
                                }
                            });
                        }
                    },
                );
                ui.separator();
                ui.horizontal(|ui| {
                    let ready = plan.is_ok();
                    if ui.add_enabled(ready, egui::Button::new("Rename")).clicked() {
                        actions.push(Action::ApplyBatchRename);
                    }
                    if ui.button("Cancel").clicked() {
                        actions.push(Action::CancelBatchRename);
                    }
                    if let Err(problem) = plan {
                        ui.colored_label(ui.visuals().warn_fg_color, problem);
                    }
                });
            });
        if !open {
            actions.push(Action::CancelBatchRename);
        }
    }

    /// Everything that went wrong in the last job, with the reasons, and a
    /// button to try just those items again.
    pub(crate) fn report_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(report) = &self.report else { return };
        let mut open = true;
        egui::Window::new(format!("{} item(s) could not be done", report.failures.len()))
            .id(egui::Id::new("job_report"))
            .open(&mut open)
            .collapsible(false)
            .default_size([560.0, 320.0])
            .show(ctx, |ui| {
                ui.weak(&report.title);
                ui.separator();
                egui::ScrollArea::vertical().max_height(260.0).auto_shrink(false).show(ui, |ui| {
                    for failure in &report.failures {
                        ui.label(failure.path.display().to_string());
                        ui.colored_label(ui.visuals().warn_fg_color, format!("    {}", failure.error));
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if report.retry.is_some()
                        && ui.button("Try these again").on_hover_text("Only the ones listed here").clicked()
                    {
                        actions.push(Action::RetryFailed);
                    }
                    if ui.button("Close").clicked() {
                        actions.push(Action::CloseReport);
                    }
                });
            });
        if !open {
            actions.push(Action::CloseReport);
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

    /// The Recycle Bin as a window: what is in it, restore, delete for good.
    pub(crate) fn trash_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(bin) = &mut self.trash else { return };
        let mut open = true;
        egui::Window::new("Recycle Bin").open(&mut open).default_size([640.0, 420.0]).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let picked = bin.selected.len();
                if ui.add_enabled(picked > 0, egui::Button::new(format!("Restore ({picked})"))).clicked() {
                    actions.push(Action::TrashRestore);
                }
                if ui.add_enabled(picked > 0, egui::Button::new("Delete forever…")).clicked() {
                    bin.confirm = Some(false);
                }
                if ui.add_enabled(!bin.items.is_empty(), egui::Button::new("Empty Recycle Bin…")).clicked() {
                    bin.confirm = Some(true);
                }
                if ui.button("Refresh").clicked() {
                    actions.push(Action::OpenTrash);
                }
                if bin.loading {
                    ui.spinner();
                }
            });
            if let Some(everything) = bin.confirm {
                let count = if everything { bin.items.len() } else { bin.selected.len() };
                ui.horizontal(|ui| {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("Permanently delete {count} item(s)? This cannot be undone."),
                    );
                    if ui.button("Delete forever").clicked() {
                        actions.push(Action::TrashPurge(everything));
                        bin.confirm = None;
                    }
                    if ui.button("Keep").clicked() {
                        bin.confirm = None;
                    }
                });
            }
            ui.separator();
            if bin.items.is_empty() && !bin.loading {
                ui.weak("The Recycle Bin is empty.");
            }
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, 20.0, bin.items.len(), |ui, range| {
                for i in range {
                    let item = &bin.items[i];
                    ui.horizontal(|ui| {
                        let mut on = bin.selected.contains(&i);
                        if ui.checkbox(&mut on, util::shorten(&item.name.to_string_lossy(), 44)).changed() {
                            if on {
                                bin.selected.insert(i);
                            } else {
                                bin.selected.remove(&i);
                            }
                        }
                        let deleted = UNIX_EPOCH + Duration::from_secs(item.time_deleted.max(0) as u64);
                        ui.weak(format!(
                            "{}  ·  from {}",
                            util::format_time(Some(deleted)),
                            util::shorten(&item.original_parent.display().to_string(), 50)
                        ));
                    });
                }
            });
        });
        if !open {
            self.trash = None;
        }
    }

    /// Computers and shared folders found on the local network.
    pub(crate) fn network_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(net) = &mut self.network else { return };
        let mut open = true;
        let mut ask_shares = None;
        egui::Window::new("Network").open(&mut open).default_size([420.0, 360.0]).show(ctx, |ui| {
            ui.weak("You can also type a path such as \\\\server\\share in the address bar.");
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match &net.servers {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Looking for computers… this can take a while.");
                    });
                }
                Some(servers) if servers.is_empty() => {
                    ui.label("No computers found. Network discovery may be turned off in Windows.");
                }
                Some(servers) => {
                    for server in servers {
                        let is_open = net.open_server.as_deref() == Some(server.as_str());
                        if ui.selectable_label(is_open, with_icon(ui, glyph::DESKTOP, server)).clicked() {
                            ask_shares = Some(server.clone());
                        }
                        if is_open {
                            ui.indent(server, |ui| match &net.shares {
                                None => {
                                    ui.spinner();
                                }
                                Some(shares) if shares.is_empty() => {
                                    ui.weak("No shared folders visible.");
                                }
                                Some(shares) => {
                                    for share in shares {
                                        if ui.selectable_label(false, with_icon(ui, glyph::FOLDER, share)).clicked() {
                                            actions.push(Action::Go(PathBuf::from(share)));
                                        }
                                    }
                                }
                            });
                        }
                    }
                }
            });
        });
        if let Some(server) = ask_shares {
            net.open_server = Some(server.clone());
            net.shares = None;
            fsops::spawn_network_scan(Some(server), self.tx.clone(), ctx.clone());
        }
        if !open {
            self.network = None;
        }
    }
}

/// An accent icon followed by a name, as one label.
fn with_icon(ui: &egui::Ui, symbol: &str, text: &str) -> egui::text::LayoutJob {
    let p = Palette::of(ui);
    let mut job = egui::text::LayoutJob::default();
    job.append(symbol, 0.0, egui::TextFormat::simple(theme::icon_font(13.0), p.accent));
    job.append(text, 8.0, egui::TextFormat::simple(theme::body(13.0), p.fg));
    job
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
