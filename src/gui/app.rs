//! The window: Convert, Textures, Validate, Preview and Inspect tabs.
//!
//! Conversions and the other command line jobs run msfs2xp.exe itself (this
//! program, started again with arguments) in the background; their output
//! streams into the window through a channel and a `Notice`, which wakes the
//! UI thread. Texture thumbnails are made on a worker thread the same way.
//! Texture fixes are applied directly with the converter's library.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use msfs2xp::fixes::{self, Fixes, TextureFix};
use native_windows_gui as nwg;

use crate::gui::logic::{self, Settings};
use crate::gui::theme::Theme;

/// Start child processes without a console window.
/// Stop a CLI job that has stopped producing output instead of hanging the GUI forever.
const JOB_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const THUMB: u32 = 64;
const PREVIEW: u32 = 320;
const TEXTURE_SIZES: [u32; 5] = [8192, 4096, 2048, 1024, 512];
const NORMAL_SIZES: [u32; 3] = [256, 512, 1024];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Job {
    Convert,
    Validate,
    Preview,
    Inspect,
}

enum Msg {
    Line(Job, String),
    Done(Job, Option<i32>),
    /// Thumbnail PNG for texture `index` of pack load `generation`.
    Thumb(u64, usize, Vec<u8>),
}

#[derive(Default)]
struct State {
    rx: Option<Receiver<Msg>>,
    tx: Option<Sender<Msg>>,
    child: Option<Arc<Mutex<Option<Child>>>>,
    running: Option<Job>,
    preview_html: Option<PathBuf>,
    pack: Option<PathBuf>,
    generation: u64,
    textures: Vec<String>,
    /// Texture index of each list row.
    shown: Vec<usize>,
    /// Image list slot of each texture's thumbnail, once made.
    thumb_slot: Vec<Option<i32>>,
    fixes: Fixes,
}

#[derive(Default)]
pub struct App {
    window: nwg::Window,
    notice: nwg::Notice,
    tabs: nwg::TabsContainer,
    tab_convert: nwg::Tab,
    tab_textures: nwg::Tab,
    tab_validate: nwg::Tab,
    tab_preview: nwg::Tab,
    tab_inspect: nwg::Tab,

    pkg_label: nwg::Label,
    /// One folder per row, each with a tick: the ticked ones are converted.
    packages: nwg::ListView,
    add_pkg: nwg::Button,
    remove_pkg: nwg::Button,
    out_label: nwg::Label,
    out_path: nwg::TextInput,
    out_browse: nwg::Button,
    /// Always ticked and greyed out: the conversion always has them.
    opt_objects: nwg::CheckBox,
    opt_normals: nwg::CheckBox,
    opt_glass_glow: nwg::CheckBox,
    dark_mode: nwg::CheckBox,
    tex_label: nwg::Label,
    max_texture: nwg::ComboBox<String>,
    nm_label: nwg::Label,
    normal_max: nwg::ComboBox<String>,
    sim_label: nwg::Label,
    sim: nwg::ComboBox<String>,
    glass_label: nwg::Label,
    glass_opacity: nwg::ComboBox<String>,
    night_label: nwg::Label,
    night_lights: nwg::ComboBox<String>,
    jetway_label: nwg::Label,
    jetway_mode: nwg::ComboBox<String>,
    convert: nwg::Button,
    cancel: nwg::Button,
    open_out: nwg::Button,
    progress: nwg::ProgressBar,
    log: nwg::TextBox,

    open_pack: nwg::Button,
    pack_label: nwg::Label,
    filter_label: nwg::Label,
    filter: nwg::TextInput,
    tex_list: nwg::ListView,
    thumbs: RefCell<nwg::ImageList>,
    preview: nwg::ImageFrame,
    preview_bitmap: RefCell<Option<nwg::Bitmap>>,
    tex_name: nwg::Label,
    tex_info: nwg::Label,
    tex_fix: nwg::Label,
    flip_v: nwg::Button,
    flip_h: nwg::Button,
    rotate: nwg::Button,
    hide: nwg::Button,
    revert: nwg::Button,
    open_tex_dir: nwg::Button,
    tex_note: nwg::Label,

    val_path: nwg::TextInput,
    val_browse: nwg::Button,
    val_run: nwg::Button,
    val_out: nwg::TextBox,
    pre_path: nwg::TextInput,
    pre_browse: nwg::Button,
    pre_run: nwg::Button,
    pre_out: nwg::TextBox,
    ins_path: nwg::TextInput,
    ins_browse: nwg::Button,
    ins_icao_label: nwg::Label,
    ins_icao: nwg::TextInput,
    ins_hex: nwg::CheckBox,
    ins_run: nwg::Button,
    ins_save: nwg::Button,
    ins_out: nwg::TextBox,

    folder_dialog: nwg::FileDialog,
    apt_dialog: nwg::FileDialog,
    bgl_dialog: nwg::FileDialog,
    save_dialog: nwg::FileDialog,
    /// The hints shown when the mouse rests on an option or button.
    hints: nwg::Tooltip,

    state: RefCell<State>,
    /// Hooks painting each tab page in the page colour, and centring the
    /// text in the one line text boxes.
    page_hooks: Vec<nwg::RawEventHandler>,
    /// The light or dark colours.
    theme: Rc<Theme>,
    /// Thumbnail and preview sizes in screen pixels.
    thumb: u32,
    preview_px: u32,
}

// Layout, in 96 DPI pixels (nwg scales positions and sizes to the screen).
/// Size of a tab page: the tabs container (990 x 771) less nwg's insets.
const PAGE_W: i32 = 979;
const PAGE_H: i32 = 838;
/// Space around the page's contents.
const MARGIN: i32 = 10;
/// Below the contents the tabs container's frame adds a few pixels of its own.
const BOTTOM_MARGIN: i32 = 7;
/// Space between controls side by side.
const GAP: i32 = 10;
/// Height of every one-line control: buttons, text boxes, combo boxes,
/// check boxes and the labels beside them.
const ROW: i32 = 28;
/// Distance from one row of controls to the next.
const PITCH: i32 = ROW + 8;
/// Extra space before a new group of controls.
const SECTION: i32 = 6;
/// Height of a heading above a list, and its distance from the list.
const HEADING: i32 = 22;
const HEADING_PITCH: i32 = HEADING + 4;
/// The Convert and Textures tabs sit on four equal columns.
const COLUMN: i32 = (PAGE_W - 2 * MARGIN - 3 * GAP) / 4;
/// Right edge of the page's contents.
const RIGHT: i32 = col(3) + COLUMN;
/// A label in front of a text or combo box, in the first part of a column.
const FIELD_LABEL: i32 = 132;
/// A combo box after its label, filling the rest of the column.
const COMBO: i32 = COLUMN - FIELD_LABEL - GAP;
/// Buttons on the Validate, Preview and Inspect tabs.
const SMALL_BUTTON: i32 = 130;

/// Left edge of column `i`.
const fn col(i: i32) -> i32 {
    MARGIN + i * (COLUMN + GAP)
}

/// Width of `n` columns side by side.
const fn cols(n: i32) -> i32 {
    n * COLUMN + (n - 1) * GAP
}

