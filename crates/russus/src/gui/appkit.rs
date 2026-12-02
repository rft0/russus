//! macOS front end: AppKit via objc2.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBackingStoreType, NSBox, NSButton, NSColor, NSControlStateValueOff,
    NSControlStateValueOn, NSImage, NSLineBreakMode, NSMenu, NSMenuItem, NSOpenPanel, NSPopUpButton, NSProgressIndicator,
    NSTextField, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{NSArray, NSData, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSTimer, NSURL};

use super::{text, Controller, Finished, Form, APP_NAME, SCHEMES};

/// Content size in points.
const W: f64 = 460.0;
const H: f64 = 540.0;

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// Rect from top-left based coordinates (AppKit's origin is bottom-left).
fn rect(x: f64, top: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, H - top - h), NSSize::new(w, h))
}

struct Ui {
    window: Retained<NSWindow>,
    device: Retained<NSPopUpButton>,
    refresh: Retained<NSButton>,
    image: Retained<NSTextField>,
    select: Retained<NSButton>,
    summary: Retained<NSTextField>,
    scheme: Retained<NSPopUpButton>,
    target: Retained<NSTextField>,
    label: Retained<NSTextField>,
    verify: Retained<NSButton>,
    show_all: Retained<NSButton>,
    bypass_req: Retained<NSButton>,
    bypass_online: Retained<NSButton>,
    local_user: Retained<NSButton>,
    local_user_name: Retained<NSTextField>,
    skip_privacy: Retained<NSButton>,
    progress: Retained<NSProgressIndicator>,
    status: Retained<NSTextField>,
    start: Retained<NSButton>,
    close: Retained<NSButton>,
}

struct App {
    ui: Ui,
    ctl: Controller,
    shown_ids: Vec<String>,
}

