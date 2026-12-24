//! Unit and robustness tests for `Canvas`, `Painter`, `RichText`, and `RichDoc`.

use crate::backend::mock;
use crate::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn init() {
    let _ = App::new("t");
}

#[test]
fn canvas_draw_and_sanitization() {
    init();
    let win = Window::new("canvas");
    let c = Canvas::new(win);
    c.set_expand(1.0);
    c.draw(|p| {
        p.clear(Color::WHITE);
        p.fill_rect(10.0, 20.0, 100.0, 50.0, Color::BLUE);
        p.stroke_rect(10.0, 20.0, 100.0, 50.0, Color::BLACK, 2.0);
        p.fill_rounded_rect(5.0, 5.0, 40.0, 20.0, 100.0, Color::GREEN); // radius clamped to 10
        p.stroke_rounded_rect(5.0, 5.0, 40.0, 20.0, f32::NAN, Color::RED, f32::INFINITY);
        p.line(0.0, 0.0, 50.0, 50.0, Color::ORANGE, 1.5);
        p.polyline(&[(0.0, 0.0), (10.0, 20.0), (f32::NAN, 0.0), (30.0, 10.0)], Color::CYAN, 2.0);
        p.fill_polygon(&[(0.0, 0.0), (20.0, 0.0), (10.0, 20.0)], Color::YELLOW);
        p.fill_circle(50.0, 50.0, 15.0, Color::RED);
        p.stroke_circle(50.0, 50.0, 15.0, Color::BLACK, 1.0);
        p.text(4.0, 4.0, "hello", Color::BLACK, 14.0, true);
        // Hostile / degenerate inputs must be dropped cleanly
        p.fill_rect(f32::NAN, 0.0, 10.0, 10.0, Color::BLACK);
        p.fill_rect(0.0, 0.0, -5.0, 10.0, Color::BLACK);
        p.fill_polygon(&[(0.0, 0.0), (1.0, 1.0)], Color::BLACK);
        p.text(0.0, 0.0, "", Color::BLACK, 12.0, false);
        p.pop_clip(); // unmatched pop ignored
        p.push_clip(0.0, 0.0, 80.0, 80.0);
        // intentionally unclosed push_clip: finish() balances it
    });
    let cmds = c.commands();
    assert_eq!(cmds.len(), 13);
    assert!(matches!(cmds.last(), Some(DrawCmd::PopClip)));
    assert_eq!(mock::widget(c.id()).unwrap().canvas_cmds, cmds);

    c.clear();
    assert!(c.commands().is_empty());
    win.destroy();
}

#[test]
fn canvas_on_paint_resize_and_mouse_events() {
    init();
    let win = Window::new("paint");
    win.set_size(320, 240);
    let c = Canvas::new(win);
    c.set_expand(1.0);
    let sizes = Rc::new(RefCell::new(vec![]));
    let s = sizes.clone();
    c.on_paint(move |p, w, h| {
        s.borrow_mut().push((w, h));
        p.clear(Color::from_hex(0x102030));
        p.fill_rect(0.0, 0.0, w as f32, h as f32, Color::BLUE);
    });
    win.show();
    App::update();
    assert!(!sizes.borrow().is_empty());
    let (w0, h0) = *sizes.borrow().last().unwrap();
    assert!(w0 > 0 && h0 > 0);
    assert_eq!(mock::widget(c.id()).unwrap().canvas_cmds.len(), 2);

    // Resizing window triggers on_paint automatically with the new canvas dimensions
    mock::resize_window(win.id(), 500, 400);
    App::update();
    let (w1, h1) = *sizes.borrow().last().unwrap();
    assert!(w1 > w0 && h1 > h0);

    // Explicit redraw triggers another paint
    let count_before = sizes.borrow().len();
    c.redraw();
    App::update();
    assert_eq!(sizes.borrow().len(), count_before + 1);

    // Mouse events
    let log = Rc::new(RefCell::new(vec![]));
    let l1 = log.clone();
    c.on_mouse_down(move |x, y, b| l1.borrow_mut().push(format!("down:{x},{y},{b:?}")));
    let l2 = log.clone();
    c.on_mouse_move(move |x, y| l2.borrow_mut().push(format!("move:{x},{y}")));
    let l3 = log.clone();
    c.on_mouse_up(move |x, y, b| l3.borrow_mut().push(format!("up:{x},{y},{b:?}")));
    mock::user_canvas_mouse_down(c.id(), 12, 34, MouseButton::Left);
    mock::user_canvas_mouse_move(c.id(), 20, 40);
    mock::user_canvas_mouse_up(c.id(), 20, 40, MouseButton::Left);
    assert_eq!(
        *log.borrow(),
        vec!["down:12,34,Left", "move:20,40", "up:20,40,Left"]
    );

    // Panicking on_paint is caught safely
    c.on_paint(|_, _, _| panic!("paint panic"));
    c.redraw();
    App::update();
    win.destroy();
}

#[test]
fn rich_text_doc_append_wrap_and_links() {
    init();
    let win = Window::new("rich");
    let rt = RichText::new(win);
    assert!(rt.wrap());
    rt.set_wrap(false);
    assert!(!rt.wrap());
    assert!(!mock::widget(rt.id()).unwrap().wrap);

    let mut doc = RichDoc::new();
    doc.heading(1, "Welcome")
        .paragraph("Body text here.")
        .quote("A quote")
        .code_block("let x = 1;")
        .link("Open Gemini", "gemini://example.com/");
    rt.set_doc(&doc);
    assert!(rt.text().contains("Welcome"));
    assert!(rt.text().contains("Open Gemini"));
    assert_eq!(rt.spans().len(), doc.spans().len());

    // Incremental append
    let before = rt.spans().len();
    rt.append("\nTail", TextStyle::new().bold().fg(Color::RED).scale(f32::NAN));
    assert_eq!(rt.spans().len(), before + 1);
    assert_eq!(rt.spans().last().unwrap().style.scale, 1.0);
    assert_eq!(mock::widget(rt.id()).unwrap().rich_spans.len(), before + 1);

    rt.scroll_to_top();
    rt.scroll_to_bottom();

    // Link click callback
    let clicked = Rc::new(RefCell::new(String::new()));
    let cl = clicked.clone();
    rt.on_link(move |u| *cl.borrow_mut() = u.to_string());
    mock::user_link_click(rt.id(), "gemini://example.com/");
    assert_eq!(*clicked.borrow(), "gemini://example.com/");

    // A11y resolution sees Canvas and RichText with expected roles
    let c = Canvas::new(win);
    let nodes = a11y::resolve(win.id()).unwrap();
    assert!(nodes.iter().any(|n| n.id == rt.id() && n.role == A11yRole::Document));
    assert!(nodes.iter().any(|n| n.id == c.id() && n.role == A11yRole::Canvas));

    // Dead handle is inert
    let hit = Rc::new(Cell::new(false));
    rt.clear();
    assert!(rt.text().is_empty());
    win.destroy();
    rt.set_doc(&doc);
    assert!(rt.text().is_empty());
    assert!(!hit.get());
}
