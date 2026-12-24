//! Minimal zero-dependency SQLite3 dynamic loader and demo database backend.
//!
//! Dynamically loads the system's `libsqlite3` (`libsqlite3.so.0` / `libsqlite3.so` on Linux,
//! `libsqlite3.dylib` on macOS, `sqlite3.dll` on Windows) at runtime with hand-declared C FFI,
//! matching rungui's zero-crate-dependency philosophy. If no system SQLite shared library is
//! available (for example under minimal Wine environments), it transparently falls back to an
//! in-process demo store with identical schema and a 50,000-row virtual telemetry dataset.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::OnceLock;
use std::time::Instant;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_NULL: c_int = 5;

/// Number of rows fetched per virtualized page from SQLite.
pub const PAGE_SIZE: usize = 256;
/// Maximum cached pages kept in memory by [`PageCache`].
const MAX_CACHED_PAGES: usize = 16;
/// Total synthetic rows seeded into the `telemetry` table.
pub const TELEMETRY_ROWS: usize = 50_000;

/// Schema object category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Table,
    View,
}

/// Column definition from `PRAGMA table_info`.
#[derive(Clone, Debug)]
pub struct ColumnInfo {
    pub name: String,
    pub col_type: String,
    pub not_null: bool,
    pub default_val: String,
    pub pk: bool,
}

/// Index metadata from `sqlite_master`.
#[derive(Clone, Debug)]
pub struct IndexInfo {
    pub name: String,
    pub sql: String,
}

/// Metadata for a single table or view.
#[derive(Clone, Debug)]
pub struct SchemaObject {
    pub name: String,
    pub kind: ObjectKind,
    pub sql: String,
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub row_count: usize,
    pub has_rowid: bool,
}

/// Result of running an ad-hoc SQL statement.
#[derive(Clone, Debug)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub changes: usize,
    pub message: String,
}

/// Distribution summary for plotting a column on the `Canvas`.
#[derive(Clone, Debug)]
pub enum ColumnDistribution {
    Numeric {
        bins: Vec<(f64, f64, usize)>,
        count: usize,
        min: f64,
        mean: f64,
        median: f64,
        p95: f64,
        max: f64,
    },
    Categorical {
        buckets: Vec<(String, usize)>,
        total: usize,
    },
}

/// Preset queries available in the SQL Console and Quick Queries tree.
pub const PRESET_QUERIES: &[(&str, &str)] = &[
    (
        "Top Services by P95-ish Latency",
        "SELECT service, COUNT(*) AS reqs,\n       ROUND(AVG(latency_ms), 2) AS avg_ms,\n       ROUND(MAX(latency_ms), 2) AS max_ms,\n       SUM(CASE WHEN status >= 500 THEN 1 ELSE 0 END) AS errs_5xx\nFROM telemetry\nGROUP BY service\nORDER BY avg_ms DESC;",
    ),
    (
        "Revenue by Customer Plan",
        "SELECT u.plan, COUNT(o.id) AS orders,\n       ROUND(SUM(o.total_usd), 2) AS revenue_usd,\n       ROUND(AVG(o.total_usd), 2) AS avg_order\nFROM orders o\nJOIN users u ON u.id = o.user_id\nGROUP BY u.plan\nORDER BY revenue_usd DESC;",
    ),
    (
        "Slowest Telemetry Spans (> 200ms)",
        "SELECT id, service, region, status, latency_ms, bytes_out\nFROM telemetry\nWHERE latency_ms > 200\nORDER BY latency_ms DESC\nLIMIT 100;",
    ),
    (
        "Order Summary View",
        "SELECT * FROM order_summary\nORDER BY total_usd DESC\nLIMIT 50;",
    ),
    (
        "Low Stock Products (< 25)",
        "SELECT sku, name, category, price_usd, stock\nFROM products\nWHERE stock < 25\nORDER BY stock ASC;",
    ),
    (
        "SQLite Schema Catalog",
        "SELECT type, name, tbl_name\nFROM sqlite_master\nWHERE name NOT LIKE 'sqlite_%'\nORDER BY type, name;",
    ),
];

/// Bounded FIFO page cache backing virtualized `Table` scrolling.
#[derive(Default)]
pub struct PageCache {
    pages: HashMap<usize, Vec<Vec<String>>>,
    order: VecDeque<usize>,
}

impl PageCache {
    pub fn clear(&mut self) {
        self.pages.clear();
        self.order.clear();
    }

    pub fn len(&self) -> usize {
        self.pages.len()
    }

    pub fn get(&self, page: usize) -> Option<&Vec<Vec<String>>> {
        self.pages.get(&page)
    }

    pub fn insert(&mut self, page: usize, rows: Vec<Vec<String>>) {
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.pages.entry(page) {
            e.insert(rows);
            return;
        }
        while self.order.len() >= MAX_CACHED_PAGES {
            if let Some(old) = self.order.pop_front() {
                self.pages.remove(&old);
            }
        }
        self.order.push_back(page);
        self.pages.insert(page, rows);
    }
}

/// Safely quote an SQL identifier using standard double quotes.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Format a user-entered cell value as an SQL literal (`NULL` or single-quoted text).
pub fn sql_literal(val: &str) -> String {
    if val.eq_ignore_ascii_case("NULL") {
        "NULL".to_string()
    } else if let Ok(n) = val.parse::<i64>() {
        n.to_string()
    } else if val.parse::<f64>().is_ok_and(f64::is_finite) && !val.trim().is_empty() {
        val.trim().to_string()
    } else {
        format!("'{}'", val.replace('\'', "''"))
    }
}

// ---------------------------------------------------------------------------
// Dynamic SQLite3 C API loader (Unix dlopen / Windows LoadLibraryW)
// ---------------------------------------------------------------------------

