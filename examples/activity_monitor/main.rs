//! Activity Monitor example: live CPU/Memory/Network/Disk charts (`Canvas`), virtualized process
//! table (`Table::set_data_source`), lazy process hierarchy (`Tree::set_data_source`), and rich
//! health/process inspector (`RichText` with clickable links).

mod sysinfo;

use rungui::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use sysinfo::{ProcInfo, Sampler, format_kb, format_uptime};

#[derive(Copy, Clone, PartialEq, Eq)]
enum SortCol {
    Pid,
    Name,
    State,
    Cpu,
    Mem,
    Threads,
    Cmd,
}

struct AppState {
    sampler: Sampler,
    filtered: Vec<usize>,
    filter: String,
    sort_col: SortCol,
    sort_asc: bool,
    paused: bool,
    interval_ms: u32,
    selected_pid: Option<u32>,
    hover_sample: Option<usize>,
}

impl AppState {
    fn new() -> AppState {
        let mut st = AppState {
            sampler: Sampler::new(),
            filtered: vec![],
            filter: String::new(),
            sort_col: SortCol::Cpu,
            sort_asc: false,
            paused: false,
            interval_ms: 1000,
            selected_pid: None,
            hover_sample: None,
        };
        st.rebuild_filtered();
        st
    }

    fn rebuild_filtered(&mut self) {
        let needle = self.filter.trim().to_ascii_lowercase();
        let procs = &self.sampler.processes;
        self.filtered = (0..procs.len())
            .filter(|&i| {
                if needle.is_empty() {
                    return true;
                }
                let p = &procs[i];
                p.name.to_ascii_lowercase().contains(&needle)
                    || p.cmdline.to_ascii_lowercase().contains(&needle)
                    || p.pid.to_string().contains(&needle)
            })
            .collect();
        let col = self.sort_col;
        let asc = self.sort_asc;
        self.filtered.sort_by(|&a, &b| {
            let (pa, pb) = (&procs[a], &procs[b]);
            let ord = match col {
                SortCol::Pid => pa.pid.cmp(&pb.pid),
                SortCol::Name => pa.name.to_ascii_lowercase().cmp(&pb.name.to_ascii_lowercase()),
                SortCol::State => pa.state.cmp(&pb.state),
                SortCol::Cpu => pa.cpu_pct.total_cmp(&pb.cpu_pct),
                SortCol::Mem => pa.rss_kb.cmp(&pb.rss_kb),
                SortCol::Threads => pa.threads.cmp(&pb.threads),
                SortCol::Cmd => pa.cmdline.cmp(&pb.cmdline),
            };
            if asc { ord } else { ord.reverse() }
        });
    }

    fn proc_at(&self, row: usize) -> Option<&ProcInfo> {
        let idx = *self.filtered.get(row)?;
        self.sampler.processes.get(idx)
    }

    fn find_pid(&self, pid: u32) -> Option<&ProcInfo> {
        self.sampler.processes.iter().find(|p| p.pid == pid)
    }
}

