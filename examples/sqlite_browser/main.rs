//! SQLite Database Browser & Editor example for rungui.
//!
//! Exercises:
//! - Virtualized `Table` (`Table::set_data_source`) streaming 50,000+ rows on demand
//!   through a bounded SQLite page cache (`LIMIT 256 OFFSET page * 256`), with column
//!   sorting, `WHERE` filtering, and right-click cell editing / row deletion.
//! - Lazy virtual `Tree` (`Tree::set_data_source`) for the schema explorer
//!   (Tables -> Columns & Indexes, Views, Quick Queries).
//! - `RichText` for syntax-highlighted DDL, schema documentation, and selected-row
//!   inspection with clickable internal navigation links.
//! - Portable `Canvas` for interactive numeric histograms and categorical bar charts
//!   with live mouse-hover inspection.
//! - `Tabs`, `Splitter`, `MenuBar`, `PopupMenu`, `ComboBox`, `TextInput`, `TextArea`,
//!   `FileDialog`, `Prompt`, and `message_box`.
//!
//! Run with: `cargo run --example sqlite_browser`

mod sqlite;

use std::cell::RefCell;
use std::rc::Rc;

use rungui::*;
use sqlite::{
    ColumnDistribution, Database, ObjectKind, PAGE_SIZE, PRESET_QUERIES, PageCache, SchemaObject,
};

// Virtual tree key ranges (namespaced so keys never collide).
const KEY_GRP_TABLES: u64 = 1;
const KEY_GRP_VIEWS: u64 = 2;
const KEY_GRP_QUERIES: u64 = 3;
const KEY_OBJ_BASE: u64 = 1_000; // + obj_idx * 10
const KEY_OBJ_COLS_OFF: u64 = 1;
const KEY_OBJ_IDXS_OFF: u64 = 2;
const KEY_COL_BASE: u64 = 100_000; // + obj_idx * 1000 + col_idx
const KEY_IDX_BASE: u64 = 500_000; // + obj_idx * 1000 + idx_idx
const KEY_QUERY_BASE: u64 = 900_000; // + query_idx

struct AppState {
    db: Database,
    schema: Vec<SchemaObject>,
    active_object: Option<String>,
    where_clause: String,
    sort_col: Option<usize>, // visual table column index
    sort_asc: bool,
    filtered_count: usize,
    page_cache: PageCache,
    selected_row: Option<usize>,

    // SQL console result state
    sql_cols: Vec<String>,
    sql_rows: Vec<Vec<String>>,

    // Distribution chart state
    chart_col: Option<String>,
    chart_dist: Option<ColumnDistribution>,
    chart_hover_x: Option<f32>,
}

impl AppState {
    fn new(db: Database) -> Self {
        let schema = db.schema().unwrap_or_default();
        let active_object = schema
            .iter()
            .find(|o| o.name == "telemetry")
            .or_else(|| schema.first())
            .map(|o| o.name.clone());
        let mut st = Self {
            db,
            schema,
            active_object,
            where_clause: String::new(),
            sort_col: None,
            sort_asc: true,
            filtered_count: 0,
            page_cache: PageCache::default(),
            selected_row: None,
            sql_cols: Vec::new(),
            sql_rows: Vec::new(),
            chart_col: None,
            chart_dist: None,
            chart_hover_x: None,
        };
        st.reload_active_metadata();
        st
    }

    fn active_schema(&self) -> Option<&SchemaObject> {
        let name = self.active_object.as_deref()?;
        self.schema.iter().find(|o| o.name == name)
    }

    fn grid_columns(&self) -> Vec<String> {
        let Some(obj) = self.active_schema() else {
            return Vec::new();
        };
        let mut cols = Vec::with_capacity(obj.columns.len() + 1);
        if obj.has_rowid {
            cols.push("_rowid_".to_string());
        }
        for c in &obj.columns {
            cols.push(c.name.clone());
        }
        cols
    }

    fn reload_active_metadata(&mut self) {
        self.page_cache.clear();
        self.selected_row = None;
        let Some(obj) = self.active_schema().cloned() else {
            self.filtered_count = 0;
            self.chart_col = None;
            self.chart_dist = None;
            return;
        };
        self.filtered_count = self
            .db
            .query_count(&obj.name, &self.where_clause)
            .unwrap_or(0);
        // Pick an interesting default chart column (prefer REAL/INTEGER non-PK, else first col).
        let keep_chart = self
            .chart_col
            .as_deref()
            .is_some_and(|c| obj.columns.iter().any(|x| x.name == c));
        if !keep_chart {
            self.chart_col = obj
                .columns
                .iter()
                .find(|c| !c.pk && (c.col_type.contains("REAL") || c.col_type.contains("INT")))
                .or_else(|| obj.columns.first())
                .map(|c| c.name.clone());
        }
        self.refresh_chart_data();
    }

    fn refresh_chart_data(&mut self) {
        let (Some(obj), Some(col)) = (self.active_object.as_deref(), self.chart_col.as_deref())
        else {
            self.chart_dist = None;
            return;
        };
        self.chart_dist = self
            .db
            .column_distribution(obj, col, &self.where_clause)
            .ok();
    }

    fn fetch_cell(&mut self, row: usize, col: usize) -> String {
        let Some(obj) = self.active_schema().cloned() else {
            return String::new();
        };
        let page = row / PAGE_SIZE;
        let in_page = row % PAGE_SIZE;
        if self.page_cache.get(page).is_none() {
            let cols = self.grid_columns();
            let order_col = self
                .sort_col
                .and_then(|i| cols.get(i))
                .map(String::as_str);
            let rows = self
                .db
                .query_page(
                    &obj.name,
                    obj.has_rowid,
                    &self.where_clause,
                    order_col,
                    self.sort_asc,
                    PAGE_SIZE,
                    page * PAGE_SIZE,
                )
                .unwrap_or_default();
            self.page_cache.insert(page, rows);
        }
        self.page_cache
            .get(page)
            .and_then(|rows| rows.get(in_page))
            .and_then(|r| r.get(col))
            .cloned()
            .unwrap_or_default()
    }

