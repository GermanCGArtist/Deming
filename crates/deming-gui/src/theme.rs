#![allow(dead_code)]
//! ModsUndBots / Liskov terminal design system for Deming:
//! 4 live-switchable presets, 8 semantic roles, 0px sharp geometry, 1px borders,
//! 16x16 GPU-tiled dot-grid backdrop, monospace typography, and pixel-segmented bars.

use std::sync::Arc;

use deming_core::{InstanceState, RunStatus};
use egui::{
    epaint::RectShape, Color32, ColorImage, CornerRadius, FontData, FontDefinitions, FontFamily,
    Frame, Id, Margin, Pos2, Rect, Response, Sense, Shadow, Shape, Stroke, StrokeKind, Style,
    TextureFilter, TextureHandle, TextureOptions, TextureWrapMode, Vec2, Visuals,
};

// Backwards-compatible Synth Terminal constants used by existing views.
pub const BG_BASE: Color32 = Color32::from_rgb(12, 14, 20);
pub const BG_SURFACE: Color32 = Color32::from_rgb(22, 27, 38);
pub const BG_ELEVATED: Color32 = Color32::from_rgb(29, 36, 51);
pub const BG_INPUT: Color32 = Color32::from_rgb(17, 20, 29);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(39, 48, 67);
pub const ACCENT_EMERALD: Color32 = Color32::from_rgb(34, 211, 126);
pub const ACCENT_EMERALD_DIM: Color32 = Color32::from_rgb(22, 148, 88);
pub const DANGER_RED: Color32 = Color32::from_rgb(244, 91, 105);
pub const WARN_AMBER: Color32 = Color32::from_rgb(245, 183, 49);
pub const INFO_BLUE: Color32 = Color32::from_rgb(56, 189, 248);
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(237, 241, 248);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(125, 138, 161);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreset {
    #[default]
    SynthTerminal,
    GruvboxPixel,
    TokyoNight,
    DraftingPaper,
}

impl ThemePreset {
    pub const ALL: [Self; 4] = [
        Self::SynthTerminal,
        Self::GruvboxPixel,
        Self::TokyoNight,
        Self::DraftingPaper,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::SynthTerminal => "synth_terminal",
            Self::GruvboxPixel => "gruvbox_pixel",
            Self::TokyoNight => "tokyo_night",
            Self::DraftingPaper => "drafting_paper",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "gruvbox_pixel" | "gruvbox" => Self::GruvboxPixel,
            "tokyo_night" | "tokyo" => Self::TokyoNight,
            "drafting_paper" | "paper" => Self::DraftingPaper,
            _ => Self::SynthTerminal,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::SynthTerminal => "SYNTH TERMINAL",
            Self::GruvboxPixel => "GRUVBOX PIXEL",
            Self::TokyoNight => "TOKYO NIGHT",
            Self::DraftingPaper => "DRAFTING PAPER",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::SynthTerminal => "Signature Multi-Hue",
            Self::GruvboxPixel => "Warm Retro Arcade",
            Self::TokyoNight => "Crisp Neon Dusk",
            Self::DraftingPaper => "Clean Light Studio",
        }
    }

    pub const fn is_light(self) -> bool {
        matches!(self, Self::DraftingPaper)
    }

    pub fn next(self) -> Self {
        match self {
            Self::SynthTerminal => Self::GruvboxPixel,
            Self::GruvboxPixel => Self::TokyoNight,
            Self::TokyoNight => Self::DraftingPaper,
            Self::DraftingPaper => Self::SynthTerminal,
        }
    }

    pub const fn swatch_colors(self) -> [Color32; 6] {
        let p = Palette::for_preset(self);
        [p.bg, p.focus, p.bot, p.player, p.mr, p.cf]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonTone {
    Cta,
    Secondary,
    Subtle,
    Focus,
    Ok,
    Bot,
    Player,
    Warn,
    Danger,
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub preset: ThemePreset,
    pub bg: Color32,
    pub panel: Color32,
    pub surface: Color32,
    pub raised: Color32,
    pub hover: Color32,
    pub border: Color32,
    pub border_hi: Color32,
    pub dot: Color32,

    pub ink: Color32,
    pub ink_dim: Color32,
    pub ink_muted: Color32,

    pub focus: Color32,
    pub focus_bg: Color32,
    pub cta_bg: Color32,
    pub cta_fg: Color32,
    pub bot: Color32,
    pub bot_bg: Color32,
    pub player: Color32,
    pub player_bg: Color32,
    pub mr: Color32,
    pub mr_bg: Color32,
    pub cf: Color32,
    pub cf_bg: Color32,
    pub warn: Color32,
    pub warn_bg: Color32,
    pub meta: Color32,
    pub meta_bg: Color32,
    pub danger: Color32,
    pub danger_bg: Color32,
}

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let pr = ((r as u16 * a as u16) / 255) as u8;
    let pg = ((g as u16 * a as u16) / 255) as u8;
    let pb = ((b as u16 * a as u16) / 255) as u8;
    Color32::from_rgba_premultiplied(pr, pg, pb, a)
}

