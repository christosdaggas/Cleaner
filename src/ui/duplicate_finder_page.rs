use super::dialogs;
use crate::i18n::{tr, tr_args, translate_widget_tree};
use crate::services::{
    find_duplicates, move_duplicates_to_trash, DuplicateFile, DuplicateGroup, DuplicateScanError,
    DuplicateScanOptions, DuplicateScanProgress, DuplicateScanResult, DuplicateScanStage,
    DuplicateTrashResult, DuplicateTrashTarget,
};
use crate::theme;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const DEFAULT_MINIMUM_SIZE: u64 = 1024 * 1024;

enum ScanMessage {
    Progress(DuplicateScanProgress),
    Finished(Result<DuplicateScanResult, DuplicateScanError>),
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct DuplicateFinderPage {
        pub roots: RefCell<Vec<PathBuf>>,
        pub roots_box: RefCell<Option<gtk4::Box>>,
        pub roots_scroll: RefCell<Option<gtk4::ScrolledWindow>>,
        pub add_button: RefCell<Option<gtk4::Button>>,
        pub scan_button: RefCell<Option<gtk4::Button>>,
        pub minimum_combo: RefCell<Option<gtk4::ComboBoxText>>,
        pub state_stack: RefCell<Option<gtk4::Stack>>,
        pub status_page: RefCell<Option<adw::StatusPage>>,
        pub scanning_box: RefCell<Option<gtk4::Box>>,
        pub spinner: RefCell<Option<gtk4::Spinner>>,
        pub progress_bar: RefCell<Option<gtk4::ProgressBar>>,
        pub progress_label: RefCell<Option<gtk4::Label>>,
        pub summary_title: RefCell<Option<gtk4::Label>>,
        pub summary_detail: RefCell<Option<gtk4::Label>>,
        pub scan_detail: RefCell<Option<gtk4::Label>>,
        pub groups_box: RefCell<Option<gtk4::Box>>,
        pub selected: RefCell<HashMap<PathBuf, DuplicateFile>>,
        pub selection_count: RefCell<Option<gtk4::Label>>,
        pub selection_size: RefCell<Option<gtk4::Label>>,
        pub trash_button: RefCell<Option<gtk4::Button>>,
        pub result: RefCell<Option<DuplicateScanResult>>,
        pub cancel_flag: RefCell<Option<Arc<AtomicBool>>>,
        pub operation_running: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DuplicateFinderPage {
        const NAME: &'static str = "DataCleanerDuplicateFinderPage";
        type Type = super::DuplicateFinderPage;
        type ParentType = gtk4::Box;
    }

    impl ObjectImpl for DuplicateFinderPage {}
    impl WidgetImpl for DuplicateFinderPage {}
    impl BoxImpl for DuplicateFinderPage {}
}

glib::wrapper! {
    pub struct DuplicateFinderPage(ObjectSubclass<imp::DuplicateFinderPage>)
        @extends gtk4::Widget, gtk4::Box;
}

impl DuplicateFinderPage {
    pub fn new() -> Self {
        let page: Self = glib::Object::builder()
            .property("orientation", gtk4::Orientation::Vertical)
            .property("spacing", 0)
            .build();
        page.setup_ui();
        page
    }

    fn setup_ui(&self) {
        let content = super::components::content(12);
        content.set_vexpand(true);
        self.append(&content);
        content.append(&super::components::heading(
            "Duplicate Finder",
            "Files are compared by content. Nothing moves to Trash without your confirmation.",
        ));
        content.append(&self.create_toolbar());
        content.append(&self.create_roots_strip());

        let state_stack = gtk4::Stack::new();
        state_stack.set_transition_type(gtk4::StackTransitionType::Crossfade);
        state_stack.set_transition_duration(theme::transition_duration(self, 180));
        state_stack.set_vexpand(true);
        state_stack.set_hexpand(true);

        let status_page = adw::StatusPage::new();
        status_page.set_title("Find Duplicate Files");
        state_stack.add_named(&status_page, Some("status"));

        let results = self.create_results_view();
        state_stack.add_named(&results, Some("results"));
        state_stack.set_visible_child_name("status");
        content.append(&state_stack);

        self.imp().state_stack.replace(Some(state_stack));
        self.imp().status_page.replace(Some(status_page));

        self.imp()
            .scanning_box
            .replace(Some(self.create_scanning_box()));
        self.refresh_roots();
        self.show_prompt();
    }

