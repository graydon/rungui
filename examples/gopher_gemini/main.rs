//! Gopher & Gemini Browser example: exercises `RichText` with clickable links, lazy virtual `Tree`
//! navigation sidebar, virtual `Table` of page links, interactive `Canvas` site-map graph, `Prompt`
//! for Gopher type-7 queries & bookmarks, `Tabs`, `Splitter`, and `MenuBar` accelerators.

mod proto;

use proto::{PageData, fetch_page, render_page};
use rungui::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

// Stable keys for the lazy virtual navigation tree
const ROOT_BOOKMARKS: u64 = 1;
const ROOT_CAPSULE: u64 = 2;
const ROOT_GOPHER: u64 = 3;
const ROOT_HISTORY: u64 = 4;

const BM_BASE: u64 = 1_000;
const CAP_BASE: u64 = 2_000;
const GOPH_BASE: u64 = 3_000;
const HIST_BASE: u64 = 4_000;

struct BrowserState {
    current: PageData,
    history: Vec<String>,
    hist_idx: usize,
    /// Directed navigation edges `(from_url, to_url)` for the Canvas site map.
    edges: Vec<(String, String)>,
    visited_order: Vec<String>,
    bookmarks: Vec<(String, String)>,
    /// Computed canvas node centers `(x, y, radius, url)` for click hit-testing.
    map_nodes: Vec<(f32, f32, f32, String)>,
    wrap: bool,
}

impl BrowserState {
    fn new() -> BrowserState {
        let start = "about:home";
        BrowserState {
            current: fetch_page(start),
            history: vec![start.into()],
            hist_idx: 0,
            edges: vec![],
            visited_order: vec![start.into()],
            bookmarks: vec![
                ("Start Capsule".into(), "about:home".into()),
                ("Gemtext Showcase".into(), "gemini://capsule.local/gemtext.gmi".into()),
                ("Local Gopher Hole".into(), "gopher://capsule.local/1/".into()),
                ("Floodgap Gopher (Live)".into(), "gopher://gopher.floodgap.com/1/".into()),
            ],
            map_nodes: vec![],
            wrap: true,
        }
    }

    fn navigate_to(&mut self, url: &str, push_history: bool) {
        let prev = self.current.url.clone();
        let page = fetch_page(url);
        if push_history && page.url != prev {
            self.history.truncate(self.hist_idx + 1);
            self.history.push(page.url.clone());
            self.hist_idx = self.history.len() - 1;
        }
        if !self.visited_order.contains(&page.url) {
            self.visited_order.push(page.url.clone());
        }
        if prev != page.url {
            let edge = (prev, page.url.clone());
            if !self.edges.contains(&edge) {
                self.edges.push(edge);
            }
        }
        self.current = page;
    }

    fn capsule_entries() -> &'static [(&'static str, &'static str)] {
        &[
            ("Start Capsule", "about:home"),
            ("Gemtext Showcase", "gemini://capsule.local/gemtext.gmi"),
            ("Architecture Notes", "gemini://capsule.local/architecture.gmi"),
            ("Capsule Devlog", "gemini://capsule.local/log.gmi"),
        ]
    }

    fn gopher_entries() -> &'static [(&'static str, &'static str)] {
        &[
            ("Local Gopher Root", "gopher://capsule.local/1/"),
            ("Local /docs Menu", "gopher://capsule.local/1/docs"),
            ("README.txt", "gopher://capsule.local/0/readme.txt"),
            ("RFC 1436 Notes", "gopher://capsule.local/0/docs/rfc1436.txt"),
            ("Search Local Hole...", "gopher://capsule.local/7/search"),
        ]
    }

    fn url_for_tree_key(&self, key: u64) -> Option<String> {
        if (BM_BASE..CAP_BASE).contains(&key) {
            return self
                .bookmarks
                .get((key - BM_BASE) as usize)
                .map(|(_, u)| u.clone());
        }
        if (CAP_BASE..GOPH_BASE).contains(&key) {
            return Self::capsule_entries()
                .get((key - CAP_BASE) as usize)
                .map(|(_, u)| (*u).to_string());
        }
        if (GOPH_BASE..HIST_BASE).contains(&key) {
            return Self::gopher_entries()
                .get((key - GOPH_BASE) as usize)
                .map(|(_, u)| (*u).to_string());
        }
        if key >= HIST_BASE {
            return self.history.get((key - HIST_BASE) as usize).cloned();
        }
        None
    }
}

