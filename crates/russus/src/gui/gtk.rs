//! Linux front end: GTK 4 (uses only GTK 4.0 API so it runs on older distros).

#![allow(deprecated)] // ComboBoxText, MessageDialog, FileChooserNative: fine on all GTK 4 versions

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk4 as gtk;
use gtk::prelude::*;
use gtk::{gio, glib, pango};

use super::{text, Controller, Finished, Form, APP_NAME, SCHEMES};

struct Ui {
    window: gtk::ApplicationWindow,
    device: gtk::ComboBoxText,
    refresh: gtk::Button,
    image: gtk::Entry,
    select: gtk::Button,
    summary: gtk::Label,
    scheme: gtk::ComboBoxText,
    target: gtk::Entry,
    label: gtk::Entry,
    verify: gtk::CheckButton,
    show_all: gtk::CheckButton,
    bypass_req: gtk::CheckButton,
    bypass_online: gtk::CheckButton,
    local_user: gtk::CheckButton,
    local_user_name: gtk::Entry,
    skip_privacy: gtk::CheckButton,
    progress: gtk::ProgressBar,
    status: gtk::Label,
    start: gtk::Button,
    close: gtk::Button,
}

struct State {
    ui: Ui,
    ctl: RefCell<Controller>,
    chooser: RefCell<Option<gtk::FileChooserNative>>,
    /// Drive ids last shown, to avoid rebuilding the list needlessly.
    shown_ids: RefCell<Vec<String>>,
}

type S = Rc<State>;

const APP_ID: &str = "io.github.russus.Russus";

/// Makes the generated icon (assets/icon.txt, see build.rs) available to GTK
/// and sets it as the default window icon. Installed builds should also ship
/// it in the hicolor theme with a matching .desktop file, which is what
/// Wayland compositors use for the taskbar.
fn install_icon() {
    const PNG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/icon-256.png"));
    let dir = glib::user_cache_dir().join("russus").join("icons");
    if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(dir.join(format!("{APP_ID}.png")), PNG).is_ok() {
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::IconTheme::for_display(&display).add_search_path(&dir);
        }
    }
    gtk::Window::set_default_icon_name(APP_ID);
}

pub fn run() {
    let app = gtk::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::HANDLES_OPEN).build();
    app.connect_activate(|app| {
        build(app, None);
    });
    app.connect_open(|app, files, _| {
        build(app, files.first().and_then(|f| f.path()));
    });
    // Don't let GTK interpret our arguments; pass a file to open, if any.
    let args: Vec<String> = std::iter::once(APP_NAME.to_string()).chain(std::env::args().skip(1).take(1)).collect();
    app.run_with_args(&args);
}

fn section(title: &str, child: &impl IsA<gtk::Widget>) -> gtk::Frame {
    let frame = gtk::Frame::new(None);
    let l = gtk::Label::new(None);
    l.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(title)));
    frame.set_label_widget(Some(&l));
    child.set_margin_start(12);
    child.set_margin_end(12);
    child.set_margin_top(8);
    child.set_margin_bottom(12);
    frame.set_child(Some(child));
    frame
}

fn caption(t: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(t));
    l.set_xalign(0.0);
    l
}

/// The desktop's light/dark preference at startup: the XDG desktop portal
/// (GNOME, KDE and others), then GNOME's setting directly.
/// RUSSUS_THEME=dark|light overrides it.
fn system_prefers_dark() -> bool {
    match std::env::var("RUSSUS_THEME").as_deref() {
        Ok("dark") => return true,
        Ok("light") => return false,
        _ => {}
    }
    if let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        // Newer portals have ReadOne; older ones only Read (one more variant level).
        for method in ["ReadOne", "Read"] {
            let args = ("org.freedesktop.appearance", "color-scheme").to_variant();
            let reply = conn.call_sync(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Settings",
                method,
                Some(&args),
                None,
                gio::DBusCallFlags::NONE,
                1000,
                gio::Cancellable::NONE,
            );
            if let Ok(reply) = reply {
                let mut v = reply.child_value(0);
                while let Some(inner) = v.as_variant() {
                    v = inner;
                }
                if let Some(scheme) = v.get::<u32>() {
                    return scheme == 1; // 1 = prefer dark
                }
            }
        }
    }
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("dark"))
        .unwrap_or(false)
}

