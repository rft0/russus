//! Light/dark colours for the Win32 front end.
//!
//! Classic Win32 controls have no official dark mode. We use what Explorer and
//! Notepad++ use: the undocumented `uxtheme` "preferred app mode" (ordinal 135),
//! the `DarkMode_Explorer` / `DarkMode_CFD` control themes, a dark title bar
//! via DWM, and our own colours through `WM_CTLCOLOR*`. On Windows versions
//! without these, everything quietly stays light.
//!
//! In dark mode only: themed checkboxes always draw their text black, so each
//! checkbox is created glyph-sized and paired with a separate label whose
//! colour we control; group boxes have no dark rendering at all, so their
//! frame and title are painted by us in `WM_PAINT` at the same position.
//! Light mode uses the stock controls untouched.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

use super::{wide, HANDLE, HWND, LRESULT};

type COLORREF = u32;

#[link(name = "uxtheme")]
extern "system" {
    fn SetWindowTheme(h: HWND, app: *const u16, idlist: *const u16) -> i32;
}
#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(h: HWND, attr: u32, value: *const c_void, size: u32) -> i32;
}
#[link(name = "gdi32")]
extern "system" {
    fn CreateSolidBrush(c: COLORREF) -> HANDLE;
    fn SetTextColor(hdc: HANDLE, c: COLORREF) -> COLORREF;
    fn SetBkColor(hdc: HANDLE, c: COLORREF) -> COLORREF;
    fn SetBkMode(hdc: HANDLE, mode: i32) -> i32;
    fn CreatePen(style: i32, width: i32, c: COLORREF) -> HANDLE;
    fn SelectObject(hdc: HANDLE, obj: HANDLE) -> HANDLE;
    fn GetStockObject(i: i32) -> HANDLE;
    fn RoundRect(hdc: HANDLE, l: i32, t: i32, r: i32, b: i32, w: i32, h: i32) -> i32;
    fn TextOutW(hdc: HANDLE, x: i32, y: i32, s: *const u16, n: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: HANDLE, s: *const u16, n: i32, size: *mut [i32; 2]) -> i32;
}
#[repr(C)]
struct PAINTSTRUCT {
    hdc: HANDLE,
    erase: i32,
    rc: [i32; 4],
    restore: i32,
    inc_update: i32,
    reserved: [u8; 32],
}
#[link(name = "user32")]
extern "system" {
    fn BeginPaint(h: HWND, ps: *mut PAINTSTRUCT) -> HANDLE;
    fn EndPaint(h: HWND, ps: *const PAINTSTRUCT) -> i32;
    fn FillRect(hdc: HANDLE, r: *const [i32; 4], brush: HANDLE) -> i32;
}

/// A group box we paint ourselves in dark mode (pixel coordinates).
struct Group {
    rect: [i32; 4],
    title: Vec<u16>,
    font: HANDLE,
}
#[link(name = "user32")]
extern "system" {
    fn GetSysColor(i: i32) -> u32;
    fn IsWindowEnabled(h: HWND) -> i32;
    fn InvalidateRect(h: HWND, r: *const c_void, erase: i32) -> i32;
    fn SendMessageW(h: HWND, m: u32, w: usize, l: isize) -> isize;
}
#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(key: isize, sub: *const u16, value: *const u16, flags: u32, ty: *mut u32, data: *mut c_void, size: *mut u32) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> HANDLE;
    fn GetProcAddress(m: HANDLE, name: *const i8) -> *const c_void;
}

pub const WM_CTLCOLOREDIT: u32 = 0x0133;
pub const WM_CTLCOLORLISTBOX: u32 = 0x0134;
pub const WM_CTLCOLORBTN: u32 = 0x0135;
pub const WM_CTLCOLORSTATIC: u32 = 0x0138;

const PBM_SETBARCOLOR: u32 = 0x0409;
const PBM_SETBKCOLOR: u32 = 0x2001;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

/// What a child control is, so it gets the right theme and colours.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Button,
    CheckBox,
    Combo,
    Edit,
    ReadOnlyEdit,
    Static,
    Group,
    Progress,
}

