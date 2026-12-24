//! Portable 2D custom drawing area (`Canvas`).

use super::*;

impl Canvas {
    /// A custom 2D drawing surface (expandable with [`Widget::set_expand`]).
    pub fn new(parent: impl Into<WidgetId>) -> Canvas {
        make(Canvas::from_id, Kind::Canvas, parent, |_| {})
    }
    /// Immediately replace the canvas's display list using a [`Painter`] and schedule a repaint.
    pub fn draw(&self, f: impl FnOnce(&mut Painter)) {
        let mut p = Painter::new();
        f(&mut p);
        let cmds = p.finish();
        core::set(
            self.id(),
            false,
            |n| {
                if let Some(c) = n.canvas_mut() {
                    c.cmds = cmds.clone();
                    c.dirty = false;
                }
            },
            Prop::Canvas(&cmds),
        );
    }
    /// Clear the canvas display list.
    pub fn clear(&self) {
        self.draw(|_| {});
    }
    /// Register a size-aware paint callback `f(painter, width, height)`.
    ///
    /// Invoked automatically whenever the canvas is resized or [`Canvas::redraw`] is called, on
    /// the UI thread outside any native paint frame (so mutating other widgets inside `f` is safe
    /// and panics are caught).
    pub fn on_paint(&self, f: impl FnMut(&mut Painter, i32, i32) + 'static) {
        core::update(self.id(), false, |n| {
            if let Some(c) = n.canvas_mut() {
                c.paint = Some(Box::new(f));
                c.dirty = true;
            }
        });
    }
    /// Mark the canvas as needing a repaint (invokes [`Canvas::on_paint`] on the next loop turn,
    /// or right away on [`App::update`]).
    pub fn redraw(&self) {
        core::update(self.id(), false, |n| {
            if let Some(c) = n.canvas_mut() {
                c.dirty = true;
            }
        });
    }
    /// Last display list pushed to the canvas.
    pub fn commands(&self) -> Vec<DrawCmd> {
        core::read(self.id(), |n| n.canvas().map(|c| c.cmds.clone()))
            .flatten()
            .unwrap_or_default()
    }
    /// Run `f(x, y, button)` when a mouse button is pressed inside the canvas (logical pixels).
    pub fn on_mouse_down(&self, mut f: impl FnMut(i32, i32, MouseButton) + 'static) {
        on(self.id(), Ev::MouseDown, move |e| {
            if let Event::MouseDown { x, y, button } = e {
                f(*x, *y, *button)
            }
        });
    }
    /// Run `f(x, y, button)` when a mouse button is released inside the canvas.
    pub fn on_mouse_up(&self, mut f: impl FnMut(i32, i32, MouseButton) + 'static) {
        on(self.id(), Ev::MouseUp, move |e| {
            if let Event::MouseUp { x, y, button } = e {
                f(*x, *y, *button)
            }
        });
    }
    /// Run `f(x, y)` when the pointer moves across the canvas (logical pixels).
    pub fn on_mouse_move(&self, mut f: impl FnMut(i32, i32) + 'static) {
        on(self.id(), Ev::MouseMove, move |e| {
            if let Event::MouseMove { x, y } = e {
                f(*x, *y)
            }
        });
    }
}
