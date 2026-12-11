// How the app looks: the Windows fonts it uses (Segoe UI and the Segoe
// Fluent Icons symbol font), the colours of the light and dark themes, the
// user's Windows accent colour, and a few drawing helpers shared by the
// views (truncated text, icons, the tinted folder picture).
//
// The look borrows from macOS Finder: a full-height sidebar in a soft grey,
// a white content area, zebra rows and a solid accent selection.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow, Stroke, Theme,
    text::{LayoutJob, TextWrapping},
};

/// Segoe Fluent Icons code points (Segoe MDL2 Assets on Windows 10 has the
/// same ones for nearly all of these).
pub mod glyph {
    pub const HOME: &str = "\u{E80F}";
    pub const CHEVRON_LEFT: &str = "\u{E76B}";
    pub const CHEVRON_RIGHT: &str = "\u{E76C}";
    pub const CHEVRON_DOWN: &str = "\u{E70D}";
    pub const CHEVRON_UP: &str = "\u{E70E}";
    pub const SEARCH: &str = "\u{E721}";
    pub const ADD: &str = "\u{E710}";
    pub const CANCEL: &str = "\u{E711}";
    pub const MORE: &str = "\u{E712}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const DOCUMENT: &str = "\u{E8A5}";
    pub const DOWNLOAD: &str = "\u{E896}";
    pub const PICTURE: &str = "\u{E8B9}";
    pub const AUDIO: &str = "\u{E8D6}";
    pub const VIDEO: &str = "\u{E714}";
    pub const DESKTOP: &str = "\u{E7F4}";
    pub const DRIVE: &str = "\u{EDA2}";
    pub const USB: &str = "\u{E88E}";
    pub const GLOBE: &str = "\u{E774}";
    pub const NETWORK: &str = "\u{E968}";
    pub const DELETE: &str = "\u{E74D}";
    pub const PIN: &str = "\u{E718}";
    pub const LIST: &str = "\u{E8FD}";
    pub const GRID: &str = "\u{E8A9}";
    pub const SORT: &str = "\u{E8CB}";
    pub const OPEN: &str = "\u{E8E5}";
    pub const COPY: &str = "\u{E8C8}";
    pub const ZIP: &str = "\u{F012}";
    pub const MINIMIZE: &str = "\u{E921}";
    pub const MAXIMIZE: &str = "\u{E922}";
    pub const RESTORE: &str = "\u{E923}";
    pub const CLOSE: &str = "\u{E8BB}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const PAUSE: &str = "\u{E769}";
    pub const PLAY: &str = "\u{E768}";
    pub const PERSON: &str = "\u{E77B}";
    pub const RENAME: &str = "\u{E8AC}";
    pub const UPDATE: &str = "\u{E777}";
}

/// The accent colour as 0xRRGGBB, read from Windows once at start-up.
static ACCENT: AtomicU32 = AtomicU32::new(0x005FB8);

/// The colours of one theme.
#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Sidebar.
    pub side: Color32,
    /// The list, grid and Home page.
    pub surf: Color32,
    /// Toolbar, tab strip of the active tab, path bar and status line.
    pub bar: Color32,
    /// The tab strip behind the inactive tabs.
    pub tabin: Color32,
    pub line: Color32,
    pub fg: Color32,
    pub muted: Color32,
    pub zebra: Color32,
    pub hover: Color32,
    /// The sidebar row of the place being shown.
    pub sidesel: Color32,
    /// Segmented control and search field.
    pub seg: Color32,
    pub segon: Color32,
    pub card: Color32,
    pub warn: Color32,
    /// Accent for icons and text on this theme's background.
    pub accent: Color32,
    /// Accent behind white text: selected rows, buttons that matter.
    pub accent_fill: Color32,
    pub on_accent: Color32,
    /// A selection in a window or pane that is not in use.
    pub sel_inactive: Color32,
}

impl Palette {
    pub fn of(ui: &egui::Ui) -> Self {
        Self::for_mode(ui.visuals().dark_mode)
    }