#[derive(Default)]
struct Ivars {
    app: RefCell<Option<App>>,
    pending_open: RefCell<Option<PathBuf>>,
    ticks: Cell<u32>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; Delegate has no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RussusDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _n: &NSNotification) {
            self.build();
            let path = self.ivars().pending_open.borrow_mut().take();
            if let Some(p) = path {
                self.load_image(p);
            }
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last_window_closed(&self, _app: &NSApplication) -> bool {
            true
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            if self.may_close() {
                NSApplicationTerminateReply::TerminateNow
            } else {
                NSApplicationTerminateReply::TerminateCancel
            }
        }

        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _app: &NSApplication, urls: &NSArray<NSURL>) {
            let Some(path) = urls.firstObject().and_then(|u| u.path()).map(|p| PathBuf::from(p.to_string())) else {
                return;
            };
            if self.ivars().app.borrow().is_some() {
                self.load_image(path);
            } else {
                *self.ivars().pending_open.borrow_mut() = Some(path);
            }
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _w: &NSWindow) -> bool {
            self.may_close()
        }
    }

    impl Delegate {
        #[unsafe(method(refresh:))]
        fn on_refresh(&self, _s: Option<&AnyObject>) {
            self.refresh_drives(true);
        }

        #[unsafe(method(toggled:))]
        fn on_toggled(&self, _s: Option<&AnyObject>) {
            self.refresh_drives(true);
        }

        /// "Target system" follows the partition scheme.
        #[unsafe(method(schemeChanged:))]
        fn on_scheme_changed(&self, _s: Option<&AnyObject>) {
            if let Some(a) = self.ivars().app.borrow().as_ref() {
                let i = a.ui.scheme.indexOfSelectedItem().max(0) as usize;
                a.ui.target.setStringValue(&ns(a.ctl.target_system(i)));
            }
        }

        #[unsafe(method(localUser:))]
        fn on_local_user(&self, _s: Option<&AnyObject>) {
            self.update_enabled();
        }

        #[unsafe(method(select:))]
        fn on_select(&self, _s: Option<&AnyObject>) {
            let mtm = self.mtm();
            let panel = NSOpenPanel::openPanel(mtm);
            panel.setCanChooseDirectories(false);
            panel.setAllowsMultipleSelection(false);
            panel.setTitle(Some(&ns("Select image")));
            if panel.runModal() == 1 {
                if let Some(p) = panel.URL().and_then(|u| u.path()) {
                    self.load_image(PathBuf::from(p.to_string()));
                }
            }
        }

        #[unsafe(method(start:))]
        fn on_start(&self, _s: Option<&AnyObject>) {
            self.start();
        }

        #[unsafe(method(close:))]
        fn on_close(&self, _s: Option<&AnyObject>) {
            if self.may_close() {
                let w = self.ivars().app.borrow().as_ref().map(|a| a.ui.window.clone());
                if let Some(w) = w {
                    w.close();
                }
            }
        }

        #[unsafe(method(tick:))]
        fn on_tick(&self, _t: &NSTimer) {
            self.tick();
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        unsafe { msg_send![super(this), init] }
    }

    fn mtm(&self) -> MainThreadMarker {
        MainThreadMarker::from(self)
    }

    fn target(&self) -> &AnyObject {
        self.as_ref()
    }

    fn alert(&self, style: NSAlertStyle, msg: &str, with_cancel: bool) -> bool {
        let a = NSAlert::new(self.mtm());
        let (head, body) = msg.split_once("\n\n").unwrap_or((msg, ""));
        a.setMessageText(&ns(head));
        a.setInformativeText(&ns(body));
        a.setAlertStyle(style);
        a.addButtonWithTitle(&ns("OK"));
        if with_cancel {
            a.addButtonWithTitle(&ns("Cancel"));
        }
        a.runModal() == NSAlertFirstButtonReturn
    }

    fn build(&self) {
        let mtm = self.mtm();
        let target = Some(self.target());

        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(W, H)),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&ns(APP_NAME));
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        let content: Retained<NSView> = window.contentView().expect("window has a content view");

        let add = |v: &NSView| content.addSubview(v);
        let group = |title: &str, top: f64, h: f64| {
            let b = NSBox::initWithFrame(NSBox::alloc(mtm), rect(12.0, top, W - 24.0, h));
            b.setTitle(&ns(title));
            add(&b);
        };
        let caption = |t: &str, x: f64, top: f64, w: f64| {
            let l = NSTextField::labelWithString(&ns(t), mtm);
            l.setFrame(rect(x, top, w, 17.0));
            add(&l);
            l
        };
        let field = |t: &str, x: f64, top: f64, w: f64, editable: bool| {
            let f = NSTextField::textFieldWithString(&ns(t), mtm);
            f.setFrame(rect(x, top, w, 22.0));
            f.setEditable(editable);
            add(&f);
            f
        };
        let popup = |x: f64, top: f64, w: f64| {
            let p = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), rect(x, top, w, 26.0), false);
            add(&p);
            p
        };
        let check = |t: &str, x: f64, top: f64, w: f64, action| {
            let c = unsafe { NSButton::checkboxWithTitle_target_action(&ns(t), target, action, mtm) };
            c.setFrame(rect(x, top, w, 18.0));
            add(&c);
            c
        };
        let button = |t: &str, x: f64, top: f64, w: f64, action| {
            let b = unsafe { NSButton::buttonWithTitle_target_action(&ns(t), target, action, mtm) };
            b.setFrame(rect(x, top, w, 32.0));
            add(&b);
            b
        };

        let (ix, iw) = (26.0, W - 52.0);
        let half = (iw - 16.0) / 2.0;

        group(text::DRIVE_PROPERTIES, 8.0, 268.0);
        caption(text::DEVICE, ix, 34.0, iw);
        let device = popup(ix, 54.0, iw - 40.0);
        let refresh = button("↻", ix + iw - 36.0, 51.0, 38.0, Some(sel!(refresh:)));
        caption(text::BOOT_SELECTION, ix, 86.0, iw);
        let image = field("", ix, 106.0, iw - 100.0, false);
        let select = button(text::SELECT, ix + iw - 94.0, 101.0, 96.0, Some(sel!(select:)));
        let summary = caption(text::NO_IMAGE, ix, 134.0, iw);
        summary.setTextColor(Some(&NSColor::secondaryLabelColor()));
        summary.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        caption(text::PARTITION_SCHEME, ix, 160.0, half);
        caption(text::TARGET_SYSTEM, ix + half + 16.0, 160.0, half);
        let scheme = popup(ix, 178.0, half);
        unsafe {
            scheme.setTarget(target);
            scheme.setAction(Some(sel!(schemeChanged:)));
        }
        let target_field = field(text::TARGET_BIOS_UEFI, ix + half + 16.0, 180.0, half, false);
        caption(text::VOLUME_LABEL, ix, 212.0, half);
        let label = field("", ix, 232.0, half, true);
        let verify = check(text::VERIFY, ix + half + 16.0, 222.0, half, None);
        let show_all = check(text::SHOW_ALL, ix + half + 16.0, 244.0, half, Some(sel!(toggled:)));

        group(text::WINDOWS_OPTIONS, 282.0, 128.0);
        let bypass_req = check(text::BYPASS_REQ, ix, 310.0, iw, None);
        let bypass_online = check(text::BYPASS_ONLINE, ix, 334.0, iw, None);
        let local_user = check(text::LOCAL_USER, ix, 358.0, 250.0, Some(sel!(localUser:)));
        let local_user_name = field("", ix + 254.0, 356.0, iw - 254.0, true);
        let skip_privacy = check(text::SKIP_PRIVACY, ix, 382.0, iw, None);

        group(text::STATUS, 416.0, 74.0);
        let progress = NSProgressIndicator::initWithFrame(NSProgressIndicator::alloc(mtm), rect(ix, 440.0, iw, 20.0));
        progress.setIndeterminate(false);
        progress.setMinValue(0.0);
        progress.setMaxValue(1.0);
        add(&progress);
        let status = caption(text::READY, ix, 464.0, iw);
        status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);

        let start = button(text::START, W - 12.0 - 212.0, 498.0, 104.0, Some(sel!(start:)));
        let close = button(text::CLOSE, W - 12.0 - 104.0, 498.0, 104.0, Some(sel!(close:)));
        start.setKeyEquivalent(&ns("\r"));

        for (name, _) in SCHEMES {
            scheme.addItemWithTitle(&ns(name));
        }
        bypass_req.setState(NSControlStateValueOn);
        bypass_online.setState(NSControlStateValueOn);

        *self.ivars().app.borrow_mut() = Some(App {
            ui: Ui {
                window: window.clone(),
                device,
                refresh,
                image,
                select,
                summary,
                scheme,
                target: target_field,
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
            ctl: Controller::new(),
            shown_ids: Vec::new(),
        });
        self.refresh_drives(true);

        unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(0.1, self.target(), sel!(tick:), None, true);
        }
        window.center();
        window.makeKeyAndOrderFront(None);
    }

    fn form(a: &App) -> Form {
        let u = &a.ui;
        let on = |b: &NSButton| b.state() == NSControlStateValueOn;
        let sel = u.device.indexOfSelectedItem();
        Form {
            drive: (sel >= 0).then_some(sel as usize),
            scheme: u.scheme.indexOfSelectedItem().max(0) as usize,
            label: u.label.stringValue().to_string(),
            verify: on(&u.verify),
            show_all: on(&u.show_all),
            bypass_requirements: on(&u.bypass_req),
            bypass_online_account: on(&u.bypass_online),
            local_user_enabled: on(&u.local_user),
            local_user: u.local_user_name.stringValue().to_string(),
            skip_privacy: on(&u.skip_privacy),
        }
    }

    fn refresh_drives(&self, force: bool) {
        let mut guard = self.ivars().app.borrow_mut();
        let Some(a) = guard.as_mut() else { return };
        let f = Self::form(a);
        let sel = a.ctl.refresh_drives(f.show_all, f.drive);
        let ids: Vec<String> = a.ctl.drives.iter().map(|d| d.id.clone()).collect();
        if !force && ids == a.shown_ids {
            return;
        }
        a.shown_ids = ids;
        a.ui.device.removeAllItems();
        let names = a.ctl.drive_names();
        if names.is_empty() {
            a.ui.device.addItemWithTitle(&ns(text::NO_DRIVES));
        }
        for n in &names {
            a.ui.device.addItemWithTitle(&ns(n));
        }
        a.ui.device.selectItemAtIndex(sel.unwrap_or(0) as isize);
        drop(guard);
        self.update_enabled();
    }

    fn update_enabled(&self) {
        let guard = self.ivars().app.borrow();
        let Some(a) = guard.as_ref() else { return };
        let u = &a.ui;
        let idle = !a.ctl.is_running();
        let win = a.ctl.is_windows_image();
        u.device.setEnabled(idle);
        u.refresh.setEnabled(idle);
        u.select.setEnabled(idle);
        u.verify.setEnabled(idle);
        u.show_all.setEnabled(idle);
        u.scheme.setEnabled(idle && win);
        u.label.setEnabled(idle && win);
        for b in [&u.bypass_req, &u.bypass_online, &u.local_user, &u.skip_privacy] {
            b.setEnabled(idle && win);
        }
        u.local_user_name.setEnabled(idle && win && u.local_user.state() == NSControlStateValueOn);
        u.start.setEnabled(idle && a.ctl.image.is_some() && !a.ctl.drives.is_empty());
        u.close.setTitle(&ns(if idle { text::CLOSE } else { text::CANCEL }));
    }

    fn load_image(&self, path: PathBuf) {
        let err = {
            let mut guard = self.ivars().app.borrow_mut();
            let Some(a) = guard.as_mut() else { return };
            if a.ctl.is_running() {
                return;
            }
            let r = a.ctl.load_image(&path);
            a.ui.image.setStringValue(&ns(&a.ctl.image_path().map(|p| p.display().to_string()).unwrap_or_default()));
            a.ui.summary.setStringValue(&ns(&a.ctl.image_summary()));
            a.ui.label.setStringValue(&ns(&a.ctl.default_label()));
            let i = a.ui.scheme.indexOfSelectedItem().max(0) as usize;
            a.ui.target.setStringValue(&ns(a.ctl.target_system(i)));
            r.err()
        };
        self.update_enabled();
        if let Some(e) = err {
            self.alert(NSAlertStyle::Critical, &e, false);
        }
    }

    fn start(&self) {
        let prepared = {
            let guard = self.ivars().app.borrow();
            let Some(a) = guard.as_ref() else { return };
            a.ctl.prepare(&Self::form(a))
        };
        let (job, question) = match prepared {
            Ok(p) => p,
            Err(e) => {
                self.alert(NSAlertStyle::Informational, &e, false);
                return;
            }
        };
        if !self.alert(NSAlertStyle::Warning, &question, true) {
            return;
        }
        let err = {
            let mut guard = self.ivars().app.borrow_mut();
            let Some(a) = guard.as_mut() else { return };
            let r = a.ctl.start(job);
            if r.is_ok() {
                a.ui.progress.setIndeterminate(true);
                unsafe { a.ui.progress.startAnimation(None) };
                a.ui.status.setStringValue(&ns("Waiting for administrator permission…"));
            }
            r.err()
        };
        self.update_enabled();
        if let Some(e) = err {
            self.alert(NSAlertStyle::Critical, &e, false);
        }
    }

    /// True if the window/app may close; while writing, offers to cancel.
    fn may_close(&self) -> bool {
        let running = self.ivars().app.borrow().as_ref().map(|a| a.ctl.is_running()).unwrap_or(false);
        if !running {
            return true;
        }
        if self.alert(NSAlertStyle::Warning, text::CANCEL_QUESTION, true) {
            if let Some(a) = self.ivars().app.borrow_mut().as_mut() {
                a.ctl.cancel();
            }
        }
        false
    }

    fn tick(&self) {
        // Look for newly plugged-in drives every 2 seconds while idle.
        let n = self.ivars().ticks.get().wrapping_add(1);
        self.ivars().ticks.set(n);
        let running = self.ivars().app.borrow().as_ref().map(|a| a.ctl.is_running()).unwrap_or(false);
        if !running {
            if n % 20 == 0 {
                self.refresh_drives(false);
            }
            return;
        }
        let finished = {
            let mut guard = self.ivars().app.borrow_mut();
            let Some(a) = guard.as_mut() else { return };
            let (status, finished) = a.ctl.poll();
            let p = &a.ui.progress;
            match status.fraction {
                Some(f) => {
                    if p.isIndeterminate() {
                        unsafe { p.stopAnimation(None) };
                        p.setIndeterminate(false);
                    }
                    p.setDoubleValue(f);
                }
                None => {
                    if !p.isIndeterminate() {
                        p.setIndeterminate(true);
                        unsafe { p.startAnimation(None) };
                    }
                }
            }
            a.ui.status.setStringValue(&ns(&status.text));
            if let Some(f) = &finished {
                unsafe { p.stopAnimation(None) };
                p.setIndeterminate(false);
                p.setDoubleValue(if matches!(f, Finished::Success(_)) { 1.0 } else { 0.0 });
                a.ui.status.setStringValue(&ns(match f {
                    Finished::Success(_) => "Done",
                    Finished::Cancelled => "Cancelled",
                    Finished::Failed(_) => "Failed",
                }));
            }
            finished
        };
        let Some(finished) = finished else { return };
        self.update_enabled();
        self.refresh_drives(true);
        match finished {
            Finished::Success(m) => {
                self.alert(NSAlertStyle::Informational, &m, false);
            }
            Finished::Failed(e) => {
                self.alert(NSAlertStyle::Critical, &format!("The operation failed.\n\n{e}"), false);
            }
            Finished::Cancelled => {}
        }
    }
}

