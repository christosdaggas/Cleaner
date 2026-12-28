use crate::models::ColorScheme;
use gtk4::{gdk, prelude::*};
use libadwaita as adw;

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ThemeSnapshot {
    pub window_bg: gdk::RGBA,
    pub window_fg: gdk::RGBA,
    pub view_bg: gdk::RGBA,
    pub view_fg: gdk::RGBA,
    pub headerbar_bg: gdk::RGBA,
    pub headerbar_fg: gdk::RGBA,
    pub sidebar_bg: gdk::RGBA,
    pub sidebar_fg: gdk::RGBA,
    pub secondary_sidebar_bg: gdk::RGBA,
    pub secondary_sidebar_fg: gdk::RGBA,
    pub card_bg: gdk::RGBA,
    pub card_fg: gdk::RGBA,
    pub dialog_bg: gdk::RGBA,
    pub dialog_fg: gdk::RGBA,
    pub popover_bg: gdk::RGBA,
    pub popover_fg: gdk::RGBA,
    pub tooltip_bg: gdk::RGBA,
    pub tooltip_fg: gdk::RGBA,
    pub accent_bg: gdk::RGBA,
    pub accent_fg: gdk::RGBA,
    pub accent_standalone: gdk::RGBA,
    pub success: gdk::RGBA,
    pub warning: gdk::RGBA,
    pub error: gdk::RGBA,
    pub destructive: gdk::RGBA,
    pub primary_text: gdk::RGBA,
    pub secondary_text: gdk::RGBA,
    pub border: gdk::RGBA,
    pub divider: gdk::RGBA,
    pub shade: gdk::RGBA,
    pub selection_bg: gdk::RGBA,
    pub selection_fg: gdk::RGBA,
    pub button_bg: gdk::RGBA,
    pub button_fg: gdk::RGBA,
    pub button_border: gdk::RGBA,
    pub flat_button_hover: gdk::RGBA,
    pub flat_button_pressed: gdk::RGBA,
    pub icon_button_fg: gdk::RGBA,
    pub text_button_fg: gdk::RGBA,
    pub link_fg: gdk::RGBA,
    pub entry_bg: gdk::RGBA,
    pub entry_fg: gdk::RGBA,
    pub entry_border: gdk::RGBA,
    pub focus_ring: gdk::RGBA,
    pub active_state: gdk::RGBA,
    pub hover_state: gdk::RGBA,
    pub pressed_state: gdk::RGBA,
    pub overlay_bg: gdk::RGBA,
    pub is_dark: bool,
    pub is_high_contrast: bool,
    pub reduced_motion: bool,
}