fn paint_cpu_mem_chart(st: &AppState, p: &mut Painter, w: i32, h: i32) {
    let (fw, fh) = (w.max(1) as f32, h.max(1) as f32);
    p.clear(Color::from_hex(0x141923));
    let (pad_l, pad_r, pad_t, pad_b) = (42.0, 14.0, 26.0, 22.0);
    let gw = (fw - pad_l - pad_r).max(10.0);
    let gh = (fh - pad_t - pad_b).max(10.0);

    // Header & legend
    let title = if let Some(s) = st.sampler.latest() {
        format!(
            "CPU {:.1}%  |  Memory {:.1}% ({} / {} MiB)",
            s.cpu_pct, s.mem_pct, s.mem_used_mb, s.mem_total_mb
        )
    } else {
        "CPU & Memory History".into()
    };
    p.text(pad_l, 6.0, &title, Color::from_hex(0xE2E8F0), 11.0, false);

    // Gridlines (0%, 25%, 50%, 75%, 100%)
    for pct in [0, 25, 50, 75, 100] {
        let y = pad_t + gh * (1.0 - pct as f32 / 100.0);
        p.line(pad_l, y, pad_l + gw, y, Color::from_hex(0x263142), 1.0);
        p.text(4.0, y - 6.0, &format!("{pct:>3}%"), Color::from_hex(0x7A889B), 9.5, true);
    }

    let hist = &st.sampler.history;
    if hist.len() >= 2 {
        let n = hist.len();
        let x_of = |i: usize| pad_l + gw * (i as f32 / (n - 1).max(1) as f32);
        let y_of = |pct: f32| pad_t + gh * (1.0 - pct.clamp(0.0, 100.0) / 100.0);

        // Filled CPU area
        let mut area = Vec::with_capacity(n + 2);
        area.push((x_of(0), pad_t + gh));
        for (i, s) in hist.iter().enumerate() {
            area.push((x_of(i), y_of(s.cpu_pct)));
        }
        area.push((x_of(n - 1), pad_t + gh));
        p.fill_polygon(&area, Color::rgba(56, 189, 248, 55));

        let cpu_pts: Vec<(f32, f32)> = hist
            .iter()
            .enumerate()
            .map(|(i, s)| (x_of(i), y_of(s.cpu_pct)))
            .collect();
        let mem_pts: Vec<(f32, f32)> = hist
            .iter()
            .enumerate()
            .map(|(i, s)| (x_of(i), y_of(s.mem_pct)))
            .collect();
        p.polyline(&cpu_pts, Color::from_hex(0x38BDF8), 2.0);
        p.polyline(&mem_pts, Color::from_hex(0xA78BFA), 2.0);

        if let Some(hi) = st.hover_sample.filter(|&i| i < n) {
            let hx = x_of(hi);
            let s = &hist[hi];
            p.line(hx, pad_t, hx, pad_t + gh, Color::from_hex(0x94A3B8), 1.0);
            p.fill_circle(hx, y_of(s.cpu_pct), 4.0, Color::from_hex(0x38BDF8));
            p.fill_circle(hx, y_of(s.mem_pct), 4.0, Color::from_hex(0xA78BFA));
            let readout = format!("t-{}s: CPU {:.1}%  MEM {:.1}%", n - 1 - hi, s.cpu_pct, s.mem_pct);
            p.fill_rounded_rect(pad_l + 6.0, pad_t + 4.0, 200.0, 20.0, 4.0, Color::rgba(15, 23, 42, 220));
            p.text(pad_l + 12.0, pad_t + 7.0, &readout, Color::WHITE, 10.0, true);
        }
    }
    p.stroke_rect(pad_l, pad_t, gw, gh, Color::from_hex(0x334155), 1.0);
    p.text(pad_l, fh - 16.0, "■ CPU", Color::from_hex(0x38BDF8), 10.0, false);
    p.text(pad_l + 54.0, fh - 16.0, "■ Memory", Color::from_hex(0xA78BFA), 10.0, false);
}

