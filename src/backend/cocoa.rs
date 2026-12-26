//! Cocoa/AppKit backend (macOS; also GNUstep when emulated on linux, cfg `rungui_gnustep`).
//!
//! Pure Rust over the Objective-C runtime C API (hand-written externs, no binding crates).
//! * Messaging goes through the `send!` macro: `objc_msgSend` on macOS (plus `objc_msgSend_stret`
//!   for `NSRect` returns on x86_64), `objc_msg_lookup` on GNUstep's GCC libobjc.
//! * One runtime-defined class `RunguiTarget` (a single shared instance) is target, delegate and
//!   data source for every native object; it maps the sender back to a [`WidgetId`] through a
//!   pointer -> id table. `RunguiFlipView` is a flipped `NSView` used for every container so that
//!   all coordinates are top-left based, as the core expects.
//! * Containers: Window (flipped content view), GroupBox (NSBox + flipped content view),
//!   Tabs/Page (NSTabView + flipped page views). Layout comes from the core (absolute frames).
//! * Splitter sash: `RunguiSash`, an NSView subclass (mouseDown/Dragged/Up, cursor rects, a
//!   one point separator line). Dragging emits `SashDragged(bounds-at-press + pointer delta)`.
//!   It accepts first responder (a click or the key view loop focuses it, the handle is then
//!   filled with the focus colour) and turns arrows / Shift+arrows / Home / End into `SashKey`.
//!   Also native here: `Prop::Monospace` (NSFont), `Wrap` (text container tracking), window
//!   `Position` (`setFrameTopLeftPoint:`, flipped against the primary screen), `MinSize`
//!   (`setContentMinSize:`) and `Event::Moved` (`windowDidMove:`).
//! * GNUstep: `run` is a hand-rolled event loop with a 100 ms timeout (`-stop:` is only noticed
//!   after the next X event there), popups go through `popUpContextMenu:withEvent:forView:`.
//! * Accessibility: AppKit controls are natively accessible; `a11y_changed` pushes the core's
//!   computed names/descriptions into `accessibilityLabel`/`accessibilityHelp` of the native views.
//!   AppKit's own accessibility already covers every native control (the sash gets its role/value
//!   only through the label and help text).
//!
//! Unverifiable without macOS (checked by reading + `cargo check` for both apple-darwin targets):
//! `objc_msgSend_stret` for NSRect returns on x86_64 only (aarch64 returns the HFA in registers);
//! every message is sent through a transmute to its exact function type (no variadic casts);
//! BOOL is read as `u8` (signed char on x86_64, bool on arm64); NSInteger/NSUInteger are
//! isize/usize; timers use `kCFRunLoopCommonModes` (fire during menu tracking and modals).

#![allow(clippy::missing_safety_doc)]

use super::*;
use crate::a11y::A11yRole;
use crate::core;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering};

// ---------------------------------------------------------------- runtime bindings

type Id = *mut c_void;
type Sel = *mut c_void;
const NIL: Id = null_mut();

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct NSPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct NSSize {
    w: f64,
    h: f64,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct NSRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct NSRange {
    location: usize,
    length: usize,
}

// Layout checks (64-bit only; CGFloat == f64).
const _: () = {
    assert!(std::mem::size_of::<NSPoint>() == 16);
    assert!(std::mem::size_of::<NSSize>() == 16);
    assert!(std::mem::size_of::<NSRect>() == 32);
    assert!(std::mem::size_of::<NSRange>() == 16);
};

/// Run-loop mode names. NSDefaultRunLoopMode is `kCFRunLoopDefaultMode` on Apple platforms.
#[cfg(rungui_gnustep)]
const MODE_DEFAULT: &str = "NSDefaultRunLoopMode";
#[cfg(not(rungui_gnustep))]
const MODE_DEFAULT: &str = "kCFRunLoopDefaultMode";

unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn sel_getName(s: Sel) -> *const c_char;
    fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn class_getMethodImplementation(cls: Id, sel: Sel) -> *const c_void;
    fn class_addMethod(cls: Id, sel: Sel, imp: *const c_void, types: *const c_char) -> u8;
    fn NSRectFill(r: NSRect);
    static NSFontAttributeName: Id;
    static NSForegroundColorAttributeName: Id;
    static NSBackgroundColorAttributeName: Id;
    static NSUnderlineStyleAttributeName: Id;
    static NSStrikethroughStyleAttributeName: Id;
    static NSLinkAttributeName: Id;
    #[cfg(rungui_gnustep)]
    fn objc_msg_lookup(recv: Id, sel: Sel) -> *const c_void;
    #[cfg(not(rungui_gnustep))]
    fn objc_msgSend();
    #[cfg(all(not(rungui_gnustep), target_arch = "x86_64"))]
    fn objc_msgSend_stret();
}

#[cfg(rungui_gnustep)]
unsafe fn imp_for(recv: Id, sel: Sel) -> *const c_void {
    unsafe { objc_msg_lookup(recv, sel) }
}
#[cfg(not(rungui_gnustep))]
unsafe fn imp_for(_recv: Id, _sel: Sel) -> *const c_void {
    objc_msgSend as *const c_void
}

fn sel_c(p: *const c_char) -> Sel {
    unsafe { sel_registerName(p) }
}

macro_rules! sel {
    ($s:expr) => {
        sel_c(concat!($s, "\0").as_ptr() as *const c_char)
    };
}

/// Typed message send: `send!(RetType, receiver, "selector:", ArgType: value, ...)`.
macro_rules! send {
    ($ret:ty, $recv:expr, $sel:literal $(, $t:ty: $a:expr)* $(,)?) => {{
        let r: Id = $recv;
        let s: Sel = sel!($sel);
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel $(, $t)*) -> $ret =
                std::mem::transmute(imp_for(r, s));
            f(r, s $(, $a)*)
        }
    }};
}
/// Message returning an object.
macro_rules! idm {
    ($recv:expr, $sel:literal $(, $t:ty: $a:expr)* $(,)?) => { send!(Id, $recv, $sel $(, $t: $a)*) };
}
/// Message returning nothing.
macro_rules! vm {
    ($recv:expr, $sel:literal $(, $t:ty: $a:expr)* $(,)?) => { send!((), $recv, $sel $(, $t: $a)*) };
}
/// Message returning BOOL.
macro_rules! bm {
    ($recv:expr, $sel:literal $(, $t:ty: $a:expr)* $(,)?) => { (send!(u8, $recv, $sel $(, $t: $a)*) != 0) };
}

#[cfg(all(not(rungui_gnustep), target_arch = "x86_64"))]
fn msg_rect(recv: Id, sel: Sel) -> NSRect {
    let mut out = NSRect::default();
    if !recv.is_null() {
        unsafe {
            let f: unsafe extern "C" fn(*mut NSRect, Id, Sel) =
                std::mem::transmute(objc_msgSend_stret as *const c_void);
            f(&mut out, recv, sel);
        }
    }
    out
}
#[cfg(not(all(not(rungui_gnustep), target_arch = "x86_64")))]
fn msg_rect(recv: Id, sel: Sel) -> NSRect {
    if recv.is_null() {
        return NSRect::default();
    }
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> NSRect = std::mem::transmute(imp_for(recv, sel));
        f(recv, sel)
    }
}
macro_rules! rect_of {
    ($recv:expr, $sel:literal) => {
        msg_rect($recv, sel!($sel))
    };
}

fn cls(name: &str) -> Id {
    match CString::new(name) {
        Ok(c) => unsafe { objc_getClass(c.as_ptr()) },
        Err(_) => NIL,
    }
}
fn sel_named(name: &str) -> Sel {
    match CString::new(name) {
        Ok(c) => unsafe { sel_registerName(c.as_ptr()) },
        Err(_) => null_mut(),
    }
}
/// Autoreleased NSString from UTF-8 (interior NULs are dropped).
fn ns(s: &str) -> Id {
    let c = CString::new(s)
        .unwrap_or_else(|_| CString::new(s.replace('\0', "")).unwrap_or_default());
    idm!(cls("NSString"), "stringWithUTF8String:", *const c_char: c.as_ptr())
}
fn from_ns(s: Id) -> String {
    if s.is_null() {
        return String::new();
    }
    let p = send!(*const c_char, s, "UTF8String");
    if p.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}
fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect { x, y, w, h }
}
fn rect_from(r: Rect) -> NSRect {
    rect(r.x as f64, r.y as f64, r.w.max(0) as f64, r.h.max(0) as f64)
}
fn release(o: Id) {
    if !o.is_null() {
        vm!(o, "release");
    }
}
fn autorelease(o: Id) {
    if !o.is_null() {
        idm!(o, "autorelease");
    }
}
fn responds(o: Id, s: &str) -> bool {
    !o.is_null() && bm!(o, "respondsToSelector:", Sel: sel_named(s))
}
fn alloc_init(class: &str) -> Id {
    idm!(idm!(cls(class), "alloc"), "init")
}
fn view_new(class: &str, f: NSRect) -> Id {
    idm!(idm!(cls(class), "alloc"), "initWithFrame:", NSRect: f)
}
fn flip_view() -> Id {
    view_new("RunguiFlipView", NSRect::default())
}
fn b(v: bool) -> u8 {
    v as u8
}

// ---------------------------------------------------------------- state

#[derive(Copy, Clone)]
struct Entry {
    kind: Kind,
    /// Main native object (NSWindow, NSView, NSMenu, NSMenuItem).
    obj: Id,
    /// Container view that receives children (Window, GroupBox, Page).
    cont: Id,
    /// Inner object (NSTextView, NSTableView, spin text field, NSTabViewItem, Menu's NSMenuItem).
    aux: Id,
    aux2: Id,
}

impl Entry {
    /// The underlying AppKit control view (inner view for scroll/composite wrappers).
    fn control_view(&self) -> Id {
        match self.kind {
            Kind::TextArea
            | Kind::RichText
            | Kind::ListBox
            | Kind::SpinBox
            | Kind::Table
            | Kind::Tree => self.aux,
            _ => self.obj,
        }
    }
}

/// Model of an NSOutlineView: items are retained NSNumbers holding the core's node id.
#[derive(Default)]
struct TreeModel {
    nodes: Vec<TNode>,
    roots: Vec<usize>,
    by_id: HashMap<u64, usize>,
}
impl TreeModel {
    fn node(&self, key: u64) -> Option<&TNode> {
        self.nodes.get(*self.by_id.get(&key)?)
    }
    fn node_mut(&mut self, key: u64) -> Option<&mut TNode> {
        let idx = *self.by_id.get(&key)?;
        self.nodes.get_mut(idx)
    }
}
struct TNode {
    text: String,
    expanded: bool,
    has_children: bool,
    children: Vec<usize>,
    obj: Id,
}

#[derive(Default)]
struct State {
    rows: HashMap<WidgetId, Vec<Vec<String>>>,
    /// Virtual tables: widget -> virtual row count (cells fetched on demand from `core::virtual_table_cell`).
    virtual_rows: HashMap<WidgetId, usize>,
    /// Canvas display lists keyed by widget id.
    canvas_cmds: HashMap<WidgetId, Vec<DrawCmd>>,
    trees: HashMap<WidgetId, TreeModel>,
    ents: HashMap<WidgetId, Entry>,
    /// native pointer -> widget
    rev: HashMap<usize, WidgetId>,
    items: HashMap<WidgetId, Vec<String>>,
    range: HashMap<WidgetId, (f64, f64, f64)>,
    imgsz: HashMap<WidgetId, Size>,
    readonly: HashSet<WidgetId>,
    disabled: HashSet<WidgetId>,
    /// window -> its NSMenu bar
    menubars: HashMap<WidgetId, Id>,
    /// menubar -> built-in Edit menu item (removed when the app defines its own "Edit" menu)
    std_edit: HashMap<WidgetId, Id>,
    shown: HashSet<WidgetId>,
    timers: HashMap<u64, Id>,
    trev: HashMap<usize, u64>,
    /// sash -> orientation (Horizontal splitter = vertical sash that moves along x)
    sash_orient: HashMap<WidgetId, Orientation>,
    /// active sash drag: (sash, pointer coordinate at press along the drag axis, sash position at press)
    drag: Option<(WidgetId, f64, i32)>,
    /// windows the app positioned explicitly: not centered on first show
    placed: HashSet<WidgetId>,
    /// GNUstep: the content view of the last page removed from a tab view (key: the NSTabView).
    /// GNUstep's NSTabView still points at it after the removal and messages it when the next page
    /// is added, so it must outlive that (see `Kind::Page` in `create` and `destroy`).
    stale_page_views: HashMap<usize, Id>,
    /// GNUstep only: windows made non-resizable by pinning their min and max size together
    /// (its `setStyleMask:` raises on a live window), and the minimum size each was given.
    fixed: HashSet<WidgetId>,
    min_size: HashMap<WidgetId, NSSize>,
    /// ListBox/Table widgets in multi-select mode.
    multi: HashSet<WidgetId>,
    /// Windows inside `run_modal`, innermost last.
    modal: Vec<WidgetId>,
    target: Id,
    tclass: Id,
    app: Id,
    app_name: String,
}
impl Default for Entry {
    fn default() -> Self {
        Entry {
            kind: Kind::Spacer,
            obj: NIL,
            cont: NIL,
            aux: NIL,
            aux2: NIL,
        }
    }
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State { target: NIL, tclass: NIL, app: NIL, ..Default::default() });
    static QUIET: Cell<u32> = const { Cell::new(0) };
}
static TARGET: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
/// GNUstep only: set by `quit` to leave the hand-rolled event loop in `run`.
#[cfg(rungui_gnustep)]
static QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn st<R>(f: impl FnOnce(&mut State) -> R) -> R {
    S.with(|s| f(&mut s.borrow_mut()))
}
fn ent(id: WidgetId) -> Option<Entry> {
    st(|s| s.ents.get(&id).copied())
}
fn lookup(p: Id) -> Option<(WidgetId, Entry)> {
    if p.is_null() {
        return None;
    }
    st(|s| {
        let id = *s.rev.get(&(p as usize))?;
        Some((id, *s.ents.get(&id)?))
    })
}
/// While alive, native notifications caused by our own property changes are ignored (rule 2).
struct Quiet;
impl Quiet {
    fn new() -> Quiet {
        QUIET.with(|q| q.set(q.get() + 1));
        Quiet
    }
}
impl Drop for Quiet {
    fn drop(&mut self) {
        QUIET.with(|q| q.set(q.get().saturating_sub(1)));
    }
}
fn quiet() -> bool {
    QUIET.try_with(|q| q.get() > 0).unwrap_or(true)
}
/// Run a native callback body: not while we are mutating natives ourselves, never unwinding.
fn guarded(f: impl FnOnce()) {
    if quiet() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(f));
}

// ---------------------------------------------------------------- the target class

extern "C" fn on_wake(_t: Id, _c: Sel, _a: Id) {
    let _ = catch_unwind(core::drain_posted);
}

extern "C" fn on_quit_item(_t: Id, _c: Sel, _a: Id) {
    let _ = catch_unwind(<Cocoa as Backend>::quit);
}

extern "C" fn on_timer(_t: Id, _c: Sel, timer: Id) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(tok) = st(|s| s.trev.get(&(timer as usize)).copied()) {
            core::timer_fired(tok);
        }
    }));
}

fn parse_spin(text: &str, id: WidgetId) -> Option<f64> {
    let v: f64 = text.trim().parse().ok()?;
    if !v.is_finite() {
        return None;
    }
    let (lo, hi, _) = st(|s| s.range.get(&id).copied()).unwrap_or((0.0, 100.0, 1.0));
    let lo = if lo.is_finite() { lo } else { 0.0 };
    let hi = if hi.is_finite() { hi.max(lo) } else { lo };
    Some(v.clamp(lo, hi))
}

fn set_spin(e: &Entry, v: f64) {
    let _q = Quiet::new();
    vm!(e.aux2, "setDoubleValue:", f64: v);
    vm!(e.aux, "setStringValue:", Id: ns(&format!("{v}")));
}

extern "C" fn on_action(_t: Id, _c: Sel, sender: Id) {
    guarded(|| {
        let Some((id, e)) = lookup(sender) else {
            return;
        };
        match e.kind {
            Kind::Button | Kind::MenuItem => core::event(id, Event::Click),
            Kind::CheckBox | Kind::RadioButton => {
                let on = send!(isize, sender, "state") == 1;
                core::event(id, Event::Toggled(on));
            }
            Kind::CheckMenuItem => {
                let on = send!(isize, sender, "state") != 1;
                {
                    let _q = Quiet::new();
                    vm!(sender, "setState:", isize: on as isize);
                }
                core::event(id, Event::Toggled(on));
            }
            Kind::Slider => {
                let mut v = send!(f64, sender, "doubleValue");
                let (lo, _hi, step) =
                    st(|s| s.range.get(&id).copied()).unwrap_or((0.0, 100.0, 0.0));
                if step > 0.0 {
                    let snapped = lo + ((v - lo) / step).round() * step;
                    if snapped != v {
                        v = snapped;
                        let _q = Quiet::new();
                        vm!(sender, "setDoubleValue:", f64: v);
                    }
                }
                core::event(id, Event::Value(v));
            }
            Kind::ComboBox => {
                let i = send!(isize, sender, "indexOfSelectedItem");
                core::event(id, Event::Selected((i >= 0).then_some(i as usize)));
            }
            Kind::Calendar => {
                if let Some(d) = date_from_ns(idm!(sender, "dateValue")) {
                    core::event(id, Event::DateChanged(d));
                }
            }
            Kind::SpinBox => {
                let v = if sender == e.aux2 {
                    send!(f64, sender, "doubleValue")
                } else {
                    match parse_spin(&from_ns(idm!(sender, "stringValue")), id) {
                        Some(v) => v,
                        None => {
                            let cur = send!(f64, e.aux2, "doubleValue");
                            set_spin(&e, cur);
                            return;
                        }
                    }
                };
                set_spin(&e, v);
                core::event(id, Event::Value(v));
            }
            _ => {}
        }
    });
}

/// A proleptic Gregorian calendar in the user's time zone (autoreleased).
fn gregorian() -> Id {
    let c = idm!(idm!(cls("NSCalendar"), "alloc"), "initWithCalendarIdentifier:", Id: ns("gregorian"));
    autorelease(c);
    c
}