impl ThemeSnapshot {
    pub fn from_widget(widget: &impl IsA<gtk4::Widget>) -> Self {
        let widget = widget.as_ref();
        let style_manager = adw::StyleManager::default();
        let is_dark = style_manager.is_dark();
        let is_high_contrast = style_manager.is_high_contrast();
        let reduced_motion = !adw::is_animations_enabled(widget);
        let color = |name, fallback| lookup_color(widget, name, fallback);

        // Fall back to the nearest themed surface, not a sampled Adwaita palette.
        let (paper, ink) = if is_dark {
            (gdk::RGBA::BLACK, gdk::RGBA::WHITE)
        } else {
            (gdk::RGBA::WHITE, gdk::RGBA::BLACK)
        };
        let window_bg = color("window_bg_color", paper);
        let window_fg = color("window_fg_color", ink);
        let view_bg = color("view_bg_color", window_bg);
        let view_fg = color("view_fg_color", window_fg);
        let sidebar_bg = color("sidebar_bg_color", window_bg);
        let sidebar_fg = color("sidebar_fg_color", window_fg);
        let card_bg = color("card_bg_color", view_bg);
        let card_fg = color("card_fg_color", view_fg);
        let dialog_bg = color("dialog_bg_color", window_bg);
        let dialog_fg = color("dialog_fg_color", window_fg);
        let popover_bg = color("popover_bg_color", dialog_bg);
        let popover_fg = color("popover_fg_color", dialog_fg);

        // Match custom drawings to GTK, including user CSS overrides. The
        // StyleManager property exists only on libadwaita 1.6 and later.
        let accent_bg = color(
            "accent_bg_color",
            runtime_accent_color(&style_manager).unwrap_or(view_fg),
        );
        let accent_fg = color("accent_fg_color", view_bg);
        let accent_standalone = color("accent_color", accent_bg);
        let error = color("error_bg_color", color("error_color", view_fg));
        let border = color("border_color", window_fg.with_alpha(0.12));
        let shade = color(
            "shade_color",
            ink.with_alpha(if is_dark { 0.22 } else { 0.08 }),
        );
        let hover_state = window_fg.with_alpha(if is_high_contrast { 0.14 } else { 0.08 });
        let pressed_state = window_fg.with_alpha(if is_high_contrast { 0.20 } else { 0.12 });

        Self {
            window_bg,
            window_fg,
            view_bg,
            view_fg,
            headerbar_bg: color("headerbar_bg_color", window_bg),
            headerbar_fg: color("headerbar_fg_color", window_fg),
            sidebar_bg,
            sidebar_fg,
            secondary_sidebar_bg: color("secondary_sidebar_bg_color", sidebar_bg),
            secondary_sidebar_fg: color("secondary_sidebar_fg_color", sidebar_fg),
            card_bg,
            card_fg,
            dialog_bg,
            dialog_fg,
            popover_bg,
            popover_fg,
            tooltip_bg: popover_bg,
            tooltip_fg: popover_fg,
            accent_bg,
            accent_fg,
            accent_standalone,
            success: color("success_bg_color", color("success_color", view_fg)),
            warning: color("warning_bg_color", color("warning_color", view_fg)),
            error,
            destructive: color("destructive_bg_color", error),
            primary_text: view_fg,
            secondary_text: view_fg.with_alpha(if is_high_contrast { 0.82 } else { 0.72 }),
            border,
            divider: border.with_alpha(if is_high_contrast { 1.0 } else { 0.8 }),
            shade,
            selection_bg: accent_bg.with_alpha(if is_high_contrast { 0.28 } else { 0.18 }),
            selection_fg: view_fg,
            button_bg: card_bg,
            button_fg: card_fg,
            button_border: border.with_alpha(if is_high_contrast { 1.0 } else { 0.85 }),
            flat_button_hover: hover_state,
            flat_button_pressed: pressed_state,
            icon_button_fg: window_fg,
            text_button_fg: accent_standalone,
            link_fg: accent_standalone,
            entry_bg: view_bg,
            entry_fg: view_fg,
            entry_border: window_fg.with_alpha(if is_high_contrast { 0.28 } else { 0.14 }),
            focus_ring: accent_standalone.with_alpha(0.95),
            active_state: accent_bg.with_alpha(if is_high_contrast { 0.26 } else { 0.16 }),
            hover_state,
            pressed_state,
            overlay_bg: dialog_bg.with_alpha(if is_dark { 0.92 } else { 0.96 }),
            is_dark,
            is_high_contrast,
            reduced_motion,
        }
    }
}

pub fn apply_color_scheme(style_manager: &adw::StyleManager, scheme: ColorScheme) {
    let color_scheme = match scheme {
        ColorScheme::System => adw::ColorScheme::Default,
        ColorScheme::Light => adw::ColorScheme::ForceLight,
        ColorScheme::Dark => adw::ColorScheme::ForceDark,
    };

    style_manager.set_color_scheme(color_scheme);
}

pub fn sync_runtime_classes(widget: &impl IsA<gtk4::Widget>) {
    let widget = widget.as_ref();
    let style_manager = adw::StyleManager::default();
    set_class(widget, "data-cleaner-dark", style_manager.is_dark());
    set_class(
        widget,
        "data-cleaner-high-contrast",
        style_manager.is_high_contrast(),
    );
    set_class(
        widget,
        "data-cleaner-reduced-motion",
        !adw::is_animations_enabled(widget),
    );
}

pub fn transition_duration(widget: &impl IsA<gtk4::Widget>, default_ms: u32) -> u32 {
    if adw::is_animations_enabled(widget) {
        default_ms
    } else {
        0
    }
}

pub fn rgba_to_cairo(color: &gdk::RGBA) -> (f64, f64, f64, f64) {
    (
        color.red() as f64,
        color.green() as f64,
        color.blue() as f64,
        color.alpha() as f64,
    )
}

/// GTK 4.10 deprecated StyleContext, but Widget::color() only returns the
/// foreground, not arbitrary named colors needed for Cairo drawing.
#[allow(deprecated)]
pub fn lookup_color(widget: &gtk4::Widget, name: &str, fallback: gdk::RGBA) -> gdk::RGBA {
    widget
        .style_context()
        .lookup_color(name)
        .unwrap_or(fallback)
}

fn runtime_accent_color(style_manager: &adw::StyleManager) -> Option<gdk::RGBA> {
    style_manager
        .find_property("accent-color-rgba")
        .map(|_| style_manager.property::<gdk::RGBA>("accent-color-rgba"))
}

fn set_class(widget: &gtk4::Widget, css_class: &str, enabled: bool) {
    if enabled {
        widget.add_css_class(css_class);
    } else {
        widget.remove_css_class(css_class);
    }
}