impl Palette {
    pub const fn for_preset(preset: ThemePreset) -> Self {
        match preset {
            ThemePreset::SynthTerminal => Self {
                preset,
                bg: Color32::from_rgb(12, 14, 20),
                panel: Color32::from_rgb(17, 20, 29),
                surface: Color32::from_rgb(22, 27, 38),
                raised: Color32::from_rgb(29, 36, 51),
                hover: Color32::from_rgb(37, 46, 66),
                border: Color32::from_rgb(39, 48, 67),
                border_hi: Color32::from_rgb(59, 72, 99),
                dot: rgba(165, 180, 210, 20),
                ink: Color32::from_rgb(237, 241, 248),
                ink_dim: Color32::from_rgb(168, 179, 199),
                ink_muted: Color32::from_rgb(125, 138, 161),
                focus: Color32::from_rgb(129, 140, 248),
                focus_bg: rgba(129, 140, 248, 31),
                cta_bg: Color32::from_rgb(237, 241, 248),
                cta_fg: Color32::from_rgb(12, 14, 20),
                bot: Color32::from_rgb(192, 132, 252),
                bot_bg: rgba(192, 132, 252, 31),
                player: Color32::from_rgb(56, 189, 248),
                player_bg: rgba(56, 189, 248, 31),
                mr: Color32::from_rgb(34, 211, 126),
                mr_bg: rgba(34, 211, 126, 28),
                cf: Color32::from_rgb(249, 115, 22),
                cf_bg: rgba(249, 115, 22, 31),
                warn: Color32::from_rgb(245, 183, 49),
                warn_bg: rgba(245, 183, 49, 31),
                meta: Color32::from_rgb(226, 188, 122),
                meta_bg: rgba(226, 188, 122, 28),
                danger: Color32::from_rgb(244, 91, 105),
                danger_bg: rgba(244, 91, 105, 31),
            },
            ThemePreset::GruvboxPixel => Self {
                preset,
                bg: Color32::from_rgb(22, 20, 18),
                panel: Color32::from_rgb(29, 27, 24),
                surface: Color32::from_rgb(37, 34, 30),
                raised: Color32::from_rgb(48, 43, 38),
                hover: Color32::from_rgb(60, 54, 48),
                border: Color32::from_rgb(60, 53, 46),
                border_hi: Color32::from_rgb(87, 77, 67),
                dot: rgba(235, 219, 178, 18),
                ink: Color32::from_rgb(242, 229, 188),
                ink_dim: Color32::from_rgb(199, 184, 153),
                ink_muted: Color32::from_rgb(155, 141, 118),
                focus: Color32::from_rgb(131, 165, 152),
                focus_bg: rgba(131, 165, 152, 33),
                cta_bg: Color32::from_rgb(242, 229, 188),
                cta_fg: Color32::from_rgb(22, 20, 18),
                bot: Color32::from_rgb(211, 134, 155),
                bot_bg: rgba(211, 134, 155, 33),
                player: Color32::from_rgb(108, 182, 200),
                player_bg: rgba(108, 182, 200, 33),
                mr: Color32::from_rgb(169, 182, 101),
                mr_bg: rgba(169, 182, 101, 33),
                cf: Color32::from_rgb(254, 128, 25),
                cf_bg: rgba(254, 128, 25, 33),
                warn: Color32::from_rgb(250, 189, 47),
                warn_bg: rgba(250, 189, 47, 33),
                meta: Color32::from_rgb(216, 166, 87),
                meta_bg: rgba(216, 166, 87, 31),
                danger: Color32::from_rgb(251, 73, 52),
                danger_bg: rgba(251, 73, 52, 33),
            },
            ThemePreset::TokyoNight => Self {
                preset,
                bg: Color32::from_rgb(14, 17, 27),
                panel: Color32::from_rgb(19, 23, 36),
                surface: Color32::from_rgb(24, 29, 46),
                raised: Color32::from_rgb(32, 39, 61),
                hover: Color32::from_rgb(41, 50, 78),
                border: Color32::from_rgb(41, 49, 74),
                border_hi: Color32::from_rgb(62, 74, 110),
                dot: rgba(122, 162, 247, 20),
                ink: Color32::from_rgb(228, 236, 250),
                ink_dim: Color32::from_rgb(164, 177, 208),
                ink_muted: Color32::from_rgb(122, 136, 168),
                focus: Color32::from_rgb(122, 162, 247),
                focus_bg: rgba(122, 162, 247, 33),
                cta_bg: Color32::from_rgb(122, 162, 247),
                cta_fg: Color32::from_rgb(11, 15, 26),
                bot: Color32::from_rgb(187, 154, 247),
                bot_bg: rgba(187, 154, 247, 33),
                player: Color32::from_rgb(125, 207, 255),
                player_bg: rgba(125, 207, 255, 31),
                mr: Color32::from_rgb(79, 214, 190),
                mr_bg: rgba(79, 214, 190, 31),
                cf: Color32::from_rgb(255, 158, 100),
                cf_bg: rgba(255, 158, 100, 33),
                warn: Color32::from_rgb(224, 175, 104),
                warn_bg: rgba(224, 175, 104, 33),
                meta: Color32::from_rgb(207, 201, 194),
                meta_bg: rgba(207, 201, 194, 26),
                danger: Color32::from_rgb(247, 118, 142),
                danger_bg: rgba(247, 118, 142, 33),
            },
            ThemePreset::DraftingPaper => Self {
                preset,
                bg: Color32::from_rgb(243, 241, 234),
                panel: Color32::from_rgb(234, 230, 220),
                surface: Color32::from_rgb(250, 248, 243),
                raised: Color32::from_rgb(228, 223, 211),
                hover: Color32::from_rgb(218, 212, 197),
                border: Color32::from_rgb(206, 199, 183),
                border_hi: Color32::from_rgb(171, 162, 142),
                dot: rgba(23, 26, 33, 20),
                ink: Color32::from_rgb(23, 26, 33),
                ink_dim: Color32::from_rgb(68, 77, 92),
                ink_muted: Color32::from_rgb(98, 107, 123),
                focus: Color32::from_rgb(59, 91, 219),
                focus_bg: rgba(59, 91, 219, 26),
                cta_bg: Color32::from_rgb(23, 26, 33),
                cta_fg: Color32::from_rgb(250, 248, 243),
                bot: Color32::from_rgb(142, 60, 224),
                bot_bg: rgba(142, 60, 224, 26),
                player: Color32::from_rgb(2, 132, 199),
                player_bg: rgba(2, 132, 199, 26),
                mr: Color32::from_rgb(15, 140, 88),
                mr_bg: rgba(15, 140, 88, 26),
                cf: Color32::from_rgb(217, 83, 30),
                cf_bg: rgba(217, 83, 30, 26),
                warn: Color32::from_rgb(176, 109, 0),
                warn_bg: rgba(176, 109, 0, 28),
                meta: Color32::from_rgb(138, 101, 38),
                meta_bg: rgba(138, 101, 38, 26),
                danger: Color32::from_rgb(201, 42, 56),
                danger_bg: rgba(201, 42, 56, 26),
            },
        }
    }

