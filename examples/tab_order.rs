//! Tab order when widgets are added to a window that is already on screen.
//! Cmd/Ctrl+N adds a field below the others, Cmd/Ctrl+T adds a tab page with two fields.
use rungui::*;
use std::{cell::Cell, rc::Rc};

fn field(parent: impl Into<WidgetId> + Copy, name: &str) -> TextInput {
    let f = TextInput::new(parent);
    f.set_a11y_name(name);
    f
}

fn main() {
    let app = App::new("tab_order").unwrap();
    let win = Window::new("Tab order");
    let col = VBox::new(win);
    col.set_spacing(8);
    col.set_padding(12);
    let first = field(col, "First");
    field(col, "Second");
    let added = VBox::new(col);
    let tabs = Tabs::new(col);
    let page = tabs.add_page("Page 1");
    let body = VBox::new(page);
    field(body, "Page 1 field 1");
    field(body, "Page 1 field 2");

    let bar = MenuBar::new(win);
    let menu = Menu::new(bar, "Add");
    let add_field = MenuItem::new(menu, "Field");
    add_field.set_accel("Ctrl+N");
    let count = Rc::new(Cell::new(0));
    add_field.on_click(move || {
        count.set(count.get() + 1);
        field(added, &format!("Added {}", count.get()));
    });
    let add_page = MenuItem::new(menu, "Page");
    add_page.set_accel("Ctrl+T");
    let pages = Rc::new(Cell::new(1));
    add_page.on_click(move || {
        let n = pages.get() + 1;
        pages.set(n);
        let body = VBox::new(tabs.add_page(&format!("Page {n}")));
        field(body, &format!("Page {n} field 1"));
        field(body, &format!("Page {n} field 2"));
        tabs.set_selected(n - 1);
    });

    win.set_size(420, 420);
    win.show();
    first.focus();
    app.run();
}
