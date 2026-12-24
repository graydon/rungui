//! Small plain-data types shared by the public API and the backends.

use std::fmt;

/// Symbolic, never-reused handle to a widget in the registry. `0` is the "dead" id.
/// Plain `u64` inside: `Copy`, `Send`, safe to keep after the widget is destroyed
/// (operations on stale ids are no-ops).
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct WidgetId(pub u64);

impl WidgetId {
    /// The id carried by handles whose creation failed.
    pub const DEAD: WidgetId = WidgetId(0);
}

/// Largest widget extent or coordinate pushed to a backend, in logical pixels. X11 and Win32 keep
/// window-system coordinates in 16 bits, so anything beyond this could not be shown anyway; larger
/// requests are clamped instead of overflowing layout arithmetic or tripping toolkit warnings.
pub(crate) const MAX_PX: i32 = i16::MAX as i32;
/// Largest window client size. Toolkits allocate a backing store for a window, so this is kept to
/// what a real display can have rather than the coordinate limit.
pub(crate) const MAX_WINDOW_PX: i32 = 1 << 14;

/// Rectangle in logical (DPI-independent) pixels; origin top-left, y grows downward.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
}

impl Rect {
    /// A rectangle from its position and size.
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
}

/// Width/height in logical pixels.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct Size {
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
}

impl Size {
    /// A size from its width and height.
    pub const fn new(w: i32, h: i32) -> Size {
        Size { w, h }
    }
}

/// A calendar date in the proleptic Gregorian calendar, years 1753 to 9999 (the range every
/// native calendar control supports).
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Date {
    /// Year, 1753..=9999.
    pub year: i32,
    /// Month, 1..=12.
    pub month: u32,
    /// Day of the month, 1..=31 (as many as the month has).
    pub day: u32,
}

impl Date {
    /// `None` unless this is a real date in the supported years.
    pub fn new(year: i32, month: u32, day: u32) -> Option<Date> {
        let d = Date { year, month, day };
        d.is_valid().then_some(d)
    }
    /// Is this a real date in the supported years?
    pub fn is_valid(&self) -> bool {
        (1753..=9999).contains(&self.year)
            && (1..=12).contains(&self.month)
            && (1..=days_in_month(self.year, self.month)).contains(&self.day)
    }
    /// Today in the user's time zone.
    pub fn today() -> Date {
        crate::core::today()
    }
    /// The date of a Unix timestamp in UTC (the fallback for backends that cannot tell the local date).
    pub(crate) fn from_unix_utc(secs: i64) -> Date {
        // Howard Hinnant's civil-from-days
        let z = secs.div_euclid(86_400) + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
        Date { year: year.clamp(1753, 9999), month, day }
    }
}

/// How many days `month` of `year` has (0 for a month outside 1..=12).
pub(crate) fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// Errors. Constructors never return these (they yield a dead handle and record the error,
/// see [`crate::last_error`]); fallible entry points such as `App::new` do.
#[derive(Clone, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Error {
    /// The platform backend does not implement this (or is a stub).
    Unsupported,
    /// `App::new` was already called on this thread.
    AlreadyInitialized,
    /// `App::new` has not been called on this thread (or wrong thread).
    NotInitialized,
    /// Stale or wrongly-typed id / parent.
    InvalidHandle,
    /// A built-in limit was hit, e.g. widgets nested deeper than [`crate::MAX_NESTING`].
    LimitExceeded,
    /// Backend-specific failure message.
    Backend(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported => write!(f, "not supported by this backend"),
            Error::AlreadyInitialized => write!(f, "rungui already initialized on this thread"),
            Error::NotInitialized => write!(f, "rungui not initialized on this thread"),
            Error::InvalidHandle => write!(f, "invalid or stale widget handle"),
            Error::LimitExceeded => write!(f, "widget nesting limit exceeded"),
            Error::Backend(s) => write!(f, "backend error: {s}"),
        }
    }
}
impl std::error::Error for Error {}
/// `std::result::Result` with this crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Raw native object, for users who want to write platform-specific code.
/// The payload is the pointer value (GtkWidget*, HWND/HMENU, NSView*/NSWindow*/NSMenu*...).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum NativeHandle {
    /// A `GtkWidget*` (or `GtkMenuItem*` for menus).
    Gtk(usize),
    /// An `HWND` (or `HMENU` for menus).
    Win32(usize),
    /// An `NSView*`, `NSWindow*` or `NSMenu*`.
    Cocoa(usize),
}