fn build(app: &gtk::Application, open: Option<PathBuf>) {
    if let Some(w) = app.active_window() {
        w.present();
        return;
    }
    install_icon();
    if system_prefers_dark() {
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_application_prefer_dark_theme(true);
        }
    }
    let window = gtk::ApplicationWindow::builder().application(app).title(APP_NAME).resizable(false).build();

    // --- Drive Properties
    let grid = gtk::Grid::builder().row_spacing(4).column_spacing(12).build();
    let device = gtk::ComboBoxText::new();
    device.set_hexpand(true);
    let refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh.set_tooltip_text(Some("Refresh drive list"));
    let dev_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    dev_row.append(&device);
    dev_row.append(&refresh);
    let image = gtk::Entry::builder().editable(false).hexpand(true).placeholder_text("No image selected").build();
    let select = gtk::Button::with_label(text::SELECT);
    let img_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    img_row.append(&image);
    img_row.append(&select);
    let summary = caption(text::NO_IMAGE);
    summary.set_ellipsize(pango::EllipsizeMode::End);
    summary.add_css_class("dim-label");
    let scheme = gtk::ComboBoxText::new();
    for (name, _) in SCHEMES {
        scheme.append_text(name);
    }
    scheme.set_active(Some(0));
    let target = gtk::Entry::builder().text(text::TARGET_BIOS_UEFI).editable(false).can_focus(false).build();
    let label = gtk::Entry::builder().max_length(11).build();
    let verify = gtk::CheckButton::with_label(text::VERIFY);
    let show_all = gtk::CheckButton::with_label(text::SHOW_ALL);

    grid.attach(&caption(text::DEVICE), 0, 0, 2, 1);
    grid.attach(&dev_row, 0, 1, 2, 1);
    grid.attach(&caption(text::BOOT_SELECTION), 0, 2, 2, 1);
    grid.attach(&img_row, 0, 3, 2, 1);
    grid.attach(&summary, 0, 4, 2, 1);
    grid.attach(&caption(text::PARTITION_SCHEME), 0, 5, 1, 1);
    grid.attach(&caption(text::TARGET_SYSTEM), 1, 5, 1, 1);
    grid.attach(&scheme, 0, 6, 1, 1);
    grid.attach(&target, 1, 6, 1, 1);
    grid.attach(&caption(text::VOLUME_LABEL), 0, 7, 1, 1);
    grid.attach(&label, 0, 8, 1, 2);
    grid.attach(&verify, 1, 8, 1, 1);
    grid.attach(&show_all, 1, 9, 1, 1);
    grid.set_column_homogeneous(true);

    // --- Windows Setup Options
    let opts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let bypass_req = gtk::CheckButton::with_label(text::BYPASS_REQ);
    let bypass_online = gtk::CheckButton::with_label(text::BYPASS_ONLINE);
    let local_user = gtk::CheckButton::with_label(text::LOCAL_USER);
    let local_user_name = gtk::Entry::builder().hexpand(true).max_length(20).build();
    let user_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    user_row.append(&local_user);
    user_row.append(&local_user_name);
    let skip_privacy = gtk::CheckButton::with_label(text::SKIP_PRIVACY);
    bypass_req.set_active(true);
    bypass_online.set_active(true);
    opts.append(&bypass_req);
    opts.append(&bypass_online);
    opts.append(&user_row);
    opts.append(&skip_privacy);

    // --- Status
    let status_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let progress = gtk::ProgressBar::new();
    progress.set_pulse_step(0.05);
    let status = caption(text::READY);
    status.set_ellipsize(pango::EllipsizeMode::End);
    status_box.append(&progress);
    status_box.append(&status);

    // --- Buttons
    let start = gtk::Button::with_label(text::START);
    start.add_css_class("suggested-action");
    let close = gtk::Button::with_label(text::CLOSE);
    start.set_size_request(100, -1);
    close.set_size_request(100, -1);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    buttons.append(&start);
    buttons.append(&close);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_start(12);
    root.set_margin_end(12);
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_size_request(440, -1);
    root.append(&section(text::DRIVE_PROPERTIES, &grid));
    root.append(&section(text::WINDOWS_OPTIONS, &opts));
    root.append(&section(text::STATUS, &status_box));
    root.append(&buttons);
    window.set_child(Some(&root));

    let st: S = Rc::new(State {
        ui: Ui {
            window: window.clone(),
            device,
            refresh,
            image,
            select,
            summary,
            scheme,
            target,
            label,
            verify,
            show_all,
            bypass_req,
            bypass_online,
            local_user,
            local_user_name,
            skip_privacy,
            progress,
            status,
            start,
            close,
        },
        ctl: RefCell::new(Controller::new()),
        chooser: RefCell::new(None),
        shown_ids: RefCell::new(Vec::new()),
    });

    connect(&st);
    refresh_drives(&st, true);
    update_enabled(&st);
    if let Some(p) = open {
        load_image(&st, p);
    }

    // Pick up drives being plugged in / removed.
    {
        let st = st.clone();
        glib::timeout_add_local(Duration::from_secs(2), move || {
            if !st.ctl.borrow().is_running() {
                refresh_drives(&st, false);
            }
            glib::ControlFlow::Continue
        });
    }
    window.present();
}

