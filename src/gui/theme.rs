//! Light and dark colours for the window, switched in one step.
//!
//! Windows 10 has no switch that turns a classic window dark, so each kind of
//! control is handled its own way:
//! * tab pages, labels, text boxes and lists: the page answers the controls'
//!   WM_CTLCOLOR* questions with the current colours;
//! * check boxes: drawn here, because themed check boxes ignore the text
//!   colour and Windows 10 has no dark check box; the light box comes from
//!   the Windows theme;
//! * buttons, combo boxes and scroll bars: Windows' own dark themes (the
//!   undocumented but widely used "DarkMode_Explorer" and "DarkMode_CFD" of
//!   Windows 10 1809 and later);
//! * hints and the progress bar: the classic look, which takes colours;
//! * the tab names, the line round text boxes and lists, and the space above
//!   and below labels and text boxes: drawn here;
//! * the title bar: DWM's dark mode attribute.
//!
//! While light none of this drawing happens, so the window looks exactly as it
//! always has, except for what both looks share: a drop-down's arrow turns
//! round to point up while its list is open, the list slides open, and a
//! button clicked with the mouse does not keep the edge of the focused button.

use std::cell::{Cell, RefCell};
use std::ptr;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use native_windows_gui as nwg;
use winapi::shared::minwindef::{BOOL, LPARAM, LRESULT, UINT, WPARAM};
use winapi::shared::windef::{COLORREF, HBRUSH, HDC, HGDIOBJ, HWND, POINT, RECT, SIZE};
use winapi::um::commctrl::DefSubclassProc;
use winapi::um::wingdi::{CreateSolidBrush, DeleteObject, SetBkColor, SetBkMode, SetTextColor, RGB, TRANSPARENT};
use winapi::um::winuser::{FillRect, FrameRect, GetClientRect, SendMessageW};

use crate::gui::logic::{Palette, Rgb, DARK, LIGHT};

/// Id of the hooks bound here (nwg keeps 0 to 0xFFFF; the pages use 0x1_0000 on).
const HOOK: usize = 0x2_0000;
/// Id of the hooks that centre text in one line text boxes.
const CENTRE: usize = 0x3_0000;
/// The check box part of the button theme and its first states (vssym32.h),
/// and the hot bit of BM_GETSTATE (winuser.h), which winapi lacks.
const BP_CHECKBOX: i32 = 3;
const CBS_UNCHECKEDNORMAL: i32 = 1;
const CBS_CHECKEDNORMAL: i32 = 5;
const BST_HOT: LRESULT = 0x200;
/// Title bar attributes: DWMWA_USE_IMMERSIVE_DARK_MODE, and its number
/// before Windows 10 20H1.
const DARK_TITLE: u32 = 20;
const DARK_TITLE_OLD: u32 = 19;
/// Id of the timers that move drop-down arrows and lists, and how often they
/// tick (Windows rounds it up to its own clock, about 16 ms).
const TIMER: usize = 0x6D73;
const FRAME_MS: u32 = 10;
/// How long an arrow takes to turn round, and a list to slide open.
const TURN_MS: f64 = 150.0;
const SLIDE_MS: f64 = 150.0;

fn colour(c: Rgb) -> COLORREF {
    RGB(c[0], c[1], c[2])
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn scaled(px: i32) -> i32 {
    (f64::from(px) * nwg::scale_factor()).round() as i32
}

/// Solid brushes in the colours of one palette.
#[derive(Clone, Copy)]
struct Brushes {
    window: HBRUSH,
    page: HBRUSH,
    field: HBRUSH,
    tab: HBRUSH,
    border: HBRUSH,
    frame: HBRUSH,
}

impl Brushes {
    fn new(p: &Palette) -> Brushes {
        let brush = |c: Rgb| unsafe { CreateSolidBrush(colour(c)) };
        Brushes {
            window: brush(p.window),
            page: brush(p.page),
            field: brush(p.field),
            tab: brush(p.tab),
            border: brush(p.border),
            frame: brush(p.frame),
        }
    }

    fn delete(&self) {
        for b in [self.window, self.page, self.field, self.tab, self.border, self.frame] {
            unsafe { DeleteObject(b as HGDIOBJ) };
        }
    }
}

/// The kinds of control that need something done in dark mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Button,
    CheckBox,
    /// A one line text box.
    Edit,
    /// A text box with scroll bars.
    Output,
    List,
    Combo,
    ListView,
    Progress,
    Label,
    Tabs,
    /// The list of a drop-down, a window of its own.
    DropList,
}

/// Something on its way over a short time: a drop-down's arrow turning (0
/// points down, 1 up) or its list sliding open (0 shut, 1 open).
#[derive(Clone, Copy)]
struct Motion {
    hwnd: HWND,
    start: Instant,
    from: f64,
    to: f64,
    ms: f64,
    /// Where a sliding list is, in screen pixels; empty until it shows.
    place: RECT,
}

impl Motion {
    fn new(hwnd: HWND, from: f64, to: f64, ms: f64) -> Motion {
        let place = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        Motion { hwnd, start: Instant::now(), from, to, ms, place }
    }

    /// The share of the time gone, 0 to 1.
    fn progress(&self, now: Instant) -> f64 {
        if self.ms <= 0.0 {
            return 1.0;
        }
        (now.saturating_duration_since(self.start).as_secs_f64() * 1000.0 / self.ms).clamp(0.0, 1.0)
    }

    /// Where it is now, starting and ending gently.
    fn at(&self, now: Instant) -> f64 {
        let t = self.progress(now);
        self.from + (self.to - self.from) * t * t * (3.0 - 2.0 * t)
    }

    fn done(&self, now: Instant) -> bool {
        self.progress(now) >= 1.0
    }
}

pub struct Theme {
    dark: Cell<bool>,
    colours: Cell<Palette>,
    brushes: Cell<Brushes>,
    window: Cell<HWND>,
    tooltip: Cell<HWND>,
    /// The hints' own space round their text.
    tip_margin: Cell<RECT>,
    controls: RefCell<Vec<(HWND, Kind)>>,
    /// Each list view's own background, text and text background colours.
    list_colours: RefCell<Vec<(HWND, [LRESULT; 3])>>,
    hooks: RefCell<Vec<nwg::RawEventHandler>>,
    /// Drop-down arrows turning round.
    turns: RefCell<Vec<Motion>>,
    /// Drop-down lists sliding open.
    slides: RefCell<Vec<Motion>>,
}

impl Default for Theme {
    fn default() -> Self {
        Theme::new(false)
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        self.brushes.get().delete();
    }
}

