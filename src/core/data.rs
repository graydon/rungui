//! Table/tree model pushes to the backend (with batching via `freeze`) and virtual data sources.

use super::model::{Batch, Data, Node};
use super::props::modify;
use super::{guarded, wake, with};
use crate::backend::{Backend, Native as B, Prop};
use crate::types::*;
use std::collections::HashSet;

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

/// Fetch one cell from a virtual [`crate::Table`]'s data source (re-entrancy and panic safe).
/// Called by backends on demand when painting visible rows, and by `Table::cell`/`Table::row`.
pub fn virtual_table_cell(id: WidgetId, row: usize, col: usize) -> String {
    let cb = with(|r| {
        let t = r.nodes.get_mut(&id)?.table_mut()?;
        let count = t.virtual_count?;
        if row >= count {
            return None;
        }
        t.data_source.take()
    })
    .flatten();
    let Some(mut cb) = cb else {
        return String::new();
    };
    let mut out = String::new();
    guarded(|| out = cb(row, col));
    with(|r| {
        if let Some(t) = r.nodes.get_mut(&id).and_then(|n| n.table_mut()) {
            if t.data_source.is_none() && t.virtual_count.is_some() {
                t.data_source = Some(cb);
            }
        }
    });
    out
}

/// Invoke a virtual [`crate::Tree`]'s data source for `parent` without holding the registry borrow.
fn query_tree_source(id: WidgetId, parent: Option<u64>) -> Option<Vec<VirtualTreeItem>> {
    let cb = with(|r| r.nodes.get_mut(&id)?.tree_mut()?.data_source.take()).flatten()?;
    let mut cb = cb;
    let mut items = vec![];
    guarded(|| items = cb(parent.map(TreeNodeId)));
    with(|r| {
        if let Some(t) = r.nodes.get_mut(&id).and_then(|n| n.tree_mut()) {
            if t.data_source.is_none() {
                t.data_source = Some(cb);
            }
        }
    });
    Some(items)
}

/// Lazily load the direct children of `parent` (`None` = roots) from a virtual tree's data source.
pub fn tree_load_virtual(id: WidgetId, parent: Option<u64>) {
    let Some(items) = query_tree_source(id, parent) else {
        return;
    };
    data_update(id, Data::TreeRows, |n| {
        if let Some(t) = n.tree_mut() {
            t.evict_children(parent);
            t.populate_virtual(parent, items);
        }
    });
}

/// Evict descendants of a collapsed node in a virtual tree so memory stays O(expanded nodes).
pub fn tree_collapse_virtual(id: WidgetId, node: u64) {
    let is_virtual = with(|r| {
        r.nodes
            .get(&id)
            .and_then(|n| n.tree())
            .is_some_and(|t| t.data_source.is_some())
    })
    .unwrap_or(false);
    if !is_virtual {
        return;
    }
    data_update(id, Data::TreeRows, |n| {
        if let Some(t) = n.tree_mut() {
            if let Some(tn) = t.nodes.get_mut(&node) {
                tn.expanded = false;
                if !tn.children.is_empty() {
                    tn.has_children = true;
                }
            }
            t.evict_children(Some(node));
        }
    });
}

/// Refresh `parent` (`None` = entire tree from roots) from the virtual data source, re-expanding
/// any nodes that were expanded before and still exist after the reload.
pub fn tree_refresh_virtual(id: WidgetId, parent: Option<u64>) {
    let prev = with(|r| {
        let t = r.nodes.get(&id)?.tree()?;
        t.data_source.as_ref()?;
        let expanded: HashSet<u64> = t
            .nodes
            .iter()
            .filter(|(_, n)| n.expanded)
            .map(|(k, _)| *k)
            .collect();
        Some((expanded, t.selected))
    })
    .flatten();
    let Some((was_expanded, prev_sel)) = prev else {
        return;
    };
    freeze(id, true);
    let mut queue = vec![parent];
    while let Some(cur) = queue.pop() {
        let Some(items) = query_tree_source(id, cur) else {
            break;
        };
        let next_expanded: Vec<u64> = items
            .iter()
            .filter(|it| it.key != 0 && it.has_children && was_expanded.contains(&it.key))
            .map(|it| it.key)
            .collect();
        data_update(id, Data::TreeRows, |n| {
            if let Some(t) = n.tree_mut() {
                t.evict_children(cur);
                t.populate_virtual(cur, items);
                for k in &next_expanded {
                    if let Some(tn) = t.nodes.get_mut(k) {
                        tn.expanded = true;
                    }
                }
            }
        });
        for k in next_expanded.into_iter().rev() {
            queue.push(Some(k));
        }
    }
    if let Some(sel) = prev_sel {
        data_update(id, Data::TreeRows, |n| {
            if let Some(t) = n.tree_mut() {
                if t.nodes.contains_key(&sel) {
                    t.selected = Some(sel);
                }
            }
        });
    }
    freeze(id, false);
}

fn send(id: WidgetId, dirty: Batch) {
    enum Snap {
        Table {
            cols: Option<Vec<Column>>,
            rows: Option<Vec<Vec<String>>>,
            virtual_rows: Option<usize>,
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
            let is_virtual = t.virtual_count.is_some();
            let cells = if !send_rows && !is_virtual && !dirty.cells.is_empty() {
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
                rows: (send_rows && !is_virtual).then(|| t.rows.clone()),
                virtual_rows: send_rows.then_some(t.virtual_count).flatten(),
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
            virtual_rows,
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
            if let Some(n) = virtual_rows {
                B::set(id, &Prop::VirtualRows(n));
            } else if let Some(r) = rows {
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