impl NativeHandle {
    /// The raw pointer value.
    pub fn ptr(self) -> usize {
        match self {
            NativeHandle::Gtk(p) | NativeHandle::Win32(p) | NativeHandle::Cocoa(p) => p,
        }
    }
}

/// Cross-axis alignment of a child inside its stack/grid cell.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum Align {
    /// Place at the start (left, or top) of the cell.
    Start,
    /// Center in the cell.
    Center,
    /// Place at the end (right, or bottom) of the cell.
    End,
    #[default]
    /// Stretch to fill the cell (the default).
    Fill,
}

/// Straight (non-premultiplied) RGBA8 pixels, row-major, `rgba.len() == w*h*4`.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ImageData {
    /// Width in pixels.
    pub w: u32,
    /// Height in pixels.
    pub h: u32,
    /// `w * h * 4` bytes: red, green, blue, alpha per pixel.
    pub rgba: Vec<u8>,
}

/// Largest image edge accepted, in pixels. Keeps `w * h * 4` far from overflow on every target and
/// well inside what the toolkits can allocate.
pub const MAX_IMAGE_EDGE: u32 = 1 << 15;

impl ImageData {
    /// Is the pixel buffer exactly `w * h * 4` bytes, with both edges in `1..=MAX_IMAGE_EDGE`?
    /// Invalid images are shown as "no image" by every backend.
    pub fn is_valid(&self) -> bool {
        (1..=MAX_IMAGE_EDGE).contains(&self.w)
            && (1..=MAX_IMAGE_EDGE).contains(&self.h)
            && self.rgba.len() as u64 == u64::from(self.w) * u64::from(self.h) * 4
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[non_exhaustive]
/// Which icon a message box shows.
pub enum MessageKind {
    /// Information.
    Info,
    /// Warning.
    Warning,
    /// Error.
    Error,
    /// A question.
    Question,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[non_exhaustive]
/// Which buttons a message box offers.
pub enum Buttons {
    /// Just "OK".
    Ok,
    /// "OK" and "Cancel".
    OkCancel,
    /// "Yes" and "No".
    YesNo,
    /// "Yes", "No" and "Cancel".
    YesNoCancel,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[non_exhaustive]
/// The button a message box was answered with.
pub enum Answer {
    /// "OK".
    Ok,
    /// "Cancel" (also what closing the box counts as when it has one).
    Cancel,
    /// "Yes".
    Yes,
    /// "No".
    No,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
/// What a file dialog is for.
pub enum FileMode {
    /// Choose one existing file.
    Open,
    /// Choose several existing files.
    OpenMany,
    /// Choose where to save.
    Save,
    /// Choose a directory.
    PickFolder,
}

/// A modal message box request (title/text are UTF-8).
#[derive(Clone, Debug)]
pub struct MessageSpec {
    /// Which icon to show.
    pub kind: MessageKind,
    /// Which buttons to offer.
    pub buttons: Buttons,
    /// Window title.
    pub title: String,
    /// Message text.
    pub text: String,
}

/// A modal file dialog request. `filters` are (label, extensions without dot); empty = all files.
#[derive(Clone, Debug)]
pub struct FileSpec {
    /// What the dialog is for.
    pub mode: FileMode,
    /// Dialog title.
    pub title: String,
    /// (label, extensions) pairs; empty means all files.
    pub filters: Vec<(String, Vec<String>)>,
    /// Directory to start in.
    pub initial_dir: Option<String>,
    /// Suggested file name.
    pub initial_name: Option<String>,
}

/// Parsed keyboard accelerator such as "Ctrl+Shift+S". `ctrl` means the platform's primary
/// modifier (Command on macOS). `key` is an upper-case char or a named key ("F5", "Enter",
/// "Esc", "Del", "Tab", "Space", "Left", ...).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Accel {
    /// The platform's primary modifier (Command on macOS).
    pub ctrl: bool,
    /// Shift.
    pub shift: bool,
    /// Alt (Option on macOS).
    pub alt: bool,
    /// The key: an upper-case character or a name such as "F5" or "ENTER".
    pub key: String,
}

impl Accel {
    /// Parse "Ctrl+Shift+S", "Alt+F4", "F5", "Cmd+Q" (Cmd/Meta/Super count as Ctrl). `None` if empty.
    pub fn parse(s: &str) -> Option<Accel> {
        let mut a = Accel::default();
        for part in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "cmd" | "command" | "meta" | "super" => a.ctrl = true,
                "shift" => a.shift = true,
                "alt" | "option" | "opt" => a.alt = true,
                _ => a.key = part.to_uppercase(),
            }
        }
        if a.key.is_empty() { None } else { Some(a) }
    }
}

/// Horizontal text alignment of a [`Column`].
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum ColumnAlign {
    #[default]
    /// Left aligned (the default).
    Left,
    /// Centered.
    Center,
    /// Right aligned.
    Right,
}

/// One column of a table. `width` is in logical pixels (initial width; the user may resize).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Column {
    /// Header text.
    pub title: String,
    /// Initial width in logical pixels.
    pub width: i32,
    /// Alignment of the cells.
    pub align: ColumnAlign,
    /// Header click emits `Event::ColumnClicked` (headers of non-sortable columns may still be
    /// clickable natively; the core forwards the event either way).
    pub sortable: bool,
}

impl Column {
    /// A left-aligned, 100 pixel wide, unsortable column with this header.
    pub fn new(title: &str) -> Column {
        Column {
            title: title.to_string(),
            width: 100,
            align: ColumnAlign::Left,
            sortable: false,
        }
    }
    /// Initial width in logical pixels, clamped to `1..=32767`.
    pub fn width(mut self, w: i32) -> Self {
        self.width = w.clamp(1, MAX_PX);
        self
    }
    /// Set the alignment of the cells.
    pub fn align(mut self, a: ColumnAlign) -> Self {
        self.align = a;
        self
    }
    /// Say whether clicking the header reports `on_column_click`.
    pub fn sortable(mut self, s: bool) -> Self {
        self.sortable = s;
        self
    }
}

/// Handle to a node of a [`crate::Tree`]. Globally unique, never reused; `0` is the dead id
/// returned when an insertion failed.
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct TreeNodeId(pub u64);

/// One flattened tree row as sent to the backend in `Prop::TreeRows`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TreeRow {
    /// Opaque node id (`TreeNodeId.0`); echoed back in tree events.
    pub node: u64,
    /// 0 for roots.
    pub depth: u32,
    /// The node's text.
    pub text: String,
    /// Whether the node is expanded.
    pub expanded: bool,
    /// True if the node has children OR is flagged as lazily loadable (show an expander).
    pub has_children: bool,
}

