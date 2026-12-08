use eframe::egui::{self, Color32, FontFamily, FontId, Rect, Response, Sense, Ui, Vec2};

#[derive(Clone, Copy)]
pub enum Icon {
    Shield,
    Lock,
    Key,
    Settings,
    Devices,
    Search,
    Sun,
    Moon,
    Copy,
    Eye,
    EyeOff,
    Edit,
    Trash,
    Plus,
    Refresh,
    Cloud,
    Check,
    ChevronRight,
    X,
    User,
    Clock,
    Alert,
    External,
    Image,
    Clipboard,
    Info,
}

/// Map each icon to a Segoe MDL2 Assets codepoint.
fn glyph(icon: Icon) -> &'static str {
    match icon {
        Icon::Shield => "\u{EA18}",
        Icon::Lock => "\u{E72E}",
        Icon::Key => "\u{E8B7}",
        Icon::Settings => "\u{E713}",
        Icon::Devices => "\u{E77E}",
        Icon::Search => "\u{E721}",
        Icon::Sun => "\u{E706}",
        Icon::Moon => "\u{E708}",
        Icon::Copy => "\u{E8C8}",
        Icon::Eye => "\u{E7B3}",
        Icon::EyeOff => "\u{E890}",
        Icon::Edit => "\u{E70F}",
        Icon::Trash => "\u{E74D}",
        Icon::Plus => "\u{E710}",
        Icon::Refresh => "\u{E72C}",
        Icon::Cloud => "\u{E753}",
        Icon::Check => "\u{E73E}",
        Icon::ChevronRight => "\u{E76C}",
        Icon::X => "\u{E711}",
        Icon::User => "\u{E77B}",
        Icon::Clock => "\u{EC92}",
        Icon::Alert => "\u{E7BA}",
        Icon::External => "\u{E8A6}",
        Icon::Image => "\u{E8B9}",
        Icon::Clipboard => "\u{E7C3}",
        Icon::Info => "\u{E946}",
    }
}

pub fn paint(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32, _width: f32) {
    let size = rect.height() * 0.78;
    let font_id = FontId::new(size, FontFamily::Name("icons".into()));
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph(icon),
        font_id,
        color,
    );
}

pub fn widget(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint(ui.painter(), rect.shrink(size * 0.15), icon, color, 1.6);
    response
}