    fn fetch_full_row(&mut self, row: usize) -> Option<Vec<String>> {
        let _ = self.fetch_cell(row, 0);
        let page = row / PAGE_SIZE;
        let in_page = row % PAGE_SIZE;
        self.page_cache
            .get(page)
            .and_then(|rows| rows.get(in_page))
            .cloned()
    }

    fn tree_children(&self, parent: Option<u64>) -> Vec<VirtualTreeItem> {
        match parent {
            None => {
                let n_tables = self
                    .schema
                    .iter()
                    .filter(|o| o.kind == ObjectKind::Table)
                    .count();
                let n_views = self
                    .schema
                    .iter()
                    .filter(|o| o.kind == ObjectKind::View)
                    .count();
                vec![
                    VirtualTreeItem::new(
                        KEY_GRP_TABLES,
                        format!("Tables ({n_tables})"),
                        n_tables > 0,
                    ),
                    VirtualTreeItem::new(
                        KEY_GRP_VIEWS,
                        format!("Views ({n_views})"),
                        n_views > 0,
                    ),
                    VirtualTreeItem::new(
                        KEY_GRP_QUERIES,
                        format!("Quick Queries ({})", PRESET_QUERIES.len()),
                        true,
                    ),
                ]
            }
            Some(KEY_GRP_TABLES) => self
                .schema
                .iter()
                .enumerate()
                .filter(|(_, o)| o.kind == ObjectKind::Table)
                .map(|(i, o)| {
                    VirtualTreeItem::new(
                        KEY_OBJ_BASE + (i as u64) * 10,
                        format!("{} ({})", o.name, format_count(o.row_count)),
                        true,
                    )
                })
                .collect(),
            Some(KEY_GRP_VIEWS) => self
                .schema
                .iter()
                .enumerate()
                .filter(|(_, o)| o.kind == ObjectKind::View)
                .map(|(i, o)| {
                    VirtualTreeItem::new(
                        KEY_OBJ_BASE + (i as u64) * 10,
                        format!("{} ({})", o.name, format_count(o.row_count)),
                        true,
                    )
                })
                .collect(),
            Some(KEY_GRP_QUERIES) => PRESET_QUERIES
                .iter()
                .enumerate()
                .map(|(i, (title, _))| {
                    VirtualTreeItem::new(KEY_QUERY_BASE + i as u64, *title, false)
                })
                .collect(),
            Some(k) if (KEY_OBJ_BASE..KEY_COL_BASE).contains(&k) => {
                let rel = k - KEY_OBJ_BASE;
                let obj_idx = (rel / 10) as usize;
                let sub = rel % 10;
                let Some(obj) = self.schema.get(obj_idx) else {
                    return Vec::new();
                };
                match sub {
                    0 => {
                        let mut out = vec![VirtualTreeItem::new(
                            k + KEY_OBJ_COLS_OFF,
                            format!("Columns ({})", obj.columns.len()),
                            !obj.columns.is_empty(),
                        )];
                        if !obj.indexes.is_empty() {
                            out.push(VirtualTreeItem::new(
                                k + KEY_OBJ_IDXS_OFF,
                                format!("Indexes ({})", obj.indexes.len()),
                                true,
                            ));
                        }
                        out
                    }
                    KEY_OBJ_COLS_OFF => obj
                        .columns
                        .iter()
                        .enumerate()
                        .map(|(ci, c)| {
                            let pk = if c.pk { " PK" } else { "" };
                            VirtualTreeItem::new(
                                KEY_COL_BASE + (obj_idx as u64) * 1000 + ci as u64,
                                format!("{} : {}{}", c.name, c.col_type, pk),
                                false,
                            )
                        })
                        .collect(),
                    KEY_OBJ_IDXS_OFF => obj
                        .indexes
                        .iter()
                        .enumerate()
                        .map(|(ii, idx)| {
                            VirtualTreeItem::new(
                                KEY_IDX_BASE + (obj_idx as u64) * 1000 + ii as u64,
                                idx.name.clone(),
                                false,
                            )
                        })
                        .collect(),
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }
}

#[derive(Clone)]
struct Ui {
    win: Window,
    state: Rc<RefCell<AppState>>,
    tabs: Tabs,
    tree: Tree,
    filter_input: TextInput,
    grid_info: Label,
    grid_table: Table,
    edit_col_combo: ComboBox,
    sql_presets: ComboBox,
    sql_editor: TextArea,
    sql_status: Label,
    sql_table: Table,
    inspector: RichText,
    chart_combo: ComboBox,
    chart_stats: Label,
    chart_canvas: Canvas,
    status_label: Label,
}

impl Ui {
    fn sync_all(&self) {
        self.tree.refresh();
        self.tree.set_expanded(TreeNodeId(KEY_GRP_TABLES), true);
        self.tree.set_expanded(TreeNodeId(KEY_GRP_VIEWS), true);
        self.sync_active_object();
    }

    fn sync_active_object(&self) {
        let (cols, count, obj_name, obj_cols, chart_col, engine, sort_col, sort_asc) = {
            let st = self.state.borrow();
            let obj_cols: Vec<String> = st
                .active_schema()
                .map(|o| o.columns.iter().map(|c| c.name.clone()).collect())
                .unwrap_or_default();
            (
                st.grid_columns(),
                st.filtered_count,
                st.active_object.clone().unwrap_or_else(|| "(none)".into()),
                obj_cols,
                st.chart_col.clone(),
                st.db.engine_label(),
                st.sort_col,
                st.sort_asc,
            )
        };

        let table_cols: Vec<Column> = cols
            .iter()
            .map(|name| {
                let width = if name == "_rowid_" {
                    70
                } else if name == "email" || name == "name" || name == "product" {
                    180
                } else {
                    115
                };
                Column::new(name).width(width)
            })
            .collect();
        self.grid_table.set_columns(&table_cols);
        self.grid_table.set_virtual_row_count(count);
        self.grid_table
            .set_sort_indicator(sort_col.map(|c| (c, sort_asc)));
        self.grid_table.refresh_rows();

        // Sync column selectors for editing and charting.
        let edit_refs: Vec<&str> = obj_cols.iter().map(String::as_str).collect();
        self.edit_col_combo.set_items(&edit_refs);
        if !obj_cols.is_empty() {
            let default_edit = obj_cols.len().min(2) - 1;
            self.edit_col_combo.set_selected(Some(default_edit));
        }

        self.chart_combo.set_items(&edit_refs);
        if let Some(cc) = &chart_col {
            if let Some(pos) = obj_cols.iter().position(|c| c == cc) {
                self.chart_combo.set_selected(Some(pos));
            }
        }

        self.update_grid_banner();
        self.render_inspector();
        self.update_chart_stats();
        self.chart_canvas.redraw();
        self.status_label.set_text(&format!(
            "{engine}  |  Active: {obj_name}  |  {} row(s)",
            format_count(count)
        ));
    }

    fn update_grid_banner(&self) {
        let st = self.state.borrow();
        let name = st.active_object.as_deref().unwrap_or("(none)");
        let kind = st
            .active_schema()
            .map(|o| {
                if o.kind == ObjectKind::View {
                    "VIEW"
                } else {
                    "TABLE"
                }
            })
            .unwrap_or("NONE");
        let filter_note = if st.where_clause.trim().is_empty() {
            String::new()
        } else {
            format!("  |  WHERE {}", st.where_clause.trim())
        };
        let sort_note = st
            .sort_col
            .and_then(|c| st.grid_columns().get(c).cloned())
            .map(|col| {
                format!(
                    "  |  ORDER BY {col} {}",
                    if st.sort_asc { "ASC" } else { "DESC" }
                )
            })
            .unwrap_or_default();
        self.grid_info.set_text(&format!(
            "{kind} {name} — {} rows (virtualized, {} pages cached){filter_note}{sort_note}",
            format_count(st.filtered_count),
            st.page_cache.len()
        ));
    }

    fn apply_filter(&self, clause: String) {
        let res = {
            let mut st = self.state.borrow_mut();
            let prev = st.where_clause.clone();
            st.where_clause = clause;
            if let Some(name) = st.active_object.clone() {
                match st.db.query_count(&name, &st.where_clause) {
                    Ok(cnt) => {
                        st.filtered_count = cnt;
                        st.page_cache.clear();
                        st.selected_row = None;
                        st.refresh_chart_data();
                        Ok(())
                    }
                    Err(e) => {
                        st.where_clause = prev;
                        Err(e)
                    }
                }
            } else {
                Ok(())
            }
        };
        match res {
            Ok(()) => {
                let count = self.state.borrow().filtered_count;
                self.grid_table.set_virtual_row_count(count);
                self.grid_table.refresh_rows();
                self.update_grid_banner();
                self.update_chart_stats();
                self.chart_canvas.redraw();
            }
            Err(err) => {
                message_box(
                    Some(self.win),
                    MessageKind::Error,
                    Buttons::Ok,
                    "Filter Error",
                    &format!("Invalid WHERE clause:\n{err}"),
                );
            }
        }
    }

    fn run_sql_from_editor(&self) {
        let sql = self.sql_editor.text();
        let outcome = self.state.borrow_mut().db.execute_sql(&sql);
        match outcome {
            Ok(res) => {
                let is_ddl_or_dml = res.columns.is_empty();
                self.sql_status.set_text(&res.message);
                let table_cols: Vec<Column> = res
                    .columns
                    .iter()
                    .map(|c| Column::new(c).width(130))
                    .collect();
                let nrows = res.rows.len();
                {
                    let mut st = self.state.borrow_mut();
                    st.sql_cols = res.columns;
                    st.sql_rows = res.rows;
                }
                self.sql_table.set_columns(&table_cols);
                self.sql_table.set_virtual_row_count(nrows);
                self.sql_table.refresh_rows();
                if is_ddl_or_dml {
                    self.refresh_schema();
                }
            }
            Err(err) => {
                self.sql_status.set_text(&format!("Error: {err}"));
                message_box(
                    Some(self.win),
                    MessageKind::Error,
                    Buttons::Ok,
                    "SQL Error",
                    &err,
                );
            }
        }
    }

    fn refresh_schema(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.schema = st.db.schema().unwrap_or_default();
            if st
                .active_object
                .as_deref()
                .is_none_or(|a| !st.schema.iter().any(|o| o.name == a))
            {
                st.active_object = st.schema.first().map(|o| o.name.clone());
            }
            st.reload_active_metadata();
        }
        self.sync_all();
    }

    fn open_database_file(&self) {
        let picked = FileDialog::new()
            .title("Open SQLite Database")
            .filter("SQLite Databases", &["db", "sqlite", "sqlite3"])
            .filter("All Files", &["*"])
            .open(Some(self.win));
        let Some(path) = picked else { return };
        let path_str = path.to_string_lossy().into_owned();
        match Database::open_file(&path_str) {
            Ok(db) => {
                *self.state.borrow_mut() = AppState::new(db);
                self.filter_input.set_text("");
                self.sync_all();
            }
            Err(err) => {
                message_box(
                    Some(self.win),
                    MessageKind::Error,
                    Buttons::Ok,
                    "Open Failed",
                    &format!("Could not open {path_str}:\n{err}"),
                );
            }
        }
    }

    fn reset_demo_db(&self) {
        *self.state.borrow_mut() = AppState::new(Database::open_demo());
        self.filter_input.set_text("");
        self.sync_all();
    }

    fn edit_selected_cell(&self) {
        let Some(row_idx) = self.grid_table.selected() else {
            message_box(
                Some(self.win),
                MessageKind::Info,
                Buttons::Ok,
                "Edit Cell",
                "Select a row in the Data Grid first.",
            );
            return;
        };
        let (table_name, has_rowid, col_name, col_grid_idx, row_vals) = {
            let mut st = self.state.borrow_mut();
            let Some(obj) = st.active_schema().cloned() else {
                return;
            };
            let edit_idx = self.edit_col_combo.selected().unwrap_or(0);
            let Some(col) = obj.columns.get(edit_idx) else {
                return;
            };
            let row_vals = st.fetch_full_row(row_idx);
            let grid_idx = if obj.has_rowid { edit_idx + 1 } else { edit_idx };
            (obj.name, obj.has_rowid, col.name.clone(), grid_idx, row_vals)
        };
        if !has_rowid {
            message_box(
                Some(self.win),
                MessageKind::Info,
                Buttons::Ok,
                "Read-Only View",
                "Views and WITHOUT ROWID tables cannot be edited directly here.",
            );
            return;
        }
        let Some(row_vals) = row_vals else { return };
        let rowid = row_vals.first().cloned().unwrap_or_default();
        let current = row_vals.get(col_grid_idx).cloned().unwrap_or_default();

        let prompt_msg = format!("Update {table_name}.{col_name} (rowid {rowid}):");
        let Some(new_val) = Prompt::new("Edit Cell")
            .message(&prompt_msg)
            .initial(&current)
            .run(Some(self.win))
        else {
            return;
        };
        let res = self
            .state
            .borrow_mut()
            .db
            .update_cell(&table_name, &rowid, &col_name, &new_val);
        match res {
            Ok(_) => {
                {
                    let mut st = self.state.borrow_mut();
                    st.page_cache.clear();
                    st.refresh_chart_data();
                }
                self.grid_table.refresh_rows();
                self.render_inspector();
                self.update_chart_stats();
                self.chart_canvas.redraw();
            }
            Err(err) => {
                message_box(
                    Some(self.win),
                    MessageKind::Error,
                    Buttons::Ok,
                    "Update Failed",
                    &err,
                );
            }
        }
    }

    fn delete_selected_row(&self) {
        let Some(row_idx) = self.grid_table.selected() else {
            message_box(
                Some(self.win),
                MessageKind::Info,
                Buttons::Ok,
                "Delete Row",
                "Select a row in the Data Grid first.",
            );
            return;
        };
        let (table_name, has_rowid, rowid) = {
            let mut st = self.state.borrow_mut();
            let Some(obj) = st.active_schema().cloned() else {
                return;
            };
            let rowid = st
                .fetch_full_row(row_idx)
                .and_then(|r| r.first().cloned())
                .unwrap_or_default();
            (obj.name, obj.has_rowid, rowid)
        };
        if !has_rowid {
            message_box(
                Some(self.win),
                MessageKind::Info,
                Buttons::Ok,
                "Read-Only",
                "Cannot delete rows from a view.",
            );
            return;
        }
        let ans = message_box(
            Some(self.win),
            MessageKind::Question,
            Buttons::YesNo,
            "Delete Row",
            &format!("Delete rowid {rowid} from table \"{table_name}\"?"),
        );
        if ans != Answer::Yes {
            return;
        }
        let res = self.state.borrow_mut().db.delete_row(&table_name, &rowid);
        match res {
            Ok(_) => self.refresh_schema(),
            Err(err) => {
                message_box(
                    Some(self.win),
                    MessageKind::Error,
                    Buttons::Ok,
                    "Delete Failed",
                    &err,
                );
            }
        }
    }

    fn render_inspector(&self) {
        let mut st = self.state.borrow_mut();
        let Some(obj) = st.active_schema().cloned() else {
            let mut doc = RichDoc::new();
            doc.heading(1, "No Active Object");
            doc.paragraph("Select a table or view from the Schema Explorer on the left.");
            self.inspector.set_doc(&doc);
            return;
        };
        let selected_row_idx = st.selected_row;
        let selected_row_data = selected_row_idx.and_then(|r| st.fetch_full_row(r));
        let cols = st.grid_columns();
        let other_objects: Vec<String> = st.schema.iter().map(|o| o.name.clone()).collect();
        drop(st);

        let mut doc = RichDoc::new();
        let kind_tag = if obj.kind == ObjectKind::View {
            "VIEW"
        } else {
            "TABLE"
        };
        doc.heading(1, &format!("{kind_tag}: {}", obj.name));
        doc.styled(
            format!(
                "Rows: {}   |   Columns: {}   |   Indexes: {}\n\n",
                format_count(obj.row_count),
                obj.columns.len(),
                obj.indexes.len()
            ),
            TextStyle::new().fg(Color::rgb(90, 105, 125)),
        );

        // Selected row details if a row is highlighted in the grid.
        if let (Some(r_idx), Some(vals)) = (selected_row_idx, selected_row_data) {
            doc.heading(2, &format!("Selected Row #{}", r_idx + 1));
            for (c, v) in cols.iter().zip(vals.iter()) {
                doc.styled(
                    format!("  {c:<16} "),
                    TextStyle::new().bold().monospace(),
                );
                let val_color = if v == "NULL" {
                    Color::rgb(150, 150, 160)
                } else {
                    Color::rgb(25, 90, 60)
                };
                doc.styled(
                    format!("{v}\n"),
                    TextStyle::new().monospace().fg(val_color),
                );
            }
            doc.newline();
        }

        // Columns table with clickable plot links.
        doc.heading(2, "Columns");
        for c in &obj.columns {
            doc.plain("  • ");
            doc.styled(format!("{:<18}", c.name), TextStyle::new().bold().monospace());
            doc.styled(
                format!(" {:<10}", c.col_type),
                TextStyle::new().monospace().fg(Color::rgb(0, 110, 130)),
            );
            if c.pk {
                doc.styled(
                    " [PK]",
                    TextStyle::new().bold().fg(Color::rgb(180, 90, 0)),
                );
            }
            if c.not_null {
                doc.styled(
                    " NOT NULL",
                    TextStyle::new().fg(Color::rgb(120, 60, 140)),
                );
            }
            if !c.default_val.is_empty() {
                doc.styled(
                    format!(" DEFAULT {}", c.default_val),
                    TextStyle::new().monospace(),
                );
            }
            doc.plain("  ");
            doc.link("[Plot]", &format!("chart:{}", c.name));
            doc.newline();
        }

        // Syntax-highlighted DDL.
        doc.newline();
        doc.heading(2, "SQL Definition (DDL)");
        push_highlighted_sql(&mut doc, &obj.sql);
        doc.newline();

        if !obj.indexes.is_empty() {
            doc.newline();
            doc.heading(2, "Indexes");
            for idx in &obj.indexes {
                doc.styled(format!("  {}\n", idx.name), TextStyle::new().bold());
                if !idx.sql.is_empty() {
                    push_highlighted_sql(&mut doc, &idx.sql);
                    doc.newline();
                }
            }
        }

        // Quick navigation links to all schema objects.
        doc.newline();
        doc.heading(2, "Jump to Object");
        doc.plain("  ");
        for (i, name) in other_objects.iter().enumerate() {
            if i > 0 {
                doc.styled("  ·  ", TextStyle::new().fg(Color::rgb(130, 130, 140)));
            }
            doc.link(name, &format!("table:{name}"));
        }
        doc.newline();

        self.inspector.set_doc(&doc);
        self.inspector.scroll_to_top();
    }

    fn update_chart_stats(&self) {
        let st = self.state.borrow();
        let col = st.chart_col.as_deref().unwrap_or("—");
        let text = match &st.chart_dist {
            Some(ColumnDistribution::Numeric {
                count,
                min,
                mean,
                median,
                p95,
                max,
                ..
            }) => format!(
                "{col} (n={}):  min={min:.2}   median={median:.2}   mean={mean:.2}   p95={p95:.2}   max={max:.2}",
                format_count(*count)
            ),
            Some(ColumnDistribution::Categorical { buckets, total }) => format!(
                "{col} (n={}):  {} top categories shown",
                format_count(*total),
                buckets.len()
            ),
            None => format!("{col}: no data"),
        };
        self.chart_stats.set_text(&text);
    }
}

fn push_highlighted_sql(doc: &mut RichDoc, sql: &str) {
    let keywords = [
        "CREATE", "TABLE", "VIEW", "INDEX", "PRIMARY", "KEY", "NOT", "NULL", "UNIQUE",
        "DEFAULT", "REFERENCES", "INTEGER", "TEXT", "REAL", "BLOB", "SELECT", "FROM",
        "JOIN", "ON", "AS", "WHERE", "ORDER", "BY", "GROUP", "LIMIT",
    ];
    let kw_style = TextStyle::new()
        .monospace()
        .bold()
        .fg(Color::rgb(20, 85, 185));
    let base_style = TextStyle::new()
        .monospace()
        .fg(Color::rgb(45, 50, 60));

    let mut token = String::new();
    for ch in sql.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            token.push(ch);
        } else {
            if !token.is_empty() {
                let upper = token.to_ascii_uppercase();
                let style = if keywords.contains(&upper.as_str()) {
                    kw_style.clone()
                } else {
                    base_style.clone()
                };
                doc.styled(&token, style);
                token.clear();
            }
            doc.styled(ch.to_string(), base_style.clone());
        }
    }
    if !token.is_empty() {
        let upper = token.to_ascii_uppercase();
        let style = if keywords.contains(&upper.as_str()) {
            kw_style
        } else {
            base_style
        };
        doc.styled(&token, style);
    }
}