fn paint_site_map(st: &mut BrowserState, p: &mut Painter, w: i32, h: i32) {
    let (fw, fh) = (w.max(1) as f32, h.max(1) as f32);
    p.clear(Color::from_hex(0x0F172A));
    p.text(
        14.0,
        10.0,
        "Interactive Session Site Map (click any node to revisit)",
        Color::from_hex(0xCBD5E1),
        11.0,
        false,
    );

    let n = st.visited_order.len().max(1);
    let cx = fw * 0.5;
    let cy = fh * 0.54;
    let rad_x = (fw * 0.34).max(40.0);
    let rad_y = (fh * 0.32).max(36.0);

    let mut coords: HashMap<String, (f32, f32)> = HashMap::new();
    st.map_nodes.clear();
    for (i, url) in st.visited_order.iter().enumerate() {
        let (x, y) = if n == 1 {
            (cx, cy)
        } else {
            let ang = (i as f32 / n as f32) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            (cx + rad_x * ang.cos(), cy + rad_y * ang.sin())
        };
        coords.insert(url.clone(), (x, y));
        st.map_nodes.push((x, y, 22.0, url.clone()));
    }

    // Draw navigation edges
    for (from, to) in &st.edges {
        if let (Some(&(x1, y1)), Some(&(x2, y2))) = (coords.get(from), coords.get(to)) {
            p.line(x1, y1, x2, y2, Color::from_hex(0x475569), 2.0);
        }
    }

    // Draw capsule/gopher nodes
    for (x, y, r, url) in &st.map_nodes {
        let is_cur = *url == st.current.url;
        let fill = if is_cur {
            Color::from_hex(0x0EA5E9)
        } else if url.starts_with("gopher://") {
            Color::from_hex(0x059669)
        } else {
            Color::from_hex(0x334155)
        };
        p.fill_circle(*x, *y, *r, fill);
        p.stroke_circle(
            *x,
            *y,
            *r,
            if is_cur { Color::WHITE } else { Color::from_hex(0x94A3B8) },
            if is_cur { 2.5 } else { 1.2 },
        );
        let short = url
            .trim_start_matches("gemini://capsule.local")
            .trim_start_matches("gopher://capsule.local")
            .trim_start_matches("about:");
        let lbl = if short.is_empty() || short == "/" {
            "home"
        } else {
            short
        };
        p.text(x - 28.0, y + r + 5.0, lbl, Color::from_hex(0xE2E8F0), 9.5, true);
    }
}

