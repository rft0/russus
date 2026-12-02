//! Windows front end: plain Win32 controls, laid out like Rufus.

#![allow(clippy::upper_case_acronyms)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use super::{text, Controller, Finished, Form, APP_NAME, SCHEMES};

mod theme;
use theme::Kind;

type HWND = *mut c_void;
type HANDLE = *mut c_void;
type WPARAM = usize;
type LPARAM = isize;
type LRESULT = isize;
type WNDPROC = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

#[repr(C)]
struct WNDCLASSEXW {
    cb_size: u32,
    style: u32,
    wnd_proc: WNDPROC,
    cls_extra: i32,
    wnd_extra: i32,
    instance: HANDLE,
    icon: HANDLE,
    cursor: HANDLE,
    background: HANDLE,
    menu_name: *const u16,
    class_name: *const u16,
    icon_sm: HANDLE,
}

#[repr(C)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
struct MSG {
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    time: u32,
    pt: POINT,
    private: u32,
}

#[repr(C)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LOGFONTW {
    height: i32,
    width: i32,
    escapement: i32,
    orientation: i32,
    weight: i32,
    italic: u8,
    underline: u8,
    strike_out: u8,
    char_set: u8,
    out_precision: u8,
    clip_precision: u8,
    quality: u8,
    pitch_and_family: u8,
    face_name: [u16; 32],
}

#[repr(C)]
struct NONCLIENTMETRICSW {
    cb_size: u32,
    border_width: i32,
    scroll_width: i32,
    scroll_height: i32,
    caption_width: i32,
    caption_height: i32,
    caption_font: LOGFONTW,
    sm_caption_width: i32,
    sm_caption_height: i32,
    sm_caption_font: LOGFONTW,
    menu_width: i32,
    menu_height: i32,
    menu_font: LOGFONTW,
    status_font: LOGFONTW,
    message_font: LOGFONTW,
    padded_border_width: i32,
}

#[repr(C)]
struct OPENFILENAMEW {
    struct_size: u32,
    owner: HWND,
    instance: HANDLE,
    filter: *const u16,
    custom_filter: *mut u16,
    max_cust_filter: u32,
    filter_index: u32,
    file: *mut u16,
    max_file: u32,
    file_title: *mut u16,
    max_file_title: u32,
    initial_dir: *const u16,
    title: *const u16,
    flags: u32,
    file_offset: u16,
    file_extension: u16,
    def_ext: *const u16,
    cust_data: LPARAM,
    hook: *const c_void,
    template_name: *const u16,
    reserved_ptr: *mut c_void,
    reserved: u32,
    flags_ex: u32,
}

#[repr(C)]
struct INITCOMMONCONTROLSEX {
    size: u32,
    icc: u32,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(c: *const WNDCLASSEXW) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: HWND,
        menu: HANDLE,
        inst: HANDLE,
        param: *mut c_void,
    ) -> HWND;
    fn DefWindowProcW(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT;
    fn GetMessageW(m: *mut MSG, h: HWND, min: u32, max: u32) -> i32;
    fn TranslateMessage(m: *const MSG) -> i32;
    fn DispatchMessageW(m: *const MSG) -> LRESULT;
    fn IsDialogMessageW(h: HWND, m: *mut MSG) -> i32;
    fn PostQuitMessage(code: i32);
    fn SendMessageW(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT;
    fn SetWindowTextW(h: HWND, s: *const u16) -> i32;
    fn GetWindowTextW(h: HWND, s: *mut u16, n: i32) -> i32;
    fn GetWindowTextLengthW(h: HWND) -> i32;
    fn EnableWindow(h: HWND, enable: i32) -> i32;
    fn SetTimer(h: HWND, id: usize, ms: u32, f: *const c_void) -> usize;
    fn KillTimer(h: HWND, id: usize) -> i32;
    fn MessageBoxW(h: HWND, text: *const u16, caption: *const u16, kind: u32) -> i32;
    fn LoadCursorW(inst: HANDLE, name: *const u16) -> HANDLE;
    fn LoadIconW(inst: HANDLE, name: *const u16) -> HANDLE;
    fn LoadImageW(inst: HANDLE, name: *const u16, kind: u32, cx: i32, cy: i32, flags: u32) -> HANDLE;
    fn GetSysColorBrush(index: i32) -> HANDLE;
    fn ShowWindow(h: HWND, cmd: i32) -> i32;
    fn DestroyWindow(h: HWND) -> i32;
    fn IsWindowEnabled(h: HWND) -> i32;
    fn AdjustWindowRectEx(r: *mut RECT, style: u32, menu: i32, ex: u32) -> i32;
    fn GetSystemMetrics(i: i32) -> i32;
    fn SystemParametersInfoW(action: u32, param: u32, pv: *mut c_void, win_ini: u32) -> i32;
    fn GetDpiForSystem() -> u32;
}
#[link(name = "gdi32")]
extern "system" {
    fn CreateFontIndirectW(lf: *const LOGFONTW) -> HANDLE;
}
#[link(name = "comdlg32")]
extern "system" {
    fn GetOpenFileNameW(ofn: *mut OPENFILENAMEW) -> i32;
}
#[link(name = "comctl32")]
extern "system" {
    fn InitCommonControlsEx(i: *const INITCOMMONCONTROLSEX) -> i32;
}
#[link(name = "shell32")]
extern "system" {
    fn DragAcceptFiles(h: HWND, accept: i32);
    fn DragQueryFileW(drop: HANDLE, i: u32, file: *mut u16, n: u32) -> u32;
    fn DragFinish(drop: HANDLE);
}
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> HANDLE;
}