/// Noon of `d` as an NSDate (noon keeps daylight-saving shifts from changing the day).
fn date_to_ns(d: &Date) -> Id {
    let comps = alloc_init("NSDateComponents");
    autorelease(comps);
    vm!(comps, "setYear:", isize: d.year as isize);
    vm!(comps, "setMonth:", isize: d.month as isize);
    vm!(comps, "setDay:", isize: d.day as isize);
    vm!(comps, "setHour:", isize: 12);
    idm!(gregorian(), "dateFromComponents:", Id: comps)
}

/// The calendar day of an NSDate (year, month and day units: 4 | 8 | 16).
fn date_from_ns(date: Id) -> Option<Date> {
    if date.is_null() {
        return None;
    }
    let comps = idm!(gregorian(), "components:fromDate:", usize: 28, Id: date);
    if comps.is_null() {
        return None;
    }
    Date::new(
        send!(isize, comps, "year") as i32,
        send!(isize, comps, "month") as u32,
        send!(isize, comps, "day") as u32,
    )
}

/// `NSNotFound`.
const NOT_FOUND: usize = isize::MAX as usize;

/// The indices in an NSIndexSet, ascending.
fn index_set_to_vec(set: Id) -> Vec<usize> {
    let mut rows = vec![];
    if set.is_null() {
        return rows;
    }
    let mut i = send!(usize, set, "firstIndex");
    while i != NOT_FOUND {
        rows.push(i);
        i = send!(usize, set, "indexGreaterThanIndex:", usize: i);
    }
    rows
}

/// Table double click.
extern "C" fn on_double(_t: Id, _c: Sel, sender: Id) {
    guarded(|| {
        let Some((id, e)) = lookup(sender) else {
            return;
        };
        let row = send!(isize, sender, "clickedRow");
        if row < 0 {
            return;
        }
        match e.kind {
            Kind::ListBox | Kind::Table => core::event(id, Event::Activated(row as usize)),
            Kind::Tree => {
                if let Some(n) = outline_item_node(sender, row) {
                    core::event(id, Event::TreeActivated(n));
                }
            }
            _ => {}
        }
    });
}

fn note_object(note: Id) -> Id {
    idm!(note, "object")
}

/// controlTextDidChange: (NSTextField) and textDidChange: (NSTextView)
extern "C" fn on_text_changed(_t: Id, _c: Sel, note: Id) {
    guarded(|| {
        let o = note_object(note);
        let Some((id, e)) = lookup(o) else { return };
        match e.kind {
            Kind::TextInput | Kind::PasswordInput => {
                core::event(id, Event::Text(from_ns(idm!(o, "stringValue"))))
            }
            Kind::TextArea => core::event(id, Event::Text(from_ns(idm!(o, "string")))),
            _ => {}
        }
    });
}

/// `control:textView:doCommandBySelector:` of a text field: Return becomes `Event::Submit`.
extern "C" fn on_do_command(_t: Id, _c: Sel, control: Id, _tv: Id, command: Sel) -> u8 {
    let mut handled = 0;
    guarded(|| {
        if command.is_null() {
            return;
        }
        let raw = unsafe { sel_getName(command) };
        if raw.is_null() {
            return;
        }
        let name = unsafe { CStr::from_ptr(raw) };
        if name.to_bytes() != b"insertNewline:" {
            return;
        }
        if let Some((id, e)) = lookup(control) {
            if matches!(e.kind, Kind::TextInput | Kind::PasswordInput) {
                core::event(id, Event::Submit);
                handled = 1;
            }
        }
    });
    handled
}

extern "C" fn on_begin_edit(_t: Id, _c: Sel, note: Id) {
    guarded(|| {
        if let Some((id, _)) = lookup(note_object(note)) {
            core::event(id, Event::Focus(true));
        }
    });
}

extern "C" fn on_end_edit(_t: Id, _c: Sel, note: Id) {
    guarded(|| {
        let o = note_object(note);
        let Some((id, e)) = lookup(o) else { return };
        if e.kind == Kind::SpinBox && o == e.aux {
            if let Some(v) = parse_spin(&from_ns(idm!(o, "stringValue")), id) {
                if v != send!(f64, e.aux2, "doubleValue") {
                    set_spin(&e, v);
                    core::event(id, Event::Value(v));
                }
            }
        }
        core::event(id, Event::Focus(false));
    });
}

extern "C" fn on_should_close(_t: Id, _c: Sel, win: Id) -> u8 {
    guarded(|| {
        if let Some((id, _)) = lookup(win) {
            core::close_requested(id);
        }
    });
    0
}

fn client_size(e: &Entry) -> NSSize {
    let r = rect_of!(e.cont, "frame");
    NSSize { w: r.w, h: r.h }
}

extern "C" fn on_resized(_t: Id, _c: Sel, note: Id) {
    guarded(|| {
        let Some((id, e)) = lookup(note_object(note)) else {
            return;
        };
        let s = client_size(&e);
        core::event(
            id,
            Event::Resized {
                w: s.w.round() as i32,
                h: s.h.round() as i32,
            },
        );
        // the whole content area is stale after a resize (see `set_bounds`)
        if !e.cont.is_null() {
            vm!(e.cont, "setNeedsDisplay:", u8: 1);
        }
    });
}

fn install_menubar(win: WidgetId) {
    if let Some(m) = st(|s| s.menubars.get(&win).copied()) {
        let app = st(|s| s.app);
        vm!(app, "setMainMenu:", Id: m);
    }
}

extern "C" fn on_moved(_t: Id, _c: Sel, note: Id) {
    guarded(|| {
        let win = note_object(note);
        let Some((id, e)) = lookup(win) else { return };
        if e.kind != Kind::Window {
            return;
        }
        let f = rect_of!(win, "frame");
        // Cocoa screen coordinates are bottom-left based; the API reports the outer top-left.
        let y = primary_screen_height() - (f.y + f.h);
        core::event(
            id,
            Event::Moved {
                x: f.x.round() as i32,
                y: y.round() as i32,
            },
        );
    });
}

/// Height of the primary screen (the one holding the menu bar, origin of the screen coordinates).
fn primary_screen_height() -> f64 {
    let screens = idm!(cls("NSScreen"), "screens");
    if screens.is_null() || send!(usize, screens, "count") == 0 {
        return 0.0;
    }
    rect_of!(idm!(screens, "objectAtIndex:", usize: 0), "frame").h
}

extern "C" fn on_became_key(_t: Id, _c: Sel, note: Id) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some((id, _)) = lookup(note_object(note)) {
            install_menubar(id);
            if !quiet() {
                core::event(id, Event::Focus(true));
            }
        }
    }));
}

extern "C" fn on_tab_selected(_t: Id, _c: Sel, tv: Id, item: Id) {
    guarded(|| {
        let Some((id, _)) = lookup(tv) else { return };
        let i = send!(isize, tv, "indexOfTabViewItem:", Id: item);
        if i >= 0 {
            core::event(id, Event::Selected(Some(i as usize)));
        }
    });
}

extern "C" fn tv_rows(_t: Id, _c: Sel, tv: Id) -> isize {
    catch_unwind(AssertUnwindSafe(|| {
        let Some((id, e)) = lookup(tv) else { return 0 };
        st(|s| match e.kind {
            Kind::Table => s
                .virtual_rows
                .get(&id)
                .copied()
                .unwrap_or_else(|| s.rows.get(&id).map_or(0, |r| r.len())),
            _ => s.items.get(&id).map_or(0, |r| r.len()),
        }) as isize
    }))
    .unwrap_or(0)
}

fn column_index(col: Id) -> usize {
    from_ns(idm!(col, "identifier")).parse().unwrap_or(0)
}

extern "C" fn tv_value(_t: Id, _c: Sel, tv: Id, col: Id, row: isize) -> Id {
    catch_unwind(AssertUnwindSafe(|| {
        let Some((id, e)) = lookup(tv) else {
            return ns("");
        };
        let row = row.max(0) as usize;
        let col_idx = column_index(col);
        if e.kind == Kind::Table && st(|s| s.virtual_rows.contains_key(&id)) {
            return ns(&core::virtual_table_cell(id, row, col_idx));
        }
        let text = st(|s| match e.kind {
            Kind::Table => s
                .rows
                .get(&id)
                .and_then(|r| r.get(row))
                .and_then(|r| r.get(col_idx))
                .cloned(),
            _ => s.items.get(&id).and_then(|v| v.get(row)).cloned(),
        });
        ns(&text.unwrap_or_default())
    }))
    .unwrap_or_else(|_| ns(""))
}

extern "C" fn tv_column_clicked(_t: Id, _c: Sel, tv: Id, col: Id) {
    guarded(|| {
        if let Some((id, e)) = lookup(tv) {
            if e.kind == Kind::Table {
                core::event(id, Event::ColumnClicked(column_index(col)));
            }
        }
    });
}

fn tree_node_of(item: Id) -> u64 {
    send!(u64, item, "unsignedLongLongValue")
}

extern "C" fn ov_count(_t: Id, _c: Sel, ov: Id, item: Id) -> isize {
    catch_unwind(AssertUnwindSafe(|| {
        let Some((id, _)) = lookup(ov) else { return 0 };
        let key = (!item.is_null()).then(|| tree_node_of(item));
        st(|s| {
            let Some(m) = s.trees.get(&id) else { return 0 };
            match key {
                None => m.roots.len(),
                Some(k) => m.node(k).map_or(0, |n| n.children.len()),
            }
        }) as isize
    }))
    .unwrap_or(0)
}

extern "C" fn ov_child(_t: Id, _c: Sel, ov: Id, index: isize, item: Id) -> Id {
    catch_unwind(AssertUnwindSafe(|| {
        let Some((id, _)) = lookup(ov) else {
            return NIL;
        };
        let key = (!item.is_null()).then(|| tree_node_of(item));
        st(|s| {
            let m = s.trees.get(&id)?;
            let list = match key {
                None => &m.roots,
                Some(k) => &m.node(k)?.children,
            };
            Some(m.nodes.get(*list.get(index.max(0) as usize)?)?.obj)
        })
        .unwrap_or(NIL)
    }))
    .unwrap_or(NIL)
}

extern "C" fn ov_expandable(_t: Id, _c: Sel, ov: Id, item: Id) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        let Some((id, _)) = lookup(ov) else { return 0 };
        let k = tree_node_of(item);
        st(|s| {
            s.trees
                .get(&id)
                .and_then(|m| m.node(k))
                .is_some_and(|n| n.has_children)
        }) as u8
    }))
    .unwrap_or(0)
}

extern "C" fn ov_value(_t: Id, _c: Sel, ov: Id, _col: Id, item: Id) -> Id {
    catch_unwind(AssertUnwindSafe(|| {
        let Some((id, _)) = lookup(ov) else {
            return ns("");
        };
        let k = tree_node_of(item);
        let t = st(|s| s.trees.get(&id).and_then(|m| m.node(k)).map(|n| n.text.clone()));
        ns(&t.unwrap_or_default())
    }))
    .unwrap_or_else(|_| ns(""))
}

fn ov_expansion(note: Id, open: bool) {
    guarded(|| {
        let Some((id, _)) = lookup(note_object(note)) else {
            return;
        };
        let info = idm!(note, "userInfo");
        let item = idm!(info, "objectForKey:", Id: ns("NSObject"));
        if item.is_null() {
            return;
        }
        let node = tree_node_of(item);
        // Deferred: the core may rebuild the whole tree in response, which must not happen
        // inside AppKit's expansion bookkeeping.
        core::post(move || core::event(id, Event::TreeExpanded(node, open)));
        st(|s| {
            if let Some(n) = s.trees.get_mut(&id).and_then(|m| m.node_mut(node)) {
                n.expanded = open;
            }
        });
    });
}
extern "C" fn ov_did_expand(_t: Id, _c: Sel, note: Id) {
    ov_expansion(note, true);
}
extern "C" fn ov_did_collapse(_t: Id, _c: Sel, note: Id) {
    ov_expansion(note, false);
}

fn outline_item_node(ov: Id, row: isize) -> Option<u64> {
    if row < 0 {
        return None;
    }
    let item = idm!(ov, "itemAtRow:", isize: row);
    (!item.is_null()).then(|| tree_node_of(item))
}

extern "C" fn ov_selection(_t: Id, _c: Sel, note: Id) {
    guarded(|| {
        let o = note_object(note);
        let Some((id, _)) = lookup(o) else { return };
        let row = send!(isize, o, "selectedRow");
        core::event(id, Event::TreeSelected(outline_item_node(o, row)));
    });
}

/// NSApplication subclass hook: `-sendEvent:` sees every right click.
extern "C" fn app_send_event(this: Id, cmd: Sel, ev: Id) {
    unsafe {
        let sup = class_getMethodImplementation(cls("NSApplication"), cmd);
        if !sup.is_null() {
            let f: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(sup);
            f(this, cmd, ev);
        }
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if ev.is_null() || quiet() {
            return;
        }
        let ty = send!(usize, ev, "type");
        let flags = send!(usize, ev, "modifierFlags");
        // Escape without command, control or option goes to the window's `on_cancel`
        if ty == NSEVENT_KEY_DOWN && flags & MOD_NON_SHIFT == 0 {
            let chars = from_ns(idm!(ev, "charactersIgnoringModifiers"));
            if chars == "\u{1b}" {
                if let Some((wid, _)) = lookup(idm!(ev, "window")) {
                    core::event(wid, Event::Cancel);
                }
            }
            return;
        }
        // NSRightMouseDown; control-click is the Mac way to right click.
        if !(ty == NSEVENT_RIGHT_MOUSE_DOWN || (ty == NSEVENT_LEFT_MOUSE_DOWN && flags & MOD_CONTROL != 0)) {
            return;
        }
        let win = idm!(ev, "window");
        let Some((wid, we)) = lookup(win) else { return };
        let loc = send!(NSPoint, ev, "locationInWindow");
        let h = client_size(&we).h;
        let mut v = idm!(we.cont, "hitTest:", NSPoint: loc);
        let mut target = wid;
        while !v.is_null() {
            if let Some((id, _)) = lookup(v) {
                target = id;
                break;
            }
            v = idm!(v, "superview");
        }
        core::event(
            target,
            Event::ContextMenu {
                x: loc.x.round() as i32,
                y: (h - loc.y).round() as i32,
            },
        );
    }));
}

extern "C" fn tv_selection(_t: Id, _c: Sel, note: Id) {
    guarded(|| {
        let o = note_object(note);
        let Some((id, _)) = lookup(o) else { return };
        if st(|s| s.multi.contains(&id)) {
            let rows = index_set_to_vec(idm!(o, "selectedRowIndexes"));
            core::event(id, Event::Selection(rows));
            return;
        }
        let row = send!(isize, o, "selectedRow");
        core::event(id, Event::Selected((row >= 0).then_some(row as usize)));
    });
}

extern "C" fn is_flipped(_t: Id, _c: Sel) -> u8 {
    1
}

/// NSApplication delegate hook: GNUstep treats command-line paths as files to open and shows an
/// "Alert / No information" panel when the delegate does not claim them. The app handles its own
/// arguments, so claim them and do nothing.
#[cfg(rungui_gnustep)]
extern "C" fn app_open_file(_t: Id, _c: Sel, _app: Id, _file: Id) -> u8 {
    1
}

// ---- RunguiSash: the Splitter drag handle (NSView subclass)

fn sash_axis(id: WidgetId) -> Orientation {
    st(|s| s.sash_orient.get(&id).copied()).unwrap_or_default()
}
/// Pointer coordinate along the sash's drag axis, in window coordinates but oriented like the
/// (flipped) parent: x grows right, y grows down.
fn sash_pointer(ev: Id, o: Orientation) -> f64 {
    let p = send!(NSPoint, ev, "locationInWindow");
    match o {
        Orientation::Horizontal => p.x,
        Orientation::Vertical => -p.y,
    }
}

extern "C" fn sash_mouse_down(this: Id, _c: Sel, ev: Id) {
    guarded(|| {
        let Some((id, _)) = lookup(this) else { return };
        if st(|s| s.disabled.contains(&id)) {
            return;
        }
        let o = sash_axis(id);
        let f = rect_of!(this, "frame");
        let start = match o {
            Orientation::Horizontal => f.x,
            Orientation::Vertical => f.y,
        };
        let ptr = sash_pointer(ev, o);
        st(|s| s.drag = Some((id, ptr, start.round() as i32)));
        // a click focuses the sash so the arrow keys work right after
        let w = idm!(this, "window");
        if !w.is_null() {
            vm!(w, "makeFirstResponder:", Id: this);
        }
    });
}

fn sash_has_focus(this: Id) -> bool {
    let w = idm!(this, "window");
    !w.is_null() && idm!(w, "firstResponder") == this
}

extern "C" fn sash_focus_changed(this: Id, _c: Sel) -> u8 {
    // the focus indicator comes or goes; the redraw happens after the window has updated its first responder
    let _ = catch_unwind(AssertUnwindSafe(|| vm!(this, "setNeedsDisplay:", u8: 1)));
    1
}

/// Arrow keys along the sash's axis (Shift = large step), Home and End; any other key goes on up the
/// responder chain (Tab moves the key view, shortcuts reach the menus).
extern "C" fn sash_key_down(this: Id, _c: Sel, ev: Id) {
    let key = catch_unwind(AssertUnwindSafe(|| {
        let (id, _) = lookup(this)?;
        if ev.is_null() || st(|s| s.disabled.contains(&id)) {
            return None;
        }
        let flags = send!(usize, ev, "modifierFlags");
        // Control, Option, Command: not ours
        if flags & MOD_NON_SHIFT != 0 {
            return None;
        }
        let big = flags & MOD_SHIFT != 0;
        let chars = from_ns(idm!(ev, "charactersIgnoringModifiers"));
        // NSUp/Down/Left/RightArrowFunctionKey, NSHomeFunctionKey, NSEndFunctionKey
        let (prev, next) = match sash_axis(id) {
            Orientation::Horizontal => ('\u{F702}', '\u{F703}'),
            Orientation::Vertical => ('\u{F700}', '\u{F701}'),
        };
        let c = chars.chars().next()?;
        let key = match c {
            c if c == prev => {
                if big {
                    SashKey::PrevLarge
                } else {
                    SashKey::Prev
                }
            }
            c if c == next => {
                if big {
                    SashKey::NextLarge
                } else {
                    SashKey::Next
                }
            }
            '\u{F729}' => SashKey::Min,
            '\u{F72B}' => SashKey::Max,
            _ => return None,
        };
        Some((id, key))
    }))
    .ok()
    .flatten();
    match key {
        Some((id, key)) => guarded(|| core::event(id, Event::SashKey(key))),
        None => {
            let next = idm!(this, "nextResponder");
            if !next.is_null() {
                vm!(next, "keyDown:", Id: ev);
            }
        }
    }
}

