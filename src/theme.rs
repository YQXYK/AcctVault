use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke,
    TextStyle, Vec2, Visuals,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    Dark,
    #[default]
    Light,
}

impl ThemeMode {
    pub fn is_dark(self) -> bool {
        matches!(self, ThemeMode::Dark)
    }

    pub fn toggle(self) -> Self {
        if self.is_dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        }
    }

    pub fn label(self) -> &'static str {
        if self.is_dark() {
           "黑夜模式"
        } else {
           "白天模式"
        }
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub sidebar: Color32,
    pub surface: Color32,
    pub surface_alt: Color32,
    pub input_bg: Color32,
    pub text: Color32,
    pub text_muted: Color32,
    pub text_faint: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub primary: Color32,
    pub on_primary: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub on_accent: Color32,
    pub link: Color32,
    pub focus: Color32,
    pub success: Color32,
    pub success_text: Color32,
    pub warning: Color32,
    pub warning_text: Color32,
    pub danger: Color32,
    pub danger_fill: Color32,
    pub on_danger: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub selection: Color32,
    pub scrim: Color32,
    pub brand: Color32,
    pub brand_alt: Color32,
    pub brand_text: Color32,
    pub brand_muted: Color32,
}

impl Palette {
    pub fn for_mode(mode: ThemeMode) -> Self {
        if mode.is_dark() {
            Self::dark()
        } else {
            Self::light()
        }
    }

    pub fn dark() -> Self {
        Self {
           bg: Color32::from_rgb(18, 18, 18),
           sidebar: Color32::from_rgb(12, 12, 12),
           surface: Color32::from_rgb(28, 28, 28),
           surface_alt: Color32::from_rgb(22, 22, 22),
           input_bg: Color32::from_rgb(15, 15, 15),
           text: Color32::from_rgb(245, 245, 245),
           text_muted: Color32::from_rgb(160, 160, 160),
           text_faint: Color32::from_rgb(110, 110, 110),
           border: Color32::from_rgb(45, 45, 45),
           border_strong: Color32::from_rgb(70, 70, 70),
           primary: Color32::from_rgb(245, 245, 245),
            on_primary: Color32::from_rgb(255, 255, 255),
           accent: Color32::from_rgb(245, 245, 245),
           accent_hover: Color32::from_rgb(255, 255, 255),
           on_accent: Color32::from_rgb(18, 18, 18),
           link: Color32::from_rgb(200, 200, 200),
           focus: Color32::from_rgb(245, 245, 245),
           success: Color32::from_rgb(74, 222, 128),
           success_text: Color32::from_rgb(74, 222, 128),
           warning: Color32::from_rgb(252, 211, 77),
           warning_text: Color32::from_rgb(252, 211, 77),
           danger: Color32::from_rgb(248, 113, 113),
           danger_fill: Color32::from_rgb(239, 68, 68),
            on_danger: Color32::from_rgb(255, 255, 255),
           hover: Color32::from_rgba_unmultiplied(255, 255, 255, 12),
           selected: Color32::from_rgba_unmultiplied(255, 255, 255, 20),
           selection: Color32::from_rgba_unmultiplied(255, 255, 255, 30),
           scrim: Color32::from_rgba_unmultiplied(0, 0, 0, 200),
            brand: Color32::from_rgb(8, 20, 40),
            brand_alt: Color32::from_rgb(16, 42, 78),
            brand_text: Color32::from_rgb(235, 242, 255),
            brand_muted: Color32::from_rgb(148, 170, 202),
        }
    }

    pub fn light() -> Self {
        Self {
           bg: Color32::from_rgb(250, 250, 250),
           sidebar: Color32::from_rgb(245, 245, 245),
            surface: Color32::from_rgb(255, 255, 255),
            surface_alt: Color32::from_rgb(248, 250, 252),
            input_bg: Color32::from_rgb(255, 255, 255),
           text: Color32::from_rgb(17, 17, 17),
           text_muted: Color32::from_rgb(90, 90, 90),
            text_faint: Color32::from_rgb(100, 116, 139),
           border: Color32::from_rgb(229, 229, 229),
           border_strong: Color32::from_rgb(180, 180, 180),
           primary: Color32::from_rgb(17, 17, 17),
            on_primary: Color32::from_rgb(255, 255, 255),
           accent: Color32::from_rgb(17, 17, 17),
           accent_hover: Color32::from_rgb(40, 40, 40),
            on_accent: Color32::from_rgb(255, 255, 255),
           link: Color32::from_rgb(17, 17, 17),
           focus: Color32::from_rgb(17, 17, 17),
            success: Color32::from_rgb(22, 163, 74),
            success_text: Color32::from_rgb(21, 128, 61),
            warning: Color32::from_rgb(245, 158, 11),
            warning_text: Color32::from_rgb(180, 83, 9),
            danger: Color32::from_rgb(220, 38, 38),
            danger_fill: Color32::from_rgb(220, 38, 38),
            on_danger: Color32::from_rgb(255, 255, 255),
           hover: Color32::from_rgba_unmultiplied(0, 0, 0, 10),
           selected: Color32::from_rgba_unmultiplied(0, 0, 0, 16),
           selection: Color32::from_rgba_unmultiplied(0, 0, 0, 24),
           scrim: Color32::from_rgba_unmultiplied(0, 0, 0, 80),
            brand: Color32::from_rgb(8, 20, 40),
            brand_alt: Color32::from_rgb(16, 42, 78),
            brand_text: Color32::from_rgb(235, 242, 255),
            brand_muted: Color32::from_rgb(148, 170, 202),
        }
    }
}

pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut load = |name: &str, path: &str| {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
        }
    };
    load("sans", r"C:\Windows\Fonts\segoeui.ttf");
    load("semibold", r"C:\Windows\Fonts\seguisb.ttf");
    load("bold", r"C:\Windows\Fonts\segoeuib.ttf");
    load("mono", r"C:\Windows\Fonts\consola.ttf");
    load("cjk", r"C:\Windows\Fonts\msyh.ttc");
   load("icons", r"C:\Windows\Fonts\segmdl2.ttf");

    let proportional = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let monospace = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    let mut proportional_order = Vec::new();
    for name in ["sans", "cjk"] {
        if fonts.font_data.contains_key(name) {
            proportional_order.push(name.to_owned());
        }
    }
    proportional_order.extend(proportional.clone());
    fonts
        .families
        .insert(FontFamily::Proportional, proportional_order);

    let mut mono_order = Vec::new();
    for name in ["mono", "cjk"] {
        if fonts.font_data.contains_key(name) {
            mono_order.push(name.to_owned());
        }
    }
    mono_order.extend(monospace);
    fonts.families.insert(FontFamily::Monospace, mono_order);

    let mut semibold_order = Vec::new();
    for name in ["semibold", "cjk", "sans"] {
        if fonts.font_data.contains_key(name) {
            semibold_order.push(name.to_owned());
        }
    }
    semibold_order.extend(proportional.clone());
    fonts
        .families
        .insert(FontFamily::Name("semibold".into()), semibold_order);

    let mut bold_order = Vec::new();
    for name in ["bold", "cjk", "sans"] {
        if fonts.font_data.contains_key(name) {
            bold_order.push(name.to_owned());
        }
    }
    bold_order.extend(proportional.clone());
    fonts
        .families
        .insert(FontFamily::Name("bold".into()), bold_order);

    let mut icon_order = Vec::new();
    if fonts.font_data.contains_key("icons") {
        icon_order.push("icons".to_owned());
    }
    icon_order.extend(proportional.clone());
    fonts
        .families
        .insert(FontFamily::Name("icons".into()), icon_order);

    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context, mode: ThemeMode) {
    let p = Palette::for_mode(mode);
    ctx.set_theme(if mode.is_dark() {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });

    let mut visuals = if mode.is_dark() {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.panel_fill = p.bg;
    visuals.window_fill = p.surface;
    visuals.extreme_bg_color = p.input_bg;
    visuals.faint_bg_color = p.surface_alt;
    visuals.override_text_color = Some(p.text);
    visuals.hyperlink_color = p.link;
    visuals.warn_fg_color = p.warning;
    visuals.error_fg_color = p.danger;
    visuals.window_stroke = Stroke::new(1.0_f32, p.border);
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.menu_corner_radius = CornerRadius::same(12);

    visuals.widgets.noninteractive.bg_fill = p.surface;
    visuals.widgets.noninteractive.weak_bg_fill = p.surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(10);

    visuals.widgets.inactive.bg_fill = p.surface_alt;
    visuals.widgets.inactive.weak_bg_fill = p.surface_alt;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(10);

    visuals.widgets.hovered.bg_fill = p.hover;
    visuals.widgets.hovered.weak_bg_fill = p.hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.border_strong);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(10);

    visuals.widgets.active.bg_fill = p.selected;
    visuals.widgets.active.weak_bg_fill = p.selected;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.active.corner_radius = CornerRadius::same(10);

    visuals.widgets.open = visuals.widgets.active;
    visuals.selection.bg_fill = p.selection;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.focus);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(10.0, 8.0);
    style.spacing.button_padding = Vec2::new(14.0, 10.0);
    style.spacing.interact_size = Vec2::new(40.0, 40.0);
    style.spacing.window_margin = Margin::same(0);
    style.spacing.menu_margin = Margin::same(8);
    style.text_styles = [
        (
            TextStyle::Heading,
            FontId::new(24.0, FontFamily::Name("semibold".into())),
        ),
        (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(14.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Small,
            FontId::new(12.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        ),
        (
            TextStyle::Name("H1".into()),
            FontId::new(32.0, FontFamily::Name("semibold".into())),
        ),
        (
            TextStyle::Name("H2".into()),
            FontId::new(22.0, FontFamily::Name("semibold".into())),
        ),
        (
            TextStyle::Name("Label".into()),
            FontId::new(12.0, FontFamily::Name("semibold".into())),
        ),
        (
            TextStyle::Name("MonoSmall".into()),
            FontId::new(12.0, FontFamily::Monospace),
        ),
    ]
    .into();
    ctx.set_style(style);
}