/// One node returned by a virtual [`crate::Tree`] data source (see [`crate::Tree::set_data_source`]).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct VirtualTreeItem {
    /// Stable, non-zero application key that becomes the node's [`TreeNodeId`].
    /// Entries with `key == 0` or duplicate keys are ignored.
    pub key: u64,
    /// Display label.
    pub text: String,
    /// Whether this node can be expanded (shows an expander arrow; its children are loaded lazily).
    pub has_children: bool,
}

impl VirtualTreeItem {
    /// Construct a virtual tree item with key, display text, and expandability flag.
    pub fn new(key: u64, text: impl Into<String>, has_children: bool) -> VirtualTreeItem {
        VirtualTreeItem {
            key,
            text: text.into(),
            has_children,
        }
    }
}

/// Direction of a [`crate::Splitter`]: `Horizontal` puts the panes side by side (left | right,
/// mirrored under RTL) with a vertical sash between them; `Vertical` stacks them (top / bottom).
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum Orientation {
    #[default]
    /// Panes side by side (left | right), separated by a vertical sash.
    Horizontal,
    /// Panes stacked (top / bottom), separated by a horizontal sash.
    Vertical,
}

/// Straight (non-premultiplied) sRGB color with alpha (`0..=255` per channel).
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Color {
    /// Red channel (`0..=255`).
    pub r: u8,
    /// Green channel (`0..=255`).
    pub g: u8,
    /// Blue channel (`0..=255`).
    pub b: u8,
    /// Alpha channel (`0` = transparent, `255` = opaque).
    pub a: u8,
}

