//! Multi-column `Table`.

use super::*;

/// Calls `core::freeze(id, false)` on drop so a panicking batch closure cannot leave it frozen.
pub(super) struct Thaw(pub(super) WidgetId);
impl Drop for Thaw {
    fn drop(&mut self) {
        core::freeze(self.0, false)
    }
}

fn cells<S: AsRef<str>>(c: &[S]) -> Vec<String> {
    c.iter().map(|s| s.as_ref().to_string()).collect()
}

/// Maximum row count accepted for a virtual [`Table`] (fits in signed 32-bit native row indices).
pub const MAX_VIRTUAL_ROWS: usize = i32::MAX as usize;

impl Table {
    /// An empty table without columns.
    pub fn new(parent: impl Into<WidgetId>) -> Table {
        make(Table::from_id, Kind::Table, parent, |_| {})
    }
    /// Attach a lazy data source for an unbounded or large backing store.
    ///
    /// Switches the table to virtual mode with `row_count` rows (clamped to [`MAX_VIRTUAL_ROWS`]).
    /// `cell_provider(row, col)` is called on demand for visible rows only; no copy of the rows is
    /// stored in the toolkit. Calling [`Table::set_rows`] or [`Table::clear`] exits virtual mode.
    pub fn set_data_source(
        &self,
        row_count: usize,
        cell_provider: impl FnMut(usize, usize) -> String + 'static,
    ) {
        let count = row_count.min(MAX_VIRTUAL_ROWS);
        core::data_update(self.id(), core::Data::TableRows, |n| {
            if let Some(t) = n.table_mut() {
                t.rows.clear();
                t.virtual_count = Some(count);
                t.data_source = Some(Box::new(cell_provider));
                t.sel.truncate_to(count);
            }
        });
    }
    /// Update the row count of a virtual table (no-op unless [`Table::set_data_source`] is active)
    /// and trigger a repaint of visible rows.
    pub fn set_virtual_row_count(&self, row_count: usize) {
        let count = row_count.min(MAX_VIRTUAL_ROWS);
        core::data_update(self.id(), core::Data::TableRows, |n| {
            if let Some(t) = n.table_mut().filter(|t| t.virtual_count.is_some()) {
                t.virtual_count = Some(count);
                t.sel.truncate_to(count);
            }
        });
    }
    /// Ask the backend to re-query visible cells from the virtual data source (e.g. after the
    /// backing store was sorted, filtered or updated in place).
    pub fn refresh_rows(&self) {
        if self.is_virtual() {
            core::push(self.id(), core::Data::TableRows);
        }
    }
    /// Whether this table is backed by a virtual data source ([`Table::set_data_source`]).
    pub fn is_virtual(&self) -> bool {
        core::read(self.id(), |n| {
            n.table().is_some_and(|t| t.virtual_count.is_some())
        })
        .unwrap_or(false)
    }
    /// Replace the columns (rows and selection are kept). At most [`MAX_COLUMNS`] are kept.
    pub fn set_columns(&self, cols: &[Column]) {
        let v = cols[..cols.len().min(MAX_COLUMNS)].to_vec();
        core::data_update(self.id(), core::Data::TableAll, |n| {
            if let Some(t) = n.table_mut() {
                t.columns = v;
                if t.sort.is_some_and(|(c, _)| c >= t.columns.len()) {
                    t.sort = None;
                }
            }
        });
    }
    /// Append a column.
    pub fn add_column(&self, col: Column) {
        core::data_update(self.id(), core::Data::TableAll, |n| {
            if let Some(t) = n.table_mut().filter(|t| t.columns.len() < MAX_COLUMNS) {
                t.columns.push(col);
            }
        });
    }
    /// The columns.
    pub fn columns(&self) -> Vec<Column> {
        core::read(self.id(), |n| n.table().map(|t| t.columns.clone()))
            .flatten()
            .unwrap_or_default()
    }
    /// Replace all rows (exits virtual mode if a data source was attached).
    /// The selection is cleared if it is now out of range.
    pub fn set_rows<S: AsRef<str>>(&self, rows: &[Vec<S>]) {
        let v: Vec<Vec<String>> = rows.iter().map(|r| cells(r)).collect();
        core::data_update(self.id(), core::Data::TableRows, |n| {
            if let Some(t) = n.table_mut() {
                t.virtual_count = None;
                t.data_source = None;
                t.rows = v;
                t.sel.truncate_to(t.rows.len());
            }
        });
    }
    /// Append a row (missing cells are empty).
    pub fn push_row<S: AsRef<str>>(&self, row: &[S]) {
        let v = cells(row);
        core::data_update(self.id(), core::Data::TableRows, |n| {
            if let Some(t) = n.table_mut() {
                t.rows.push(v);
            }
        });
    }
    /// Insert before `index` (clamped); the selection follows its row.
    pub fn insert_row<S: AsRef<str>>(&self, index: usize, row: &[S]) {
        let v = cells(row);
        core::data_update(self.id(), core::Data::TableRows, |n| {
            if let Some(t) = n.table_mut() {
                let i = index.min(t.rows.len());
                t.rows.insert(i, v);
                t.sel.on_insert(i);
            }
        });
    }
    /// Remove a row (ignored if out of range); the selection follows its row or clears.
    pub fn remove_row(&self, index: usize) {
        core::data_update(self.id(), core::Data::TableRows, |n| {
            if let Some(t) = n.table_mut() {
                if index < t.rows.len() {
                    t.rows.remove(index);
                    t.sel.on_remove(index);
                }
            }
        });
    }
    /// Remove every row (and detach any virtual data source).
    pub fn clear(&self) {
        core::data_update(self.id(), core::Data::TableRows, |n| {
            if let Some(t) = n.table_mut() {
                t.virtual_count = None;
                t.data_source = None;
                t.rows.clear();
                t.sel.items.clear();
            }
        });
    }
    /// Set one cell (the row is padded with empty cells if needed; out-of-range rows are ignored).
    /// Note: this shadows the grid-placement `Widget::set_cell`, reachable as `(*table).set_cell(..)`.
    pub fn set_cell(&self, row: usize, col: usize, text: &str) {
        core::data_update(self.id(), core::Data::TableCells, |n| {
            let Some(t) = n.table_mut() else { return };
            let Some(r) = t.rows.get_mut(row) else { return };
            if col >= MAX_COLUMNS {
                return; // absurd column index: would allocate gigabytes
            }
            if r.len() <= col {
                r.resize(col + 1, String::new());
            }
            r[col] = text.to_string();
            t.batch.cells.push((row, col));
        });
    }
    /// The text of one cell (empty when out of range). Works in virtual mode too.
    pub fn cell(&self, row: usize, col: usize) -> String {
        if self.is_virtual() {
            let ok = core::read(self.id(), |n| {
                n.table()
                    .is_some_and(|t| row < t.row_count() && col < t.columns.len())
            })
            .unwrap_or(false);
            return if ok {
                core::virtual_table_cell(self.id(), row, col)
            } else {
                String::new()
            };
        }
        core::read(self.id(), |n| n.table()?.rows.get(row)?.get(col).cloned())
            .flatten()
            .unwrap_or_default()
    }
    /// The cells of a row (empty when out of range). Works in virtual mode too.
    pub fn row(&self, row: usize) -> Vec<String> {
        if self.is_virtual() {
            let ncols = core::read(self.id(), |n| {
                let t = n.table()?;
                (row < t.row_count()).then_some(t.columns.len())
            })
            .flatten()
            .unwrap_or(0);
            return (0..ncols)
                .map(|c| core::virtual_table_cell(self.id(), row, c))
                .collect();
        }
        core::read(self.id(), |n| n.table()?.rows.get(row).cloned())
            .flatten()
            .unwrap_or_default()
    }
    /// Every owned row (empty in virtual mode — use [`Table::row`] or [`Table::cell`] instead).
    pub fn rows(&self) -> Vec<Vec<String>> {
        core::read(self.id(), |n| n.table().map(|t| t.rows.clone()))
            .flatten()
            .unwrap_or_default()
    }
    /// How many rows there are (works in both owned and virtual mode).
    pub fn row_count(&self) -> usize {
        core::read(self.id(), |n| n.table().map_or(0, |t| t.row_count())).unwrap_or(0)
    }
    /// Run `f` and send the table to the backend once at the end (fast bulk updates).
    pub fn batch(&self, f: impl FnOnce(&Table)) {
        core::freeze(self.id(), true);
        let _g = Thaw(self.id());
        f(self)
    }
    /// Select a row (out of range = clear). No callback fires.
    pub fn set_selected(&self, row: Option<usize>) {
        core::data_update(self.id(), core::Data::TableSelected, |n| {
            if let Some(t) = n.table_mut() {
                let len = t.row_count();
                t.sel.set_one(row.filter(|i| *i < len));
            }
        });
    }
    /// The selected row.
    pub fn selected(&self) -> Option<usize> {
        selected(self.id())
    }
    /// The selected row's cells.
    pub fn selected_row(&self) -> Option<Vec<String>> {
        let idx = self.selected()?;
        Some(self.row(idx))
    }
    /// Let the user select several rows (Ctrl/Shift-click, or the platform's way). Default off.
    /// Turning it off keeps only the first selected row. No callback fires.
    pub fn set_multi_select(&self, v: bool) {
        items::set_multi_select(self.id(), v)
    }
    /// Whether several rows can be selected.
    pub fn multi_select(&self) -> bool {
        items::multi_select(self.id())
    }
    /// Every selected row, ascending (at most one unless [`Table::set_multi_select`] is on).
    pub fn selection(&self) -> Vec<usize> {
        items::selection(self.id())
    }
    /// Select exactly these rows; indices past the end are ignored, and without multi-select only
    /// the lowest one is kept. No callback fires.
    pub fn set_selection(&self, rows: &[usize]) {
        items::set_selection(self.id(), rows)
    }
    /// The cells of every selected row, in row order.
    pub fn selected_rows(&self) -> Vec<Vec<String>> {
        self.selection().into_iter().map(|i| self.row(i)).collect()
    }
    /// Run `f` with the whole selection when the user changes it.
    pub fn on_selection(&self, f: impl FnMut(&[usize]) + 'static) {
        items::on_selection(self.id(), f)
    }
    /// Show the sort arrow on `(column, ascending)`. Display only: the app reorders the rows itself.
    pub fn set_sort_indicator(&self, s: Option<(usize, bool)>) {
        core::data_update(self.id(), core::Data::TableSort, |n| {
            if let Some(t) = n.table_mut() {
                t.sort = s.filter(|(c, _)| *c < t.columns.len());
            }
        });
    }
    /// The sort arrow set with [`Table::set_sort_indicator`].
    pub fn sort_indicator(&self) -> Option<(usize, bool)> {
        core::read(self.id(), |n| n.table().and_then(|t| t.sort)).flatten()
    }
    /// Run `f` with the new row when the user changes the selection (`None` when cleared).
    pub fn on_select(&self, f: impl FnMut(Option<usize>) + 'static) {
        on_select(self.id(), f)
    }
    /// Double-click / Enter on a row.
    pub fn on_activate(&self, mut f: impl FnMut(usize) + 'static) {
        on(self.id(), Ev::Activated, move |e| {
            if let Event::Activated(i) = e {
                f(*i)
            }
        })
    }
    /// A column header was clicked (typically: sort the rows and call `set_sort_indicator`).
    pub fn on_column_click(&self, mut f: impl FnMut(usize) + 'static) {
        on(self.id(), Ev::ColumnClicked, move |e| {
            if let Event::ColumnClicked(c) = e {
                f(*c)
            }
        })
    }
}
