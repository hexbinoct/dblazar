//! Design tokens and themes, plus the few painting helpers that give DBlazar its
//! cyberpunk look: chamfered (cut-corner) panels and tabs, neon strokes with a soft glow,
//! and HUD-style uppercase labels. All colours come from a [`Theme`]; nothing else in the
//! UI hard-codes a colour.

use egui::{
    Color32, CornerRadius, FontFamily, FontId, Painter, Pos2, Rect, Shadow, Stroke, StrokeKind, TextStyle, Visuals,
    pos2,
};

/// Syntax colours for the SQL editor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Syntax {
    pub keyword: Color32,
    pub function: Color32,
    pub type_: Color32,
    pub ident: Color32,
    pub quoted: Color32,
    pub string: Color32,
    pub number: Color32,
    pub comment: Color32,
    pub variable: Color32,
    pub operator: Color32,
    pub punct: Color32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    pub dark: bool,
    /// Deepest background (window, behind everything).
    pub bg: Color32,
    /// Toolbars, sidebar, status bar.
    pub panel: Color32,
    /// Editor and grid background.
    pub surface: Color32,
    /// Inputs, grid header, hovered things.
    pub raised: Color32,
    pub border: Color32,
    pub border_soft: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_faint: Color32,
    /// Primary neon.
    pub accent: Color32,
    /// Secondary neon (highlights, the active tab's cut corner, sort arrows).
    pub accent2: Color32,
    /// Text drawn on an `accent` fill.
    pub on_accent: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub danger: Color32,
    pub selection: Color32,
    pub row_alt: Color32,
    pub row_hover: Color32,
    pub numeric: Color32,
    pub null: Color32,
    /// Neon glow around accents (off for the calm themes).
    pub glow: bool,
    pub syntax: Syntax,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const THEMES: &[Theme] = &[
    // Default: cyan + magenta neon on near-black blue.
    Theme {
        id: "neon-night",
        name: "Neon Night",
        dark: true,
        bg: rgb(0x05060c),
        panel: rgb(0x0a0d18),
        surface: rgb(0x070912),
        raised: rgb(0x111628),
        border: rgb(0x1f2a44),
        border_soft: rgb(0x141b2e),
        text: rgb(0xd8e6ff),
        text_dim: rgb(0x8a9bc0),
        text_faint: rgb(0x55628a),
        accent: rgb(0x00e5ff),
        accent2: rgb(0xff2bd6),
        on_accent: rgb(0x020309),
        ok: rgb(0x39ff9c),
        warn: rgb(0xf5ff3b),
        danger: rgb(0xff3b6b),
        selection: rgb(0x0f3b52),
        row_alt: rgb(0x0a0e1a),
        row_hover: rgb(0x131b30),
        numeric: rgb(0x7af7ff),
        null: rgb(0x55628a),
        glow: true,
        syntax: Syntax {
            keyword: rgb(0xff4fd8),
            function: rgb(0x00e5ff),
            type_: rgb(0xb18cff),
            ident: rgb(0xd8e6ff),
            quoted: rgb(0xffd166),
            string: rgb(0x9dff6b),
            number: rgb(0xf5ff3b),
            comment: rgb(0x55628a),
            variable: rgb(0xff9e5e),
            operator: rgb(0x00e5ff),
            punct: rgb(0x8a9bc0),
        },
    },
    // Purple dusk with hot pink and sunset orange.
    Theme {
        id: "synthwave",
        name: "Synthwave '84",
        dark: true,
        bg: rgb(0x120720),
        panel: rgb(0x1a0b2e),
        surface: rgb(0x150926),
        raised: rgb(0x24113d),
        border: rgb(0x3d1f63),
        border_soft: rgb(0x2a1546),
        text: rgb(0xf3e8ff),
        text_dim: rgb(0xb79ad6),
        text_faint: rgb(0x7a5c9e),
        accent: rgb(0xff3cac),
        accent2: rgb(0x2bd2ff),
        on_accent: rgb(0x14051f),
        ok: rgb(0x72f1b8),
        warn: rgb(0xfede5d),
        danger: rgb(0xfe4450),
        selection: rgb(0x4a1e6b),
        row_alt: rgb(0x180a2b),
        row_hover: rgb(0x2a1446),
        numeric: rgb(0xf97e72),
        null: rgb(0x7a5c9e),
        glow: true,
        syntax: Syntax {
            keyword: rgb(0xfede5d),
            function: rgb(0x36f9f6),
            type_: rgb(0xff8b39),
            ident: rgb(0xf3e8ff),
            quoted: rgb(0xff7edb),
            string: rgb(0xff8b39),
            number: rgb(0xf97e72),
            comment: rgb(0x848bbd),
            variable: rgb(0x72f1b8),
            operator: rgb(0xfede5d),
            punct: rgb(0xb79ad6),
        },
    },
    // Green phosphor terminal.
    Theme {
        id: "matrix",
        name: "Matrix",
        dark: true,
        bg: rgb(0x000400),
        panel: rgb(0x020a03),
        surface: rgb(0x010601),
        raised: rgb(0x07160a),
        border: rgb(0x0f3317),
        border_soft: rgb(0x0a2010),
        text: rgb(0xb6ffc4),
        text_dim: rgb(0x5fbf72),
        text_faint: rgb(0x2f6b3a),
        accent: rgb(0x00ff66),
        accent2: rgb(0xc6ff00),
        on_accent: rgb(0x001a08),
        ok: rgb(0x00ff66),
        warn: rgb(0xe8ff4a),
        danger: rgb(0xff4d4d),
        selection: rgb(0x0b3a17),
        row_alt: rgb(0x020c04),
        row_hover: rgb(0x0a1f0e),
        numeric: rgb(0x7dff9e),
        null: rgb(0x2f6b3a),
        glow: true,
        syntax: Syntax {
            keyword: rgb(0x00ff66),
            function: rgb(0xc6ff00),
            type_: rgb(0x5fffb0),
            ident: rgb(0xb6ffc4),
            quoted: rgb(0xe8ff4a),
            string: rgb(0x8cffb0),
            number: rgb(0xe8ff4a),
            comment: rgb(0x2f6b3a),
            variable: rgb(0xd0ff7a),
            operator: rgb(0x00ff66),
            punct: rgb(0x5fbf72),
        },
    },
    // Amber CRT.
    Theme {
        id: "amber",
        name: "Amber Terminal",
        dark: true,
        bg: rgb(0x080500),
        panel: rgb(0x100a02),
        surface: rgb(0x0b0701),
        raised: rgb(0x1c1205),
        border: rgb(0x3d2a0a),
        border_soft: rgb(0x2a1d07),
        text: rgb(0xffd9a0),
        text_dim: rgb(0xc28a3c),
        text_faint: rgb(0x7a5520),
        accent: rgb(0xffb000),
        accent2: rgb(0xff5e00),
        on_accent: rgb(0x150c00),
        ok: rgb(0xb8ff5e),
        warn: rgb(0xffe14d),
        danger: rgb(0xff4a3d),
        selection: rgb(0x4a3008),
        row_alt: rgb(0x0e0902),
        row_hover: rgb(0x221607),
        numeric: rgb(0xffcf66),
        null: rgb(0x7a5520),
        glow: true,
        syntax: Syntax {
            keyword: rgb(0xffb000),
            function: rgb(0xff8a3d),
            type_: rgb(0xffcf66),
            ident: rgb(0xffd9a0),
            quoted: rgb(0xffe9c2),
            string: rgb(0xe8c27a),
            number: rgb(0xff5e00),
            comment: rgb(0x7a5520),
            variable: rgb(0xffe14d),
            operator: rgb(0xffb000),
            punct: rgb(0xc28a3c),
        },
    },
    // Cold steel and ice blue.
    Theme {
        id: "ice-blade",
        name: "Ice Blade",
        dark: true,
        bg: rgb(0x0b0f14),
        panel: rgb(0x111821),
        surface: rgb(0x0d131a),
        raised: rgb(0x18222e),
        border: rgb(0x2a3a4c),
        border_soft: rgb(0x1c2733),
        text: rgb(0xe6f1ff),
        text_dim: rgb(0x98aec7),
        text_faint: rgb(0x5f7690),
        accent: rgb(0x7fdbff),
        accent2: rgb(0xffffff),
        on_accent: rgb(0x07131c),
        ok: rgb(0x6effc6),
        warn: rgb(0xffd479),
        danger: rgb(0xff6b81),
        selection: rgb(0x1d3c55),
        row_alt: rgb(0x101720),
        row_hover: rgb(0x1a2532),
        numeric: rgb(0xa5e7ff),
        null: rgb(0x5f7690),
        glow: true,
        syntax: Syntax {
            keyword: rgb(0x7fdbff),
            function: rgb(0xc3a6ff),
            type_: rgb(0x8bf0d0),
            ident: rgb(0xe6f1ff),
            quoted: rgb(0xffd479),
            string: rgb(0xb5f5a0),
            number: rgb(0xffb38a),
            comment: rgb(0x5f7690),
            variable: rgb(0xffa3d1),
            operator: rgb(0x7fdbff),
            punct: rgb(0x98aec7),
        },
    },
    // Light: off-white with cyan/magenta accents.
    Theme {
        id: "daylight",
        name: "Daylight Grid",
        dark: false,
        bg: rgb(0xe9edf3),
        panel: rgb(0xf4f6fa),
        surface: rgb(0xffffff),
        raised: rgb(0xe6ebf2),
        border: rgb(0xc4cdda),
        border_soft: rgb(0xdde3eb),
        text: rgb(0x111827),
        text_dim: rgb(0x4b5567),
        text_faint: rgb(0x8590a3),
        accent: rgb(0x00739a),
        accent2: rgb(0xc2188f),
        on_accent: rgb(0xffffff),
        ok: rgb(0x0a8a4f),
        warn: rgb(0x9a6b00),
        danger: rgb(0xc62845),
        selection: rgb(0xbfe6f5),
        row_alt: rgb(0xf6f8fb),
        row_hover: rgb(0xe8f4fa),
        numeric: rgb(0x0b5cad),
        null: rgb(0x8590a3),
        glow: false,
        syntax: Syntax {
            keyword: rgb(0xb0167f),
            function: rgb(0x0077a3),
            type_: rgb(0x6d3fc4),
            ident: rgb(0x111827),
            quoted: rgb(0x8a5a00),
            string: rgb(0x217a2b),
            number: rgb(0xb35900),
            comment: rgb(0x8590a3),
            variable: rgb(0xb3361b),
            operator: rgb(0x0077a3),
            punct: rgb(0x4b5567),
        },
    },
    // Calm, no neon: for long sessions.
    Theme {
        id: "graphite",
        name: "Graphite",
        dark: true,
        bg: rgb(0x16181d),
        panel: rgb(0x1b1e24),
        surface: rgb(0x16181d),
        raised: rgb(0x252a33),
        border: rgb(0x343b47),
        border_soft: rgb(0x262b33),
        text: rgb(0xe6e9ef),
        text_dim: rgb(0xa6adbb),
        text_faint: rgb(0x6b7385),
        accent: rgb(0x4c8dff),
        accent2: rgb(0xe2b341),
        on_accent: rgb(0x0b1220),
        ok: rgb(0x4ec9a3),
        warn: rgb(0xe2b341),
        danger: rgb(0xff6b6b),
        selection: rgb(0x2b3a55),
        row_alt: rgb(0x1a1d23),
        row_hover: rgb(0x242a34),
        numeric: rgb(0x9cdcfe),
        null: rgb(0x6b7385),
        glow: false,
        syntax: Syntax {
            keyword: rgb(0xc678dd),
            function: rgb(0x61afef),
            type_: rgb(0xe5c07b),
            ident: rgb(0xe6e9ef),
            quoted: rgb(0xd19a66),
            string: rgb(0x98c379),
            number: rgb(0xd19a66),
            comment: rgb(0x7d8799),
            variable: rgb(0xe06c75),
            operator: rgb(0x56b6c2),
            punct: rgb(0xa6adbb),
        },
    },
];