fn main() {
    let app = App::new("Smollnet Browser").expect("init rungui");
    let win = Window::new("Smollnet — Gopher & Gemini Browser");
    win.set_size(1040, 700);
    win.set_min_size(700, 460);

    let state = Rc::new(RefCell::new(BrowserState::new()));

    // Menu bar
    let mb = MenuBar::new(win);
    let m_nav = Menu::new(mb, "&Navigate");
    let mi_focus_url = MenuItem::new(m_nav, "Focus &Address Bar");
    mi_focus_url.set_accel("Ctrl+L");
    let mi_back = MenuItem::new(m_nav, "&Back");
    mi_back.set_accel("Alt+Left");
    let mi_fwd = MenuItem::new(m_nav, "&Forward");
    mi_fwd.set_accel("Alt+Right");
    let mi_home = MenuItem::new(m_nav, "&Home");
    mi_home.set_accel("Alt+Home");
    MenuSeparator::new(m_nav);
    let mi_bm = MenuItem::new(m_nav, "Add &Bookmark...");
    mi_bm.set_accel("Ctrl+D");
    MenuSeparator::new(m_nav);
    let mi_quit = MenuItem::new(m_nav, "&Quit");
    mi_quit.set_accel("Ctrl+Q");
    mi_quit.on_click(App::quit);

    let m_view = Menu::new(mb, "&View");
    let mi_wrap = CheckMenuItem::new(m_view, "&Word Wrap");
    mi_wrap.set_checked(true);
    mi_wrap.set_accel("Ctrl+W");

    let root = VBox::new(win);
    root.set_spacing(6);
    root.set_expand(1.0);

    // Toolbar
    let bar = HBox::new(root);
    bar.set_spacing(6);
    let btn_back = Button::new(bar, "← Back");
    let btn_fwd = Button::new(bar, "Forward →");
    let btn_home = Button::new(bar, "Home");
    let url_in = TextInput::new(bar);
    url_in.set_expand(1.0);
    url_in.set_placeholder("about:home  |  gemini://capsule.local/  |  gopher://host/1/");
    let btn_go = Button::new(bar, "Go");
    let btn_bm = Button::new(bar, "★ Bookmark");

    // Main horizontal splitter: left = virtual navigation Tree, right = Tabs
    let split = Splitter::new(root, Orientation::Horizontal);
    split.set_expand(1.0);
    split.set_position(250);
    split.set_min_pane_sizes(160, 380);

    let nav_tree = Tree::new(split);
    nav_tree.set_expand(1.0);

    let tabs = Tabs::new(split);
    let pg_reader = tabs.add_page("Reader");
    let reader = RichText::new(pg_reader);
    reader.set_expand(1.0);

    let pg_links = tabs.add_page("Links (Virtual Table)");
    let links_tbl = Table::new(pg_links);
    links_tbl.set_expand(1.0);
    links_tbl.set_columns(&[
        Column::new("Type").width(58).align(ColumnAlign::Center),
        Column::new("Label").width(260),
        Column::new("Target URL").width(340),
    ]);

    let pg_src = tabs.add_page("Raw Source");
    let raw_src = TextArea::new(pg_src);
    raw_src.set_expand(1.0);
    raw_src.set_monospace(true);
    raw_src.set_read_only(true);
    raw_src.set_wrap(false);

    let pg_map = tabs.add_page("Site Map (Canvas)");
    let map_canvas = Canvas::new(pg_map);
    map_canvas.set_expand(1.0);

    let status = Label::new(root, "Ready");

    // Wire lazy virtual navigation tree
    {
        let st = state.clone();
        nav_tree.set_data_source(move |parent| {
            let s = st.borrow();
            match parent {
                None => vec![
                    VirtualTreeItem::new(ROOT_BOOKMARKS, "★ Bookmarks", true),
                    VirtualTreeItem::new(ROOT_CAPSULE, "◆ Local Gemini Capsule", true),
                    VirtualTreeItem::new(ROOT_GOPHER, "▸ Local Gopher Hole", true),
                    VirtualTreeItem::new(
                        ROOT_HISTORY,
                        format!("◷ Session History ({})", s.history.len()),
                        !s.history.is_empty(),
                    ),
                ],
                Some(TreeNodeId(ROOT_BOOKMARKS)) => s
                    .bookmarks
                    .iter()
                    .enumerate()
                    .map(|(i, (name, _))| VirtualTreeItem::new(BM_BASE + i as u64, name, false))
                    .collect(),
                Some(TreeNodeId(ROOT_CAPSULE)) => BrowserState::capsule_entries()
                    .iter()
                    .enumerate()
                    .map(|(i, (name, _))| VirtualTreeItem::new(CAP_BASE + i as u64, *name, false))
                    .collect(),
                Some(TreeNodeId(ROOT_GOPHER)) => BrowserState::gopher_entries()
                    .iter()
                    .enumerate()
                    .map(|(i, (name, _))| VirtualTreeItem::new(GOPH_BASE + i as u64, *name, false))
                    .collect(),
                Some(TreeNodeId(ROOT_HISTORY)) => s
                    .history
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(i, u)| VirtualTreeItem::new(HIST_BASE + i as u64, u, false))
                    .collect(),
                _ => vec![],
            }
        });
    }
    nav_tree.set_expanded(TreeNodeId(ROOT_BOOKMARKS), true);
    nav_tree.set_expanded(TreeNodeId(ROOT_CAPSULE), true);

    // Wire virtual Links table
    {
        let st = state.clone();
        let n = st.borrow().current.links.len();
        links_tbl.set_data_source(n, move |row, col| {
            let s = st.borrow();
            let Some(l) = s.current.links.get(row) else {
                return String::new();
            };
            match col {
                0 => l.kind_badge.clone(),
                1 => l.label.clone(),
                2 => l.target.clone(),
                _ => String::new(),
            }
        });
    }

    // Wire Canvas site map
    {
        let st = state.clone();
        map_canvas.on_paint(move |p, w, h| paint_site_map(&mut st.borrow_mut(), p, w, h));
    }

    // Central navigation helper
    type OpenUrlFn = Rc<dyn Fn(&str, bool)>;
    let open_url: OpenUrlFn = {
        let st = state.clone();
        Rc::new(move |raw: &str, push_history: bool| {
            // Handle Gopher type-7 search prompts cleanly via `prompt()`
            let target = if raw.contains("/7/") && !raw.contains('?') {
                let Some(q) = prompt(
                    Some(win),
                    "Gopher Search",
                    &format!("Enter search query for {raw}:"),
                    "",
                ) else {
                    return;
                };
                format!("{raw}?{q}")
            } else {
                raw.to_string()
            };
            let (url, title, src, doc, link_count, can_back, can_fwd, kind_label) = {
                let mut s = st.borrow_mut();
                s.navigate_to(&target, push_history);
                let doc = render_page(&s.current);
                let kind_label = match s.current.kind {
                    proto::DocKind::Gemtext => "text/gemini",
                    proto::DocKind::Gophermap => "gophermap",
                    proto::DocKind::PlainText => "text/plain",
                };
                (
                    s.current.url.clone(),
                    s.current.title.clone(),
                    s.current.source.clone(),
                    doc,
                    s.current.links.len(),
                    s.hist_idx > 0,
                    s.hist_idx + 1 < s.history.len(),
                    kind_label,
                )
            };
            win.set_title(&format!("{title} — Smollnet"));
            url_in.set_text(&url);
            reader.set_doc(&doc);
            reader.scroll_to_top();
            raw_src.set_text(&src);
            links_tbl.set_virtual_row_count(link_count);
            btn_back.set_enabled(can_back);
            btn_fwd.set_enabled(can_fwd);
            status.set_text(&format!("{url}  |  {kind_label}  |  {link_count} links"));
            nav_tree.refresh_node(Some(TreeNodeId(ROOT_HISTORY)));
            map_canvas.redraw();
        })
    };

    // Render initial page
    open_url("about:home", false);

    // Clickable links inside RichText
    {
        let go = open_url.clone();
        reader.on_link(move |u| go(u, true));
    }

    // Links table activation
    {
        let st = state.clone();
        let go = open_url.clone();
        links_tbl.on_activate(move |row| {
            let target = st.borrow().current.links.get(row).map(|l| l.target.clone());
            if let Some(u) = target {
                tabs.set_selected(0);
                go(&u, true);
            }
        });
    }

    // Navigation tree click/activate
    {
        let st = state.clone();
        let go = open_url.clone();
        nav_tree.on_select(move |node| {
            let url = node.and_then(|n| st.borrow().url_for_tree_key(n.0));
            if let Some(u) = url {
                go(&u, true);
            }
        });
    }

    // Site map canvas node clicks
    {
        let st = state.clone();
        let go = open_url.clone();
        map_canvas.on_mouse_down(move |x, y, btn| {
            if btn != MouseButton::Left {
                return;
            }
            let hit = {
                let s = st.borrow();
                s.map_nodes
                    .iter()
                    .find(|&&(nx, ny, r, _)| {
                        let dx = x as f32 - nx;
                        let dy = y as f32 - ny;
                        dx * dx + dy * dy <= (r + 4.0) * (r + 4.0)
                    })
                    .map(|(_, _, _, u)| u.clone())
            };
            if let Some(u) = hit {
                tabs.set_selected(0);
                go(&u, true);
            }
        });
    }

    // URL bar, Go, Home, Back, Forward
    {
        let go = open_url.clone();
        url_in.on_activate(move || go(&url_in.text(), true));
        let go2 = open_url.clone();
        btn_go.on_click(move || go2(&url_in.text(), true));
        let go3 = open_url.clone();
        btn_home.on_click(move || go3("about:home", true));
        let go4 = open_url.clone();
        mi_home.on_click(move || go4("about:home", true));
    }
    let go_back: Rc<dyn Fn()> = {
        let st = state.clone();
        let go = open_url.clone();
        Rc::new(move || {
            let prev = {
                let mut s = st.borrow_mut();
                if s.hist_idx > 0 {
                    s.hist_idx -= 1;
                    s.history.get(s.hist_idx).cloned()
                } else {
                    None
                }
            };
            if let Some(u) = prev {
                go(&u, false);
            }
        })
    };
    let go_fwd: Rc<dyn Fn()> = {
        let st = state.clone();
        let go = open_url.clone();
        Rc::new(move || {
            let next = {
                let mut s = st.borrow_mut();
                if s.hist_idx + 1 < s.history.len() {
                    s.hist_idx += 1;
                    s.history.get(s.hist_idx).cloned()
                } else {
                    None
                }
            };
            if let Some(u) = next {
                go(&u, false);
            }
        })
    };
    {
        let f = go_back.clone();
        btn_back.on_click(move || f());
        let f2 = go_back.clone();
        mi_back.on_click(move || f2());
        let f3 = go_fwd.clone();
        btn_fwd.on_click(move || f3());
        let f4 = go_fwd.clone();
        mi_fwd.on_click(move || f4());
    }
    mi_focus_url.on_click(move || url_in.focus());

    // Bookmarking via Prompt
    let add_bookmark: Rc<dyn Fn()> = {
        let st = state.clone();
        Rc::new(move || {
            let (cur_title, cur_url) = {
                let s = st.borrow();
                (s.current.title.clone(), s.current.url.clone())
            };
            if let Some(name) = prompt(Some(win), "Add Bookmark", "Bookmark title:", &cur_title) {
                let name = name.trim();
                if !name.is_empty() {
                    st.borrow_mut().bookmarks.push((name.to_string(), cur_url));
                    nav_tree.refresh_node(Some(TreeNodeId(ROOT_BOOKMARKS)));
                }
            }
        })
    };
    {
        let f = add_bookmark.clone();
        btn_bm.on_click(move || f());
        let f2 = add_bookmark.clone();
        mi_bm.on_click(move || f2());
    }

    // Word wrap toggle
    {
        let st = state.clone();
        mi_wrap.on_toggle(move |on| {
            st.borrow_mut().wrap = on;
            reader.set_wrap(on);
        });
    }

    win.show();
    app.run();
}