impl Color {
    /// Fully transparent black.
    pub const TRANSPARENT: Color = Color::rgba(0, 0, 0, 0);
    /// Opaque black.
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    /// Opaque white.
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    /// Medium gray.
    pub const GRAY: Color = Color::rgb(128, 128, 128);
    /// Light gray.
    pub const LIGHT_GRAY: Color = Color::rgb(220, 220, 220);
    /// Dark gray.
    pub const DARK_GRAY: Color = Color::rgb(64, 64, 64);
    /// Red.
    pub const RED: Color = Color::rgb(220, 50, 47);
    /// Green.
    pub const GREEN: Color = Color::rgb(46, 160, 67);
    /// Blue.
    pub const BLUE: Color = Color::rgb(38, 139, 210);
    /// Yellow.
    pub const YELLOW: Color = Color::rgb(212, 167, 44);
    /// Cyan.
    pub const CYAN: Color = Color::rgb(42, 161, 152);
    /// Orange.
    pub const ORANGE: Color = Color::rgb(203, 75, 22);

    /// Opaque color from RGB bytes.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }
    /// Color from RGBA bytes.
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }
    /// Opaque color from a `0xRRGGBB` hex integer.
    pub const fn from_hex(hex: u32) -> Color {
        Color::rgb(((hex >> 16) & 0xff) as u8, ((hex >> 8) & 0xff) as u8, (hex & 0xff) as u8)
    }
}

/// Mouse button reported by [`crate::Canvas`] pointer callbacks.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum MouseButton {
    /// Primary (left) mouse button.
    Left,
    /// Secondary (right) mouse button.
    Right,
    /// Middle mouse button.
    Middle,
}

/// One portable 2D drawing command in a [`crate::Canvas`] display list (built with [`Painter`]).
/// All coordinates and sizes are logical pixels (origin top-left) and sanitized finite numbers.
#[derive(Clone, PartialEq, Debug)]
#[non_exhaustive]
pub enum DrawCmd {
    /// Fill the entire canvas with a solid color.
    Clear(Color),
    /// Fill an axis-aligned rectangle.
    FillRect {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Width.
        w: f32,
        /// Height.
        h: f32,
        /// Fill color.
        color: Color,
    },
    /// Stroke an axis-aligned rectangle outline.
    StrokeRect {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Width.
        w: f32,
        /// Height.
        h: f32,
        /// Stroke color.
        color: Color,
        /// Line width in logical pixels.
        width: f32,
    },
    /// Fill a rounded rectangle.
    FillRoundedRect {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Width.
        w: f32,
        /// Height.
        h: f32,
        /// Corner radius.
        radius: f32,
        /// Fill color.
        color: Color,
    },
    /// Stroke a rounded rectangle outline.
    StrokeRoundedRect {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Width.
        w: f32,
        /// Height.
        h: f32,
        /// Corner radius.
        radius: f32,
        /// Stroke color.
        color: Color,
        /// Line width in logical pixels.
        width: f32,
    },
    /// Draw a straight line segment.
    Line {
        /// Start x.
        x1: f32,
        /// Start y.
        y1: f32,
        /// End x.
        x2: f32,
        /// End y.
        y2: f32,
        /// Stroke color.
        color: Color,
        /// Line width in logical pixels.
        width: f32,
    },
    /// Draw an open connected sequence of line segments.
    Polyline {
        /// Vertices in logical pixels (at least 2).
        points: Vec<(f32, f32)>,
        /// Stroke color.
        color: Color,
        /// Line width in logical pixels.
        width: f32,
    },
    /// Fill a closed polygon.
    FillPolygon {
        /// Vertices in logical pixels (at least 3).
        points: Vec<(f32, f32)>,
        /// Fill color.
        color: Color,
    },
    /// Fill an ellipse inscribed in `(x, y, w, h)`.
    FillEllipse {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Width.
        w: f32,
        /// Height.
        h: f32,
        /// Fill color.
        color: Color,
    },
    /// Stroke an ellipse inscribed in `(x, y, w, h)`.
    StrokeEllipse {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Width.
        w: f32,
        /// Height.
        h: f32,
        /// Stroke color.
        color: Color,
        /// Line width in logical pixels.
        width: f32,
    },
    /// Draw single-line text with top-left origin at `(x, y)`.
    Text {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// UTF-8 text.
        text: String,
        /// Text color.
        color: Color,
        /// Font size in logical points (`4.0..=256.0`).
        size: f32,
        /// Use a fixed-pitch font when `true`.
        monospace: bool,
    },
    /// Draw an RGBA image scaled to `(x, y, w, h)`.
    Image {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Target width.
        w: f32,
        /// Target height.
        h: f32,
        /// Valid RGBA pixel data.
        image: ImageData,
    },
    /// Push a rectangular clip region intersected with the current clip.
    PushClip {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Width.
        w: f32,
        /// Height.
        h: f32,
    },
    /// Restore the clip region prior to the matching [`DrawCmd::PushClip`].
    PopClip,
}