    pub const fn on_solid(self) -> Color32 {
        if self.preset.is_light() {
            Color32::from_rgb(250, 248, 243)
        } else {
            Color32::from_rgb(9, 11, 14)
        }
    }
}

fn install_terminal_fonts_once(ctx: &egui::Context) {
    let key = Id::new("deming_terminal_fonts_v2");
    if ctx.data(|d| d.get_temp::<bool>(key)).unwrap_or(false) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(key, true));

    let candidates: &[&str] = if cfg!(target_os = "windows") {
        &[
            r"C:\Windows\Fonts\JetBrainsMono-Regular.ttf",
            r"C:\Windows\Fonts\CascadiaMono.ttf",
            r"C:\Windows\Fonts\consola.ttf",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/Library/Fonts/JetBrainsMono-Regular.ttf",
            "/System/Library/Fonts/SFNSMono.ttf",
            "/System/Library/Fonts/Menlo.ttc",
        ]
    } else {
        &[
            "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
            "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        ]
    };

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = FontDefinitions::default();
            fonts
                .font_data
                .insert("deming_mono".to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
                fam.insert(0, "deming_mono".to_owned());
            }
            if let Some(fam) = fonts.families.get_mut(&FontFamily::Monospace) {
                fam.insert(0, "deming_mono".to_owned());
            }
            ctx.set_fonts(fonts);
            break;
        }
    }
}