pub const DEFAULT_THEME: &str = "neon-night";

impl Theme {
    /// A theme by id; unknown ids fall back to the default.
    pub fn by_id(id: &str) -> &'static Theme {
        THEMES
            .iter()
            .find(|t| t.id == id)
            .or_else(|| THEMES.first())
            .unwrap_or(&THEMES[0])
    }

    /// The theme for this frame (stored in egui's memory by [`apply`]).
    pub fn current(ctx: &egui::Context) -> Theme {
        ctx.data(|d| d.get_temp::<Theme>(egui::Id::unique("dblazar-theme")))
            .unwrap_or(THEMES[0])
    }
}

/// Font families registered by `fonts::install`.
pub const UI_FAMILY: &str = "dblazar-ui";
pub const MONO_FAMILY: &str = "dblazar-mono";
pub const HUD_FAMILY: &str = "dblazar-hud";

pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MONO_FAMILY.into()))
}

pub fn hud(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(HUD_FAMILY.into()))
}

/// Push the theme into egui's visuals and text styles.
pub fn apply(ctx: &egui::Context, t: &Theme, ui_size: f32) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("dblazar-theme"), *t));
    let mut v = if t.dark { Visuals::dark() } else { Visuals::light() };
    let r = CornerRadius::same(2);
    v.override_text_color = Some(t.text);
    v.weak_text_color = Some(t.text_dim);
    v.hyperlink_color = t.accent;
    v.faint_bg_color = t.row_alt;
    v.extreme_bg_color = t.surface;
    v.text_edit_bg_color = Some(t.surface);
    v.code_bg_color = t.raised;
    v.warn_fg_color = t.warn;
    v.error_fg_color = t.danger;
    v.window_fill = t.panel;
    v.panel_fill = t.panel;
    v.window_stroke = Stroke::new(1.0, t.accent.gamma_multiply(0.55));
    v.window_corner_radius = CornerRadius::same(3);
    v.menu_corner_radius = CornerRadius::same(2);
    let shadow_col = if t.dark {
        Color32::from_black_alpha(160)
    } else {
        Color32::from_black_alpha(50)
    };
    v.window_shadow = Shadow {
        offset: [0, 6],
        blur: 22,
        spread: 0,
        color: shadow_col,
    };
    v.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 14,
        spread: 0,
        color: shadow_col,
    };
    v.selection.bg_fill = t.selection;
    v.selection.stroke = Stroke::new(1.0, t.accent);
    v.text_cursor.stroke = Stroke::new(2.0, t.accent);
    v.striped = true;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = t.panel;
    w.noninteractive.weak_bg_fill = t.panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, t.border_soft);
    w.noninteractive.fg_stroke = Stroke::new(1.0, t.text);
    w.noninteractive.corner_radius = r;
    w.inactive.bg_fill = t.raised;
    w.inactive.weak_bg_fill = t.raised;
    w.inactive.bg_stroke = Stroke::new(1.0, t.border);
    w.inactive.fg_stroke = Stroke::new(1.0, t.text);
    w.inactive.corner_radius = r;
    w.hovered.bg_fill = t.row_hover;
    w.hovered.weak_bg_fill = t.row_hover;
    w.hovered.bg_stroke = Stroke::new(1.0, t.accent);
    w.hovered.fg_stroke = Stroke::new(1.5, t.text);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    w.active.bg_fill = t.selection;
    w.active.weak_bg_fill = t.selection;
    w.active.bg_stroke = Stroke::new(1.0, t.accent2);
    w.active.fg_stroke = Stroke::new(1.5, t.text);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open.bg_fill = t.raised;
    w.open.weak_bg_fill = t.raised;
    w.open.bg_stroke = Stroke::new(1.0, t.accent);
    w.open.fg_stroke = Stroke::new(1.0, t.text);
    w.open.corner_radius = r;
    ctx.set_visuals(v);

    ctx.global_style_mut(|s| {
        let ui = FontFamily::Name(UI_FAMILY.into());
        s.text_styles = [
            (TextStyle::Small, FontId::new(ui_size - 2.0, ui.clone())),
            (TextStyle::Body, FontId::new(ui_size, ui.clone())),
            (TextStyle::Button, FontId::new(ui_size, ui.clone())),
            (
                TextStyle::Heading,
                FontId::new(ui_size + 5.0, FontFamily::Name(HUD_FAMILY.into())),
            ),
            (TextStyle::Monospace, mono(ui_size)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(6.0, 4.0);
        s.spacing.button_padding = egui::vec2(8.0, 3.0);
        s.spacing.interact_size.y = ui_size + 8.0;
        s.spacing.scroll.bar_width = 8.0;
        s.spacing.scroll.floating = false;
    });
}

// ------------------------------------------------------------------ painting helpers

/// The 8 points of `rect` with its top-left and bottom-right corners cut by `cut`
/// (the classic sci-fi panel shape).
pub fn chamfer_points(rect: Rect, cut: f32) -> Vec<Pos2> {
    let c = cut.min(rect.width() / 2.0).min(rect.height() / 2.0).max(0.0);
    vec![
        pos2(rect.left() + c, rect.top()),
        pos2(rect.right(), rect.top()),
        pos2(rect.right(), rect.bottom() - c),
        pos2(rect.right() - c, rect.bottom()),
        pos2(rect.left(), rect.bottom()),
        pos2(rect.left(), rect.top() + c),
    ]
}

/// Fill + outline a chamfered rectangle.
pub fn chamfer_rect(p: &Painter, rect: Rect, cut: f32, fill: Color32, stroke: Stroke) {
    p.add(egui::Shape::convex_polygon(chamfer_points(rect, cut), fill, stroke));
}

/// A neon stroke: soft wide glow under a crisp line (glow only when the theme has it).
pub fn neon_line(p: &Painter, t: &Theme, a: Pos2, b: Pos2, color: Color32, width: f32) {
    if t.glow {
        p.line_segment([a, b], Stroke::new(width + 4.0, color.gamma_multiply(0.12)));
        p.line_segment([a, b], Stroke::new(width + 2.0, color.gamma_multiply(0.25)));
    }
    p.line_segment([a, b], Stroke::new(width, color));
}

/// A glowing outline around `rect`.
pub fn neon_outline(p: &Painter, t: &Theme, rect: Rect, color: Color32) {
    if t.glow {
        p.rect_stroke(
            rect.expand(1.5),
            CornerRadius::same(3),
            Stroke::new(3.0, color.gamma_multiply(0.18)),
            StrokeKind::Middle,
        );
    }
    p.rect_stroke(rect, CornerRadius::same(2), Stroke::new(1.0, color), StrokeKind::Inside);
}

/// Faint horizontal scanlines over `rect` (CRT effect, optional).
pub fn scanlines(p: &Painter, rect: Rect, color: Color32) {
    let c = color.gamma_multiply(0.035);
    let mut y = rect.top();
    while y < rect.bottom() {
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.0, c));
        y += 3.0;
    }
}