extern "C" fn sash_mouse_dragged(this: Id, _c: Sel, ev: Id) {
    guarded(|| {
        let Some((id, _)) = lookup(this) else { return };
        let Some((did, p0, pos0)) = st(|s| s.drag) else {
            return;
        };
        if did != id {
            return;
        }
        let delta = sash_pointer(ev, sash_axis(id)) - p0;
        core::event(
            id,
            Event::SashDragged(pos0.saturating_add(delta.round() as i32)),
        );
    });
}

extern "C" fn sash_mouse_up(_t: Id, _c: Sel, _ev: Id) {
    let _ = catch_unwind(AssertUnwindSafe(|| st(|s| s.drag = None)));
}

extern "C" fn sash_reset_cursor_rects(this: Id, _c: Sel) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let Some((id, _)) = lookup(this) else { return };
        let c = match sash_axis(id) {
            Orientation::Horizontal => idm!(cls("NSCursor"), "resizeLeftRightCursor"),
            Orientation::Vertical => idm!(cls("NSCursor"), "resizeUpDownCursor"),
        };
        if !c.is_null() {
            vm!(this, "addCursorRect:cursor:", NSRect: rect_of!(this, "bounds"), Id: c);
        }
    }));
}

extern "C" fn sash_draw(this: Id, _c: Sel, _dirty: NSRect) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let b = rect_of!(this, "bounds");
        let Some((id, _)) = lookup(this) else { return };
        // keyboard focus: the whole handle in the system's focus colour
        if sash_has_focus(this) {
            let focus = idm!(cls("NSColor"), "keyboardFocusIndicatorColor");
            if !focus.is_null() {
                vm!(focus, "set");
                unsafe { NSRectFill(b) };
            }
        }
        // A one point separator line centred in the handle.
        let line = match sash_axis(id) {
            Orientation::Horizontal => rect(b.x + (b.w / 2.0).floor(), b.y, 1.0, b.h),
            Orientation::Vertical => rect(b.x, b.y + (b.h / 2.0).floor(), b.w, 1.0),
        };
        let color = idm!(cls("NSColor"), "gridColor");
        if !color.is_null() {
            vm!(color, "set");
            unsafe { NSRectFill(line) };
        }
    }));
}

extern "C" fn yes(_t: Id, _c: Sel, _a: Id) -> u8 {
    1
}
extern "C" fn no_flag(_t: Id, _c: Sel) -> u8 {
    0
}
extern "C" fn yes_flag(_t: Id, _c: Sel) -> u8 {
    1
}

fn define_classes() -> Result<(Id, Id)> {
    unsafe {
        let nsobject = cls("NSObject");
        let nsview = cls("NSView");
        if nsobject.is_null() || nsview.is_null() {
            return Err(Error::Backend(
                "Objective-C classes NSObject/NSView not found".into(),
            ));
        }
        // A second init() in the same process reuses the classes registered by the first.
        let known = cls("RunguiTarget");
        if !known.is_null() && !cls("RunguiFlipView").is_null() && !cls("RunguiSash").is_null() {
            return Ok((known, alloc_init_class(known)));
        }
        let flip = objc_allocateClassPair(nsview, c"RunguiFlipView".as_ptr(), 0);
        let t = objc_allocateClassPair(nsobject, c"RunguiTarget".as_ptr(), 0);
        if flip.is_null() || t.is_null() {
            return Err(Error::Backend("cannot define Objective-C classes".into()));
        }
        let add = |c: Id, s: &str, f: *const c_void, ty: &CStr| {
            class_addMethod(c, sel_named(s), f, ty.as_ptr());
        };
        add(flip, "isFlipped", is_flipped as *const c_void, c"c@:");
        objc_registerClassPair(flip);
        let sash = objc_allocateClassPair(nsview, c"RunguiSash".as_ptr(), 0);
        if !sash.is_null() {
            let sash_methods: &[(&str, *const c_void, &CStr)] = &[
                ("mouseDown:", sash_mouse_down as *const c_void, c"v@:@"),
                (
                    "mouseDragged:",
                    sash_mouse_dragged as *const c_void,
                    c"v@:@",
                ),
                ("mouseUp:", sash_mouse_up as *const c_void, c"v@:@"),
                (
                    "resetCursorRects",
                    sash_reset_cursor_rects as *const c_void,
                    c"v@:",
                ),
                (
                    "drawRect:",
                    sash_draw as *const c_void,
                    c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}",
                ),
                ("acceptsFirstMouse:", yes as *const c_void, c"c@:@"),
                ("mouseDownCanMoveWindow", no_flag as *const c_void, c"c@:"),
                ("acceptsFirstResponder", yes_flag as *const c_void, c"c@:"),
                (
                    "becomeFirstResponder",
                    sash_focus_changed as *const c_void,
                    c"c@:",
                ),
                (
                    "resignFirstResponder",
                    sash_focus_changed as *const c_void,
                    c"c@:",
                ),
                ("keyDown:", sash_key_down as *const c_void, c"v@:@"),
            ];
            for (sel, imp, ty) in sash_methods {
                add(sash, sel, *imp, ty);
            }

            objc_registerClassPair(sash);
        }
        let canvas = objc_allocateClassPair(nsview, c"RunguiCanvas".as_ptr(), 0);
        if !canvas.is_null() {
            let canvas_methods: &[(&str, *const c_void, &CStr)] = &[
                ("isFlipped", is_flipped as *const c_void, c"c@:"),
                ("acceptsFirstResponder", yes_flag as *const c_void, c"c@:"),
                (
                    "drawRect:",
                    canvas_draw as *const c_void,
                    c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}",
                ),
                ("mouseDown:", canvas_left_down as *const c_void, c"v@:@"),
                ("mouseUp:", canvas_left_up as *const c_void, c"v@:@"),
                (
                    "rightMouseDown:",
                    canvas_right_down as *const c_void,
                    c"v@:@",
                ),
                ("rightMouseUp:", canvas_right_up as *const c_void, c"v@:@"),
                (
                    "otherMouseDown:",
                    canvas_other_down as *const c_void,
                    c"v@:@",
                ),
                ("otherMouseUp:", canvas_other_up as *const c_void, c"v@:@"),
                ("mouseMoved:", canvas_mouse_move as *const c_void, c"v@:@"),
                ("mouseDragged:", canvas_mouse_move as *const c_void, c"v@:@"),
            ];
            for (sel, imp, ty) in canvas_methods {
                add(canvas, sel, *imp, ty);
            }
            objc_registerClassPair(canvas);
        }

        // the shared target, delegate and data source of every native object
        let target_methods: &[(&str, *const c_void, &CStr)] = &[
            ("runguiWake:", on_wake as *const c_void, c"v@:@"),
            ("runguiQuit:", on_quit_item as *const c_void, c"v@:@"),
            ("runguiTimer:", on_timer as *const c_void, c"v@:@"),
            ("runguiAction:", on_action as *const c_void, c"v@:@"),
            ("runguiDouble:", on_double as *const c_void, c"v@:@"),
            (
                "controlTextDidChange:",
                on_text_changed as *const c_void,
                c"v@:@",
            ),
            ("textDidChange:", on_text_changed as *const c_void, c"v@:@"),
            (
                "controlTextDidBeginEditing:",
                on_begin_edit as *const c_void,
                c"v@:@",
            ),
            (
                "textDidBeginEditing:",
                on_begin_edit as *const c_void,
                c"v@:@",
            ),
            (
                "control:textView:doCommandBySelector:",
                on_do_command as *const c_void,
                c"c@:@@:",
            ),
            (
                "controlTextDidEndEditing:",
                on_end_edit as *const c_void,
                c"v@:@",
            ),
            ("textDidEndEditing:", on_end_edit as *const c_void, c"v@:@"),
            (
                "windowShouldClose:",
                on_should_close as *const c_void,
                c"c@:@",
            ),
            ("windowDidResize:", on_resized as *const c_void, c"v@:@"),
            ("windowDidMove:", on_moved as *const c_void, c"v@:@"),
            (
                "windowDidBecomeKey:",
                on_became_key as *const c_void,
                c"v@:@",
            ),
            (
                "tabView:didSelectTabViewItem:",
                on_tab_selected as *const c_void,
                c"v@:@@",
            ),
            (
                "numberOfRowsInTableView:",
                tv_rows as *const c_void,
                c"q@:@",
            ),
            (
                "tableView:objectValueForTableColumn:row:",
                tv_value as *const c_void,
                c"@@:@@q",
            ),
            (
                "tableViewSelectionDidChange:",
                tv_selection as *const c_void,
                c"v@:@",
            ),
            (
                "tableView:didClickTableColumn:",
                tv_column_clicked as *const c_void,
                c"v@:@@",
            ),
            (
                "outlineView:numberOfChildrenOfItem:",
                ov_count as *const c_void,
                c"q@:@@",
            ),
            (
                "outlineView:child:ofItem:",
                ov_child as *const c_void,
                c"@@:@q@",
            ),
            (
                "outlineView:isItemExpandable:",
                ov_expandable as *const c_void,
                c"c@:@@",
            ),
            (
                "outlineView:objectValueForTableColumn:byItem:",
                ov_value as *const c_void,
                c"@@:@@@",
            ),
            #[cfg(rungui_gnustep)]
            (
                "application:openFile:",
                app_open_file as *const c_void,
                c"c@:@@",
            ),
            (
                "outlineViewItemDidExpand:",
                ov_did_expand as *const c_void,
                c"v@:@",
            ),
            (
                "outlineViewItemDidCollapse:",
                ov_did_collapse as *const c_void,
                c"v@:@",
            ),
            (
                "outlineViewSelectionDidChange:",
                ov_selection as *const c_void,
                c"v@:@",
            ),
            (
                "textView:clickedOnLink:atIndex:",
                on_link_clicked as *const c_void,
                c"c@:@@Q",
            ),
        ];
        for (sel, imp, ty) in target_methods {
            add(t, sel, *imp, ty);
        }
        objc_registerClassPair(t);
        let app_cls = objc_allocateClassPair(cls("NSApplication"), c"RunguiApp".as_ptr(), 0);
        if !app_cls.is_null() {
            add(
                app_cls,
                "sendEvent:",
                app_send_event as *const c_void,
                c"v@:@",
            );
            objc_registerClassPair(app_cls);
        }
        Ok((t, alloc_init_class(t)))
    }
}
fn alloc_init_class(c: Id) -> Id {
    idm!(idm!(c, "alloc"), "init")
}

// ---------------------------------------------------------------- menus & accelerators

/// "Unbounded" extent for text containers and scroll content (what AppKit itself uses).
const HUGE_EXTENT: f64 = 1e7;
/// Width of the stepper beside a spin box's text field, in points.
const STEPPER_WIDTH: f64 = 19.0;
/// `NSAlertFirstButtonReturn`: the return value of `runModal` for the first button; later buttons add one each.
const ALERT_FIRST_BUTTON: isize = 1000;

const MOD_SHIFT: usize = 1 << 17;
const MOD_CONTROL: usize = 1 << 18;
const MOD_OPTION: usize = 1 << 19;
const MOD_COMMAND: usize = 1 << 20;
const MOD_NON_SHIFT: usize = MOD_CONTROL | MOD_OPTION | MOD_COMMAND;

const NSEVENT_LEFT_MOUSE_DOWN: usize = 1;
const NSEVENT_RIGHT_MOUSE_DOWN: usize = 3;
const NSEVENT_KEY_DOWN: usize = 10;
const NSEVENT_APP_DEFINED: usize = 15;

/// Post a dummy `NSApplicationDefined` event so AppKit wakes up and notices `stop:` / `stopModal`.
fn post_wakeup_event(app: Id) {
    let ev = idm!(
        cls("NSEvent"),
        "otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:",
        usize: NSEVENT_APP_DEFINED,
        NSPoint: NSPoint::default(),
        usize: 0,
        f64: 0.0,
        isize: 0,
        Id: NIL,
        i16: 0,
        isize: 0,
        isize: 0
    );
    if !ev.is_null() {
        vm!(app, "postEvent:atStart:", Id: ev, u8: 1);
    }
}

#[cfg(rungui_gnustep)]
fn gnustep_pump_once(app: Id, allow: impl Fn(Id) -> bool) {
    let pool = alloc_init("NSAutoreleasePool");
    let until = idm!(cls("NSDate"), "dateWithTimeIntervalSinceNow:", f64: 0.1);
    let ev = idm!(app, "nextEventMatchingMask:untilDate:inMode:dequeue:", usize: usize::MAX, Id: until, Id: ns(MODE_DEFAULT), u8: 1);
    if !ev.is_null() {
        if allow(ev) {
            vm!(app, "sendEvent:", Id: ev);
        }
        vm!(app, "updateWindows");
    }
    release(pool);
}

/// Select a single row of an `NSTableView`/`NSOutlineView` and scroll it into view, or clear.
fn select_table_row(tv: Id, row: Option<usize>) {
    match row {
        Some(r) => {
            let set = idm!(cls("NSIndexSet"), "indexSetWithIndex:", usize: r);
            vm!(tv, "selectRowIndexes:byExtendingSelection:", Id: set, u8: 0);
            vm!(tv, "scrollRowToVisible:", isize: r as isize);
        }
        None => vm!(tv, "deselectAll:", Id: NIL),
    }
}

fn key_equivalent(a: &Accel) -> Option<(String, usize)> {
    let mut mask = 0;
    if a.ctrl {
        mask |= MOD_COMMAND;
    }
    if a.shift {
        mask |= MOD_SHIFT;
    }
    if a.alt {
        mask |= MOD_OPTION;
    }
    let fk = |c: u32| char::from_u32(c).map(String::from);
    let key = match a.key.as_str() {
        "ENTER" | "RETURN" => "\r".to_string(),
        "ESC" | "ESCAPE" => "\u{1b}".to_string(),
        "DEL" | "DELETE" => fk(0xF728)?,
        "BACKSPACE" => "\u{8}".to_string(),
        "TAB" => "\t".to_string(),
        "SPACE" => " ".to_string(),
        "LEFT" => fk(0xF702)?,
        "RIGHT" => fk(0xF703)?,
        "UP" => fk(0xF700)?,
        "DOWN" => fk(0xF701)?,
        "HOME" => fk(0xF729)?,
        "END" => fk(0xF72B)?,
        "PAGEUP" => fk(0xF72C)?,
        "PAGEDOWN" => fk(0xF72D)?,
        k if k.len() > 1 && k.starts_with('F') => {
            let n = k[1..].parse::<u32>().ok().filter(|n| (1..=12).contains(n))?;
            fk(0xF704 + n - 1)?
        }
        // GNUstep matches the shifted character (`G`); AppKit takes `g` plus the Shift mask.
        #[cfg(rungui_gnustep)]
        k if k.chars().count() == 1 && a.shift => k.to_uppercase(),
        k if k.chars().count() == 1 => k.to_lowercase(),
        _ => return None,
    };
    Some((key, mask))
}

fn new_menu(title: &str) -> Id {
    let m = idm!(idm!(cls("NSMenu"), "alloc"), "initWithTitle:", Id: ns(title));
    vm!(m, "setAutoenablesItems:", u8: 0);
    m
}

fn new_item(title: &str, action: Sel, key: &str) -> Id {
    idm!(idm!(cls("NSMenuItem"), "alloc"), "initWithTitle:action:keyEquivalent:", Id: ns(title), Sel: action, Id: ns(key))
}

/// Standard application menu (Quit) as a menu bar item.
fn app_menu_item(target: Id, name: &str) -> Id {
    let item = alloc_init("NSMenuItem");
    vm!(item, "setTitle:", Id: ns(name));
    let menu = new_menu(name);
    let q = new_item(&format!("Quit {name}"), sel!("runguiQuit:"), "q");
    vm!(q, "setTarget:", Id: target);
    vm!(menu, "addItem:", Id: q);
    release(q);
    vm!(item, "setSubmenu:", Id: menu);
    release(menu);
    item
}

/// Standard Edit menu: first-responder (nil target) actions make copy/paste work in text fields.
fn edit_menu_item() -> Id {
    let item = alloc_init("NSMenuItem");
    let menu = new_menu("Edit");
    for (title, action, key, mask) in [
        ("Undo", "undo:", "z", MOD_COMMAND),
        ("Redo", "redo:", "z", MOD_COMMAND | MOD_SHIFT),
        ("", "", "", 0),
        ("Cut", "cut:", "x", MOD_COMMAND),
        ("Copy", "copy:", "c", MOD_COMMAND),
        ("Paste", "paste:", "v", MOD_COMMAND),
        ("Select All", "selectAll:", "a", MOD_COMMAND),
    ] {
        if title.is_empty() {
            let it = idm!(cls("NSMenuItem"), "separatorItem");
            vm!(menu, "addItem:", Id: it);
        } else {
            let it = new_item(title, sel_named(action), key);
            vm!(it, "setKeyEquivalentModifierMask:", usize: mask);
            vm!(it, "setEnabled:", u8: 1);
            vm!(menu, "addItem:", Id: it);
            release(it);
        }
    }
    vm!(item, "setSubmenu:", Id: menu);
    release(menu);
    item
}

fn new_menubar(target: Id, name: &str, with_edit: bool) -> (Id, Id) {
    let bar = new_menu("");
    let app = app_menu_item(target, name);
    vm!(bar, "addItem:", Id: app);
    release(app);
    let mut edit = NIL;
    if with_edit {
        edit = edit_menu_item();
        vm!(bar, "addItem:", Id: edit);
        release(edit); // the bar keeps it alive; pointer stays valid until removed
    }
    (bar, edit)
}

