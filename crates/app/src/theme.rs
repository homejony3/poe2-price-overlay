use egui::{
    self, Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, Stroke, Vec2, Visuals,
};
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

// Single brand accent + forged gothic iron/bronze ornaments.
pub const GOLD: Color32 = Color32::from_rgb(210, 178, 108);
pub const GOLD_DIM: Color32 = Color32::from_rgb(134, 112, 66);
pub const GOLD_BG: Color32 = Color32::from_rgb(36, 31, 20);
pub const GOTHIC_LINE: Color32 = Color32::from_rgb(92, 76, 48);
pub const GOTHIC_FILIGREE: Color32 = Color32::from_rgb(168, 138, 82);
pub const GOTHIC_GLOW: Color32 = Color32::from_rgb(220, 188, 118);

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
    visuals.window_corner_radius = CornerRadius::same(2);

    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(2);

    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(2);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(31, 35, 45);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, GOLD_DIM);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(2);

    visuals.widgets.active.bg_fill = GOLD_BG;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, GOLD);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, GOLD);
    visuals.widgets.active.corner_radius = CornerRadius::same(2);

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
        .stroke(Stroke::new(1.0_f32, GOTHIC_LINE.gamma_multiply(0.85)))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::same(10))
}

fn paint_diamond(painter: &egui::Painter, center: Pos2, r: f32, fill: Color32) {
    let pts = vec![
        Pos2::new(center.x, center.y - r),
        Pos2::new(center.x + r, center.y),
        Pos2::new(center.x, center.y + r),
        Pos2::new(center.x - r, center.y),
    ];
    painter.add(egui::Shape::convex_polygon(pts, fill, Stroke::NONE));
}

/// Paints forged PoE 2 gothic inner hairline, chamfered L-corner brackets, and gold diamond studs.
pub fn paint_gothic_card_ornaments(painter: &egui::Painter, rect: Rect, corner_col: Color32) {
    if rect.width() < 28.0 || rect.height() < 24.0 {
        return;
    }
    let inner = rect.shrink(2.5);
    painter.rect_stroke(
        inner,
        CornerRadius::same(1),
        Stroke::new(0.8_f32, GOTHIC_LINE.gamma_multiply(0.35)),
        egui::StrokeKind::Inside,
    );

    let leg = 8.0_f32;
    let bev = 3.0_f32;
    let st = Stroke::new(1.3_f32, corner_col);
    let corners = [
        (rect.left_top(), 1.0_f32, 1.0_f32),
        (rect.right_top(), -1.0_f32, 1.0_f32),
        (rect.left_bottom(), 1.0_f32, -1.0_f32),
        (rect.right_bottom(), -1.0_f32, -1.0_f32),
    ];
    for (pt, sx, sy) in corners {
        painter.line_segment([pt, Pos2::new(pt.x + sx * leg, pt.y)], st);
        painter.line_segment([pt, Pos2::new(pt.x, pt.y + sy * leg)], st);
        painter.line_segment(
            [
                Pos2::new(pt.x + sx * bev, pt.y),
                Pos2::new(pt.x, pt.y + sy * bev),
            ],
            Stroke::new(0.9_f32, corner_col.gamma_multiply(0.7)),
        );
        paint_diamond(
            painter,
            Pos2::new(pt.x + sx * 1.5, pt.y + sy * 1.5),
            1.8,
            corner_col,
        );
    }
}

pub fn gothic_card<R>(
    ui: &mut egui::Ui,
    corner_col: Color32,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let resp = card_frame().show(ui, add_contents);
    paint_gothic_card_ornaments(ui.painter(), resp.response.rect, corner_col);
    resp
}