/// Uppercase, letter-spaced HUD label (`▌TABLES`).
pub fn hud_label(ui: &mut egui::Ui, t: &Theme, text: &str) -> egui::Response {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        "▌",
        0.0,
        egui::TextFormat {
            font_id: hud(11.0),
            color: t.accent,
            ..Default::default()
        },
    );
    job.append(
        &text.to_uppercase(),
        2.0,
        egui::TextFormat {
            font_id: hud(11.0),
            color: t.text_dim,
            extra_letter_spacing: 1.5,
            ..Default::default()
        },
    );
    ui.label(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color32) -> f32 {
        let f = |v: u8| {
            let s = f32::from(v) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn ids_unique_and_default_exists() {
        let mut ids: Vec<&str> = THEMES.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), THEMES.len());
        assert_eq!(Theme::by_id(DEFAULT_THEME).id, DEFAULT_THEME);
        assert_eq!(Theme::by_id("nope").id, THEMES[0].id);
    }

    /// Body text, dim text and code must stay readable (WCAG 2: 4.5:1 for text, 3:1 for
    /// secondary text and grid glyphs) in every theme.
    #[test]
    fn every_theme_keeps_text_readable() {
        let mut bad = Vec::new();
        let mut need = |id: &str, what: &str, fg: Color32, bg: Color32, min: f32| {
            let c = contrast(fg, bg);
            if c < min {
                bad.push(format!("{id}: {what} {c:.2} < {min}"));
            }
        };
        for t in THEMES {
            need(t.id, "text/surface", t.text, t.surface, 7.0);
            need(t.id, "text/panel", t.text, t.panel, 7.0);
            need(t.id, "dim/panel", t.text_dim, t.panel, 4.5);
            need(t.id, "on-accent", t.on_accent, t.accent, 4.5);
            need(t.id, "numbers", t.numeric, t.surface, 4.5);
            need(t.id, "text/selection", t.text, t.selection, 4.5);
            let s = &t.syntax;
            for (name, c) in [
                ("keyword", s.keyword),
                ("function", s.function),
                ("string", s.string),
                ("number", s.number),
                ("type", s.type_),
            ] {
                need(t.id, name, c, t.surface, 4.5);
            }
            need(t.id, "comment", s.comment, t.surface, 2.5);
        }
        assert!(
            bad.is_empty(),
            "{}",
            bad.join(
                "
"
            )
        );
    }

    #[test]
    fn chamfer_has_six_points_inside_rect() {
        let r = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(100.0, 20.0));
        let pts = chamfer_points(r, 6.0);
        assert_eq!(pts.len(), 6);
        assert!(pts.iter().all(|p| r.expand(0.01).contains(*p)));
    }
}