impl Theme {
    pub fn new(dark: bool) -> Theme {
        let colours = if dark { DARK } else { LIGHT };
        Theme {
            dark: Cell::new(dark),
            colours: Cell::new(colours),
            brushes: Cell::new(Brushes::new(&colours)),
            window: Cell::new(ptr::null_mut()),
            tooltip: Cell::new(ptr::null_mut()),
            tip_margin: Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }),
            controls: RefCell::new(Vec::new()),
            list_colours: RefCell::new(Vec::new()),
            hooks: RefCell::new(Vec::new()),
            turns: RefCell::new(Vec::new()),
            slides: RefCell::new(Vec::new()),
        }
    }

    /// Light: Windows draws everything as usual.
    fn light(&self) -> bool {
        !self.dark.get()
    }

    /// Paint tab page `page`, and the labels, check boxes, text boxes and
    /// lists on it, in the current colours. Pictures keep their own background.
    ///
    /// Those controls ask their parent for a brush with WM_CTLCOLOR* and fill
    /// their whole rectangle with it; unanswered they get the grey dialog
    /// colour. nwg's per-control `background_color` hooks are bound only once
    /// the control exists, and Windows may paint it grey before that, leaving
    /// a grey box (check boxes turned white only when ticking repainted them).
    /// A hook on the page, bound before any control is made, answers every time.
    pub fn hook_page(self: &Rc<Self>, page: &nwg::Tab, id: usize) -> Result<nwg::RawEventHandler, nwg::NwgError> {
        use winapi::um::winuser::{WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_ERASEBKGND};
        use winapi::um::winuser::{CBN_CLOSEUP, CBN_DROPDOWN, WM_COMMAND};

        let theme = self.clone();
        nwg::bind_raw_event_handler(&page.handle, id, move |hwnd, msg, w, l| {
            let (c, b, hdc) = (theme.colours.get(), theme.brushes.get(), w as HDC);
            match msg {
                WM_ERASEBKGND => unsafe {
                    let mut rect: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut rect);
                    FillRect(hdc, &rect, b.page);
                    Some(1)
                },
                WM_CTLCOLORSTATIC => unsafe {
                    let child = l as HWND;
                    if kind_of(child).is_none() && class_of(child) == "static" {
                        return None;
                    }
                    if theme.light() {
                        SetBkColor(hdc, colour(c.page));
                        return Some(b.page as LRESULT);
                    }
                    // Read-only text boxes look like the other boxes.
                    if class_of(child) == "edit" {
                        SetTextColor(hdc, colour(c.field_text));
                        SetBkColor(hdc, colour(c.field));
                        Some(b.field as LRESULT)
                    } else {
                        SetTextColor(hdc, colour(c.text));
                        SetBkColor(hdc, colour(c.page));
                        Some(b.page as LRESULT)
                    }
                },
                WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX if !theme.light() => unsafe {
                    SetTextColor(hdc, colour(c.field_text));
                    SetBkColor(hdc, colour(c.field));
                    Some(b.field as LRESULT)
                },
                // The corners round a button.
                WM_CTLCOLORBTN if !theme.light() => unsafe {
                    SetBkColor(hdc, colour(c.page));
                    Some(b.page as LRESULT)
                },
                // A drop-down opening or closing: its arrow turns, and its
                // list slides open.
                WM_COMMAND if matches!((w >> 16) as u16, CBN_DROPDOWN | CBN_CLOSEUP) && l != 0 => {
                    let open = (w >> 16) as u16 == CBN_DROPDOWN;
                    theme.turn_arrow(l as HWND, open);
                    theme.slide_list(l as HWND, open);
                    None
                }
                _ => None,
            }
        })
    }

    /// Take over the drawing that needs it on every control of `window`, and
    /// put on the starting colours. Call once the window is built, before it
    /// is shown.
    pub fn attach(self: &Rc<Self>, window: &nwg::Window, tooltip: &nwg::Tooltip) {
        use winapi::um::winuser::{EnumChildWindows, WM_ERASEBKGND};

        let Some(hwnd) = window.handle.hwnd() else { return };
        self.window.set(hwnd);
        self.tooltip.set(tooltip.handle.hwnd().unwrap_or(ptr::null_mut()));
        if let Some(tip) = tooltip.handle.hwnd() {
            use winapi::um::commctrl::TTM_GETMARGIN;
            let mut margin = self.tip_margin.get();
            unsafe { SendMessageW(tip, TTM_GETMARGIN, 0, &mut margin as *mut RECT as LPARAM) };
            self.tip_margin.set(margin);
        }
        let theme = self.clone();
        let hook = nwg::bind_raw_event_handler(&window.handle, HOOK, move |hwnd, msg, w, _l| match msg {
            WM_ERASEBKGND if !theme.light() => unsafe {
                let mut rect: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rect);
                FillRect(w as HDC, &rect, theme.brushes.get().window);
                Some(1)
            },
            _ => None,
        });
        self.hooks.borrow_mut().extend(hook);

        unsafe extern "system" fn collect(h: HWND, l: LPARAM) -> BOOL {
            (*(l as *mut Vec<HWND>)).push(h);
            1
        }
        let mut children: Vec<HWND> = Vec::new();
        unsafe { EnumChildWindows(hwnd, Some(collect), &mut children as *mut Vec<HWND> as LPARAM) };
        for child in children {
            let Some(kind) = kind_of(child) else { continue };
            self.controls.borrow_mut().push((child, kind));
            if kind == Kind::ListView {
                use winapi::um::commctrl::{LVM_GETBKCOLOR, LVM_GETTEXTBKCOLOR, LVM_GETTEXTCOLOR};
                let get = |m| unsafe { SendMessageW(child, m, 0, 0) };
                let own = [get(LVM_GETBKCOLOR), get(LVM_GETTEXTCOLOR), get(LVM_GETTEXTBKCOLOR)];
                self.list_colours.borrow_mut().push((child, own));
            }
            let theme = self.clone();
            let hook = nwg::bind_raw_event_handler(&nwg::ControlHandle::Hwnd(child), HOOK, move |h, msg, w, l| {
                theme.control_message(kind, h, msg, w, l)
            });
            self.hooks.borrow_mut().extend(hook);
            // A drop-down's list is a window of its own, outside the main one.
            if let Some(list) = (kind == Kind::Combo).then(|| list_of(child)).flatten() {
                let theme = self.clone();
                let hook = nwg::bind_raw_event_handler(&nwg::ControlHandle::Hwnd(list), HOOK, move |h, msg, w, l| {
                    theme.control_message(Kind::DropList, h, msg, w, l)
                });
                self.hooks.borrow_mut().extend(hook);
            }
        }
        self.switch_themes(self.dark.get());
        self.recolour();
        dark_title_bar(hwnd, self.dark.get());
    }

    /// Let go of every control. Call when the window closes.
    pub fn detach(&self) {
        for hook in self.hooks.borrow_mut().drain(..) {
            let _ = nwg::unbind_raw_event_handler(&hook);
        }
    }

    /// Switch to the dark (or light) colours at once: the same colours and
    /// control looks the window starts in, shown in one go.
    ///
    /// Controls repaint themselves as their looks change, and repainting the
    /// pages and their controls takes longer than the screen takes to
    /// refresh; the screen shows whatever is painted so far, the page already
    /// in the new colour round labels and boxes still in the old one. So
    /// nothing in the tabs, which hold every page, paints while the looks and
    /// colours change; then WS_EX_COMPOSITED paints the tabs and everything
    /// in them off screen and shows it at once. On the main window it makes
    /// no difference (the desktop composites top-level windows itself), so
    /// the tabs wear it, only for this one repaint.
    pub fn set_dark(&self, dark: bool) {
        use winapi::um::winuser::{DefWindowProcW, GetWindowLongW, SetWindowLongW, GWL_EXSTYLE, WM_SETREDRAW, WS_EX_COMPOSITED};

        if self.dark.get() == dark {
            return;
        }
        self.dark.set(dark);
        let tabs: Vec<HWND> = self.controls.borrow().iter().filter(|c| c.1 == Kind::Tabs).map(|c| c.0).collect();
        // The tab control answers WM_SETREDRAW itself, stopping only its own
        // drawing; Windows' default stops the pages and controls in it too.
        for &h in &tabs {
            unsafe { DefWindowProcW(h, WM_SETREDRAW, 0, 0) };
        }
        self.switch_themes(dark);
        self.recolour();
        for &h in &tabs {
            unsafe {
                DefWindowProcW(h, WM_SETREDRAW, 1, 0);
                let style = GetWindowLongW(h, GWL_EXSTYLE);
                SetWindowLongW(h, GWL_EXSTYLE, style | WS_EX_COMPOSITED as i32);
                redraw(h);
                SetWindowLongW(h, GWL_EXSTYLE, style);
            }
        }
        dark_title_bar(self.window.get(), dark);
        // The edge round the tabs, then everything once more the usual way,
        // in the same colours: text drawn off screen comes out a shade
        // different at its edges, and so the window ends exactly as it looks
        // when started in these colours.
        redraw(self.window.get());
    }

    /// Take the light or dark colours and hand them to the controls that keep
    /// their own.
    fn recolour(&self) {
        use winapi::um::commctrl::{CLR_DEFAULT, LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR};
        use winapi::um::commctrl::{PBM_SETBARCOLOR, PBM_SETBKCOLOR};

        let dark = self.dark.get();
        let c = if dark { DARK } else { LIGHT };
        self.colours.set(c);
        self.brushes.replace(Brushes::new(&c)).delete();
        for &(lv, own) in self.list_colours.borrow().iter() {
            let set = |m, v: LRESULT| unsafe { SendMessageW(lv, m, 0, v) };
            if dark {
                set(LVM_SETBKCOLOR, colour(c.field) as LRESULT);
                set(LVM_SETTEXTCOLOR, colour(c.field_text) as LRESULT);
                set(LVM_SETTEXTBKCOLOR, colour(c.field) as LRESULT);
            } else {
                set(LVM_SETBKCOLOR, own[0]);
                set(LVM_SETTEXTCOLOR, own[1]);
                set(LVM_SETTEXTBKCOLOR, own[2]);
            }
        }
        for &(h, kind) in self.controls.borrow().iter() {
            if kind == Kind::Progress {
                let (bg, bar) = if dark { (colour(c.field), colour(c.accent)) } else { (CLR_DEFAULT, CLR_DEFAULT) };
                unsafe {
                    SendMessageW(h, PBM_SETBKCOLOR, 0, bg as LPARAM);
                    SendMessageW(h, PBM_SETBARCOLOR, 0, bar as LPARAM);
                }
            }
        }
    }

    /// Put the controls Windows draws itself in their dark (or usual) themes.
    fn switch_themes(&self, dark: bool) {
        allow_dark_app(dark);
        let explorer = dark.then_some("DarkMode_Explorer");
        for &(h, kind) in self.controls.borrow().iter() {
            allow_dark_window(h, dark);
            match kind {
                Kind::Button | Kind::CheckBox | Kind::Edit | Kind::Output | Kind::List | Kind::ListView => {
                    set_theme(h, explorer)
                }
                Kind::Combo => {
                    set_theme(h, dark.then_some("DarkMode_CFD"));
                    if let Some(list) = list_of(h) {
                        allow_dark_window(list, dark);
                        set_theme(list, explorer);
                    }
                }
                // The themed bar has no dark look; the classic one takes colours.
                Kind::Progress => classic(h, dark),
                Kind::Label | Kind::Tabs | Kind::DropList => {}
            }
        }
        // Windows 10's dark theme leaves hints light; classic hints take colours.
        let tooltip = self.tooltip.get();
        if !tooltip.is_null() {
            use winapi::um::commctrl::{TTM_SETMARGIN, TTM_SETTIPBKCOLOR, TTM_SETTIPTEXTCOLOR};
            classic(tooltip, dark);
            // Classic hints hug their text; give them the room themed ones have.
            let (x, y) = (scaled(4), scaled(2));
            let margin = if dark { RECT { left: x, top: y, right: x, bottom: y } } else { self.tip_margin.get() };
            unsafe {
                SendMessageW(tooltip, TTM_SETMARGIN, 0, &margin as *const RECT as LPARAM);
                SendMessageW(tooltip, TTM_SETTIPBKCOLOR, colour(DARK.field) as WPARAM, 0);
                SendMessageW(tooltip, TTM_SETTIPTEXTCOLOR, colour(DARK.text) as WPARAM, 0);
            }
        }
    }

    fn control_message(&self, kind: Kind, hwnd: HWND, msg: UINT, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        use winapi::um::winuser::{InvalidateRect, BM_SETCHECK, BM_SETSTATE, WM_ENABLE, WM_ERASEBKGND, WM_KILLFOCUS};
        use winapi::um::winuser::{WM_LBUTTONUP, WM_NCPAINT, WM_PAINT, WM_PRINTCLIENT, WM_SETFOCUS, WM_TIMER};
        use winapi::um::winuser::WM_UPDATEUISTATE;

        if kind == Kind::DropList {
            return self.list_message(hwnd, msg, w, l);
        }
        // A button clicked with the mouse gives the focus back to its page, and
        // stops being the default button Windows made it on the click, so it
        // does not keep the edge of either. One reached with Tab keeps both,
        // and Enter or Space still press it.
        if kind == Kind::Button && msg == WM_LBUTTONUP {
            use winapi::um::winuser::{GetFocus, GetParent, GetWindowLongW, SetFocus, BM_SETSTYLE, BS_DEFPUSHBUTTON};
            use winapi::um::winuser::{BS_PUSHBUTTON, BS_TYPEMASK, GWL_STYLE};

            let r = unsafe { DefSubclassProc(hwnd, msg, w, l) };
            unsafe {
                if GetFocus() == hwnd {
                    SetFocus(GetParent(hwnd));
                }
                if GetWindowLongW(hwnd, GWL_STYLE) as u32 & BS_TYPEMASK == BS_DEFPUSHBUTTON {
                    SendMessageW(hwnd, BM_SETSTYLE, BS_PUSHBUTTON as WPARAM, 1);
                }
            }
            return Some(r);
        }
        if kind == Kind::Combo && msg == WM_TIMER && w == TIMER {
            self.arrow_tick(hwnd);
            return Some(0);
        }
        // A drop-down's arrow turning or turned up, light or dark; one
        // pointing down is left to Windows.
        let turned = if kind == Kind::Combo && matches!(msg, WM_PAINT | WM_PRINTCLIENT) { self.arrow_turned(hwnd) } else { 0.0 };
        if turned > 0.0 {
            if msg == WM_PAINT && w == 0 {
                on_paint(hwnd, |hdc| {
                    buffered(hwnd, hdc, |dc, _| unsafe {
                        use winapi::um::winuser::PRF_CLIENT;
                        DefSubclassProc(hwnd, WM_PRINTCLIENT, dc as WPARAM, PRF_CLIENT as LPARAM);
                        draw_arrow(hwnd, dc, turned);
                    })
                });
                return Some(0);
            }
            let r = unsafe { DefSubclassProc(hwnd, msg, w, l) };
            draw_arrow(hwnd, w as HDC, turned);
            return Some(r);
        }
        if self.light() {
            return None;
        }
        let b = self.brushes.get();
        match (kind, msg) {
            (Kind::Label, WM_NCPAINT) => {
                paint_frame(hwnd, Some(b.page), None);
                Some(0)
            }
            // nwg paints the space above and below the text itself; do it all.
            (Kind::Edit, WM_NCPAINT) => {
                paint_frame(hwnd, Some(b.field), Some(b.border));
                Some(0)
            }
            (Kind::Output | Kind::List | Kind::Combo | Kind::ListView, WM_NCPAINT) => {
                unsafe { DefSubclassProc(hwnd, msg, w, l) };
                paint_frame(hwnd, None, Some(b.border));
                Some(0)
            }
            (Kind::CheckBox | Kind::Tabs | Kind::ListView, WM_ERASEBKGND) => Some(1),
            // The classic bar has no edge of its own.
            (Kind::Progress, WM_PAINT) => unsafe {
                use winapi::um::winuser::{GetDC, ReleaseDC};
                let r = DefSubclassProc(hwnd, msg, w, l);
                let dc = GetDC(hwnd);
                if !dc.is_null() {
                    let mut rect: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut rect);
                    FrameRect(dc, &rect, b.border);
                    ReleaseDC(hwnd, dc);
                }
                Some(r)
            },
            (Kind::CheckBox, WM_PAINT) => {
                on_paint(hwnd, |hdc| self.draw_check(hwnd, hdc));
                Some(0)
            }
            (Kind::CheckBox, WM_PRINTCLIENT) => {
                self.draw_check(hwnd, w as HDC);
                Some(0)
            }
            // A button may draw straight away on these; draw it over.
            (Kind::CheckBox, BM_SETCHECK | BM_SETSTATE | WM_ENABLE | WM_SETFOCUS | WM_KILLFOCUS | WM_UPDATEUISTATE) => {
                let r = unsafe { DefSubclassProc(hwnd, msg, w, l) };
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
                Some(r)
            }
            (Kind::Tabs, WM_PAINT) => {
                on_paint(hwnd, |hdc| self.draw_tabs(hwnd, hdc));
                Some(0)
            }
            (Kind::Tabs, WM_PRINTCLIENT) => {
                self.draw_tabs(hwnd, w as HDC);
                Some(0)
            }
            // nwg's double buffer starts from white; start from the box colour.
            (Kind::ListView, WM_PAINT) => {
                on_paint(hwnd, |hdc| {
                    buffered(hwnd, hdc, |dc, rect| unsafe {
                        use winapi::um::winuser::PRF_CLIENT;
                        FillRect(dc, rect, self.brushes.get().field);
                        SendMessageW(hwnd, WM_PRINTCLIENT, dc as WPARAM, PRF_CLIENT as LPARAM);
                    })
                });
                Some(0)
            }
            _ => None,
        }
    }

    /// Start a drop-down's arrow turning up (or back down), from wherever it
    /// is now.
    fn turn_arrow(&self, combo: HWND, up: bool) {
        use winapi::um::winuser::{InvalidateRect, SetTimer};

        let now = Instant::now();
        let to = if up { 1.0 } else { 0.0 };
        let from = {
            let mut turns = self.turns.borrow_mut();
            match turns.iter().position(|t| t.hwnd == combo) {
                Some(i) => turns.remove(i).at(now),
                None => 1.0 - to,
            }
        };
        // Turning back half way takes half the time.
        self.turns.borrow_mut().push(Motion::new(combo, from, to, TURN_MS * (to - from).abs()));
        unsafe {
            SetTimer(combo, TIMER, FRAME_MS, None);
            InvalidateRect(combo, ptr::null(), 0);
        }
    }

    /// The next frame of a turning arrow.
    fn arrow_tick(&self, combo: HWND) {
        use winapi::um::winuser::{InvalidateRect, KillTimer};

        let now = Instant::now();
        let done = {
            let mut turns = self.turns.borrow_mut();
            match turns.iter().position(|t| t.hwnd == combo) {
                Some(i) if turns[i].done(now) => {
                    turns.remove(i);
                    true
                }
                Some(_) => false,
                None => true,
            }
        };
        unsafe {
            if done {
                KillTimer(combo, TIMER);
            }
            InvalidateRect(combo, ptr::null(), 0);
        }
    }

    /// How far round a drop-down's arrow is: 0 down, 1 up.
    fn arrow_turned(&self, combo: HWND) -> f64 {
        let now = Instant::now();
        let turning = self.turns.borrow().iter().find(|t| t.hwnd == combo).map(|t| t.at(now));
        turning.unwrap_or_else(|| if dropped(combo) { 1.0 } else { 0.0 })
    }

    /// Slide a drop-down's list open, whatever the Windows setting for it,
    /// which is left alone. Windows slides it itself when that is on.
    ///
    /// The list is hidden when it opens and then shown a little more each
    /// frame, from the top down, where it belongs. (Moving it down as well
    /// takes two steps a frame, and the screen can show the one between.)
    fn slide_list(&self, combo: HWND, open: bool) {
        use winapi::um::wingdi::CreateRectRgn;
        use winapi::um::winuser::SetWindowRgn;

        let Some(list) = list_of(combo) else { return };
        self.stop_slide(list);
        if open && !windows_slides_lists() {
            unsafe { SetWindowRgn(list, CreateRectRgn(0, 0, 0, 0), 0) };
            self.slides.borrow_mut().push(Motion::new(list, 0.0, 1.0, SLIDE_MS));
        }
    }

    /// End a list's slide, if it has one, and show all of it.
    fn stop_slide(&self, list: HWND) {
        use winapi::um::winuser::{KillTimer, SetWindowRgn};

        let slide = {
            let mut slides = self.slides.borrow_mut();
            slides.iter().position(|s| s.hwnd == list).map(|i| slides.remove(i))
        };
        if slide.is_some() {
            unsafe {
                KillTimer(list, TIMER);
                SetWindowRgn(list, ptr::null_mut(), 1);
            }
        }
    }

    /// The next frame of a sliding list: a little more of it shown, painted
    /// straight away.
    fn slide_tick(&self, list: HWND) {
        use winapi::um::wingdi::CreateRectRgn;
        use winapi::um::winuser::{KillTimer, SetWindowRgn, UpdateWindow};

        let now = Instant::now();
        let slide = self.slides.borrow().iter().find(|s| s.hwnd == list).copied();
        let Some(slide) = slide else {
            unsafe { KillTimer(list, TIMER) };
            return;
        };
        if slide.done(now) {
            return self.stop_slide(list);
        }
        let place = slide.place;
        let (w, h) = (place.right - place.left, place.bottom - place.top);
        let shown = (f64::from(h) * slide.at(now)).round() as i32;
        unsafe {
            SetWindowRgn(list, CreateRectRgn(0, 0, w, shown), 1);
            UpdateWindow(list);
        }
    }

    /// Messages to a drop-down's list: it showing, and its slide's frames.
    fn list_message(&self, hwnd: HWND, msg: UINT, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        use winapi::um::winuser::{GetWindowRect, SetTimer, SWP_SHOWWINDOW, WINDOWPOS, WM_TIMER, WM_WINDOWPOSCHANGED};

        match msg {
            WM_WINDOWPOSCHANGED if l != 0 && unsafe { (*(l as *const WINDOWPOS)).flags } & SWP_SHOWWINDOW != 0 => {
                let mut slides = self.slides.borrow_mut();
                if let Some(slide) = slides.iter_mut().find(|s| s.hwnd == hwnd) {
                    unsafe { GetWindowRect(hwnd, &mut slide.place) };
                    slide.start = Instant::now();
                    unsafe { SetTimer(hwnd, TIMER, FRAME_MS, None) };
                }
                None
            }
            WM_TIMER if w == TIMER => {
                self.slide_tick(hwnd);
                Some(0)
            }
            _ => None,
        }
    }

    /// A dark check box: a box the size of the theme's, then the text in the
    /// current colour.
    fn draw_check(&self, hwnd: HWND, hdc: HDC) {
        use winapi::um::uxtheme::{CloseThemeData, GetThemePartSize, OpenThemeData, TS_DRAW};
        use winapi::um::winuser::{DrawTextW, IsWindowEnabled, BM_GETSTATE, BST_CHECKED, BST_FOCUS, BST_PUSHED};
        use winapi::um::winuser::{DT_LEFT, DT_SINGLELINE, DT_VCENTER};

        let (c, b) = (self.colours.get(), self.brushes.get());
        buffered(hwnd, hdc, |dc, rect| unsafe {
            FillRect(dc, rect, b.page);
            let state = SendMessageW(hwnd, BM_GETSTATE, 0, 0);
            let enabled = IsWindowEnabled(hwnd) != 0;
            let checked = state & BST_CHECKED as LRESULT != 0;
            let (pushed, hot) = (state & BST_PUSHED != 0, state & BST_HOT != 0);
            let part = if checked { CBS_CHECKEDNORMAL } else { CBS_UNCHECKEDNORMAL }
                + if !enabled {
                    3
                } else if pushed {
                    2
                } else if hot {
                    1
                } else {
                    0
                };
            let class = wide("Button");
            let theme = OpenThemeData(hwnd, class.as_ptr());
            let mut size = SIZE { cx: scaled(13), cy: scaled(13) };
            if !theme.is_null() {
                GetThemePartSize(theme, dc, BP_CHECKBOX, part, ptr::null(), TS_DRAW, &mut size);
            }
            let top = (rect.bottom - size.cy) / 2;
            let glyph = RECT { left: 0, top, right: size.cx, bottom: top + size.cy };
            // Windows 10's dark theme has no dark check boxes.
            dark_box(dc, glyph, checked, enabled, hot || pushed, &c);
            if !theme.is_null() {
                CloseThemeData(theme);
            }
            let text = window_text(hwnd);
            let mut place = RECT { left: size.cx + scaled(4), top: 0, right: rect.right, bottom: rect.bottom };
            with_font(hwnd, dc, || {
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, colour(if enabled { c.text } else { c.disabled }));
                DrawTextW(dc, text.as_ptr(), -1, &mut place, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                if state & BST_FOCUS != 0 && !hides_focus(hwnd) {
                    focus_round_text(dc, &text, place);
                }
            });
        });
    }

    /// The tab names and the frame round the pages.
    fn draw_tabs(&self, hwnd: HWND, hdc: HDC) {
        use winapi::um::commctrl::{TCIF_TEXT, TCITEMW, TCM_GETCURSEL, TCM_GETITEMCOUNT, TCM_GETITEMRECT, TCM_GETITEMW};
        use winapi::um::winuser::{DrawTextW, GetFocus, DT_CENTER, DT_SINGLELINE, DT_VCENTER};

        let (c, b) = (self.colours.get(), self.brushes.get());
        buffered(hwnd, hdc, |dc, rect| unsafe {
            FillRect(dc, rect, b.window);
            let count = SendMessageW(hwnd, TCM_GETITEMCOUNT, 0, 0).max(0) as usize;
            let selected = SendMessageW(hwnd, TCM_GETCURSEL, 0, 0);
            let items: Vec<RECT> = (0..count)
                .map(|i| {
                    let mut r: RECT = std::mem::zeroed();
                    SendMessageW(hwnd, TCM_GETITEMRECT, i, &mut r as *mut RECT as LPARAM);
                    r
                })
                .collect();
            let strip = items.iter().map(|r| r.bottom).max().unwrap_or(0);
            let body = RECT { top: strip, ..*rect };
            FillRect(dc, &body, b.page);
            FrameRect(dc, &body, b.frame);
            let lift = scaled(2);
            SetBkMode(dc, TRANSPARENT as i32);
            with_font(hwnd, dc, || {
                // The others first, then the one shown over them, open to its page.
                let order = (0..count).filter(|&i| i as isize != selected).chain((0..count).filter(|&i| i as isize == selected));
                for i in order {
                    let on = i as isize == selected;
                    let item = items[i];
                    let mut tab = RECT { bottom: item.bottom + 1, ..item };
                    if on {
                        tab = RECT { left: tab.left - lift, top: tab.top - lift, right: tab.right + lift, bottom: tab.bottom };
                    }
                    FillRect(dc, &tab, if on { b.page } else { b.tab });
                    FrameRect(dc, &tab, b.frame);
                    if on {
                        let open = RECT { left: tab.left + 1, top: tab.bottom - 1, right: tab.right - 1, bottom: tab.bottom };
                        FillRect(dc, &open, b.page);
                    }
                    let mut name = [0u16; 64];
                    let mut info: TCITEMW = std::mem::zeroed();
                    info.mask = TCIF_TEXT;
                    info.pszText = name.as_mut_ptr();
                    info.cchTextMax = name.len() as i32 - 1;
                    SendMessageW(hwnd, TCM_GETITEMW, i, &mut info as *mut TCITEMW as LPARAM);
                    SetTextColor(dc, colour(if on { c.text } else { c.dim_text }));
                    let mut place = item;
                    DrawTextW(dc, info.pszText, -1, &mut place, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    if on && GetFocus() == hwnd && !hides_focus(hwnd) {
                        use winapi::um::winuser::DrawFocusRect;
                        let inner = RECT { left: item.left + 2, top: item.top + 1, right: item.right - 2, bottom: item.bottom - 1 };
                        DrawFocusRect(dc, &inner);
                    }
                }
            });
        });
    }
}