fn paint_distribution(p: &mut Painter, w_px: i32, h_px: i32, state: &AppState) {
    let w = w_px as f32;
    let h = h_px as f32;
    p.clear(Color::rgb(248, 250, 252));
    if w < 120.0 || h < 80.0 {
        return;
    }

    let pad_l = 58.0;
    let pad_r = 22.0;
    let pad_t = 34.0;
    let pad_b = 52.0;
    let plot_w = (w - pad_l - pad_r).max(10.0);
    let plot_h = (h - pad_t - pad_b).max(10.0);

    // Chart frame & horizontal grid lines.
    p.fill_rect(pad_l, pad_t, plot_w, plot_h, Color::WHITE);
    p.stroke_rect(pad_l, pad_t, plot_w, plot_h, Color::rgb(210, 218, 228), 1.0);

    let Some(dist) = &state.chart_dist else {
        p.text(
            pad_l + 16.0,
            pad_t + 24.0,
            "Select a table and column to plot its distribution.",
            Color::rgb(110, 120, 135),
            13.0,
            false,
        );
        return;
    };

    let col_title = state.chart_col.as_deref().unwrap_or("Column");
    let tbl_title = state.active_object.as_deref().unwrap_or("");
    p.text(
        pad_l,
        10.0,
        &format!("Distribution of {tbl_title}.{col_title}"),
        Color::rgb(30, 41, 59),
        13.0,
        false,
    );

    match dist {
        ColumnDistribution::Numeric { bins, .. } => {
            let max_c = bins.iter().map(|b| b.2).max().unwrap_or(1).max(1);
            draw_y_grid(p, pad_l, pad_t, plot_w, plot_h, max_c);
            let n = bins.len().max(1);
            let bar_step = plot_w / n as f32;
            let gap = (bar_step * 0.14).clamp(1.0, 5.0);
            let mut hovered: Option<String> = None;

            for (i, &(lo, hi, cnt)) in bins.iter().enumerate() {
                let bx = pad_l + i as f32 * bar_step + gap * 0.5;
                let bw = (bar_step - gap).max(2.0);
                let bh = (cnt as f32 / max_c as f32) * (plot_h - 6.0);
                let by = pad_t + plot_h - bh;
                let is_hover = state
                    .chart_hover_x
                    .is_some_and(|hx| hx >= bx && hx <= bx + bw);
                let fill = if is_hover {
                    Color::rgb(37, 99, 235)
                } else {
                    Color::rgb(59, 130, 246)
                };
                if bh > 0.5 {
                    p.fill_rounded_rect(bx, by, bw, bh, 2.5, fill);
                }
                if i % 3 == 0 || i + 1 == n {
                    p.text(
                        bx,
                        pad_t + plot_h + 8.0,
                        &format!("{lo:.0}"),
                        Color::rgb(90, 100, 115),
                        10.0,
                        true,
                    );
                }
                if is_hover {
                    hovered = Some(format!("[{lo:.1} .. {hi:.1}): {} rows", format_count(cnt)));
                }
            }
            if let Some(tip) = hovered {
                p.text(
                    pad_l + plot_w - 220.0_f32.min(plot_w),
                    10.0,
                    &tip,
                    Color::rgb(30, 64, 175),
                    11.5,
                    true,
                );
            }
        }
        ColumnDistribution::Categorical { buckets, total } => {
            let max_c = buckets.iter().map(|b| b.1).max().unwrap_or(1).max(1);
            draw_y_grid(p, pad_l, pad_t, plot_w, plot_h, max_c);
            let n = buckets.len().max(1);
            let bar_step = plot_w / n as f32;
            let gap = (bar_step * 0.22).clamp(3.0, 12.0);
            let palette = [
                Color::rgb(14, 165, 233),
                Color::rgb(16, 185, 129),
                Color::rgb(245, 158, 11),
                Color::rgb(139, 92, 246),
                Color::rgb(236, 72, 153),
                Color::rgb(99, 102, 241),
            ];
            let mut hovered: Option<String> = None;

            for (i, (label, cnt)) in buckets.iter().enumerate() {
                let bx = pad_l + i as f32 * bar_step + gap * 0.5;
                let bw = (bar_step - gap).max(4.0);
                let bh = (*cnt as f32 / max_c as f32) * (plot_h - 6.0);
                let by = pad_t + plot_h - bh;
                let is_hover = state
                    .chart_hover_x
                    .is_some_and(|hx| hx >= bx && hx <= bx + bw);
                let base = palette[i % palette.len()];
                let fill = if is_hover {
                    Color::rgb(30, 41, 59)
                } else {
                    base
                };
                if bh > 0.5 {
                    p.fill_rounded_rect(bx, by, bw, bh, 3.0, fill);
                }
                let short: String = label.chars().take(10).collect();
                p.text(
                    bx,
                    pad_t + plot_h + 8.0,
                    &short,
                    Color::rgb(70, 80, 95),
                    10.0,
                    false,
                );
                if is_hover {
                    let pct = (*cnt as f64 / (*total).max(1) as f64) * 100.0;
                    hovered = Some(format!("{label}: {} ({pct:.1}%)", format_count(*cnt)));
                }
            }
            if let Some(tip) = hovered {
                p.text(
                    pad_l + plot_w - 240.0_f32.min(plot_w),
                    10.0,
                    &tip,
                    Color::rgb(15, 118, 110),
                    11.5,
                    true,
                );
            }
        }
    }
}

