//! Accessible names and roles that differ from the native defaults, to check with a screen reader.
use rungui::*;

fn main() {
    let app = App::new("a11y_roles").unwrap();
    let win = Window::new("Accessible names and roles");
    let col = VBox::new(win);
    col.set_spacing(8);
    col.set_padding(12);

    Button::new(col, "Plain button");
    let link = Button::new(col, "Button as link");
    link.set_a11y_role(A11yRole::Link);
    let named = Button::new(col, "X");
    named.set_a11y_name("Close document");
    let check = CheckBox::new(col, "Checkbox as button");
    check.set_a11y_role(A11yRole::Button);
    let label = Label::new(col, "Label as link");
    label.set_a11y_role(A11yRole::Link);

    Label::new(col, "Your name:");
    TextInput::new(col);
    let search = TextInput::new(col);
    search.set_a11y_name("Search");
    search.set_a11y_description("Searches the whole document");

    let canvas = Canvas::new(col);
    canvas.set_fixed_size(120, 60);
    canvas.set_a11y_name("Blue square");
    canvas.set_a11y_role(A11yRole::Image);
    canvas.on_paint(|p, w, h| p.fill_rect(0.0, 0.0, w as f32, h as f32, Color::rgb(30, 90, 200)));

    let back = Button::new(col, "Link, then button again");
    back.set_a11y_role(A11yRole::Link);
    App::update();
    back.set_a11y_role(A11yRole::Button);

    win.set_size(420, 460);
    win.show();
    app.run();
}