pub fn run() {
    // Draw at the screen's real resolution (crisp text at 125%/150%
    // scaling) rather than letting Windows stretch a 96 DPI bitmap. nwg
    // then scales control positions, but not fonts or bitmaps.
    #[allow(deprecated)]
    unsafe {
        nwg::set_dpi_awareness()
    };
    nwg::init().expect("could not start the Windows UI");
    let scale = nwg::scale_factor();
    let mut font = nwg::Font::default();
    if nwg::Font::builder().family("Segoe UI").size((16.0 * scale).round() as u32).build(&mut font).is_ok() {
        nwg::Font::set_global_default(Some(font));
    }
    let settings = logic::load_settings();
    let mut app = App {
        thumb: (THUMB as f64 * scale).round() as u32,
        preview_px: (PREVIEW as f64 * scale).round() as u32,
        theme: Rc::new(Theme::new(settings.dark_mode)),
        ..App::default()
    };
    if let Err(e) = build(&mut app) {
        nwg::fatal_message("msfs2xp", &format!("Could not build the window: {e}"));
    }
    let (tx, rx) = channel();
    {
        let mut st = app.state.borrow_mut();
        st.tx = Some(tx);
        st.rx = Some(rx);
    }
    app.load_settings(&settings);
    // Colours on before the window first shows, so dark mode starts dark.
    app.theme.attach(&app.window, &app.hints);
    app.window.set_visible(true);
    let app = Rc::new(app);
    let events = app.clone();
    let handler = nwg::full_bind_event_handler(&app.window.handle, move |evt, _data, handle| {
        events.on_event(evt, &handle);
    });
    nwg::dispatch_thread_events();
    nwg::unbind_event_handler(&handler);
    app.theme.detach();
    for hook in &app.page_hooks {
        let _ = nwg::unbind_raw_event_handler(hook);
    }
}

fn label(text: &str, pos: (i32, i32), size: (i32, i32), parent: &nwg::Tab, out: &mut nwg::Label) -> Result<(), nwg::NwgError> {
    nwg::Label::builder().text(text).position(pos).size(size).parent(parent).build(out)
}

/// A label in a row of controls, as high as they are. Its text is centred
/// top to bottom like theirs (see `theme::centre_text`), so it is level
/// with theirs.
fn row_label(text: &str, pos: (i32, i32), width: i32, parent: &nwg::Tab, out: &mut nwg::Label) -> Result<(), nwg::NwgError> {
    label(text, pos, (width, ROW), parent, out)
}

/// A label in a row of controls, as wide as its text (in the window's font),
/// so the control after it can start a gap after the text. Returns the width.
fn fitted_label(text: &str, pos: (i32, i32), parent: &nwg::Tab, out: &mut nwg::Label) -> Result<i32, nwg::NwgError> {
    // A little over the text, so rounding never wraps its last word.
    let width = text_width(text).map_or(FIELD_LABEL, |w| w + 2);
    row_label(text, pos, width, parent, out)?;
    Ok(width)
}

/// Width of `text` in the window's font, in 96 DPI pixels (nwg scales
/// positions and sizes to the screen), rounded up. The font is made for the
/// screen's real resolution, so this fits at every scaling.
fn text_width(text: &str) -> Option<i32> {
    use winapi::shared::windef::{HGDIOBJ, SIZE};
    use winapi::um::wingdi::{GetTextExtentPoint32W, SelectObject};
    use winapi::um::winuser::{GetDC, ReleaseDC};

    let font = nwg::Font::global_default()?;
    let text: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE { cx: 0, cy: 0 };
    let measured = unsafe {
        let dc = GetDC(std::ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let old = SelectObject(dc, font.handle as HGDIOBJ);
        let measured = GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut size) != 0;
        SelectObject(dc, old);
        ReleaseDC(std::ptr::null_mut(), dc);
        measured
    };
    measured.then(|| (f64::from(size.cx) / nwg::scale_factor()).ceil() as i32)
}

fn button(text: &str, pos: (i32, i32), width: i32, parent: &nwg::Tab, out: &mut nwg::Button) -> Result<(), nwg::NwgError> {
    nwg::Button::builder().text(text).position(pos).size((width, ROW)).parent(parent).build(out)
}

fn check(text: &str, pos: (i32, i32), width: i32, parent: &nwg::Tab, out: &mut nwg::CheckBox) -> Result<(), nwg::NwgError> {
    nwg::CheckBox::builder().text(text).position(pos).size((width, ROW)).parent(parent).build(out)
}

/// A one line text box. Its text is centred top to bottom by
/// `theme::centre_text`, which needs the border outside the client area:
/// with a plain border (all nwg gives it) the box draws the border itself,
/// inside its client area, so shrinking that area round the text would pull
/// the border in with it. With the client edge instead the box leaves its
/// border to Windows, round the client area (the Windows theme draws it one
/// pixel wide, as before).
fn text_input(pos: (i32, i32), width: i32, parent: &nwg::Tab, out: &mut nwg::TextInput) -> Result<(), nwg::NwgError> {
    use winapi::um::winuser::{GetWindowLongW, SetWindowLongW, GWL_STYLE, WS_BORDER, WS_EX_CLIENTEDGE};
    nwg::TextInput::builder().position(pos).size((width, ROW)).ex_flags(WS_EX_CLIENTEDGE).parent(parent).build(out)?;
    if let Some(hwnd) = out.handle.hwnd() {
        // nwg always adds the plain border too, which would go round the edge.
        // (`theme::centre_text` has the frame worked out again afterwards.)
        unsafe { SetWindowLongW(hwnd, GWL_STYLE, (GetWindowLongW(hwnd, GWL_STYLE) as u32 & !WS_BORDER) as i32) };
    }
    Ok(())
}

fn output_box(pos: (i32, i32), size: (i32, i32), parent: &nwg::Tab, out: &mut nwg::TextBox) -> Result<(), nwg::NwgError> {
    nwg::TextBox::builder()
        .position(pos)
        .size(size)
        .flags(nwg::TextBoxFlags::VISIBLE | nwg::TextBoxFlags::VSCROLL | nwg::TextBoxFlags::AUTOVSCROLL)
        .parent(parent)
        .build(out)?;
    out.set_readonly(true);
    Ok(())
}

/// The list of package folders: one column without a header, whole rows
/// selected, a tick box in front of each row. It scrolls by itself.
fn package_list(pos: (i32, i32), size: (i32, i32), parent: &nwg::Tab, out: &mut nwg::ListView) -> Result<(), nwg::NwgError> {
    use winapi::um::commctrl::{LVM_SETEXTENDEDLISTVIEWSTYLE, LVS_EX_CHECKBOXES};
    use winapi::um::winuser::SendMessageW;

    nwg::ListView::builder()
        .position(pos)
        .size(size)
        .list_style(nwg::ListViewStyle::Detailed)
        .flags(
            nwg::ListViewFlags::VISIBLE
                | nwg::ListViewFlags::SINGLE_SELECTION
                | nwg::ListViewFlags::ALWAYS_SHOW_SELECTION
                | nwg::ListViewFlags::NO_HEADER
                | nwg::ListViewFlags::TAB_STOP,
        )
        .ex_flags(nwg::ListViewExFlags::FULL_ROW_SELECT)
        .parent(parent)
        .build(out)?;
    // nwg has no flag for tick boxes; switch them on by message, leaving the
    // other extended styles as they are (the mask names the one to change).
    if let Some(hwnd) = out.handle.hwnd() {
        // SAFETY: hwnd is the list view just built; the message takes a mask
        // and the style bits as plain numbers.
        unsafe { SendMessageW(hwnd, LVM_SETEXTENDEDLISTVIEWSTYLE, LVS_EX_CHECKBOXES as usize, LVS_EX_CHECKBOXES as isize) };
    }
    // One column as wide as the list, less the scroll bar and the border.
    out.insert_column(nwg::InsertListViewColumn {
        index: Some(0),
        fmt: None,
        width: Some(size.0 - 4 - 20),
        text: Some("Package folder".into()),
    });
    Ok(())
}

