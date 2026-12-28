use crate::models::{BrowserDataType, BrowserRule, BrowserType};
use crate::storage::Storage;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::sync::Arc;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct BrowsersPage {
        pub storage: RefCell<Option<Arc<Storage>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for BrowsersPage {
        const NAME: &'static str = "DataCleanerBrowsersPage";
        type Type = super::BrowsersPage;
        type ParentType = gtk4::Box;
    }

    impl ObjectImpl for BrowsersPage {
        fn constructed(&self) {
            self.parent_constructed();
        }
    }

    impl WidgetImpl for BrowsersPage {}
    impl BoxImpl for BrowsersPage {}
}

glib::wrapper! {
    pub struct BrowsersPage(ObjectSubclass<imp::BrowsersPage>)
        @extends gtk4::Widget, gtk4::Box;
}

impl BrowsersPage {
    pub fn new(storage: Arc<Storage>) -> Self {
        let page: Self = glib::Object::builder()
            .property("orientation", gtk4::Orientation::Vertical)
            .property("spacing", 0)
            .build();

        page.imp().storage.replace(Some(storage));
        page.setup_ui();
        page
    }

    fn setup_ui(&self) {
        let content = super::components::page(
            self,
            "Browser Cleanup",
            "Installed browsers can be configured below. Browsers that are not installed remain visible but unavailable.",
        );
        let group = adw::PreferencesGroup::new();
        for browser in BrowserType::all() {
            group.add(&self.create_browser_section(*browser));
        }
        content.append(&group);
    }

    fn create_browser_section(&self, browser: BrowserType) -> adw::ExpanderRow {
        let storage = self.imp().storage.borrow().as_ref().unwrap().clone();
        let rules = storage.get_browser_rules();
        let installed = browser.is_installed();

        let expander = adw::ExpanderRow::new();
        expander.set_title(browser.display_name());
        expander.set_subtitle(if installed {
            "Installed"
        } else {
            "Not installed"
        });
        expander.set_sensitive(installed);

        // Load browser icon from resources
        let icon = gtk4::Image::new();
        icon.set_pixel_size(super::components::ICON_SIZE);

        // Try to load from embedded resources first
        let resource_path = browser.icon_resource();
        if gio::resources_get_info(resource_path, gio::ResourceLookupFlags::NONE).is_ok() {
            icon.set_resource(Some(resource_path));
        } else {
            // Fallback to system icon
            icon.set_icon_name(Some(browser.icon_name()));
        }

        expander.add_prefix(&icon);
        expander.set_enable_expansion(installed);

        // Find rules for this browser
        for data_type in BrowserDataType::all() {
            let rule = rules
                .iter()
                .find(|r| r.browser == browser && r.data_type == *data_type);
            let is_enabled = rule.map(|r| r.enabled).unwrap_or(false);

            let row = adw::ActionRow::new();
            row.set_title(data_type.display_name());
            if let Some(reason) = data_type.unsupported_reason(browser) {
                row.set_subtitle(&crate::i18n::tr(reason));
                row.set_sensitive(false);
                expander.add_row(&row);
                continue;
            }
            row.set_subtitle(data_type.description());

            if data_type.is_sensitive() {
                let warning = gtk4::Image::from_icon_name("dialog-warning-symbolic");
                warning.add_css_class("warning");
                warning.set_tooltip_text(Some(&crate::i18n::tr(data_type.description())));
                row.add_suffix(&warning);
            }

            let switch = super::components::row_switch(&row, is_enabled);

            // Handle switch toggle
            let storage_clone = storage.clone();
            let browser_type = browser;
            let dt = *data_type;
            switch.connect_active_notify(move |sw| {
                let enabled = sw.is_active();
                if let Err(e) = storage_clone.update_browser_rules(|rules| {
                    if let Some(rule) = rules
                        .iter_mut()
                        .find(|r| r.browser == browser_type && r.data_type == dt)
                    {
                        rule.enabled = enabled;
                    } else {
                        let mut rule = BrowserRule::new(browser_type, dt);
                        rule.enabled = enabled;
                        rules.push(rule);
                    }
                }) {
                    tracing::warn!("Failed to update browser rules: {}", e);
                }
            });

            expander.add_row(&row);
        }

        expander
    }
}