// ---------------------------------------------------------------- backend

pub struct Cocoa;

/// The `NSAccessibilityRole` for a role the app set on a widget of this `kind`; `None` keeps AppKit's.
fn ax_role(kind: Kind, role: A11yRole) -> Option<&'static str> {
    use A11yRole as R;
    Some(match role {
        R::Pane | R::Group | R::TabPanel | R::Canvas => "AXGroup",
        R::Label => "AXStaticText",
        R::Link => "AXLink",
        R::Image => "AXImage",
        R::Button => "AXButton",
        R::CheckBox => "AXCheckBox",
        R::RadioButton => "AXRadioButton",
        // (a password field differs from a text field in its subrole only)
        R::TextInput | R::PasswordInput => "AXTextField",
        R::MultilineTextInput | R::Document => "AXTextArea",
        R::ComboBox => "AXPopUpButton",
        // our list box is a one-column NSTableView, whose children only make sense in a table
        R::ListBox if kind == Kind::ListBox => "AXTable",
        R::ListBox => "AXList",
        R::Slider => "AXSlider",
        // the SpinBox's role lands on its text field; its stepper is an element of its own
        R::SpinButton if kind == Kind::SpinBox => "AXTextField",
        R::SpinButton => "AXIncrementor",
        R::ProgressBar => "AXProgressIndicator",
        R::TabList => "AXTabGroup",
        R::MenuBar => "AXMenuBar",
        R::Menu => "AXMenu",
        R::MenuItem | R::MenuItemCheckBox => "AXMenuItem",
        R::Table => "AXTable",
        R::Tree => "AXOutline",
        R::Splitter => "AXSplitter",
        R::Window | R::Calendar => return None,
    })
}

fn is_view_kind(k: Kind) -> bool {
    !matches!(
        k,
        Kind::Window
            | Kind::Page
            | Kind::MenuBar
            | Kind::Menu
            | Kind::MenuItem
            | Kind::CheckMenuItem
            | Kind::MenuSeparator
            | Kind::PopupMenu
    )
}

fn set_target_action(ctl: Id, target: Id, action: Sel) {
    vm!(ctl, "setTarget:", Id: target);
    vm!(ctl, "setAction:", Sel: action);
}

fn label_field(editable: bool, secure: bool) -> Id {
    let f = view_new(
        if secure {
            "NSSecureTextField"
        } else {
            "NSTextField"
        },
        rect(0.0, 0.0, 100.0, 22.0),
    );
    if !editable {
        vm!(f, "setEditable:", u8: 0);
        vm!(f, "setSelectable:", u8: 0);
        vm!(f, "setBezeled:", u8: 0);
        vm!(f, "setBordered:", u8: 0);
        vm!(f, "setDrawsBackground:", u8: 0);
    }
    f
}

fn cell_size(v: Id) -> Size {
    let cell = idm!(v, "cell");
    if cell.is_null() {
        return Size::default();
    }
    let s = send!(NSSize, cell, "cellSize");
    Size::new(s.w.ceil() as i32, s.h.ceil() as i32)
}

impl Backend for Cocoa {
    fn init(app_name: &str) -> Result<()> {
        if cls("NSApplication").is_null() {
            return Err(Error::Backend("AppKit not available".into()));
        }
        // Lives for the whole process: holds autoreleased setup-time objects.
        let _pool = alloc_init("NSAutoreleasePool");
        let (tclass, target) = define_classes()?;
        let app_cls = cls("RunguiApp");
        let app = idm!(
            if app_cls.is_null() {
                cls("NSApplication")
            } else {
                app_cls
            },
            "sharedApplication"
        );
        if app.is_null() {
            return Err(Error::Backend("NSApplication unavailable".into()));
        }
        if responds(app, "setActivationPolicy:") {
            send!(u8, app, "setActivationPolicy:", isize: 0);
        }
        let pinfo = idm!(cls("NSProcessInfo"), "processInfo");
        if responds(pinfo, "setProcessName:") {
            vm!(pinfo, "setProcessName:", Id: ns(app_name));
        }
        let (bar, _) = new_menubar(target, app_name, true);
        vm!(app, "setMainMenu:", Id: bar);
        release(bar);
        #[cfg(rungui_gnustep)]
        vm!(app, "setDelegate:", Id: target);
        TARGET.store(target, Ordering::SeqCst);
        st(|s| {
            s.target = target;
            s.tclass = tclass;
            s.app = app;
            s.app_name = app_name.to_string();
        });
        Ok(())
    }

    fn run() {
        let app = st(|s| s.app);
        if app.is_null() {
            return;
        }
        vm!(app, "activateIgnoringOtherApps:", u8: 1);
        #[cfg(not(rungui_gnustep))]
        vm!(app, "run");
        // GNUstep's NSApp -stop: is only noticed after the next X event (a posted dummy event
        // does not wake its wait), so run our own loop with a short timeout instead.
        #[cfg(rungui_gnustep)]
        {
            QUIT.store(false, Ordering::SeqCst);
            vm!(app, "finishLaunching");
            while !QUIT.load(Ordering::SeqCst) {
                gnustep_pump_once(app, |_| true);
            }
        }
    }

    fn today() -> Option<Date> {
        date_from_ns(idm!(cls("NSDate"), "date"))
    }

    fn run_modal(window: WidgetId, parent: Option<WidgetId>) {
        let _ = catch_unwind(AssertUnwindSafe(|| run_modal_impl(window, parent)));
    }

    fn quit() {
        let app = st(|s| s.app);
        if app.is_null() {
            return;
        }
        #[cfg(rungui_gnustep)]
        QUIT.store(true, Ordering::SeqCst);
        if let Some(w) = st(|s| s.modal.first().copied()) {
            stop_modal(w); // the modal loop ends first, then `stop:` ends `run`
        }
        vm!(app, "stop:", Id: NIL);
        // `stop:` is only noticed after an event: post a dummy application-defined one.
        post_wakeup_event(app);
    }

    fn wake() {
        let t = TARGET.load(Ordering::SeqCst);
        if t.is_null() {
            return;
        }
        // May run on any thread: give it its own autorelease pool.
        let pool = alloc_init("NSAutoreleasePool");
        let modes = {
            let a = [
                ns(MODE_DEFAULT),
                ns("NSModalPanelRunLoopMode"),
                ns("NSEventTrackingRunLoopMode"),
            ];
            idm!(cls("NSArray"), "arrayWithObjects:count:", *const Id: a.as_ptr(), usize: a.len())
        };
        vm!(t, "performSelectorOnMainThread:withObject:waitUntilDone:modes:", Sel: sel!("runguiWake:"), Id: NIL, u8: 0, Id: modes);
        if !pool.is_null() {
            vm!(pool, "drain");
        }
    }

    fn timer_start(token: u64, millis: u32, repeat: bool) -> Result<()> {
        Self::timer_stop(token);
        let target = st(|s| s.target);
        let t = idm!(
            cls("NSTimer"),
            "scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:",
            f64: millis as f64 / 1000.0,
            Id: target,
            Sel: sel!("runguiTimer:"),
            Id: NIL,
            u8: b(repeat)
        );
        if t.is_null() {
            return Err(Error::Backend("NSTimer creation failed".into()));
        }
        // Make it fire while menus/modals/live resizes run too. On Apple platforms the common-modes
        // pseudo mode covers default + event tracking + modal panel; GNUstep lacks it.
        #[cfg(not(rungui_gnustep))]
        {
            let rl = idm!(cls("NSRunLoop"), "currentRunLoop");
            vm!(rl, "addTimer:forMode:", Id: t, Id: ns("kCFRunLoopCommonModes")); // == NSRunLoopCommonModes
        }
        // GNUstep has no common-modes pseudo mode, and a timer added to the tracking and modal
        // modes it never runs our loop in is only dropped when invalidated once the loop runs in
        // them: thousands would pile up. Its timers therefore pause during menus and dialogs.
        idm!(t, "retain");
        st(|s| {
            s.trev.insert(t as usize, token);
            s.timers.insert(token, t);
        });
        Ok(())
    }

    fn timer_stop(token: u64) {
        if let Some(t) = st(|s| {
            let t = s.timers.remove(&token)?;
            s.trev.remove(&(t as usize));
            Some(t)
        }) {
            vm!(t, "invalidate");
            autorelease(t);
        }
    }

    fn create(id: WidgetId, kind: Kind, parent: Option<WidgetId>) -> Result<()> {
        let _q = Quiet::new();
        let (target, name) = st(|s| (s.target, s.app_name.clone()));
        if target.is_null() {
            return Err(Error::NotInitialized);
        }
        let pe = match parent {
            Some(p) => Some(ent(p).ok_or(Error::InvalidHandle)?),
            None => None,
        };
        let pview = pe
            .map(|e| if e.cont.is_null() { e.obj } else { e.cont })
            .unwrap_or(NIL);
        if kind != Kind::Window && kind != Kind::PopupMenu && pe.is_none() {
            return Err(Error::InvalidHandle);
        }
        let act = sel!("runguiAction:");
        let mut e = Entry {
            kind,
            ..Default::default()
        };
        let mk = Make {
            id,
            kind,
            target,
            act,
            name: &name,
            pview,
            pe,
            parent,
        };
        match kind {
            Kind::Window => make_window(&mk, &mut e)?,
            Kind::Label => e.obj = label_field(false, false),
            Kind::Sash => make_sash(&mut e)?,
            Kind::TextInput | Kind::PasswordInput => make_text_field(&mk, &mut e)?,
            Kind::Button => make_button(&mk, &mut e)?,
            Kind::CheckBox | Kind::RadioButton => make_check(&mk, &mut e)?,
            Kind::TextArea => make_text_area(&mk, &mut e)?,
            Kind::RichText => make_rich_text(&mk, &mut e)?,
            Kind::Canvas => make_canvas(&mut e)?,
            Kind::ComboBox => make_combo(&mk, &mut e)?,
            Kind::ListBox => make_list(&mk, &mut e)?,
            Kind::Table | Kind::Tree => make_table_or_tree(&mk, &mut e)?,
            Kind::Calendar => make_calendar(&mk, &mut e)?,
            Kind::PopupMenu => make_popup_menu(&mut e)?,
            Kind::Slider => make_slider(&mk, &mut e)?,
            Kind::ProgressBar => make_progress(&mut e)?,
            Kind::SpinBox => make_spin(&mk, &mut e)?,
            Kind::Tabs => make_tabs(&mk, &mut e)?,
            Kind::Page => make_page(&mk, &mut e)?,
            Kind::GroupBox => make_group(&mut e)?,
            Kind::Image => make_image(&mut e)?,
            Kind::MenuBar => make_menu_bar(&mk, &mut e)?,
            Kind::Menu => make_menu(&mk, &mut e)?,
            Kind::MenuItem | Kind::CheckMenuItem => make_menu_item(&mk, &mut e)?,
            Kind::MenuSeparator => make_separator(&mk, &mut e)?,
            _ => return Err(Error::Unsupported),
        }
        if e.obj.is_null() {
            return Err(Error::Backend(format!("cannot create native {kind:?}")));
        }
        if is_view_kind(kind) {
            if pview.is_null() {
                release(e.obj);
                return Err(Error::InvalidHandle);
            }
            vm!(pview, "addSubview:", Id: e.obj);
            release(e.obj); // the superview owns it now
        }
        st(|s| {
            s.rev.insert(e.obj as usize, id);
            for p in [e.aux, e.aux2] {
                if !p.is_null() && !matches!(kind, Kind::MenuBar | Kind::RadioButton) {
                    s.rev.insert(p as usize, id);
                }
            }
            if kind == Kind::Window {
                // Window delegate notifications carry the window itself.
            }
            s.ents.insert(id, e);
        });
        Ok(())
    }

    fn destroy(id: WidgetId) {
        let _q = Quiet::new();
        let Some(e) = st(|s| {
            let e = s.ents.remove(&id)?;
            for p in [e.obj, e.aux, e.aux2] {
                s.rev.remove(&(p as usize));
            }
            s.items.remove(&id);
            s.rows.remove(&id);
            s.virtual_rows.remove(&id);
            s.canvas_cmds.remove(&id);
            s.range.remove(&id);
            s.imgsz.remove(&id);
            s.readonly.remove(&id);
            s.disabled.remove(&id);
            s.shown.remove(&id);
            s.placed.remove(&id);
            s.fixed.remove(&id);
            s.min_size.remove(&id);
            s.sash_orient.remove(&id);
            s.multi.remove(&id);
            if s.drag.is_some_and(|d| d.0 == id) {
                s.drag = None;
            }
            s.std_edit.remove(&id);
            Some(e)
        }) else {
            return;
        };
        match e.kind {
            Kind::Window => {
                stop_modal(id);
                st(|s| s.menubars.remove(&id));
                vm!(e.obj, "setDelegate:", Id: NIL);
                vm!(e.obj, "orderOut:", Id: NIL);
                vm!(e.obj, "close");
                autorelease(e.obj);
            }
            Kind::PopupMenu => autorelease(e.obj),
            Kind::MenuBar => {
                let app = st(|s| {
                    s.menubars.retain(|_, m| *m != e.obj);
                    s.app
                });
                if idm!(app, "mainMenu") == e.obj {
                    vm!(app, "setMainMenu:", Id: NIL);
                }
                autorelease(e.obj);
            }
            Kind::Menu => {
                let m = idm!(e.aux, "menu");
                if !m.is_null() {
                    vm!(m, "removeItem:", Id: e.aux);
                }
            }
            Kind::MenuItem | Kind::CheckMenuItem | Kind::MenuSeparator => {
                let m = idm!(e.obj, "menu");
                if !m.is_null() {
                    vm!(m, "removeItem:", Id: e.obj);
                }
            }
            Kind::Page => {
                let tv = idm!(e.aux, "tabView");
                if !tv.is_null() {
                    // GNUstep keeps a dangling pointer to the view of the last page it loses
                    #[cfg(rungui_gnustep)]
                    idm!(e.obj, "retain");
                    vm!(tv, "removeTabViewItem:", Id: e.aux);
                    #[cfg(rungui_gnustep)]
                    if send!(isize, tv, "numberOfTabViewItems") == 0 {
                        release_stale_page_view(tv);
                        st(|s| s.stale_page_views.insert(tv as usize, e.obj));
                    } else {
                        release(e.obj);
                    }
                }
            }
            _ => {
                if kind_has_delegate(e.kind) {
                    for o in [e.obj, e.aux] {
                        if !o.is_null() && responds(o, "setDelegate:") {
                            vm!(o, "setDelegate:", Id: NIL);
                        }
                    }
                    // (GNUstep raises when a table without columns reloads: the data source
                    // is a process-lifetime object that answers 0 rows for a dead id anyway)
                    if matches!(e.kind, Kind::ListBox | Kind::Table | Kind::Tree)
                        && send!(isize, e.aux, "numberOfColumns") > 0
                    {
                        vm!(e.aux, "setDataSource:", Id: NIL);
                    }
                    if e.kind == Kind::Tree {
                        if let Some(m) = st(|s| s.trees.remove(&id)) {
                            m.nodes.iter().for_each(|n| autorelease(n.obj));
                        }
                    }
                }
                if e.kind == Kind::Tabs {
                    release_stale_page_view(e.obj);
                }
                if e.kind == Kind::RadioButton {
                    vm!(e.obj, "setTarget:", Id: NIL); // the button does not retain its target
                    release(e.aux);
                }
                autorelease(idm!(e.obj, "retain"));
                vm!(e.obj, "removeFromSuperview");
            }
        }
    }

    #[allow(unreachable_patterns)]
    fn set(id: WidgetId, prop: &Prop) {
        let _q = Quiet::new();
        let Some(e) = ent(id) else { return };
        match prop {
            Prop::Text(t) => set_text(id, &e, t),
            Prop::Tooltip(t) => prop_tooltip(&e, t),
            Prop::Placeholder(t) => prop_placeholder(&e, t),
            Prop::Enabled(en) => set_enabled(id, &e, *en),
            Prop::Visible(v) => set_visible(id, &e, *v),
            Prop::Checked(c) => prop_checked(&e, *c),
            Prop::Value(v) => prop_value(&e, *v),
            Prop::Range { min, max, step } => prop_range(id, &e, *min, *max, *step),
            Prop::Items(items) => set_items(id, &e, items),
            Prop::Selected(sel) => prop_selected(&e, *sel),
            Prop::MultiSelect(on) => prop_multi_select(id, &e, *on),
            Prop::Selection(rows) => prop_selection(&e, rows),
            Prop::Date(d) if e.kind == Kind::Calendar => {
                vm!(e.obj, "setDateValue:", Id: date_to_ns(d))
            }
            Prop::Bounds(r) => set_bounds(&e, id, *r),
            Prop::Image(img) => set_image(id, &e, *img),
            Prop::Accel(a) => prop_accel(&e, a),
            Prop::ReadOnly(ro) => prop_read_only(id, &e, *ro),
            Prop::Indeterminate(ind) => prop_indeterminate(&e, *ind),
            Prop::Resizable(r) => prop_resizable(id, &e, *r),
            Prop::Columns(cols) => set_columns(&e, cols),
            Prop::Rows(rows) => prop_rows(id, &e, rows),
            Prop::VirtualRows(n) => prop_virtual_rows(id, &e, *n),
            Prop::Cell { row, col, text } => prop_cell(id, &e, *row, *col, text),
            Prop::SortIndicator(si) => set_sort_indicator(&e, *si),
            Prop::TreeRows(rows) => set_tree_rows(id, &e, rows),
            Prop::TreeSelected(n) => prop_tree_selected(id, &e, *n),
            Prop::Orientation(o) => prop_orientation(id, &e, *o),
            Prop::Monospace(m) => set_monospace(&e, *m),
            Prop::Wrap(w) => prop_wrap(&e, *w),
            Prop::Canvas(cmds) => prop_canvas(id, &e, cmds),
            Prop::RichSpans(spans) => prop_rich_spans(&e, spans),
            Prop::RichAppend(spans) => prop_rich_append(&e, spans),
            Prop::ScrollToTop => prop_scroll_rich(&e, false),
            Prop::ScrollToEnd => prop_scroll_rich(&e, true),
            Prop::Position { x, y } => prop_position(id, &e, *x, *y),
            Prop::MinSize(sz) => prop_min_size(id, &e, *sz),
            Prop::Focus => prop_focus(&e),
            _ => {}
        }
    }

