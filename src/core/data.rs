//! Table/tree model pushes to the backend (with batching via `freeze`).

use super::model::{Batch, Data, Node};
use super::props::modify;
use super::{wake, with};
use crate::backend::{Backend, Native as B, Prop};
use crate::types::*;

// ---------------------------------------------------------------- table/tree model pushes

/// Mutate a table/tree model, then re-send `what` to the backend (deferred while frozen).
pub fn data_update(id: WidgetId, what: Data, f: impl FnOnce(&mut Node)) {
    if modify(id, f).is_some() {
        push(id, what);
    }
}

/// More changed cells than this are sent as the whole table instead.
const MAX_PENDING_CELLS: usize = 256;

/// Note that part of the model of table/tree `id` changed. The backend is updated at the next
/// loop turn (see [`flush_models`]), so any number of mutations costs one transfer of the model.
pub fn push(id: WidgetId, what: Data) {
    let need_wake = with(|r| {
        let b = r.nodes.get_mut(&id)?.batch_mut()?;
        match what {
            Data::TableAll => {
                b.cols = true;
                b.rows = true;
                b.sel = true;
                b.sort = true;
                b.cells.clear();
            }
            Data::TableRows => {
                b.rows = true;
                b.sel = true;
                b.cells.clear();
            }
            Data::TableCells => {
                if !b.cols && !b.rows && b.cells.len() > MAX_PENDING_CELLS {
                    b.rows = true;
                    b.sel = true;
                    b.cells.clear();
                } else if b.cols || b.rows {
                    b.cells.clear();
                }
            }
            Data::TableSelected => b.sel = true,
            Data::TableSort => b.sort = true,
            Data::TreeRows => b.tree_rows = true,
        }
        r.dirty_models.insert(id);
        Some(r.schedule())
    })
    .flatten();
    if need_wake == Some(true) {
        wake();
    }
}

/// Send every changed table/tree model to the backend, except those inside a `batch` (they are
/// sent when the batch ends).
pub fn flush_models() {
    let ready: Vec<(WidgetId, Batch)> = with(|r| {
        let dirty = std::mem::take(&mut r.dirty_models);
        dirty
            .into_iter()
            .filter_map(|id| {
                let b = r.nodes.get_mut(&id)?.batch_mut()?;
                if b.freeze > 0 || !b.is_dirty() {
                    return None;
                }
                Some((id, b.take_dirty()))
            })
            .collect()
    })
    .unwrap_or_default();
    for (id, dirty) in ready {
        send(id, dirty);
    }
}

/// Start/stop a batch (nested calls count). Stopping the last level sends what was deferred.
pub fn freeze(id: WidgetId, on: bool) {
    let pending = with(|r| {
        let b = r.nodes.get_mut(&id)?.batch_mut()?;
        if on {
            b.freeze = b.freeze.saturating_add(1);
            None
        } else {
            b.freeze = b.freeze.saturating_sub(1);
            (b.freeze == 0 && b.is_dirty()).then(|| b.take_dirty())
        }
    })
    .flatten();
    if let Some(dirty) = pending {
        send(id, dirty);
    }
}

fn send(id: WidgetId, dirty: Batch) {
    enum Snap {
        Table {
            cols: Option<Vec<Column>>,
            rows: Option<Vec<Vec<String>>>,
            cells: Vec<(usize, usize, String)>,
            sel: Option<usize>,
            /// The whole selection when the table is in multi-select mode.
            multi: Option<Vec<usize>>,
            sort: Option<(usize, bool)>,
            send_sel: bool,
            send_sort: bool,
        },
        Tree {
            rows: Option<Vec<TreeRow>>,
            sel: Option<u64>,
        },
    }
    let Some(snap) = with(|r| {
        let n = r.nodes.get_mut(&id)?;
        if let Some(t) = n.table_mut() {
            let send_rows = dirty.cols || dirty.rows;
            let cells = if !send_rows && !dirty.cells.is_empty() {
                // cells that vanished with a later shrinking of the table are skipped
                dirty
                    .cells
                    .into_iter()
                    .filter_map(|(r, c)| Some((r, c, t.rows.get(r)?.get(c)?.clone())))
                    .collect()
            } else {
                vec![]
            };
            return Some(Snap::Table {
                cols: dirty.cols.then(|| t.columns.clone()),
                rows: send_rows.then(|| t.rows.clone()),
                cells,
                sel: t.sel.first(),
                multi: t.sel.multi.then(|| t.sel.items.clone()),
                sort: t.sort,
                send_sel: send_rows || dirty.sel,
                send_sort: dirty.cols || dirty.sort,
            });
        }
        let t = n.tree()?;
        Some(Snap::Tree {
            rows: dirty.tree_rows.then(|| t.flatten()),
            sel: t.selected,
        })
    })
    .flatten() else {
        return;
    };
    match snap {
        Snap::Table {
            cols,
            rows,
            cells,
            sel,
            multi,
            sort,
            send_sel,
            send_sort,
        } => {
            if let Some(c) = cols {
                B::set(id, &Prop::Columns(&c));
            }
            if let Some(r) = rows {
                B::set(id, &Prop::Rows(&r));
            }
            for (row, col, text) in &cells {
                B::set(
                    id,
                    &Prop::Cell {
                        row: *row,
                        col: *col,
                        text,
                    },
                );
            }
            if send_sel {
                match &multi {
                    Some(m) => B::set(id, &Prop::Selection(m)),
                    None => B::set(id, &Prop::Selected(sel)),
                }
            }
            if send_sort {
                B::set(id, &Prop::SortIndicator(sort));
            }
        }
        Snap::Tree { rows, sel } => {
            if let Some(r) = rows {
                B::set(id, &Prop::TreeRows(&r));
            }
            B::set(id, &Prop::TreeSelected(sel));
        }
    }
}