/// A dark check box: a light edge round a box in the text box colour, and a
/// light tick (Marlett's, which is what Windows draws classic ticks with).
fn dark_box(dc: HDC, glyph: RECT, checked: bool, enabled: bool, lit: bool, c: &Palette) {
    use winapi::um::wingdi::{CreateFontW, SelectObject, CLIP_DEFAULT_PRECIS, DEFAULT_PITCH, FW_NORMAL};
    use winapi::um::wingdi::{OUT_DEFAULT_PRECIS, SYMBOL_CHARSET, CLEARTYPE_QUALITY};
    use winapi::um::winuser::{DrawTextW, DT_CENTER, DT_SINGLELINE, DT_VCENTER};

    let fill = if !enabled {
        c.page
    } else if lit {
        crate::gui::logic::mix(c.field, c.field_text, 0.15)
    } else {
        c.field
    };
    let edge = if !enabled {
        c.disabled
    } else if lit {
        c.text
    } else {
        c.dim_text
    };
    unsafe {
        let (fill, edge) = (CreateSolidBrush(colour(fill)), CreateSolidBrush(colour(edge)));
        FillRect(dc, &glyph, fill);
        FrameRect(dc, &glyph, edge);
        DeleteObject(fill as HGDIOBJ);
        DeleteObject(edge as HGDIOBJ);
        if !checked {
            return;
        }
        let face = wide("Marlett");
        let font = CreateFontW(
            glyph.bottom - glyph.top,
            0,
            0,
            0,
            FW_NORMAL,
            0,
            0,
            0,
            SYMBOL_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH,
            face.as_ptr(),
        );
        if font.is_null() {
            return;
        }
        let old = SelectObject(dc, font as HGDIOBJ);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, colour(if enabled { c.field_text } else { c.disabled }));
        let tick = wide("a");
        let mut place = glyph;
        DrawTextW(dc, tick.as_ptr(), -1, &mut place, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(dc, old);
        DeleteObject(font as HGDIOBJ);
    }
}