fn menu_item(mtm: MainThreadMarker, title: &str, action: objc2::runtime::Sel, key: &str) -> Retained<NSMenuItem> {
    unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &ns(title), Some(action), &ns(key)) }
}

fn main_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let bar = NSMenu::new(mtm);

    let app_item = NSMenuItem::new(mtm);
    let app_menu = NSMenu::new(mtm);
    app_menu.addItem(&menu_item(mtm, &format!("Quit {APP_NAME}"), sel!(terminate:), "q"));
    app_item.setSubmenu(Some(&app_menu));
    bar.addItem(&app_item);

    // Standard Edit menu so copy/paste work in text fields.
    let edit_item = NSMenuItem::new(mtm);
    let edit = NSMenu::new(mtm);
    edit.setTitle(&ns("Edit"));
    edit.addItem(&menu_item(mtm, "Cut", sel!(cut:), "x"));
    edit.addItem(&menu_item(mtm, "Copy", sel!(copy:), "c"));
    edit.addItem(&menu_item(mtm, "Paste", sel!(paste:), "v"));
    edit.addItem(&menu_item(mtm, "Select All", sel!(selectAll:), "a"));
    edit_item.setSubmenu(Some(&edit));
    bar.addItem(&edit_item);
    bar
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("must run on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.setMainMenu(Some(&main_menu(mtm)));
    // Dock icon (generated from assets/icon.txt by build.rs).
    let png = NSData::with_bytes(include_bytes!(concat!(env!("OUT_DIR"), "/icon-256.png")));
    if let Some(icon) = NSImage::initWithData(NSImage::alloc(), &png) {
        unsafe { app.setApplicationIconImage(Some(&icon)) };
    }
    let delegate = Delegate::new(mtm);
    if let Some(p) = std::env::args_os().nth(1) {
        *delegate.ivars().pending_open.borrow_mut() = Some(PathBuf::from(p));
    }
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    app.run();
    let _ = NSControlStateValueOff;
}
