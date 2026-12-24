use egui::{self, Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, Stroke, Vec2, Visuals};
use poe2_price_core::{Confidence, Rarity};

// Unified Obsidian + Antique Brushed Gold design system.
pub const BG_DARK: Color32 = Color32::from_rgb(12, 13, 16);
pub const BG_SURFACE: Color32 = Color32::from_rgb(18, 20, 25);
pub const BG_ELEVATED: Color32 = Color32::from_rgb(25, 28, 36);
pub const BG_SLOT: Color32 = Color32::from_rgb(10, 11, 14);

pub const BORDER: Color32 = Color32::from_rgb(40, 44, 56);
pub const BORDER_OUTER: Color32 = Color32::from_rgb(78, 66, 46);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(234, 232, 226);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(154, 158, 168);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(106, 110, 122);

// Single brand accent.
pub const GOLD: Color32 = Color32::from_rgb(210, 178, 108);
pub const GOLD_DIM: Color32 = Color32::from_rgb(134, 112, 66);
pub const GOLD_BG: Color32 = Color32::from_rgb(36, 31, 20);

// Restrained semantic text tones (never loud neon boxes).
pub const STATUS_GOOD: Color32 = Color32::from_rgb(122, 194, 146);
pub const STATUS_WARN: Color32 = Color32::from_rgb(208, 162, 96);
pub const STATUS_BAD: Color32 = Color32::from_rgb(202, 108, 108);

pub const FONT_XS: f32 = 10.5;
pub const FONT_SM: f32 = 12.0;
pub const FONT_BODY: f32 = 13.5;

pub fn apply_poe2_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.window_fill = BG_SURFACE;
    visuals.panel_fill = BG_DARK;
    visuals.faint_bg_color = Color32::from_rgb(21, 23, 30);
    visuals.extreme_bg_color = BG_SLOT;
    visuals.code_bg_color = BG_SLOT;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_OUTER);
    visuals.window_corner_radius = CornerRadius::same(6);

    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(5);

    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(5);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(31, 35, 45);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, GOLD_DIM);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(5);

    visuals.widgets.active.bg_fill = GOLD_BG;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, GOLD);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, GOLD);
    visuals.widgets.active.corner_radius = CornerRadius::same(5);

    visuals.selection.bg_fill = GOLD_BG;
    visuals.selection.stroke = Stroke::new(1.0_f32, GOLD_DIM);

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(7.0, 6.0);
    style.spacing.button_padding = Vec2::new(9.0, 5.0);
    style.spacing.interact_size.y = 22.0;
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(FONT_BODY));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(12.5));
    style
        .text_styles
        .insert(egui::TextStyle::Small, egui::FontId::proportional(11.5));
    ctx.set_style(style);
}

pub fn card_frame() -> Frame {
    Frame::new()
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(10))
}

pub fn pill_track_frame() -> Frame {
    Frame::new()
        .fill(BG_SLOT)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::same(2))
}

pub fn meta_pill(ui: &mut egui::Ui, text: &str, fg: Color32) {
    Frame::new()
        .fill(BG_ELEVATED)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(text).color(fg).size(FONT_XS).strong())
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        });
}

pub fn segmented_btn(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .size(FONT_SM)
                .strong()
                .color(if active { GOLD } else { TEXT_SECONDARY }),
        )
        .fill(if active { GOLD_BG } else { Color32::TRANSPARENT })
        .stroke(Stroke::new(
            if active { 1.0_f32 } else { 0.0_f32 },
            if active { GOLD_DIM } else { Color32::TRANSPARENT },
        ))
        .corner_radius(CornerRadius::same(4)),
    )
}

pub fn primary_btn(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(GOLD).size(FONT_SM).strong())
        .fill(GOLD_BG)
        .stroke(Stroke::new(1.0_f32, GOLD_DIM))
        .corner_radius(CornerRadius::same(5))
}

pub fn secondary_btn(label: &str) -> egui::Button<'_> {
    egui::Button::new(
        RichText::new(label)
            .color(TEXT_PRIMARY)
            .size(FONT_SM)
            .strong(),
    )
    .fill(BG_ELEVATED)
    .stroke(Stroke::new(1.0_f32, BORDER))
    .corner_radius(CornerRadius::same(5))
}

pub fn danger_btn(label: &str) -> egui::Button<'_> {
    egui::Button::new(
        RichText::new(label)
            .color(STATUS_BAD)
            .size(FONT_SM)
            .strong(),
    )
    .fill(BG_ELEVATED)
    .stroke(Stroke::new(1.0_f32, BORDER))
    .corner_radius(CornerRadius::same(5))
}

pub fn rarity_color(r: Rarity) -> Color32 {
    match r {
        Rarity::Normal => Color32::from_rgb(206, 206, 206),
        Rarity::Magic => Color32::from_rgb(138, 146, 224),
        Rarity::Rare => Color32::from_rgb(232, 208, 118),
        Rarity::Unique => Color32::from_rgb(198, 122, 68),
        Rarity::Currency => GOLD,
        Rarity::Gem => Color32::from_rgb(82, 174, 168),
        Rarity::Other => TEXT_PRIMARY,
    }
}

pub fn confidence_color(c: Confidence) -> Color32 {
    match c {
        Confidence::High => STATUS_GOOD,
        Confidence::Medium => GOLD,
        Confidence::Low => STATUS_WARN,
        Confidence::None => STATUS_BAD,
    }
}

/// Uniform brushed-gold horizontal price distribution bar showing Quick -> List -> High.
pub fn draw_price_range_bar(ui: &mut egui::Ui, quick_ex: f64, list_ex: f64, high_ex: f64) {
    if !quick_ex.is_finite() || !list_ex.is_finite() || !high_ex.is_finite() || high_ex <= quick_ex {
        return;
    }
    let width = ui.available_width().max(120.0);
    let height = 12.0;
    let (rect, _resp) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::hover());
    let painter = ui.painter();

    let bar_h = 4.0;
    let bar_y = rect.center().y - bar_h / 2.0;
    let track = Rect::from_min_size(Pos2::new(rect.left(), bar_y), Vec2::new(rect.width(), bar_h));
    painter.rect_filled(track, CornerRadius::same(2), BG_SLOT);
    painter.rect_stroke(
        track,
        CornerRadius::same(2),
        Stroke::new(0.8_f32, BORDER),
        egui::StrokeKind::Inside,
    );

    let t = ((list_ex - quick_ex) / (high_ex - quick_ex)).clamp(0.0, 1.0) as f32;
    let fill_w = (rect.width() * t).max(6.0);
    let fill = Rect::from_min_size(Pos2::new(rect.left(), bar_y), Vec2::new(fill_w, bar_h));
    painter.rect_filled(fill, CornerRadius::same(2), GOLD_DIM);

    let marker_x = (rect.left() + rect.width() * t).clamp(rect.left() + 5.0, rect.right() - 5.0);
    let center = Pos2::new(marker_x, rect.center().y);
    painter.circle_filled(center, 5.0, BG_SLOT);
    painter.circle_filled(center, 3.6, GOLD);
}