/// Maximum drawing commands retained in one [`Painter`] frame.
const MAX_DRAW_CMDS: usize = 100_000;
/// Maximum vertices per polyline or polygon command.
const MAX_DRAW_POINTS: usize = 32_768;
/// Maximum clip nesting depth.
const MAX_CLIP_DEPTH: u32 = 32;

fn coord(v: f32) -> Option<f32> {
    v.is_finite().then(|| v.clamp(-(MAX_PX as f32), MAX_PX as f32))
}
fn extent(v: f32) -> Option<f32> {
    (v.is_finite() && v > 0.0).then(|| v.min(MAX_PX as f32))
}
fn stroke_width(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.5, 128.0)
    } else {
        1.0
    }
}

/// Portable 2D drawing builder passed to [`crate::Canvas::draw`] and [`crate::Canvas::on_paint`].
///
/// Non-finite coordinates, degenerate shapes and unmatched clip pops are ignored so callers can
/// never trigger backend panics or graphics state corruption.
#[derive(Clone, Debug, Default)]
pub struct Painter {
    cmds: Vec<DrawCmd>,
    clip_depth: u32,
}

impl Painter {
    /// An empty painter.
    pub fn new() -> Painter {
        Painter::default()
    }
    fn push(&mut self, cmd: DrawCmd) {
        if self.cmds.len() < MAX_DRAW_CMDS {
            self.cmds.push(cmd);
        }
    }
    /// Fill the entire canvas with `color`.
    pub fn clear(&mut self, color: Color) {
        self.push(DrawCmd::Clear(color));
    }
    /// Fill an axis-aligned rectangle.
    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        if let (Some(x), Some(y), Some(w), Some(h)) = (coord(x), coord(y), extent(w), extent(h)) {
            self.push(DrawCmd::FillRect { x, y, w, h, color });
        }
    }
    /// Stroke an axis-aligned rectangle outline.
    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color, width: f32) {
        if let (Some(x), Some(y), Some(w), Some(h)) = (coord(x), coord(y), extent(w), extent(h)) {
            self.push(DrawCmd::StrokeRect {
                x,
                y,
                w,
                h,
                color,
                width: stroke_width(width),
            });
        }
    }
    /// Fill a rounded rectangle (`radius` clamped to half the shorter side).
    pub fn fill_rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color) {
        if let (Some(x), Some(y), Some(w), Some(h)) = (coord(x), coord(y), extent(w), extent(h)) {
            let r = if radius.is_finite() {
                radius.clamp(0.0, (w.min(h)) * 0.5)
            } else {
                0.0
            };
            self.push(DrawCmd::FillRoundedRect {
                x,
                y,
                w,
                h,
                radius: r,
                color,
            });
        }
    }
    /// Stroke a rounded rectangle outline.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        color: Color,
        width: f32,
    ) {
        if let (Some(x), Some(y), Some(w), Some(h)) = (coord(x), coord(y), extent(w), extent(h)) {
            let r = if radius.is_finite() {
                radius.clamp(0.0, (w.min(h)) * 0.5)
            } else {
                0.0
            };
            self.push(DrawCmd::StrokeRoundedRect {
                x,
                y,
                w,
                h,
                radius: r,
                color,
                width: stroke_width(width),
            });
        }
    }
    /// Draw a straight line segment from `(x1, y1)` to `(x2, y2)`.
    pub fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Color, width: f32) {
        if let (Some(x1), Some(y1), Some(x2), Some(y2)) =
            (coord(x1), coord(y1), coord(x2), coord(y2))
        {
            self.push(DrawCmd::Line {
                x1,
                y1,
                x2,
                y2,
                color,
                width: stroke_width(width),
            });
        }
    }
    /// Draw an open polyline connecting `points`.
    pub fn polyline(&mut self, points: &[(f32, f32)], color: Color, width: f32) {
        let pts: Vec<(f32, f32)> = points
            .iter()
            .take(MAX_DRAW_POINTS)
            .filter_map(|&(x, y)| Some((coord(x)?, coord(y)?)))
            .collect();
        if pts.len() >= 2 {
            self.push(DrawCmd::Polyline {
                points: pts,
                color,
                width: stroke_width(width),
            });
        }
    }
    /// Fill a closed polygon defined by `points`.
    pub fn fill_polygon(&mut self, points: &[(f32, f32)], color: Color) {
        let pts: Vec<(f32, f32)> = points
            .iter()
            .take(MAX_DRAW_POINTS)
            .filter_map(|&(x, y)| Some((coord(x)?, coord(y)?)))
            .collect();
        if pts.len() >= 3 {
            self.push(DrawCmd::FillPolygon { points: pts, color });
        }
    }
    /// Fill an ellipse inscribed in `(x, y, w, h)`.
    pub fn fill_ellipse(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        if let (Some(x), Some(y), Some(w), Some(h)) = (coord(x), coord(y), extent(w), extent(h)) {
            self.push(DrawCmd::FillEllipse { x, y, w, h, color });
        }
    }
    /// Stroke an ellipse inscribed in `(x, y, w, h)`.
    pub fn stroke_ellipse(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color, width: f32) {
        if let (Some(x), Some(y), Some(w), Some(h)) = (coord(x), coord(y), extent(w), extent(h)) {
            self.push(DrawCmd::StrokeEllipse {
                x,
                y,
                w,
                h,
                color,
                width: stroke_width(width),
            });
        }
    }
    /// Convenience: fill a circle centered at `(cx, cy)` with radius `r`.
    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        if r.is_finite() && r > 0.0 {
            self.fill_ellipse(cx - r, cy - r, r * 2.0, r * 2.0, color);
        }
    }
    /// Convenience: stroke a circle centered at `(cx, cy)` with radius `r`.
    pub fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, color: Color, width: f32) {
        if r.is_finite() && r > 0.0 {
            self.stroke_ellipse(cx - r, cy - r, r * 2.0, r * 2.0, color, width);
        }
    }
    /// Draw text with its top-left corner at `(x, y)` at `size` points.
    pub fn text(&mut self, x: f32, y: f32, text: &str, color: Color, size: f32, monospace: bool) {
        if text.is_empty() {
            return;
        }
        if let (Some(x), Some(y)) = (coord(x), coord(y)) {
            let size = if size.is_finite() {
                size.clamp(4.0, 256.0)
            } else {
                12.0
            };
            self.push(DrawCmd::Text {
                x,
                y,
                text: text.to_string(),
                color,
                size,
                monospace,
            });
        }
    }
    /// Draw a valid [`ImageData`] scaled into `(x, y, w, h)`.
    pub fn image(&mut self, x: f32, y: f32, w: f32, h: f32, image: &ImageData) {
        if !image.is_valid() {
            return;
        }
        if let (Some(x), Some(y), Some(w), Some(h)) = (coord(x), coord(y), extent(w), extent(h)) {
            self.push(DrawCmd::Image {
                x,
                y,
                w,
                h,
                image: image.clone(),
            });
        }
    }
    /// Push a rectangular clip region (automatically balanced when the frame finishes).
    pub fn push_clip(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if self.clip_depth >= MAX_CLIP_DEPTH {
            return;
        }
        if let (Some(x), Some(y), Some(w), Some(h)) = (coord(x), coord(y), extent(w), extent(h)) {
            self.clip_depth += 1;
            self.push(DrawCmd::PushClip { x, y, w, h });
        }
    }
    /// Pop the most recent clip region (no-op if none active).
    pub fn pop_clip(&mut self) {
        if self.clip_depth > 0 {
            self.clip_depth -= 1;
            self.push(DrawCmd::PopClip);
        }
    }
    /// Inspect the recorded drawing commands.
    pub fn commands(&self) -> &[DrawCmd] {
        &self.cmds
    }
    /// Finalize the display list, balancing any unclosed `push_clip` calls.
    pub(crate) fn finish(mut self) -> Vec<DrawCmd> {
        while self.clip_depth > 0 {
            self.clip_depth -= 1;
            self.cmds.push(DrawCmd::PopClip);
        }
        self.cmds
    }
}