// Messages and styles
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_PAINT: u32 = 0x000F;
const WM_SETFONT: u32 = 0x0030;
const WM_COMMAND: u32 = 0x0111;
const WM_TIMER: u32 = 0x0113;
const WM_DROPFILES: u32 = 0x0233;
const WM_DEVICECHANGE: u32 = 0x0219;

const WS_OVERLAPPED: u32 = 0x0000_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_VSCROLL: u32 = 0x0020_0000;
const WS_EX_CLIENTEDGE: u32 = 0x0000_0200;
const WS_EX_CONTROLPARENT: u32 = 0x0001_0000;

const BS_PUSHBUTTON: u32 = 0x0;
const BS_DEFPUSHBUTTON: u32 = 0x1;
const BS_AUTOCHECKBOX: u32 = 0x3;
const BS_GROUPBOX: u32 = 0x7;
const CBS_DROPDOWNLIST: u32 = 0x3;
const ES_AUTOHSCROLL: u32 = 0x80;
const ES_READONLY: u32 = 0x800;
const SS_LEFT: u32 = 0x0;
const SS_ENDELLIPSIS: u32 = 0x4000;
const SS_CENTERIMAGE: u32 = 0x200;
const SS_NOTIFY: u32 = 0x100;
const PBS_SMOOTH: u32 = 0x01;
const BM_CLICK: u32 = 0x00F5;

const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BN_CLICKED: u16 = 0;
const CB_ADDSTRING: u32 = 0x0143;
const CB_GETCURSEL: u32 = 0x0147;
const CB_RESETCONTENT: u32 = 0x014B;
const CB_SETCURSEL: u32 = 0x014E;
const CBN_SELCHANGE: u16 = 1;
const PBM_SETPOS: u32 = 0x0402;
const PBM_SETRANGE32: u32 = 0x0406;
const PBM_SETMARQUEE: u32 = 0x040A;
const PBS_MARQUEE: u32 = 0x08;
const GWL_STYLE: i32 = -16;

const MB_OK: u32 = 0x0;
const MB_OKCANCEL: u32 = 0x1;
const MB_YESNO: u32 = 0x4;
const MB_ICONERROR: u32 = 0x10;
const MB_ICONWARNING: u32 = 0x30;
const MB_ICONINFORMATION: u32 = 0x40;
const IDOK: i32 = 1;
const IDYES: i32 = 6;