fn paint_net_cores_chart(st: &AppState, p: &mut Painter, w: i32, h: i32) {
    let (fw, fh) = (w.max(1) as f32, h.max(1) as f32);
    p.clear(Color::from_hex(0x141923));
    let mid = fw * 0.55;

    // Left half: Network RX / TX sparkline
    let (lx, ly, lw, lh) = (12.0, 26.0, (mid - 24.0).max(10.0), (fh - 46.0).max(10.0));
    let latest = st.sampler.latest();
    let net_hdr = latest.map_or_else(
        || "Network RX / TX".into(),
        |s| format!("Net RX {:.1} KB/s  TX {:.1} KB/s", s.net_rx_kbs, s.net_tx_kbs),
    );
    p.text(lx, 6.0, &net_hdr, Color::from_hex(0xE2E8F0), 10.5, false);
    p.stroke_rect(lx, ly, lw, lh, Color::from_hex(0x334155), 1.0);
    let hist = &st.sampler.history;
    if hist.len() >= 2 {
        let max_rate = hist
            .iter()
            .fold(10.0f32, |m, s| m.max(s.net_rx_kbs).max(s.net_tx_kbs));
        let n = hist.len();
        let rx_pts: Vec<(f32, f32)> = hist
            .iter()
            .enumerate()
            .map(|(i, s)| {
                (
                    lx + lw * (i as f32 / (n - 1) as f32),
                    ly + lh * (1.0 - (s.net_rx_kbs / max_rate).clamp(0.0, 1.0)),
                )
            })
            .collect();
        let tx_pts: Vec<(f32, f32)> = hist
            .iter()
            .enumerate()
            .map(|(i, s)| {
                (
                    lx + lw * (i as f32 / (n - 1) as f32),
                    ly + lh * (1.0 - (s.net_tx_kbs / max_rate).clamp(0.0, 1.0)),
                )
            })
            .collect();
        p.polyline(&rx_pts, Color::from_hex(0x34D399), 2.0);
        p.polyline(&tx_pts, Color::from_hex(0xFB923C), 2.0);
    }
    p.text(lx, fh - 16.0, "■ RX", Color::from_hex(0x34D399), 9.5, false);
    p.text(lx + 42.0, fh - 16.0, "■ TX", Color::from_hex(0xFB923C), 9.5, false);

    // Right half: Per-core CPU utilization bars
    let (rx, rw) = (mid + 8.0, (fw - mid - 20.0).max(10.0));
    p.text(rx, 6.0, "Per-Core Utilization", Color::from_hex(0xE2E8F0), 10.5, false);
    if let Some(s) = latest {
        let cores = s.per_core.len().clamp(1, 16);
        let gap = 4.0;
        let bar_h = ((lh - gap * (cores as f32 - 1.0)) / cores as f32).clamp(6.0, 22.0);
        for (i, &pct) in s.per_core.iter().take(cores).enumerate() {
            let y = ly + i as f32 * (bar_h + gap);
            p.fill_rounded_rect(rx, y, rw, bar_h, 3.0, Color::from_hex(0x1E293B));
            let fill_w = (rw * (pct / 100.0).clamp(0.0, 1.0)).max(2.0);
            let col = if pct > 80.0 {
                Color::RED
            } else if pct > 50.0 {
                Color::YELLOW
            } else {
                Color::from_hex(0x38BDF8)
            };
            p.fill_rounded_rect(rx, y, fill_w, bar_h, 3.0, col);
            p.text(
                rx + 5.0,
                y + 1.0,
                &format!("CPU{i}: {pct:4.1}%"),
                Color::WHITE,
                9.5,
                true,
            );
        }
    }
}