    fn preferred_size(id: WidgetId) -> Size {
        let Some(e) = ent(id) else {
            return Size::default();
        };
        match e.kind {
            Kind::Label | Kind::CheckBox | Kind::RadioButton | Kind::ComboBox => {
                let s = cell_size(e.obj);
                let min_h = if e.kind == Kind::ComboBox { 26 } else { 17 };
                Size::new(s.w.max(8), s.h.max(min_h))
            }
            Kind::Button => {
                let s = if responds(e.obj, "fittingSize") {
                    let f = send!(NSSize, e.obj, "fittingSize");
                    Size::new(f.w.ceil() as i32, f.h.ceil() as i32)
                } else {
                    let c = cell_size(e.obj);
                    Size::new(c.w + 16, c.h + 4)
                };
                Size::new(s.w.max(48), s.h.max(24))
            }
            Kind::TextInput | Kind::PasswordInput => Size::new(160, cell_size(e.obj).h.max(22)),
            Kind::SpinBox => Size::new(90, cell_size(e.aux).h.max(22)),
            Kind::TextArea => Size::new(200, 100),
            Kind::RichText => Size::new(260, 140),
            Kind::Canvas => Size::new(200, 150),
            Kind::ListBox => Size::new(160, 100),
            Kind::Table => Size::new(300, 150),
            Kind::Tree => Size::new(200, 200),
            Kind::Calendar => {
                let f = if responds(e.obj, "fittingSize") {
                    send!(NSSize, e.obj, "fittingSize")
                } else {
                    NSSize::default()
                };
                Size::new((f.w.ceil() as i32).max(139), (f.h.ceil() as i32).max(148))
            }
            Kind::Slider => Size::new(150, cell_size(e.obj).h.clamp(16, 40)),
            Kind::ProgressBar => Size::new(150, 20),
            Kind::Image => st(|s| s.imgsz.get(&id).copied()).unwrap_or(Size::new(32, 32)),
            _ => Size::default(),
        }
    }

    fn chrome(id: WidgetId) -> Size {
        let _q = Quiet::new();
        let Some(e) = ent(id) else {
            return Size::default();
        };
        // Measure: give the container a known frame and see how big its client area becomes.
        let (probe_w, probe_h) = (300.0, 300.0);
        match e.kind {
            Kind::GroupBox | Kind::Tabs => {
                let old = rect_of!(e.obj, "frame");
                vm!(e.obj, "setFrame:", NSRect: rect(old.x, old.y, probe_w, probe_h));
                let c = if e.kind == Kind::Tabs {
                    rect_of!(e.obj, "contentRect")
                } else {
                    rect_of!(e.cont, "frame")
                };
                vm!(e.obj, "setFrame:", NSRect: old);
                Size::new(
                    (probe_w - c.w).round().max(0.0) as i32,
                    (probe_h - c.h).round().max(0.0) as i32,
                )
            }
            _ => Size::default(),
        }
    }

    fn native_handle(id: WidgetId) -> Option<NativeHandle> {
        ent(id).map(|e| NativeHandle::Cocoa(e.obj as usize))
    }

    fn message_box(_parent: Option<WidgetId>, spec: &MessageSpec) -> Answer {
        let alert = alloc_init("NSAlert");
        if alert.is_null() {
            return Answer::Cancel;
        }
        vm!(alert, "setMessageText:", Id: ns(&spec.title));
        vm!(alert, "setInformativeText:", Id: ns(&spec.text));
        let style = match spec.kind {
            MessageKind::Info | MessageKind::Question => 1usize,
            MessageKind::Warning => 0,
            MessageKind::Error => 2,
        };
        vm!(alert, "setAlertStyle:", usize: style);
        let answers: &[(&str, Answer)] = match spec.buttons {
            Buttons::Ok => &[("OK", Answer::Ok)],
            Buttons::OkCancel => &[("OK", Answer::Ok), ("Cancel", Answer::Cancel)],
            Buttons::YesNo => &[("Yes", Answer::Yes), ("No", Answer::No)],
            Buttons::YesNoCancel => &[
                ("Yes", Answer::Yes),
                ("No", Answer::No),
                ("Cancel", Answer::Cancel),
            ],
        };
        for (title, _) in answers {
            idm!(alert, "addButtonWithTitle:", Id: ns(title));
        }
        let r = send!(isize, alert, "runModal");
        release(alert);
        // first button + index; legacy GNUstep: 1 = first, 0 = second, -1 = third.
        let idx = if r >= ALERT_FIRST_BUTTON {
            (r - ALERT_FIRST_BUTTON) as usize
        } else {
            match r {
                1 => 0,
                0 => 1,
                _ => 2,
            }
        };
        answers.get(idx).map_or(Answer::Cancel, |a| a.1)
    }

    fn file_dialog(_parent: Option<WidgetId>, spec: &FileSpec) -> Vec<String> {
        let save = spec.mode == FileMode::Save;
        let panel = if save {
            idm!(cls("NSSavePanel"), "savePanel")
        } else {
            idm!(cls("NSOpenPanel"), "openPanel")
        };
        if panel.is_null() {
            return vec![];
        }
        if !spec.title.is_empty() {
            vm!(panel, "setTitle:", Id: ns(&spec.title));
        }
        if !save {
            let folder = spec.mode == FileMode::PickFolder;
            vm!(panel, "setCanChooseFiles:", u8: b(!folder));
            vm!(panel, "setCanChooseDirectories:", u8: b(folder));
            vm!(panel, "setAllowsMultipleSelection:", u8: b(spec.mode == FileMode::OpenMany));
        }
        let exts: Vec<Id> = spec
            .filters
            .iter()
            .flat_map(|(_, e)| e.iter())
            .map(|e| ns(e.trim_start_matches("*.").trim_start_matches('.')))
            .collect();
        // `allowedFileTypes` is deprecated since macOS 12 (UTType replacement) but still honoured.
        if !exts.is_empty()
            && spec.mode != FileMode::PickFolder
            && responds(panel, "setAllowedFileTypes:")
        {
            let arr = idm!(cls("NSArray"), "arrayWithObjects:count:", *const Id: exts.as_ptr(), usize: exts.len());
            vm!(panel, "setAllowedFileTypes:", Id: arr);
        }
        if let Some(dir) = &spec.initial_dir {
            let url = idm!(cls("NSURL"), "fileURLWithPath:", Id: ns(dir));
            vm!(panel, "setDirectoryURL:", Id: url);
        }
        if let (Some(name), true) = (&spec.initial_name, save) {
            vm!(panel, "setNameFieldStringValue:", Id: ns(name));
        }
        let r = send!(isize, panel, "runModal");
        if r != 1 {
            return vec![];
        }
        let path_of = |url: Id| from_ns(idm!(url, "path"));
        if save {
            let url = idm!(panel, "URL");
            return if url.is_null() {
                vec![]
            } else {
                vec![path_of(url)]
            };
        }
        let urls = idm!(panel, "URLs");
        let n = send!(usize, urls, "count");
        (0..n)
            .map(|i| path_of(idm!(urls, "objectAtIndex:", usize: i)))
            .collect()
    }

    fn popup_menu(menu: WidgetId, parent_window: Option<WidgetId>, at: Option<(i32, i32)>) {
        let Some(m) = ent(menu).map(|e| e.obj) else {
            return;
        };
        let Some(we) = parent_window.and_then(ent) else {
            return;
        };
        let h = client_size(&we).h;
        let loc = match at {
            Some((x, y)) => NSPoint {
                x: x as f64,
                y: y as f64,
            },
            None => {
                let p = send!(NSPoint, we.obj, "mouseLocationOutsideOfEventStream");
                NSPoint { x: p.x, y: h - p.y }
            }
        };
        #[cfg(rungui_gnustep)]
        {
            // GNUstep sizes a menu popped up with popUpMenuPositioningItem:... to the window;
            // popUpContextMenu:withEvent:forView: with a synthesized right-click behaves.
            let winnum = send!(isize, we.obj, "windowNumber");
            let ev = idm!(
                cls("NSEvent"),
                "mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:",
                usize: 3,
                NSPoint: NSPoint { x: loc.x, y: h - loc.y },
                usize: 0,
                f64: 0.0,
                isize: winnum,
                Id: NIL,
                isize: 0,
                isize: 1,
                f32: 1.0
            );
            if !ev.is_null() {
                vm!(cls("NSMenu"), "popUpContextMenu:withEvent:forView:", Id: m, Id: ev, Id: we.cont);
            }
        }
        #[cfg(not(rungui_gnustep))]
        if responds(m, "popUpMenuPositioningItem:atLocation:inView:") {
            // `loc` is in the (flipped) content view's coordinates, which AppKit honours.
            send!(u8, m, "popUpMenuPositioningItem:atLocation:inView:", Id: NIL, NSPoint: loc, Id: we.cont);
        }
    }

    fn a11y_changed(window: WidgetId) {
        let _q = Quiet::new();
        let Some(nodes) = crate::a11y::resolve(window) else {
            return;
        };
        for node in &nodes {
            let Some(e) = ent(node.id) else { continue };
            if matches!(e.kind, Kind::Window | Kind::Page) {
                continue;
            }
            let target = e.control_view();
            if !is_view_kind(e.kind) && !matches!(e.kind, Kind::MenuItem | Kind::CheckMenuItem) {
                continue;
            }
            if responds(target, "setAccessibilityLabel:") {
                let l = node.name.as_deref().unwrap_or("");
                vm!(target, "setAccessibilityLabel:", Id: ns(l));
            }
            if responds(target, "setAccessibilityHelp:") {
                let d = node.description.as_deref().unwrap_or("");
                vm!(target, "setAccessibilityHelp:", Id: ns(d));
            }
            // AppKit's own roles are right for its own controls: only an app's choice is written
            if node.role_explicit && is_view_kind(e.kind) && responds(target, "setAccessibilityRole:") {
                if let Some(r) = ax_role(e.kind, node.role) {
                    vm!(target, "setAccessibilityRole:", Id: ns(r));
                    // a plain view is left out of the accessibility tree unless it asks to be in it
                    if e.kind == Kind::Canvas {
                        vm!(target, "setAccessibilityElement:", u8: 1);
                    }
                }
            }
        }
    }
}

/// `Backend::run_modal`: centre the window over `parent`, then run a modal loop until it is hidden
/// or destroyed (`stop_modal`) or the application quits.
fn run_modal_impl(window: WidgetId, parent: Option<WidgetId>) {
    let Some(e) = ent(window) else { return };
    let app = st(|s| s.app);
    if let Some(pe) = parent.and_then(ent) {
        let (pf, wf) = (rect_of!(pe.obj, "frame"), rect_of!(e.obj, "frame"));
        let at = NSPoint {
            x: pf.x + (pf.w - wf.w) / 2.0,
            y: pf.y + (pf.h - wf.h) / 2.0,
        };
        vm!(e.obj, "setFrameOrigin:", NSPoint: at);
    }
    st(|s| s.modal.push(window));
    #[cfg(not(rungui_gnustep))]
    vm!(app, "runModalForWindow:", Id: e.obj);
    // GNUstep: our own loop (see `run`), which also keeps the application's other windows from
    // getting mouse and key events
    #[cfg(rungui_gnustep)]
    while !QUIT.load(Ordering::SeqCst)
        && ent(window).is_some_and(|e| bm!(e.obj, "isVisible"))
        && st(|s| s.modal.contains(&window))
    {
        gnustep_pump_once(app, |ev| {
            let ty = send!(usize, ev, "type");
            let blocked = matches!(ty, 1..=4 | 6..=8 | 10..=12 | 22 | 25..=27)
                && lookup(idm!(ev, "window")).is_some_and(|(w, _)| w != window);
            !blocked
        });
    }
    st(|s| s.modal.retain(|w| *w != window));
}

/// End the modal loop of `window` if it is running one (hidden, destroyed, or the app is quitting).
fn stop_modal(window: WidgetId) {
    let running = st(|s| {
        let was = s.modal.contains(&window);
        // GNUstep's loop notices the missing entry; AppKit needs `stopModal`
        #[cfg(rungui_gnustep)]
        s.modal.retain(|w| *w != window);
        (was, s.app)
    });
    #[cfg(not(rungui_gnustep))]
    if running.0 {
        vm!(running.1, "stopModal");
        post_wakeup_event(running.1);
    }
    #[cfg(rungui_gnustep)]
    let _ = running;
}

/// Release the page view `create` or `destroy` kept alive for tab view `tv` (GNUstep only).
fn release_stale_page_view(tv: Id) {
    if let Some(v) = st(|s| s.stale_page_views.remove(&(tv as usize))) {
        release(v);
    }
}

fn kind_has_delegate(k: Kind) -> bool {
    matches!(
        k,
        Kind::TextInput
            | Kind::PasswordInput
            | Kind::TextArea
            | Kind::RichText
            | Kind::ListBox
            | Kind::Tabs
            | Kind::SpinBox
            | Kind::Table
            | Kind::Tree
    )
}

fn set_text(id: WidgetId, e: &Entry, t: &str) {
    match e.kind {
        Kind::Window => vm!(e.obj, "setTitle:", Id: ns(t)),
        Kind::Label | Kind::TextInput | Kind::PasswordInput => {
            if from_ns(idm!(e.obj, "stringValue")) != t {
                vm!(e.obj, "setStringValue:", Id: ns(t));
            }
        }
        Kind::Button | Kind::CheckBox | Kind::RadioButton | Kind::GroupBox => {
            vm!(e.obj, "setTitle:", Id: ns(&crate::mnemonic::strip_mnemonic(t)))
        }
        Kind::TextArea => {
            if from_ns(idm!(e.aux, "string")) != t {
                vm!(e.aux, "setString:", Id: ns(t));
            }
        }
        Kind::Page => vm!(e.aux, "setLabel:", Id: ns(t)),
        Kind::Menu => {
            let t = &crate::mnemonic::strip_mnemonic(t);
            vm!(e.obj, "setTitle:", Id: ns(t));
            vm!(e.aux, "setTitle:", Id: ns(t));
            // An app-defined "Edit" menu replaces the built-in one.
            if t.trim().eq_ignore_ascii_case("edit") {
                let bar = idm!(e.aux, "menu");
                let edit = st(|s| {
                    let mb = s
                        .ents
                        .iter()
                        .find(|(_, x)| x.kind == Kind::MenuBar && x.obj == bar)
                        .map(|(i, _)| *i)?;
                    s.std_edit.remove(&mb)
                });
                if let Some(it) = edit.filter(|p| !p.is_null()) {
                    vm!(bar, "removeItem:", Id: it);
                }
            }
        }
        Kind::MenuItem | Kind::CheckMenuItem => {
            vm!(e.obj, "setTitle:", Id: ns(&crate::mnemonic::strip_mnemonic(t)))
        }
        _ => {}
    }
    let _ = id;
}

fn set_enabled(id: WidgetId, e: &Entry, en: bool) {
    st(|s| {
        if en {
            s.disabled.remove(&id);
        } else {
            s.disabled.insert(id);
        }
    });
    match e.kind {
        Kind::TextArea => {
            let ro = st(|s| s.readonly.contains(&id));
            vm!(e.aux, "setEditable:", u8: b(en && !ro));
            vm!(e.aux, "setSelectable:", u8: b(en));
        }
        Kind::ListBox | Kind::Table | Kind::Tree => vm!(e.aux, "setEnabled:", u8: b(en)),
        Kind::SpinBox => {
            vm!(e.aux, "setEnabled:", u8: b(en));
            vm!(e.aux2, "setEnabled:", u8: b(en));
        }
        k if k == Kind::Window
            || !(is_view_kind(k) || matches!(k, Kind::MenuItem | Kind::CheckMenuItem)) => {}
        _ => {
            if responds(e.obj, "setEnabled:") {
                vm!(e.obj, "setEnabled:", u8: b(en));
            }
        }
    }
}

fn set_visible(id: WidgetId, e: &Entry, v: bool) {
    match e.kind {
        Kind::Window => {
            if v {
                let first = st(|s| s.shown.insert(id));
                if first && !st(|s| s.placed.contains(&id)) {
                    vm!(e.obj, "center");
                }
                install_menubar(id);
                vm!(e.obj, "makeKeyAndOrderFront:", Id: NIL);
            } else {
                stop_modal(id);
                vm!(e.obj, "orderOut:", Id: NIL);
            }
        }
        Kind::MenuItem | Kind::CheckMenuItem | Kind::MenuSeparator => {
            if responds(e.obj, "setHidden:") {
                vm!(e.obj, "setHidden:", u8: b(!v));
            }
        }
        Kind::Menu => {
            if responds(e.aux, "setHidden:") {
                vm!(e.aux, "setHidden:", u8: b(!v));
            }
        }
        Kind::Page | Kind::MenuBar | Kind::PopupMenu => {}
        _ => vm!(e.obj, "setHidden:", u8: b(!v)),
    }
}

/// Set the client size around the top-left corner (frame origins are bottom-left based and
/// GNUstep keeps the bottom-left fixed, which would make the window jump).
fn resize_window(win: Id, w: f64, h: f64) {
    let cv = idm!(win, "contentView");
    if !cv.is_null() {
        let cur = rect_of!(cv, "frame");
        if (cur.w - w).abs() < 0.5 && (cur.h - h).abs() < 0.5 {
            return;
        }
    }
    let f = rect_of!(win, "frame");
    vm!(win, "setContentSize:", NSSize: NSSize { w, h });
    vm!(win, "setFrameTopLeftPoint:", NSPoint: NSPoint { x: f.x, y: f.y + f.h });
}