const SW_SHOW: i32 = 5;
const COLOR_BTNFACE: i32 = 15;
const IDC_ARROW: usize = 32512;
const IDI_APPLICATION: usize = 32512;
const SPI_GETNONCLIENTMETRICS: u32 = 0x29;
const SM_CXSCREEN: i32 = 0;
const SM_CYSCREEN: i32 = 1;
const SM_CXICON: i32 = 11;
const SM_CYICON: i32 = 12;
const SM_CXSMICON: i32 = 49;
const SM_CYSMICON: i32 = 50;
const IMAGE_ICON: u32 = 1;
const CW_USEDEFAULT: i32 = i32::MIN;
const OFN_FILEMUSTEXIST: u32 = 0x1000;
const OFN_PATHMUSTEXIST: u32 = 0x800;
const OFN_EXPLORER: u32 = 0x80000;
const ICC_PROGRESS_CLASS: u32 = 0x20;
const ICC_STANDARD_CLASSES: u32 = 0x4000;

const DBT_DEVICEARRIVAL: usize = 0x8000;
const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;

// Control ids
const ID_DEVICE: u16 = 100;
const ID_REFRESH: u16 = 101;
const ID_IMAGE: u16 = 102;
const ID_SELECT: u16 = 103;
const ID_SCHEME: u16 = 104;
const ID_LABEL: u16 = 105;
const ID_VERIFY: u16 = 106;
const ID_SHOW_ALL: u16 = 107;
const ID_BYPASS_REQ: u16 = 110;
const ID_BYPASS_ONLINE: u16 = 111;
const ID_LOCAL_USER: u16 = 112;
const ID_LOCAL_USER_NAME: u16 = 113;
const ID_SKIP_PRIVACY: u16 = 114;
const ID_START: u16 = 120;
const ID_CLOSE: u16 = 121;

const TIMER_POLL: usize = 1;
const TIMER_REFRESH: usize = 2;

/// In dark mode, checkbox labels get the checkbox id plus this.
const LABEL_ID_OFFSET: u16 = 50;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn set_text(h: HWND, s: &str) {
    let w = wide(s);
    unsafe { SetWindowTextW(h, w.as_ptr()) };
}

fn get_text(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..got.max(0) as usize])
    }
}

fn checked(h: HWND) -> bool {
    unsafe { SendMessageW(h, BM_GETCHECK, 0, 0) == 1 }
}

fn set_checked(h: HWND, on: bool) {
    unsafe { SendMessageW(h, BM_SETCHECK, on as usize, 0) };
}

fn enable(h: HWND, on: bool) {
    unsafe { EnableWindow(h, on as i32) };
}

fn message(owner: HWND, body: &str, kind: u32) -> i32 {
    let b = wide(body);
    let t = wide(APP_NAME);
    unsafe { MessageBoxW(owner, b.as_ptr(), t.as_ptr(), kind) }
}

struct Ui {
    main: HWND,
    device: HWND,
    refresh: HWND,
    image: HWND,
    select: HWND,
    summary: HWND,
    scheme: HWND,
    target: HWND,
    label: HWND,
    verify: HWND,
    show_all: HWND,
    bypass_req: HWND,
    bypass_online: HWND,
    local_user: HWND,
    local_user_name: HWND,
    skip_privacy: HWND,
    progress: HWND,
    status: HWND,
    start: HWND,
    close: HWND,
    marquee: bool,
}

