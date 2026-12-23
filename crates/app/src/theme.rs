use egui::{self, Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, Stroke, Vec2, Visuals};
use poe2_price_core::{Confidence, Rarity};

pub const BG_DARK: Color32 = Color32::from_rgb(11, 13, 18);
pub const BG_HEADER: Color32 = Color32::from_rgb(16, 19, 27);
pub const BG_CARD: Color32 = Color32::from_rgb(20, 24, 34);
pub const BG_CARD_ALT: Color32 = Color32::from_rgb(26, 31, 44);
pub const BG_INPUT: Color32 = Color32::from_rgb(12, 15, 22);
pub const BORDER_OUTER: Color32 = Color32::from_rgb(76, 65, 45);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(40, 48, 66);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(238, 242, 249);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(144, 156, 178);

pub const GOLD: Color32 = Color32::from_rgb(226, 190, 88);
pub const GOLD_BG: Color32 = Color32::from_rgb(46, 38, 16);
pub const EMERALD: Color32 = Color32::from_rgb(34, 197, 134);
pub const EMERALD_BG: Color32 = Color32::from_rgb(14, 42, 33);
pub const CRIMSON: Color32 = Color32::from_rgb(239, 83, 80);
pub const CRIMSON_BG: Color32 = Color32::from_rgb(50, 20, 24);
pub const SKY: Color32 = Color32::from_rgb(72, 187, 248);
pub const SKY_BG: Color32 = Color32::from_rgb(16, 36, 54);
pub const AMBER: Color32 = Color32::from_rgb(245, 166, 65);
pub const AMBER_BG: Color32 = Color32::from_rgb(48, 34, 16);

pub const FONT_XS: f32 = 10.5;
pub const FONT_SM: f32 = 12.0;
pub const FONT_BODY: f32 = 13.5;

pub fn apply_poe2_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.window_fill = BG_HEADER;
    visuals.panel_fill = BG_DARK;
    visuals.faint_bg_color = BG_CARD;
    visuals.extreme_bg_color = BG_INPUT;
    visuals.code_bg_color = BG_INPUT;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_OUTER);
    visuals.window_corner_radius = CornerRadius::same(8);

    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

    visuals.widgets.inactive.bg_fill = Color32::from_rgb(24, 29, 41);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = BG_CARD_ALT;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, GOLD);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

    visuals.widgets.active.bg_fill = GOLD_BG;
    visuals.widgets.active.bg_stroke = Stroke::new(1.2_f32, GOLD);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, GOLD);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);

    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(226, 190, 88, 60);
    visuals.selection.stroke = Stroke::new(1.2_f32, GOLD);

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
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(10))
}

pub fn tinted_frame(fill: Color32, border: Color32) -> Frame {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(10, 7))
}

pub fn pill_track_frame() -> Frame {
    Frame::new()
        .fill(BG_INPUT)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(2))
}

pub fn pill_badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(0.8_f32, fg.gamma_multiply(0.5)))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(fg).size(FONT_XS).strong());
        });
}

pub fn segmented_btn(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .size(FONT_SM)
                .strong()
                .color(if active { GOLD } else { TEXT_MUTED }),
        )
        .fill(if active { GOLD_BG } else { Color32::TRANSPARENT })
        .stroke(Stroke::new(
            if active { 1.0_f32 } else { 0.0_f32 },
            if active { GOLD.gamma_multiply(0.8) } else { Color32::TRANSPARENT },
        ))
        .corner_radius(CornerRadius::same(5)),
    )
}

pub fn action_btn<'a>(
    label: &'a str,
    fg: Color32,
    bg: Color32,
    border: Color32,
) -> egui::Button<'a> {
    egui::Button::new(RichText::new(label).color(fg).size(FONT_SM).strong())
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(6))
}

pub fn rarity_accent(r: Rarity) -> (Color32, Color32) {
    match r {
        Rarity::Normal => (Color32::from_rgb(220, 224, 232), Color32::from_rgb(24, 27, 34)),
        Rarity::Magic => (Color32::from_rgb(138, 152, 255), Color32::from_rgb(20, 23, 44)),
        Rarity::Rare => (Color32::from_rgb(248, 228, 118), Color32::from_rgb(38, 34, 18)),
        Rarity::Unique => (Color32::from_rgb(224, 128, 56), Color32::from_rgb(40, 23, 15)),
        Rarity::Currency => (GOLD, Color32::from_rgb(36, 30, 18)),
        Rarity::Gem => (Color32::from_rgb(45, 200, 190), Color32::from_rgb(15, 36, 36)),
        Rarity::Other => (TEXT_PRIMARY, BG_CARD),
    }
}

pub fn confidence_colors(c: Confidence) -> (Color32, Color32) {
    match c {
        Confidence::High => (EMERALD, EMERALD_BG),
        Confidence::Medium => (GOLD, GOLD_BG),
        Confidence::Low => (AMBER, AMBER_BG),
        Confidence::None => (CRIMSON, CRIMSON_BG),
    }
}

/// Custom-painted horizontal price distribution bar showing Quick -> List (gold dot) -> High.
pub fn draw_price_range_bar(ui: &mut egui::Ui, quick_ex: f64, list_ex: f64, high_ex: f64) {
    if !quick_ex.is_finite() || !list_ex.is_finite() || !high_ex.is_finite() || high_ex <= quick_ex {
        return;
    }
    let width = ui.available_width().max(120.0);
    let height = 12.0;
    let (rect, _resp) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::hover());
    let painter = ui.painter();

    let bar_h = 5.0;
    let bar_y = rect.center().y - bar_h / 2.0;
    let track = Rect::from_min_size(Pos2::new(rect.left(), bar_y), Vec2::new(rect.width(), bar_h));
    painter.rect_filled(track, CornerRadius::same(3), BG_INPUT);
    painter.rect_stroke(
        track,
        CornerRadius::same(3),
        Stroke::new(0.8_f32, BORDER_SUBTLE),
        egui::StrokeKind::Inside,
    );

    let t = ((list_ex - quick_ex) / (high_ex - quick_ex)).clamp(0.0, 1.0) as f32;
    let fill_w = (rect.width() * t).max(6.0);
    let fill = Rect::from_min_size(Pos2::new(rect.left(), bar_y), Vec2::new(fill_w, bar_h));
    painter.rect_filled(fill, CornerRadius::same(3), EMERALD.gamma_multiply(0.65));

    let marker_x = (rect.left() + rect.width() * t).clamp(rect.left() + 5.0, rect.right() - 5.0);
    let center = Pos2::new(marker_x, rect.center().y);
    painter.circle_filled(center, 5.5, GOLD_BG);
    painter.circle_filled(center, 4.0, GOLD);
}