/// Paints an ornate forged-iron outer border with corner finials and center crests over the overlay window.
pub fn paint_gothic_window_frame(ctx: &egui::Context) {
    let rect = ctx.content_rect();
    if rect.width() < 60.0 || rect.height() < 60.0 {
        return;
    }
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("gothic_window_frame"),
    ));
    painter.rect_stroke(
        rect,
        CornerRadius::same(1),
        Stroke::new(1.2_f32, BORDER_OUTER),
        egui::StrokeKind::Inside,
    );
    painter.rect_stroke(
        rect.shrink(3.5),
        CornerRadius::same(1),
        Stroke::new(0.8_f32, GOTHIC_LINE.gamma_multiply(0.45)),
        egui::StrokeKind::Inside,
    );

    let leg = 16.0_f32;
    let step = 10.0_f32;
    let st_outer = Stroke::new(1.8_f32, GOTHIC_FILIGREE);
    let st_inner = Stroke::new(1.0_f32, GOTHIC_LINE);
    let corners = [
        (rect.left_top(), 1.0_f32, 1.0_f32),
        (rect.right_top(), -1.0_f32, 1.0_f32),
        (rect.left_bottom(), 1.0_f32, -1.0_f32),
        (rect.right_bottom(), -1.0_f32, -1.0_f32),
    ];
    for (pt, sx, sy) in corners {
        let p = Pos2::new(pt.x + sx * 1.0, pt.y + sy * 1.0);
        painter.line_segment([p, Pos2::new(p.x + sx * leg, p.y)], st_outer);
        painter.line_segment([p, Pos2::new(p.x, p.y + sy * leg)], st_outer);
        let q = Pos2::new(pt.x + sx * 4.5, pt.y + sy * 4.5);
        painter.line_segment([q, Pos2::new(q.x + sx * step, q.y)], st_inner);
        painter.line_segment([q, Pos2::new(q.x, q.y + sy * step)], st_inner);
        paint_diamond(
            &painter,
            Pos2::new(pt.x + sx * 2.5, pt.y + sy * 2.5),
            2.6,
            GOTHIC_GLOW,
        );
    }

    // Subtle top-center and bottom-center diamond crests.
    for y in [rect.top() + 1.5, rect.bottom() - 1.5] {
        let cx = rect.center().x;
        let crest_st = Stroke::new(1.0_f32, GOTHIC_LINE);
        painter.line_segment([Pos2::new(cx - 22.0, y), Pos2::new(cx - 4.0, y)], crest_st);
        painter.line_segment([Pos2::new(cx + 4.0, y), Pos2::new(cx + 22.0, y)], crest_st);
        paint_diamond(&painter, Pos2::new(cx, y), 2.5, GOTHIC_FILIGREE);
    }

    // Subtle bottom-right diagonal resize grip.
    let rb = rect.right_bottom();
    let grip_st = Stroke::new(1.0_f32, GOTHIC_FILIGREE.gamma_multiply(0.75));
    for d in [6.0_f32, 10.0_f32, 14.0_f32] {
        painter.line_segment(
            [
                Pos2::new(rb.x - d, rb.y - 3.0),
                Pos2::new(rb.x - 3.0, rb.y - d),
            ],
            grip_st,
        );
    }
}

/// Horizontal bronze divider split around a centered gold diamond.
pub fn gothic_divider(ui: &mut egui::Ui) {
    let w = ui.available_width().max(40.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 8.0), egui::Sense::hover());
    let p = ui.painter();
    let y = rect.center().y;
    let cx = rect.center().x;
    let st = Stroke::new(1.0_f32, GOTHIC_LINE.gamma_multiply(0.75));
    if w > 24.0 {
        p.line_segment([Pos2::new(rect.left(), y), Pos2::new(cx - 6.0, y)], st);
        p.line_segment([Pos2::new(cx + 6.0, y), Pos2::new(rect.right(), y)], st);
    }
    paint_diamond(p, Pos2::new(cx, y), 2.5, GOTHIC_FILIGREE);
}

pub fn pill_track_frame() -> Frame {
    Frame::new()
        .fill(BG_SLOT)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::same(2))
}

pub fn meta_pill(ui: &mut egui::Ui, text: &str, fg: Color32) {
    Frame::new()
        .fill(BG_ELEVATED)
        .stroke(Stroke::new(1.0_f32, GOTHIC_LINE.gamma_multiply(0.65)))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(text).color(fg).size(FONT_XS).strong())
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        });
}