/// Whether a drop-down's list is open.
fn dropped(hwnd: HWND) -> bool {
    use winapi::um::winuser::CB_GETDROPPEDSTATE;

    unsafe { SendMessageW(hwnd, CB_GETDROPPEDSTATE, 0, 0) != 0 }
}

/// A drop-down's list window.
fn list_of(combo: HWND) -> Option<HWND> {
    use winapi::um::winuser::{GetComboBoxInfo, COMBOBOXINFO};

    let mut info: COMBOBOXINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<COMBOBOXINFO>() as u32;
    (unsafe { GetComboBoxInfo(combo, &mut info) } != 0 && !info.hwndList.is_null()).then_some(info.hwndList)
}

/// Whether Windows slides drop-down lists open itself (a setting only read).
fn windows_slides_lists() -> bool {
    use winapi::um::winuser::{SystemParametersInfoW, SPI_GETCOMBOBOXANIMATION};

    let mut on: BOOL = 0;
    unsafe { SystemParametersInfoW(SPI_GETCOMBOBOXANIMATION, 0, &mut on as *mut BOOL as *mut _, 0) != 0 && on != 0 }
}

/// Where Windows draws a drop-down's arrow: its button, less a margin that
/// keeps the edges out, top to bottom. As x, y, width, height.
fn arrow_patch(hwnd: HWND, dc: HDC) -> Option<(i32, i32, i32, i32)> {
    use winapi::um::winuser::{GetComboBoxInfo, COMBOBOXINFO};

    let mut info: COMBOBOXINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<COMBOBOXINFO>() as u32;
    if dc.is_null() || unsafe { GetComboBoxInfo(hwnd, &mut info) } == 0 {
        return None;
    }
    let button = info.rcButton;
    let inset = scaled(3);
    let (w, h) = (button.right - button.left, button.bottom - button.top - 2 * inset);
    (w > 0 && h > 1).then_some((button.left, button.top + inset, w, h))
}

