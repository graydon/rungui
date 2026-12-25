//! Gopher & Gemini Browser example: exercises `RichText` with clickable links, multi-session
//! recursive lazy virtual `Tree` sidebar, inline `Image` viewing (PNG/GIF/BMP/PNM), external
//! browser / viewer / Save As hand-off, virtual `Table` of page links, interactive `Canvas`
//! site-map graph, `Prompt` for Gopher type-7 queries & new sessions, `Tabs`, `Splitter`, and
//! `MenuBar` accelerators.

mod img;
mod proto;

use proto::{
    DocKind, PageData, fetch_page, is_expandable_link, is_external_url, open_bytes_externally,
    percent_encode_query, render_page, spawn_external,
};
use rungui::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const MAX_TREE_DEPTH: usize = 12;

/// One retained top-level browser session / tab in the sidebar tree.
struct Session {
    id: u64,
    label: String,
    anchor_url: String,
    current_url: String,
    history: Vec<String>,
    hist_idx: usize,
    edges: Vec<(String, String)>,
    visited_order: Vec<String>,
}

impl Session {
    fn new(id: u64, label: impl Into<String>, url: impl Into<String>) -> Session {
        let u = url.into();
        Session {
            id,
            label: label.into(),
            anchor_url: u.clone(),
            current_url: u.clone(),
            history: vec![u.clone()],
            hist_idx: 0,
            edges: vec![],
            visited_order: vec![u],
        }
    }

    fn record_visit(&mut self, url: &str, push_history: bool) {
        let prev = self.current_url.clone();
        if push_history && url != prev {
            self.history.truncate(self.hist_idx + 1);
            self.history.push(url.to_string());
            self.hist_idx = self.history.len() - 1;
        }
        if !self.visited_order.iter().any(|v| v == url) {
            self.visited_order.push(url.to_string());
        }
        if prev != url {
            let edge = (prev, url.to_string());
            if !self.edges.contains(&edge) {
                self.edges.push(edge);
            }
        }
        self.current_url = url.to_string();
    }
}

/// Metadata stored per virtual sidebar tree node key.
#[derive(Clone, Debug)]
struct TreeEntry {
    session_id: u64,
    url: String,
    is_session_root: bool,
    depth: usize,
}

struct BrowserState {
    sessions: Vec<Session>,
    active_session_id: u64,
    next_session_id: u64,
    page_cache: HashMap<String, PageData>,
    /// Stable virtual-tree node keys (`key -> TreeEntry`).
    tree_nodes: HashMap<u64, TreeEntry>,
    /// Stable child key lookup `(parent_key, child_index, target_url) -> child_key`
    /// so refreshes preserve expanded branches cleanly.
    child_keys: HashMap<(u64, usize, String), u64>,
    next_node_key: u64,
    /// Computed canvas node centers `(x, y, radius, url)` for click hit-testing.
    map_nodes: Vec<(f32, f32, f32, String)>,
    wrap: bool,
    /// Prevents programmatic `nav_tree.set_selected` or refresh from re-entering navigation.
    syncing_tree: bool,
}

impl BrowserState {
    fn new() -> BrowserState {
        let mut st = BrowserState {
            sessions: vec![],
            active_session_id: 1,
            next_session_id: 1,
            page_cache: HashMap::new(),
            tree_nodes: HashMap::new(),
            child_keys: HashMap::new(),
            next_node_key: 1_000,
            map_nodes: vec![],
            wrap: true,
            syncing_tree: false,
        };
        let presets = [
            ("Start Capsule", "about:home"),
            ("Gemtext Showcase", "gemini://capsule.local/gemtext.gmi"),
            ("Local Gopher Hole", "gopher://capsule.local/1/"),
            ("Gemini Protocol", "gemini://geminiprotocol.net/"),
            ("Geminispace Search", "gemini://geminispace.info/"),
            ("Antenna Aggregator", "gemini://warmedal.se/~antenna/"),
            ("Floodgap Gopher", "gopher://gopher.floodgap.com/1/"),
        ];
        for (label, url) in presets {
            st.add_session(label, url);
        }
        st.active_session_id = st.sessions[0].id;
        // Pre-warm only the first offline session so startup is instantaneous.
        st.ensure_cached("about:home");
        st
    }

    fn add_session(&mut self, label: &str, url: &str) -> u64 {
        let id = self.next_session_id;
        self.next_session_id += 1;
        let s = Session::new(id, label, url);
        self.tree_nodes.insert(
            id,
            TreeEntry {
                session_id: id,
                url: url.to_string(),
                is_session_root: true,
                depth: 0,
            },
        );
        self.sessions.push(s);
        id
    }