pub fn format_affix_tier_tooltip(tag: &str) -> String {
    tag.split('+')
        .map(|tok| {
            let t = tok.trim();
            let mut chars = t.chars();
            let lead = chars.next().map(|c| c.to_ascii_uppercase());
            let rest: String = chars.collect();
            let has_num = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
            match (lead, has_num) {
                (Some('P'), true) => format!("Prefix · Tier {}", rest),
                (Some('P'), false) if rest.is_empty() => "Prefix".to_string(),
                (Some('S'), true) => format!("Suffix · Tier {}", rest),
                (Some('S'), false) if rest.is_empty() => "Suffix".to_string(),
                (Some('T'), true) => format!("Tier {}", rest),
                _ => t.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Renders a subtle translucent prefix/suffix tier badge (e.g. `P1`, `S2`, `P1+P3`).
pub fn affix_tier_mark(ui: &mut egui::Ui, tag: &str) {
    let lead = tag
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('T');
    let best_tier: Option<u32> = tag
        .split('+')
        .filter_map(|tok| {
            let digits: String = tok.chars().filter(|c| c.is_ascii_digit()).collect();
            digits.parse::<u32>().ok()
        })
        .min();

    let (fg_a, fill_a, border_a) = if best_tier == Some(1) {
        (235, 34, 115)
    } else if best_tier.is_some_and(|t| t >= 5) {
        (148, 16, 44)
    } else {
        (208, 24, 72)
    };

    let (fg, fill, border) = match lead {
        'P' => (
            Color32::from_rgba_unmultiplied(154, 204, 246, fg_a),
            Color32::from_rgba_unmultiplied(56, 122, 188, fill_a),
            Color32::from_rgba_unmultiplied(118, 178, 232, border_a),
        ),
        'S' => (
            Color32::from_rgba_unmultiplied(232, 192, 122, fg_a),
            Color32::from_rgba_unmultiplied(194, 146, 68, fill_a),
            Color32::from_rgba_unmultiplied(212, 170, 96, border_a),
        ),
        _ => (
            Color32::from_rgba_unmultiplied(178, 182, 194, fg_a),
            Color32::from_rgba_unmultiplied(112, 118, 132, fill_a),
            Color32::from_rgba_unmultiplied(142, 148, 164, border_a),
        ),
    };

    let resp = Frame::new()
        .fill(fill)
        .stroke(Stroke::new(0.75_f32, border))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(4, 0))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(tag).color(fg).size(9.5).strong())
                    .selectable(false)
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        })
        .response;
    resp.on_hover_text(format_affix_tier_tooltip(tag));
}

pub fn segmented_btn(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .size(FONT_SM)
                .strong()
                .color(if active { GOLD } else { TEXT_SECONDARY }),
        )
        .fill(if active {
            GOLD_BG
        } else {
            Color32::TRANSPARENT
        })
        .stroke(Stroke::new(
            if active { 1.0_f32 } else { 0.0_f32 },
            if active {
                GOLD_DIM
            } else {
                Color32::TRANSPARENT
            },
        ))
        .corner_radius(CornerRadius::same(2)),
    )
}

pub fn primary_btn(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(GOLD).size(FONT_SM).strong())
        .fill(GOLD_BG)
        .stroke(Stroke::new(1.0_f32, GOLD_DIM))
        .corner_radius(CornerRadius::same(2))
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
    .corner_radius(CornerRadius::same(2))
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
    .corner_radius(CornerRadius::same(2))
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
    if !quick_ex.is_finite() || !list_ex.is_finite() || !high_ex.is_finite() || high_ex <= quick_ex
    {
        return;
    }
    let width = ui.available_width().max(120.0);
    let height = 12.0;
    let (rect, _resp) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::hover());
    let painter = ui.painter();

    let bar_h = 4.0;
    let bar_y = rect.center().y - bar_h / 2.0;
    let track = Rect::from_min_size(
        Pos2::new(rect.left(), bar_y),
        Vec2::new(rect.width(), bar_h),
    );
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
