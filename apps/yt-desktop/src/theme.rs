use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, Margin, Shadow,
    Stroke, Style, Theme, Visuals,
};

pub const UI_SCALE_STEPS: &[u16] = &[75, 85, 90, 100, 110, 125, 140, 150];

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub is_light: bool,
    pub bg_canvas: Color32,
    pub bg_surface: Color32,
    pub bg_card: Color32,
    pub bg_card_hover: Color32,
    pub bg_elevated: Color32,
    pub border: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent_red: Color32,
    pub accent_red_hover: Color32,
    pub accent_blue: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub overlay_scrim: Color32,
}

pub fn palette(is_light: bool) -> Palette {
    if is_light {
        Palette {
            is_light: true,
            bg_canvas: Color32::from_rgb(0xF8, 0xF9, 0xFA),
            bg_surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            bg_card: Color32::from_rgb(0xF1, 0xF3, 0xF5),
            bg_card_hover: Color32::from_rgb(0xE6, 0xE9, 0xEE),
            bg_elevated: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            border: Color32::from_rgb(0xDC, 0xE0, 0xE6),
            text_primary: Color32::from_rgb(0x12, 0x14, 0x17),
            text_secondary: Color32::from_rgb(0x4E, 0x55, 0x63),
            text_muted: Color32::from_rgb(0x7A, 0x82, 0x91),
            accent_red: Color32::from_rgb(0xE6, 0x18, 0x23),
            accent_red_hover: Color32::from_rgb(0xCC, 0x14, 0x1E),
            accent_blue: Color32::from_rgb(0x0B, 0x57, 0xD0),
            success: Color32::from_rgb(0x16, 0x80, 0x3C),
            warning: Color32::from_rgb(0xC8, 0x7A, 0x08),
            danger: Color32::from_rgb(0xD9, 0x2D, 0x20),
            overlay_scrim: Color32::from_rgba_unmultiplied(15, 20, 30, 128),
        }
    } else {
        Palette {
            is_light: false,
            bg_canvas: Color32::from_rgb(0x0F, 0x0F, 0x12),
            bg_surface: Color32::from_rgb(0x18, 0x18, 0x1D),
            bg_card: Color32::from_rgb(0x20, 0x20, 0x27),
            bg_card_hover: Color32::from_rgb(0x2A, 0x2A, 0x34),
            bg_elevated: Color32::from_rgb(0x26, 0x26, 0x2F),
            border: Color32::from_rgb(0x31, 0x31, 0x3D),
            text_primary: Color32::from_rgb(0xF4, 0xF4, 0xF6),
            text_secondary: Color32::from_rgb(0xB0, 0xB3, 0xBE),
            text_muted: Color32::from_rgb(0x7A, 0x7E, 0x8C),
            accent_red: Color32::from_rgb(0xFF, 0x2A, 0x3C),
            accent_red_hover: Color32::from_rgb(0xFF, 0x47, 0x57),
            accent_blue: Color32::from_rgb(0x3E, 0xA6, 0xFF),
            success: Color32::from_rgb(0x2E, 0xCC, 0x71),
            warning: Color32::from_rgb(0xF5, 0xA6, 0x23),
            danger: Color32::from_rgb(0xFF, 0x4D, 0x5E),
            overlay_scrim: Color32::from_rgba_unmultiplied(0, 0, 0, 170),
        }
    }
}