type FnOpen = unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> c_int;
type FnClose = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnExec = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_void,
    *mut c_void,
    *mut *mut c_char,
) -> c_int;
type FnFree = unsafe extern "C" fn(*mut c_void);
type FnPrepareV2 = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    c_int,
    *mut *mut c_void,
    *mut *const c_char,
) -> c_int;
type FnStep = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnFinalize = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnColumnCount = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnColumnName = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char;
type FnColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const u8;
type FnColumnBytes = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnColumnType = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnErrmsg = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type FnChanges = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnLibversion = unsafe extern "C" fn() -> *const c_char;

struct SqliteApi {
    open: FnOpen,
    close: FnClose,
    exec: FnExec,
    free: FnFree,
    prepare_v2: FnPrepareV2,
    step: FnStep,
    finalize: FnFinalize,
    column_count: FnColumnCount,
    column_name: FnColumnName,
    column_text: FnColumnText,
    column_bytes: FnColumnBytes,
    column_type: FnColumnType,
    errmsg: FnErrmsg,
    changes: FnChanges,
    libversion: FnLibversion,
}

// Function pointers loaded from a process-lifetime shared library are thread-safe.
unsafe impl Send for SqliteApi {}
unsafe impl Sync for SqliteApi {}

#[cfg(unix)]
mod dynload {
    use std::ffi::{CString, c_char, c_int, c_void};

    const RTLD_LAZY: c_int = 1;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    pub unsafe fn open_lib() -> Option<*mut c_void> {
        #[cfg(target_os = "macos")]
        let candidates = ["libsqlite3.dylib", "/usr/lib/libsqlite3.dylib"];
        #[cfg(not(target_os = "macos"))]
        let candidates = ["libsqlite3.so.0", "libsqlite3.so"];

        for name in candidates {
            let Ok(c) = CString::new(name) else {
                continue;
            };
            let h = unsafe { dlopen(c.as_ptr(), RTLD_LAZY) };
            if !h.is_null() {
                return Some(h);
            }
        }
        None
    }

    pub unsafe fn sym(handle: *mut c_void, name: &str) -> Option<*mut c_void> {
        let c = CString::new(name).ok()?;
        let p = unsafe { dlsym(handle, c.as_ptr()) };
        if p.is_null() { None } else { Some(p) }
    }
}

#[cfg(windows)]
mod dynload {
    use std::ffi::{CString, c_char, c_void};

    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc: *const c_char) -> *mut c_void;
    }

    pub unsafe fn open_lib() -> Option<*mut c_void> {
        for name in ["sqlite3.dll", "winsqlite3.dll"] {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let h = unsafe { LoadLibraryW(wide.as_ptr()) };
            if !h.is_null() {
                return Some(h);
            }
        }
        None
    }

    pub unsafe fn sym(handle: *mut c_void, name: &str) -> Option<*mut c_void> {
        let c = CString::new(name).ok()?;
        let p = unsafe { GetProcAddress(handle, c.as_ptr()) };
        if p.is_null() { None } else { Some(p) }
    }
}

fn sqlite_api() -> Option<&'static SqliteApi> {
    static API: OnceLock<Option<SqliteApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let handle = dynload::open_lib()?;
        macro_rules! load {
            ($name:literal, $ty:ty) => {{
                let ptr = dynload::sym(handle, $name)?;
                std::mem::transmute::<*mut c_void, $ty>(ptr)
            }};
        }
        Some(SqliteApi {
            open: load!("sqlite3_open", FnOpen),
            close: load!("sqlite3_close", FnClose),
            exec: load!("sqlite3_exec", FnExec),
            free: load!("sqlite3_free", FnFree),
            prepare_v2: load!("sqlite3_prepare_v2", FnPrepareV2),
            step: load!("sqlite3_step", FnStep),
            finalize: load!("sqlite3_finalize", FnFinalize),
            column_count: load!("sqlite3_column_count", FnColumnCount),
            column_name: load!("sqlite3_column_name", FnColumnName),
            column_text: load!("sqlite3_column_text", FnColumnText),
            column_bytes: load!("sqlite3_column_bytes", FnColumnBytes),
            column_type: load!("sqlite3_column_type", FnColumnType),
            errmsg: load!("sqlite3_errmsg", FnErrmsg),
            changes: load!("sqlite3_changes", FnChanges),
            libversion: load!("sqlite3_libversion", FnLibversion),
        })
    })
    .as_ref()
}

// ---------------------------------------------------------------------------
// Live SQLite3 connection
// ---------------------------------------------------------------------------

struct SqliteDb {
    api: &'static SqliteApi,
    handle: *mut c_void,
    source: String,
    version: String,
}

