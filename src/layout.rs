//! Rust-side layout: stacks (HBox/VBox, also used by Window/Page/GroupBox as vertical stacks)
//! and grids, computed from backend-reported preferred sizes. Pure functions over the registry;
//! `compute` returns the `Bounds` the core must push to the backend (only those that changed).
//!
//! Space model: along the stack axis children get their natural size, plus a share of leftover
//! space proportional to `expand`; across the axis they follow `Align` (default Fill).
//! Hidden children take no space. Layout never shrinks below natural sizes (content overflows
//! rather than being squeezed), keeping the algorithm tiny and predictable.

use crate::backend::{Backend, Kind, Native as B, Prop};
use crate::core::{Node, Registry, panes_of};
use crate::types::*;
use std::collections::HashMap;

/// What layout pushes: `Prop::Bounds`, plus `Prop::Visible` for splitter sashes.
type Out = Vec<(WidgetId, Prop<'static>)>;

thread_local! {
    static RTL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Natural sizes measured during the current `compute` pass. Arranging a container re-measures
    /// its children, so without this a deep tree costs O(nodes x depth) backend queries. Nothing
    /// `measure` reads changes while a pass runs, so a node is measured once per pass.
    static MEASURED: std::cell::RefCell<Option<HashMap<WidgetId, Size>>> = const { std::cell::RefCell::new(None) };
}

/// Enables the measure cache for its lifetime (one layout pass).
struct MeasurePass;
impl MeasurePass {
    fn begin() -> MeasurePass {
        MEASURED.with(|m| *m.borrow_mut() = Some(HashMap::new()));
        MeasurePass
    }
}
impl Drop for MeasurePass {
    fn drop(&mut self) {
        MEASURED.with(|m| *m.borrow_mut() = None);
    }
}

/// Mirror horizontal placement (right-to-left locales). The caller must relayout.
pub fn set_rtl(v: bool) {
    RTL.with(|c| c.set(v));
}
fn rtl() -> bool {
    RTL.with(|c| c.get())
}
pub fn is_rtl() -> bool {
    rtl()
}

/// The visible panes of a splitter (at most two).
fn split_panes(r: &Registry, id: WidgetId) -> Vec<WidgetId> {
    let Some(n) = r.nodes.get(&id) else {
        return vec![];
    };
    panes_of(r, n)
        .into_iter()
        .filter(|c| r.nodes.get(c).is_some_and(|c| c.visible))
        .take(2)
        .collect()
}

fn visible_children(r: &Registry, id: WidgetId) -> Vec<WidgetId> {
    r.nodes.get(&id).map_or_else(Vec::new, |n| {
        n.children
            .iter()
            .copied()
            .filter(|c| {
                r.nodes
                    .get(c)
                    .is_some_and(|c| c.visible && c.kind.in_layout())
            })
            .collect()
    })
}

/// One placed child of a grid: `(child, col, row, colspan, rowspan)`.
type GridCell = (WidgetId, usize, usize, usize, usize);

/// Resolved grid cells plus (ncols, nrows).
fn grid_cells(r: &Registry, id: WidgetId) -> (Vec<GridCell>, usize, usize) {
    let cols = r.nodes.get(&id).map_or(1, |n| n.lay.cols.max(1));
    let mut next = 0usize;
    let mut cells = vec![];
    for c in visible_children(r, id) {
        let Some(cn) = r.nodes.get(&c) else { continue };
        let (col, row, cs, rs) = match cn.lay.cell {
            Some((a, b, cs, rs)) => (a, b, cs.max(1), rs.max(1)),
            None => {
                let p = (next % cols, next / cols, 1, 1);
                next = next.saturating_add(1);
                p
            }
        };
        cells.push((c, col, row, cs, rs));
    }
    let nc = cells
        .iter()
        .map(|c| c.1.saturating_add(c.3))
        .max()
        .unwrap_or(0)
        .max(cols.min(cells.len()));
    let nr = cells
        .iter()
        .map(|c| c.2.saturating_add(c.4))
        .max()
        .unwrap_or(0);
    (cells, nc, nr)
}

/// Per-axis (columns, rows) track values of a grid.
type Tracks<T> = [Vec<T>; 2];

/// Sum of track sizes plus the gaps between them (saturating).
fn track_total(tracks: &[i32], spacing: i32) -> i32 {
    tracks
        .iter()
        .fold(gaps(spacing, tracks.len()), |acc, &t| acc.saturating_add(t))
}

/// Column widths / row heights and expand weights of a grid.
fn grid_tracks(r: &Registry, id: WidgetId) -> (Vec<GridCell>, Tracks<i32>, Tracks<f32>) {
    let (cells, nc, nr) = grid_cells(r, id);
    let mut size = [vec![0; nc], vec![0; nr]];
    let mut exp = [vec![0.0f32; nc], vec![0.0f32; nr]];
    let sp = r.nodes.get(&id).map_or(0, |n| n.lay.spacing);
    for pass_span in [false, true] {
        for &(c, col, row, cs, rs) in &cells {
            if (cs > 1 || rs > 1) != pass_span {
                continue;
            }
            let m = measure(r, c);
            let e = r.nodes.get(&c).map_or(0.0, |n| n.lay.expand);
            for (axis, (start, span, need)) in
                [(col, cs, m.w), (row, rs, m.h)].into_iter().enumerate()
            {
                let end = start.saturating_add(span.saturating_sub(1));
                if end >= size[axis].len() {
                    continue;
                }
                let have = track_total(&size[axis][start..=end], sp);
                if need > have {
                    // spanning cells grow their last track
                    size[axis][end] = size[axis][end].saturating_add(need.saturating_sub(have));
                }
                if !pass_span {
                    exp[axis][start] = exp[axis][start].max(e);
                }
            }
        }
    }
    (cells, size, exp)
}

fn is_horizontal(k: Kind) -> bool {
    k == Kind::HBox
}

/// Total spacing between `n` children.
fn gaps(spacing: i32, n: usize) -> i32 {
    spacing.saturating_mul(n.saturating_sub(1).min(i32::MAX as usize) as i32)
}

/// Size needed by the children (no padding, no chrome).
fn measure_children(r: &Registry, id: WidgetId, n: &Node) -> Size {
    let sp = n.lay.spacing;
    if let Some(split) = n.split() {
        // natural: first pane at the requested position (else natural), sash, second pane
        let horiz = split.orient == Orientation::Horizontal;
        let ms: Vec<Size> = split_panes(r, id).iter().map(|c| measure(r, *c)).collect();
        let along = |m: &Size| if horiz { m.w } else { m.h };
        let across = |m: &Size| if horiz { m.h } else { m.w };
        let mut main = 0i32;
        for (i, m) in ms.iter().enumerate() {
            let a = if i == 0 && ms.len() == 2 {
                split.pos.unwrap_or(along(m))
            } else {
                along(m)
            };
            main = main.saturating_add(a.max(if i == 0 { split.min.0 } else { split.min.1 }));
        }
        if ms.len() == 2 && split.pos.is_none() {
            // no requested position: layout splits evenly, so both panes need the larger share
            let big = ms
                .iter()
                .map(along)
                .chain([split.min.0, split.min.1])
                .max()
                .unwrap_or(0);
            main = big.saturating_mul(2);
        }
        if ms.len() == 2 {
            main = main.saturating_add(sp);
        }
        let cross = ms.iter().map(across).max().unwrap_or(0);
        return if horiz {
            Size::new(main, cross)
        } else {
            Size::new(cross, main)
        };
    }
    if n.kind == Kind::Grid {
        let (_, size, _) = grid_tracks(r, id);
        return Size::new(track_total(&size[0], sp), track_total(&size[1], sp));
    }
    let kids = visible_children(r, id);
    let (mut main, mut cross) = (0i32, 0i32);
    for c in &kids {
        let m = measure(r, *c);
        let (a, b) = if is_horizontal(n.kind) {
            (m.w, m.h)
        } else {
            (m.h, m.w)
        };
        main = main.saturating_add(a);
        cross = cross.max(b);
    }
    main = main.saturating_add(gaps(sp, kids.len()));
    if is_horizontal(n.kind) {
        Size::new(main, cross)
    } else {
        Size::new(cross, main)
    }
}

/// Natural size of a widget (honouring min/fixed size); cached for the duration of a pass.
fn measure(r: &Registry, id: WidgetId) -> Size {
    let cached = MEASURED.with(|m| m.borrow().as_ref().and_then(|m| m.get(&id).copied()));
    if let Some(s) = cached {
        return s;
    }
    let s = measure_uncached(r, id);
    MEASURED.with(|m| {
        if let Some(m) = m.borrow_mut().as_mut() {
            m.insert(id, s);
        }
    });
    s
}

fn measure_uncached(r: &Registry, id: WidgetId) -> Size {
    let Some(n) = r.nodes.get(&id) else {
        return Size::default();
    };
    let pad = n.lay.padding.saturating_mul(2);
    let mut s = match n.kind {
        Kind::HBox
        | Kind::VBox
        | Kind::Grid
        | Kind::Splitter
        | Kind::Window
        | Kind::Page
        | Kind::GroupBox => {
            let c = measure_children(r, id, n);
            let ch = if n.kind == Kind::GroupBox {
                B::chrome(id)
            } else {
                Size::default()
            };
            Size::new(
                c.w.saturating_add(pad).saturating_add(ch.w),
                c.h.saturating_add(pad).saturating_add(ch.h),
            )
        }
        Kind::Tabs => {
            let ch = B::chrome(id);
            let (mut w, mut h) = (0i32, 0i32);
            for p in &n.children {
                let m = measure(r, *p);
                w = w.max(m.w);
                h = h.max(m.h);
            }
            Size::new(w.saturating_add(ch.w), h.saturating_add(ch.h))
        }
        Kind::Spacer => Size::default(),
        _ => B::preferred_size(id),
    };
    if let Some(f) = n.lay.fixed {
        s = f;
    }
    Size::new(
        s.w.max(n.lay.min.w).clamp(0, MAX_PX),
        s.h.max(n.lay.min.h).clamp(0, MAX_PX),
    )
}

/// Keep a rectangle within what toolkits accept (see [`MAX_PX`]).
fn clamp_rect(r: Rect) -> Rect {
    Rect::new(
        r.x.clamp(-MAX_PX, MAX_PX),
        r.y.clamp(-MAX_PX, MAX_PX),
        r.w.clamp(0, MAX_PX),
        r.h.clamp(0, MAX_PX),
    )
}

fn place(r: &mut Registry, id: WidgetId, rect: Rect, out: &mut Out) {
    let rect = clamp_rect(rect);
    let Some(n) = r.nodes.get_mut(&id) else {
        return;
    };
    let kind = n.kind;
    if kind.is_native() && n.bounds != rect {
        n.bounds = rect;
        out.push((id, Prop::Bounds(rect)));
    } else if kind == Kind::Splitter {
        n.bounds = rect; // virtual, but its area is handy (Widget::bounds, sash hit maths)
    }
    match kind {
        Kind::Tabs => {
            let ch = B::chrome(id);
            let inner = Rect::new(
                0,
                0,
                rect.w.saturating_sub(ch.w).max(0),
                rect.h.saturating_sub(ch.h).max(0),
            );
            let pages = r.nodes.get(&id).map_or_else(Vec::new, |n| n.children.clone());
            for p in pages {
                place(r, p, inner, out);
            }
        }
        Kind::Window | Kind::Page | Kind::GroupBox => {
            let ch = if kind == Kind::GroupBox {
                B::chrome(id)
            } else {
                Size::default()
            };
            let inner = Rect::new(
                0,
                0,
                rect.w.saturating_sub(ch.w).max(0),
                rect.h.saturating_sub(ch.h).max(0),
            );
            arrange_children(r, id, inner, out);
        }
        Kind::HBox | Kind::VBox | Kind::Grid | Kind::Splitter => arrange_children(r, id, rect, out),
        _ => {}
    }
}

/// Offset/size a child of natural size `m` inside `avail` along one axis.
fn aligned(align: Align, fixed: bool, avail: i32, m: i32) -> (i32, i32) {
    let align = if fixed && align == Align::Fill {
        Align::Start
    } else {
        align
    };
    match align {
        Align::Fill => (0, avail.max(0)),
        Align::Start => (0, m),
        Align::Center => (avail.saturating_sub(m) / 2, m),
        Align::End => (avail.saturating_sub(m), m),
    }
}

fn arrange_children(r: &mut Registry, id: WidgetId, area: Rect, out: &mut Out) {
    let Some((kind, p, sp)) = r
        .nodes
        .get(&id)
        .map(|n| (n.kind, n.lay.padding, n.lay.spacing))
    else {
        return;
    };
    let pad2 = p.saturating_mul(2);
    let inner = Rect::new(
        area.x.saturating_add(p),
        area.y.saturating_add(p),
        area.w.saturating_sub(pad2).max(0),
        area.h.saturating_sub(pad2).max(0),
    );
    let mut jobs: Vec<(WidgetId, Rect)> = vec![];
    match kind {
        Kind::Splitter => arrange_split(r, id, inner, &mut jobs, out),
        Kind::Grid => arrange_grid(r, id, inner, sp, &mut jobs),
        _ => arrange_stack(r, id, kind, inner, sp, &mut jobs),
    }
    if rtl() {
        for (_, rc) in jobs.iter_mut() {
            // mirror inside `inner`: new_x = 2 * inner.x + inner.w - (x + w)
            let mirrored =
                2 * i64::from(inner.x) + i64::from(inner.w) - i64::from(rc.x) - i64::from(rc.w);
            rc.x = mirrored.clamp(-i64::from(MAX_PX), i64::from(MAX_PX)) as i32;
        }
    }
    for (c, rect) in jobs {
        place(r, c, rect, out);
    }
}

fn arrange_grid(
    r: &Registry,
    id: WidgetId,
    inner: Rect,
    sp: i32,
    jobs: &mut Vec<(WidgetId, Rect)>,
) {
    let (cells, mut size, exp) = grid_tracks(r, id);
    for axis in 0..2 {
        let avail = if axis == 0 { inner.w } else { inner.h };
        let used = track_total(&size[axis], sp);
        distribute(&mut size[axis], &exp[axis], avail.saturating_sub(used));
    }
    let origin = |axis: usize, i: usize| -> i32 {
        size[axis][..i]
            .iter()
            .fold(0i32, |acc, &t| acc.saturating_add(t))
            .saturating_add(sp.saturating_mul(i.min(i32::MAX as usize) as i32))
    };
    for (c, col, row, cs, rs) in cells {
        let Some(cn) = r.nodes.get(&c) else { continue };
        let end_col = col.saturating_add(cs);
        let end_row = row.saturating_add(rs);
        if end_col > size[0].len() || end_row > size[1].len() {
            continue;
        }
        let cw = track_total(&size[0][col..end_col], sp);
        let ch = track_total(&size[1][row..end_row], sp);
        let m = measure(r, c);
        let l = &cn.lay;
        let (ox, w) = aligned(l.align, l.fixed.is_some(), cw, m.w);
        let (oy, h) = aligned(l.align, l.fixed.is_some(), ch, m.h);
        jobs.push((
            c,
            Rect::new(
                inner.x.saturating_add(origin(0, col)).saturating_add(ox),
                inner.y.saturating_add(origin(1, row)).saturating_add(oy),
                w,
                h,
            ),
        ));
    }
}

fn arrange_stack(
    r: &Registry,
    id: WidgetId,
    kind: Kind,
    inner: Rect,
    sp: i32,
    jobs: &mut Vec<(WidgetId, Rect)>,
) {
    let horiz = is_horizontal(kind);
    let kids = visible_children(r, id);
    let ms: Vec<Size> = kids.iter().map(|c| measure(r, *c)).collect();
    let mut main: Vec<i32> = ms.iter().map(|m| if horiz { m.w } else { m.h }).collect();
    let weights: Vec<f32> = kids
        .iter()
        .map(|c| r.nodes.get(c).map_or(0.0, |n| n.lay.expand))
        .collect();
    let total = track_total(&main, sp);
    let avail = if horiz { inner.w } else { inner.h };
    distribute(&mut main, &weights, avail.saturating_sub(total));
    let cross_avail = if horiz { inner.h } else { inner.w };
    let mut pos = if horiz { inner.x } else { inner.y };
    for (i, c) in kids.iter().enumerate() {
        let Some(cn) = r.nodes.get(c) else { continue };
        let l = &cn.lay;
        let cm = if horiz { ms[i].h } else { ms[i].w };
        let (off, cs) = aligned(l.align, l.fixed.is_some(), cross_avail, cm);
        let rect = if horiz {
            Rect::new(pos, inner.y.saturating_add(off), main[i], cs)
        } else {
            Rect::new(inner.x.saturating_add(off), pos, cs, main[i])
        };
        jobs.push((*c, rect));
        pos = pos.saturating_add(main[i]).saturating_add(sp);
    }
}

/// Splitter: both panes fill the cross axis; the first gets the (clamped) position, the sash
/// `spacing` pixels, the second the rest. With fewer than two visible panes the sash is hidden
/// and a lone pane takes everything. `jobs` are in unmirrored coordinates (the caller mirrors).
fn arrange_split(
    r: &mut Registry,
    id: WidgetId,
    inner: Rect,
    jobs: &mut Vec<(WidgetId, Rect)>,
    out: &mut Out,
) {
    let panes = split_panes(r, id);
    let thick = r.nodes.get(&id).map_or(0, |n| n.lay.spacing);
    let Some(sp) = r.nodes.get_mut(&id).and_then(|n| n.split_mut()) else {
        return;
    };
    let horiz = sp.orient == Orientation::Horizontal;
    let sash = sp.sash;
    let two = panes.len() == 2;
    if two {
        sp.thick = thick;
        sp.area = inner;
        let avail = if horiz { inner.w } else { inner.h };
        let want = sp.pos.unwrap_or(avail.saturating_sub(thick) / 2);
        let p = sp.clamp(want, avail);
        sp.actual = p;
        sp.laid_out = true;
        let rest = avail.saturating_sub(thick).saturating_sub(p).max(0);
        let sash_len = thick.min(avail.saturating_sub(p));
        let (a, s, b) = if horiz {
            (
                Rect::new(inner.x, inner.y, p, inner.h),
                Rect::new(inner.x.saturating_add(p), inner.y, sash_len, inner.h),
                Rect::new(
                    inner.x.saturating_add(p).saturating_add(thick),
                    inner.y,
                    rest,
                    inner.h,
                ),
            )
        } else {
            (
                Rect::new(inner.x, inner.y, inner.w, p),
                Rect::new(inner.x, inner.y.saturating_add(p), inner.w, sash_len),
                Rect::new(
                    inner.x,
                    inner.y.saturating_add(p).saturating_add(thick),
                    inner.w,
                    rest,
                ),
            )
        };
        jobs.push((panes[0], a));
        jobs.push((panes[1], b));
        if let Some(s_id) = sash {
            jobs.push((s_id, s));
        }
    } else if let Some(only) = panes.first() {
        jobs.push((*only, inner));
    }
    if let Some((s_id, n)) = sash
        .and_then(|s| Some(s).zip(r.nodes.get_mut(&s)))
        .filter(|(_, n)| n.visible != two)
    {
        n.visible = two;
        out.push((s_id, Prop::Visible(two)));
    }
}

/// Give `extra` pixels to entries proportionally to `weights` (no-op if extra <= 0 or no weights).
fn distribute(sizes: &mut [i32], weights: &[f32], extra: i32) {
    let total: f32 = weights.iter().sum();
    if extra <= 0 || total <= 0.0 || !total.is_finite() {
        return;
    }
    let last = weights.iter().rposition(|w| *w > 0.0).unwrap_or(0);
    let mut given = 0i32;
    for (i, (s, w)) in sizes.iter_mut().zip(weights).enumerate() {
        if *w <= 0.0 {
            continue;
        }
        let share = if i == last {
            extra.saturating_sub(given)
        } else {
            ((extra as f64 * f64::from(*w) / f64::from(total)) as i32).clamp(0, extra)
        };
        *s = s.saturating_add(share);
        given = given.saturating_add(share);
    }
}

/// Lay out one window. Returns the `Bounds` updates to push (window size first).
pub fn compute(r: &mut Registry, w: WidgetId) -> Out {
    let mut out = vec![];
    let Some(n) = r.nodes.get(&w) else { return out };
    if n.kind != Kind::Window {
        return out;
    }
    let _pass = MeasurePass::begin();
    let m = measure(r, w);
    let Some(n) = r.nodes.get_mut(&w) else {
        return out;
    };
    let min = n.lay.min;
    let Some(win) = n.window_mut() else {
        return out;
    };
    if !win.explicit_size {
        win.client = m;
    }
    // a window is never laid out below its minimum size (backends may not enforce Prop::MinSize)
    // nor beyond what a display can show
    win.client = Size::new(
        win.client.w.max(min.w).clamp(0, MAX_WINDOW_PX),
        win.client.h.max(min.h).clamp(0, MAX_WINDOW_PX),
    );
    let rect = Rect::new(0, 0, win.client.w, win.client.h);
    place(r, w, rect, &mut out);
    out
}
