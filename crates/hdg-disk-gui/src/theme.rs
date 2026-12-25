//! Thème « Verre noir », repris de hdg-hyprland dans sa variante opaque (Noir mat).
//!
//! Règles : fond noir pur, aucun contour. La hiérarchie vient des espaces, de la taille du texte et,
//! pour les objets répétés seulement, d'une surface à peine plus claire. `ACCENT` marque un état.

use egui::{Color32, CornerRadius, FontId, Stroke, Style, TextStyle, Visuals};
use hdg_disk_sources::SourceCategory;

pub const BG_CANVAS: Color32 = Color32::from_rgb(0, 0, 0);
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(8, 9, 11);
/// Champ de saisie, disque, modale.
pub const SURFACE: Color32 = Color32::from_rgb(13, 15, 18);
/// Bouton au repos.
pub const SURFACE_RAISED: Color32 = Color32::from_rgb(24, 28, 32);
/// Élément survolé ou sélectionné.
pub const SURFACE_HOVER: Color32 = Color32::from_rgb(34, 39, 45);
/// Ligne survolée : plus discrète qu'un bouton.
pub const ROW_HOVER: Color32 = Color32::from_rgb(15, 18, 21);
pub const ROW_SELECTED: Color32 = Color32::from_rgb(23, 28, 33);
/// Fond des barres et graduations.
pub const TRACK: Color32 = Color32::from_rgb(28, 33, 38);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(238, 241, 244);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(154, 166, 176);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(118, 130, 140);

pub const ACCENT: Color32 = Color32::from_rgb(159, 182, 198);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(184, 203, 216);
/// Encre posée sur un aplat `ACCENT`.
pub const ACCENT_INK: Color32 = Color32::from_rgb(10, 14, 17);
pub const ACCENT_COPPER: Color32 = Color32::from_rgb(214, 164, 134);
pub const ACCENT_SKY: Color32 = Color32::from_rgb(134, 176, 219);
pub const ACCENT_LILAC: Color32 = Color32::from_rgb(180, 166, 214);

pub const OK_GREEN: Color32 = Color32::from_rgb(159, 203, 176);
pub const WARN_YELLOW: Color32 = Color32::from_rgb(226, 189, 143);
pub const DANGER_RED: Color32 = Color32::from_rgb(232, 146, 140);

pub fn apply_theme(ctx: &egui::Context) {
    crate::fonts::install(ctx);

    let mut visuals = Visuals::dark();
    visuals.panel_fill = BG_CANVAS;
    visuals.window_fill = SURFACE;
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.window_stroke = Stroke::NONE;
    let shadow = egui::Shadow {
        offset: [0, 10],
        blur: 28,
        spread: 2,
        color: Color32::from_black_alpha(190),
    };
    visuals.popup_shadow = shadow;
    visuals.window_shadow = shadow;
    visuals.faint_bg_color = SURFACE;
    visuals.extreme_bg_color = SURFACE;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.hyperlink_color = ACCENT_SKY;
    visuals.selection.bg_fill = ACCENT.gamma_multiply(0.28);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);

    let widgets = &mut visuals.widgets;
    for (state, fill) in [
        (&mut widgets.noninteractive, SURFACE),
        (&mut widgets.inactive, SURFACE_RAISED),
        (&mut widgets.hovered, SURFACE_HOVER),
        (&mut widgets.active, SURFACE_HOVER),
        (&mut widgets.open, SURFACE_HOVER),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        state.corner_radius = CornerRadius::same(8);
        state.expansion = 0.0;
    }
    visuals.widgets.noninteractive.fg_stroke.color = TEXT_SECONDARY;
    // Seul contour de l'interface : l'élément qui a le focus du clavier.
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);

    let mut style = Style {
        visuals,
        ..Default::default()
    };
    style
        .text_styles
        .insert(TextStyle::Heading, FontId::proportional(19.0));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(13.5));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(13.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(11.5));
    style
        .text_styles
        .insert(TextStyle::Monospace, FontId::monospace(12.5));

    style.interaction.selectable_labels = true;
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    // Barre de défilement fine, sans rail, élargie au survol.
    style.spacing.scroll = egui::style::ScrollStyle::floating();

    ctx.set_theme(egui::Theme::Dark);
    ctx.set_style_of(egui::Theme::Dark, style);
}

pub fn category_color(cat: SourceCategory) -> Color32 {
    match cat {
        SourceCategory::Dev => ACCENT,
        SourceCategory::PackageManager => ACCENT_SKY,
        SourceCategory::System => ACCENT_LILAC,
        SourceCategory::Container => Color32::from_rgb(134, 196, 192),
        SourceCategory::Virtualization => ACCENT_COPPER,
        SourceCategory::Browser => Color32::from_rgb(214, 152, 178),
        SourceCategory::Desktop => OK_GREEN,
    }
}

/// Teintes de la treemap, à peine colorées : elles distinguent les propriétaires voisins.
pub fn treemap_color(seed: u32) -> Color32 {
    const PALETTE: [Color32; 8] = [
        Color32::from_rgb(45, 57, 67),
        Color32::from_rgb(63, 54, 48),
        Color32::from_rgb(45, 59, 53),
        Color32::from_rgb(55, 51, 66),
        Color32::from_rgb(61, 56, 44),
        Color32::from_rgb(43, 58, 60),
        Color32::from_rgb(62, 49, 55),
        Color32::from_rgb(46, 53, 70),
    ];
    PALETTE[seed as usize % PALETTE.len()]
}

/// Couleurs des courbes, lisibles en trait fin sur fond noir.
pub fn series_color(index: usize) -> Color32 {
    const PALETTE: [Color32; 6] = [
        ACCENT,
        ACCENT_COPPER,
        OK_GREEN,
        ACCENT_LILAC,
        WARN_YELLOW,
        ACCENT_SKY,
    ];
    PALETTE[index % PALETTE.len()]
}

/// Une hausse coûte de la place, une baisse en rend.
pub fn growth_color(delta: i64) -> Color32 {
    match delta {
        1.. => WARN_YELLOW,
        0 => TEXT_SECONDARY,
        _ => OK_GREEN,
    }
}