/// Make a window user-resizable or not. AppKit toggles the resizable style-mask bit; GNUstep raises
/// an exception for `setStyleMask:` on a live window, so there a fixed window has its minimum and
/// maximum content size pinned to its current size instead (see `pin_size`).
fn set_resizable(id: WidgetId, e: &Entry, resizable: bool) {
    #[cfg(not(rungui_gnustep))]
    {
        let _ = id;
        vm!(e.obj, "setStyleMask:", usize: if resizable { 15 } else { 7 });
    }
    #[cfg(rungui_gnustep)]
    {
        st(|s| {
            if resizable {
                s.fixed.remove(&id)
            } else {
                s.fixed.insert(id)
            }
        });
        if resizable {
            let min = st(|s| s.min_size.get(&id).copied()).unwrap_or_default();
            vm!(e.obj, "setContentMinSize:", NSSize: min);
            vm!(e.obj, "setContentMaxSize:", NSSize: NSSize { w: HUGE_EXTENT, h: HUGE_EXTENT });
        } else {
            let cur = client_size(e);
            pin_size(e.obj, cur.w, cur.h);
        }
    }
}

/// Pin a window's content size (min = max = `w` x `h`).
#[cfg(rungui_gnustep)]
fn pin_size(win: Id, w: f64, h: f64) {
    let size = NSSize { w, h };
    vm!(win, "setContentMinSize:", NSSize: size);
    vm!(win, "setContentMaxSize:", NSSize: size);
}

fn set_bounds(e: &Entry, id: WidgetId, r: Rect) {
    match e.kind {
        Kind::Window => {
            let (w, h) = (r.w.max(1) as f64, r.h.max(1) as f64);
            #[cfg(rungui_gnustep)]
            if st(|s| s.fixed.contains(&id)) {
                pin_size(e.obj, w, h); // the core resizes it; the user cannot
            }
            let _ = id;
            resize_window(e.obj, w, h)
        }
        k if is_view_kind(k) => {
            // Redraw both the area the view leaves and the one it covers: GNUstep otherwise
            // leaves the old pixels (stale image and control fragments) behind a move or resize.
            let old = rect_of!(e.obj, "frame");
            vm!(e.obj, "setFrame:", NSRect: rect_from(r));
            let sup = idm!(e.obj, "superview");
            if !sup.is_null() {
                vm!(sup, "setNeedsDisplayInRect:", NSRect: old);
                vm!(sup, "setNeedsDisplayInRect:", NSRect: rect_from(r));
            }
            vm!(e.obj, "setNeedsDisplay:", u8: 1);
            match k {
                Kind::SpinBox => {
                    let sw = STEPPER_WIDTH;
                    let (w, h) = (r.w.max(0) as f64, r.h.max(0) as f64);
                    vm!(e.aux, "setFrame:", NSRect: rect(0.0, 0.0, (w - sw).max(0.0), h));
                    vm!(e.aux2, "setFrame:", NSRect: rect((w - sw).max(0.0), 0.0, sw, h));
                }
                Kind::ListBox | Kind::Tree => {
                    vm!(e.aux, "sizeLastColumnToFit");
                }
                _ => {}
            }
        }
        _ => {}
    }
}

/// Fixed-pitch (or the control's normal) font for text controls.
fn set_monospace(e: &Entry, mono: bool) {
    let (target, area) = match e.kind {
        Kind::TextArea => (e.aux, true),
        Kind::TextInput | Kind::PasswordInput => (e.obj, false),
        _ => return,
    };
    // Size 0 selects the class default size.
    let font = match (mono, area) {
        (true, _) => idm!(cls("NSFont"), "userFixedPitchFontOfSize:", f64: 0.0),
        (false, true) => idm!(cls("NSFont"), "userFontOfSize:", f64: 0.0),
        (false, false) => idm!(cls("NSFont"), "systemFontOfSize:", f64: 0.0),
    };
    if !font.is_null() {
        vm!(target, "setFont:", Id: font);
    }
}

/// TextArea soft wrap: wrapping tracks the text view width; otherwise the container is
/// unbounded, the view grows horizontally and the scroll view shows a horizontal scroller.
fn set_wrap(e: &Entry, wrap: bool) {
    let (sv, tv) = (e.obj, e.aux);
    let tc = idm!(tv, "textContainer");
    if tc.is_null() {
        return;
    }
    let huge = HUGE_EXTENT;
    if wrap {
        vm!(sv, "setHasHorizontalScroller:", u8: 0);
        vm!(tv, "setHorizontallyResizable:", u8: 0);
        // a scroll view smaller than its scroller reports a negative content width
        let cs = send!(NSSize, sv, "contentSize");
        let w = cs.w.max(0.0);
        let f = rect_of!(tv, "frame");
        vm!(tv, "setFrame:", NSRect: rect(f.x, f.y, w, f.h.max(0.0)));
        vm!(tc, "setWidthTracksTextView:", u8: 1);
        vm!(tc, "setContainerSize:", NSSize: NSSize { w, h: huge });
    } else {
        vm!(tc, "setWidthTracksTextView:", u8: 0);
        vm!(tc, "setContainerSize:", NSSize: NSSize { w: huge, h: huge });
        vm!(tv, "setMaxSize:", NSSize: NSSize { w: huge, h: huge });
        vm!(tv, "setHorizontallyResizable:", u8: 1);
        vm!(sv, "setHasHorizontalScroller:", u8: 1);
    }
}

fn set_items(id: WidgetId, e: &Entry, items: &[String]) {
    st(|s| s.items.insert(id, items.to_vec()));
    match e.kind {
        Kind::ComboBox => {
            vm!(e.obj, "removeAllItems");
            let menu = idm!(e.obj, "menu");
            vm!(menu, "setAutoenablesItems:", u8: 0);
            for it in items {
                // via the menu so that duplicate titles are kept
                let mi = new_item(it, null_mut(), "");
                vm!(menu, "addItem:", Id: mi);
                release(mi);
            }
        }
        Kind::ListBox => {
            vm!(e.aux, "reloadData");
        }
        _ => {}
    }
}

fn set_image(id: WidgetId, e: &Entry, img: Option<&ImageData>) {
    if e.kind != Kind::Image {
        return;
    }
    let Some(img) = img.filter(|i| i.is_valid()) else {
        vm!(e.obj, "setImage:", Id: NIL);
        st(|s| s.imgsz.remove(&id));
        return;
    };
    let rep = idm!(
        idm!(cls("NSBitmapImageRep"), "alloc"),
        "initWithBitmapDataPlanes:pixelsWide:pixelsHigh:bitsPerSample:samplesPerPixel:hasAlpha:isPlanar:colorSpaceName:bytesPerRow:bitsPerPixel:",
        *mut *mut u8: null_mut(),
        isize: img.w as isize,
        isize: img.h as isize,
        isize: 8,
        isize: 4,
        u8: 1,
        u8: 0,
        Id: ns("NSCalibratedRGBColorSpace"),
        isize: img.w as isize * 4,
        isize: 32
    );
    if rep.is_null() {
        return;
    }
    let data = send!(*mut u8, rep, "bitmapData");
    if data.is_null() {
        release(rep);
        return;
    }
    let row_bytes = (img.w as usize) * 4;
    let stride = send!(isize, rep, "bytesPerRow").max(row_bytes as isize) as usize;
    unsafe {
        for y in 0..(img.h as usize) {
            std::ptr::copy_nonoverlapping(
                img.rgba.as_ptr().add(y * row_bytes),
                data.add(y * stride),
                row_bytes,
            );
        }
    }
    let image = idm!(
        idm!(cls("NSImage"), "alloc"),
        "initWithSize:",
        NSSize: NSSize { w: img.w as f64, h: img.h as f64 }
    );
    vm!(image, "addRepresentation:", Id: rep);
    release(rep);
    vm!(e.obj, "setImage:", Id: image);
    release(image);
    st(|s| s.imgsz.insert(id, Size::new(img.w as i32, img.h as i32)));
}

fn ns_text_alignment(align: ColumnAlign) -> isize {
    // On Apple Silicon macOS (arm64, TARGET_ABI_USES_IOS_VALUES == 1), AppKit swaps
    // NSTextAlignmentCenter (1) and NSTextAlignmentRight (2) relative to x86_64 macOS & GNUstep.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    match align {
        ColumnAlign::Left => 0,
        ColumnAlign::Center => 1,
        ColumnAlign::Right => 2,
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    match align {
        ColumnAlign::Left => 0,
        ColumnAlign::Right => 1,
        ColumnAlign::Center => 2,
    }
}

fn set_columns(e: &Entry, cols: &[Column]) {
    if e.kind != Kind::Table {
        return;
    }
    let tv = e.aux;
    let existing = idm!(tv, "tableColumns");
    let n = send!(usize, existing, "count");
    let old: Vec<Id> = (0..n)
        .map(|i| idm!(existing, "objectAtIndex:", usize: i))
        .collect();
    for c in old {
        vm!(tv, "removeTableColumn:", Id: c);
    }
    for (i, c) in cols.iter().enumerate() {
        let col = idm!(idm!(cls("NSTableColumn"), "alloc"), "initWithIdentifier:", Id: ns(&i.to_string()));
        let hc = idm!(col, "headerCell");
        if !hc.is_null() {
            vm!(hc, "setStringValue:", Id: ns(&c.title));
        }
        vm!(col, "setWidth:", f64: c.width.max(1) as f64);
        let cell = idm!(col, "dataCell");
        if !cell.is_null() {
            vm!(cell, "setEditable:", u8: 0);
            vm!(cell, "setAlignment:", isize: ns_text_alignment(c.align));
        }
        vm!(tv, "addTableColumn:", Id: col);
        release(col);
    }
}

fn set_sort_indicator(e: &Entry, si: Option<(usize, bool)>) {
    if e.kind != Kind::Table {
        return;
    }
    let tv = e.aux;
    // GNUstep declares this method but only logs "not implemented".
    if cfg!(rungui_gnustep) || !responds(tv, "setIndicatorImage:inTableColumn:") {
        return;
    }
    let existing = idm!(tv, "tableColumns");
    let n = send!(usize, existing, "count");
    for i in 0..n {
        let col = idm!(existing, "objectAtIndex:", usize: i);
        let img = match si {
            Some((c, asc)) if c == i => {
                idm!(cls("NSImage"), "imageNamed:", Id: ns(if asc { "NSAscendingSortIndicator" } else { "NSDescendingSortIndicator" }))
            }
            _ => NIL,
        };
        vm!(tv, "setIndicatorImage:inTableColumn:", Id: img, Id: col);
    }
}

fn set_tree_rows(id: WidgetId, e: &Entry, rows: &[TreeRow]) {
    if e.kind != Kind::Tree {
        return;
    }
    let mut m = TreeModel::default();
    let mut stack: Vec<usize> = vec![]; // node index per depth
    for r in rows {
        let obj = idm!(cls("NSNumber"), "numberWithUnsignedLongLong:", u64: r.node);
        idm!(obj, "retain");
        let idx = m.nodes.len();
        m.nodes.push(TNode {
            text: r.text.clone(),
            expanded: r.expanded,
            has_children: r.has_children,
            children: vec![],
            obj,
        });
        m.by_id.insert(r.node, idx);
        stack.truncate(r.depth as usize);
        match stack.last() {
            Some(p) => m.nodes[*p].children.push(idx),
            None => m.roots.push(idx),
        }
        stack.push(idx);
    }
    let expanded: Vec<Id> = m
        .nodes
        .iter()
        .filter(|n| n.expanded)
        .map(|n| n.obj)
        .collect();
    let old = st(|s| s.trees.insert(id, m));
    vm!(e.aux, "reloadData");
    for item in expanded {
        vm!(e.aux, "expandItem:", Id: item);
    }
    if let Some(old) = old {
        old.nodes.iter().for_each(|n| autorelease(n.obj));
    }
}

/// What `Backend::create` has worked out before building the native object of a widget.
#[derive(Copy, Clone)]
struct Make<'a> {
    id: WidgetId,
    kind: Kind,
    /// The shared `RunguiTarget` instance (delegate, data source, action target).
    target: Id,
    /// The generic `runguiAction:` selector.
    act: Sel,
    /// The application name (menu bar titles).
    name: &'a str,
    /// The view or container that receives a view child (nil for menus and windows).
    pview: Id,
    /// The parent's entry.
    pe: Option<Entry>,
    parent: Option<WidgetId>,
}

/// `Kind::Window`: create the native object(s) into `e`.
fn make_window(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { target, .. } = *c;
    let w = idm!(
        idm!(cls("NSWindow"), "alloc"),
        "initWithContentRect:styleMask:backing:defer:",
        NSRect: rect(0.0, 0.0, 400.0, 300.0),
        usize: 15,
        usize: 2,
        u8: 0
    );
    if w.is_null() {
        return Err(Error::Backend("NSWindow creation failed".into()));
    }
    vm!(w, "setReleasedWhenClosed:", u8: 0);
    vm!(w, "setDelegate:", Id: target);
    let flip = flip_view();
    vm!(w, "setContentView:", Id: flip);
    release(flip);
    e.obj = w;
    e.cont = flip;
    Ok(())
}

/// `Kind::Sash`: create the native object(s) into `e`.
fn make_sash(e: &mut Entry) -> Result<()> {
    if cls("RunguiSash").is_null() {
        return Err(Error::Unsupported);
    }
    e.obj = view_new("RunguiSash", NSRect::default());
    Ok(())
}

/// `Kind::TextInput | Kind::PasswordInput`: create the native object(s) into `e`.
fn make_text_field(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { kind, target, .. } = *c;
    let f = label_field(true, kind == Kind::PasswordInput);
    vm!(f, "setDelegate:", Id: target);
    e.obj = f;
    Ok(())
}

/// `Kind::Button`: create the native object(s) into `e`.
fn make_button(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { target, act, .. } = *c;
    let v = view_new("NSButton", rect(0.0, 0.0, 80.0, 24.0));
    vm!(v, "setButtonType:", usize: 7);
    vm!(v, "setBezelStyle:", usize: 1);
    set_target_action(v, target, act);
    e.obj = v;
    Ok(())
}

/// `Kind::CheckBox | Kind::RadioButton`: create the native object(s) into `e`.
fn make_check(c: &Make, e: &mut Entry) -> Result<()> {
    let Make {
        kind, target, act, ..
    } = *c;
    let v = view_new("NSButton", rect(0.0, 0.0, 80.0, 20.0));
    let radio = kind == Kind::RadioButton;
    vm!(v, "setButtonType:", usize: if radio { 4 } else { 3 });
    if radio {
        // AppKit auto-groups radios that share target and action within one superview; the core
        // owns exclusivity, so every radio gets a target of its own (kept in `aux`, released with
        // the radio). Giving each its own action selector instead would add a method and an
        // interned selector to the class for every radio ever created.
        let own_target = alloc_init_class(st(|s| s.tclass));
        e.aux = own_target;
        set_target_action(v, own_target, act);
    } else {
        set_target_action(v, target, act);
    }
    e.obj = v;
    Ok(())
}

/// `Kind::TextArea`: create the native object(s) into `e`.
fn make_text_area(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { target, .. } = *c;
    let sv = view_new("NSScrollView", rect(0.0, 0.0, 200.0, 100.0));
    vm!(sv, "setHasVerticalScroller:", u8: 1);
    vm!(sv, "setBorderType:", usize: 2);
    let tv = view_new("NSTextView", rect(0.0, 0.0, 200.0, 100.0));
    vm!(tv, "setMinSize:", NSSize: NSSize { w: 0.0, h: 100.0 });
    vm!(tv, "setMaxSize:", NSSize: NSSize { w: HUGE_EXTENT, h: HUGE_EXTENT });
    vm!(tv, "setVerticallyResizable:", u8: 1);
    vm!(tv, "setHorizontallyResizable:", u8: 0);
    vm!(tv, "setAutoresizingMask:", usize: 2);
    let tc = idm!(tv, "textContainer");
    if !tc.is_null() {
        vm!(tc, "setContainerSize:", NSSize: NSSize { w: 200.0, h: HUGE_EXTENT });
        vm!(tc, "setWidthTracksTextView:", u8: 1);
    }
    vm!(tv, "setRichText:", u8: 0);
    vm!(tv, "setAllowsUndo:", u8: 1);
    vm!(tv, "setDelegate:", Id: target);
    vm!(sv, "setDocumentView:", Id: tv);
    release(tv);
    e.obj = sv;
    e.aux = tv;
    Ok(())
}

/// `Kind::ComboBox`: create the native object(s) into `e`.
fn make_combo(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { target, act, .. } = *c;
    let v = view_new("NSPopUpButton", rect(0.0, 0.0, 140.0, 26.0));
    set_target_action(v, target, act);
    e.obj = v;
    Ok(())
}

/// `Kind::ListBox`: create the native object(s) into `e`.
fn make_list(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { target, .. } = *c;
    let sv = view_new("NSScrollView", rect(0.0, 0.0, 160.0, 100.0));
    vm!(sv, "setHasVerticalScroller:", u8: 1);
    vm!(sv, "setBorderType:", usize: 2);
    let tv = view_new("NSTableView", rect(0.0, 0.0, 160.0, 100.0));
    let col = idm!(idm!(cls("NSTableColumn"), "alloc"), "initWithIdentifier:", Id: ns("c"));
    vm!(col, "setWidth:", f64: 150.0);
    let cell = idm!(col, "dataCell");
    if !cell.is_null() {
        vm!(cell, "setEditable:", u8: 0);
    }
    vm!(tv, "addTableColumn:", Id: col);
    release(col);
    vm!(tv, "setHeaderView:", Id: NIL);
    vm!(tv, "setAllowsMultipleSelection:", u8: 0);
    vm!(tv, "setAllowsEmptySelection:", u8: 1);
    vm!(tv, "setDataSource:", Id: target);
    vm!(tv, "setDelegate:", Id: target);
    vm!(tv, "setTarget:", Id: target);
    vm!(tv, "setDoubleAction:", Sel: sel!("runguiDouble:"));
    vm!(sv, "setDocumentView:", Id: tv);
    release(tv);
    e.obj = sv;
    e.aux = tv;
    Ok(())
}