    pub fn for_mode(dark: bool) -> Self {
        let base = accent_base();
        if dark {
            Self {
                dark,
                side: hex(0x29292c),
                surf: hex(0x1e1e1e),
                bar: hex(0x2b2b2e),
                tabin: hex(0x232326),
                line: hex(0x3a3a3d),
                fg: hex(0xf5f5f7),
                muted: hex(0xa1a1a6),
                zebra: hex(0x242426),
                hover: Color32::from_white_alpha(16),
                sidesel: Color32::from_white_alpha(26),
                seg: hex(0x3a3a3d),
                segon: hex(0x5b5b60),
                card: hex(0x2a2a2d),
                warn: hex(0xff99a4),
                accent: accent_on_dark(base),
                accent_fill: base,
                on_accent: Color32::WHITE,
                sel_inactive: hex(0x464649),
            }
        } else {
            Self {
                dark,
                side: hex(0xe8e8ed),
                surf: hex(0xffffff),
                bar: hex(0xf6f6f8),
                tabin: hex(0xe4e4e9),
                line: hex(0xdcdce1),
                fg: hex(0x1d1d1f),
                muted: hex(0x636368),
                zebra: hex(0xf4f4f6),
                hover: Color32::from_black_alpha(13),
                sidesel: Color32::from_black_alpha(23),
                seg: hex(0xe6e6ea),
                segon: hex(0xffffff),
                card: hex(0xf4f4f6),
                warn: hex(0xc42b1c),
                accent: base,
                accent_fill: base,
                on_accent: Color32::WHITE,
                sel_inactive: hex(0xdcdce1),
            }
        }
    }
}

pub fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// `a` moved towards `b` by `t` (0 = a, 1 = b).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

/// Relative luminance as the contrast rules define it (0 = black, 1 = white).
fn luminance(c: Color32) -> f32 {
    let channel = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
}

/// The accent as picked in Windows, darkened if need be so that white text
/// on it stays readable (some accents, like yellow, are very light).
fn accent_base() -> Color32 {
    let mut c = hex(ACCENT.load(Ordering::Relaxed));
    for _ in 0..20 {
        if luminance(c) <= 0.18 {
            break;
        }
        c = mix(c, Color32::BLACK, 0.12);
    }
    c
}

/// The accent for icons and text on a dark background: lighter, the way
/// Windows itself does it (its default blue becomes a light sky blue).
fn accent_on_dark(base: Color32) -> Color32 {
    if base == hex(0x005fb8) { hex(0x60cdff) } else { mix(base, Color32::WHITE, 0.45) }
}

pub fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn icon_family() -> FontFamily {
    FontFamily::Name("icons".into())
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, semibold_family())
}

pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, icon_family())
}

pub fn body(size: f32) -> FontId {
    FontId::proportional(size)
}

/// An icon as text, for use in buttons and labels.
pub fn icon(glyph: &str, size: f32) -> egui::RichText {
    egui::RichText::new(glyph).family(icon_family()).size(size)
}

/// Text on one line, cut short with "…" if it is wider than `width`.
pub fn elided(painter: &egui::Painter, text: &str, font: FontId, color: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(width.max(1.0));
    painter.layout_job(job)
}

/// Paint `text` (cut short to `width`) with its left edge at `x`, centred on `y`.
pub fn text_left(painter: &egui::Painter, x: f32, y: f32, text: &str, font: FontId, color: Color32, width: f32) -> egui::Rect {
    let galley = elided(painter, text, font, color, width);
    let rect = egui::Rect::from_min_size(egui::pos2(x, y - galley.size().y / 2.0), galley.size());
    painter.galley(rect.min, galley, color);
    rect
}

/// Paint `text` (cut short to `width`) centred on (`x`, `y`).
pub fn text_center(painter: &egui::Painter, x: f32, y: f32, text: &str, font: FontId, color: Color32, width: f32) -> egui::Rect {
    let galley = elided(painter, text, font, color, width);
    let rect = egui::Rect::from_center_size(egui::pos2(x, y), galley.size());
    painter.galley(rect.min, galley, color);
    rect
}

/// Paint `text` (cut short to `width`) with its right edge at `x`, centred on `y`.
pub fn text_right(painter: &egui::Painter, x: f32, y: f32, text: &str, font: FontId, color: Color32, width: f32) {
    let galley = elided(painter, text, font, color, width);
    let pos = egui::pos2(x - galley.size().x, y - galley.size().y / 2.0);
    painter.galley(pos, galley, color);
}

/// What a push button is for, which sets its colour.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Plain,
    /// The usual answer: filled with the accent.
    Primary,
    /// An answer that loses something for good: filled red.
    Danger,
}

/// The red of a button that deletes for good (Windows' own error red).
const DANGER_FILL: Color32 = Color32::from_rgb(0xc4, 0x2b, 0x1c);

const BUTTON_H: f32 = 28.0;

fn button_font() -> FontId {
    body(13.0)
}

/// How wide a push button with this label is.
pub fn push_button_width(painter: &egui::Painter, label: &str) -> f32 {
    let text = painter.layout_no_wrap(label.to_owned(), button_font(), Color32::WHITE).size().x;
    (text + 28.0).max(80.0)
}