fn build_inspector_doc(st: &AppState) -> RichDoc {
    let mut doc = RichDoc::new();
    doc.heading(2, "System Health Summary");
    if let Some(s) = st.sampler.latest() {
        let (badge, badge_col) = if s.cpu_pct > 85.0 || s.mem_pct > 90.0 {
            (" HIGH LOAD ", Color::RED)
        } else if s.cpu_pct > 60.0 || s.mem_pct > 75.0 {
            (" ELEVATED ", Color::ORANGE)
        } else {
            (" HEALTHY ", Color::GREEN)
        };
        doc.plain("Status: ")
            .styled(badge, TextStyle::new().bold().fg(Color::WHITE).bg(badge_col))
            .plain(if st.sampler.is_live_proc {
                "  (live /proc)\n"
            } else {
                "  (simulated fallback)\n"
            });
        doc.styled(
            format!(
                "Uptime: {}   Load: {:.2} {:.2} {:.2}\nProcesses: {}   Memory: {} / {} MiB   Swap: {} / {} MiB\n\n",
                format_uptime(s.uptime_secs),
                s.load_avg[0],
                s.load_avg[1],
                s.load_avg[2],
                st.sampler.processes.len(),
                s.mem_used_mb,
                s.mem_total_mb,
                s.swap_used_mb,
                s.swap_total_mb
            ),
            TextStyle::new().monospace(),
        );
    }

    if let Some(proc) = st.selected_pid.and_then(|pid| st.find_pid(pid)) {
        doc.heading(3, &format!("Process {} — {}", proc.pid, proc.name));
        doc.styled(
            format!(
                "PID:     {}\nParent:  ",
                proc.pid
            ),
            TextStyle::new().monospace(),
        );
        if proc.ppid > 0 {
            doc.link(&format!("PID {}", proc.ppid), &format!("pid:{}", proc.ppid));
        } else {
            doc.styled("0 (root)", TextStyle::new().monospace());
        }
        doc.styled(
            format!(
                "\nState:   {}\nCPU:     {:.1}%\nMemory:  {}\nThreads: {}\n",
                proc.state,
                proc.cpu_pct,
                format_kb(proc.rss_kb),
                proc.threads
            ),
            TextStyle::new().monospace(),
        );
        doc.plain("\nCommand line:\n");
        doc.code_block(&proc.cmdline);
    } else {
        doc.paragraph("Select any process in the table or process tree to inspect details.");
    }

    if !st.sampler.disks.is_empty() {
        doc.heading(3, "Mounted Disks");
        for d in st.sampler.disks.iter().take(12) {
            doc.styled(
                format!(
                    "{:<18} {:<16} {:<6}  reads: {:<8} writes: {}\n",
                    d.device, d.mount, d.fs_type, d.read_ops, d.write_ops
                ),
                TextStyle::new().monospace(),
            );
        }
    }
    doc
}