struct Style {
    dark: bool,
    fg: COLORREF,
    dim: COLORREF,
    bg: COLORREF,
    field_bg: COLORREF,
    bg_brush: HANDLE,
    field_brush: HANDLE,
    readonly: Vec<HWND>,
    /// (label, checkbox it belongs to)
    labels: Vec<(HWND, HWND)>,
    groups: Vec<Group>,
}

thread_local! {
    static STYLE: RefCell<Option<Style>> = const { RefCell::new(None) };
}

/// True when "Choose your app mode" is set to Dark in Windows settings.
pub fn system_prefers_dark() -> bool {
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    const RRF_RT_REG_DWORD: u32 = 0x10;
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut value = 1u32;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut value as *mut u32 as *mut c_void, &mut size)
    };
    r == 0 && value == 0
}

unsafe fn uxtheme_ordinal(n: usize) -> *const c_void {
    let lib = LoadLibraryW(wide("uxtheme.dll").as_ptr());
    if lib.is_null() {
        return null();
    }
    GetProcAddress(lib, n as *const i8)
}

/// Sets up colours. Call once, before creating any window.
pub fn init(dark: bool) {
    if dark {
        unsafe {
            // SetPreferredAppMode(ForceDark): dark scrollbars, menus, combo lists.
            let f = uxtheme_ordinal(135);
            if !f.is_null() {
                let set_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
                set_mode(2);
            }
            // RefreshImmersiveColorPolicyState
            let f = uxtheme_ordinal(104);
            if !f.is_null() {
                let refresh: extern "system" fn() = std::mem::transmute(f);
                refresh();
            }
        }
    }
    let (fg, dim, bg, field_bg) = if dark {
        (rgb(242, 242, 242), rgb(128, 128, 128), rgb(32, 32, 32), rgb(45, 45, 45))
    } else {
        // COLOR_WINDOWTEXT, COLOR_GRAYTEXT, COLOR_BTNFACE, COLOR_WINDOW
        unsafe { (GetSysColor(8), GetSysColor(17), GetSysColor(15), GetSysColor(5)) }
    };
    let s = unsafe {
        Style {
            dark,
            fg,
            dim,
            bg,
            field_bg,
            bg_brush: CreateSolidBrush(bg),
            field_brush: CreateSolidBrush(field_bg),
            readonly: Vec::new(),
            labels: Vec::new(),
            groups: Vec::new(),
        }
    };
    STYLE.with(|st| *st.borrow_mut() = Some(s));
}