/// A rounded push button drawn in `rect`. A disabled one is greyed out and
/// can't be clicked.
pub fn push_button(ui: &mut egui::Ui, rect: egui::Rect, id: egui::Id, label: &str, tone: Tone, enabled: bool) -> egui::Response {
    let p = Palette::of(ui);
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let resp = ui.interact(rect, id, sense);
    let (fill, text) = match tone {
        Tone::Plain => (if p.dark { hex(0x48484c) } else { Color32::WHITE }, p.fg),
        Tone::Primary => (p.accent_fill, p.on_accent),
        Tone::Danger => (DANGER_FILL, Color32::WHITE),
    };
    let fill = if !enabled {
        p.seg
    } else if resp.is_pointer_button_down_on() {
        mix(fill, Color32::BLACK, 0.12)
    } else if resp.hovered() {
        mix(fill, if tone == Tone::Plain && !p.dark { Color32::BLACK } else { Color32::WHITE }, 0.06)
    } else {
        fill
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 7.0, fill);
    if tone == Tone::Plain && enabled {
        painter.rect_stroke(rect, 7.0, Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
    }
    let text = if enabled { text } else { p.muted.gamma_multiply(0.8) };
    text_center(painter, rect.center().x, rect.center().y, label, button_font(), text, rect.width() - 12.0);
    if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp }
}

/// A row of push buttons on the right of the space left in `ui`, in the
/// order given (left to right): (label, tone, enabled). Returns the one
/// clicked.
pub fn button_row(ui: &mut egui::Ui, buttons: &[(&str, Tone, bool)]) -> Option<usize> {
    let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), BUTTON_H), egui::Sense::hover());
    let mut right = row.max.x;
    let mut clicked = None;
    for (n, (label, tone, enabled)) in buttons.iter().enumerate().rev() {
        let width = push_button_width(ui.painter(), label);
        let rect = egui::Rect::from_min_max(egui::pos2(right - width, row.min.y), egui::pos2(right, row.max.y));
        right = rect.min.x - 8.0;
        if push_button(ui, rect, ui.id().with(("button_row", n)), label, *tone, *enabled).clicked() {
            clicked = Some(n);
        }
    }
    clicked
}

/// Make the menu being built look like a Mac menu: roomy rows that light
/// up in the accent colour under the mouse. Call first thing in a menu.
pub fn menu_look(ui: &mut egui::Ui) {
    let p = Palette::of(ui);
    let style = ui.style_mut();
    style.spacing.button_padding = egui::vec2(10.0, 3.0);
    style.spacing.item_spacing.y = 1.0;
    style.spacing.interact_size.y = 24.0;
    let w = &mut style.visuals.widgets;
    for state in [&mut w.hovered, &mut w.active] {
        state.weak_bg_fill = p.accent_fill;
        state.bg_fill = p.accent_fill;
        state.fg_stroke = Stroke::new(1.0, p.on_accent);
        state.bg_stroke = Stroke::NONE;
        state.corner_radius = CornerRadius::same(5);
        state.expansion = 0.0;
    }
    w.inactive.corner_radius = CornerRadius::same(5);
}

/// One entry of a menu. A shortcut written after two spaces in brackets,
/// as in "Rename  (F2)", goes on the right, greyed.
pub fn menu_item(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let (label, shortcut) = match text.split_once("  (") {
        Some((label, rest)) if rest.ends_with(')') => (label, &rest[..rest.len() - 1]),
        _ => (text, ""),
    };
    let mut button = egui::Button::new(label);
    if !shortcut.is_empty() {
        button = button.shortcut_text(shortcut);
    }
    ui.add_enabled(enabled, button).clicked()
}

/// Paint one icon glyph centred on `center`.
pub fn paint_icon(painter: &egui::Painter, center: egui::Pos2, glyph: &str, size: f32, color: Color32) {
    painter.text(center, egui::Align2::CENTER_CENTER, glyph, icon_font(size), color);
}