pub fn apply_theme(ctx: &egui::Context, is_light: bool, ui_scale: u16) {
    let p = palette(is_light);
    let theme = if is_light { Theme::Light } else { Theme::Dark };
    ctx.set_theme(theme);

    let mut style = Style::default();
    let mut visuals = if is_light {
        Visuals::light()
    } else {
        Visuals::dark()
    };

    visuals.dark_mode = !is_light;
    visuals.panel_fill = p.bg_canvas;
    visuals.window_fill = p.bg_elevated;
    visuals.window_stroke = Stroke::new(1.0, p.border);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.menu_corner_radius = CornerRadius::same(10);
    visuals.faint_bg_color = p.bg_surface;
    visuals.extreme_bg_color = if is_light {
        p.bg_surface
    } else {
        Color32::from_rgb(0x12, 0x12, 0x16)
    };
    visuals.text_edit_bg_color = Some(if is_light {
        p.bg_surface
    } else {
        Color32::from_rgb(0x14, 0x14, 0x1A)
    });
    visuals.override_text_color = Some(p.text_primary);
    visuals.weak_text_color = Some(p.text_secondary);
    visuals.hyperlink_color = p.accent_blue;
    visuals.warn_fg_color = p.warning;
    visuals.error_fg_color = p.danger;
    visuals.slider_trailing_fill = true;
    visuals.interact_cursor = Some(CursorIcon::PointingHand);

    visuals.selection.bg_fill = if is_light {
        Color32::from_rgba_unmultiplied(0x0B, 0x57, 0xD0, 40)
    } else {
        Color32::from_rgba_unmultiplied(0x3E, 0xA6, 0xFF, 58)
    };
    visuals.selection.stroke = Stroke::new(1.0, p.accent_blue);
    visuals.text_cursor.stroke = Stroke::new(1.8, p.accent_blue);

    visuals.window_shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(if is_light { 30 } else { 110 }),
    };
    visuals.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(if is_light { 26 } else { 96 }),
    };

    let hover_border = p.accent_blue.gamma_multiply(0.65);

    visuals.widgets.noninteractive.bg_fill = p.bg_surface;
    visuals.widgets.noninteractive.weak_bg_fill = p.bg_surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.expansion = 0.0;

    visuals.widgets.inactive.bg_fill = p.bg_card;
    visuals.widgets.inactive.weak_bg_fill = p.bg_card;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
    visuals.widgets.inactive.expansion = 0.0;

    visuals.widgets.hovered.bg_fill = p.bg_card_hover;
    visuals.widgets.hovered.weak_bg_fill = p.bg_card_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, hover_border);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.2, p.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = p.bg_card_hover;
    visuals.widgets.active.weak_bg_fill = p.bg_card_hover;
    visuals.widgets.active.bg_stroke = Stroke::new(1.2, p.accent_blue);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, p.text_primary);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = p.bg_elevated;
    visuals.widgets.open.weak_bg_fill = p.bg_card_hover;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, p.accent_blue);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.open.corner_radius = CornerRadius::same(8);
    visuals.widgets.open.expansion = 0.0;

    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.window_margin = Margin::same(14);
    style.spacing.menu_margin = Margin::same(8);
    style.spacing.interact_size = egui::vec2(36.0, 28.0);
    style.spacing.slider_rail_height = 6.0;
    style.spacing.combo_height = 280.0;
    style.spacing.scroll = egui::style::ScrollStyle::thin();

    ctx.set_style_of(theme, style);

    let zoom = if ui_scale == 0 {
        1.0
    } else {
        f32::from(ui_scale.clamp(75, 150)) / 100.0
    };
    ctx.set_zoom_factor(zoom);
}

pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let primary = load_first_font(&mut fonts, system_font_candidates());
    let monospace = load_first_font(&mut fonts, system_monospace_font_candidates());

    if let Some(ref primary_name) = primary
        && let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional)
    {
        prop.insert(0, primary_name.clone());
    }

    if let Some(mono_name) = monospace
        && let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace)
    {
        mono.insert(0, mono_name);
        if let Some(primary_name) = primary {
            mono.push(primary_name);
        }
    }

    ctx.set_fonts(fonts);
}

fn load_first_font(
    fonts: &mut FontDefinitions,
    candidates: &[(&'static str, &'static str)],
) -> Option<String> {
    for &(name, path) in candidates {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
        return Some(name.to_owned());
    }
    None
}

fn system_font_candidates() -> &'static [(&'static str, &'static str)] {
    #[cfg(target_os = "windows")]
    {
        // Load only the compact primary UI font; egui_system_font_provider resolves
        // CJK and emoji glyphs on demand via DirectWrite without duplicating multi-MB .ttc files.
        &[("sys_segoe_ui", r"C:\Windows\Fonts\segoeui.ttf")]
    }
    #[cfg(target_os = "macos")]
    {
        &[("sys_sfns", "/System/Library/Fonts/SFNS.ttf")]
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        &[
            (
                "sys_noto_sans",
                "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            ),
            ("sys_noto_sans", "/usr/share/fonts/noto/NotoSans-Regular.ttf"),
            (
                "sys_dejavu_sans",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            ),
            ("sys_dejavu_sans", "/usr/share/fonts/TTF/DejaVuSans.ttf"),
            (
                "sys_liberation_sans",
                "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
            ),
        ]
    }
}

fn system_monospace_font_candidates() -> &'static [(&'static str, &'static str)] {
    #[cfg(target_os = "windows")]
    {
        &[("sys_consolas", r"C:\Windows\Fonts\consola.ttf")]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            ("sys_sfns_mono", "/System/Library/Fonts/SFNSMono.ttf"),
            ("sys_menlo", "/System/Library/Fonts/Menlo.ttc"),
        ]
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        &[
            (
                "sys_dejavu_mono",
                "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            ),
            (
                "sys_dejavu_mono",
                "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            ),
            (
                "sys_dejavu_mono",
                "/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
            ),
            (
                "sys_liberation_mono",
                "/usr/share/fonts/liberation-mono/LiberationMono-Regular.ttf",
            ),
        ]
    }
}