/// `Kind::Table | Kind::Tree`: create the native object(s) into `e`.
fn make_table_or_tree(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { kind, target, .. } = *c;
    let tree = kind == Kind::Tree;
    let sv = view_new("NSScrollView", rect(0.0, 0.0, 300.0, 150.0));
    vm!(sv, "setHasVerticalScroller:", u8: 1);
    vm!(sv, "setHasHorizontalScroller:", u8: 1);
    vm!(sv, "setBorderType:", usize: 2);
    let tv = view_new(
        if tree { "NSOutlineView" } else { "NSTableView" },
        rect(0.0, 0.0, 300.0, 150.0),
    );
    vm!(tv, "setAllowsMultipleSelection:", u8: 0);
    vm!(tv, "setAllowsEmptySelection:", u8: 1);
    vm!(tv, "setDataSource:", Id: target);
    vm!(tv, "setDelegate:", Id: target);
    vm!(tv, "setTarget:", Id: target);
    vm!(tv, "setDoubleAction:", Sel: sel!("runguiDouble:"));
    if tree {
        vm!(tv, "setHeaderView:", Id: NIL);
        let col = idm!(idm!(cls("NSTableColumn"), "alloc"), "initWithIdentifier:", Id: ns("0"));
        vm!(col, "setWidth:", f64: 200.0);
        let cell = idm!(col, "dataCell");
        if !cell.is_null() {
            vm!(cell, "setEditable:", u8: 0);
        }
        vm!(tv, "addTableColumn:", Id: col);
        vm!(tv, "setOutlineTableColumn:", Id: col);
        release(col);
    }
    vm!(sv, "setDocumentView:", Id: tv);
    release(tv);
    e.obj = sv;
    e.aux = tv;
    Ok(())
}

/// `Kind::Calendar`: an NSDatePicker in its calendar style showing only year, month and day.
fn make_calendar(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { target, act, .. } = *c;
    let v = view_new("NSDatePicker", rect(0.0, 0.0, 139.0, 148.0));
    if v.is_null() {
        return Err(Error::Unsupported);
    }
    vm!(v, "setDatePickerStyle:", usize: 1); // NSClockAndCalendarDatePickerStyle
    vm!(v, "setDatePickerElements:", usize: 0xe0); // year, month, day: no clock
    vm!(v, "setCalendar:", Id: gregorian());
    set_target_action(v, target, act);
    e.obj = v;
    Ok(())
}

/// `Kind::PopupMenu`: create the native object(s) into `e`.
fn make_popup_menu(e: &mut Entry) -> Result<()> {
    e.obj = new_menu("");
    Ok(())
}

/// `Kind::Slider`: create the native object(s) into `e`.
fn make_slider(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { target, act, .. } = *c;
    let v = view_new("NSSlider", rect(0.0, 0.0, 150.0, 21.0));
    vm!(v, "setMinValue:", f64: 0.0);
    vm!(v, "setMaxValue:", f64: 100.0);
    set_target_action(v, target, act);
    e.obj = v;
    Ok(())
}

/// `Kind::ProgressBar`: create the native object(s) into `e`.
fn make_progress(e: &mut Entry) -> Result<()> {
    let v = view_new("NSProgressIndicator", rect(0.0, 0.0, 150.0, 20.0));
    vm!(v, "setStyle:", usize: 0);
    vm!(v, "setIndeterminate:", u8: 0);
    vm!(v, "setMinValue:", f64: 0.0);
    vm!(v, "setMaxValue:", f64: 1.0);
    e.obj = v;
    Ok(())
}

/// `Kind::SpinBox`: create the native object(s) into `e`.
fn make_spin(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { target, act, .. } = *c;
    let c = flip_view();
    let tf = label_field(true, false);
    let stp = view_new("NSStepper", rect(0.0, 0.0, STEPPER_WIDTH, 27.0));
    vm!(stp, "setMinValue:", f64: 0.0);
    vm!(stp, "setMaxValue:", f64: 100.0);
    vm!(stp, "setIncrement:", f64: 1.0);
    vm!(stp, "setValueWraps:", u8: 0);
    set_target_action(stp, target, act);
    set_target_action(tf, target, act);
    vm!(tf, "setDelegate:", Id: target);
    vm!(c, "addSubview:", Id: tf);
    vm!(c, "addSubview:", Id: stp);
    release(tf);
    release(stp);
    e.obj = c;
    e.aux = tf;
    e.aux2 = stp;
    Ok(())
}

/// `Kind::Tabs`: create the native object(s) into `e`.
fn make_tabs(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { target, .. } = *c;
    let v = view_new("NSTabView", rect(0.0, 0.0, 300.0, 200.0));
    vm!(v, "setDelegate:", Id: target);
    e.obj = v;
    Ok(())
}

/// `Kind::Page`: create the native object(s) into `e`.
fn make_page(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { pview, .. } = *c;
    let item = idm!(idm!(cls("NSTabViewItem"), "alloc"), "initWithIdentifier:", Id: NIL);
    let pv = flip_view();
    vm!(item, "setView:", Id: pv);
    release(pv);
    {
        let _q = Quiet::new();
        vm!(pview, "addTabViewItem:", Id: item);
    }
    release(item);
    release_stale_page_view(pview);
    e.obj = pv;
    e.cont = pv;
    e.aux = item;
    Ok(())
}

/// `Kind::GroupBox`: create the native object(s) into `e`.
fn make_group(e: &mut Entry) -> Result<()> {
    let bx = view_new("NSBox", rect(0.0, 0.0, 200.0, 100.0));
    let flip = flip_view();
    vm!(bx, "setContentView:", Id: flip);
    release(flip);
    e.obj = bx;
    e.cont = flip;
    Ok(())
}

/// `Kind::Image`: create the native object(s) into `e`.
fn make_image(e: &mut Entry) -> Result<()> {
    let v = view_new("NSImageView", rect(0.0, 0.0, 32.0, 32.0));
    vm!(v, "setImageScaling:", usize: 0);
    e.obj = v;
    Ok(())
}

/// `Kind::MenuBar`: create the native object(s) into `e`.
fn make_menu_bar(c: &Make, e: &mut Entry) -> Result<()> {
    let Make {
        id,
        target,
        name,
        pe,
        parent,
        ..
    } = *c;
    let (bar, edit) = new_menubar(target, name, true);
    e.obj = bar;
    e.aux = edit;
    st(|s| {
        s.menubars.insert(parent.unwrap_or(WidgetId::DEAD), bar);
        s.std_edit.insert(id, edit);
    });
    if let Some(pe) = pe {
        if bm!(pe.obj, "isKeyWindow") || bm!(pe.obj, "isVisible") {
            install_menubar(parent.unwrap_or(WidgetId::DEAD));
        }
    }
    Ok(())
}

/// `Kind::Menu`: create the native object(s) into `e`.
fn make_menu(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { pe, .. } = *c;
    let item = idm!(idm!(cls("NSMenuItem"), "alloc"), "init");
    let menu = new_menu("");
    vm!(item, "setSubmenu:", Id: menu);
    vm!(pe.map(|p| p.obj).unwrap_or(NIL), "addItem:", Id: item);
    release(item);
    e.obj = menu;
    e.aux = item;
    release(menu);
    Ok(())
}

/// `Kind::MenuItem | Kind::CheckMenuItem`: create the native object(s) into `e`.
fn make_menu_item(c: &Make, e: &mut Entry) -> Result<()> {
    let Make {
        target, act, pe, ..
    } = *c;
    let it = new_item("", act, "");
    vm!(it, "setTarget:", Id: target);
    vm!(pe.map(|p| p.obj).unwrap_or(NIL), "addItem:", Id: it);
    release(it);
    e.obj = it;
    Ok(())
}

/// `Kind::MenuSeparator`: create the native object(s) into `e`.
fn make_separator(c: &Make, e: &mut Entry) -> Result<()> {
    let Make { pe, .. } = *c;
    let it = idm!(cls("NSMenuItem"), "separatorItem");
    vm!(pe.map(|p| p.obj).unwrap_or(NIL), "addItem:", Id: it);
    e.obj = it;
    Ok(())
}

/// `Prop::Tooltip`.
fn prop_tooltip(e: &Entry, t: &str) {
    if is_view_kind(e.kind) {
        vm!(e.obj, "setToolTip:", Id: ns(t));
    }
}

/// `Prop::Placeholder`.
fn prop_placeholder(e: &Entry, t: &str) {
    if matches!(e.kind, Kind::TextInput | Kind::PasswordInput) {
        let cell = idm!(e.obj, "cell");
        if responds(cell, "setPlaceholderString:") {
            vm!(cell, "setPlaceholderString:", Id: ns(t));
        }
    }
}

/// `Prop::Checked`.
fn prop_checked(e: &Entry, c: bool) {
    if matches!(
        e.kind,
        Kind::CheckBox | Kind::RadioButton | Kind::CheckMenuItem
    ) {
        vm!(e.obj, "setState:", isize: c as isize);
    }
}

/// `Prop::Value`.
fn prop_value(e: &Entry, v: f64) {
    match e.kind {
        Kind::Slider | Kind::ProgressBar => vm!(e.obj, "setDoubleValue:", f64: v),
        Kind::SpinBox => set_spin(e, v),
        _ => {}
    }
}

/// `Prop::Range`.
fn prop_range(id: WidgetId, e: &Entry, min: f64, max: f64, step: f64) {
    st(|s| s.range.insert(id, (min, max, step)));
    match e.kind {
        Kind::Slider => {
            vm!(e.obj, "setMinValue:", f64: min);
            vm!(e.obj, "setMaxValue:", f64: max);
        }
        Kind::SpinBox => {
            vm!(e.aux2, "setMinValue:", f64: min);
            vm!(e.aux2, "setMaxValue:", f64: max);
            vm!(e.aux2, "setIncrement:", f64: if step > 0.0 { step } else { 1.0 });
        }
        _ => {}
    }
}

/// `Prop::Selected`.
fn prop_selected(e: &Entry, sel: Option<usize>) {
    match e.kind {
        Kind::ComboBox => {
            let n = send!(isize, e.obj, "numberOfItems").max(0) as usize;
            let idx = sel.filter(|i| *i < n).map_or(-1, |i| i as isize);
            vm!(e.obj, "selectItemAtIndex:", isize: idx);
        }
        Kind::Tabs => {
            let n = send!(isize, e.obj, "numberOfTabViewItems").max(0) as usize;
            if let Some(i) = sel.filter(|i| *i < n) {
                vm!(e.obj, "selectTabViewItemAtIndex:", isize: i as isize);
            }
        }
        Kind::ListBox | Kind::Table => {
            // GNUstep raises for any selection change on a table without columns, and
            // AppKit for a row its view does not (yet) have; the core re-sends the
            // selection together with the columns
            if send!(isize, e.aux, "numberOfColumns") > 0 {
                let n = send!(isize, e.aux, "numberOfRows").max(0) as usize;
                select_table_row(e.aux, sel.filter(|i| *i < n));
            }
        }
        _ => {}
    }
}

/// `Prop::MultiSelect`.
fn prop_multi_select(id: WidgetId, e: &Entry, on: bool) {
    if matches!(e.kind, Kind::ListBox | Kind::Table) {
        st(|s| {
            if on {
                s.multi.insert(id)
            } else {
                s.multi.remove(&id)
            }
        });
        vm!(e.aux, "setAllowsMultipleSelection:", u8: b(on));
    }
}

/// `Prop::Selection`.
fn prop_selection(e: &Entry, rows: &[usize]) {
    if !matches!(e.kind, Kind::ListBox | Kind::Table) {
        return;
    }
    // as for `Prop::Selected`: no selection changes on a table without columns
    if send!(isize, e.aux, "numberOfColumns") <= 0 {
        return;
    }
    let n = send!(isize, e.aux, "numberOfRows").max(0) as usize;
    let set = alloc_init("NSMutableIndexSet");
    autorelease(set);
    for &i in rows.iter().filter(|i| **i < n) {
        vm!(set, "addIndex:", usize: i);
    }
    if send!(usize, set, "count") == 0 {
        vm!(e.aux, "deselectAll:", Id: NIL);
    } else {
        vm!(e.aux, "selectRowIndexes:byExtendingSelection:", Id: set, u8: 0);
        let first = send!(usize, set, "firstIndex") as isize;
        vm!(e.aux, "scrollRowToVisible:", isize: first);
    }
}

/// `Prop::Accel`.
fn prop_accel(e: &Entry, a: &str) {
    if matches!(e.kind, Kind::MenuItem | Kind::CheckMenuItem) {
        let (key, mask) = Accel::parse(a)
            .and_then(|a| key_equivalent(&a))
            .unwrap_or_default();
        vm!(e.obj, "setKeyEquivalent:", Id: ns(&key));
        vm!(e.obj, "setKeyEquivalentModifierMask:", usize: mask);
    }
}

/// `Prop::ReadOnly`.
fn prop_read_only(id: WidgetId, e: &Entry, ro: bool) {
    st(|s| {
        if ro {
            s.readonly.insert(id);
        } else {
            s.readonly.remove(&id);
        }
    });
    match e.kind {
        Kind::TextInput | Kind::PasswordInput => {
            vm!(e.obj, "setEditable:", u8: b(!ro))
        }
        Kind::TextArea => vm!(e.aux, "setEditable:", u8: b(!ro)),
        _ => {}
    }
}

/// `Prop::Indeterminate`.
fn prop_indeterminate(e: &Entry, ind: bool) {
    if e.kind == Kind::ProgressBar {
        vm!(e.obj, "setIndeterminate:", u8: b(ind));
        if ind {
            vm!(e.obj, "startAnimation:", Id: NIL);
        } else {
            vm!(e.obj, "stopAnimation:", Id: NIL);
        }
    }
}

/// `Prop::Resizable`.
fn prop_resizable(id: WidgetId, e: &Entry, r: bool) {
    if e.kind == Kind::Window {
        set_resizable(id, e, r);
    }
}

/// `Prop::Rows`.
fn prop_rows(id: WidgetId, e: &Entry, rows: &[Vec<String>]) {
    if e.kind != Kind::Table {
        return;
    }
    st(|s| {
        s.virtual_rows.remove(&id);
        s.rows.insert(id, rows.to_vec());
    });
    vm!(e.aux, "reloadData");
}

/// `Prop::VirtualRows`.
fn prop_virtual_rows(id: WidgetId, e: &Entry, count: usize) {
    if e.kind != Kind::Table {
        return;
    }
    st(|s| {
        s.rows.remove(&id);
        s.virtual_rows.insert(id, count);
    });
    vm!(e.aux, "reloadData");
}

/// `Prop::Cell`: change the stored text and redraw (no copy of the other rows).
fn prop_cell(id: WidgetId, e: &Entry, row: usize, col: usize, text: &str) {
    if e.kind != Kind::Table {
        return;
    }
    let done = st(|s| {
        let cell = s.rows.get_mut(&id)?.get_mut(row)?.get_mut(col)?;
        *cell = text.to_string();
        Some(())
    });
    if done.is_some() {
        vm!(e.aux, "reloadData");
    }
}

/// `Prop::TreeSelected`.
fn prop_tree_selected(id: WidgetId, e: &Entry, n: Option<u64>) {
    if e.kind != Kind::Tree {
        return;
    }
    let row = n.and_then(|n| {
        let item = st(|s| s.trees.get(&id).and_then(|m| m.node(n)).map(|n| n.obj))?;
        let r = send!(isize, e.aux, "rowForItem:", Id: item);
        (r >= 0).then_some(r as usize)
    });
    select_table_row(e.aux, row);
}

/// `Prop::Orientation`.
fn prop_orientation(id: WidgetId, e: &Entry, o: Orientation) {
    if e.kind == Kind::Sash {
        st(|s| s.sash_orient.insert(id, o));
        let w = idm!(e.obj, "window");
        if !w.is_null() {
            vm!(w, "invalidateCursorRectsForView:", Id: e.obj);
        }
        vm!(e.obj, "setNeedsDisplay:", u8: 1);
    }
}

/// `Prop::Wrap`.
fn prop_wrap(e: &Entry, w: bool) {
    if matches!(e.kind, Kind::TextArea | Kind::RichText) {
        set_wrap(e, w);
    }
}

// ------------------------------------------------------------------ Canvas (RunguiCanvas)

fn make_canvas(e: &mut Entry) -> Result<()> {
    e.obj = view_new("RunguiCanvas", rect(0.0, 0.0, 200.0, 150.0));
    Ok(())
}

fn prop_canvas(id: WidgetId, e: &Entry, cmds: &[DrawCmd]) {
    if e.kind != Kind::Canvas {
        return;
    }
    st(|s| s.canvas_cmds.insert(id, cmds.to_vec()));
    vm!(e.obj, "setNeedsDisplay:", u8: 1);
}

fn ns_color(c: Color) -> Id {
    idm!(
        cls("NSColor"),
        "colorWithCalibratedRed:green:blue:alpha:",
        f64: f64::from(c.r) / 255.0,
        f64: f64::from(c.g) / 255.0,
        f64: f64::from(c.b) / 255.0,
        f64: f64::from(c.a) / 255.0
    )
}

fn canvas_event_xy(view: Id, ev: Id) -> (i32, i32) {
    let win_pt = send!(NSPoint, ev, "locationInWindow");
    let local = send!(NSPoint, view, "convertPoint:fromView:", NSPoint: win_pt, Id: NIL);
    (local.x.round() as i32, local.y.round() as i32)
}

fn emit_canvas_mouse(this: Id, ev: Id, down: bool, button: MouseButton) {
    guarded(|| {
        if ev.is_null() {
            return;
        }
        let Some((id, _)) = lookup(this) else { return };
        let (x, y) = canvas_event_xy(this, ev);
        let e = if down {
            Event::MouseDown { x, y, button }
        } else {
            Event::MouseUp { x, y, button }
        };
        core::event(id, e);
    });
}