/// A folder drawn in two tones of the accent, with an optional symbol on
/// its front (the download arrow for Downloads and so on). Fits `rect`.
pub fn tinted_folder(painter: &egui::Painter, rect: egui::Rect, base: Color32, dark: bool, symbol: Option<&str>) {
    let (w, h) = (rect.width(), rect.height());
    let radius = (w * 0.09).round() as u8;
    // `base` is the accent itself (not the lighter text tint of the dark
    // theme); a dark window gets slightly deeper paper.
    let (back, front) = if dark { (0.3, 0.45) } else { (0.4, 0.58) };
    let back = mix(base, Color32::WHITE, back);
    let front = mix(base, Color32::WHITE, front);
    // The tab sticking up at the back, then the back panel, then the front.
    let tab = egui::Rect::from_min_size(rect.min, egui::vec2(w * 0.42, h * 0.3));
    painter.rect_filled(tab, CornerRadius::same(radius), back);
    let back_rect = egui::Rect::from_min_max(egui::pos2(rect.min.x, rect.min.y + h * 0.12), rect.max);
    painter.rect_filled(back_rect, CornerRadius::same(radius), back);
    let front_rect = egui::Rect::from_min_max(egui::pos2(rect.min.x, rect.min.y + h * 0.27), rect.max);
    painter.rect_filled(front_rect, CornerRadius::same(radius), front);
    if let Some(symbol) = symbol {
        let color = mix(base, Color32::BLACK, if dark { 0.35 } else { 0.2 });
        paint_icon(painter, front_rect.center(), symbol, (h * 0.36).round(), color);
    }
}

/// A sheet of paper with a folded corner: the stand-in picture for a file
/// that has no thumbnail. `lines` draws faint text lines on it.
pub fn page(painter: &egui::Painter, rect: egui::Rect, p: &Palette, lines: bool) {
    let fill = if p.dark { hex(0x3a3a3d) } else { Color32::WHITE };
    painter.add(Shadow { offset: [0, 1], blur: 6, spread: 0, color: Color32::from_black_alpha(40) }.as_shape(rect, 3));
    painter.rect(rect, 3.0, fill, Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
    if lines {
        let mut y = rect.min.y + rect.height() * 0.18;
        let mut n = 0;
        while y < rect.max.y - rect.height() * 0.12 {
            let short = if n % 4 == 3 { 0.45 } else { 0.0 };
            let x0 = rect.min.x + rect.width() * 0.16;
            let x1 = rect.max.x - rect.width() * (0.16 + short);
            painter.line_segment([egui::pos2(x0, y), egui::pos2(x1, y)], Stroke::new(1.0, p.line));
            y += rect.height() * 0.075;
            n += 1;
        }
    }
}

/// Load the fonts, read the accent colour and set up both themes. Called
/// once, before the first frame. The fonts are mapped from the Windows font
/// folder on the local disk; if one is missing, egui's own font stands in.
pub fn install(ctx: &egui::Context) {
    if let Some(rgb) = crate::win::accent_color() {
        ACCENT.store(rgb, Ordering::Relaxed);
    }
    ctx.set_fonts(fonts());
    ctx.all_styles_mut(|style| {
        use egui::{TextStyle, vec2};
        style.text_styles = [
            (TextStyle::Small, body(11.0)),
            (TextStyle::Body, body(13.0)),
            (TextStyle::Button, body(13.0)),
            (TextStyle::Heading, semibold(18.0)),
            (TextStyle::Monospace, FontId::monospace(12.0)),
        ]
        .into();
        style.spacing.item_spacing = vec2(8.0, 4.0);
        style.spacing.button_padding = vec2(8.0, 3.0);
        style.spacing.interact_size.y = 24.0;
        style.spacing.menu_margin = egui::Margin::same(6);
        style.spacing.window_margin = egui::Margin::same(14);
        style.spacing.scroll = egui::style::ScrollStyle::floating();
    });
    ctx.set_visuals_of(Theme::Light, visuals(false));
    ctx.set_visuals_of(Theme::Dark, visuals(true));
}

fn fonts() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let dir = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("Fonts");
    // Mapped, not read: a copy would be about 3 MB of the app's own memory,
    // and egui makes a second copy of a font it owns.
    let mut load = |key: &str, files: &[&str]| -> bool {
        let Some(bytes) = files.iter().find_map(|f| crate::win::map_file(&dir.join(f))) else { return false };
        defs.font_data.insert(key.to_owned(), Arc::new(FontData::from_static(bytes)));
        true
    };
    let regular = load("segoe", &["segoeui.ttf"]);
    let semibold = load("segoe-semibold", &["seguisb.ttf", "segoeuib.ttf"]);
    let icons = load("segoe-icons", &["SegoeIcons.ttf", "segmdl2.ttf"]);
    let mono = load("consolas", &["CascadiaMono.ttf", "consola.ttf"]);

    // egui's own fonts stay behind ours, for anything Segoe UI lacks (emoji).
    let fallback = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let with = |first: Option<&str>, rest: &[String]| -> Vec<String> {
        first.map(str::to_owned).into_iter().chain(rest.iter().cloned()).collect()
    };
    let main = with(regular.then_some("segoe"), &fallback);
    defs.families.insert(FontFamily::Proportional, main.clone());
    let strong = if semibold { with(Some("segoe-semibold"), &fallback) } else { main.clone() };
    defs.families.insert(semibold_family(), strong);
    defs.families.insert(icon_family(), with(icons.then_some("segoe-icons"), &fallback));
    if mono && let Some(list) = defs.families.get_mut(&FontFamily::Monospace) {
        list.insert(0, "consolas".to_owned());
    }
    defs
}