/// Visual style of one [`TextSpan`] in a [`crate::RichText`] widget.
#[derive(Clone, PartialEq, Debug)]
pub struct TextStyle {
    /// Optional foreground (text) color; `None` uses the platform default (or link color for links).
    pub fg: Option<Color>,
    /// Optional background highlight color.
    pub bg: Option<Color>,
    /// Bold weight.
    pub bold: bool,
    /// Italic style.
    pub italic: bool,
    /// Underline decoration.
    pub underline: bool,
    /// Strikethrough decoration.
    pub strikethrough: bool,
    /// Fixed-pitch font.
    pub monospace: bool,
    /// Font size scale relative to the default UI font (`0.5..=4.0`, default `1.0`).
    pub scale: f32,
    /// Optional hyperlink target; makes the span clickable and fires [`crate::RichText::on_link`].
    pub link: Option<String>,
}

impl Default for TextStyle {
    fn default() -> Self {
        TextStyle {
            fg: None,
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            monospace: false,
            scale: 1.0,
            link: None,
        }
    }
}

impl TextStyle {
    /// Default unstyled text.
    pub fn new() -> TextStyle {
        TextStyle::default()
    }
    /// Set foreground color.
    pub fn fg(mut self, c: Color) -> Self {
        self.fg = Some(c);
        self
    }
    /// Set background highlight color.
    pub fn bg(mut self, c: Color) -> Self {
        self.bg = Some(c);
        self
    }
    /// Enable bold weight.
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
    /// Enable italic style.
    pub fn italic(mut self) -> Self {
        self.italic = true;
        self
    }
    /// Enable underline.
    pub fn underline(mut self) -> Self {
        self.underline = true;
        self
    }
    /// Enable strikethrough.
    pub fn strikethrough(mut self) -> Self {
        self.strikethrough = true;
        self
    }
    /// Use fixed-pitch font.
    pub fn monospace(mut self) -> Self {
        self.monospace = true;
        self
    }
    /// Relative font scale, clamped to `0.5..=4.0`.
    pub fn scale(mut self, s: f32) -> Self {
        self.scale = if s.is_finite() {
            s.clamp(0.5, 4.0)
        } else {
            1.0
        };
        self
    }
    /// Mark this span as a clickable hyperlink targeting `url` (non-empty).
    pub fn link(mut self, url: impl Into<String>) -> Self {
        let u = url.into();
        if !u.is_empty() {
            self.link = Some(u);
            self.underline = true;
        }
        self
    }
    /// Return a normalized copy with finite clamped `scale`.
    pub(crate) fn normalized(mut self) -> Self {
        self.scale = if self.scale.is_finite() {
            self.scale.clamp(0.5, 4.0)
        } else {
            1.0
        };
        if self.link.as_deref() == Some("") {
            self.link = None;
        }
        self
    }
}