    fn create_toolbar(&self) -> gtk4::Widget {
        let toolbar = gtk4::Box::new(
            gtk4::Orientation::Horizontal,
            super::components::CONTROL_GAP,
        );
        let add_button = super::components::choose_folder_button();
        let page = self.downgrade();
        add_button.connect_clicked(move |_| {
            if let Some(page) = page.upgrade() {
                page.choose_folder();
            }
        });
        toolbar.append(&add_button);

        let scan_button = super::components::action("edit-find-symbolic", "Find Duplicates");
        scan_button.set_sensitive(false);
        let page = self.downgrade();
        scan_button.connect_clicked(move |button| {
            if let Some(page) = page.upgrade() {
                if page.operation_is_running() {
                    page.cancel_scan(button);
                } else {
                    page.start_scan();
                }
            }
        });
        toolbar.append(&scan_button);

        let minimum_combo = super::components::minimum_size_filter(&toolbar);
        minimum_combo.append(Some("0"), &tr("Any size"));
        minimum_combo.append(Some("1048576"), "1 MB");
        minimum_combo.append(Some("10485760"), "10 MB");
        minimum_combo.append(Some("104857600"), "100 MB");
        minimum_combo.append(Some("1073741824"), "1 GB");
        minimum_combo.set_active_id(Some("1048576"));
        minimum_combo.set_tooltip_text(Some(&tr("Used for the next scan")));

        self.imp().add_button.replace(Some(add_button));
        self.imp().scan_button.replace(Some(scan_button));
        self.imp().minimum_combo.replace(Some(minimum_combo));
        toolbar.upcast()
    }

    fn create_roots_strip(&self) -> gtk4::Widget {
        let scrolled = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .build();
        scrolled.add_css_class("duplicate-roots-scroll");
        scrolled.set_visible(false);

        let roots_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        roots_box.add_css_class("duplicate-roots");
        roots_box.set_valign(gtk4::Align::Center);
        scrolled.set_child(Some(&roots_box));

        self.imp().roots_box.replace(Some(roots_box));
        self.imp().roots_scroll.replace(Some(scrolled.clone()));
        scrolled.upcast()
    }

    fn create_scanning_box(&self) -> gtk4::Box {
        let scanning_box = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        scanning_box.set_halign(gtk4::Align::Center);

        let spinner = gtk4::Spinner::new();
        spinner.set_size_request(32, 32);
        spinner.set_halign(gtk4::Align::Center);
        scanning_box.append(&spinner);

        let progress_bar = gtk4::ProgressBar::new();
        progress_bar.set_width_request(360);
        progress_bar.set_show_text(false);
        progress_bar.add_css_class("duplicate-progress");
        scanning_box.append(&progress_bar);

        let progress_label = gtk4::Label::new(Some(&tr("Preparing scan…")));
        progress_label.add_css_class("caption");
        progress_label.add_css_class("dim-label");
        progress_label.set_justify(gtk4::Justification::Center);
        progress_label.set_wrap(true);
        progress_label.set_max_width_chars(64);
        scanning_box.append(&progress_label);

        self.imp().spinner.replace(Some(spinner));
        self.imp().progress_bar.replace(Some(progress_bar));
        self.imp().progress_label.replace(Some(progress_label));
        scanning_box
    }

    fn create_results_view(&self) -> gtk4::Widget {
        let results = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        results.set_vexpand(true);

        let summary = gtk4::Box::new(gtk4::Orientation::Horizontal, 16);
        summary.add_css_class("duplicate-summary");

        let copy = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
        copy.set_hexpand(true);
        let summary_title = super::components::text("");
        summary_title.add_css_class("heading");
        let summary_detail = super::components::text("");
        summary_detail.add_css_class("caption");
        summary_detail.add_css_class("page-description");
        copy.append(&summary_title);
        copy.append(&summary_detail);
        summary.append(&copy);

        let scan_detail = super::components::text("");
        scan_detail.set_xalign(1.0);
        scan_detail.add_css_class("caption");
        scan_detail.add_css_class("page-description");
        scan_detail.set_halign(gtk4::Align::End);
        scan_detail.set_valign(gtk4::Align::Center);
        summary.append(&scan_detail);
        results.append(&summary);

        let list_scrolled = gtk4::ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .min_content_height(180)
            .build();
        list_scrolled.add_css_class("duplicate-groups-scroll");

        let groups_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        groups_box.add_css_class("duplicate-groups");
        groups_box.set_margin_start(2);
        groups_box.set_margin_end(2);
        list_scrolled.set_child(Some(&groups_box));
        results.append(&list_scrolled);

        let bottom_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        bottom_bar.add_css_class("duplicate-selection-bar");
        let selection_copy = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        selection_copy.set_hexpand(true);
        let selection_count = super::components::text("");
        selection_count.add_css_class("heading");
        let selection_size = super::components::text("");
        selection_size.add_css_class("caption");
        selection_copy.append(&selection_count);
        selection_copy.append(&selection_size);

        let trash_button = super::components::action("user-trash-symbolic", "Move to Trash");
        trash_button.add_css_class("destructive-action");
        trash_button.set_sensitive(false);
        let page = self.downgrade();
        trash_button.connect_clicked(move |_| {
            if let Some(page) = page.upgrade() {
                page.confirm_move_to_trash();
            }
        });

        bottom_bar.append(&selection_copy);
        bottom_bar.append(&trash_button);
        results.append(&bottom_bar);

        self.imp().summary_title.replace(Some(summary_title));
        self.imp().summary_detail.replace(Some(summary_detail));
        self.imp().scan_detail.replace(Some(scan_detail));
        self.imp().groups_box.replace(Some(groups_box));
        self.imp().selection_count.replace(Some(selection_count));
        self.imp().selection_size.replace(Some(selection_size));
        self.imp().trash_button.replace(Some(trash_button));
        results.upcast()
    }