/// A drop-down's arrow `turned` of the way round from down (0) to up (1).
fn draw_arrow(hwnd: HWND, dc: HDC, turned: f64) {
    if turned >= 1.0 {
        arrow_up(hwnd, dc);
    } else {
        arrow_turning(hwnd, dc, turned);
    }
}

/// Turn the arrow Windows drew on a drop-down to point up: mirror its patch
/// top to bottom. The arrow keeps the look, colours and size of the theme's
/// in every state and at every scale.
fn arrow_up(hwnd: HWND, dc: HDC) {
    use winapi::um::wingdi::{BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, SelectObject, SRCCOPY};

    let Some((x, y, w, h)) = arrow_patch(hwnd, dc) else { return };
    unsafe {
        let mem = CreateCompatibleDC(dc);
        let bitmap = if mem.is_null() { ptr::null_mut() } else { CreateCompatibleBitmap(dc, w, h) };
        if !bitmap.is_null() {
            let old = SelectObject(mem, bitmap as HGDIOBJ);
            BitBlt(mem, 0, 0, w, h, dc, x, y, SRCCOPY);
            for row in 0..h {
                BitBlt(dc, x, y + h - 1 - row, w, 1, mem, 0, row, SRCCOPY);
            }
            SelectObject(mem, old);
            DeleteObject(bitmap as HGDIOBJ);
        }
        if !mem.is_null() {
            DeleteDC(mem);
        }
    }
}