    fn active_session(&self) -> &Session {
        self.sessions
            .iter()
            .find(|s| s.id == self.active_session_id)
            .unwrap_or(&self.sessions[0])
    }

    fn active_session_mut(&mut self) -> &mut Session {
        let aid = self.active_session_id;
        let idx = self
            .sessions
            .iter()
            .position(|s| s.id == aid)
            .unwrap_or(0);
        &mut self.sessions[idx]
    }

    fn ensure_cached(&mut self, url: &str) -> &PageData {
        if !self.page_cache.contains_key(url) {
            let page = fetch_page(url);
            self.page_cache.insert(url.to_string(), page);
        }
        &self.page_cache[url]
    }

    fn current_page(&mut self) -> PageData {
        let url = self.active_session().current_url.clone();
        self.ensure_cached(&url).clone()
    }

    fn navigate_active(&mut self, url: &str, push_history: bool) -> PageData {
        let page = self.ensure_cached(url).clone();
        self.active_session_mut().record_visit(&page.url, push_history);
        page
    }

    /// Re-anchor the active session's sidebar tree root to its current page.
    fn reanchor_active_session(&mut self) -> u64 {
        let cur_url = self.active_session().current_url.clone();
        let page = self.ensure_cached(&cur_url).clone();
        let short = short_label(&page.title, &cur_url);
        let sid = self.active_session().id;
        {
            let s = self.active_session_mut();
            s.anchor_url = cur_url.clone();
            s.label = short;
        }
        self.tree_nodes.insert(
            sid,
            TreeEntry {
                session_id: sid,
                url: cur_url,
                is_session_root: true,
                depth: 0,
            },
        );
        // Drop old child keys under this session so the refreshed subtree uses fresh links.
        self.child_keys.retain(|(p, _, _), _| *p != sid);
        sid
    }

    fn close_active_session(&mut self) -> bool {
        if self.sessions.len() <= 1 {
            return false;
        }
        let aid = self.active_session_id;
        if let Some(pos) = self.sessions.iter().position(|s| s.id == aid) {
            self.sessions.remove(pos);
            self.tree_nodes.retain(|_, e| e.session_id != aid);
            let next_pos = pos.min(self.sessions.len() - 1);
            self.active_session_id = self.sessions[next_pos].id;
            return true;
        }
        false
    }

    /// Lazily supply children for the multi-session link-graph sidebar tree.
    /// Expanding any session or link fetches/caches its outgoing links WITHOUT navigating the view!
    fn tree_children(&mut self, parent: Option<TreeNodeId>) -> Vec<VirtualTreeItem> {
        match parent {
            None => self
                .sessions
                .iter()
                .map(|s| {
                    let mark = if s.id == self.active_session_id {
                        "●"
                    } else {
                        "○"
                    };
                    let suffix = if s.current_url != s.anchor_url {
                        format!(" [{}]", short_url(&s.current_url))
                    } else {
                        String::new()
                    };
                    VirtualTreeItem::new(
                        s.id,
                        format!("{mark} {}{suffix}", s.label),
                        is_expandable_link(&s.anchor_url)
                            || s.anchor_url.starts_with("gopher://"),
                    )
                })
                .collect(),
            Some(TreeNodeId(pkey)) => {
                let Some(entry) = self.tree_nodes.get(&pkey).cloned() else {
                    return vec![];
                };
                if entry.depth >= MAX_TREE_DEPTH {
                    return vec![];
                }
                let page = self.ensure_cached(&entry.url).clone();
                let mut out = Vec::with_capacity(page.links.len());
                for (i, link) in page.links.iter().enumerate() {
                    let lookup = (pkey, i, link.target.clone());
                    let key = if let Some(&existing) = self.child_keys.get(&lookup) {
                        existing
                    } else {
                        let k = self.next_node_key;
                        self.next_node_key += 1;
                        self.child_keys.insert(lookup, k);
                        k
                    };
                    self.tree_nodes.insert(
                        key,
                        TreeEntry {
                            session_id: entry.session_id,
                            url: link.target.clone(),
                            is_session_root: false,
                            depth: entry.depth + 1,
                        },
                    );
                    let expandable =
                        entry.depth + 1 < MAX_TREE_DEPTH && is_expandable_link(&link.target);
                    let txt = format!("[{}] {}", link.kind_badge, link.label);
                    out.push(VirtualTreeItem::new(key, txt, expandable));
                }
                out
            }
        }
    }
}

fn short_url(url: &str) -> String {
    let s = url
        .trim_start_matches("gemini://capsule.local")
        .trim_start_matches("gopher://capsule.local")
        .trim_start_matches("about:");
    if s.is_empty() || s == "/" {
        "home".into()
    } else {
        s.chars().take(24).collect()
    }
}