#[cfg(test)]
mod tests {
    use super::proto::*;

    #[test]
    fn parses_gemtext_headings_links_and_code() {
        let src = "# Title\n\n=> /next.gmi Next Page\n> Quote\n```\nlet a = 1;\n```\n";
        let (doc, links, title) = render_gemtext("gemini://capsule.local/start.gmi", src);
        assert_eq!(title, "Title");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, "gemini://capsule.local/next.gmi");
        assert_eq!(links[0].label, "Next Page");
        assert!(doc.spans().iter().any(|s| s.style.link.as_deref() == Some("gemini://capsule.local/next.gmi")));
    }

    #[test]
    fn parses_gophermap_entries() {
        let map = "iWelcome\tfake\thost\t70\r\n1Docs\t/docs\tcapsule.local\t70\r\n7Search\t/q\tcapsule.local\t70\r\n.\r\n";
        let (_, links, _) = render_gophermap("gopher://capsule.local/1/", map);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].kind_badge, "DIR");
        assert_eq!(links[0].target, "gopher://capsule.local/1/docs");
        assert!(links[1].is_query);
    }

    #[test]
    fn resolves_relative_and_absolute_urls() {
        assert_eq!(
            resolve_url("gemini://host/a/b.gmi", "c.gmi"),
            "gemini://host/a/c.gmi"
        );
        assert_eq!(
            resolve_url("gemini://host/a/b.gmi", "/root.gmi"),
            "gemini://host/root.gmi"
        );
        assert_eq!(resolve_url("about:home", "about:gemtext"), "about:gemtext");
    }
}