/// The arrow Windows drew on a drop-down, part way round: its patch turned
/// about its middle by `turned` of half a turn, on the patch's own colour.
///
/// The arrow is a thin smoothed line, which a plain turn would break into
/// dots; so it is turned four times as big and shrunk back with averaging.
fn arrow_turning(hwnd: HWND, dc: HDC, turned: f64) {
    use winapi::um::wingdi::{BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, GetPixel, PlgBlt};
    use winapi::um::wingdi::{SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt, COLORONCOLOR, HALFTONE, SRCCOPY};

    const BIG: i32 = 4;
    let Some((x, y, w, h)) = arrow_patch(hwnd, dc) else { return };
    let (bw, bh) = (w * BIG, h * BIG);
    unsafe {
        // Windows' arrow, then it four times as big, then that turned.
        let dcs = [CreateCompatibleDC(dc), CreateCompatibleDC(dc), CreateCompatibleDC(dc)];
        let bitmaps = [CreateCompatibleBitmap(dc, w, h), CreateCompatibleBitmap(dc, bw, bh), CreateCompatibleBitmap(dc, bw, bh)];
        if dcs.iter().all(|d| !d.is_null()) && bitmaps.iter().all(|b| !b.is_null()) {
            let old: Vec<HGDIOBJ> = (0..3).map(|i| SelectObject(dcs[i], bitmaps[i] as HGDIOBJ)).collect();
            let [small, big, turned_big] = dcs;
            BitBlt(small, 0, 0, w, h, dc, x, y, SRCCOPY);
            SetStretchBltMode(big, COLORONCOLOR);
            StretchBlt(big, 0, 0, bw, bh, small, 0, 0, w, h, SRCCOPY);
            // A corner, clear of the arrow, has the button's colour.
            let background = CreateSolidBrush(GetPixel(small, 0, 0));
            FillRect(turned_big, &RECT { left: 0, top: 0, right: bw, bottom: bh }, background);
            DeleteObject(background as HGDIOBJ);
            let (sin, cos) = (std::f64::consts::PI * turned).sin_cos();
            let (cx, cy) = (f64::from(bw) / 2.0, f64::from(bh) / 2.0);
            let corner = |px: f64, py: f64| POINT {
                x: (cx + (px - cx) * cos - (py - cy) * sin).round() as i32,
                y: (cy + (px - cx) * sin + (py - cy) * cos).round() as i32,
            };
            let corners = [corner(0.0, 0.0), corner(f64::from(bw), 0.0), corner(0.0, f64::from(bh))];
            PlgBlt(turned_big, corners.as_ptr(), big, 0, 0, bw, bh, ptr::null_mut(), 0, 0);
            let mode = SetStretchBltMode(dc, HALFTONE);
            let mut origin = POINT { x: 0, y: 0 };
            SetBrushOrgEx(dc, 0, 0, &mut origin);
            StretchBlt(dc, x, y, w, h, turned_big, 0, 0, bw, bh, SRCCOPY);
            SetBrushOrgEx(dc, origin.x, origin.y, ptr::null_mut());
            SetStretchBltMode(dc, mode);
            for i in 0..3 {
                SelectObject(dcs[i], old[i]);
            }
        }
        for b in bitmaps.into_iter().filter(|b| !b.is_null()) {
            DeleteObject(b as HGDIOBJ);
        }
        for d in dcs.into_iter().filter(|d| !d.is_null()) {
            DeleteDC(d);
        }
    }
}

/// What a child window is, if dark mode has to do anything with it.
fn kind_of(hwnd: HWND) -> Option<Kind> {
    use winapi::um::winuser::{GetWindowLongW, BS_3STATE, BS_AUTO3STATE, BS_AUTOCHECKBOX, BS_CHECKBOX};
    use winapi::um::winuser::{BS_DEFPUSHBUTTON, BS_PUSHBUTTON, BS_TYPEMASK, ES_MULTILINE, GWL_STYLE};
    use winapi::um::winuser::{SS_BITMAP, SS_ICON, SS_TYPEMASK, WS_HSCROLL, WS_VSCROLL};

    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    Some(match class_of(hwnd).as_str() {
        "button" => match style & BS_TYPEMASK {
            BS_CHECKBOX | BS_AUTOCHECKBOX | BS_3STATE | BS_AUTO3STATE => Kind::CheckBox,
            BS_PUSHBUTTON | BS_DEFPUSHBUTTON => Kind::Button,
            _ => return None,
        },
        "edit" if style & (ES_MULTILINE | WS_VSCROLL | WS_HSCROLL) != 0 => Kind::Output,
        "edit" => Kind::Edit,
        "listbox" => Kind::List,
        "combobox" => Kind::Combo,
        "syslistview32" => Kind::ListView,
        "msctls_progress32" => Kind::Progress,
        "systabcontrol32" => Kind::Tabs,
        "static" if matches!(style & SS_TYPEMASK, SS_BITMAP | SS_ICON) => return None,
        "static" => Kind::Label,
        _ => return None,
    })
}