fn main() {
    let app = App::new("Activity Monitor").expect("init rungui");
    let win = Window::new("rungui Activity Monitor");
    win.set_size(1020, 700);
    win.set_min_size(720, 480);

    let state = Rc::new(RefCell::new(AppState::new()));

    // Menu bar
    let mb = MenuBar::new(win);
    let m_file = Menu::new(mb, "&File");
    let mi_refresh = MenuItem::new(m_file, "&Refresh Now");
    mi_refresh.set_accel("Ctrl+R");
    let mi_pause = CheckMenuItem::new(m_file, "&Pause Sampling");
    mi_pause.set_accel("Ctrl+P");
    MenuSeparator::new(m_file);
    let mi_quit = MenuItem::new(m_file, "&Quit");
    mi_quit.set_accel("Ctrl+Q");
    mi_quit.on_click(App::quit);

    let root = VBox::new(win);
    root.set_spacing(6);
    root.set_expand(1.0);

    // Top toolbar
    let bar = HBox::new(root);
    bar.set_spacing(8);
    Label::new(bar, "Filter:");
    let filter_in = TextInput::new(bar);
    filter_in.set_placeholder("Process name, PID, or command...");
    filter_in.set_expand(1.0);
    Label::new(bar, "Interval:");
    let rate_cb = ComboBox::new(bar);
    rate_cb.set_items(&["0.5s", "1.0s", "2.0s", "5.0s"]);
    rate_cb.set_selected(Some(1));
    let pause_chk = CheckBox::new(bar, "Pause");
    let btn_now = Button::new(bar, "Refresh");

    // Quick summary bars
    let meters = HBox::new(root);
    meters.set_spacing(10);
    Label::new(meters, "CPU:");
    let cpu_bar = ProgressBar::new(meters);
    cpu_bar.set_expand(1.0);
    Label::new(meters, "RAM:");
    let ram_bar = ProgressBar::new(meters);
    ram_bar.set_expand(1.0);
    let status_lbl = Label::new(meters, "Ready");

    // Main vertical splitter: top = live charts, bottom = tabs (Processes / Tree / Inspector)
    let vsplit = Splitter::new(root, Orientation::Vertical);
    vsplit.set_expand(1.0);
    vsplit.set_position(220);
    vsplit.set_min_pane_sizes(120, 200);

    let chart_split = Splitter::new(vsplit, Orientation::Horizontal);
    chart_split.set_position(520);
    let cpu_canvas = Canvas::new(chart_split);
    cpu_canvas.set_expand(1.0);
    let net_canvas = Canvas::new(chart_split);
    net_canvas.set_expand(1.0);

    // Bottom horizontal splitter: left = Tabs (Virtual Process Table / Virtual Process Tree), right = RichText inspector
    let hsplit = Splitter::new(vsplit, Orientation::Horizontal);
    hsplit.set_position(640);
    hsplit.set_min_pane_sizes(300, 240);

    let tabs = Tabs::new(hsplit);
    let pg_procs = tabs.add_page("Processes (Virtual Table)");
    let proc_table = Table::new(pg_procs);
    proc_table.set_expand(1.0);
    proc_table.set_multi_select(true);
    proc_table.set_columns(&[
        Column::new("PID").width(64).align(ColumnAlign::Right).sortable(true),
        Column::new("Name").width(140).sortable(true),
        Column::new("St").width(34).align(ColumnAlign::Center).sortable(true),
        Column::new("CPU %").width(68).align(ColumnAlign::Right).sortable(true),
        Column::new("Memory").width(84).align(ColumnAlign::Right).sortable(true),
        Column::new("Thr").width(44).align(ColumnAlign::Right).sortable(true),
        Column::new("Command").width(220).sortable(true),
    ]);
    proc_table.set_sort_indicator(Some((3, false)));

    let pg_tree = tabs.add_page("Process Tree (Lazy)");
    let proc_tree = Tree::new(pg_tree);
    proc_tree.set_expand(1.0);

    let inspector = RichText::new(hsplit);
    inspector.set_expand(1.0);

    // Context menu on process table
    let popup = PopupMenu::new();
    let pm_filter = MenuItem::new(popup, "Filter by Selected Name");
    let pm_clear = MenuItem::new(popup, "Clear Filter");
    proc_table.set_context_menu(popup);

    // Wire virtualized table data source (zero copies of rows into toolkit)
    {
        let st = state.clone();
        let count = st.borrow().filtered.len();
        proc_table.set_data_source(count, move |row, col| {
            let s = st.borrow();
            let Some(p) = s.proc_at(row) else {
                return String::new();
            };
            match col {
                0 => p.pid.to_string(),
                1 => p.name.clone(),
                2 => p.state.to_string(),
                3 => format!("{:.1}", p.cpu_pct),
                4 => format_kb(p.rss_kb),
                5 => p.threads.to_string(),
                6 => p.cmdline.clone(),
                _ => String::new(),
            }
        });
    }

    // Wire lazy virtual tree data source (expands child PIDs on demand, evicts on collapse)
    {
        let st = state.clone();
        proc_tree.set_data_source(move |parent| {
            let s = st.borrow();
            let procs = &s.sampler.processes;
            let pid_set: HashMap<u32, usize> =
                procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
            let mut has_child: HashMap<u32, bool> = HashMap::new();
            for p in procs {
                has_child.insert(p.ppid, true);
            }
            let mut kids: Vec<&ProcInfo> = match parent {
                None => procs
                    .iter()
                    .filter(|p| p.ppid == 0 || !pid_set.contains_key(&p.ppid))
                    .collect(),
                Some(TreeNodeId(ppid)) => procs
                    .iter()
                    .filter(|p| u64::from(p.ppid) == ppid && u64::from(p.pid) != ppid)
                    .collect(),
            };
            kids.sort_by_key(|p| p.pid);
            kids.into_iter()
                .map(|p| {
                    VirtualTreeItem::new(
                        u64::from(p.pid),
                        format!("{} ({}) — {:.1}% CPU, {}", p.name, p.pid, p.cpu_pct, format_kb(p.rss_kb)),
                        has_child.contains_key(&p.pid),
                    )
                })
                .collect()
        });
    }

    // Wire Canvas on_paint callbacks
    {
        let st = state.clone();
        cpu_canvas.on_paint(move |p, w, h| paint_cpu_mem_chart(&st.borrow(), p, w, h));
    }
    {
        let st = state.clone();
        net_canvas.on_paint(move |p, w, h| paint_net_cores_chart(&st.borrow(), p, w, h));
    }
    // Interactive crosshair on CPU/Mem chart
    {
        let st = state.clone();
        cpu_canvas.on_mouse_move(move |x, _y| {
            let b = cpu_canvas.bounds();
            let gw = (b.w - 56).max(1) as f32;
            let mut s = st.borrow_mut();
            let n = s.sampler.history.len();
            if n >= 2 && x >= 42 && x <= b.w - 14 {
                let frac = ((x - 42) as f32 / gw).clamp(0.0, 1.0);
                s.hover_sample = Some((frac * (n - 1) as f32).round() as usize);
            } else {
                s.hover_sample = None;
            }
            cpu_canvas.redraw();
        });
    }

    // Shared UI refresh helper
    let refresh_ui: Rc<dyn Fn(bool)> = {
        let st = state.clone();
        Rc::new(move |sample_now: bool| {
            let (count, cpu, mem, status_txt, doc) = {
                let mut s = st.borrow_mut();
                if sample_now {
                    let dt = s.interval_ms as f32 / 1000.0;
                    s.sampler.poll(dt);
                }
                s.rebuild_filtered();
                let (cpu, mem) = s
                    .sampler
                    .latest()
                    .map_or((0.0, 0.0), |x| (x.cpu_pct, x.mem_pct));
                let txt = format!(
                    "{} / {} procs | CPU {:.1}% | RAM {:.1}%",
                    s.filtered.len(),
                    s.sampler.processes.len(),
                    cpu,
                    mem
                );
                (s.filtered.len(), cpu, mem, txt, build_inspector_doc(&s))
            };
            proc_table.set_virtual_row_count(count);
            cpu_bar.set_fraction(f64::from(cpu / 100.0));
            ram_bar.set_fraction(f64::from(mem / 100.0));
            status_lbl.set_text(&status_txt);
            inspector.set_doc(&doc);
            cpu_canvas.redraw();
            net_canvas.redraw();
            if sample_now {
                proc_tree.refresh();
            }
        })
    };

    // Initial render
    refresh_ui(false);

    // Filter input
    {
        let st = state.clone();
        let rf = refresh_ui.clone();
        filter_in.on_change(move |t| {
            st.borrow_mut().filter = t.to_string();
            rf(false);
        });
    }

    // Column sort
    {
        let st = state.clone();
        let rf = refresh_ui.clone();
        proc_table.on_column_click(move |col| {
            let next = match col {
                0 => SortCol::Pid,
                1 => SortCol::Name,
                2 => SortCol::State,
                3 => SortCol::Cpu,
                4 => SortCol::Mem,
                5 => SortCol::Threads,
                _ => SortCol::Cmd,
            };
            let asc = {
                let mut s = st.borrow_mut();
                if s.sort_col == next {
                    s.sort_asc = !s.sort_asc;
                } else {
                    s.sort_col = next;
                    s.sort_asc = matches!(next, SortCol::Pid | SortCol::Name | SortCol::Cmd);
                }
                s.sort_asc
            };
            proc_table.set_sort_indicator(Some((col, asc)));
            rf(false);
        });
    }

    // Row / Tree / Link selection updates RichText inspector
    {
        let st = state.clone();
        proc_table.on_select(move |row| {
            let doc = {
                let mut s = st.borrow_mut();
                s.selected_pid = row.and_then(|r| s.proc_at(r)).map(|p| p.pid);
                build_inspector_doc(&s)
            };
            inspector.set_doc(&doc);
        });
    }
    {
        let st = state.clone();
        proc_tree.on_select(move |node| {
            let doc = {
                let mut s = st.borrow_mut();
                s.selected_pid = node.map(|n| n.0 as u32);
                build_inspector_doc(&s)
            };
            inspector.set_doc(&doc);
        });
    }
    {
        let st = state.clone();
        inspector.on_link(move |url| {
            if let Some(pid) = url.strip_prefix("pid:").and_then(|s| s.parse::<u32>().ok()) {
                let doc = {
                    let mut s = st.borrow_mut();
                    s.selected_pid = Some(pid);
                    build_inspector_doc(&s)
                };
                inspector.set_doc(&doc);
            }
        });
    }

    // Context menu actions
    {
        let st = state.clone();
        let rf = refresh_ui.clone();
        pm_filter.on_click(move || {
            let name = {
                let s = st.borrow();
                s.selected_pid
                    .and_then(|pid| s.find_pid(pid))
                    .map(|p| p.name.clone())
            };
            if let Some(n) = name {
                filter_in.set_text(&n);
                st.borrow_mut().filter = n;
                rf(false);
            }
        });
    }
    {
        let st = state.clone();
        let rf = refresh_ui.clone();
        pm_clear.on_click(move || {
            filter_in.set_text("");
            st.borrow_mut().filter.clear();
            rf(false);
        });
    }

    // Manual refresh & pause
    {
        let rf = refresh_ui.clone();
        btn_now.on_click(move || rf(true));
        let rf2 = refresh_ui.clone();
        mi_refresh.on_click(move || rf2(true));
    }
    {
        let st = state.clone();
        pause_chk.on_toggle(move |on| {
            st.borrow_mut().paused = on;
            mi_pause.set_checked(on);
        });
    }
    {
        let st = state.clone();
        mi_pause.on_toggle(move |on| {
            st.borrow_mut().paused = on;
            pause_chk.set_checked(on);
        });
    }

    // Periodic timer (restarted when interval selector changes)
    let timer_slot: Rc<RefCell<Option<Timer>>> = Rc::new(RefCell::new(None));
    let start_timer: Rc<dyn Fn(u32)> = {
        let st = state.clone();
        let rf = refresh_ui.clone();
        let slot = timer_slot.clone();
        Rc::new(move |ms: u32| {
            if let Some(old) = slot.borrow_mut().take() {
                old.stop();
            }
            st.borrow_mut().interval_ms = ms;
            let st2 = st.clone();
            let rf2 = rf.clone();
            *slot.borrow_mut() = Some(Timer::every(ms, move || {
                if !st2.borrow().paused {
                    rf2(true);
                }
            }));
        })
    };
    start_timer(1000);
    {
        let st_fn = start_timer.clone();
        rate_cb.on_select(move |sel| {
            let ms = match sel {
                Some(0) => 500,
                Some(1) => 1000,
                Some(2) => 2000,
                Some(3) => 5000,
                _ => return,
            };
            st_fn(ms);
        });
    }

    win.show();
    app.run();
}