extern "C" fn canvas_left_down(this: Id, _c: Sel, ev: Id) {
    emit_canvas_mouse(this, ev, true, MouseButton::Left);
}
extern "C" fn canvas_left_up(this: Id, _c: Sel, ev: Id) {
    emit_canvas_mouse(this, ev, false, MouseButton::Left);
}
extern "C" fn canvas_right_down(this: Id, _c: Sel, ev: Id) {
    emit_canvas_mouse(this, ev, true, MouseButton::Right);
}
extern "C" fn canvas_right_up(this: Id, _c: Sel, ev: Id) {
    emit_canvas_mouse(this, ev, false, MouseButton::Right);
}
extern "C" fn canvas_other_down(this: Id, _c: Sel, ev: Id) {
    emit_canvas_mouse(this, ev, true, MouseButton::Middle);
}
extern "C" fn canvas_other_up(this: Id, _c: Sel, ev: Id) {
    emit_canvas_mouse(this, ev, false, MouseButton::Middle);
}
extern "C" fn canvas_mouse_move(this: Id, _c: Sel, ev: Id) {
    guarded(|| {
        if ev.is_null() {
            return;
        }
        let Some((id, _)) = lookup(this) else { return };
        let (x, y) = canvas_event_xy(this, ev);
        core::event(id, Event::MouseMove { x, y });
    });
}

fn rounded_bezier(x: f64, y: f64, w: f64, h: f64, r: f64) -> Id {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let bp = idm!(cls("NSBezierPath"), "bezierPath");
    if r <= 0.01 {
        vm!(bp, "appendBezierPathWithRect:", NSRect: rect(x, y, w, h));
        return bp;
    }
    // Flipped view: y grows downward, angles in degrees (0 = right, 90 = down, 180 = left, 270 = up).
    vm!(bp, "moveToPoint:", NSPoint: NSPoint { x: x + r, y });
    vm!(
        bp,
        "appendBezierPathWithArcWithCenter:radius:startAngle:endAngle:clockwise:",
        NSPoint: NSPoint { x: x + w - r, y: y + r },
        f64: r,
        f64: 270.0,
        f64: 0.0,
        u8: 0
    );
    vm!(
        bp,
        "appendBezierPathWithArcWithCenter:radius:startAngle:endAngle:clockwise:",
        NSPoint: NSPoint { x: x + w - r, y: y + h - r },
        f64: r,
        f64: 0.0,
        f64: 90.0,
        u8: 0
    );
    vm!(
        bp,
        "appendBezierPathWithArcWithCenter:radius:startAngle:endAngle:clockwise:",
        NSPoint: NSPoint { x: x + r, y: y + h - r },
        f64: r,
        f64: 90.0,
        f64: 180.0,
        u8: 0
    );
    vm!(
        bp,
        "appendBezierPathWithArcWithCenter:radius:startAngle:endAngle:clockwise:",
        NSPoint: NSPoint { x: x + r, y: y + r },
        f64: r,
        f64: 180.0,
        f64: 270.0,
        u8: 0
    );
    vm!(bp, "closePath");
    bp
}

fn make_ns_image(img: &ImageData) -> Id {
    if !img.is_valid() {
        return NIL;
    }
    let rep = idm!(
        idm!(cls("NSBitmapImageRep"), "alloc"),
        "initWithBitmapDataPlanes:pixelsWide:pixelsHigh:bitsPerSample:samplesPerPixel:hasAlpha:isPlanar:colorSpaceName:bytesPerRow:bitsPerPixel:",
        *mut *mut u8: null_mut(),
        isize: img.w as isize,
        isize: img.h as isize,
        isize: 8,
        isize: 4,
        u8: 1,
        u8: 0,
        Id: ns("NSCalibratedRGBColorSpace"),
        isize: img.w as isize * 4,
        isize: 32
    );
    if rep.is_null() {
        return NIL;
    }
    let data = send!(*mut u8, rep, "bitmapData");
    if data.is_null() {
        release(rep);
        return NIL;
    }
    let row_bytes = (img.w as usize) * 4;
    let stride = send!(isize, rep, "bytesPerRow").max(row_bytes as isize) as usize;
    unsafe {
        for y in 0..(img.h as usize) {
            std::ptr::copy_nonoverlapping(
                img.rgba.as_ptr().add(y * row_bytes),
                data.add(y * stride),
                row_bytes,
            );
        }
    }
    let image = idm!(
        idm!(cls("NSImage"), "alloc"),
        "initWithSize:",
        NSSize: NSSize { w: img.w as f64, h: img.h as f64 }
    );
    vm!(image, "addRepresentation:", Id: rep);
    release(rep);
    image
}

extern "C" fn canvas_draw(this: Id, _c: Sel, _dirty: NSRect) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let Some((id, _)) = lookup(this) else { return };
        let cmds = st(|s| s.canvas_cmds.get(&id).cloned()).unwrap_or_default();
        let bounds = rect_of!(this, "bounds");
        let mut clips = 0u32;
        for cmd in &cmds {
            match cmd {
                DrawCmd::Clear(c) => {
                    vm!(ns_color(*c), "set");
                    unsafe { NSRectFill(bounds) };
                }
                DrawCmd::FillRect { x, y, w, h, color } => {
                    vm!(ns_color(*color), "set");
                    unsafe { NSRectFill(rect(f64::from(*x), f64::from(*y), f64::from(*w), f64::from(*h))) };
                }
                DrawCmd::StrokeRect {
                    x,
                    y,
                    w,
                    h,
                    color,
                    width,
                } => {
                    vm!(ns_color(*color), "set");
                    let bp = idm!(
                        cls("NSBezierPath"),
                        "bezierPathWithRect:",
                        NSRect: rect(f64::from(*x), f64::from(*y), f64::from(*w), f64::from(*h))
                    );
                    vm!(bp, "setLineWidth:", f64: f64::from(*width));
                    vm!(bp, "stroke");
                }
                DrawCmd::FillRoundedRect {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    color,
                } => {
                    vm!(ns_color(*color), "set");
                    let bp = rounded_bezier(
                        f64::from(*x),
                        f64::from(*y),
                        f64::from(*w),
                        f64::from(*h),
                        f64::from(*radius),
                    );
                    vm!(bp, "fill");
                }
                DrawCmd::StrokeRoundedRect {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    color,
                    width,
                } => {
                    vm!(ns_color(*color), "set");
                    let bp = rounded_bezier(
                        f64::from(*x),
                        f64::from(*y),
                        f64::from(*w),
                        f64::from(*h),
                        f64::from(*radius),
                    );
                    vm!(bp, "setLineWidth:", f64: f64::from(*width));
                    vm!(bp, "stroke");
                }
                DrawCmd::Line {
                    x1,
                    y1,
                    x2,
                    y2,
                    color,
                    width,
                } => {
                    vm!(ns_color(*color), "set");
                    let bp = idm!(cls("NSBezierPath"), "bezierPath");
                    vm!(bp, "setLineWidth:", f64: f64::from(*width));
                    vm!(bp, "moveToPoint:", NSPoint: NSPoint { x: f64::from(*x1), y: f64::from(*y1) });
                    vm!(bp, "lineToPoint:", NSPoint: NSPoint { x: f64::from(*x2), y: f64::from(*y2) });
                    vm!(bp, "stroke");
                }
                DrawCmd::Polyline {
                    points,
                    color,
                    width,
                } => {
                    if let Some((first, rest)) = points.split_first() {
                        vm!(ns_color(*color), "set");
                        let bp = idm!(cls("NSBezierPath"), "bezierPath");
                        vm!(bp, "setLineWidth:", f64: f64::from(*width));
                        vm!(bp, "moveToPoint:", NSPoint: NSPoint { x: f64::from(first.0), y: f64::from(first.1) });
                        for &(px, py) in rest {
                            vm!(bp, "lineToPoint:", NSPoint: NSPoint { x: f64::from(px), y: f64::from(py) });
                        }
                        vm!(bp, "stroke");
                    }
                }
                DrawCmd::FillPolygon { points, color } => {
                    if let Some((first, rest)) = points.split_first() {
                        vm!(ns_color(*color), "set");
                        let bp = idm!(cls("NSBezierPath"), "bezierPath");
                        vm!(bp, "moveToPoint:", NSPoint: NSPoint { x: f64::from(first.0), y: f64::from(first.1) });
                        for &(px, py) in rest {
                            vm!(bp, "lineToPoint:", NSPoint: NSPoint { x: f64::from(px), y: f64::from(py) });
                        }
                        vm!(bp, "closePath");
                        vm!(bp, "fill");
                    }
                }
                DrawCmd::FillEllipse { x, y, w, h, color } => {
                    vm!(ns_color(*color), "set");
                    let bp = idm!(
                        cls("NSBezierPath"),
                        "bezierPathWithOvalInRect:",
                        NSRect: rect(f64::from(*x), f64::from(*y), f64::from(*w), f64::from(*h))
                    );
                    vm!(bp, "fill");
                }
                DrawCmd::StrokeEllipse {
                    x,
                    y,
                    w,
                    h,
                    color,
                    width,
                } => {
                    vm!(ns_color(*color), "set");
                    let bp = idm!(
                        cls("NSBezierPath"),
                        "bezierPathWithOvalInRect:",
                        NSRect: rect(f64::from(*x), f64::from(*y), f64::from(*w), f64::from(*h))
                    );
                    vm!(bp, "setLineWidth:", f64: f64::from(*width));
                    vm!(bp, "stroke");
                }
                DrawCmd::Text {
                    x,
                    y,
                    text,
                    color,
                    size,
                    monospace,
                } => {
                    let font = if *monospace {
                        idm!(cls("NSFont"), "userFixedPitchFontOfSize:", f64: f64::from(*size))
                    } else {
                        idm!(cls("NSFont"), "systemFontOfSize:", f64: f64::from(*size))
                    };
                    let dict = idm!(cls("NSMutableDictionary"), "dictionaryWithCapacity:", usize: 2);
                    if !font.is_null() {
                        let k = unsafe { NSFontAttributeName };
                        if !k.is_null() {
                            vm!(dict, "setObject:forKey:", Id: font, Id: k);
                        }
                    }
                    let fk = unsafe { NSForegroundColorAttributeName };
                    if !fk.is_null() {
                        vm!(dict, "setObject:forKey:", Id: ns_color(*color), Id: fk);
                    }
                    vm!(
                        ns(text),
                        "drawAtPoint:withAttributes:",
                        NSPoint: NSPoint { x: f64::from(*x), y: f64::from(*y) },
                        Id: dict
                    );
                }
                DrawCmd::Image {
                    x,
                    y,
                    w,
                    h,
                    image,
                } => {
                    let nsimg = make_ns_image(image);
                    if !nsimg.is_null() {
                        vm!(
                            nsimg,
                            "drawInRect:fromRect:operation:fraction:",
                            NSRect: rect(f64::from(*x), f64::from(*y), f64::from(*w), f64::from(*h)),
                            NSRect: NSRect::default(),
                            usize: 2, // NSCompositeSourceOver
                            f64: 1.0
                        );
                        release(nsimg);
                    }
                }
                DrawCmd::PushClip { x, y, w, h } => {
                    vm!(cls("NSGraphicsContext"), "saveGraphicsState");
                    let bp = idm!(
                        cls("NSBezierPath"),
                        "bezierPathWithRect:",
                        NSRect: rect(f64::from(*x), f64::from(*y), f64::from(*w), f64::from(*h))
                    );
                    vm!(bp, "addClip");
                    clips += 1;
                }
                DrawCmd::PopClip => {
                    if clips > 0 {
                        vm!(cls("NSGraphicsContext"), "restoreGraphicsState");
                        clips -= 1;
                    }
                }
            }
        }
        while clips > 0 {
            vm!(cls("NSGraphicsContext"), "restoreGraphicsState");
            clips -= 1;
        }
    }));
}

// ------------------------------------------------------------------ RichText (NSTextView + NSTextStorage)

fn make_rich_text(c: &Make, e: &mut Entry) -> Result<()> {
    make_text_area(c, e)?;
    vm!(e.aux, "setRichText:", u8: 1);
    vm!(e.aux, "setEditable:", u8: 0);
    vm!(e.aux, "setSelectable:", u8: 1);
    Ok(())
}

fn span_font(st: &TextStyle) -> Id {
    let base = 13.0 * f64::from(st.scale);
    let mut f = if st.monospace {
        idm!(cls("NSFont"), "userFixedPitchFontOfSize:", f64: base)
    } else if st.bold {
        idm!(cls("NSFont"), "boldSystemFontOfSize:", f64: base)
    } else {
        idm!(cls("NSFont"), "systemFontOfSize:", f64: base)
    };
    let fm = idm!(cls("NSFontManager"), "sharedFontManager");
    if !f.is_null() && !fm.is_null() {
        if st.bold && st.monospace {
            let b = idm!(fm, "convertFont:toHaveTrait:", Id: f, usize: 2); // NSBoldFontMask
            if !b.is_null() {
                f = b;
            }
        }
        if st.italic {
            let it = idm!(fm, "convertFont:toHaveTrait:", Id: f, usize: 1); // NSItalicFontMask
            if !it.is_null() {
                f = it;
            }
        }
    }
    f
}

fn append_spans_to_storage(ts: Id, spans: &[TextSpan]) {
    let one = idm!(cls("NSNumber"), "numberWithInteger:", isize: 1);
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let st = &span.style;
        let dict = idm!(cls("NSMutableDictionary"), "dictionaryWithCapacity:", usize: 6);
        let f = span_font(st);
        let fk = unsafe { NSFontAttributeName };
        if !f.is_null() && !fk.is_null() {
            vm!(dict, "setObject:forKey:", Id: f, Id: fk);
        }
        let fg = st
            .fg
            .or_else(|| st.link.is_some().then_some(Color::rgb(24, 100, 190)));
        if let Some(c) = fg {
            let k = unsafe { NSForegroundColorAttributeName };
            if !k.is_null() {
                vm!(dict, "setObject:forKey:", Id: ns_color(c), Id: k);
            }
        }
        if let Some(c) = st.bg {
            let k = unsafe { NSBackgroundColorAttributeName };
            if !k.is_null() {
                vm!(dict, "setObject:forKey:", Id: ns_color(c), Id: k);
            }
        }
        if st.underline || st.link.is_some() {
            let k = unsafe { NSUnderlineStyleAttributeName };
            if !k.is_null() && !one.is_null() {
                vm!(dict, "setObject:forKey:", Id: one, Id: k);
            }
        }
        if st.strikethrough {
            let k = unsafe { NSStrikethroughStyleAttributeName };
            if !k.is_null() && !one.is_null() {
                vm!(dict, "setObject:forKey:", Id: one, Id: k);
            }
        }
        if let Some(url) = &st.link {
            let k = unsafe { NSLinkAttributeName };
            if !k.is_null() {
                vm!(dict, "setObject:forKey:", Id: ns(url), Id: k);
            }
        }
        let astr = idm!(
            idm!(cls("NSAttributedString"), "alloc"),
            "initWithString:attributes:",
            Id: ns(&span.text),
            Id: dict
        );
        if !astr.is_null() {
            vm!(ts, "appendAttributedString:", Id: astr);
            release(astr);
        }
    }
}

fn prop_rich_spans(e: &Entry, spans: &[TextSpan]) {
    if e.kind != Kind::RichText {
        return;
    }
    let ts = idm!(e.aux, "textStorage");
    if ts.is_null() {
        return;
    }
    vm!(ts, "beginEditing");
    let len = send!(usize, ts, "length");
    if len > 0 {
        vm!(
            ts,
            "deleteCharactersInRange:",
            NSRange: NSRange { location: 0, length: len }
        );
    }
    append_spans_to_storage(ts, spans);
    vm!(ts, "endEditing");
}

fn prop_rich_append(e: &Entry, spans: &[TextSpan]) {
    if e.kind != Kind::RichText {
        return;
    }
    let ts = idm!(e.aux, "textStorage");
    if ts.is_null() {
        return;
    }
    vm!(ts, "beginEditing");
    append_spans_to_storage(ts, spans);
    vm!(ts, "endEditing");
}

fn prop_scroll_rich(e: &Entry, to_end: bool) {
    if e.kind != Kind::RichText {
        return;
    }
    if to_end {
        let ts = idm!(e.aux, "textStorage");
        let len = if ts.is_null() {
            0
        } else {
            send!(usize, ts, "length")
        };
        vm!(
            e.aux,
            "scrollRangeToVisible:",
            NSRange: NSRange { location: len, length: 0 }
        );
    } else {
        vm!(e.aux, "scrollPoint:", NSPoint: NSPoint::default());
    }
}

extern "C" fn on_link_clicked(_t: Id, _c: Sel, tv: Id, link: Id, _idx: usize) -> u8 {
    let mut handled = 0;
    guarded(|| {
        let Some((id, e)) = lookup(tv) else { return };
        if e.kind != Kind::RichText || link.is_null() {
            return;
        }
        let s = if responds(link, "absoluteString") {
            from_ns(idm!(link, "absoluteString"))
        } else {
            from_ns(link)
        };
        if !s.is_empty() {
            core::event(id, Event::LinkClicked(s));
            handled = 1;
        }
    });
    handled
}

/// `Prop::Position`.
fn prop_position(id: WidgetId, e: &Entry, x: i32, y: i32) {
    if e.kind == Kind::Window {
        st(|s| s.placed.insert(id));
        let p = NSPoint {
            x: x as f64,
            y: primary_screen_height() - y as f64,
        };
        vm!(e.obj, "setFrameTopLeftPoint:", NSPoint: p);
    }
}

/// `Prop::MinSize`.
fn prop_min_size(id: WidgetId, e: &Entry, sz: Size) {
    if e.kind == Kind::Window {
        let (mw, mh) = (sz.w.max(0) as f64, sz.h.max(0) as f64);
        st(|s| s.min_size.insert(id, NSSize { w: mw, h: mh }));
        if !st(|s| s.fixed.contains(&id)) {
            vm!(e.obj, "setContentMinSize:", NSSize: NSSize { w: mw, h: mh });
        }
        // AppKit only enforces the minimum on the next resize: grow right away, as
        // the core never lays out below it (and GNUstep would otherwise move the window).
        let cur = client_size(e);
        if cur.w < mw || cur.h < mh {
            resize_window(e.obj, cur.w.max(mw), cur.h.max(mh));
        }
    }
}

/// `Prop::Focus`.
fn prop_focus(e: &Entry) {
    if e.kind == Kind::Window || !is_view_kind(e.kind) {
        return;
    }
    let target = e.control_view();
    let w = idm!(target, "window");
    if !w.is_null() {
        vm!(w, "makeFirstResponder:", Id: target);
    }
}