fn form(st: &S) -> Form {
    let u = &st.ui;
    Form {
        drive: u.device.active().map(|i| i as usize),
        scheme: u.scheme.active().unwrap_or(0) as usize,
        label: u.label.text().to_string(),
        verify: u.verify.is_active(),
        show_all: u.show_all.is_active(),
        bypass_requirements: u.bypass_req.is_active(),
        bypass_online_account: u.bypass_online.is_active(),
        local_user_enabled: u.local_user.is_active(),
        local_user: u.local_user_name.text().to_string(),
        skip_privacy: u.skip_privacy.is_active(),
    }
}

/// Re-lists drives. With `force == false` the combo box is only rebuilt when
/// the set of drives changed.
fn refresh_drives(st: &S, force: bool) {
    let f = form(st);
    let sel = st.ctl.borrow_mut().refresh_drives(f.show_all, f.drive);
    let ids: Vec<String> = st.ctl.borrow().drives.iter().map(|d| d.id.clone()).collect();
    if !force && *st.shown_ids.borrow() == ids {
        return;
    }
    *st.shown_ids.borrow_mut() = ids;
    let names = st.ctl.borrow().drive_names();
    let d = &st.ui.device;
    d.remove_all();
    if names.is_empty() {
        d.append_text(text::NO_DRIVES);
    }
    for n in &names {
        d.append_text(n);
    }
    d.set_active(Some(sel.unwrap_or(0) as u32));
    update_enabled(st);
}

/// "Target system" follows the partition scheme and the image.
fn update_target(st: &S) {
    let i = st.ui.scheme.active().unwrap_or(0) as usize;
    st.ui.target.set_text(st.ctl.borrow().target_system(i));
}

fn update_enabled(st: &S) {
    let u = &st.ui;
    let ctl = st.ctl.borrow();
    let idle = !ctl.is_running();
    let win = ctl.is_windows_image();
    for w in [u.device.upcast_ref::<gtk::Widget>(), u.refresh.upcast_ref(), u.select.upcast_ref(), u.verify.upcast_ref(), u.show_all.upcast_ref()] {
        w.set_sensitive(idle);
    }
    for w in [
        u.scheme.upcast_ref::<gtk::Widget>(),
        u.label.upcast_ref(),
        u.bypass_req.upcast_ref(),
        u.bypass_online.upcast_ref(),
        u.local_user.upcast_ref(),
        u.skip_privacy.upcast_ref(),
    ] {
        w.set_sensitive(idle && win);
    }
    u.local_user_name.set_sensitive(idle && win && u.local_user.is_active());
    u.start.set_sensitive(idle && ctl.image.is_some() && !ctl.drives.is_empty());
    u.close.set_label(if idle { text::CLOSE } else { text::CANCEL });
}

fn load_image(st: &S, path: PathBuf) {
    let r = st.ctl.borrow_mut().load_image(&path);
    {
        let ctl = st.ctl.borrow();
        st.ui.image.set_text(&ctl.image_path().map(|p| p.display().to_string()).unwrap_or_default());
        st.ui.summary.set_text(&ctl.image_summary());
        st.ui.label.set_text(&ctl.default_label());
    }
    update_target(st);
    update_enabled(st);
    if let Err(e) = r {
        alert(st, gtk::MessageType::Error, &e, |_| {});
    }
}

/// Shows a modal message; `then(true)` is called if the user pressed OK.
fn alert(st: &S, kind: gtk::MessageType, msg: &str, then: impl Fn(bool) + 'static) {
    let buttons = if matches!(kind, gtk::MessageType::Question | gtk::MessageType::Warning) {
        gtk::ButtonsType::OkCancel
    } else {
        gtk::ButtonsType::Ok
    };
    let (head, body) = msg.split_once("\n\n").unwrap_or((msg, ""));
    let d = gtk::MessageDialog::builder()
        .transient_for(&st.ui.window)
        .modal(true)
        .message_type(kind)
        .buttons(buttons)
        .text(head)
        .secondary_text(body)
        .build();
    d.connect_response(move |d, r| {
        d.close();
        then(r == gtk::ResponseType::Ok);
    });
    d.present();
}