/// Applies the ModsUndBots / Liskov sharp 0px terminal theme for `preset`.
pub fn apply_theme(ctx: &egui::Context, preset: ThemePreset) {
    install_terminal_fonts_once(ctx);

    let p = Palette::for_preset(preset);
    let mut style: Style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(6.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.window_margin = Margin::same(12);
    style.spacing.interact_size.y = 26.0;
    style.animation_time = 0.08;

    let mut visuals = if preset.is_light() {
        Visuals::light()
    } else {
        Visuals::dark()
    };

    visuals.dark_mode = !preset.is_light();
    visuals.override_text_color = Some(p.ink);
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.window_fill = p.panel;
    visuals.extreme_bg_color = p.bg;
    visuals.faint_bg_color = p.surface;
    visuals.code_bg_color = p.bg;
    visuals.window_corner_radius = CornerRadius::ZERO;
    visuals.menu_corner_radius = CornerRadius::ZERO;
    visuals.window_stroke = Stroke::new(1.0_f32, p.border_hi);
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;
    visuals.hyperlink_color = p.player;

    visuals.widgets.noninteractive.bg_fill = p.surface;
    visuals.widgets.noninteractive.weak_bg_fill = p.bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.ink);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::ZERO;

    visuals.widgets.inactive.bg_fill = p.raised;
    visuals.widgets.inactive.weak_bg_fill = p.raised;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border_hi);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.ink);
    visuals.widgets.inactive.corner_radius = CornerRadius::ZERO;

    visuals.widgets.hovered.bg_fill = p.hover;
    visuals.widgets.hovered.weak_bg_fill = p.hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.ink_dim);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.ink);
    visuals.widgets.hovered.corner_radius = CornerRadius::ZERO;

    visuals.widgets.active.bg_fill = p.focus_bg;
    visuals.widgets.active.weak_bg_fill = p.focus_bg;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.focus);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.ink);
    visuals.widgets.active.corner_radius = CornerRadius::ZERO;

    visuals.widgets.open.bg_fill = p.raised;
    visuals.widgets.open.weak_bg_fill = p.raised;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, p.focus);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, p.ink);
    visuals.widgets.open.corner_radius = CornerRadius::ZERO;

    visuals.selection.bg_fill = p.focus_bg;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.focus);

    style.visuals = visuals;
    ctx.set_style(style);
}

/// Legacy alias applying the default Synth Terminal theme.
pub fn apply_obsidian_theme(ctx: &egui::Context) {
    apply_theme(ctx, ThemePreset::SynthTerminal);
}

fn dot_grid_texture(ctx: &egui::Context) -> TextureHandle {
    let key = Id::new("deming_dot_grid_16x16_v1");
    if let Some(tex) = ctx.data(|d| d.get_temp::<TextureHandle>(key)) {
        return tex;
    }

    const N: usize = 16;
    let mut pixels = vec![Color32::TRANSPARENT; N * N];
    pixels[0] = Color32::WHITE;

    let img = ColorImage {
        size: [N, N],
        pixels,
    };
    let opts = TextureOptions {
        magnification: TextureFilter::Nearest,
        minification: TextureFilter::Nearest,
        wrap_mode: TextureWrapMode::Repeat,
        mipmap_mode: None,
    };
    let tex = ctx.load_texture("deming_dot_grid_16", img, opts);
    ctx.data_mut(|d| d.insert_temp(key, tex.clone()));
    tex
}