fn short_label(title: &str, url: &str) -> String {
    let t = title
        .trim()
        .trim_start_matches("Gopher: ")
        .trim_start_matches("Gopher Menu — ");
    let base = if t.is_empty() || t == url {
        short_url(url)
    } else {
        t.to_string()
    };
    let clipped: String = base.chars().take(28).collect();
    if clipped.is_empty() {
        "Session".into()
    } else {
        clipped
    }
}

fn paint_site_map(st: &mut BrowserState, p: &mut Painter, w: i32, h: i32) {
    let (wf, hf) = (w as f32, h as f32);
    p.clear(Color::from_hex(0x0F172A));
    let (visited, edges, cur_url, sess_label) = {
        let s = st.active_session();
        (
            s.visited_order.clone(),
            s.edges.clone(),
            s.current_url.clone(),
            s.label.clone(),
        )
    };
    p.text(
        12.0,
        10.0,
        &format!(
            "Session Site Map — {sess_label} ({} visited — click any node to jump)",
            visited.len()
        ),
        Color::from_hex(0x94A3B8),
        11.0,
        false,
    );

    st.map_nodes.clear();
    let n = visited.len();
    if n == 0 || w < 80 || h < 80 {
        return;
    }

    let cx = wf * 0.5;
    let cy = hf * 0.54;
    let rx = (wf * 0.36).max(40.0);
    let ry = (hf * 0.34).max(40.0);
    let mut coords: HashMap<String, (f32, f32)> = HashMap::new();
    for (i, url) in visited.iter().enumerate() {
        let (x, y) = if n == 1 {
            (cx, cy)
        } else {
            let angle = std::f32::consts::TAU * (i as f32) / (n as f32)
                - std::f32::consts::FRAC_PI_2;
            (cx + rx * angle.cos(), cy + ry * angle.sin())
        };
        coords.insert(url.clone(), (x, y));
        st.map_nodes.push((x, y, 20.0, url.clone()));
    }

    for (from, to) in &edges {
        if let (Some(&(x1, y1)), Some(&(x2, y2))) = (coords.get(from), coords.get(to)) {
            p.line(x1, y1, x2, y2, Color::from_hex(0x475569), 2.0);
        }
    }

    for (x, y, r, url) in &st.map_nodes {
        let is_cur = *url == cur_url;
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
            if is_cur {
                Color::WHITE
            } else {
                Color::from_hex(0x94A3B8)
            },
            if is_cur { 2.5 } else { 1.2 },
        );
        let lbl = short_url(url);
        p.text(
            x - 28.0,
            y + r + 5.0,
            &lbl,
            Color::from_hex(0xE2E8F0),
            9.5,
            true,
        );
    }
}