fn connect(st: &S) {
    let u = &st.ui;
    {
        let st = st.clone();
        u.refresh.connect_clicked(move |_| refresh_drives(&st, true));
    }
    {
        let st = st.clone();
        u.show_all.connect_toggled(move |_| refresh_drives(&st, true));
    }
    {
        let st = st.clone();
        u.local_user.connect_toggled(move |_| update_enabled(&st));
    }
    {
        let st = st.clone();
        u.scheme.connect_changed(move |_| update_target(&st));
    }
    {
        let st = st.clone();
        u.select.connect_clicked(move |_| {
            let fc = gtk::FileChooserNative::new(
                Some("Select image"),
                Some(&st.ui.window),
                gtk::FileChooserAction::Open,
                Some("_Open"),
                Some("_Cancel"),
            );
            let filter = gtk::FileFilter::new();
            filter.set_name(Some(text::FILE_FILTER_NAME));
            for p in ["*.iso", "*.ISO", "*.img", "*.IMG"] {
                filter.add_pattern(p);
            }
            fc.add_filter(&filter);
            let st2 = st.clone();
            fc.connect_response(move |fc, r| {
                if r == gtk::ResponseType::Accept {
                    if let Some(p) = fc.file().and_then(|f| f.path()) {
                        load_image(&st2, p);
                    }
                }
                st2.chooser.borrow_mut().take();
            });
            fc.show();
            *st.chooser.borrow_mut() = Some(fc);
        });
    }
    {
        // Drop an ISO anywhere on the window.
        let st = st.clone();
        let drop = gtk::DropTarget::new(gio::File::static_type(), gtk::gdk::DragAction::COPY);
        drop.connect_drop(move |_, value, _, _| {
            if st.ctl.borrow().is_running() {
                return false;
            }
            match value.get::<gio::File>().ok().and_then(|f| f.path()) {
                Some(p) => {
                    load_image(&st, p);
                    true
                }
                None => false,
            }
        });
        u.window.add_controller(drop);
    }
    {
        let st = st.clone();
        u.start.connect_clicked(move |_| on_start(&st));
    }
    {
        let st = st.clone();
        u.close.connect_clicked(move |_| {
            if ask_close(&st) {
                st.ui.window.destroy();
            }
        });
    }
    {
        let st = st.clone();
        u.window.connect_close_request(move |_| if ask_close(&st) { glib::Propagation::Proceed } else { glib::Propagation::Stop });
    }
}

/// Returns true if the window may close; while writing, offers to cancel.
fn ask_close(st: &S) -> bool {
    if !st.ctl.borrow().is_running() {
        return true;
    }
    let st2 = st.clone();
    alert(st, gtk::MessageType::Question, text::CANCEL_QUESTION, move |ok| {
        if ok {
            st2.ctl.borrow_mut().cancel();
        }
    });
    false
}

fn on_start(st: &S) {
    let prepared = st.ctl.borrow().prepare(&form(st));
    let (job, question) = match prepared {
        Ok(p) => p,
        Err(e) => return alert(st, gtk::MessageType::Info, &e, |_| {}),
    };
    let st2 = st.clone();
    alert(st, gtk::MessageType::Warning, &question, move |ok| {
        if !ok {
            return;
        }
        let r = st2.ctl.borrow_mut().start(job.clone());
        update_enabled(&st2);
        match r {
            Ok(()) => {
                st2.ui.status.set_text("Waiting for administrator permission…");
                let st3 = st2.clone();
                glib::timeout_add_local(Duration::from_millis(100), move || poll(&st3));
            }
            Err(e) => alert(&st2, gtk::MessageType::Error, &e, |_| {}),
        }
    });
}

fn poll(st: &S) -> glib::ControlFlow {
    let (status, finished) = st.ctl.borrow_mut().poll();
    let u = &st.ui;
    u.status.set_text(&status.text);
    match status.fraction {
        Some(f) => u.progress.set_fraction(f),
        None => u.progress.pulse(),
    }
    let Some(finished) = finished else { return glib::ControlFlow::Continue };
    update_enabled(st);
    refresh_drives(st, true);
    match finished {
        Finished::Success(m) => {
            u.progress.set_fraction(1.0);
            u.status.set_text("Done");
            alert(st, gtk::MessageType::Info, &m, |_| {});
        }
        Finished::Failed(e) => {
            u.progress.set_fraction(0.0);
            u.status.set_text("Failed");
            alert(st, gtk::MessageType::Error, &format!("The operation failed.\n\n{e}"), |_| {});
        }
        Finished::Cancelled => {
            u.progress.set_fraction(0.0);
            u.status.set_text("Cancelled");
        }
    }
    glib::ControlFlow::Break
}