/// A drop-down list as high as the other controls in its row.
fn combo(items: Vec<String>, pos: (i32, i32), parent: &nwg::Tab, out: &mut nwg::ComboBox<String>) -> Result<(), nwg::NwgError> {
    combo_of_width(items, pos, COMBO, parent, out)
}

/// A [`combo`] `width` wide, for choices longer than a number.
fn combo_of_width(
    items: Vec<String>,
    pos: (i32, i32),
    width: i32,
    parent: &nwg::Tab,
    out: &mut nwg::ComboBox<String>,
) -> Result<(), nwg::NwgError> {
    use winapi::um::winuser::{SendMessageW, CB_SETITEMHEIGHT};
    nwg::ComboBox::builder().collection(items).selected_index(Some(0)).position(pos).size((width, ROW)).parent(parent).build(out)?;
    if let Some(hwnd) = out.handle.hwnd() {
        // The selection field is the item height plus a 3 pixel frame each side.
        let field = (f64::from(ROW) * nwg::scale_factor()).round() as isize - 6;
        unsafe { SendMessageW(hwnd, CB_SETITEMHEIGHT, usize::MAX, field) };
    }
    Ok(())
}

/// Start a tab page just below the line along the top of the tabs' frame.
/// nwg puts the pages a little higher, over that line, so the line showed only
/// past the pages' right edge, as a small step in the frame. The page keeps
/// its bottom edge; the contents keep their margin above it.
fn below_tab_names(tabs: &nwg::TabsContainer, page: &nwg::Tab) {
    use winapi::shared::windef::{POINT, RECT};
    use winapi::um::commctrl::TCM_GETITEMRECT;
    use winapi::um::winuser::{GetWindowRect, MapWindowPoints, SendMessageW, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};

    let (Some(tabs), Some(page)) = (tabs.handle.hwnd(), page.handle.hwnd()) else { return };
    unsafe {
        let mut name: RECT = std::mem::zeroed();
        if SendMessageW(tabs, TCM_GETITEMRECT, 0, &mut name as *mut RECT as isize) == 0 {
            return;
        }
        let mut place: RECT = std::mem::zeroed();
        GetWindowRect(page, &mut place);
        MapWindowPoints(std::ptr::null_mut(), tabs, &mut place as *mut RECT as *mut POINT, 2);
        // The line is the row just under the names.
        let top = name.bottom + 1;
        if place.top < top {
            let (w, h) = (place.right - place.left, place.bottom - top);
            SetWindowPos(page, std::ptr::null_mut(), place.left, top, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

fn build(a: &mut App) -> Result<(), nwg::NwgError> {
    nwg::Window::builder()
        .title(&logic::title())
        .size((1000, 881))
        .position((180, 60))
        // Shown once its colours are on.
        .flags(nwg::WindowFlags::WINDOW | nwg::WindowFlags::MINIMIZE_BOX)
        .build(&mut a.window)?;
    nwg::Notice::builder().parent(&a.window).build(&mut a.notice)?;
    nwg::TabsContainer::builder().position((5, 5)).size((990, 871)).parent(&a.window).build(&mut a.tabs)?;
    for (i, (tab, text)) in [
        (&mut a.tab_convert, "Convert"),
        (&mut a.tab_textures, "Textures"),
        (&mut a.tab_validate, "Validate"),
        (&mut a.tab_preview, "Preview"),
        (&mut a.tab_inspect, "Inspect"),
    ]
    .into_iter()
    .enumerate()
    {
        nwg::Tab::builder().text(text).parent(&a.tabs).build(tab)?;
        a.page_hooks.push(a.theme.hook_page(tab, 0x1_0000 + i)?);
        below_tab_names(&a.tabs, tab);
    }
    let bottom = PAGE_H - BOTTOM_MARGIN;

    // Convert: lists on the first three columns with their buttons in the
    // fourth, then the options on the four columns.
    let t = &a.tab_convert;
    let mut y = MARGIN;
    label("MSFS packages (Tick the ones to convert):", (col(0), y), (cols(3), HEADING), t, &mut a.pkg_label)?;
    y += HEADING_PITCH;
    // The list takes the room the airports list used to have, and scrolls by
    // itself when there are more folders than rows.
    let list_h = ROW + 3 * PITCH + HEADING_PITCH + 3 * PITCH + SECTION;
    package_list((col(0), y), (cols(3), list_h), t, &mut a.packages)?;
    button("Add package folder\u{2026}", (col(3), y), COLUMN, t, &mut a.add_pkg)?;
    button("Remove", (col(3), y + PITCH), COLUMN, t, &mut a.remove_pkg)?;
    y += list_h - ROW + PITCH + SECTION;
    // The box starts a gap after the label's text and ends before Browse.
    let field = col(0) + fitted_label("Output folder:", (col(0), y), t, &mut a.out_label)? + GAP;
    text_input((field, y), col(3) - GAP - field, t, &mut a.out_path)?;
    button("Browse\u{2026}", (col(3), y), COLUMN, t, &mut a.out_browse)?;
    // What gets drawn, then how the window looks. The first two are always
    // on, so they are shown ticked and greyed out.
    y += PITCH + SECTION;
    check("Buildings and objects", (col(0), y), COLUMN, t, &mut a.opt_objects)?;
    check("Normal maps (Surface detail)", (col(1), y), COLUMN, t, &mut a.opt_normals)?;
    for always_on in [&a.opt_objects, &a.opt_normals] {
        set_checked(always_on, true);
        always_on.set_enabled(false);
    }
    check("Glowing windows (Glass)", (col(2), y), COLUMN, t, &mut a.opt_glass_glow)?;
    // How the window looks, not an option of the conversion.
    check("Dark mode", (col(3), y), COLUMN, t, &mut a.dark_mode)?;
    y += PITCH;
    row_label("Max texture size:", (col(0), y), FIELD_LABEL, t, &mut a.tex_label)?;
    combo(TEXTURE_SIZES.iter().map(u32::to_string).collect(), (col(0) + FIELD_LABEL + GAP, y), t, &mut a.max_texture)?;
    row_label("Normal map size:", (col(1), y), FIELD_LABEL, t, &mut a.nm_label)?;
    combo(NORMAL_SIZES.iter().map(u32::to_string).collect(), (col(1) + FIELD_LABEL + GAP, y), t, &mut a.normal_max)?;
    row_label("Record layout:", (col(2), y), FIELD_LABEL, t, &mut a.sim_label)?;
    combo(logic::SIM_LAYOUTS.iter().map(|(value, _)| logic::sim_label(value).to_string()).collect(), (col(2) + FIELD_LABEL + GAP, y), t, &mut a.sim)?;
    row_label("Glass opacity:", (col(3), y), FIELD_LABEL, t, &mut a.glass_label)?;
    let opacities = logic::GLASS_OPACITIES.iter().map(|p| format!("{p}%")).collect();
    combo(opacities, (col(3) + FIELD_LABEL + GAP, y), t, &mut a.glass_opacity)?;
    // Its label and choices are longer than a size's: the box starts a gap
    // after the label's text and runs to the end of the second column.
    y += PITCH;
    let field = col(0) + fitted_label("Dark buildings at night:", (col(0), y), t, &mut a.night_label)? + GAP;
    let choices = logic::NIGHT_LIGHTS.iter().map(|(_, label)| label.to_string()).collect();
    combo_of_width(choices, (field, y), col(1) + COLUMN - field, t, &mut a.night_lights)?;
    y += PITCH;
    row_label("Jetway type:", (col(0), y), FIELD_LABEL, t, &mut a.jetway_label)?;
    let jetway_modes = logic::JETWAY_MODES.iter().map(|(_, label)| label.to_string()).collect();
    combo(jetway_modes, (col(0) + FIELD_LABEL + GAP, y), t, &mut a.jetway_mode)?;
    y += PITCH + SECTION;
    button("Convert", (col(0), y), COLUMN, t, &mut a.convert)?;
    button("Cancel", (col(1), y), COLUMN, t, &mut a.cancel)?;
    button("Open output folder", (col(2), y), COLUMN, t, &mut a.open_out)?;
    nwg::ProgressBar::builder().position((col(3), y + 4)).size((COLUMN, ROW - 8)).range(0..100).parent(t).build(&mut a.progress)?;
    y += PITCH + SECTION;
    output_box((col(0), y), (RIGHT - MARGIN, bottom - y), t, &mut a.log)?;
    a.cancel.set_enabled(false);

    // Textures: the list on the first two columns, the selected texture on
    // the other two.
    let t = &a.tab_textures;
    let mut y = MARGIN;
    button("Open converted pack\u{2026}", (col(0), y), COLUMN, t, &mut a.open_pack)?;
    row_label(
        "No pack open. Pick an airport folder made by this app (it has an \u{201c}objects\u{201d} folder inside).",
        (col(1), y),
        RIGHT - col(1),
        t,
        &mut a.pack_label,
    )?;
    y += PITCH;
    let top = y;
    let field = col(0) + fitted_label("Search:", (col(0), y), t, &mut a.filter_label)? + GAP;
    text_input((field, y), col(2) - GAP - field, t, &mut a.filter)?;
    y += PITCH;
    nwg::ListView::builder()
        .position((col(0), y))
        .size((cols(2), bottom - y))
        .list_style(nwg::ListViewStyle::Icon)
        .flags(
            nwg::ListViewFlags::VISIBLE
                | nwg::ListViewFlags::SINGLE_SELECTION
                | nwg::ListViewFlags::ALWAYS_SHOW_SELECTION
                | nwg::ListViewFlags::TAB_STOP,
        )
        .parent(t)
        .build(&mut a.tex_list)?;
    nwg::ImageList::builder().size((a.thumb as i32, a.thumb as i32)).initial(64).grow(64).build(&mut a.thumbs.borrow_mut())?;
    a.tex_list.set_image_list(Some(&a.thumbs.borrow()), nwg::ListViewImageListType::Normal);
    let mut y = top;
    nwg::ImageFrame::builder()
        .position((col(2) + (cols(2) - PREVIEW as i32) / 2, y))
        .size((PREVIEW as i32, PREVIEW as i32))
        .background_color(Some([38, 38, 42]))
        .parent(t)
        .build(&mut a.preview)?;
    y += PREVIEW as i32 + GAP;
    for info in [&mut a.tex_name, &mut a.tex_info, &mut a.tex_fix] {
        label("", (col(2), y), (cols(2), HEADING + 2), t, info)?;
        y += HEADING + 2;
    }
    y += GAP;
    button("Flip top to bottom", (col(2), y), COLUMN, t, &mut a.flip_v)?;
    button("Flip left to right", (col(3), y), COLUMN, t, &mut a.flip_h)?;
    y += PITCH;
    button("Turn 180\u{b0}", (col(2), y), COLUMN, t, &mut a.rotate)?;
    button("Hide / unhide", (col(3), y), COLUMN, t, &mut a.hide)?;
    y += PITCH;
    button("Revert to original", (col(2), y), COLUMN, t, &mut a.revert)?;
    button("Open textures folder", (col(3), y), COLUMN, t, &mut a.open_tex_dir)?;
    y += PITCH + SECTION;
    nwg::Label::builder()
        .text("Fixes change the pack right away. They are saved in msfs2xp-fixes.json inside the pack, so they come back if you convert the airport again. The original textures stay safe in objects\\textures\\_originals.")
        .position((col(2), y))
        .size((cols(2), bottom - y))
        .v_align(nwg::VTextAlign::Top)
        .parent(t)
        .build(&mut a.tex_note)?;

    // Validate, Preview, Inspect: a file and two buttons, then the output.
    let run_x = RIGHT - SMALL_BUTTON;
    let browse_x = run_x - GAP - SMALL_BUTTON;
    let path_w = browse_x - GAP - MARGIN;
    let out_y = MARGIN + PITCH;
    let t = &a.tab_validate;
    text_input((MARGIN, MARGIN), path_w, t, &mut a.val_path)?;
    button("Browse\u{2026}", (browse_x, MARGIN), SMALL_BUTTON, t, &mut a.val_browse)?;
    button("Validate", (run_x, MARGIN), SMALL_BUTTON, t, &mut a.val_run)?;
    output_box((MARGIN, out_y), (RIGHT - MARGIN, bottom - out_y), t, &mut a.val_out)?;
    let t = &a.tab_preview;
    text_input((MARGIN, MARGIN), path_w, t, &mut a.pre_path)?;
    button("Browse\u{2026}", (browse_x, MARGIN), SMALL_BUTTON, t, &mut a.pre_browse)?;
    button("Draw map",(run_x, MARGIN), SMALL_BUTTON, t, &mut a.pre_run)?;
    output_box((MARGIN, out_y), (RIGHT - MARGIN, bottom - out_y), t, &mut a.pre_out)?;
    let t = &a.tab_inspect;
    text_input((MARGIN, MARGIN), path_w, t, &mut a.ins_path)?;
    button("Browse\u{2026}", (browse_x, MARGIN), SMALL_BUTTON, t, &mut a.ins_browse)?;
    button("Inspect", (run_x, MARGIN), SMALL_BUTTON, t, &mut a.ins_run)?;
    let y = out_y;
    let field = MARGIN + FIELD_LABEL + GAP;
    row_label("Only airport (ICAO):", (MARGIN, y), FIELD_LABEL, t, &mut a.ins_icao_label)?;
    text_input((field, y), COMBO, t, &mut a.ins_icao)?;
    check("Show unknown records as hex",(field + COMBO + 2 * GAP, y), 240, t, &mut a.ins_hex)?;
    button("Save output as\u{2026}", (run_x, y), SMALL_BUTTON, t, &mut a.ins_save)?;
    let out_y = y + PITCH;
    output_box((MARGIN, out_y), (RIGHT - MARGIN, bottom - out_y), t, &mut a.ins_out)?;

    nwg::FileDialog::builder()
        .title("Choose a folder")
        .action(nwg::FileDialogAction::OpenDirectory)
        .build(&mut a.folder_dialog)?;
    nwg::FileDialog::builder()
        .title("Choose an apt.dat")
        .action(nwg::FileDialogAction::Open)
        .filters("Airport data(*.dat)|All files(*.*)")
        .build(&mut a.apt_dialog)?;
    nwg::FileDialog::builder()
        .title("Choose a BGL file")
        .action(nwg::FileDialogAction::Open)
        .filters("BGL files(*.bgl)|All files(*.*)")
        .build(&mut a.bgl_dialog)?;
    nwg::FileDialog::builder()
        .title("Save output as")
        .action(nwg::FileDialogAction::Save)
        .filters("Text(*.txt)|All files(*.*)")
        .build(&mut a.save_dialog)?;
    // Text in the one line boxes and the labels of rows centred top to bottom.
    let inputs = [&a.out_path, &a.filter, &a.val_path, &a.pre_path, &a.ins_path, &a.ins_icao].map(|c| c.handle);
    let labels = [
        &a.out_label, &a.tex_label, &a.nm_label, &a.sim_label, &a.glass_label, &a.night_label, &a.pack_label, &a.filter_label,
        &a.ins_icao_label,
    ]
    .map(|c| c.handle);
    for handle in inputs.iter().chain(&labels) {
        a.page_hooks.push(crate::gui::theme::centre_text(handle)?);
    }
    add_hints(a)
}

/// The hints shown when the mouse rests on an option or button. Options the
/// user guide recommends say so first; those it advises leaving off say that.
fn add_hints(a: &mut App) -> Result<(), nwg::NwgError> {
    use winapi::um::commctrl::{TTDT_AUTOPOP, TTM_SETDELAYTIME, TTM_SETMAXTIPWIDTH};
    use winapi::um::winuser::SendMessageW;

    let hints: [(nwg::ControlHandle, &str); 22] = [
        (
            a.add_pkg.handle,
            "Pick one airport folder, for example from your Community folder, and it is added to the list ticked. Only the ticked folders are converted: untick one to leave it out.",
        ),
        (a.remove_pkg.handle, "Takes the selected folder off the list. Nothing is deleted from your computer."),
        (a.out_browse.handle, "Pick where the finished scenery goes. Most people pick their X-Plane 12 Custom Scenery folder."),
        (
            a.opt_glass_glow.handle,
            "Most users leave this off. Lights up the glass of big buildings at night with a made up picture of lit rooms, so it will not look like the real airport.",
        ),
        (
            a.max_texture.handle,
            "Recommended: 4096. The largest size a building texture may have. Higher uses a lot more video memory (8192 is for the strongest video cards), lower looks blurry.",
        ),
        (
            a.normal_max.handle,
            "Recommended: 512. The largest size a normal map may have. X-Plane keeps them uncompressed, so bigger ones use a lot of video memory.",
        ),
        (
            a.sim.handle,
            "Recommended: Auto. Which simulator the airport files came from. Pick FSX or P3D only for an old FSX or Prepar3D file that Auto got wrong.",
        ),
        (a.glass_opacity.handle, "How see-through building glass is. Recommended: 40% to 80%."),
        (
            a.night_lights.handle,
            "Recommended: Night light on landmark packs. Buildings without a night texture get one made from their day texture, lit the way X-Plane's own buildings are. Packs with an airport are left as they are unless you choose every pack.",
        ),
        (
            a.jetway_mode.handle,
            "Choose native X-Plane 12 jetways or Stairport SAM3. SAM3 mode writes the SAM.xml configuration alongside the scenery.",
        ),
        (a.convert.handle, "Starts converting with the settings above. Bigger airports take longer."),
        (a.cancel.handle, "Stops the conversion that is running. Files already written stay on your disk."),
        (a.open_out.handle, "Opens the output folder in Windows Explorer so you can find your new scenery."),
        (a.open_pack.handle, "Pick an airport folder made by this app (it has an \u{201c}objects\u{201d} folder inside)."),
        (a.flip_v.handle, "Turns the selected texture upside down. Click again to undo."),
        (a.flip_h.handle, "Mirrors the selected texture from left to right. Click again to undo."),
        (a.rotate.handle, "Turns the selected texture half way round. Click again to undo."),
        (a.hide.handle, "Makes the selected texture invisible, or shows it again."),
        (a.revert.handle, "Puts the selected texture back the way it was after conversion."),
        (a.open_tex_dir.handle, "Opens the pack's textures folder in Windows Explorer."),
        (a.val_run.handle, "Checks the apt.dat for problems. Handy if X-Plane will not load the airport."),
        (a.pre_run.handle, "Draws a simple map of the apt.dat and opens it in your web browser."),
        (a.ins_hex.handle, "For advanced users. Also shows the raw bytes of records the app does not know."),
    ];
    let mut builder = nwg::Tooltip::builder();
    for (handle, text) in hints {
        builder = builder.register(handle, text);
    }
    builder.build(&mut a.hints)?;
    // Show a hint after half a second, keep it up for 30 seconds (the
    // default is 5), and wrap long ones instead of one wide line.
    a.hints.set_delay_time(Some(500));
    if let Some(hwnd) = a.hints.handle.hwnd() {
        let width = (360.0 * nwg::scale_factor()).round() as isize;
        unsafe {
            SendMessageW(hwnd, TTM_SETDELAYTIME, TTDT_AUTOPOP, 30_000);
            SendMessageW(hwnd, TTM_SETMAXTIPWIDTH, 0, width);
        }
    }
    // The boxes that are always on are always greyed out, so their hints only
    // ever show from the page under them.
    let (page, hints) = (&a.tab_convert, &a.hints);
    hint_while_disabled(hints, page, &a.opt_glass_glow, 1, "Only available when Glass opacity is 100%.");
    hint_while_disabled(
        hints,
        page,
        &a.opt_objects,
        2,
        "Converts terminals, hangars, towers, jetways, vehicles, trees and lights. This option is always on.",
    );
    hint_while_disabled(
        hints,
        page,
        &a.opt_normals,
        3,
        "Makes walls, roofs and concrete look detailed instead of flat. Only made for buildings 15 metres or bigger. This option is always on.",
    );
    Ok(())
}

/// A hint for `control` while it is disabled. Windows sends a disabled
/// control no mouse messages, so its own hint never shows; the page under it
/// gets them instead. So the hint goes on the page, over the control's place.
/// While the control is enabled it takes the mouse itself and shows its own.
/// `id` tells the page's hints apart: give each control on a page its own.
fn hint_while_disabled(hints: &nwg::Tooltip, page: &nwg::Tab, control: &nwg::CheckBox, id: usize, text: &str) {
    use winapi::shared::windef::{POINT, RECT};
    use winapi::um::commctrl::{TTF_SUBCLASS, TTM_ADDTOOLW, TTTOOLINFOW};
    use winapi::um::winuser::{GetWindowRect, MapWindowPoints, SendMessageW};

    let (Some(tip), Some(page), Some(control)) = (hints.handle.hwnd(), page.handle.hwnd(), control.handle.hwnd()) else {
        return;
    };
    let mut text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut rect: RECT = std::mem::zeroed();
        GetWindowRect(control, &mut rect);
        MapWindowPoints(std::ptr::null_mut(), page, &mut rect as *mut RECT as *mut POINT, 2);
        let tool = TTTOOLINFOW {
            cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_SUBCLASS,
            hwnd: page,
            // The hints tell their tools apart by window and number.
            uId: id,
            rect,
            hinst: std::ptr::null_mut(),
            lpszText: text.as_mut_ptr(),
            lParam: 0,
            lpReserved: std::ptr::null_mut(),
        };
        SendMessageW(tip, TTM_ADDTOOLW, 0, &tool as *const TTTOOLINFOW as isize);
    }
}

fn checked(c: &nwg::CheckBox) -> bool {
    c.check_state() == nwg::CheckBoxState::Checked
}

fn set_checked(c: &nwg::CheckBox, on: bool) {
    c.set_check_state(if on { nwg::CheckBoxState::Checked } else { nwg::CheckBoxState::Unchecked });
}

fn open_in_explorer(path: &Path) {
    let _ = Command::new("explorer").arg(path).spawn();
}

impl App {
    fn load_settings(&self, s: &Settings) {
        self.packages.clear();
        for (row, p) in s.packages.iter().enumerate() {
            self.add_package_row(row, p, !s.unticked.contains(p));
        }
        self.out_path.set_text(&s.output);
        set_checked(&self.opt_glass_glow, s.glass_glow);
        let opacity = logic::snap_opacity(s.glass_opacity);
        self.glass_opacity.set_selection(logic::GLASS_OPACITIES.iter().position(|&p| p == opacity));
        self.glow_needs_full_opacity();
        self.max_texture.set_selection_string(&s.max_texture.to_string());
        self.normal_max.set_selection_string(&s.normal_max.to_string());
        self.sim.set_selection(Some(logic::sim_index(&s.sim)));
        self.night_lights.set_selection(Some(logic::night_index(&s.night_lights)));
        self.jetway_mode.set_selection(Some(logic::jetway_mode_index(&s.jetway_mode)));
        set_checked(&self.dark_mode, s.dark_mode);
    }

    fn settings(&self) -> Settings {
        let pick = |c: &nwg::ComboBox<String>, default: u32| {
            c.selection_string().and_then(|v| v.parse().ok()).unwrap_or(default)
        };
        let rows = self.package_rows();
        Settings {
            settings_version: 2,
            packages: rows.iter().map(|(p, _)| p.clone()).collect(),
            unticked: rows.iter().filter(|(_, on)| !on).map(|(p, _)| p.clone()).collect(),
            output: self.out_path.text().trim().to_string(),
            msfs_packages_path: std::env::var("MSFS_PACKAGES_PATH").unwrap_or_default(),
            glass_glow: checked(&self.opt_glass_glow),
            glass_opacity: self.chosen_opacity(),
            max_texture: pick(&self.max_texture, 4096),
            max_ground_texture: 4096,
            max_triangles: usize::MAX,
            keep_finest_near: true,
            normal_maps: true,
            normal_max: pick(&self.normal_max, 512),
            network: true,
            union: true,
            sim: logic::sim_value(self.sim.selection()).to_string(),
            dark_mode: checked(&self.dark_mode),
            night_lights: logic::night_value(self.night_lights.selection()).to_string(),
            jetway_mode: logic::jetway_mode_value(self.jetway_mode.selection()).to_string(),
        }
    }

    /// Append a folder to the package list, ticked or not.
    fn add_package_row(&self, row: usize, folder: &str, ticked: bool) {
        use winapi::um::commctrl::{LVIF_STATE, LVIS_STATEIMAGEMASK, LVITEMW, LVM_SETITEMSTATE};
        use winapi::um::winuser::SendMessageW;

        self.packages.insert_item(nwg::InsertListViewItem {
            index: Some(row as i32),
            column_index: 0,
            text: Some(folder.to_string()),
            image: None,
        });
        if let Some(hwnd) = self.packages.handle.hwnd() {
            // Tick box image 2 is ticked, 1 is not (the state sits in bits 12 to 15).
            // SAFETY: item is a fully initialised LVITEMW that lives through the call.
            let mut item: LVITEMW = unsafe { std::mem::zeroed() };
            item.mask = LVIF_STATE;
            item.stateMask = LVIS_STATEIMAGEMASK;
            item.state = (if ticked { 2 } else { 1 }) << 12;
            unsafe { SendMessageW(hwnd, LVM_SETITEMSTATE, row, &mut item as *mut LVITEMW as isize) };
        }
    }

    /// Whether the tick box of a package row is on.
    fn package_ticked(&self, row: usize) -> bool {
        use winapi::um::commctrl::{LVIS_STATEIMAGEMASK, LVM_GETITEMSTATE};
        use winapi::um::winuser::SendMessageW;

        let Some(hwnd) = self.packages.handle.hwnd() else { return true };
        // SAFETY: plain numbers; the answer is the item's state bits.
        let state = unsafe { SendMessageW(hwnd, LVM_GETITEMSTATE, row, LVIS_STATEIMAGEMASK as isize) } as u32;
        (state >> 12) == 2
    }

    /// Every folder in the package list with its tick, top to bottom.
    fn package_rows(&self) -> Vec<(String, bool)> {
        (0..self.packages.len())
            .filter_map(|row| Some((self.packages.item(row, 0, 1024)?.text, self.package_ticked(row))))
            .collect()
    }

    /// The chosen glass opacity, in percent.
    fn chosen_opacity(&self) -> u8 {
        self.glass_opacity.selection().and_then(|i| logic::GLASS_OPACITIES.get(i).copied()).unwrap_or(50)
    }

    /// Glowing windows only work with fully opaque glass: below 100% the box
    /// is unticked and cannot be ticked.
    fn glow_needs_full_opacity(&self) {
        let allowed = logic::glow_allowed(self.chosen_opacity());
        if !allowed {
            set_checked(&self.opt_glass_glow, false);
            // A disabled box keeps the keys it has; give them to the opacity.
            if self.opt_glass_glow.focus() {
                self.glass_opacity.set_focus();
            }
        }
        self.opt_glass_glow.set_enabled(allowed);
    }

    fn error(&self, text: &str) {
        nwg::modal_error_message(&self.window, "msfs2xp", text);
    }

    fn pick_folder(&self) -> Option<String> {
        if self.folder_dialog.run(Some(&self.window)) {
            self.folder_dialog.get_selected_item().ok().map(|p| p.to_string_lossy().to_string())
        } else {
            None
        }
    }

    fn pick_file(&self, dialog: &nwg::FileDialog) -> Option<String> {
        if dialog.run(Some(&self.window)) {
            dialog.get_selected_item().ok().map(|p| p.to_string_lossy().to_string())
        } else {
            None
        }
    }

    fn on_event(&self, evt: nwg::Event, handle: &nwg::ControlHandle) {
        use nwg::Event as E;
        match evt {
            E::OnWindowClose if handle == &self.window.handle => {
                logic::save_settings(&self.settings());
                self.kill_job();
                nwg::stop_thread_dispatch();
            }
            E::OnNotice if handle == &self.notice.handle => self.drain_messages(),
            E::OnButtonClick => self.on_click(handle),
            E::OnComboxBoxSelection if handle == &self.glass_opacity.handle => self.glow_needs_full_opacity(),
            E::OnListViewItemChanged | E::OnListViewClick if handle == &self.tex_list.handle => self.show_selected(),
            E::OnTextInput if handle == &self.filter.handle => self.refill_list(),
            _ => {}
        }
    }

    fn on_click(&self, h: &nwg::ControlHandle) {
        if h == &self.add_pkg.handle {
            if let Some(dir) = self.pick_folder() {
                let rows = self.package_rows();
                if !rows.iter().any(|(p, _)| *p == dir) {
                    self.add_package_row(rows.len(), &dir, true);
                }
            }
        } else if h == &self.remove_pkg.handle {
            if let Some(i) = self.packages.selected_item() {
                self.packages.remove_item(i);
            }
        } else if h == &self.out_browse.handle {
            if let Some(dir) = self.pick_folder() {
                self.out_path.set_text(&dir);
            }
        } else if h == &self.convert.handle {
            self.start_convert();
        } else if h == &self.cancel.handle {
            self.kill_job();
        } else if h == &self.dark_mode.handle {
            self.theme.set_dark(checked(&self.dark_mode));
            logic::save_settings(&self.settings());
        } else if h == &self.open_out.handle {
            open_in_explorer(Path::new(self.out_path.text().trim()));
        } else if h == &self.open_pack.handle {
            if let Some(dir) = self.pick_folder() {
                self.open_texture_pack(PathBuf::from(dir));
            }
        } else if h == &self.flip_v.handle {
            self.change_fix(|f| f.flip_v = !f.flip_v);
        } else if h == &self.flip_h.handle {
            self.change_fix(|f| f.flip_h = !f.flip_h);
        } else if h == &self.rotate.handle {
            self.change_fix(|f| {
                f.flip_v = !f.flip_v;
                f.flip_h = !f.flip_h;
            });
        } else if h == &self.hide.handle {
            self.change_fix(|f| f.hide = !f.hide);
        } else if h == &self.revert.handle {
            self.change_fix(|f| *f = TextureFix::default());
        } else if h == &self.open_tex_dir.handle {
            if let Some(pack) = self.state.borrow().pack.clone() {
                open_in_explorer(&pack.join("objects").join("textures"));
            }
        } else if h == &self.val_browse.handle {
            if let Some(f) = self.pick_file(&self.apt_dialog) {
                self.val_path.set_text(&f);
            }
        } else if h == &self.val_run.handle {
            let p = self.val_path.text();
            if p.trim().is_empty() {
                return self.error("Pick an apt.dat to check.");
            }
            self.val_out.clear();
            self.start_job(Job::Validate, vec!["validate".into(), p.trim().to_string()]);
        } else if h == &self.pre_browse.handle {
            if let Some(f) = self.pick_file(&self.apt_dialog) {
                self.pre_path.set_text(&f);
            }
        } else if h == &self.pre_run.handle {
            let apt = PathBuf::from(self.pre_path.text().trim());
            if !apt.is_file() {
                return self.error("Pick an apt.dat to draw.");
            }
            let html = apt.with_file_name("apt-preview.html");
            self.state.borrow_mut().preview_html = Some(html.clone());
            self.pre_out.clear();
            self.start_job(
                Job::Preview,
                vec!["preview".into(), apt.display().to_string(), "-o".into(), html.display().to_string()],
            );
        } else if h == &self.ins_browse.handle {
            if let Some(f) = self.pick_file(&self.bgl_dialog) {
                self.ins_path.set_text(&f);
            }
        } else if h == &self.ins_run.handle {
            let p = self.ins_path.text();
            if p.trim().is_empty() {
                return self.error("Pick a BGL file to inspect.");
            }
            let mut args = vec!["inspect".to_string(), p.trim().to_string()];
            let icao = self.ins_icao.text();
            if !icao.trim().is_empty() {
                args.extend(["--icao".to_string(), icao.trim().to_uppercase()]);
            }
            if checked(&self.ins_hex) {
                args.push("--hex".into());
            }
            self.ins_out.clear();
            self.start_job(Job::Inspect, args);
        } else if h == &self.ins_save.handle {
            if let Some(f) = self.pick_file(&self.save_dialog) {
                let path = if Path::new(&f).extension().is_none() { format!("{f}.txt") } else { f };
                if let Err(e) = std::fs::write(&path, self.ins_out.text()) {
                    self.error(&format!("Could not save {path}: {e}"));
                }
            }
        }
    }

    fn start_convert(&self) {
        let s = self.settings();
        if logic::ticked_packages(&s).is_empty() {
            return self.error("Add a package folder and tick it first.");
        }
        if s.output.is_empty() {
            return self.error("Choose an output folder.");
        }
        logic::save_settings(&s);
        self.log.clear();
        let args = logic::convert_args(&s);
        self.log.appendln(&format!("msfs2xp {}", args.join(" ")));
        self.start_job(Job::Convert, args);
    }

    /// Run the command line tool with `args`, streaming its output.
    fn start_job(&self, job: Job, args: Vec<String>) {
        if self.state.borrow().running.is_some() {
            return self.error("Another task is still running. Wait for it to finish, or click Cancel on the Convert tab.");
        }
        let cli = logic::cli_path();
        let mut child = match Command::new(&cli)
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return self.error(&format!("Could not start msfs2xp.exe: {e}")),
        };
        let Some(tx) = self.state.borrow().tx.clone() else { return };
        let sender = self.notice.sender();
        let pipes: Vec<Box<dyn Read + Send>> = [
            child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
            child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        .collect();
        let last_activity = Arc::new(Mutex::new(Instant::now()));
        for pipe in pipes {
            let (tx, sender) = (tx.clone(), sender);
            let activity = Arc::clone(&last_activity);
            std::thread::spawn(move || {
                for line in BufReader::new(pipe).lines() {
                    let Ok(line) = line else { break };
                    if let Ok(mut last) = activity.lock() { *last = Instant::now(); }
                    if tx.send(Msg::Line(job, line)).is_err() {
                        break;
                    }
                    sender.notice();
                }
            });
        }
        let child = Arc::new(Mutex::new(Some(child)));
        let waiter = child.clone();
        let activity = Arc::clone(&last_activity);
        std::thread::spawn(move || {
            let mut timeout_reported = false;
            loop {
                let idle = activity.lock().map(|last| last.elapsed()).unwrap_or_default();
                if idle >= JOB_IDLE_TIMEOUT && !timeout_reported {
                    if let Ok(mut guard) = waiter.lock() {
                        if let Some(process) = guard.as_mut() { let _ = process.kill(); }
                    }
                    timeout_reported = true;
                    let _ = tx.send(Msg::Line(job, format!("ERROR: no conversion output for {} minutes; stopped the stalled task. Check the last texture/model in the log and retry after repairing or excluding it.", JOB_IDLE_TIMEOUT.as_secs() / 60)));
                    sender.notice();
                }
                let status = {
                let mut guard = match waiter.lock() {
                    Ok(g) => g,
                    Err(_) => break,
                };
                match guard.as_mut().map(Child::try_wait) {
                    Some(Ok(Some(status))) => Some(status.code()),
                    Some(Ok(None)) => None,
                    _ => Some(None),
                }
            };
            if let Some(code) = status {
                // Let the output threads finish their last lines first.
                std::thread::sleep(Duration::from_millis(150));
                let _ = tx.send(Msg::Done(job, code));
                sender.notice();
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            }
        });
        {
            let mut st = self.state.borrow_mut();
            st.child = Some(child);
            st.running = Some(job);
        }
        if job == Job::Convert {
            self.progress.add_flags(nwg::ProgressBarFlags::MARQUEE);
            self.progress.set_marquee(true, 30);
        }
        self.convert.set_enabled(false);
        self.cancel.set_enabled(true);
    }

    fn kill_job(&self) {
        let child = self.state.borrow().child.clone();
        if let Some(child) = child {
            if let Ok(mut guard) = child.lock() {
                if let Some(c) = guard.as_mut() {
                    let _ = c.kill();
                }
            }
        }
    }

    fn output_for(&self, job: Job) -> &nwg::TextBox {
        match job {
            Job::Convert => &self.log,
            Job::Validate => &self.val_out,
            Job::Preview => &self.pre_out,
            Job::Inspect => &self.ins_out,
        }
    }

    fn drain_messages(&self) {
        loop {
            let msg = {
                let st = self.state.borrow();
                match st.rx.as_ref().map(Receiver::try_recv) {
                    Some(Ok(m)) => m,
                    _ => break,
                }
            };
            match msg {
                Msg::Line(job, line) => {
                    self.output_for(job).appendln(&line);
                }
                Msg::Done(job, code) => self.job_done(job, code),
                Msg::Thumb(generation, index, png) => self.add_thumbnail(generation, index, &png),
            }
        }
    }

    fn job_done(&self, job: Job, code: Option<i32>) {
        {
            let mut st = self.state.borrow_mut();
            st.running = None;
            st.child = None;
        }
        self.progress.set_marquee(false, 0);
        self.progress.remove_flags(nwg::ProgressBarFlags::MARQUEE);
        self.progress.set_pos(if code == Some(0) { 100 } else { 0 });
        self.convert.set_enabled(true);
        self.cancel.set_enabled(false);
        let result = match code {
            Some(0) => "finished".to_string(),
            Some(c) => format!("finished with errors (code {c})"),
            None => "stopped".to_string(),
        };
        match job {
            Job::Convert => self.log.appendln(&format!("Conversion {result}.")),
            Job::Preview => {
                self.pre_out.appendln(&format!("Preview {result}."));
                if code == Some(0) {
                    if let Some(html) = self.state.borrow().preview_html.clone() {
                        let _ = Command::new("cmd")
                            .args(["/C", "start", ""])
                            .arg(&html)
                            .creation_flags(CREATE_NO_WINDOW)
                            .spawn();
                    }
                }
            }
            Job::Validate => self.val_out.appendln(&format!("Check {result}.")),
            Job::Inspect => self.ins_out.appendln(&format!("Inspection {result}.")),
        }
    }

    fn open_texture_pack(&self, pack: PathBuf) {
        let textures = match logic::list_textures(&pack) {
            Ok(t) => t,
            Err(_) => {
                return self.error("That folder has no objects\\textures folder inside. Pick the airport folder this app made, for example \u{201c}OMDB Dubai International Airport (msfs2xp)\u{201d}.")
            }
        };
        let fixes = Fixes::load(&pack.join(fixes::FILE_NAME)).unwrap_or_default();
        // A fresh image list for the new pack's thumbnails.
        let mut list = nwg::ImageList::default();
        if nwg::ImageList::builder()
            .size((self.thumb as i32, self.thumb as i32))
            .initial(textures.len().max(1) as i32)
            .grow(64)
            .build(&mut list)
            .is_ok()
        {
            self.tex_list.set_image_list(Some(&list), nwg::ListViewImageListType::Normal);
            *self.thumbs.borrow_mut() = list;
        }
        let generation = {
            let mut st = self.state.borrow_mut();
            st.generation += 1;
            st.pack = Some(pack.clone());
            st.thumb_slot = vec![None; textures.len()];
            st.textures = textures.clone();
            st.fixes = fixes;
            st.generation
        };
        self.pack_label.set_text(&format!("{}  ({} textures)", pack.display(), textures.len()));
        self.refill_list();
        self.clear_details();

        // Thumbnails on a worker thread.
        let Some(tx) = self.state.borrow().tx.clone() else { return };
        let sender = self.notice.sender();
        let dir = pack.join("objects").join("textures");
        let side = self.thumb;
        std::thread::spawn(move || {
            for (i, name) in textures.iter().enumerate() {
                if let Ok(png) = logic::thumbnail_png(&dir.join(name), side) {
                    if tx.send(Msg::Thumb(generation, i, png)).is_err() {
                        return;
                    }
                }
                if i % 8 == 7 {
                    sender.notice();
                }
            }
            sender.notice();
        });
    }

    fn add_thumbnail(&self, generation: u64, index: usize, png: &[u8]) {
        if generation != self.state.borrow().generation {
            return;
        }
        let Ok(bitmap) = nwg::Bitmap::from_bin(png) else { return };
        let slot = self.thumbs.borrow().add_bitmap(&bitmap);
        let row = {
            let mut st = self.state.borrow_mut();
            if let Some(s) = st.thumb_slot.get_mut(index) {
                *s = Some(slot);
            }
            st.shown.iter().position(|&i| i == index)
        };
        if let Some(row) = row {
            self.update_row(row, index);
        }
    }

    fn row_text(&self, index: usize) -> String {
        let st = self.state.borrow();
        let name = st.textures.get(index).cloned().unwrap_or_default();
        let fix = st.fixes.get(&name);
        if fix.is_none() {
            name
        } else {
            format!("{name} *")
        }
    }

    fn update_row(&self, row: usize, index: usize) {
        let image = self.state.borrow().thumb_slot.get(index).copied().flatten();
        self.tex_list.update_item(
            row,
            nwg::InsertListViewItem {
                index: Some(row as i32),
                column_index: 0,
                text: Some(self.row_text(index)),
                image,
            },
        );
    }

    /// Rebuild the texture list from the search box.
    fn refill_list(&self) {
        let needle = self.filter.text().to_ascii_lowercase();
        let shown: Vec<usize> = {
            let st = self.state.borrow();
            st.textures
                .iter()
                .enumerate()
                .filter(|(_, n)| needle.is_empty() || n.to_ascii_lowercase().contains(&needle))
                .map(|(i, _)| i)
                .collect()
        };
        self.tex_list.set_redraw(false);
        self.tex_list.clear();
        for (row, &index) in shown.iter().enumerate() {
            let image = self.state.borrow().thumb_slot.get(index).copied().flatten();
            self.tex_list.insert_item(nwg::InsertListViewItem {
                index: Some(row as i32),
                column_index: 0,
                text: Some(self.row_text(index)),
                image,
            });
        }
        self.tex_list.set_redraw(true);
        self.state.borrow_mut().shown = shown;
    }

    fn clear_details(&self) {
        self.preview.set_bitmap(None);
        *self.preview_bitmap.borrow_mut() = None;
        self.tex_name.set_text("");
        self.tex_info.set_text("");
        self.tex_fix.set_text("Pick a texture to see it and fix it.");
    }

    /// The selected texture: (index, file name).
    fn selected(&self) -> Option<(usize, String)> {
        let row = self.tex_list.selected_item()?;
        let st = self.state.borrow();
        let index = *st.shown.get(row)?;
        Some((index, st.textures.get(index)?.clone()))
    }

    fn show_selected(&self) {
        let Some((_, name)) = self.selected() else { return };
        let Some(pack) = self.state.borrow().pack.clone() else { return };
        let path = pack.join("objects").join("textures").join(&name);
        match logic::thumbnail_png(&path, self.preview_px).ok().and_then(|png| nwg::Bitmap::from_bin(&png).ok()) {
            Some(bitmap) => {
                self.preview.set_bitmap(Some(&bitmap));
                *self.preview_bitmap.borrow_mut() = Some(bitmap);
            }
            None => self.preview.set_bitmap(None),
        }
        self.tex_name.set_text(&name);
        self.tex_info.set_text(&logic::texture_info(&path));
        let fix = self.state.borrow().fixes.get(&name);
        self.tex_fix.set_text(&logic::describe(&fix));
    }

    /// Change the selected texture's fix and apply it to the pack.
    fn change_fix(&self, edit: impl FnOnce(&mut TextureFix)) {
        let Some((index, name)) = self.selected() else {
            return self.error("Pick a texture first.");
        };
        let Some(pack) = self.state.borrow().pack.clone() else { return };
        let mut fix = self.state.borrow().fixes.get(&name);
        edit(&mut fix);
        match fixes::apply_to_pack(&pack, &name, fix) {
            Ok(objects) => {
                self.state.borrow_mut().fixes.set(&name, fix);
                let dir = pack.join("objects").join("textures");
                if let Ok(png) = logic::thumbnail_png(&dir.join(&name), self.thumb) {
                    if let Ok(bitmap) = nwg::Bitmap::from_bin(&png) {
                        let slot = self.state.borrow().thumb_slot.get(index).copied().flatten();
                        match slot {
                            Some(s) => self.thumbs.borrow().replace_bitmap(s, &bitmap),
                            None => {
                                let s = self.thumbs.borrow().add_bitmap(&bitmap);
                                if let Some(t) = self.state.borrow_mut().thumb_slot.get_mut(index) {
                                    *t = Some(s);
                                }
                            }
                        }
                    }
                }
                if let Some(row) = self.tex_list.selected_item() {
                    self.update_row(row, index);
                }
                self.tex_list.invalidate();
                self.show_selected();
                if objects > 0 {
                    let what = if fix.hide { "hidden" } else { "restored" };
                    self.tex_fix.set_text(&format!("{} ({objects} object(s) {what})", logic::describe(&fix)));
                }
            }
            Err(e) => self.error(&format!("Could not change {name}: {e}")),
        }
    }
}