    fn choose_folder(&self) {
        if self.operation_is_running() {
            return;
        }
        let window = self
            .root()
            .and_then(|root| root.downcast::<gtk4::Window>().ok());
        let dialog = gtk4::FileChooserNative::new(
            Some(&tr("Add a Folder to Scan")),
            window.as_ref(),
            gtk4::FileChooserAction::SelectFolder,
            Some(&tr("Add Folder")),
            Some(&tr("Cancel")),
        );
        if let Some(home) = dirs::home_dir() {
            let _ = dialog.set_current_folder(Some(&gio::File::for_path(home)));
        }

        let page = self.downgrade();
        dialog.run_async(move |dialog, response| {
            if response == gtk4::ResponseType::Accept {
                if let Some(page) = page.upgrade() {
                    if let Some(path) = dialog.file().and_then(|file| file.path()) {
                        page.add_root(path);
                    }
                }
            }
            dialog.destroy();
        });
    }

    fn add_root(&self, path: PathBuf) {
        if self.operation_is_running() {
            return;
        }
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let mut roots = self.imp().roots.borrow_mut();
        if roots
            .iter()
            .any(|existing| path == *existing || path.starts_with(existing))
        {
            return;
        }
        roots.retain(|existing| !existing.starts_with(&path));
        roots.push(path);
        drop(roots);

        self.refresh_roots();
        self.clear_results();
    }

    fn remove_root(&self, path: &Path) {
        if self.operation_is_running() {
            return;
        }
        self.imp().roots.borrow_mut().retain(|root| root != path);
        self.refresh_roots();
        self.clear_results();
    }

    fn refresh_roots(&self) {
        let Some(roots_box) = self.imp().roots_box.borrow().as_ref().cloned() else {
            return;
        };
        while let Some(child) = roots_box.first_child() {
            roots_box.remove(&child);
        }

        let roots = self.imp().roots.borrow().clone();
        for root in &roots {
            roots_box.append(&self.create_root_chip(root));
        }

        if let Some(scroll) = self.imp().roots_scroll.borrow().as_ref() {
            scroll.set_visible(!roots.is_empty());
            scroll.set_sensitive(!self.operation_is_running());
        }
        if let Some(button) = self.imp().scan_button.borrow().as_ref() {
            if !self.operation_is_running() {
                button.set_sensitive(!roots.is_empty());
            }
        }
    }

    fn create_root_chip(&self, root: &Path) -> gtk4::Widget {
        let chip = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        chip.add_css_class("duplicate-root-chip");
        chip.set_valign(gtk4::Align::Center);

        let icon = gtk4::Image::from_icon_name("folder-symbolic");
        icon.set_pixel_size(16);
        chip.append(&icon);

        let display_name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| root.display().to_string());
        let label = gtk4::Label::new(Some(&display_name));
        label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        label.set_max_width_chars(26);
        label.set_tooltip_text(Some(&root.display().to_string()));
        chip.append(&label);

        let remove_button =
            super::components::icon_button("window-close-symbolic", "Remove this folder");
        remove_button.update_property(&[gtk4::accessible::Property::Description(
            &root.to_string_lossy(),
        )]);
        let page = self.downgrade();
        let path = root.to_path_buf();
        remove_button.connect_clicked(move |_| {
            if let Some(page) = page.upgrade() {
                page.remove_root(&path);
            }
        });
        chip.append(&remove_button);

        chip.upcast()
    }

    fn minimum_size(&self) -> u64 {
        self.imp()
            .minimum_combo
            .borrow()
            .as_ref()
            .and_then(|combo| combo.active_id())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(DEFAULT_MINIMUM_SIZE)
    }