/// A window's class name in lower case.
fn class_of(hwnd: HWND) -> String {
    use winapi::um::winuser::GetClassNameW;

    let mut name = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32) }.max(0) as usize;
    String::from_utf16_lossy(&name[..n]).to_ascii_lowercase()
}

fn window_text(hwnd: HWND) -> Vec<u16> {
    use winapi::um::winuser::{GetWindowTextLengthW, GetWindowTextW};

    let len = unsafe { GetWindowTextLengthW(hwnd) }.max(0) as usize;
    let mut text = vec![0u16; len + 1];
    let n = unsafe { GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32) }.max(0) as usize;
    text.truncate(n);
    text.push(0);
    text
}

/// Whether focus rectangles are hidden until the keyboard is used.
fn hides_focus(hwnd: HWND) -> bool {
    use winapi::um::winuser::{UISF_HIDEFOCUS, WM_QUERYUISTATE};

    let state = unsafe { SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) } as usize;
    state & UISF_HIDEFOCUS as usize != 0
}

/// A dotted focus rectangle round `text`, drawn left and centred in `place`.
fn focus_round_text(dc: HDC, text: &[u16], place: RECT) {
    use winapi::um::winuser::{DrawFocusRect, DrawTextW, DT_CALCRECT, DT_LEFT, DT_SINGLELINE};

    let mut size = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { DrawTextW(dc, text.as_ptr(), -1, &mut size, DT_CALCRECT | DT_LEFT | DT_SINGLELINE) };
    let top = place.top + (place.bottom - place.top - size.bottom) / 2;
    let around = RECT { left: place.left - 1, top: top - 1, right: place.left + size.right + 1, bottom: top + size.bottom + 1 };
    unsafe { DrawFocusRect(dc, &around) };
}

/// Run `draw` with the control's font chosen into `dc`.
fn with_font(hwnd: HWND, dc: HDC, draw: impl FnOnce()) {
    use winapi::um::wingdi::SelectObject;
    use winapi::um::winuser::WM_GETFONT;

    let font = unsafe { SendMessageW(hwnd, WM_GETFONT, 0, 0) } as HGDIOBJ;
    let old = if font.is_null() { ptr::null_mut() } else { unsafe { SelectObject(dc, font) } };
    draw();
    if !old.is_null() {
        unsafe { SelectObject(dc, old) };
    }
}

/// Answer WM_PAINT with `draw`.
fn on_paint(hwnd: HWND, draw: impl FnOnce(HDC)) {
    use winapi::um::winuser::{BeginPaint, EndPaint, PAINTSTRUCT};

    let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let hdc = unsafe { BeginPaint(hwnd, &mut paint) };
    if !hdc.is_null() {
        draw(hdc);
    }
    unsafe { EndPaint(hwnd, &paint) };
}

/// Draw a control's client area off screen, then copy it to `hdc` in one go.
fn buffered(hwnd: HWND, hdc: HDC, draw: impl FnOnce(HDC, &RECT)) {
    use winapi::um::wingdi::{BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, SelectObject, SRCCOPY};

    let mut rect: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(hwnd, &mut rect) };
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    unsafe {
        let mem = CreateCompatibleDC(hdc);
        let bitmap = if mem.is_null() { ptr::null_mut() } else { CreateCompatibleBitmap(hdc, w.max(1), h.max(1)) };
        if bitmap.is_null() {
            if !mem.is_null() {
                DeleteDC(mem);
            }
            return draw(hdc, &rect);
        }
        let old = SelectObject(mem, bitmap as HGDIOBJ);
        draw(mem, &rect);
        BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old);
        DeleteObject(bitmap as HGDIOBJ);
        DeleteDC(mem);
    }
}

/// Centre the text of a one line text box or label top to bottom, in both
/// looks, the way buttons centre theirs, so the text in a row lines up.
///
/// Both draw their text at the top of their client area, and nwg shrinks
/// that area round the text only roughly (it left a text box's text a few
/// pixels high, and a label's differently). So once Windows and nwg have
/// worked out the client area, it is made exactly one line of the control's
/// font high, with equal space above and below inside the border (an odd
/// pixel goes below). That space is painted in the control's own colour:
/// here while light, by `control_message` while dark. A text box's caret,
/// selection and scrolling stay its own.
pub fn centre_text(control: &nwg::ControlHandle) -> Result<nwg::RawEventHandler, nwg::NwgError> {
    use winapi::um::winuser::{NCCALCSIZE_PARAMS, WM_NCCALCSIZE, WM_NCPAINT};

    let hook = nwg::bind_raw_event_handler(control, CENTRE, |hwnd, msg, w, l| match msg {
        WM_NCCALCSIZE if w != 0 && l != 0 => unsafe {
            let window = (*(l as *const NCCALCSIZE_PARAMS)).rgrc[0];
            let r = DefSubclassProc(hwnd, msg, w, l);
            let client = &mut (*(l as *mut NCCALCSIZE_PARAMS)).rgrc[0];
            // The border is as wide at the top as at the side.
            let edge = (client.left - window.left).max(0);
            let (top, bottom) = (window.top + edge, window.bottom - edge);
            let line = line_height(hwnd);
            if line > 0 && bottom - top >= line {
                client.top = top + (bottom - top - line) / 2;
                client.bottom = client.top + line;
            }
            Some(r)
        },
        WM_NCPAINT => {
            let r = unsafe { DefSubclassProc(hwnd, msg, w, l) };
            fill_round_text(hwnd);
            Some(r)
        }
        _ => None,
    })?;
    if let Some(hwnd) = control.hwnd() {
        use winapi::um::winuser::{SetWindowPos, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER};
        // Work the client area out again, now the hook is on.
        let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        unsafe { SetWindowPos(hwnd, ptr::null_mut(), 0, 0, 0, 0, flags) };
    }
    Ok(hook)
}

/// The height of one line of a control's font, in screen pixels.
fn line_height(hwnd: HWND) -> i32 {
    use winapi::um::wingdi::{GetTextMetricsW, TEXTMETRICW};
    use winapi::um::winuser::{GetDC, ReleaseDC};

    unsafe {
        let dc = GetDC(hwnd);
        if dc.is_null() {
            return 0;
        }
        let mut metrics: TEXTMETRICW = std::mem::zeroed();
        let mut ok = 0;
        with_font(hwnd, dc, || ok = GetTextMetricsW(dc, &mut metrics));
        ReleaseDC(hwnd, dc);
        if ok != 0 {
            metrics.tmHeight
        } else {
            0
        }
    }
}