/// Paints the solid terminal background and a GPU-tiled 16x16 dot-grid pattern.
pub fn paint_dot_grid_backdrop(ctx: &egui::Context, palette: &Palette) {
    let rect = ctx.screen_rect();
    let painter = ctx.layer_painter(egui::LayerId::background());
    painter.rect_filled(rect, CornerRadius::ZERO, palette.bg);

    let tex = dot_grid_texture(ctx);
    let uv = Rect::from_min_max(
        Pos2::ZERO,
        Pos2::new(rect.width() / 16.0, rect.height() / 16.0),
    );
    let dot_rect =
        RectShape::filled(rect, CornerRadius::ZERO, palette.dot).with_texture(tex.id(), uv);
    painter.add(Shape::Rect(dot_rect));
}

/// Renders a sharp 0px uppercase `-- SECTION TITLE` header.
pub fn section_header(ui: &mut egui::Ui, palette: &Palette, title: &str) {
    ui.label(
        egui::RichText::new(format!("-- {}", title.to_ascii_uppercase()))
            .size(11.0)
            .strong()
            .color(palette.ink_muted),
    );
}

/// Renders a crisp 2-letter square monogram badge (`Dm`, `Fb`, `Nf`, `Fg`, `Qt`, `Sv`).
pub fn monogram_badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    let desired = Vec2::new(24.0, 22.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::ZERO, bg);
        p.rect_stroke(
            rect,
            CornerRadius::ZERO,
            Stroke::new(1.5_f32, fg),
            StrokeKind::Inside,
        );
        let galley = p.layout_no_wrap(text.to_string(), egui::FontId::monospace(11.0), fg);
        p.galley(
            Pos2::new(
                rect.center().x - galley.size().x * 0.5,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            fg,
        );
    }
}

/// Renders a sharp 1px rectangular terminal button supporting all semantic tones.
pub fn term_button(ui: &mut egui::Ui, palette: &Palette, label: &str, tone: ButtonTone) -> Response {
    let solid_fg = palette.on_solid();
    let (fill, hover_fill, stroke, hover_stroke, fg, hover_fg) = match tone {
        ButtonTone::Cta => (
            palette.cta_bg,
            palette.ink_dim,
            palette.cta_bg,
            palette.ink_dim,
            palette.cta_fg,
            palette.cta_fg,
        ),
        ButtonTone::Secondary => (
            palette.raised,
            palette.hover,
            palette.border_hi,
            palette.ink_dim,
            palette.ink,
            palette.ink,
        ),
        ButtonTone::Subtle => (
            Color32::TRANSPARENT,
            palette.surface,
            palette.border,
            palette.border_hi,
            palette.ink_dim,
            palette.ink,
        ),
        ButtonTone::Focus => (
            palette.focus_bg,
            palette.focus,
            palette.focus,
            palette.focus,
            palette.focus,
            solid_fg,
        ),
        ButtonTone::Ok => (
            palette.mr_bg,
            palette.mr,
            palette.mr,
            palette.mr,
            palette.mr,
            solid_fg,
        ),
        ButtonTone::Bot => (
            palette.bot_bg,
            palette.bot,
            palette.bot,
            palette.bot,
            palette.bot,
            solid_fg,
        ),
        ButtonTone::Player => (
            palette.player_bg,
            palette.player,
            palette.player,
            palette.player,
            palette.player,
            solid_fg,
        ),
        ButtonTone::Warn => (
            palette.warn_bg,
            palette.warn,
            palette.warn,
            palette.warn,
            palette.warn,
            solid_fg,
        ),
        ButtonTone::Danger => (
            palette.danger_bg,
            palette.danger,
            palette.danger,
            palette.danger,
            palette.danger,
            solid_fg,
        ),
    };

    let font_id = egui::FontId::monospace(11.5);
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_string(), font_id.clone(), fg);
    let desired = Vec2::new((measure.size().x + 18.0).max(44.0), 26.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());

    if ui.is_rect_visible(rect) {
        let active = resp.hovered() || resp.is_pointer_button_down_on();
        let bg = if active { hover_fill } else { fill };
        let brd = if active { hover_stroke } else { stroke };
        let txt = if active { hover_fg } else { fg };

        let p = ui.painter();
        if bg.a() > 0 {
            p.rect_filled(rect, CornerRadius::ZERO, bg);
        }
        p.rect_stroke(
            rect,
            CornerRadius::ZERO,
            Stroke::new(1.0_f32, brd),
            StrokeKind::Inside,
        );
        let galley = p.layout_no_wrap(label.to_string(), font_id, txt);
        p.galley(
            Pos2::new(
                rect.center().x - galley.size().x * 0.5,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            txt,
        );
    }

    resp
}