fn draw_y_grid(p: &mut Painter, pad_l: f32, pad_t: f32, plot_w: f32, plot_h: f32, max_c: usize) {
    for step in 0..=4 {
        let frac = step as f32 / 4.0;
        let y = pad_t + plot_h - frac * plot_h;
        p.line(pad_l, y, pad_l + plot_w, y, Color::rgb(236, 240, 245), 1.0);
        let val = (max_c as f32 * frac).round() as usize;
        p.text(
            6.0,
            y - 6.0,
            &format_count(val),
            Color::rgb(100, 112, 128),
            10.0,
            true,
        );
    }
}

fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn main() {
    let app = App::new("sqlite_browser").expect("init rungui");
    let win = Window::new("rungui — SQLite Browser & Editor");
    win.set_size(1120, 720);
    win.set_min_size(760, 500);

    let state = Rc::new(RefCell::new(AppState::new(Database::open_demo())));

    // Menu bar
    let mbar = MenuBar::new(win);
    let m_db = Menu::new(mbar, "&Database");
    let mi_open = MenuItem::new(m_db, "&Open SQLite File...");
    mi_open.set_accel("Ctrl+O");
    let mi_demo = MenuItem::new(m_db, "&Reset Demo Database");
    mi_demo.set_accel("Ctrl+N");
    let mi_refresh = MenuItem::new(m_db, "Re&fresh Schema");
    mi_refresh.set_accel("F5");
    MenuSeparator::new(m_db);
    let mi_quit = MenuItem::new(m_db, "&Quit");
    mi_quit.set_accel("Ctrl+Q");

    let m_query = Menu::new(mbar, "&Query");
    let mi_run = MenuItem::new(m_query, "&Run SQL");
    mi_run.set_accel("Ctrl+R");
    let mi_clear_filter = MenuItem::new(m_query, "&Clear WHERE Filter");

    let m_view = Menu::new(mbar, "&View");
    let mi_tab_grid = MenuItem::new(m_view, "Data Grid");
    let mi_tab_sql = MenuItem::new(m_view, "SQL Console");
    let mi_tab_schema = MenuItem::new(m_view, "Schema & Inspector");
    let mi_tab_chart = MenuItem::new(m_view, "Distribution Chart");

    let root = VBox::new(win);
    root.set_padding(6);
    root.set_spacing(6);
    root.set_expand(1.0);

    // Top toolbar
    let toolbar = HBox::new(root);
    toolbar.set_spacing(6);
    let btn_open = Button::new(toolbar, "Open DB...");
    let btn_demo = Button::new(toolbar, "Demo DB");
    let btn_refresh = Button::new(toolbar, "Refresh");
    Label::new(toolbar, "WHERE:");
    let filter_input = TextInput::new(toolbar);
    filter_input.set_placeholder("e.g. status >= 500 AND latency_ms > 150");
    filter_input.set_expand(1.0);
    let btn_apply_filter = Button::new(toolbar, "Apply");
    let btn_clear_filter = Button::new(toolbar, "Clear");

    // Main horizontal splitter
    let main_split = Splitter::new(root, Orientation::Horizontal);
    main_split.set_expand(1.0);
    main_split.set_position(250);

    // Left: lazy virtual Tree schema explorer
    let left_pane = VBox::new(main_split);
    left_pane.set_spacing(4);
    Label::new(left_pane, "Schema Explorer");
    let tree = Tree::new(left_pane);
    tree.set_expand(1.0);

    // Right: Tabs
    let tabs = Tabs::new(main_split);
    tabs.set_expand(1.0);

    // Tab 1: Virtualized Data Grid
    let p_grid = tabs.add_page("Data Grid");
    let grid_tab = VBox::new(p_grid);
    grid_tab.set_padding(6);
    grid_tab.set_spacing(6);
    grid_tab.set_expand(1.0);
    let grid_info = Label::new(grid_tab, "");
    let grid_bar = HBox::new(grid_tab);
    grid_bar.set_spacing(6);
    Label::new(grid_bar, "Edit col:");
    let edit_col_combo = ComboBox::new(grid_bar);
    edit_col_combo.set_min_size(120, 0);
    let btn_edit_cell = Button::new(grid_bar, "Edit Cell...");
    let btn_delete_row = Button::new(grid_bar, "Delete Row");
    Spacer::new(grid_bar);
    let grid_table = Table::new(grid_tab);
    grid_table.set_expand(1.0);

    // Tab 2: SQL Console
    let p_sql = tabs.add_page("SQL Console");
    let sql_split = Splitter::new(p_sql, Orientation::Vertical);
    sql_split.set_expand(1.0);
    sql_split.set_position(220);

    let sql_top = VBox::new(sql_split);
    sql_top.set_padding(6);
    sql_top.set_spacing(6);
    let sql_bar = HBox::new(sql_top);
    sql_bar.set_spacing(6);
    let sql_presets = ComboBox::new(sql_bar);
    sql_presets.set_min_size(220, 0);
    let preset_titles: Vec<&str> = PRESET_QUERIES.iter().map(|(t, _)| *t).collect();
    sql_presets.set_items(&preset_titles);
    sql_presets.set_selected(Some(0));
    let btn_run_sql = Button::new(sql_bar, "Run SQL");
    Spacer::new(sql_bar);
    let sql_status = Label::new(sql_top, "Ready — choose a preset or write any SQLite query.");
    let sql_editor = TextArea::new(sql_top);
    sql_editor.set_monospace(true);
    sql_editor.set_expand(1.0);
    sql_editor.set_text(PRESET_QUERIES[0].1);

    let sql_bottom = VBox::new(sql_split);
    sql_bottom.set_padding(6);
    let sql_table = Table::new(sql_bottom);
    sql_table.set_expand(1.0);

    // Tab 3: Schema & Row Inspector (RichText)
    let p_schema = tabs.add_page("Schema & Inspector");
    let inspector_box = VBox::new(p_schema);
    inspector_box.set_padding(6);
    inspector_box.set_expand(1.0);
    let inspector = RichText::new(inspector_box);
    inspector.set_expand(1.0);

    // Tab 4: Distribution Chart (Canvas)
    let p_chart = tabs.add_page("Distribution Chart");
    let chart_tab = VBox::new(p_chart);
    chart_tab.set_padding(6);
    chart_tab.set_spacing(6);
    chart_tab.set_expand(1.0);
    let chart_bar = HBox::new(chart_tab);
    chart_bar.set_spacing(8);
    Label::new(chart_bar, "Column:");
    let chart_combo = ComboBox::new(chart_bar);
    chart_combo.set_min_size(140, 0);
    Spacer::new(chart_bar);
    let chart_stats = Label::new(chart_tab, "");
    let chart_canvas = Canvas::new(chart_tab);
    chart_canvas.set_expand(1.0);

    let status_label = Label::new(root, "");

    let ui = Ui {
        win,
        state: Rc::clone(&state),
        tabs,
        tree,
        filter_input,
        grid_info,
        grid_table,
        edit_col_combo,
        sql_presets,
        sql_editor,
        sql_status,
        sql_table,
        inspector,
        chart_combo,
        chart_stats,
        chart_canvas,
        status_label,
    };

    // Context menu for the Data Grid
    let ctx_menu = PopupMenu::new();
    let cm_inspect = MenuItem::new(ctx_menu, "Inspect Row");
    let cm_edit = MenuItem::new(ctx_menu, "Edit Selected Column...");
    MenuSeparator::new(ctx_menu);
    let cm_del = MenuItem::new(ctx_menu, "Delete Row...");
    {
        let u = ui.clone();
        cm_inspect.on_click(move || {
            u.render_inspector();
            u.tabs.set_selected(2);
        });
    }
    {
        let u = ui.clone();
        cm_edit.on_click(move || u.edit_selected_cell());
    }
    {
        let u = ui.clone();
        cm_del.on_click(move || u.delete_selected_row());
    }

    // Wire virtualized Data Grid provider.
    {
        let st = Rc::clone(&state);
        grid_table.set_data_source(0, move |row, col| st.borrow_mut().fetch_cell(row, col));
    }

    // Wire virtualized SQL result provider.
    {
        let st = Rc::clone(&state);
        sql_table.set_data_source(0, move |row, col| {
            st.borrow()
                .sql_rows
                .get(row)
                .and_then(|r| r.get(col))
                .cloned()
                .unwrap_or_default()
        });
    }

    // Wire lazy virtual Tree schema explorer.
    {
        let st = Rc::clone(&state);
        tree.set_data_source(move |parent| st.borrow().tree_children(parent.map(|n| n.0)));
    }

    // Tree selection handler: switch table/view, chart column, or run preset query.
    {
        let u = ui.clone();
        tree.on_select(move |node| {
            let Some(node) = node else { return };
            let k = node.0;
            if (KEY_OBJ_BASE..KEY_COL_BASE).contains(&k) {
                let obj_idx = ((k - KEY_OBJ_BASE) / 10) as usize;
                let name = u.state.borrow().schema.get(obj_idx).map(|o| o.name.clone());
                if let Some(name) = name {
                    {
                        let mut st = u.state.borrow_mut();
                        st.active_object = Some(name);
                        st.where_clause.clear();
                        st.sort_col = None;
                        st.sort_asc = true;
                        st.reload_active_metadata();
                    }
                    u.filter_input.set_text("");
                    u.sync_active_object();
                }
            } else if (KEY_COL_BASE..KEY_IDX_BASE).contains(&k) {
                let rel = k - KEY_COL_BASE;
                let obj_idx = (rel / 1000) as usize;
                let col_idx = (rel % 1000) as usize;
                let picked = {
                    let st = u.state.borrow();
                    st.schema.get(obj_idx).and_then(|o| {
                        o.columns
                            .get(col_idx)
                            .map(|c| (o.name.clone(), c.name.clone()))
                    })
                };
                if let Some((obj_name, col_name)) = picked {
                    {
                        let mut st = u.state.borrow_mut();
                        if st.active_object.as_deref() != Some(&obj_name) {
                            st.active_object = Some(obj_name);
                            st.where_clause.clear();
                            st.sort_col = None;
                            st.reload_active_metadata();
                        }
                        st.chart_col = Some(col_name);
                        st.refresh_chart_data();
                    }
                    u.sync_active_object();
                    u.tabs.set_selected(3);
                }
            } else if k >= KEY_QUERY_BASE {
                let q_idx = (k - KEY_QUERY_BASE) as usize;
                if let Some((_, sql)) = PRESET_QUERIES.get(q_idx) {
                    u.sql_presets.set_selected(Some(q_idx));
                    u.sql_editor.set_text(sql);
                    u.tabs.set_selected(1);
                    u.run_sql_from_editor();
                }
            }
        });
    }

    // Data Grid interactions: sort, select, double-click inspect, right-click context menu.
    {
        let u = ui.clone();
        grid_table.on_column_click(move |col| {
            {
                let mut st = u.state.borrow_mut();
                if st.sort_col == Some(col) {
                    st.sort_asc = !st.sort_asc;
                } else {
                    st.sort_col = Some(col);
                    st.sort_asc = true;
                }
                st.page_cache.clear();
            }
            let (sc, asc) = {
                let st = u.state.borrow();
                (st.sort_col, st.sort_asc)
            };
            u.grid_table.set_sort_indicator(sc.map(|c| (c, asc)));
            u.grid_table.refresh_rows();
            u.update_grid_banner();
        });
    }
    {
        let u = ui.clone();
        grid_table.on_select(move |row| {
            u.state.borrow_mut().selected_row = row;
            u.render_inspector();
            u.update_grid_banner();
        });
    }
    {
        let u = ui.clone();
        grid_table.on_activate(move |row| {
            u.state.borrow_mut().selected_row = Some(row);
            u.render_inspector();
            u.tabs.set_selected(2);
        });
    }
    {
        grid_table.on_context_menu(move |x, y| {
            ctx_menu.show_at(win, x, y);
        });
    }

    // RichText link clicks (`table:<name>`, `chart:<col>`).
    {
        let u = ui.clone();
        inspector.on_link(move |target| {
            if let Some(tbl) = target.strip_prefix("table:") {
                {
                    let mut st = u.state.borrow_mut();
                    st.active_object = Some(tbl.to_string());
                    st.where_clause.clear();
                    st.sort_col = None;
                    st.reload_active_metadata();
                }
                u.filter_input.set_text("");
                u.sync_active_object();
            } else if let Some(col) = target.strip_prefix("chart:") {
                {
                    let mut st = u.state.borrow_mut();
                    st.chart_col = Some(col.to_string());
                    st.refresh_chart_data();
                }
                u.sync_active_object();
                u.tabs.set_selected(3);
            }
        });
    }

    // Canvas painter & hover crosshair.
    {
        let st = Rc::clone(&state);
        chart_canvas.on_paint(move |p, w, h| paint_distribution(p, w, h, &st.borrow()));
    }
    {
        let st = Rc::clone(&state);
        chart_canvas.on_mouse_move(move |x, _y| {
            st.borrow_mut().chart_hover_x = Some(x as f32);
            chart_canvas.redraw();
        });
    }
    {
        let u = ui.clone();
        chart_combo.on_select(move |idx| {
            let Some(idx) = idx else { return };
            let col = u
                .state
                .borrow()
                .active_schema()
                .and_then(|o| o.columns.get(idx))
                .map(|c| c.name.clone());
            if let Some(col) = col {
                {
                    let mut st = u.state.borrow_mut();
                    st.chart_col = Some(col);
                    st.chart_hover_x = None;
                    st.refresh_chart_data();
                }
                u.update_chart_stats();
                u.chart_canvas.redraw();
            }
        });
    }

    // Toolbar, SQL console, and MenuBar handlers.
    {
        let u = ui.clone();
        btn_open.on_click(move || u.open_database_file());
    }
    {
        let u = ui.clone();
        mi_open.on_click(move || u.open_database_file());
    }
    {
        let u = ui.clone();
        btn_demo.on_click(move || u.reset_demo_db());
    }
    {
        let u = ui.clone();
        mi_demo.on_click(move || u.reset_demo_db());
    }
    {
        let u = ui.clone();
        btn_refresh.on_click(move || u.refresh_schema());
    }
    {
        let u = ui.clone();
        mi_refresh.on_click(move || u.refresh_schema());
    }
    mi_quit.on_click(App::quit);
    {
        let u = ui.clone();
        btn_apply_filter.on_click(move || u.apply_filter(u.filter_input.text()));
    }
    {
        let u = ui.clone();
        filter_input.on_activate(move || u.apply_filter(u.filter_input.text()));
    }
    {
        let u = ui.clone();
        btn_clear_filter.on_click(move || {
            u.filter_input.set_text("");
            u.apply_filter(String::new());
        });
    }
    {
        let u = ui.clone();
        mi_clear_filter.on_click(move || {
            u.filter_input.set_text("");
            u.apply_filter(String::new());
        });
    }
    {
        let u = ui.clone();
        btn_edit_cell.on_click(move || u.edit_selected_cell());
    }
    {
        let u = ui.clone();
        btn_delete_row.on_click(move || u.delete_selected_row());
    }
    {
        let u = ui.clone();
        sql_presets.on_select(move |idx| {
            let Some(idx) = idx else { return };
            if let Some((_, sql)) = PRESET_QUERIES.get(idx) {
                u.sql_editor.set_text(sql);
                u.run_sql_from_editor();
            }
        });
    }
    {
        let u = ui.clone();
        btn_run_sql.on_click(move || u.run_sql_from_editor());
    }
    {
        let u = ui.clone();
        mi_run.on_click(move || {
            u.tabs.set_selected(1);
            u.run_sql_from_editor();
        });
    }
    mi_tab_grid.on_click(move || tabs.set_selected(0));
    mi_tab_sql.on_click(move || tabs.set_selected(1));
    mi_tab_schema.on_click(move || tabs.set_selected(2));
    mi_tab_chart.on_click(move || tabs.set_selected(3));

    // Initial load.
    ui.sync_all();
    ui.run_sql_from_editor();

    win.show();
    app.run();
}