fn main() {
    let app = App::new("Smollnet Browser").expect("init rungui");
    let win = Window::new("Smollnet — Gopher & Gemini Browser");
    win.set_size(1100, 720);
    win.set_min_size(740, 480);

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
    let mi_home = MenuItem::new(m_nav, "&Session Anchor");
    mi_home.set_accel("Alt+Home");
    MenuSeparator::new(m_nav);
    let mi_save = MenuItem::new(m_nav, "&Save Page / Media As...");
    mi_save.set_accel("Ctrl+S");
    let mi_open_ext = MenuItem::new(m_nav, "Open in &External Viewer / Browser");
    MenuSeparator::new(m_nav);
    let mi_quit = MenuItem::new(m_nav, "&Quit");
    mi_quit.set_accel("Ctrl+Q");
    mi_quit.on_click(App::quit);

    let m_sess = Menu::new(mb, "&Session");
    let mi_new_sess = MenuItem::new(m_sess, "&New Session...");
    mi_new_sess.set_accel("Ctrl+T");
    let mi_reanchor = MenuItem::new(m_sess, "&Re-anchor Session to Current Page");
    mi_reanchor.set_accel("Ctrl+R");
    let mi_close_sess = MenuItem::new(m_sess, "&Close Active Session");
    mi_close_sess.set_accel("Ctrl+W");

    let m_view = Menu::new(mb, "&View");
    let mi_wrap = CheckMenuItem::new(m_view, "&Word Wrap");
    mi_wrap.set_checked(true);

    let root = VBox::new(win);
    root.set_spacing(6);
    root.set_expand(1.0);

    // Top address bar
    let bar = HBox::new(root);
    bar.set_spacing(6);
    let btn_back = Button::new(bar, "← Back");
    let btn_fwd = Button::new(bar, "Forward →");
    let btn_anchor = Button::new(bar, "Anchor");
    let url_in = TextInput::new(bar);
    url_in.set_expand(1.0);
    url_in.set_placeholder("about:home  |  gemini://capsule.local/  |  gopher://host/1/");
    let btn_go = Button::new(bar, "Go");
    let btn_reanchor = Button::new(bar, "⚓ Re-anchor");

    // Main horizontal splitter: left = multi-session link-graph Tree, right = Tabs
    let split = Splitter::new(root, Orientation::Horizontal);
    split.set_expand(1.0);
    split.set_position(280);
    split.set_min_pane_sizes(180, 420);

    // Left sidebar: session controls + lazy recursive link-graph Tree
    let side = VBox::new(split);
    side.set_spacing(4);
    let side_bar = HBox::new(side);
    side_bar.set_spacing(4);
    Label::new(side_bar, "Sessions");
    Spacer::new(side_bar);
    let btn_new_sess = Button::new(side_bar, "+ New");
    let btn_close_sess = Button::new(side_bar, "✕");
    let nav_tree = Tree::new(side);
    nav_tree.set_expand(1.0);

    // Right pane: Tabs
    let tabs = Tabs::new(split);
    let pg_reader = tabs.add_page("Reader");
    let reader_box = VBox::new(pg_reader);
    reader_box.set_spacing(6);
    reader_box.set_expand(1.0);

    // Action bar (visible for images, binaries, external links, or pages with inline media)
    let media_bar = HBox::new(reader_box);
    media_bar.set_spacing(6);
    let media_lbl = Label::new(media_bar, "");
    media_lbl.set_expand(1.0);
    let btn_save = Button::new(media_bar, "Save As...");
    let btn_open_ext = Button::new(media_bar, "Open Externally");
    let btn_open_web = Button::new(media_bar, "Open in Browser");
    media_bar.set_visible(false);

    // Inline image preview widget (shown when viewing an image or a page with a local inline image)
    let inline_img = Image::new(reader_box);
    inline_img.set_visible(false);

    let reader = RichText::new(reader_box);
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

    // Wire lazy virtual multi-session link-graph tree
    {
        let st = state.clone();
        nav_tree.set_data_source(move |parent| st.borrow_mut().tree_children(parent));
    }

    // Wire virtual Links table
    {
        let st = state.clone();
        links_tbl.set_data_source(0, move |row, col| {
            let mut s = st.borrow_mut();
            let page = s.current_page();
            let Some(l) = page.links.get(row) else {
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

    // Helper: save current page/media bytes via FileDialog
    let do_save: Rc<dyn Fn()> = {
        let st = state.clone();
        Rc::new(move || {
            let page = st.borrow_mut().current_page();
            let ext = img::guess_extension(&page.url, &page.raw_bytes);
            let default_name = format!("smollnet-download.{ext}");
            let Some(path) = FileDialog::new()
                .title("Save Page / Media")
                .file_name(&default_name)
                .save(Some(win))
            else {
                return;
            };
            match std::fs::write(&path, &page.raw_bytes) {
                Ok(()) => status.set_text(&format!(
                    "Saved {} bytes to {}",
                    page.raw_bytes.len(),
                    path.display()
                )),
                Err(e) => {
                    message_box(
                        Some(win),
                        MessageKind::Error,
                        Buttons::Ok,
                        "Save Failed",
                        &format!("Could not save file:\n{e}"),
                    );
                }
            }
        })
    };

    // Helper: open current media/page in OS external viewer or browser
    let do_open_ext: Rc<dyn Fn()> = {
        let st = state.clone();
        Rc::new(move || {
            let page = st.borrow_mut().current_page();
            if is_external_url(&page.url) {
                match spawn_external(&page.url) {
                    Ok(()) => status.set_text(&format!("Opened {} in system browser", page.url)),
                    Err(e) => {
                        message_box(Some(win), MessageKind::Error, Buttons::Ok, "Open Failed", &e);
                    }
                }
                return;
            }
            match open_bytes_externally(&page.url, &page.raw_bytes) {
                Ok(p) => status.set_text(&format!("Opened {} in external viewer", p.display())),
                Err(e) => {
                    message_box(Some(win), MessageKind::Error, Buttons::Ok, "Open Failed", &e);
                }
            }
        })
    };

    // Refresh viewer widgets from the active session's current page (without rebuilding tree).
    let sync_view: Rc<dyn Fn(bool)> = {
        let st = state.clone();
        Rc::new(move |refresh_tree: bool| {
            let (page, can_back, can_fwd, sess_count, active_id, sess_label, inline_preview) = {
                let mut s = st.borrow_mut();
                let page = s.current_page();
                // If this is a local/cached page that links to an offline/cached image, show it inline too!
                let mut inline_preview = page.image.clone().map(|im| (im, page.image_format.clone().unwrap_or_else(|| "Image".into()), page.url.clone()));
                if inline_preview.is_none() && matches!(page.kind, DocKind::Gemtext | DocKind::Gophermap) {
                    if let Some(img_link) = page
                        .links
                        .iter()
                        .find(|l| proto::is_image_url(&l.target) && l.target.contains("capsule.local"))
                    {
                        let p = s.ensure_cached(&img_link.target).clone();
                        if let Some(im) = p.image {
                            inline_preview = Some((
                                im,
                                p.image_format.unwrap_or_else(|| "Image".into()),
                                p.url,
                            ));
                        }
                    }
                }
                let sess = s.active_session();
                let can_back = sess.hist_idx > 0;
                let can_fwd = sess.hist_idx + 1 < sess.history.len();
                let sess_count = s.sessions.len();
                let active_id = sess.id;
                let sess_label = sess.label.clone();
                (
                    page,
                    can_back,
                    can_fwd,
                    sess_count,
                    active_id,
                    sess_label,
                    inline_preview,
                )
            };

            let doc = render_page(&page);
            url_in.set_text(&page.url);
            reader.set_doc(&doc);
            reader.scroll_to_top();
            raw_src.set_text(&page.source);
            links_tbl.set_virtual_row_count(page.links.len());
            links_tbl.refresh_rows();
            btn_back.set_enabled(can_back);
            btn_fwd.set_enabled(can_fwd);
            btn_close_sess.set_enabled(sess_count > 1);
            map_canvas.redraw();

            // Update inline image preview and media action bar
            match inline_preview {
                Some((im, fmt, img_url)) => {
                    let fitted = img::fit_image(&im, 560, 220);
                    inline_img.set_image(Some(&fitted));
                    inline_img.set_visible(true);
                    if page.kind == DocKind::Image {
                        media_lbl.set_text(&format!(
                            "Inline {fmt} ({}x{} px, {} bytes)",
                            im.w,
                            im.h,
                            page.raw_bytes.len()
                        ));
                    } else {
                        media_lbl.set_text(&format!(
                            "Inline preview: {fmt} ({}x{}) — {}",
                            im.w,
                            im.h,
                            short_url(&img_url)
                        ));
                    }
                    btn_save.set_visible(true);
                    btn_open_ext.set_visible(true);
                    btn_open_web.set_visible(false);
                    media_bar.set_visible(true);
                }
                None => {
                    inline_img.set_image(None);
                    inline_img.set_visible(false);
                    match page.kind {
                        DocKind::Binary => {
                            media_lbl.set_text(&format!(
                                "Binary payload ({} bytes) — save or open externally",
                                page.raw_bytes.len()
                            ));
                            btn_save.set_visible(true);
                            btn_open_ext.set_visible(true);
                            btn_open_web.set_visible(false);
                            media_bar.set_visible(true);
                        }
                        DocKind::External => {
                            media_lbl.set_text(&format!("External link: {}", page.url));
                            btn_save.set_visible(false);
                            btn_open_ext.set_visible(false);
                            btn_open_web.set_visible(true);
                            media_bar.set_visible(true);
                        }
                        _ => {
                            media_bar.set_visible(false);
                        }
                    }
                }
            }

            let kind_str = match page.kind {
                DocKind::Gemtext => "text/gemini",
                DocKind::Gophermap => "gophermap",
                DocKind::PlainText => "text/plain",
                DocKind::Image => "image",
                DocKind::Binary => "application/octet-stream",
                DocKind::External => "external",
            };
            status.set_text(&format!(
                "Session: {sess_label}  |  {}  |  {kind_str}  |  {} links",
                page.url,
                page.links.len()
            ));

            if refresh_tree {
                st.borrow_mut().syncing_tree = true;
                nav_tree.refresh();
                let _ = active_id;
                st.borrow_mut().syncing_tree = false;
            }
        })
    };

    // Central navigation helper for the active session
    type OpenUrlFn = Rc<dyn Fn(&str, bool)>;
    let open_url: OpenUrlFn = {
        let st = state.clone();
        let sync = sync_view.clone();
        Rc::new(move |raw: &str, push_history: bool| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            // Offer direct external browser launch for http(s)/mailto links, while still showing
            // the External Link card so the user can also copy/inspect the URL.
            if is_external_url(trimmed) {
                let ans = message_box(
                    Some(win),
                    MessageKind::Question,
                    Buttons::YesNo,
                    "Open External Link",
                    &format!("Open this link in your system web browser?\n\n{trimmed}"),
                );
                if ans == Answer::Yes {
                    match spawn_external(trimmed) {
                        Ok(()) => {
                            status.set_text(&format!("Launched browser for {trimmed}"));
                            return;
                        }
                        Err(e) => {
                            message_box(
                                Some(win),
                                MessageKind::Error,
                                Buttons::Ok,
                                "Browser Launch Failed",
                                &e,
                            );
                        }
                    }
                }
            }
            // Handle Gopher type-7 search prompts cleanly via `prompt()`
            let target = if trimmed.contains("/7/") && !trimmed.contains('?') {
                let Some(q) = prompt(
                    Some(win),
                    "Gopher Search",
                    &format!("Enter search query for {trimmed}:"),
                    "",
                ) else {
                    return;
                };
                format!("{trimmed}?{q}")
            } else {
                trimmed.to_string()
            };

            let page = st.borrow_mut().navigate_active(&target, push_history);
            // Handle Gemini status 10/11 (server input prompt) seamlessly via Prompt dialog.
            if let Some((prompt_msg, sensitive)) = page.input_prompt {
                if let Some(ans) = Prompt::new("Gemini Input")
                    .message(&prompt_msg)
                    .password(sensitive)
                    .run(Some(win))
                {
                    let base = target.split('?').next().unwrap_or(&target);
                    let next_url = format!("{base}?{}", percent_encode_query(&ans));
                    st.borrow_mut().navigate_active(&next_url, push_history);
                }
            }
            sync(false);
            tabs.set_selected(0);
        })
    };

    // Initial render & expand the first session so the user immediately sees its link tree
    sync_view(false);
    nav_tree.set_expanded(TreeNodeId(1), true);

    // Address bar & buttons
    {
        let go = open_url.clone();
        url_in.on_activate(move || go(&url_in.text(), true));
        let go2 = open_url.clone();
        btn_go.on_click(move || go2(&url_in.text(), true));
    }
    mi_focus_url.on_click(move || url_in.focus());

    // Back / Forward / Session Anchor
    let do_back: Rc<dyn Fn()> = {
        let st = state.clone();
        let sync = sync_view.clone();
        Rc::new(move || {
            let changed = {
                let mut s = st.borrow_mut();
                let sess = s.active_session_mut();
                if sess.hist_idx > 0 {
                    sess.hist_idx -= 1;
                    sess.current_url = sess.history[sess.hist_idx].clone();
                    true
                } else {
                    false
                }
            };
            if changed {
                sync(false);
            }
        })
    };
    let do_fwd: Rc<dyn Fn()> = {
        let st = state.clone();
        let sync = sync_view.clone();
        Rc::new(move || {
            let changed = {
                let mut s = st.borrow_mut();
                let sess = s.active_session_mut();
                if sess.hist_idx + 1 < sess.history.len() {
                    sess.hist_idx += 1;
                    sess.current_url = sess.history[sess.hist_idx].clone();
                    true
                } else {
                    false
                }
            };
            if changed {
                sync(false);
            }
        })
    };
    {
        let b1 = do_back.clone();
        btn_back.on_click(move || b1());
        let b2 = do_back.clone();
        mi_back.on_click(move || b2());
        let f1 = do_fwd.clone();
        btn_fwd.on_click(move || f1());
        let f2 = do_fwd.clone();
        mi_fwd.on_click(move || f2());
    }
    {
        let st = state.clone();
        let go = open_url.clone();
        btn_anchor.on_click(move || {
            let anchor = st.borrow().active_session().anchor_url.clone();
            go(&anchor, true);
        });
        let st2 = state.clone();
        let go2 = open_url.clone();
        mi_home.on_click(move || {
            let anchor = st2.borrow().active_session().anchor_url.clone();
            go2(&anchor, true);
        });
    }

    // Re-anchor active session to its current page
    let do_reanchor: Rc<dyn Fn()> = {
        let st = state.clone();
        let sync = sync_view.clone();
        Rc::new(move || {
            let sid = st.borrow_mut().reanchor_active_session();
            sync(true);
            nav_tree.refresh_node(Some(TreeNodeId(sid)));
            nav_tree.set_expanded(TreeNodeId(sid), true);
        })
    };
    {
        let r1 = do_reanchor.clone();
        btn_reanchor.on_click(move || r1());
        let r2 = do_reanchor.clone();
        mi_reanchor.on_click(move || r2());
    }

    // New session & Close session
    let do_new_session: Rc<dyn Fn()> = {
        let st = state.clone();
        let sync = sync_view.clone();
        Rc::new(move || {
            let default_url = st.borrow().active_session().current_url.clone();
            let Some(u) = prompt(
                Some(win),
                "New Session",
                "Enter anchor URL for the new sidebar session:",
                &default_url,
            ) else {
                return;
            };
            let u = u.trim();
            if u.is_empty() {
                return;
            }
            let sid = {
                let mut s = st.borrow_mut();
                let page = s.ensure_cached(u).clone();
                let label = short_label(&page.title, &page.url);
                let sid = s.add_session(&label, &page.url);
                s.active_session_id = sid;
                sid
            };
            sync(true);
            nav_tree.set_expanded(TreeNodeId(sid), true);
        })
    };
    {
        let n1 = do_new_session.clone();
        btn_new_sess.on_click(move || n1());
        let n2 = do_new_session.clone();
        mi_new_sess.on_click(move || n2());
    }
    let do_close_session: Rc<dyn Fn()> = {
        let st = state.clone();
        let sync = sync_view.clone();
        Rc::new(move || {
            if st.borrow_mut().close_active_session() {
                sync(true);
            }
        })
    };
    {
        let c1 = do_close_session.clone();
        btn_close_sess.on_click(move || c1());
        let c2 = do_close_session.clone();
        mi_close_sess.on_click(move || c2());
    }

    // Save As / Open Externally / Open in Browser buttons & menus
    {
        let s1 = do_save.clone();
        btn_save.on_click(move || s1());
        let s2 = do_save.clone();
        mi_save.on_click(move || s2());
        let e1 = do_open_ext.clone();
        btn_open_ext.on_click(move || e1());
        let e2 = do_open_ext.clone();
        mi_open_ext.on_click(move || e2());
        let e3 = do_open_ext.clone();
        btn_open_web.on_click(move || e3());
    }

    // RichText link clicks
    {
        let go = open_url.clone();
        reader.on_link(move |target| go(target, true));
    }

    // Sidebar tree selection:
    // - Clicking a session root switches to that retained session (showing its current_url).
    // - Clicking a link child switches to that session and navigates it to that link's URL.
    // (Expanding a node does NOT trigger on_select, so outgoing links can be explored lazily!)
    {
        let st = state.clone();
        let go = open_url.clone();
        let sync = sync_view.clone();
        nav_tree.on_select(move |node| {
            if st.borrow().syncing_tree {
                return;
            }
            let Some(TreeNodeId(k)) = node else { return };
            let entry = st.borrow().tree_nodes.get(&k).cloned();
            let Some(entry) = entry else { return };
            if entry.is_session_root {
                let changed = {
                    let mut s = st.borrow_mut();
                    let diff = s.active_session_id != entry.session_id;
                    s.active_session_id = entry.session_id;
                    diff
                };
                sync(changed);
            } else {
                let switched = {
                    let mut s = st.borrow_mut();
                    let diff = s.active_session_id != entry.session_id;
                    s.active_session_id = entry.session_id;
                    diff
                };
                go(&entry.url, true);
                if switched {
                    sync(true);
                }
            }
        });
    }

    // Links table activation navigates
    {
        let st = state.clone();
        let go = open_url.clone();
        links_tbl.on_activate(move |row| {
            let target = {
                let mut s = st.borrow_mut();
                s.current_page().links.get(row).map(|l| l.target.clone())
            };
            if let Some(u) = target {
                go(&u, true);
            }
        });
    }

    // Canvas site-map click navigates to clicked node
    {
        let st = state.clone();
        let go = open_url.clone();
        map_canvas.on_mouse_down(move |x, y, btn| {
            if btn != MouseButton::Left {
                return;
            }
            let hit = st
                .borrow()
                .map_nodes
                .iter()
                .find(|(nx, ny, r, _)| {
                    let dx = x as f32 - *nx;
                    let dy = y as f32 - *ny;
                    dx * dx + dy * dy <= r * r
                })
                .map(|(_, _, _, u)| u.clone());
            if let Some(u) = hit {
                go(&u, true);
            }
        });
    }

    // Word wrap toggle
    {
        let st = state.clone();
        mi_wrap.on_toggle(move |on| {
            st.borrow_mut().wrap = on;
            reader.set_wrap(on);
            raw_src.set_wrap(on);
        });
    }

    win.show();
    app.run();
}

#[cfg(test)]
mod tests {
    use super::proto::*;
    use super::*;

    #[test]
    fn parses_gemtext_headings_links_and_code() {
        let src = "# Title\n\n=> /next Next Page\n=> https://example.com Web\n> Quote\n```\ncode\n```\n";
        let (doc, links, title) = render_gemtext("gemini://capsule.local/", src);
        assert_eq!(title, "Title");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].target, "gemini://capsule.local/next");
        assert_eq!(links[1].kind_badge, "WEB");
        assert!(!doc.spans().is_empty());
    }

    #[test]
    fn parses_gophermap_entries_and_url_detection() {
        let map = "iWelcome\tfake\tcapsule.local\t70\r\n\
                   0Readme\t/readme.txt\tcapsule.local\t70\r\n\
                   7Search\t/search\tcapsule.local\t70\r\n\
                   hWeb\t/URL:https://example.org\tcapsule.local\t70\r\n\
                   .\r\n";
        assert!(looks_like_gophermap(map));
        let (doc, links, _) = render_gophermap("gopher://capsule.local/1/", map);
        assert_eq!(links.len(), 3);
        assert_eq!(links[0].target, "gopher://capsule.local/0/readme.txt");
        assert!(links[1].is_query);
        assert_eq!(links[2].target, "https://example.org");
        assert!(!doc.spans().is_empty());
    }

    #[test]
    fn parses_gopher_urls_with_or_without_item_type() {
        assert_eq!(
            parse_gopher_url("gopher.floodgap.com/1/world"),
            ("gopher.floodgap.com:70".into(), '1', "/world".into())
        );
        assert_eq!(
            parse_gopher_url("gopher.floodgap.com/world"),
            ("gopher.floodgap.com:70".into(), '1', "/world".into())
        );
        assert_eq!(
            parse_gopher_url("sdf.org:70/0/phlogs/a.txt"),
            ("sdf.org:70".into(), '0', "/phlogs/a.txt".into())
        );
    }

    #[test]
    fn resolves_relative_and_absolute_urls() {
        assert_eq!(
            resolve_url("gemini://capsule.local/dir/page.gmi", "sub.gmi"),
            "gemini://capsule.local/dir/sub.gmi"
        );
        assert_eq!(
            resolve_url("gemini://capsule.local/dir/page.gmi", "/root.gmi"),
            "gemini://capsule.local/root.gmi"
        );
        assert_eq!(
            resolve_url("about:home", "gopher://sdf.org/1/"),
            "gopher://sdf.org/1/"
        );
    }

    #[test]
    fn parses_gemini_authority_response_and_query_encoding() {
        assert_eq!(
            parse_gemini_authority("gemini://geminiprotocol.net/docs/"),
            Some(("geminiprotocol.net".into(), 1965))
        );
        assert_eq!(
            parse_gemini_authority("gemini://example.org:1966/test"),
            Some(("example.org".into(), 1966))
        );
        let (code, meta, body) =
            parse_gemini_response("gemini://x/", b"20 text/gemini; charset=utf-8\r\n# Hi\n")
                .expect("parse gemini response");
        assert_eq!(code, 20);
        assert_eq!(meta, "text/gemini; charset=utf-8");
        assert_eq!(body, b"# Hi\n");
        assert_eq!(percent_encode_query("hello world?"), "hello%20world%3F");
    }

    #[test]
    fn multi_session_tree_expands_recursively_without_navigating_and_reanchors() {
        let mut st = BrowserState::new();
        let initial_url = st.active_session().current_url.clone();
        assert_eq!(initial_url, "about:home");

        // Root returns all 7 pre-populated sessions (local + live Gemini & Gopher)
        let roots = st.tree_children(None);
        assert_eq!(roots.len(), 7);

        // Expanding session 1 (about:home) loads its outgoing links without changing current_url
        let level1 = st.tree_children(Some(TreeNodeId(roots[0].key)));
        assert!(level1.len() >= 5);
        assert_eq!(st.active_session().current_url, "about:home");

        // Find the Local Gopher Hole child under session 1 and expand IT (depth 2) — still no navigation!
        let gopher_item = level1
            .iter()
            .find(|it| it.text.contains("Local Gopher Hole"))
            .expect("gopher child");
        assert!(gopher_item.has_children);
        let level2 = st.tree_children(Some(TreeNodeId(gopher_item.key)));
        assert!(level2.iter().any(|it| it.text.contains("README.txt")));
        assert_eq!(st.active_session().current_url, "about:home");

        // Navigate session 1 to architecture.gmi and re-anchor it there
        st.navigate_active("gemini://capsule.local/architecture.gmi", true);
        let sid = st.reanchor_active_session();
        assert_eq!(st.active_session().anchor_url, "gemini://capsule.local/architecture.gmi");
        let reanchored_kids = st.tree_children(Some(TreeNodeId(sid)));
        assert!(reanchored_kids.iter().any(|it| it.text.contains("Read Capsule Devlog")));
    }
}