    fn start_scan(&self) {
        if self.operation_is_running() {
            return;
        }
        let roots = self.imp().roots.borrow().clone();
        if roots.is_empty() {
            self.show_prompt();
            return;
        }
        if self.other_operation_is_running() {
            self.show_info_dialog(
                &tr("Operation in Progress"),
                &tr("Wait for the current cleanup operation to finish before finding duplicates."),
            );
            return;
        }

        let cancellation = Arc::new(AtomicBool::new(false));
        self.imp().cancel_flag.replace(Some(cancellation.clone()));
        self.imp().operation_running.set(true);
        self.set_controls_for_operation(true);
        self.show_scanning_status();

        let options = DuplicateScanOptions {
            minimum_size: self.minimum_size(),
            ..Default::default()
        };
        let (sender, receiver) = async_channel::unbounded();
        let worker_sender = sender.clone();
        crate::runtime().spawn_blocking(move || {
            let result = find_duplicates(&roots, options, cancellation, |progress| {
                let _ = worker_sender.try_send(ScanMessage::Progress(progress));
            });
            let _ = sender.send_blocking(ScanMessage::Finished(result));
        });

        let page = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(message) = receiver.recv().await {
                match message {
                    ScanMessage::Progress(progress) => page.update_progress(&progress),
                    ScanMessage::Finished(result) => {
                        page.finish_scan(result);
                        break;
                    }
                }
            }
        });
    }

    fn cancel_scan(&self, button: &gtk4::Button) {
        if let Some(flag) = self.imp().cancel_flag.borrow().as_ref() {
            flag.store(true, Ordering::Relaxed);
            super::components::set_action(button, "process-stop-symbolic", "Cancelling…");
            button.set_sensitive(false);
        }
    }

    fn set_controls_for_operation(&self, running: bool) {
        if let Some(button) = self.imp().add_button.borrow().as_ref() {
            button.set_sensitive(!running);
        }
        if let Some(button) = self.imp().scan_button.borrow().as_ref() {
            let scanning = running && self.imp().cancel_flag.borrow().is_some();
            let (icon, label) = if scanning {
                ("process-stop-symbolic", "Cancel Scan")
            } else if running {
                ("user-trash-symbolic", "Moving…")
            } else {
                ("edit-find-symbolic", "Find Duplicates")
            };
            super::components::set_action(button, icon, label);
            button.set_sensitive(scanning || (!running && !self.imp().roots.borrow().is_empty()));
        }
        if let Some(groups) = self.imp().groups_box.borrow().as_ref() {
            groups.set_sensitive(!running);
        }
        if let Some(combo) = self.imp().minimum_combo.borrow().as_ref() {
            combo.set_sensitive(!running);
        }
        if let Some(scroll) = self.imp().roots_scroll.borrow().as_ref() {
            scroll.set_sensitive(!running);
        }
        if let Some(button) = self.imp().trash_button.borrow().as_ref() {
            button.set_sensitive(!running && !self.imp().selected.borrow().is_empty());
        }
    }

    fn show_prompt(&self) {
        let roots = self.imp().roots.borrow();
        let description = if roots.is_empty() {
            tr("Choose one or more folders to compare their files by content.")
        } else if roots.len() == 1 {
            tr("One folder ready. Select Find Duplicates to start.")
        } else {
            tr_args(
                "{count} folders ready. Select Find Duplicates to start.",
                &[("{count}", &roots.len().to_string())],
            )
        };
        drop(roots);
        self.show_status("edit-copy-symbolic", "Find Duplicate Files", &description);
    }

    fn show_scanning_status(&self) {
        if let Some(spinner) = self.imp().spinner.borrow().as_ref() {
            spinner.set_visible(true);
            spinner.start();
        }
        if let Some(progress) = self.imp().progress_bar.borrow().as_ref() {
            progress.set_fraction(0.0);
            progress.pulse();
        }
        if let Some(label) = self.imp().progress_label.borrow().as_ref() {
            label.set_text(&tr("Collecting files…"));
        }
        if let Some(status) = self.imp().status_page.borrow().as_ref() {
            status.set_tooltip_text(None);
            status.set_icon_name(None);
            status.set_title(&tr("Looking for Duplicates…"));
            status.set_description(Some(&tr("Scanning folder contents")));
            if let Some(scanning_box) = self.imp().scanning_box.borrow().as_ref() {
                status.set_child(Some(scanning_box));
            }
        }
        if let Some(stack) = self.imp().state_stack.borrow().as_ref() {
            stack.set_visible_child_name("status");
        }
    }

    fn update_progress(&self, progress: &DuplicateScanProgress) {
        match progress.stage {
            DuplicateScanStage::Collecting => {
                if let Some(spinner) = self.imp().spinner.borrow().as_ref() {
                    spinner.start();
                }
                if let Some(bar) = self.imp().progress_bar.borrow().as_ref() {
                    bar.pulse();
                }
                if let Some(label) = self.imp().progress_label.borrow().as_ref() {
                    label.set_text(&tr_args(
                        "{files} files in {folders} folders",
                        &[
                            ("{files}", &progress.files_seen.to_string()),
                            ("{folders}", &progress.directories_seen.to_string()),
                        ],
                    ));
                }
            }
            stage => {
                if let Some(spinner) = self.imp().spinner.borrow().as_ref() {
                    spinner.stop();
                    spinner.set_visible(false);
                }
                let fraction = progress.processed as f64 / progress.total.max(1) as f64;
                if let Some(bar) = self.imp().progress_bar.borrow().as_ref() {
                    bar.set_fraction(fraction);
                }
                if let Some(label) = self.imp().progress_label.borrow().as_ref() {
                    let message = match stage {
                        DuplicateScanStage::Sampling => "Sampling files… {percent}%",
                        DuplicateScanStage::Hashing => "Reading file contents… {percent}%",
                        _ => "Verifying matches… {percent}%",
                    };
                    label.set_text(&tr_args(
                        message,
                        &[("{percent}", &((fraction * 100.0) as u64).to_string())],
                    ));
                }
            }
        }
        if let Some(label) = self.imp().progress_label.borrow().as_ref() {
            let tooltip = progress
                .current_path
                .as_ref()
                .map(|path| path.display().to_string());
            label.set_tooltip_text(tooltip.as_deref());
        }
    }

    fn finish_scan(&self, result: Result<DuplicateScanResult, DuplicateScanError>) {
        self.imp().operation_running.set(false);
        self.imp().cancel_flag.replace(None);
        self.set_controls_for_operation(false);

        match result {
            Ok(result) if result.groups.is_empty() => {
                self.imp().result.replace(None);
                self.imp().selected.borrow_mut().clear();
                self.refresh_selection_summary();
                let mut description = tr_args(
                    "{files} files were checked. No files with identical content were found.",
                    &[("{files}", &result.files_scanned.to_string())],
                );
                if !result.skipped.is_empty() {
                    description.push_str(&format!(
                        "\n{}",
                        tr_args(
                            "{count} entries could not be read.",
                            &[("{count}", &result.skipped.len().to_string())],
                        )
                    ));
                }
                if result.skipped.is_empty() {
                    self.show_status(
                        "object-select-symbolic",
                        "No Duplicates Found",
                        &description,
                    );
                } else {
                    self.show_status("dialog-warning-symbolic", "Scan Incomplete", &description);
                    if let Some(status) = self.imp().status_page.borrow().as_ref() {
                        status.set_tooltip_text(Some(&result.skipped.join("\n")));
                    }
                }
            }
            Ok(result) => {
                self.imp().result.replace(Some(result));
                self.render_results(true);
                if let Some(stack) = self.imp().state_stack.borrow().as_ref() {
                    stack.set_visible_child_name("results");
                }
            }
            Err(DuplicateScanError::Cancelled) => {
                if self.imp().result.borrow().is_some() {
                    if let Some(stack) = self.imp().state_stack.borrow().as_ref() {
                        stack.set_visible_child_name("results");
                    }
                } else {
                    self.show_status(
                        "process-stop-symbolic",
                        "Scan Cancelled",
                        &tr("Choose a folder when you are ready to find duplicates."),
                    );
                }
            }
            Err(error) => {
                self.show_status(
                    "dialog-error-symbolic",
                    "Could Not Find Duplicates",
                    &error.to_string(),
                );
            }
        }
    }

    fn render_results(&self, preselect_duplicates: bool) {
        let Some(result) = self.imp().result.borrow().as_ref().cloned() else {
            return;
        };
        let Some(groups_box) = self.imp().groups_box.borrow().as_ref().cloned() else {
            return;
        };
        while let Some(child) = groups_box.first_child() {
            groups_box.remove(&child);
        }
        self.imp().selected.borrow_mut().clear();

        self.update_summary(&result);
        for group in &result.groups {
            groups_box.append(&self.create_group_widget(group, preselect_duplicates));
        }
        self.refresh_selection_summary();
    }

    fn update_summary(&self, result: &DuplicateScanResult) {
        let group_count = result.groups.len();
        let duplicate_count = result.duplicate_file_count();
        let wasted = result.total_wasted_bytes();

        if let Some(label) = self.imp().summary_title.borrow().as_ref() {
            label.set_text(&if group_count == 1 {
                tr("1 duplicate group")
            } else {
                tr_args(
                    "{count} duplicate groups",
                    &[("{count}", &group_count.to_string())],
                )
            });
        }
        if let Some(label) = self.imp().summary_detail.borrow().as_ref() {
            label.set_text(&tr_args(
                "{count} duplicate files · {size} can be reclaimed",
                &[
                    ("{count}", &duplicate_count.to_string()),
                    ("{size}", &bytesize::ByteSize(wasted).to_string()),
                ],
            ));
        }
        if let Some(label) = self.imp().scan_detail.borrow().as_ref() {
            let mut text = tr_args(
                "{count} files scanned",
                &[("{count}", &result.files_scanned.to_string())],
            );
            if !result.skipped.is_empty() {
                text.push_str(&tr_args(
                    " · {count} skipped",
                    &[("{count}", &result.skipped.len().to_string())],
                ));
            }
            label.set_text(&text);
            label.set_tooltip_text(Some(&if result.skipped.is_empty() {
                tr("All readable files were checked")
            } else {
                let details = result
                    .skipped
                    .iter()
                    .take(10)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                tr_args(
                    "{count} entries could not be read\n{details}",
                    &[
                        ("{count}", &result.skipped.len().to_string()),
                        ("{details}", &details),
                    ],
                )
            }));
        }
    }

    fn create_group_widget(
        &self,
        group: &DuplicateGroup,
        preselect_duplicates: bool,
    ) -> gtk4::Widget {
        let card = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        card.add_css_class("duplicate-group");

        let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        header.add_css_class("duplicate-group-header");

        let icon = gtk4::Image::from_icon_name("edit-copy-symbolic");
        icon.set_pixel_size(20);
        icon.add_css_class("accent");
        header.append(&icon);

        let titles = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
        titles.set_hexpand(true);
        let keeper = &group.files[0];
        let keeper_name = keeper
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| keeper.path.display().to_string());
        let name = gtk4::Label::new(Some(&keeper_name));
        name.set_halign(gtk4::Align::Start);
        name.set_xalign(0.0);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        name.add_css_class("heading");
        let details = gtk4::Label::new(Some(&tr_args(
            "{count} files · {size} can be reclaimed",
            &[
                ("{count}", &group.files.len().to_string()),
                (
                    "{size}",
                    &bytesize::ByteSize(group.wasted_bytes).to_string(),
                ),
            ],
        )));
        details.set_halign(gtk4::Align::Start);
        details.set_xalign(0.0);
        details.add_css_class("caption");
        details.add_css_class("dim-label");
        titles.append(&name);
        titles.append(&details);
        header.append(&titles);

        let actions = gtk4::Box::new(
            gtk4::Orientation::Horizontal,
            super::components::CONTROL_GAP,
        );
        actions.set_valign(gtk4::Align::Center);
        let select_all = super::components::button("Select All");
        select_all.add_css_class("flat");
        let clear = super::components::button("Deselect All");
        clear.add_css_class("flat");
        actions.append(&select_all);
        actions.append(&clear);
        header.append(&actions);
        card.append(&header);

        let rows = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let mut checks = Vec::new();
        for (index, file) in group.files.iter().enumerate() {
            let keeper = index == 0;
            let (row, check) = self.create_file_row(file, keeper, preselect_duplicates);
            if !keeper {
                checks.push(check);
            }
            rows.append(&row);
        }
        card.append(&rows);

        let checks_for_all = checks.clone();
        select_all.connect_clicked(move |_| {
            for check in &checks_for_all {
                check.set_active(true);
            }
        });
        let checks_for_clear = checks;
        clear.connect_clicked(move |_| {
            for check in &checks_for_clear {
                check.set_active(false);
            }
        });

        card.upcast()
    }

    fn create_file_row(
        &self,
        file: &DuplicateFile,
        keeper: bool,
        preselect: bool,
    ) -> (gtk4::Widget, gtk4::CheckButton) {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        row.add_css_class("duplicate-row");
        if keeper {
            row.add_css_class("duplicate-keeper-row");
        }

        let check = gtk4::CheckButton::new();
        check.update_property(&[gtk4::accessible::Property::Label(
            &file.path.to_string_lossy(),
        )]);
        if keeper {
            check.set_sensitive(false);
            check.set_tooltip_text(Some(&tr("This copy stays in place and cannot be selected")));
        } else {
            check.set_tooltip_text(Some(&tr("Select this copy for Trash")));
            let page = self.downgrade();
            let selected_file = file.clone();
            check.connect_toggled(move |check| {
                if let Some(page) = page.upgrade() {
                    page.update_selection(&selected_file, check.is_active());
                }
            });
            if preselect {
                check.set_active(true);
            }
        }
        row.append(&check);

        let icon = gtk4::Image::from_icon_name(if keeper {
            "object-select-symbolic"
        } else {
            "text-x-generic-symbolic"
        });
        icon.set_pixel_size(18);
        if keeper {
            icon.add_css_class("success");
        } else {
            icon.add_css_class("accent");
        }
        row.append(&icon);

        let titles = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
        titles.set_hexpand(true);
        let name = gtk4::Label::new(Some(&file.path.file_name().map_or_else(
            || file.path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )));
        name.set_halign(gtk4::Align::Start);
        name.set_xalign(0.0);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let path = gtk4::Label::new(Some(&file.path.display().to_string()));
        path.set_halign(gtk4::Align::Start);
        path.set_xalign(0.0);
        path.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        path.add_css_class("caption");
        path.add_css_class("dim-label");
        path.set_tooltip_text(Some(&file.path.display().to_string()));
        titles.append(&name);
        titles.append(&path);
        row.append(&titles);

        if keeper {
            let badge = gtk4::Label::new(Some(&tr("Keep")));
            badge.add_css_class("duplicate-keep-badge");
            badge.set_valign(gtk4::Align::Center);
            row.append(&badge);
        }

        let modified = file
            .modified
            .map(chrono::DateTime::<chrono::Local>::from)
            .map(|date| date.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| tr("date unavailable"));
        let date = gtk4::Label::new(Some(&modified));
        date.set_width_chars(10);
        date.set_halign(gtk4::Align::End);
        date.add_css_class("caption");
        date.add_css_class("dim-label");
        row.append(&date);

        let size = gtk4::Label::new(Some(&bytesize::ByteSize(file.size).to_string()));
        size.set_width_chars(10);
        size.set_halign(gtk4::Align::End);
        size.add_css_class("heading");
        row.append(&size);

        (row.upcast(), check)
    }

    fn update_selection(&self, file: &DuplicateFile, active: bool) {
        if active {
            self.imp()
                .selected
                .borrow_mut()
                .insert(file.path.clone(), file.clone());
        } else {
            self.imp().selected.borrow_mut().remove(&file.path);
        }
        self.refresh_selection_summary();
    }

    fn refresh_selection_summary(&self) {
        let selected = self.imp().selected.borrow();
        let count = selected.len();
        let total: u64 = selected.values().map(|file| file.size).sum();
        drop(selected);

        if let Some(label) = self.imp().selection_count.borrow().as_ref() {
            label.set_text(&if count == 0 {
                tr("Nothing selected")
            } else if count == 1 {
                tr("1 duplicate selected")
            } else {
                tr_args(
                    "{count} duplicates selected",
                    &[("{count}", &count.to_string())],
                )
            });
        }
        if let Some(label) = self.imp().selection_size.borrow().as_ref() {
            label.set_text(&if count == 0 {
                tr("Keep labels mark the copy that stays; select the copies to remove")
            } else {
                tr_args(
                    "{size} will be moved to Trash",
                    &[("{size}", &bytesize::ByteSize(total).to_string())],
                )
            });
        }
        if let Some(button) = self.imp().trash_button.borrow().as_ref() {
            button.set_sensitive(count > 0 && !self.operation_is_running());
        }
    }

    fn confirm_move_to_trash(&self) {
        if self.operation_is_running() {
            return;
        }
        let mut selected = {
            let result = self.imp().result.borrow();
            let Some(scan) = result.as_ref() else { return };
            let paths = self.imp().selected.borrow();
            scan.trash_targets(|path| paths.contains_key(path))
        };
        if selected.is_empty() {
            return;
        }
        selected.sort_by(|left, right| left.copy.path.cmp(&right.copy.path));
        let total: u64 = selected.iter().map(|target| target.copy.size).sum();
        let preview = selected
            .iter()
            .take(5)
            .map(|target| format!("• {}", target.copy.path.display()))
            .collect::<Vec<_>>()
            .join("\n");
        let remainder = selected.len().saturating_sub(5);
        let more = if remainder > 0 {
            tr_args(
                "\n• and {count} more",
                &[("{count}", &remainder.to_string())],
            )
        } else {
            String::new()
        };
        let message = tr_args(
            "Move {count} duplicate {item_word} ({size}) to Trash?\n\n{preview}{more}\n\nThe kept copy of each group stays in place. Files can be restored from Trash.",
            &[
                ("{count}", &selected.len().to_string()),
                (
                    "{item_word}",
                    &if selected.len() == 1 {
                        tr("file")
                    } else {
                        tr("files")
                    },
                ),
                ("{size}", &bytesize::ByteSize(total).to_string()),
                ("{preview}", &preview),
                ("{more}", &more),
            ],
        );
        let window = self
            .root()
            .and_then(|root| root.downcast::<gtk4::Window>().ok());
        let dialog =
            dialogs::message_dialog(window.as_ref(), &tr("Move Duplicates to Trash?"), &message);
        dialog.add_response("cancel", &tr("Cancel"));
        dialog.add_response("trash", &tr("Move to Trash"));
        dialog.set_response_appearance("trash", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let page = self.downgrade();
        dialog.connect_response(None, move |_, response| {
            if response == "trash" {
                if let Some(page) = page.upgrade() {
                    page.start_trash_operation(selected.clone());
                }
            }
        });
        translate_widget_tree(&dialog);
        dialog.present();
    }

    fn start_trash_operation(&self, targets: Vec<DuplicateTrashTarget>) {
        if self.operation_is_running() {
            return;
        }
        if self.other_operation_is_running() {
            self.show_info_dialog(
                &tr("Operation in Progress"),
                &tr("Wait for the current cleanup operation to finish before moving duplicates."),
            );
            return;
        }
        let Some(roots) = self
            .imp()
            .result
            .borrow()
            .as_ref()
            .map(|result| result.roots.clone())
        else {
            return;
        };

        self.imp().operation_running.set(true);
        self.set_controls_for_operation(true);
        let (sender, receiver) = async_channel::bounded(1);
        crate::runtime().spawn_blocking(move || {
            let result = move_duplicates_to_trash(&roots, &targets);
            let _ = sender.send_blocking(result);
        });

        let page = self.clone();
        glib::spawn_future_local(async move {
            let Ok(result) = receiver.recv().await else {
                page.imp().operation_running.set(false);
                page.set_controls_for_operation(false);
                page.show_info_dialog(
                    &tr("Trash Operation Failed"),
                    &tr("The operation did not return a result."),
                );
                return;
            };
            page.finish_trash_operation(result);
        });
    }

    fn finish_trash_operation(&self, result: DuplicateTrashResult) {
        self.imp().operation_running.set(false);
        self.set_controls_for_operation(false);

        let moved_paths: std::collections::HashSet<PathBuf> =
            result.moved.iter().map(|(path, _)| path.clone()).collect();
        let groups_remain = if let Some(scan) = self.imp().result.borrow_mut().as_mut() {
            for group in &mut scan.groups {
                group.files.retain(|file| !moved_paths.contains(&file.path));
                group.refresh_wasted_bytes();
            }
            scan.groups.retain(|group| group.files.len() > 1);
            !scan.groups.is_empty()
        } else {
            false
        };

        self.imp().selected.borrow_mut().clear();
        if groups_remain {
            self.render_results(false);
            if let Some(stack) = self.imp().state_stack.borrow().as_ref() {
                stack.set_visible_child_name("results");
            }
        } else {
            self.imp().result.replace(None);
            if let Some(groups_box) = self.imp().groups_box.borrow().as_ref() {
                while let Some(child) = groups_box.first_child() {
                    groups_box.remove(&child);
                }
            }
            self.refresh_selection_summary();
            self.show_status(
                "object-select-symbolic",
                "All Duplicates Removed",
                &tr_args(
                    "Moved {count} duplicate files ({size}) to Trash.",
                    &[
                        ("{count}", &result.moved.len().to_string()),
                        (
                            "{size}",
                            &bytesize::ByteSize(result.bytes_moved()).to_string(),
                        ),
                    ],
                ),
            );
        }

        let moved = result.moved.len();
        let failed = result.failed.len();
        let failure_details = result
            .failed
            .iter()
            .take(3)
            .map(|(path, reason)| format!("\n{}: {}", path.display(), reason))
            .collect::<String>();
        let message = tr_args(
            "Moved {moved} duplicate files ({size}) to Trash.\n{failed} items failed.{details}",
            &[
                ("{moved}", &moved.to_string()),
                (
                    "{size}",
                    &bytesize::ByteSize(result.bytes_moved()).to_string(),
                ),
                ("{failed}", &failed.to_string()),
                ("{details}", &failure_details),
            ],
        );
        let title = if moved > 0 {
            tr("Duplicates Moved to Trash")
        } else {
            tr("Nothing Was Moved")
        };
        self.show_info_dialog(&title, &message);
    }

    fn clear_results(&self) {
        if self.operation_is_running() {
            return;
        }
        self.imp().result.replace(None);
        self.imp().selected.borrow_mut().clear();
        if let Some(groups_box) = self.imp().groups_box.borrow().as_ref() {
            while let Some(child) = groups_box.first_child() {
                groups_box.remove(&child);
            }
        }
        self.refresh_selection_summary();
        self.show_prompt();
    }

    fn show_status(&self, icon: &str, title: &str, description: &str) {
        if let Some(spinner) = self.imp().spinner.borrow().as_ref() {
            spinner.stop();
            spinner.set_visible(true);
        }
        if let Some(status) = self.imp().status_page.borrow().as_ref() {
            status.set_child(Option::<&gtk4::Widget>::None);
            status.set_tooltip_text(None);
            status.set_icon_name(Some(icon));
            status.set_title(&tr(title));
            status.set_description(Some(&tr(description)));
        }
        if let Some(stack) = self.imp().state_stack.borrow().as_ref() {
            stack.set_visible_child_name("status");
        }
    }

    fn other_operation_is_running(&self) -> bool {
        self.root()
            .and_then(|root| root.downcast::<gtk4::Window>().ok())
            .and_then(|window| window.downcast::<crate::ui::MainWindow>().ok())
            .map(|window| window.operation_is_running())
            .unwrap_or(false)
    }

    pub fn operation_is_running(&self) -> bool {
        self.imp().operation_running.get()
    }

    pub fn show_operation_running_dialog(&self) {
        self.show_info_dialog(
            &tr("Duplicate Operation in Progress"),
            &tr("Cancel the current duplicate scan or wait for the Trash operation to finish before closing Data Cleaner."),
        );
    }

    fn show_info_dialog(&self, title: &str, message: &str) {
        let window = self
            .root()
            .and_then(|root| root.downcast::<gtk4::Window>().ok());
        let dialog = dialogs::message_dialog(window.as_ref(), &tr(title), &tr(message));
        dialog.add_response("ok", &tr("OK"));
        dialog.set_default_response(Some("ok"));
        translate_widget_tree(&dialog);
        dialog.present();
    }
}

impl Default for DuplicateFinderPage {
    fn default() -> Self {
        Self::new()
    }
}