struct App {
    ui: Ui,
    ctl: Controller,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` with the app state. Never call a modal dialog inside `f`:
/// dialogs pump messages, which would re-enter the window procedure.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

impl App {
    fn form(&self) -> Form {
        let u = &self.ui;
        let sel = unsafe { SendMessageW(u.device, CB_GETCURSEL, 0, 0) };
        let scheme = unsafe { SendMessageW(u.scheme, CB_GETCURSEL, 0, 0) };
        Form {
            drive: (sel >= 0).then_some(sel as usize),
            scheme: scheme.max(0) as usize,
            label: get_text(u.label),
            verify: checked(u.verify),
            show_all: checked(u.show_all),
            bypass_requirements: checked(u.bypass_req),
            bypass_online_account: checked(u.bypass_online),
            local_user_enabled: checked(u.local_user),
            local_user: get_text(u.local_user_name),
            skip_privacy: checked(u.skip_privacy),
        }
    }

    /// "Target system" follows the partition scheme.
    fn update_target(&mut self) {
        let scheme = unsafe { SendMessageW(self.ui.scheme, CB_GETCURSEL, 0, 0) };
        set_text(self.ui.target, self.ctl.target_system(scheme.max(0) as usize));
    }

    fn refresh_drives(&mut self) {
        let f = self.form();
        let sel = self.ctl.refresh_drives(f.show_all, f.drive);
        unsafe { SendMessageW(self.ui.device, CB_RESETCONTENT, 0, 0) };
        let names = self.ctl.drive_names();
        if names.is_empty() {
            let w = wide(text::NO_DRIVES);
            unsafe { SendMessageW(self.ui.device, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
        }
        for n in names {
            let w = wide(&n);
            unsafe { SendMessageW(self.ui.device, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
        }
        unsafe { SendMessageW(self.ui.device, CB_SETCURSEL, sel.map(|s| s as usize).unwrap_or(0), 0) };
        self.update_enabled();
    }

    fn image_loaded(&mut self) {
        set_text(self.ui.image, &self.ctl.image_path().map(|p| p.display().to_string()).unwrap_or_default());
        set_text(self.ui.summary, &self.ctl.image_summary());
        set_text(self.ui.label, &self.ctl.default_label());
        self.update_target();
        self.update_enabled();
    }

    /// Greys out what doesn't apply right now.
    fn update_enabled(&mut self) {
        let u = &self.ui;
        let idle = !self.ctl.is_running();
        let win = self.ctl.is_windows_image();
        for h in [u.device, u.refresh, u.select, u.verify, u.show_all] {
            enable(h, idle);
        }
        for h in [u.scheme, u.label, u.bypass_req, u.bypass_online, u.local_user, u.skip_privacy] {
            enable(h, idle && win);
        }
        enable(u.local_user_name, idle && win && checked(u.local_user));
        enable(u.start, idle && self.ctl.image.is_some() && !self.ctl.drives.is_empty());
        set_text(u.close, if idle { text::CLOSE } else { text::CANCEL });
        theme::refresh_labels();
    }

    fn set_progress(&mut self, fraction: Option<f64>) {
        let p = self.ui.progress;
        match fraction {
            Some(f) => {
                if self.ui.marquee {
                    set_marquee(p, false);
                    self.ui.marquee = false;
                }
                unsafe { SendMessageW(p, PBM_SETPOS, (f.clamp(0.0, 1.0) * 1000.0) as usize, 0) };
            }
            None => {
                if !self.ui.marquee {
                    set_marquee(p, true);
                    self.ui.marquee = true;
                }
            }
        }
    }
}

#[link(name = "user32")]
extern "system" {
    fn GetWindowLongPtrW(h: HWND, i: i32) -> isize;
    fn SetWindowLongPtrW(h: HWND, i: i32, v: isize) -> isize;
}

fn set_marquee(p: HWND, on: bool) {
    unsafe {
        let style = GetWindowLongPtrW(p, GWL_STYLE) as u32;
        let style = if on { style | PBS_MARQUEE } else { style & !PBS_MARQUEE };
        SetWindowLongPtrW(p, GWL_STYLE, style as isize);
        SendMessageW(p, PBM_SETMARQUEE, on as usize, 30);
        if !on {
            SendMessageW(p, PBM_SETRANGE32, 0, 1000);
        }
    }
}

fn open_file_dialog(owner: HWND) -> Option<PathBuf> {
    let mut file = vec![0u16; 32768];
    let filter: Vec<u16> = format!("{}\0*.iso;*.img\0All files\0*.*\0\0", text::FILE_FILTER_NAME).encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.struct_size = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.owner = owner;
    ofn.filter = filter.as_ptr();
    ofn.filter_index = 1;
    ofn.file = file.as_mut_ptr();
    ofn.max_file = file.len() as u32;
    ofn.flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER;
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return None;
    }
    let end = file.iter().position(|&c| c == 0).unwrap_or(0);
    Some(PathBuf::from(String::from_utf16_lossy(&file[..end])))
}

fn load_image(path: PathBuf) {
    let main = with_app(|a| a.ui.main).unwrap_or(null_mut());
    let err = with_app(|a| match a.ctl.load_image(&path) {
        Ok(()) => {
            a.image_loaded();
            None
        }
        Err(e) => {
            a.image_loaded();
            Some(e)
        }
    })
    .flatten();
    if let Some(e) = err {
        message(main, &e, MB_OK | MB_ICONERROR);
    }
}

fn on_start() {
    let Some((main, prepared)) = with_app(|a| (a.ui.main, a.ctl.prepare(&a.form()))) else { return };
    let (job, question) = match prepared {
        Ok(p) => p,
        Err(e) => {
            message(main, &e, MB_OK | MB_ICONWARNING);
            return;
        }
    };
    if message(main, &question, MB_OKCANCEL | MB_ICONWARNING) != IDOK {
        return;
    }
    let err = with_app(|a| {
        let r = a.ctl.start(job);
        if r.is_ok() {
            a.set_progress(None);
            set_text(a.ui.status, "Starting…");
            unsafe { SetTimer(a.ui.main, TIMER_POLL, 100, null()) };
        }
        a.update_enabled();
        r.err()
    })
    .flatten();
    if let Some(e) = err {
        message(main, &e, MB_OK | MB_ICONERROR);
    }
}

/// CLOSE when idle, CANCEL while writing. Returns true if the window may close.
fn on_close() -> bool {
    let Some((main, running)) = with_app(|a| (a.ui.main, a.ctl.is_running())) else { return true };
    if !running {
        return true;
    }
    if message(main, text::CANCEL_QUESTION, MB_YESNO | MB_ICONWARNING) == IDYES {
        with_app(|a| a.ctl.cancel());
    }
    false
}

fn on_poll() {
    let Some((main, finished)) = with_app(|a| {
        let (status, finished) = a.ctl.poll();
        set_text(a.ui.status, &status.text);
        a.set_progress(status.fraction);
        if finished.is_some() {
            unsafe { KillTimer(a.ui.main, TIMER_POLL) };
            a.set_progress(Some(if matches!(finished, Some(Finished::Success(_))) { 1.0 } else { 0.0 }));
            set_text(a.ui.status, match &finished {
                Some(Finished::Success(_)) => "Done",
                Some(Finished::Cancelled) => "Cancelled",
                _ => "Failed",
            });
            a.update_enabled();
        }
        (a.ui.main, finished)
    }) else {
        return;
    };
    let was_finished = finished.is_some();
    match finished {
        Some(Finished::Success(m)) => {
            message(main, &m, MB_OK | MB_ICONINFORMATION);
        }
        Some(Finished::Failed(e)) => {
            message(main, &format!("The operation failed:\n\n{e}"), MB_OK | MB_ICONERROR);
        }
        Some(Finished::Cancelled) | None => {}
    }
    if was_finished {
        with_app(|a| a.refresh_drives());
    }
}

unsafe extern "system" fn wnd_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT if theme::paint(h) => 0,
        theme::WM_CTLCOLORSTATIC | theme::WM_CTLCOLOREDIT | theme::WM_CTLCOLORBTN | theme::WM_CTLCOLORLISTBOX => {
            match theme::ctl_color(msg, wp as HANDLE, lp as HWND) {
                Some(brush) => brush,
                None => DefWindowProcW(h, msg, wp, lp),
            }
        }
        WM_COMMAND => {
            let id = (wp & 0xFFFF) as u16;
            let code = ((wp >> 16) & 0xFFFF) as u16;
            // Dark mode: clicking a checkbox's label toggles the checkbox.
            if let Some(check) = theme::checkbox_for_label(lp as HWND) {
                if IsWindowEnabled(check) != 0 {
                    SendMessageW(check, BM_CLICK, 0, 0);
                }
                return 0;
            }
            match (id, code) {
                (ID_REFRESH, BN_CLICKED) | (ID_SHOW_ALL, BN_CLICKED) => {
                    with_app(|a| a.refresh_drives());
                }
                (ID_SELECT, BN_CLICKED) => {
                    if let Some(p) = open_file_dialog(h) {
                        load_image(p);
                    }
                }
                (ID_SCHEME, CBN_SELCHANGE) => {
                    with_app(|a| a.update_target());
                }
                (ID_LOCAL_USER, BN_CLICKED) | (ID_DEVICE, CBN_SELCHANGE) => {
                    with_app(|a| a.update_enabled());
                }
                (ID_START, BN_CLICKED) => on_start(),
                (ID_CLOSE, BN_CLICKED) => {
                    if on_close() {
                        DestroyWindow(h);
                    }
                }
                _ => {}
            }
            0
        }
        WM_TIMER => {
            match wp {
                TIMER_POLL => on_poll(),
                TIMER_REFRESH => {
                    KillTimer(h, TIMER_REFRESH);
                    with_app(|a| {
                        if !a.ctl.is_running() {
                            a.refresh_drives();
                        }
                    });
                }
                _ => {}
            }
            0
        }
        WM_DEVICECHANGE => {
            if wp == DBT_DEVICEARRIVAL || wp == DBT_DEVICEREMOVECOMPLETE {
                // Let the OS finish mounting before we look.
                SetTimer(h, TIMER_REFRESH, 1000, null());
            }
            1
        }
        WM_DROPFILES => {
            let drop = wp as HANDLE;
            let mut buf = vec![0u16; 32768];
            let n = DragQueryFileW(drop, 0, buf.as_mut_ptr(), buf.len() as u32);
            DragFinish(drop);
            let running = with_app(|a| a.ctl.is_running()).unwrap_or(true);
            if n > 0 && !running {
                load_image(PathBuf::from(String::from_utf16_lossy(&buf[..n as usize])));
            }
            0
        }
        WM_CLOSE => {
            if on_close() {
                DestroyWindow(h);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// Creates child controls at 96-DPI coordinates scaled to the system DPI.
struct Builder {
    parent: HWND,
    inst: HANDLE,
    font: HANDLE,
    scale: f64,
}

impl Builder {
    fn s(&self, v: i32) -> i32 {
        (v as f64 * self.scale).round() as i32
    }

    #[allow(clippy::too_many_arguments)]
    fn make(&self, class: &str, title: &str, style: u32, ex: u32, x: i32, y: i32, w: i32, h: i32, id: u16) -> HWND {
        self.make_kind(class, title, style, ex, x, y, w, h, id, Kind::Static)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_kind(&self, class: &str, title: &str, style: u32, ex: u32, x: i32, y: i32, w: i32, h: i32, id: u16, kind: Kind) -> HWND {
        let c = wide(class);
        let t = wide(title);
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                c.as_ptr(),
                t.as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                self.s(x),
                self.s(y),
                self.s(w),
                self.s(h),
                self.parent,
                id as usize as HANDLE,
                self.inst,
                null_mut(),
            )
        };
        unsafe { SendMessageW(hwnd, WM_SETFONT, self.font as usize, 1) };
        theme::control(hwnd, kind);
        hwnd
    }

    fn label(&self, t: &str, x: i32, y: i32, w: i32) -> HWND {
        self.make("STATIC", t, SS_LEFT | SS_CENTERIMAGE, 0, x, y, w, 20, 0)
    }
    fn group(&self, t: &str, x: i32, y: i32, w: i32, h: i32) {
        if theme::is_dark() {
            // Windows has no dark group box; it's painted in WM_PAINT instead.
            theme::add_group(self.s(x), self.s(y), self.s(w), self.s(h), t, self.font);
        } else {
            self.make_kind("BUTTON", t, BS_GROUPBOX, 0, x, y, w, h, 0, Kind::Group);
        }
    }
    fn check(&self, t: &str, x: i32, y: i32, w: i32, id: u16) -> HWND {
        if !theme::is_dark() {
            return self.make_kind("BUTTON", t, BS_AUTOCHECKBOX | WS_TABSTOP, 0, x, y, w, 20, id, Kind::CheckBox);
        }
        // Dark mode: glyph-sized checkbox (keeps its text for screen readers)
        // plus a label we can colour; see theme.rs.
        let c = self.make_kind("BUTTON", t, BS_AUTOCHECKBOX | WS_TABSTOP, 0, x, y, 16, 20, id, Kind::CheckBox);
        let l = self.make("STATIC", t, SS_LEFT | SS_CENTERIMAGE | SS_NOTIFY, 0, x + 19, y, w - 19, 20, id + LABEL_ID_OFFSET);
        theme::checkbox_label(l, c);
        c
    }
    #[allow(clippy::too_many_arguments)]
    fn button(&self, t: &str, x: i32, y: i32, w: i32, h: i32, id: u16, default: bool) -> HWND {
        let style = if default { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
        self.make_kind("BUTTON", t, style | WS_TABSTOP, 0, x, y, w, h, id, Kind::Button)
    }
    fn combo(&self, x: i32, y: i32, w: i32, id: u16) -> HWND {
        self.make_kind("COMBOBOX", "", CBS_DROPDOWNLIST | WS_TABSTOP | WS_VSCROLL, 0, x, y, w, 300, id, Kind::Combo)
    }
    fn edit(&self, t: &str, x: i32, y: i32, w: i32, id: u16, readonly: bool) -> HWND {
        let style = ES_AUTOHSCROLL | WS_TABSTOP | if readonly { ES_READONLY } else { 0 };
        let kind = if readonly { Kind::ReadOnlyEdit } else { Kind::Edit };
        self.make_kind("EDIT", t, style, WS_EX_CLIENTEDGE, x, y, w, 23, id, kind)
    }
}

pub fn run() {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            size: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            icc: ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&icc);

        // Follow the Windows light/dark app setting at startup
        // (RUSSUS_THEME=dark|light overrides it, handy for testing).
        let dark = match std::env::var("RUSSUS_THEME").as_deref() {
            Ok("dark") => true,
            Ok("light") => false,
            _ => theme::system_prefers_dark(),
        };
        theme::init(dark);

        let inst = GetModuleHandleW(null());
        let class = wide("RussusMainWindow");
        let wc = WNDCLASSEXW {
            cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            wnd_proc,
            cls_extra: 0,
            wnd_extra: 0,
            instance: inst,
            // Resource 1 = assets/icon.txt, built into russus.ico by build.rs.
            icon: LoadImageW(inst, 1 as *const u16, IMAGE_ICON, GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON), 0)
                .or_else_null(|| LoadIconW(null_mut(), IDI_APPLICATION as *const u16)),
            cursor: LoadCursorW(null_mut(), IDC_ARROW as *const u16),
            background: if dark { theme::background_brush() } else { GetSysColorBrush(COLOR_BTNFACE) },
            menu_name: null(),
            class_name: class.as_ptr(),
            icon_sm: LoadImageW(inst, 1 as *const u16, IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), 0),
        };
        RegisterClassExW(&wc);

        let scale = GetDpiForSystem().max(96) as f64 / 96.0;
        // Client area in 96-DPI units.
        let (cw, ch) = (440, 508);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut r = RECT { left: 0, top: 0, right: (cw as f64 * scale) as i32, bottom: (ch as f64 * scale) as i32 };
        AdjustWindowRectEx(&mut r, style, 0, WS_EX_CONTROLPARENT);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let x = (GetSystemMetrics(SM_CXSCREEN) - w) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - h) / 2;
        let title = wide(APP_NAME);
        let main = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class.as_ptr(),
            title.as_ptr(),
            style,
            if x > 0 { x } else { CW_USEDEFAULT },
            if y > 0 { y } else { CW_USEDEFAULT },
            w,
            h,
            null_mut(),
            null_mut(),
            inst,
            null_mut(),
        );
        if main.is_null() {
            return;
        }
        theme::window(main);

        // The standard UI font (Segoe UI 9pt on modern Windows).
        let mut ncm: NONCLIENTMETRICSW = std::mem::zeroed();
        ncm.cb_size = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, ncm.cb_size, &mut ncm as *mut _ as *mut c_void, 0);
        let font = CreateFontIndirectW(&ncm.message_font);

        let b = Builder { parent: main, inst, font, scale };
        let (m, gw) = (10, cw - 20); // margin, group width
        let (ix, iw) = (m + 12, gw - 24); // inner x, inner width

        // --- Drive Properties
        b.group(text::DRIVE_PROPERTIES, m, 6, gw, 236);
        b.label(text::DEVICE, ix, 24, iw);
        let device = b.combo(ix, 44, iw - 34, ID_DEVICE);
        let refresh = b.button("↻", ix + iw - 28, 43, 28, 25, ID_REFRESH, false);
        b.label(text::BOOT_SELECTION, ix, 72, iw);
        let image = b.edit("", ix, 92, iw - 92, ID_IMAGE, true);
        let select = b.button(text::SELECT, ix + iw - 86, 91, 86, 25, ID_SELECT, false);
        let summary = b.make("STATIC", text::NO_IMAGE, SS_LEFT | SS_ENDELLIPSIS, 0, ix, 119, iw, 18, 0);
        let half = (iw - 16) / 2;
        b.label(text::PARTITION_SCHEME, ix, 140, half);
        b.label(text::TARGET_SYSTEM, ix + half + 16, 140, half);
        let scheme = b.combo(ix, 160, half, ID_SCHEME);
        let target = b.edit(text::TARGET_BIOS_UEFI, ix + half + 16, 160, half, 0, true);
        b.label(text::VOLUME_LABEL, ix, 186, half);
        let label = b.edit("", ix, 206, half, ID_LABEL, false);
        let verify = b.check(text::VERIFY, ix + half + 16, 196, half, ID_VERIFY);
        let show_all = b.check(text::SHOW_ALL, ix + half + 16, 216, half, ID_SHOW_ALL);

        // --- Windows Setup Options
        b.group(text::WINDOWS_OPTIONS, m, 248, gw, 122);
        let bypass_req = b.check(text::BYPASS_REQ, ix, 268, iw, ID_BYPASS_REQ);
        let bypass_online = b.check(text::BYPASS_ONLINE, ix, 290, iw, ID_BYPASS_ONLINE);
        let local_user = b.check(text::LOCAL_USER, ix, 314, 230, ID_LOCAL_USER);
        let local_user_name = b.edit("", ix + 234, 312, iw - 234, ID_LOCAL_USER_NAME, false);
        let skip_privacy = b.check(text::SKIP_PRIVACY, ix, 338, iw, ID_SKIP_PRIVACY);

        // --- Status
        b.group(text::STATUS, m, 376, gw, 82);
        let pb_style = if theme::is_dark() { PBS_SMOOTH } else { 0 };
        let progress = b.make_kind("msctls_progress32", "", pb_style, 0, ix, 398, iw, 20, 0, Kind::Progress);
        let status = b.make("STATIC", text::READY, SS_LEFT | SS_ENDELLIPSIS, 0, ix, 426, iw, 20, 0);

        // --- Buttons
        let start = b.button(text::START, cw - m - 196, 470, 94, 28, ID_START, true);
        let close = b.button(text::CLOSE, cw - m - 94, 470, 94, 28, ID_CLOSE, false);

        SendMessageW(progress, PBM_SETRANGE32, 0, 1000);
        for (name, _) in SCHEMES {
            let w = wide(name);
            SendMessageW(scheme, CB_ADDSTRING, 0, w.as_ptr() as LPARAM);
        }
        SendMessageW(scheme, CB_SETCURSEL, 0, 0);
        set_checked(bypass_req, true);
        set_checked(bypass_online, true);
        DragAcceptFiles(main, 1);

        let ui = Ui {
            main,
            device,
            refresh,
            image,
            select,
            summary,
            scheme,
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
            target,
            marquee: false,
        };
        APP.with(|a| *a.borrow_mut() = Some(App { ui, ctl: Controller::new() }));
        with_app(|a| a.refresh_drives());

        // An image passed on the command line (e.g. "Open with") is loaded right away.
        if let Some(p) = std::env::args_os().nth(1) {
            load_image(PathBuf::from(p));
        }

        ShowWindow(main, SW_SHOW);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(main, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

trait OrElseNull {
    fn or_else_null(self, f: impl FnOnce() -> Self) -> Self;
}
impl OrElseNull for HANDLE {
    fn or_else_null(self, f: impl FnOnce() -> Self) -> Self {
        if self.is_null() {
            f()
        } else {
            self
        }
    }
}