/// One styled run of text in a [`crate::RichText`] document.
#[derive(Clone, PartialEq, Debug)]
pub struct TextSpan {
    /// UTF-8 text of the run.
    pub text: String,
    /// Visual style and optional link target.
    pub style: TextStyle,
}

impl TextSpan {
    /// An unstyled text run.
    pub fn plain(text: impl Into<String>) -> TextSpan {
        TextSpan {
            text: text.into(),
            style: TextStyle::default(),
        }
    }
    /// A styled text run.
    pub fn styled(text: impl Into<String>, style: TextStyle) -> TextSpan {
        TextSpan {
            text: text.into(),
            style: style.normalized(),
        }
    }
}

/// Convenience builder for structured [`crate::RichText`] documents (headings, paragraphs, quotes,
/// code blocks, colored badges, and clickable links).
#[derive(Clone, Debug, Default)]
pub struct RichDoc {
    spans: Vec<TextSpan>,
}

impl RichDoc {
    /// Start an empty document.
    pub fn new() -> RichDoc {
        RichDoc::default()
    }
    /// Append plain text.
    pub fn plain(&mut self, text: impl Into<String>) -> &mut Self {
        let s = text.into();
        if !s.is_empty() {
            self.spans.push(TextSpan::plain(s));
        }
        self
    }
    /// Append styled text.
    pub fn styled(&mut self, text: impl Into<String>, style: TextStyle) -> &mut Self {
        let s = text.into();
        if !s.is_empty() {
            self.spans.push(TextSpan::styled(s, style));
        }
        self
    }
    /// Append a newline.
    pub fn newline(&mut self) -> &mut Self {
        self.spans.push(TextSpan::plain("\n"));
        self
    }
    /// Append a heading (`level`: 1 = largest, 2 = medium, 3+ = subheading) followed by a blank line.
    pub fn heading(&mut self, level: u8, text: &str) -> &mut Self {
        let scale = match level {
            0 | 1 => 1.6,
            2 => 1.32,
            _ => 1.15,
        };
        self.styled(format!("{text}\n\n"), TextStyle::new().bold().scale(scale))
    }
    /// Append a body paragraph followed by a blank line.
    pub fn paragraph(&mut self, text: &str) -> &mut Self {
        self.plain(format!("{text}\n\n"))
    }
    /// Append an italic indented blockquote line.
    pub fn quote(&mut self, text: &str) -> &mut Self {
        self.styled(
            format!("  │ {text}\n"),
            TextStyle::new().italic().fg(Color::rgb(96, 108, 120)),
        )
    }
    /// Append a monospace preformatted code block.
    pub fn code_block(&mut self, code: &str) -> &mut Self {
        let content = if code.ends_with('\n') {
            format!("{code}\n")
        } else {
            format!("{code}\n\n")
        };
        self.styled(
            content,
            TextStyle::new()
                .monospace()
                .bg(Color::rgb(242, 244, 248))
                .fg(Color::rgb(30, 41, 59)),
        )
    }
    /// Append a clickable hyperlink.
    pub fn link(&mut self, label: &str, target: &str) -> &mut Self {
        self.styled(
            label,
            TextStyle::new()
                .fg(Color::rgb(24, 100, 190))
                .link(target),
        )
    }
    /// Borrow the accumulated spans.
    pub fn spans(&self) -> &[TextSpan] {
        &self.spans
    }
    /// Consume into the owned span vector.
    pub fn into_spans(self) -> Vec<TextSpan> {
        self.spans
    }
}