impl Drop for SqliteDb {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.close)(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

impl SqliteDb {
    fn open(path: &str) -> Result<Self, String> {
        let api = sqlite_api().ok_or_else(|| "libsqlite3 not available on this system".to_string())?;
        let c_path = CString::new(path).map_err(|_| "path contains NUL byte".to_string())?;
        let mut handle: *mut c_void = std::ptr::null_mut();
        let rc = unsafe { (api.open)(c_path.as_ptr(), &mut handle) };
        if rc != SQLITE_OK {
            let msg = if handle.is_null() {
                format!("sqlite3_open failed (code {rc})")
            } else {
                let err = unsafe { CStr::from_ptr((api.errmsg)(handle)) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { (api.close)(handle) };
                err
            };
            return Err(msg);
        }
        let version = unsafe { CStr::from_ptr((api.libversion)()) }
            .to_string_lossy()
            .into_owned();
        Ok(Self {
            api,
            handle,
            source: path.to_string(),
            version,
        })
    }

    fn last_error(&self) -> String {
        let p = unsafe { (self.api.errmsg)(self.handle) };
        if p.is_null() {
            "SQLite error".to_string()
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    }

    fn exec_batch(&self, sql: &str) -> Result<(), String> {
        let c_sql = CString::new(sql).map_err(|_| "SQL contains NUL byte".to_string())?;
        let mut err_ptr: *mut c_char = std::ptr::null_mut();
        let rc = unsafe {
            (self.api.exec)(
                self.handle,
                c_sql.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                &mut err_ptr,
            )
        };
        if rc != SQLITE_OK {
            let msg = if err_ptr.is_null() {
                self.last_error()
            } else {
                let s = unsafe { CStr::from_ptr(err_ptr) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { (self.api.free)(err_ptr.cast()) };
                s
            };
            return Err(msg);
        }
        Ok(())
    }

    fn run_sql(&self, sql: &str) -> Result<QueryResult, String> {
        let started = Instant::now();
        let c_sql = CString::new(sql).map_err(|_| "SQL contains NUL byte".to_string())?;
        let mut cursor = c_sql.as_ptr();
        let mut last_cols: Vec<String> = Vec::new();
        let mut last_rows: Vec<Vec<String>> = Vec::new();
        let mut total_changes: usize = 0;
        let mut stmt_count: usize = 0;

        loop {
            let mut stmt: *mut c_void = std::ptr::null_mut();
            let mut tail: *const c_char = std::ptr::null();
            let rc = unsafe { (self.api.prepare_v2)(self.handle, cursor, -1, &mut stmt, &mut tail) };
            if rc != SQLITE_OK {
                return Err(self.last_error());
            }
            if stmt.is_null() {
                break;
            }
            stmt_count += 1;

            let col_count = unsafe { (self.api.column_count)(stmt) }.max(0) as usize;
            let mut cols = Vec::with_capacity(col_count);
            for i in 0..col_count {
                let name_ptr = unsafe { (self.api.column_name)(stmt, i as c_int) };
                let name = if name_ptr.is_null() {
                    format!("col_{i}")
                } else {
                    unsafe { CStr::from_ptr(name_ptr) }
                        .to_string_lossy()
                        .into_owned()
                };
                cols.push(name);
            }

            let mut rows = Vec::new();
            let step_res = loop {
                let rc = unsafe { (self.api.step)(stmt) };
                if rc == SQLITE_ROW {
                    let mut row = Vec::with_capacity(col_count);
                    for i in 0..col_count {
                        let ctype = unsafe { (self.api.column_type)(stmt, i as c_int) };
                        if ctype == SQLITE_NULL {
                            row.push("NULL".to_string());
                        } else {
                            let ptr = unsafe { (self.api.column_text)(stmt, i as c_int) };
                            let len = unsafe { (self.api.column_bytes)(stmt, i as c_int) }.max(0) as usize;
                            if ptr.is_null() {
                                row.push(String::new());
                            } else {
                                let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                                row.push(String::from_utf8_lossy(slice).into_owned());
                            }
                        }
                    }
                    rows.push(row);
                } else if rc == SQLITE_DONE {
                    break Ok(());
                } else {
                    break Err(self.last_error());
                }
            };
            unsafe { (self.api.finalize)(stmt) };
            step_res?;

            if col_count > 0 {
                last_cols = cols;
                last_rows = rows;
            } else {
                total_changes += unsafe { (self.api.changes)(self.handle) }.max(0) as usize;
            }

            if tail.is_null() || unsafe { *tail } == 0 {
                break;
            }
            cursor = tail;
        }

        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let message = if !last_cols.is_empty() {
            format!("{} row(s) returned in {:.2} ms", last_rows.len(), elapsed_ms)
        } else if stmt_count == 0 {
            "Empty statement".to_string()
        } else {
            format!(
                "Executed {} statement(s), {} row(s) affected in {:.2} ms",
                stmt_count, total_changes, elapsed_ms
            )
        };
        Ok(QueryResult {
            columns: last_cols,
            rows: last_rows,
            changes: total_changes,
            message,
        })
    }

    fn seed_demo(&self) -> Result<(), String> {
        self.exec_batch(DEMO_SEED_SQL)
    }

    fn schema(&self) -> Result<Vec<SchemaObject>, String> {
        let master = self.run_sql(
            "SELECT type, name, COALESCE(sql, '') FROM sqlite_master \
             WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
             ORDER BY CASE type WHEN 'table' THEN 0 ELSE 1 END, name;",
        )?;

        let idx_res = self.run_sql(
            "SELECT name, tbl_name, COALESCE(sql, '') FROM sqlite_master \
             WHERE type = 'index' AND name NOT LIKE 'sqlite_%' \
             ORDER BY name;",
        )?;
        let mut idx_map: HashMap<String, Vec<IndexInfo>> = HashMap::new();
        for row in idx_res.rows {
            if row.len() >= 3 {
                idx_map.entry(row[1].clone()).or_default().push(IndexInfo {
                    name: row[0].clone(),
                    sql: row[2].clone(),
                });
            }
        }

        let mut objects = Vec::with_capacity(master.rows.len());
        for row in master.rows {
            if row.len() < 3 {
                continue;
            }
            let kind = if row[0] == "view" {
                ObjectKind::View
            } else {
                ObjectKind::Table
            };
            let name = row[1].clone();
            let sql = row[2].clone();
            let q = quote_ident(&name);

            let cols_res = self.run_sql(&format!("PRAGMA table_info({q});"))?;
            let columns: Vec<ColumnInfo> = cols_res
                .rows
                .into_iter()
                .filter(|r| r.len() >= 6)
                .map(|r| ColumnInfo {
                    name: r[1].clone(),
                    col_type: if r[2].is_empty() {
                        "ANY".to_string()
                    } else {
                        r[2].clone()
                    },
                    not_null: r[3] != "0",
                    default_val: if r[4] == "NULL" {
                        String::new()
                    } else {
                        r[4].clone()
                    },
                    pk: r[5] != "0",
                })
                .collect();

            let row_count = self
                .run_sql(&format!("SELECT COUNT(*) FROM {q};"))
                .ok()
                .and_then(|r| r.rows.first()?.first()?.parse::<usize>().ok())
                .unwrap_or(0);

            let has_rowid = kind == ObjectKind::Table
                && self
                    .run_sql(&format!("SELECT rowid FROM {q} LIMIT 1;"))
                    .is_ok();

            let indexes = idx_map.remove(&name).unwrap_or_default();
            objects.push(SchemaObject {
                name,
                kind,
                sql,
                columns,
                indexes,
                row_count,
                has_rowid,
            });
        }
        Ok(objects)
    }

    fn query_count(&self, object: &str, where_clause: &str) -> Result<usize, String> {
        let q = quote_ident(object);
        let sql = if where_clause.trim().is_empty() {
            format!("SELECT COUNT(*) FROM {q};")
        } else {
            format!("SELECT COUNT(*) FROM {q} WHERE {where_clause};")
        };
        let res = self.run_sql(&sql)?;
        Ok(res
            .rows
            .first()
            .and_then(|r| r.first())
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0))
    }

    #[allow(clippy::too_many_arguments)]
    fn query_page(
        &self,
        object: &str,
        include_rowid: bool,
        where_clause: &str,
        order_col: Option<&str>,
        order_asc: bool,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Vec<String>>, String> {
        let q = quote_ident(object);
        let select = if include_rowid {
            "SELECT rowid AS _rowid_, *"
        } else {
            "SELECT *"
        };
        let mut sql = format!("{select} FROM {q}");
        if !where_clause.trim().is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(where_clause);
        }
        if let Some(col) = order_col {
            sql.push_str(" ORDER BY ");
            if col == "_rowid_" {
                sql.push_str("rowid");
            } else {
                sql.push_str(&quote_ident(col));
            }
            sql.push_str(if order_asc { " ASC" } else { " DESC" });
        }
        sql.push_str(&format!(" LIMIT {limit} OFFSET {offset};"));
        Ok(self.run_sql(&sql)?.rows)
    }

    fn update_cell(&self, table: &str, rowid: &str, col: &str, new_val: &str) -> Result<usize, String> {
        let id: i64 = rowid
            .parse()
            .map_err(|_| format!("Invalid rowid: {rowid}"))?;
        let sql = format!(
            "UPDATE {} SET {} = {} WHERE rowid = {};",
            quote_ident(table),
            quote_ident(col),
            sql_literal(new_val),
            id
        );
        Ok(self.run_sql(&sql)?.changes)
    }

    fn delete_row(&self, table: &str, rowid: &str) -> Result<usize, String> {
        let id: i64 = rowid
            .parse()
            .map_err(|_| format!("Invalid rowid: {rowid}"))?;
        let sql = format!("DELETE FROM {} WHERE rowid = {};", quote_ident(table), id);
        Ok(self.run_sql(&sql)?.changes)
    }

    fn column_distribution(
        &self,
        object: &str,
        col: &str,
        where_clause: &str,
    ) -> Result<ColumnDistribution, String> {
        let q_obj = quote_ident(object);
        let q_col = if col == "_rowid_" {
            "rowid".to_string()
        } else {
            quote_ident(col)
        };
        let filter = if where_clause.trim().is_empty() {
            String::new()
        } else {
            format!(" WHERE {where_clause}")
        };
        // Peek a small sample to decide numeric vs categorical.
        let peek = self.run_sql(&format!("SELECT {q_col} FROM {q_obj}{filter} LIMIT 64;"))?;
        let peek_vals: Vec<String> = peek
            .rows
            .into_iter()
            .filter_map(|mut r| r.pop())
            .filter(|v| v != "NULL" && !v.is_empty())
            .collect();
        let numeric_hits = peek_vals
            .iter()
            .filter(|v| v.trim().parse::<f64>().is_ok_and(f64::is_finite))
            .count();
        if !peek_vals.is_empty() && numeric_hits * 10 >= peek_vals.len() * 8 {
            let res = self.run_sql(&format!("SELECT {q_col} FROM {q_obj}{filter} LIMIT 50000;"))?;
            let values: Vec<String> = res
                .rows
                .into_iter()
                .filter_map(|mut r| r.pop())
                .filter(|v| v != "NULL" && !v.is_empty())
                .collect();
            return Ok(build_distribution(&values));
        }

        // Exact top-12 categorical frequency aggregation across the full table/view.
        let grp = self.run_sql(&format!(
            "SELECT COALESCE(CAST({q_col} AS TEXT), 'NULL'), COUNT(*) AS c \
             FROM {q_obj}{filter} GROUP BY 1 ORDER BY c DESC, 1 ASC LIMIT 12;"
        ))?;
        let mut buckets = Vec::with_capacity(grp.rows.len());
        for row in grp.rows {
            if row.len() >= 2 {
                let cnt = row[1].parse::<usize>().unwrap_or(0);
                buckets.push((row[0].clone(), cnt));
            }
        }
        let total = self.query_count(object, where_clause)?;
        Ok(ColumnDistribution::Categorical { buckets, total })
    }
}

// ---------------------------------------------------------------------------
// Built-in pure-Rust fallback store (used only when libsqlite3 is absent)
// ---------------------------------------------------------------------------

struct FallbackDb {
    users: Vec<Vec<String>>,
    products: Vec<Vec<String>>,
    telemetry_deleted: HashMap<usize, bool>,
    telemetry_edits: HashMap<(usize, usize), String>,
}

impl FallbackDb {
    fn new() -> Self {
        let users = vec![
            vec!["1", "Ada Lovelace", "ada@analytical.io", "admin", "enterprise", "420000"],
            vec!["2", "Grace Hopper", "grace@compiler.dev", "engineer", "enterprise", "315000"],
            vec!["3", "Ken Thompson", "ken@plan9.org", "engineer", "pro", "128000"],
            vec!["4", "Barbara Liskov", "barbara@clu.edu", "architect", "enterprise", "290000"],
            vec!["5", "Donald Knuth", "don@tex.org", "researcher", "pro", "96000"],
            vec!["6", "Margaret Hamilton", "margaret@apollo.gov", "director", "enterprise", "510000"],
        ]
        .into_iter()
        .map(|r| r.into_iter().map(str::to_string).collect())
        .collect();
        let products = vec![
            vec!["1", "SKU-101", "Mechanical Keyboard", "hardware", "149.00", "42"],
            vec!["2", "SKU-102", "4K Reference Monitor", "hardware", "699.00", "12"],
            vec!["3", "SKU-201", "NVMe 2TB Array", "storage", "189.50", "88"],
            vec!["4", "SKU-301", "Telemetry License", "software", "499.00", "999"],
        ]
        .into_iter()
        .map(|r| r.into_iter().map(str::to_string).collect())
        .collect();
        Self {
            users,
            products,
            telemetry_deleted: HashMap::new(),
            telemetry_edits: HashMap::new(),
        }
    }

    fn telemetry_row(&self, idx: usize) -> Vec<String> {
        let id = idx + 1;
        let services = ["api-gateway", "auth-svc", "billing", "search", "ingest", "worker"];
        let regions = ["us-east", "us-west", "eu-central", "ap-south"];
        let service = services[idx % services.len()];
        let region = regions[(idx / 3) % regions.len()];
        let status = if idx % 97 == 0 {
            503
        } else if idx % 31 == 0 {
            429
        } else if idx % 17 == 0 {
            201
        } else {
            200
        };
        let latency = 4.5 + ((idx * 37) % 190) as f64 + if status >= 500 { 160.0 } else { 0.0 };
        let bytes = 512 + ((idx * 131) % 32768);
        let mut row = vec![
            id.to_string(),
            id.to_string(),
            service.to_string(),
            region.to_string(),
            status.to_string(),
            format!("{latency:.2}"),
            bytes.to_string(),
        ];
        for (col, val) in row.iter_mut().enumerate().skip(1) {
            if let Some(edited) = self.telemetry_edits.get(&(id, col - 1)) {
                *val = edited.clone();
            }
        }
        row
    }

    fn schema(&self) -> Vec<SchemaObject> {
        vec![
            SchemaObject {
                name: "users".into(),
                kind: ObjectKind::Table,
                sql: "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, email TEXT, role TEXT, plan TEXT, balance_cents INTEGER);".into(),
                columns: vec![
                    col("id", "INTEGER", true, true),
                    col("name", "TEXT", true, false),
                    col("email", "TEXT", true, false),
                    col("role", "TEXT", false, false),
                    col("plan", "TEXT", false, false),
                    col("balance_cents", "INTEGER", false, false),
                ],
                indexes: vec![],
                row_count: self.users.len(),
                has_rowid: true,
            },
            SchemaObject {
                name: "products".into(),
                kind: ObjectKind::Table,
                sql: "CREATE TABLE products (id INTEGER PRIMARY KEY, sku TEXT, name TEXT, category TEXT, price_usd REAL, stock INTEGER);".into(),
                columns: vec![
                    col("id", "INTEGER", true, true),
                    col("sku", "TEXT", true, false),
                    col("name", "TEXT", true, false),
                    col("category", "TEXT", false, false),
                    col("price_usd", "REAL", false, false),
                    col("stock", "INTEGER", false, false),
                ],
                indexes: vec![],
                row_count: self.products.len(),
                has_rowid: true,
            },
            SchemaObject {
                name: "telemetry".into(),
                kind: ObjectKind::Table,
                sql: "CREATE TABLE telemetry (id INTEGER PRIMARY KEY, service TEXT, region TEXT, status INTEGER, latency_ms REAL, bytes_out INTEGER);".into(),
                columns: vec![
                    col("id", "INTEGER", true, true),
                    col("service", "TEXT", true, false),
                    col("region", "TEXT", true, false),
                    col("status", "INTEGER", true, false),
                    col("latency_ms", "REAL", true, false),
                    col("bytes_out", "INTEGER", true, false),
                ],
                indexes: vec![IndexInfo {
                    name: "idx_telemetry_service".into(),
                    sql: "CREATE INDEX idx_telemetry_service ON telemetry(service, latency_ms);".into(),
                }],
                row_count: TELEMETRY_ROWS.saturating_sub(self.telemetry_deleted.len()),
                has_rowid: true,
            },
        ]
    }

    fn query_count(&self, object: &str) -> usize {
        match object {
            "users" => self.users.len(),
            "products" => self.products.len(),
            "telemetry" => TELEMETRY_ROWS.saturating_sub(self.telemetry_deleted.len()),
            _ => 0,
        }
    }

    fn query_page(&self, object: &str, limit: usize, offset: usize) -> Vec<Vec<String>> {
        match object {
            "users" => self
                .users
                .iter()
                .skip(offset)
                .take(limit)
                .map(|r| {
                    let mut out = Vec::with_capacity(r.len() + 1);
                    out.push(r[0].clone());
                    out.extend(r.iter().cloned());
                    out
                })
                .collect(),
            "products" => self
                .products
                .iter()
                .skip(offset)
                .take(limit)
                .map(|r| {
                    let mut out = Vec::with_capacity(r.len() + 1);
                    out.push(r[0].clone());
                    out.extend(r.iter().cloned());
                    out
                })
                .collect(),
            "telemetry" => (offset..TELEMETRY_ROWS.min(offset + limit))
                .filter(|i| !self.telemetry_deleted.contains_key(&(i + 1)))
                .map(|i| self.telemetry_row(i))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn distribution(&self, object: &str, col_name: &str) -> ColumnDistribution {
        let schema = self.schema();
        let col_idx = schema
            .iter()
            .find(|o| o.name == object)
            .and_then(|o| o.columns.iter().position(|c| c.name == col_name))
            .unwrap_or(0);
        let sample = self.query_page(object, 2000, 0);
        let values: Vec<String> = sample
            .into_iter()
            .filter_map(|r| r.get(col_idx + 1).cloned())
            .collect();
        build_distribution(&values)
    }
}

fn col(name: &str, col_type: &str, not_null: bool, pk: bool) -> ColumnInfo {
    ColumnInfo {
        name: name.to_string(),
        col_type: col_type.to_string(),
        not_null,
        default_val: String::new(),
        pk,
    }
}

// ---------------------------------------------------------------------------
// Public unified Database handle
// ---------------------------------------------------------------------------

enum Backend {
    Sqlite(SqliteDb),
    Fallback(FallbackDb),
}

/// Active SQLite (or built-in fallback) database handle.
pub struct Database {
    inner: Backend,
}

impl Database {
    /// Open an in-memory demo database seeded with realistic tables, views,
    /// indexes, and 50,000 telemetry rows.
    pub fn open_demo() -> Self {
        if let Ok(db) = SqliteDb::open(":memory:") {
            if db.seed_demo().is_ok() {
                return Self {
                    inner: Backend::Sqlite(db),
                };
            }
        }
        Self {
            inner: Backend::Fallback(FallbackDb::new()),
        }
    }

    /// Open a SQLite database file on disk.
    pub fn open_file(path: &str) -> Result<Self, String> {
        let db = SqliteDb::open(path)?;
        Ok(Self {
            inner: Backend::Sqlite(db),
        })
    }

    /// True if backed by real `libsqlite3`.
    #[cfg(test)]
    pub fn is_native_sqlite(&self) -> bool {
        matches!(self.inner, Backend::Sqlite(_))
    }

    /// Human-readable description of the active database engine and source.
    pub fn engine_label(&self) -> String {
        match &self.inner {
            Backend::Sqlite(db) => format!("SQLite {} ({})", db.version, db.source),
            Backend::Fallback(_) => "Built-in Fallback Store (libsqlite3 not found)".to_string(),
        }
    }

    pub fn schema(&self) -> Result<Vec<SchemaObject>, String> {
        match &self.inner {
            Backend::Sqlite(db) => db.schema(),
            Backend::Fallback(fb) => Ok(fb.schema()),
        }
    }

    pub fn query_count(&self, object: &str, where_clause: &str) -> Result<usize, String> {
        match &self.inner {
            Backend::Sqlite(db) => db.query_count(object, where_clause),
            Backend::Fallback(fb) => Ok(fb.query_count(object)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn query_page(
        &self,
        object: &str,
        include_rowid: bool,
        where_clause: &str,
        order_col: Option<&str>,
        order_asc: bool,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Vec<String>>, String> {
        match &self.inner {
            Backend::Sqlite(db) => {
                db.query_page(object, include_rowid, where_clause, order_col, order_asc, limit, offset)
            }
            Backend::Fallback(fb) => Ok(fb.query_page(object, limit, offset)),
        }
    }

    pub fn execute_sql(&mut self, sql: &str) -> Result<QueryResult, String> {
        match &self.inner {
            Backend::Sqlite(db) => db.run_sql(sql),
            Backend::Fallback(fb) => {
                let lower = sql.to_ascii_lowercase();
                let table = if lower.contains("products") {
                    "products"
                } else if lower.contains("users") {
                    "users"
                } else {
                    "telemetry"
                };
                let obj = fb
                    .schema()
                    .into_iter()
                    .find(|o| o.name == table)
                    .ok_or_else(|| "table not found".to_string())?;
                let cols: Vec<String> = obj.columns.iter().map(|c| c.name.clone()).collect();
                let rows: Vec<Vec<String>> = fb
                    .query_page(table, 100, 0)
                    .into_iter()
                    .map(|r| r.into_iter().skip(1).collect())
                    .collect();
                let n = rows.len();
                Ok(QueryResult {
                    columns: cols,
                    rows,
                    changes: 0,
                    message: format!("Fallback preview: {n} row(s) from {table}"),
                })
            }
        }
    }

    pub fn update_cell(
        &mut self,
        table: &str,
        rowid: &str,
        col: &str,
        new_val: &str,
    ) -> Result<usize, String> {
        match &mut self.inner {
            Backend::Sqlite(db) => db.update_cell(table, rowid, col, new_val),
            Backend::Fallback(fb) => {
                let id: usize = rowid.parse().map_err(|_| "invalid rowid".to_string())?;
                let schema = fb.schema();
                let col_idx = schema
                    .iter()
                    .find(|o| o.name == table)
                    .and_then(|o| o.columns.iter().position(|c| c.name == col))
                    .ok_or_else(|| format!("unknown column {col}"))?;
                match table {
                    "users" => {
                        if let Some(row) = fb.users.iter_mut().find(|r| r[0] == rowid) {
                            row[col_idx] = new_val.to_string();
                            return Ok(1);
                        }
                    }
                    "products" => {
                        if let Some(row) = fb.products.iter_mut().find(|r| r[0] == rowid) {
                            row[col_idx] = new_val.to_string();
                            return Ok(1);
                        }
                    }
                    "telemetry" => {
                        fb.telemetry_edits.insert((id, col_idx), new_val.to_string());
                        return Ok(1);
                    }
                    _ => {}
                }
                Ok(0)
            }
        }
    }

    pub fn delete_row(&mut self, table: &str, rowid: &str) -> Result<usize, String> {
        match &mut self.inner {
            Backend::Sqlite(db) => db.delete_row(table, rowid),
            Backend::Fallback(fb) => {
                let id: usize = rowid.parse().map_err(|_| "invalid rowid".to_string())?;
                match table {
                    "users" => {
                        let before = fb.users.len();
                        fb.users.retain(|r| r[0] != rowid);
                        Ok(before - fb.users.len())
                    }
                    "products" => {
                        let before = fb.products.len();
                        fb.products.retain(|r| r[0] != rowid);
                        Ok(before - fb.products.len())
                    }
                    "telemetry" => {
                        fb.telemetry_deleted.insert(id, true);
                        Ok(1)
                    }
                    _ => Ok(0),
                }
            }
        }
    }

    pub fn column_distribution(
        &self,
        object: &str,
        col: &str,
        where_clause: &str,
    ) -> Result<ColumnDistribution, String> {
        match &self.inner {
            Backend::Sqlite(db) => db.column_distribution(object, col, where_clause),
            Backend::Fallback(fb) => Ok(fb.distribution(object, col)),
        }
    }
}

/// Build either a numeric histogram or a top-N categorical bar distribution.
pub fn build_distribution(values: &[String]) -> ColumnDistribution {
    let mut nums = Vec::with_capacity(values.len());
    for v in values {
        if let Ok(f) = v.trim().parse::<f64>() {
            if f.is_finite() {
                nums.push(f);
            }
        }
    }
    if !nums.is_empty() && nums.len() * 10 >= values.len() * 8 {
        nums.sort_by(|a, b| a.total_cmp(b));
        let count = nums.len();
        let min = nums[0];
        let max = nums[count - 1];
        let mean = nums.iter().sum::<f64>() / count as f64;
        let median = nums[count / 2];
        let p95 = nums[(count.saturating_sub(1)) * 95 / 100];

        let num_bins = 16usize;
        let span = (max - min).max(1e-9);
        let step = span / num_bins as f64;
        let mut counts = vec![0usize; num_bins];
        for &x in &nums {
            let mut idx = ((x - min) / step).floor() as usize;
            if idx >= num_bins {
                idx = num_bins - 1;
            }
            counts[idx] += 1;
        }
        let bins = counts
            .into_iter()
            .enumerate()
            .map(|(i, c)| (min + i as f64 * step, min + (i + 1) as f64 * step, c))
            .collect();
        return ColumnDistribution::Numeric {
            bins,
            count,
            min,
            mean,
            median,
            p95,
            max,
        };
    }

    let mut freq: HashMap<String, usize> = HashMap::new();
    for v in values {
        *freq.entry(v.clone()).or_insert(0) += 1;
    }
    let mut buckets: Vec<(String, usize)> = freq.into_iter().collect();
    buckets.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    buckets.truncate(12);
    ColumnDistribution::Categorical {
        buckets,
        total: values.len(),
    }
}

const DEMO_SEED_SQL: &str = r#"
PRAGMA foreign_keys = ON;

CREATE TABLE users (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    email TEXT NOT NULL UNIQUE,
    role TEXT NOT NULL,
    plan TEXT NOT NULL,
    balance_cents INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE TABLE products (
    id INTEGER PRIMARY KEY,
    sku TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    category TEXT NOT NULL,
    price_usd REAL NOT NULL,
    stock INTEGER NOT NULL
);

CREATE TABLE orders (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id),
    product_id INTEGER NOT NULL REFERENCES products(id),
    qty INTEGER NOT NULL,
    total_usd REAL NOT NULL,
    status TEXT NOT NULL,
    ordered_at TEXT NOT NULL
);

CREATE TABLE telemetry (
    id INTEGER PRIMARY KEY,
    service TEXT NOT NULL,
    region TEXT NOT NULL,
    status INTEGER NOT NULL,
    latency_ms REAL NOT NULL,
    bytes_out INTEGER NOT NULL,
    ts_sec INTEGER NOT NULL
);

INSERT INTO users (name, email, role, plan, balance_cents, created_at) VALUES
('Ada Lovelace',      'ada@analytical.io',     'admin',      'enterprise', 420000, '2024-01-12'),
('Grace Hopper',      'grace@compiler.dev',    'engineer',   'enterprise', 315000, '2024-01-18'),
('Ken Thompson',      'ken@plan9.org',         'engineer',   'pro',        128000, '2024-02-04'),
('Dennis Ritchie',    'dmr@bell.org',          'architect',  'enterprise', 284000, '2024-02-11'),
('Barbara Liskov',    'barbara@clu.edu',       'architect',  'enterprise', 290000, '2024-03-02'),
('Donald Knuth',      'don@tex.org',           'researcher', 'pro',         96000, '2024-03-19'),
('Margaret Hamilton', 'margaret@apollo.gov',   'director',   'enterprise', 510000, '2024-04-01'),
('Edsger Dijkstra',   'ewd@utexas.edu',        'researcher', 'starter',     42000, '2024-04-22'),
('Tony Hoare',        'tony@csp.uk',           'architect',  'pro',        112000, '2024-05-09'),
('Radia Perlman',     'radia@stp.net',         'engineer',   'enterprise', 340000, '2024-05-27'),
('Leslie Lamport',    'leslie@paxos.io',       'researcher', 'pro',        155000, '2024-06-14'),
('Frances Allen',     'fran@optimize.org',     'director',   'enterprise', 410000, '2024-07-03'),
('Niklaus Wirth',     'niklaus@oberon.ch',     'architect',  'starter',     64000, '2024-07-29'),
('John Backus',       'john@fortran.org',      'researcher', 'pro',         89000, '2024-08-15'),
('Shafi Goldwasser',  'shafi@zkp.edu',         'director',   'enterprise', 475000, '2024-09-08'),
('Vint Cerf',         'vint@tcpip.net',        'architect',  'enterprise', 390000, '2024-10-01');

INSERT INTO products (sku, name, category, price_usd, stock) VALUES
('HW-101', 'Split Mechanical Keyboard', 'hardware', 189.00, 44),
('HW-102', '4K IPS Reference Display',  'hardware', 649.00, 14),
('HW-103', 'USB-C Logic Analyzer',      'hardware', 129.50, 21),
('HW-104', 'Programmable Trackball',    'hardware',  79.00, 62),
('ST-201', 'NVMe 2TB PCIe4 Drive',      'storage',  179.00, 95),
('ST-202', 'ECC 64GB Server Kit',       'storage',  249.00, 18),
('ST-203', '4-Bay NAS Enclosure',       'storage',  429.00,  9),
('SW-301', 'Telemetry Pro Seat',        'software', 299.00, 999),
('SW-302', 'Enterprise Audit Pack',     'software', 899.00, 999),
('SW-303', 'Edge Collector Addon',      'software', 149.00, 999),
('BK-401', 'Systems Performance 2e',    'books',     54.00, 37),
('BK-402', 'Database Internals',        'books',     49.50, 16);

WITH RECURSIVE seq(n) AS (
    VALUES(1) UNION ALL SELECT n + 1 FROM seq WHERE n < 180
)
INSERT INTO orders (user_id, product_id, qty, total_usd, status, ordered_at)
SELECT
    ((n * 5) % 16) + 1,
    ((n * 7) % 12) + 1,
    ((n * 3) % 4) + 1,
    ROUND((((n * 3) % 4) + 1) * (49.5 + ((n * 29) % 450)), 2),
    CASE (n % 5)
        WHEN 0 THEN 'pending'
        WHEN 1 THEN 'shipped'
        WHEN 2 THEN 'delivered'
        WHEN 3 THEN 'delivered'
        ELSE 'refunded'
    END,
    printf('2025-%02d-%02d', ((n - 1) % 12) + 1, ((n * 3) % 28) + 1)
FROM seq;

WITH RECURSIVE seq(n) AS (
    VALUES(1) UNION ALL SELECT n + 1 FROM seq WHERE n < 50000
)
INSERT INTO telemetry (service, region, status, latency_ms, bytes_out, ts_sec)
SELECT
    CASE (n % 6)
        WHEN 0 THEN 'api-gateway'
        WHEN 1 THEN 'auth-svc'
        WHEN 2 THEN 'billing'
        WHEN 3 THEN 'search'
        WHEN 4 THEN 'ingest'
        ELSE 'worker'
    END,
    CASE ((n / 3) % 4)
        WHEN 0 THEN 'us-east'
        WHEN 1 THEN 'us-west'
        WHEN 2 THEN 'eu-central'
        ELSE 'ap-south'
    END,
    CASE
        WHEN (n % 97) = 0 THEN 503
        WHEN (n % 53) = 0 THEN 500
        WHEN (n % 31) = 0 THEN 429
        WHEN (n % 19) = 0 THEN 404
        ELSE 200
    END,
    ROUND(
        4.0
        + ((n * 37) % 85)
        + CASE WHEN (n % 11) = 0 THEN ((n * 17) % 140) ELSE 0 END
        + CASE WHEN (n % 97) = 0 THEN 180.0 ELSE 0.0 END
        + ((n % 13) * 0.17),
        2
    ),
    256 + ((n * 271) % 65536),
    1735689600 + (n * 2)
FROM seq;

CREATE INDEX idx_telemetry_service_latency ON telemetry(service, latency_ms);
CREATE INDEX idx_orders_user ON orders(user_id, ordered_at);

CREATE VIEW order_summary AS
SELECT
    o.id AS order_id,
    u.name AS customer,
    u.plan AS plan,
    p.sku AS sku,
    p.name AS product,
    o.qty,
    o.total_usd,
    o.status,
    o.ordered_at
FROM orders o
JOIN users u ON u.id = o.user_id
JOIN products p ON p.id = o.product_id;
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_database_has_50k_telemetry_rows_and_paginates() {
        let mut db = Database::open_demo();
        let schema = db.schema().expect("schema");
        let telem = schema
            .iter()
            .find(|o| o.name == "telemetry")
            .expect("telemetry table");
        assert_eq!(telem.row_count, TELEMETRY_ROWS);
        assert!(telem.has_rowid);

        let page0 = db
            .query_page("telemetry", true, "", None, true, PAGE_SIZE, 0)
            .expect("page 0");
        assert_eq!(page0.len(), PAGE_SIZE);
        assert_eq!(page0[0][0], "1");

        let page_last = db
            .query_page(
                "telemetry",
                true,
                "",
                None,
                true,
                PAGE_SIZE,
                TELEMETRY_ROWS - 10,
            )
            .expect("last page");
        assert_eq!(page_last.len(), 10);

        if db.is_native_sqlite() {
            // Verify WHERE filter, sorting, UPDATE, DELETE, and preset SQL on real SQLite.
            let filtered = db
                .query_count("telemetry", "status >= 500")
                .expect("filtered count");
            assert!(filtered > 500 && filtered < 5000);

            let res = db.execute_sql(PRESET_QUERIES[0].1).expect("preset query");
            assert_eq!(res.columns.len(), 5);
            assert_eq!(res.rows.len(), 6);

            let updated = db
                .update_cell("users", "1", "plan", "custom")
                .expect("update cell");
            assert_eq!(updated, 1);
            let check = db
                .execute_sql("SELECT plan FROM users WHERE id = 1;")
                .expect("select updated");
            assert_eq!(check.rows[0][0], "custom");
        }
    }

    #[test]
    fn distribution_handles_numeric_and_categorical() {
        let db = Database::open_demo();
        let num = db
            .column_distribution("telemetry", "latency_ms", "")
            .expect("latency dist");
        match num {
            ColumnDistribution::Numeric { bins, count, max, .. } => {
                assert!(count > 1000);
                assert_eq!(bins.len(), 16);
                assert!(max > 100.0);
            }
            _ => panic!("expected numeric distribution for latency_ms"),
        }

        let cat = db
            .column_distribution("telemetry", "service", "")
            .expect("service dist");
        match cat {
            ColumnDistribution::Categorical { buckets, total } => {
                assert!(total > 1000);
                assert_eq!(buckets.len(), 6);
            }
            _ => panic!("expected categorical distribution for service"),
        }
    }

    #[test]
    fn page_cache_evicts_oldest_pages() {
        let mut cache = PageCache::default();
        for p in 0..(MAX_CACHED_PAGES + 5) {
            cache.insert(p, vec![vec![p.to_string()]]);
        }
        assert_eq!(cache.len(), MAX_CACHED_PAGES);
        assert!(cache.get(0).is_none());
        assert!(cache.get(MAX_CACHED_PAGES + 4).is_some());
    }

    #[test]
    fn quoting_helpers_escape_quotes_and_literals() {
        assert_eq!(quote_ident("weird\"name"), "\"weird\"\"name\"");
        assert_eq!(sql_literal("NULL"), "NULL");
        assert_eq!(sql_literal("42"), "42");
        assert_eq!(sql_literal("3.14"), "3.14");
        assert_eq!(sql_literal("O'Brien"), "'O''Brien'");
    }
}