fn with<R>(f: impl FnOnce(&mut Style) -> R) -> Option<R> {
    STYLE.with(|st| st.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

pub fn is_dark() -> bool {
    with(|s| s.dark).unwrap_or(false)
}

pub fn background_brush() -> HANDLE {
    with(|s| s.bg_brush).unwrap_or(null_mut())
}

/// Dark title bar for the main window.
pub fn window(h: HWND) {
    if !is_dark() {
        return;
    }
    let on: i32 = 1;
    unsafe {
        // DWMWA_USE_IMMERSIVE_DARK_MODE is 20 on Windows 10 20H1+ and 19 before.
        if DwmSetWindowAttribute(h, 20, &on as *const i32 as *const c_void, 4) != 0 {
            DwmSetWindowAttribute(h, 19, &on as *const i32 as *const c_void, 4);
        }
    }
}

/// Applies the theme to a freshly created control.
pub fn control(h: HWND, kind: Kind) {
    let dark = is_dark();
    if kind == Kind::ReadOnlyEdit {
        with(|s| s.readonly.push(h));
    }
    if !dark {
        return;
    }
    let theme = match kind {
        Kind::Button | Kind::CheckBox => Some("DarkMode_Explorer"),
        Kind::Combo | Kind::Edit | Kind::ReadOnlyEdit => Some("DarkMode_CFD"),
        Kind::Progress => Some(""),
        _ => None,
    };
    if let Some(t) = theme {
        let w = wide(t);
        unsafe { SetWindowTheme(h, w.as_ptr(), if t.is_empty() { w.as_ptr() } else { null() }) };
    }
    if kind == Kind::Progress {
        // Unthemed (classic) bar so we can colour it.
        unsafe {
            SendMessageW(h, PBM_SETBARCOLOR, 0, rgb(0, 120, 212) as isize);
            SendMessageW(h, PBM_SETBKCOLOR, 0, rgb(45, 45, 45) as isize);
        }
    }
}

/// Dark mode: remembers a group box to paint (pixel rect: left, top, width, height).
pub fn add_group(x: i32, y: i32, w: i32, h: i32, title: &str, font: HANDLE) {
    with(|s| s.groups.push(Group { rect: [x, y, x + w, y + h], title: title.encode_utf16().collect(), font }));
}

/// Paints the dark-mode group boxes. Returns false if there is nothing to paint.
pub fn paint(h: HWND) -> bool {
    with(|s| unsafe {
        if s.groups.is_empty() {
            return false;
        }
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(h, &mut ps);
        let pen = CreatePen(0, 1, rgb(80, 80, 80));
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(5)); // NULL_BRUSH
        SetBkMode(hdc, 1); // TRANSPARENT
        SetTextColor(hdc, s.fg);
        for g in &s.groups {
            let old_font = SelectObject(hdc, g.font);
            let mut size = [0i32; 2];
            GetTextExtentPoint32W(hdc, g.title.as_ptr(), g.title.len() as i32, &mut size);
            let [l, t, r, b] = g.rect;
            let line_y = t + size[1] / 2;
            RoundRect(hdc, l, line_y, r, b, 6, 6);
            // Gap in the top line behind the title, like a real group box.
            let pad = size[1] / 4;
            FillRect(hdc, &[l + 6, t, l + 6 + size[0] + 2 * pad, t + size[1]], s.bg_brush);
            TextOutW(hdc, l + 6 + pad, t, g.title.as_ptr(), g.title.len() as i32);
            SelectObject(hdc, old_font);
        }
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        windows_delete(pen);
        EndPaint(h, &ps);
        true
    })
    .unwrap_or(false)
}

fn windows_delete(obj: HANDLE) {
    #[link(name = "gdi32")]
    extern "system" {
        fn DeleteObject(o: HANDLE) -> i32;
    }
    unsafe { DeleteObject(obj) };
}

/// Registers the text label that belongs to a glyph-only checkbox.
pub fn checkbox_label(label: HWND, check: HWND) {
    with(|s| s.labels.push((label, check)));
}

/// The checkbox a label belongs to.
pub fn checkbox_for_label(label: HWND) -> Option<HWND> {
    with(|s| s.labels.iter().find(|(l, _)| *l == label).map(|(_, c)| *c)).flatten()
}

/// Repaints checkbox labels after their checkbox was enabled/disabled.
pub fn refresh_labels() {
    let labels: Vec<HWND> = with(|s| s.labels.iter().map(|(l, _)| *l).collect()).unwrap_or_default();
    for l in labels {
        unsafe { InvalidateRect(l, null(), 1) };
    }
}

/// Handles `WM_CTLCOLOR*`. Returns the brush to use, or `None` for the default.
pub fn ctl_color(msg: u32, hdc: HANDLE, ctl: HWND) -> Option<LRESULT> {
    with(|s| unsafe {
        if let Some((_, check)) = s.labels.iter().find(|(l, _)| *l == ctl) {
            let enabled = IsWindowEnabled(*check) != 0;
            SetTextColor(hdc, if enabled { s.fg } else { s.dim });
            SetBkColor(hdc, s.bg);
            return Some(s.bg_brush as LRESULT);
        }
        if !s.dark {
            return None;
        }
        let field = msg == WM_CTLCOLOREDIT || msg == WM_CTLCOLORLISTBOX || s.readonly.contains(&ctl);
        let (bg, brush) = if field { (s.field_bg, s.field_brush) } else { (s.bg, s.bg_brush) };
        SetTextColor(hdc, s.fg);
        SetBkColor(hdc, bg);
        Some(brush as LRESULT)
    })
    .flatten()
}
