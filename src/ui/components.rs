//! Shared GTK building blocks for secondary pages. Dashboard and window
//! chrome intentionally use their own layout and untouched Adwaita styles.
use crate::i18n::tr;
use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

pub const INSET: i32 = 24;
pub const SECTION_GAP: i32 = 24;
pub const CONTROL_GAP: i32 = 8;
pub const ICON_SIZE: i32 = 24;
pub const CONTROL_HEIGHT: i32 = 36;

/// One inset and one source of vertical spacing, including in the rule editor.
pub fn content(spacing: i32) -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(spacing)
        .margin_top(INSET)
        .margin_bottom(INSET)
        .margin_start(INSET)
        .margin_end(INSET)
        .hexpand(true)
        .css_classes(["secondary-page"])
        .build()
}

/// Scroll the heading with the content. Data views with their own scrolling
/// results use `content` directly so their actions stay visible.
pub fn page(parent: &impl IsA<gtk::Box>, title: &str, description: &str) -> gtk::Box {
    let body = content(SECTION_GAP);
    body.append(&heading(title, description));
    let clamp = adw::Clamp::builder()
        .maximum_size(1040)
        .tightening_threshold(960)
        .child(&body)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&clamp)
        .build();
    parent.as_ref().append(&scroll);
    body
}

pub fn text(value: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(value)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .xalign(0.0)
        .build()
}

pub fn heading(title: &str, description: &str) -> gtk::Box {
    let header = gtk::Box::new(gtk::Orientation::Vertical, 6);
    header.set_hexpand(true);
    let label = text(&tr(title));
    label.set_accessible_role(gtk::AccessibleRole::Heading);
    label.add_css_class("title-2");
    header.append(&label);
    if !description.is_empty() {
        let subtitle = text(&tr(description));
        subtitle.add_css_class("page-description");
        header.append(&subtitle);
    }
    header
}

/// Text buttons expand for translations, not to the full height of their row.
/// Apply `suggested-action` or `destructive-action` only at the point of use.
pub fn button(label: &str) -> gtk::Button {
    gtk::Button::builder()
        .label(tr(label))
        .valign(gtk::Align::Center)
        .height_request(CONTROL_HEIGHT)
        .css_classes(["page-action"])
        .build()
}

/// GtkButton's icon-name and label properties replace one another. Keep both
/// in one child even when changing the action during a scan.
pub fn set_action(button: &gtk::Button, icon: &str, label: &str) {
    let label = tr(label);
    let child = adw::ButtonContent::builder()
        .icon_name(icon)
        .label(&label)
        .build();
    button.set_child(Some(&child));
    button.update_property(&[gtk::accessible::Property::Label(&label)]);
}

pub fn action(icon: &str, label: &str) -> gtk::Button {
    let button = button(label);
    set_action(&button, icon, label);
    button
}

pub fn choose_folder_button() -> gtk::Button {
    let button = action("folder-open-symbolic", "Choose Folder…");
    button.add_css_class("suggested-action");
    button
}

pub fn icon_button(icon: &str, label: &str) -> gtk::Button {
    let label = tr(label);
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(&label)
        .valign(gtk::Align::Center)
        .width_request(CONTROL_HEIGHT)
        .height_request(CONTROL_HEIGHT)
        .css_classes(["flat", "page-icon"])
        .build();
    button.update_property(&[gtk::accessible::Property::Label(&label)]);
    button
}

/// Both scanning tools show their size filter at the trailing edge.
pub fn minimum_size_filter(toolbar: &gtk::Box) -> gtk::ComboBoxText {
    let label = text(&tr("Minimum size"));
    label.set_hexpand(true);
    label.set_xalign(1.0);
    toolbar.append(&label);
    let combo = gtk::ComboBoxText::new();
    combo.set_valign(gtk::Align::Center);
    combo.set_height_request(CONTROL_HEIGHT);
    combo.update_relation(&[gtk::accessible::Relation::LabelledBy(&[label.upcast_ref()])]);
    toolbar.append(&combo);
    combo
}

pub fn row_switch(row: &adw::ActionRow, active: bool) -> gtk::Switch {
    let switch = gtk::Switch::builder()
        .active(active)
        .valign(gtk::Align::Center)
        .build();
    row.add_suffix(&switch);
    row.set_activatable_widget(Some(&switch));
    switch
}

pub fn number(label: &str, min: f64, max: f64, step: f64, value: f64) -> gtk::SpinButton {
    let spin = gtk::SpinButton::with_range(min, max, step);
    spin.set_digits(0);
    spin.set_numeric(true);
    // The largest supported cleanup limit is 100,000,000 files.
    spin.set_width_chars(9);
    spin.set_valign(gtk::Align::Center);
    spin.set_height_request(CONTROL_HEIGHT);
    spin.set_value(value);
    spin.update_property(&[gtk::accessible::Property::Label(&tr(label))]);
    spin
}

pub fn time_part(label: &str, max: f64, value: u8) -> gtk::SpinButton {
    let spin = number(label, 0.0, max, 1.0, value.into());
    spin.set_width_chars(2);
    spin.set_wrap(true);
    spin.set_tooltip_text(Some(&tr(label)));
    spin
}