/// Fill the space between a text box's border (or a label's edge) and its
/// text in the colour the parent gives it, as the control fills behind its
/// text.
fn fill_round_text(hwnd: HWND) {
    use winapi::um::wingdi::ExcludeClipRect;
    use winapi::um::winuser::{ClientToScreen, GetParent, GetSysColorBrush, GetWindowDC, GetWindowLongW, GetWindowRect};
    use winapi::um::winuser::{IsWindowEnabled, ReleaseDC, COLOR_BTNFACE, COLOR_WINDOW, ES_READONLY, GWL_STYLE};
    use winapi::um::winuser::{WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC};

    unsafe {
        let dc = GetWindowDC(hwnd);
        if dc.is_null() {
            return;
        }
        let mut window: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut window);
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut client);
        let mut corner = POINT { x: 0, y: 0 };
        ClientToScreen(hwnd, &mut corner);
        let (x, y) = (corner.x - window.left, corner.y - window.top);
        let edge = x.max(0);
        let inside = RECT { left: edge, top: edge, right: window.right - window.left - edge, bottom: window.bottom - window.top - edge };
        // A label, and a read-only or disabled box, ask for the static colours.
        let greyed = class_of(hwnd) == "static"
            || GetWindowLongW(hwnd, GWL_STYLE) as u32 & ES_READONLY != 0
            || IsWindowEnabled(hwnd) == 0;
        let ask = if greyed { WM_CTLCOLORSTATIC } else { WM_CTLCOLOREDIT };
        let mut brush = SendMessageW(GetParent(hwnd), ask, dc as WPARAM, hwnd as LPARAM) as HBRUSH;
        if brush.is_null() {
            brush = GetSysColorBrush(if greyed { COLOR_BTNFACE } else { COLOR_WINDOW });
        }
        ExcludeClipRect(dc, x, y, x + client.right, y + client.bottom);
        FillRect(dc, &inside, brush);
        ReleaseDC(hwnd, dc);
    }
}

/// Paint a control's non-client area: `fill` everything outside the client
/// area (the space nwg adds above and below a label or text box), and draw a
/// one pixel `ring` round the edge.
fn paint_frame(hwnd: HWND, fill: Option<HBRUSH>, ring: Option<HBRUSH>) {
    use winapi::um::wingdi::ExcludeClipRect;
    use winapi::um::winuser::{ClientToScreen, GetWindowDC, GetWindowRect, ReleaseDC};

    unsafe {
        let dc = GetWindowDC(hwnd);
        if dc.is_null() {
            return;
        }
        let mut window: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut window);
        let whole = RECT { left: 0, top: 0, right: window.right - window.left, bottom: window.bottom - window.top };
        if let Some(fill) = fill {
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut client);
            let mut corner = POINT { x: 0, y: 0 };
            ClientToScreen(hwnd, &mut corner);
            let (x, y) = (corner.x - window.left, corner.y - window.top);
            ExcludeClipRect(dc, x, y, x + client.right, y + client.bottom);
            FillRect(dc, &whole, fill);
        }
        if let Some(ring) = ring {
            FrameRect(dc, &whole, ring);
        }
        ReleaseDC(hwnd, dc);
    }
}

/// Repaint a window and everything in it now, frames and all. Each page is
/// erased in the new colour around its controls (it clips them), so nothing
/// flashes.
fn redraw(hwnd: HWND) {
    use winapi::um::winuser::{RedrawWindow, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RDW_UPDATENOW};

    let flags = RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW;
    unsafe { RedrawWindow(hwnd, ptr::null(), ptr::null_mut(), flags) };
}

/// Draw a control the classic way, which takes colours, or give it its usual
/// theme back.
fn classic(hwnd: HWND, on: bool) {
    use winapi::um::uxtheme::SetWindowTheme;

    let none = wide("");
    let none = if on { none.as_ptr() } else { ptr::null() };
    unsafe { SetWindowTheme(hwnd, none, none) };
}

/// Give a control a named theme, or its usual one back.
fn set_theme(hwnd: HWND, name: Option<&str>) {
    use winapi::um::uxtheme::SetWindowTheme;

    let name = name.map(wide);
    let name = name.as_ref().map_or(ptr::null(), |n| n.as_ptr());
    unsafe { SetWindowTheme(hwnd, name, ptr::null()) };
}

/// The dark title bar of Windows 10 1809 and later.
fn dark_title_bar(hwnd: HWND, dark: bool) {
    use winapi::um::dwmapi::DwmSetWindowAttribute;
    use winapi::um::winuser::{GetActiveWindow, IsWindowVisible, WM_NCACTIVATE};

    let on: BOOL = dark.into();
    let set = |attribute| unsafe {
        DwmSetWindowAttribute(hwnd, attribute, &on as *const BOOL as *const _, std::mem::size_of::<BOOL>() as u32)
    };
    if set(DARK_TITLE) < 0 {
        set(DARK_TITLE_OLD);
    }
    // Windows 10 redraws the title bar only when the window is (de)activated.
    unsafe {
        if IsWindowVisible(hwnd) != 0 {
            let active = (GetActiveWindow() == hwnd) as WPARAM;
            SendMessageW(hwnd, WM_NCACTIVATE, 1 - active, 0);
            SendMessageW(hwnd, WM_NCACTIVATE, active, 0);
        }
    }
}

/// The Windows build number, e.g. 19045.
fn windows_build() -> u32 {
    use winapi::um::libloaderapi::{GetModuleHandleW, GetProcAddress};
    use winapi::um::winnt::OSVERSIONINFOW;

    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| unsafe {
        let ntdll = GetModuleHandleW(wide("ntdll.dll").as_ptr());
        let proc = if ntdll.is_null() { ptr::null_mut() } else { GetProcAddress(ntdll, c"RtlGetVersion".as_ptr()) };
        if proc.is_null() {
            return 0;
        }
        let rtl_get_version = std::mem::transmute::<*mut _, unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32>(proc);
        let mut info: OSVERSIONINFOW = std::mem::zeroed();
        info.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
        if rtl_get_version(&mut info) == 0 {
            info.dwBuildNumber
        } else {
            0
        }
    })
}

/// An undocumented uxtheme function by ordinal, on Windows 10 1903 or later
/// where the ordinals below mean what they are used for here.
fn uxtheme_ordinal(ordinal: u16) -> Option<usize> {
    use winapi::um::libloaderapi::{GetProcAddress, LoadLibraryW};

    if windows_build() < 18362 {
        return None;
    }
    unsafe {
        let lib = LoadLibraryW(wide("uxtheme.dll").as_ptr());
        if lib.is_null() {
            return None;
        }
        let proc = GetProcAddress(lib, usize::from(ordinal) as *const i8);
        (!proc.is_null()).then_some(proc as usize)
    }
}

/// Let Windows give the app dark hints, scroll bars and so on even when
/// Windows itself is set to light (SetPreferredAppMode: 2 is ForceDark, 0 the
/// default; then RefreshImmersiveColorPolicyState).
fn allow_dark_app(dark: bool) {
    if let Some(f) = uxtheme_ordinal(135) {
        let set_preferred_app_mode = unsafe { std::mem::transmute::<usize, extern "system" fn(i32) -> i32>(f) };
        set_preferred_app_mode(if dark { 2 } else { 0 });
    }
    if let Some(f) = uxtheme_ordinal(104) {
        let refresh = unsafe { std::mem::transmute::<usize, extern "system" fn()>(f) };
        refresh();
    }
}

/// AllowDarkModeForWindow.
fn allow_dark_window(hwnd: HWND, dark: bool) {
    if let Some(f) = uxtheme_ordinal(133) {
        let allow = unsafe { std::mem::transmute::<usize, extern "system" fn(HWND, BOOL) -> u8>(f) };
        allow(hwnd, dark.into());
    }
}