#[cfg(test)]
mod tests {
    use super::sysinfo::*;

    #[test]
    fn parses_proc_stat_with_parens_and_spaces() {
        let line = "42 (Web Content (1)) R 1 42 42 0 -1 4194304 100 0 0 0 150 45 0 0 20 0 12 0 5000 100000 4096 0";
        let (pid, name, state, ppid, ticks, threads, rss_kb) = parse_proc_stat(line).unwrap();
        assert_eq!(pid, 42);
        assert_eq!(name, "Web Content (1)");
        assert_eq!(state, 'R');
        assert_eq!(ppid, 1);
        assert_eq!(ticks, 195);
        assert_eq!(threads, 12);
        assert_eq!(rss_kb, 4096 * 4);
    }

    #[test]
    fn parses_meminfo_and_cpu() {
        let m = "MemTotal:       16384000 kB\nMemAvailable:    8192000 kB\nSwapTotal: 2048000 kB\nSwapFree: 1024000 kB\n";
        let (mt, mu, st, su) = parse_meminfo(m);
        assert_eq!((mt, mu, st, su), (16000, 8000, 2000, 1000));
        let c = parse_cpu_line("cpu  100 20 30 850 0 0 0").unwrap();
        assert_eq!(c.busy, 150);
        assert_eq!(c.total, 1000);
    }
}