fn visuals(dark: bool) -> egui::Visuals {
    let p = Palette::for_mode(dark);
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    let corner = CornerRadius::same(6);

    v.panel_fill = p.surf;
    v.window_fill = if dark { hex(0x2a2a2d) } else { p.surf };
    v.window_stroke = Stroke::new(1.0, p.line);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(if dark { 110 } else { 45 }) };
    v.popup_shadow = Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if dark { 90 } else { 35 }) };
    v.window_highlight_topmost = false;
    v.faint_bg_color = p.zebra;
    v.extreme_bg_color = if dark { hex(0x161618) } else { hex(0xe9e9ee) };
    v.text_edit_bg_color = Some(if dark { hex(0x1c1c1e) } else { Color32::WHITE });
    v.code_bg_color = p.seg;
    v.error_fg_color = p.warn;
    v.warn_fg_color = if dark { hex(0xffc069) } else { hex(0xa85d00) };
    v.hyperlink_color = p.accent;
    v.weak_text_color = Some(p.muted);
    v.selection.bg_fill = if dark { mix(p.accent_fill, p.surf, 0.35) } else { mix(p.accent_fill, Color32::WHITE, 0.78) };
    v.selection.stroke = Stroke::new(1.0, if dark { Color32::WHITE } else { mix(p.accent_fill, Color32::BLACK, 0.15) });
    v.text_cursor.stroke = Stroke::new(2.0, p.accent);

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surf;
    w.noninteractive.weak_bg_fill = p.surf;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.fg);
    w.noninteractive.corner_radius = corner;

    w.inactive.weak_bg_fill = if dark { hex(0x3a3a3d) } else { Color32::WHITE };
    w.inactive.bg_fill = if dark { hex(0x3a3a3d) } else { hex(0xe6e6ea) };
    w.inactive.bg_stroke = Stroke::new(1.0, if dark { hex(0x48484c) } else { hex(0xd2d2d7) });
    w.inactive.fg_stroke = Stroke::new(1.0, p.fg);
    w.inactive.corner_radius = corner;

    w.hovered.weak_bg_fill = if dark { hex(0x47474b) } else { hex(0xf0f0f3) };
    w.hovered.bg_fill = if dark { hex(0x47474b) } else { hex(0xdcdce1) };
    w.hovered.bg_stroke = Stroke::new(1.0, if dark { hex(0x5a5a5f) } else { hex(0xc4c4ca) });
    w.hovered.fg_stroke = Stroke::new(1.5, p.fg);
    w.hovered.corner_radius = corner;
    w.hovered.expansion = 0.0;

    w.active.weak_bg_fill = if dark { hex(0x545458) } else { hex(0xe2e2e7) };
    w.active.bg_fill = if dark { hex(0x545458) } else { hex(0xd2d2d7) };
    w.active.bg_stroke = Stroke::new(1.0, p.accent);
    w.active.fg_stroke = Stroke::new(2.0, p.fg);
    w.active.corner_radius = corner;
    w.active.expansion = 0.0;

    w.open = w.hovered;
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_light_accent_is_darkened_until_white_text_reads_on_it() {
        ACCENT.store(0xffd400, Ordering::Relaxed); // a bright yellow
        assert!(luminance(accent_base()) <= 0.18);
        ACCENT.store(0x005fb8, Ordering::Relaxed);
        assert_eq!(accent_base(), hex(0x005fb8), "the default blue is left alone");
        assert_eq!(Palette::for_mode(true).accent, hex(0x60cdff));
    }

    #[test]
    fn mixing_goes_from_one_colour_to_the_other() {
        assert_eq!(mix(Color32::BLACK, Color32::WHITE, 0.0), Color32::BLACK);
        assert_eq!(mix(Color32::BLACK, Color32::WHITE, 1.0), Color32::WHITE);
        assert_eq!(mix(hex(0x000000), hex(0x646464), 0.5), hex(0x323232));
    }
}