/// Renders a pixel-segmented telemetry bar (RAM, concurrency slots, matrix pass rate).
pub fn pixel_segments(
    ui: &mut egui::Ui,
    palette: &Palette,
    fraction: f32,
    segments: usize,
    fill_color: Color32,
    width: f32,
    height: f32,
) {
    let clamped = fraction.clamp(0.0, 1.0);
    let filled = (clamped * segments as f32).round() as usize;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    if ui.is_rect_visible(rect) {
        let gap = 2.0_f32;
        let cell_w = ((width - gap * (segments.saturating_sub(1)) as f32) / segments.max(1) as f32)
            .max(2.0);
        let p = ui.painter();
        for i in 0..segments {
            let x0 = rect.min.x + i as f32 * (cell_w + gap);
            let cell = Rect::from_min_max(Pos2::new(x0, rect.min.y), Pos2::new(x0 + cell_w, rect.max.y));
            p.rect_filled(
                cell,
                CornerRadius::ZERO,
                if i < filled { fill_color } else { palette.border },
            );
        }
    }
}

/// Renders a sharp 0px terminal surface container.
pub fn card_frame() -> Frame {
    Frame::new()
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::ZERO)
        .inner_margin(Margin::same(12))
}

/// Renders a themed sharp 0px surface card using the active [`Palette`].
pub fn themed_card_frame(palette: &Palette) -> Frame {
    Frame::new()
        .fill(palette.surface)
        .stroke(Stroke::new(1.0_f32, palette.border))
        .corner_radius(CornerRadius::ZERO)
        .inner_margin(Margin::same(12))
}

/// Renders a recessed sharp 0px sub-card container.
pub fn sub_card_frame() -> Frame {
    Frame::new()
        .fill(BG_INPUT)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::ZERO)
        .inner_margin(Margin::same(10))
}

/// Renders a sharp 1px rectangular status badge.
pub fn status_badge(ui: &mut egui::Ui, label: &str, fg: Color32) {
    let bg = Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 32);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg))
        .corner_radius(CornerRadius::ZERO)
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(label).color(fg).size(11.0).strong());
        });
}

/// Returns display label and color for an [`InstanceState`].
pub fn instance_state_badge(state: InstanceState) -> (&'static str, Color32) {
    match state {
        InstanceState::Queued => ("QUEUED", TEXT_MUTED),
        InstanceState::Preparing => ("PREPARING", WARN_AMBER),
        InstanceState::Starting => ("STARTING", INFO_BLUE),
        InstanceState::Running => ("RUNNING", INFO_BLUE),
        InstanceState::Passed => ("PASSED", ACCENT_EMERALD),
        InstanceState::Failed => ("FAILED", DANGER_RED),
        InstanceState::Aborted => ("ABORTED", WARN_AMBER),
        InstanceState::TimedOut => ("TIMED OUT", DANGER_RED),
    }
}

/// Returns display label and color for a [`RunStatus`].
pub fn run_status_badge(status: RunStatus) -> (&'static str, Color32) {
    match status {
        RunStatus::Pending => ("PENDING", TEXT_MUTED),
        RunStatus::Running => ("RUNNING", INFO_BLUE),
        RunStatus::Passed => ("PASSED", ACCENT_EMERALD),
        RunStatus::Failed => ("FAILED", DANGER_RED),
        RunStatus::Aborted => ("ABORTED", WARN_AMBER),
    }
}

/// Styled sharp primary action button.
pub fn primary_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(
        egui::RichText::new(label)
            .color(Color32::from_rgb(0x09, 0x16, 0x10))
            .strong(),
    )
    .fill(ACCENT_EMERALD)
    .corner_radius(CornerRadius::ZERO)
}

/// Styled sharp danger button (red).
pub fn danger_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(TEXT_PRIMARY).strong())
        .fill(DANGER_RED)
        .corner_radius(CornerRadius::ZERO)
}
