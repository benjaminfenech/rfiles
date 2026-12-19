//! Details: folders opened in place under their own row, with an arrow before the name
//! (Dolphin's "expandable folders"). The open folders' items go into `entries` after the
//! current folder's own (from `Tree::top` on), each with its folder and depth; the view puts
//! them under their folder's row. Each open folder is listed and watched on its own.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc;
use gpui_kit::*;
use rf_core::{Entry, Location};

use super::{FolderView, Row, ViewMode};

#[derive(Default)]
pub(super) struct Tree {
    /// The current folder these belong to (a new folder starts with everything closed).
    root: Option<PathBuf>,
    /// Folders shown open, at any depth.
    pub(super) open: HashSet<PathBuf>,
    /// Their listings, everything in them (the filter is applied where they're shown).
    lists: HashMap<PathBuf, Arc<Vec<Entry>>>,
    /// Being listed, and those that changed again meanwhile.
    pending: HashSet<PathBuf>,
    dirty: HashSet<PathBuf>,
    /// How many of `entries` are the current folder's own; the open folders' items follow.
    pub(super) top: usize,
    /// Per item from `top` on: its folder and how deep it is (1: in a folder of this one).
    pub(super) parent: Vec<Arc<Path>>,
    pub(super) depth: Vec<u16>,
    /// Open folder → where its items are in `entries`.
    range: HashMap<PathBuf, std::ops::Range<u32>>,
    watches: HashMap<PathBuf, (rf_linux::watch::DirWatch, Task<()>)>,
}

/// Where the selection, the cursor and a rename are, as paths: indices of the open folders'
/// items change whenever one of them is listed again.
pub(super) struct Place {
    selected: Vec<PathBuf>,
    cursor: Option<(PathBuf, usize)>,
    anchor: Option<PathBuf>,
    renaming: Option<PathBuf>,
}

/// `visible` (and `rows`, when grouping) of the current folder's own items, with every open
/// folder's items after its row, theirs after theirs: the new visible order, rows and each
/// visible item's row. `kids_of`: an open folder's items in the order to show them.
fn splice(visible: &[u32], rows: &[Row], kids_of: &mut dyn FnMut(u32) -> Option<Vec<u32>>) -> (Vec<u32>, Vec<Row>, Vec<usize>) {
    fn walk(ei: u32, out: &mut Vec<u32>, kids_of: &mut dyn FnMut(u32) -> Option<Vec<u32>>) {
        out.push(ei);
        for k in kids_of(ei).unwrap_or_default() {
            walk(k, out, kids_of);
        }
    }
    let mut vis = Vec::with_capacity(visible.len());
    if rows.is_empty() {
        for &ei in visible {
            walk(ei, &mut vis, kids_of);
        }
        return (vis, Vec::new(), Vec::new());
    }
    let (mut out, mut row_of) = (Vec::with_capacity(rows.len()), Vec::with_capacity(visible.len()));
    for r in rows {
        match r {
            Row::Header(..) => out.push(r.clone()),
            Row::Item(vi) => {
                let from = vis.len();
                walk(visible[*vi], &mut vis, kids_of);
                for nvi in from..vis.len() {
                    row_of.push(out.len());
                    out.push(Row::Item(nvi));
                }
            }
        }
    }
    (vis, out, row_of)
}

impl FolderView {
    /// Whether folders open in place here: Details of a real folder, the setting on.
    pub(super) fn tree_on(&self, cx: &App) -> bool {
        self.view_mode == ViewMode::Details
            && cx.global::<crate::settings::Settings>().expand_folders
            && matches!(self.location(), Location::Path(p) if Self::tree_can_list(p))
    }

    fn tree_can_list(p: &Path) -> bool {
        !crate::archive_view::is_browsable_path(p) && rf_linux::network::server_root(p).is_none()
    }

    /// How deep entry `ei` is (0: the current folder's own).
    pub(super) fn depth_of(&self, ei: u32) -> u16 {
        (ei as usize).checked_sub(self.tree.top).and_then(|k| self.tree.depth.get(k)).copied().unwrap_or(0)
    }

    pub(super) fn is_open(&self, ei: u32) -> bool {
        !self.tree.open.is_empty() && self.entries.get(ei as usize).is_some_and(|e| e.is_dir()) && self.path_of(ei).is_some_and(|p| self.tree.open.contains(&p))
    }

    /// A full load: a new folder starts with everything closed; the same one again (F5) keeps
    /// what's open and lists it again.
    pub(super) fn tree_reset(&mut self, cx: &mut Context<Self>) {
        self.tree.top = 0;
        self.tree.parent.clear();
        self.tree.depth.clear();
        self.tree.range.clear();
        let root = self.location().path().map(Path::to_path_buf);
        if root != self.tree.root || matches!(self.location(), Location::Search { .. } | Location::Tag(_)) {
            let t = &mut self.tree;
            t.root = root;
            t.open.clear();
            t.lists.clear();
            t.watches.clear();
            t.dirty.clear();
            return;
        }
        self.tree.lists.clear();
        for d in self.tree.open.clone() {
            self.list_kids(d, cx);
        }
    }

    /// Puts the open folders' listings after the current folder's own items.
    pub(super) fn attach_kids(&mut self) {
        let t = &mut self.tree;
        self.entries.truncate(t.top);
        t.parent.clear();
        t.depth.clear();
        t.range.clear();
        let Some(root) = t.root.clone() else { return };
        for (dir, list) in &t.lists {
            if !t.open.contains(dir) {
                continue;
            }
            let Ok(rel) = dir.strip_prefix(&root) else { continue };
            let depth = rel.components().count() as u16;
            let parent: Arc<Path> = dir.as_path().into();
            let start = self.entries.len() as u32;
            for e in list.iter() {
                self.entries.push(e.clone());
                t.parent.push(parent.clone());
                t.depth.push(depth);
            }
            t.range.insert(dir.clone(), start..self.entries.len() as u32);
        }
    }

    /// The visible order (and rows) with the open folders' items under their rows; called
    /// where the view is installed.
    pub(super) fn splice_kids(&mut self) {
        if self.tree.range.is_empty() || self.view_mode != ViewMode::Details {
            return;
        }
        let (visible, rows) = (std::mem::take(&mut self.visible), std::mem::take(&mut self.rows));
        let mut kids_of = |ei: u32| -> Option<Vec<u32>> {
            if !self.entries.get(ei as usize)?.is_dir() {
                return None;
            }
            let path = self.path_of(ei)?;
            if !self.tree.open.contains(&path) {
                return None;
            }
            let mut v: Vec<u32> = self.tree.range.get(&path)?.clone().filter(|&i| self.filter.accepts(&self.entries[i as usize])).collect();
            self.sort.sort_indices_then(&self.sort_then, &self.entries, &mut v);
            Some(v)
        };
        let (v, r, row_of) = splice(&visible, &rows, &mut kids_of);
        (self.visible, self.rows, self.row_of_vi) = (v, r, row_of);
    }

    pub(super) fn place(&self) -> Place {
        let ix = |vi: usize| self.visible.get(vi).and_then(|&ei| self.path_of(ei));
        Place {
            selected: self.selected.iter().filter_map(|&i| self.path_of(i)).collect(),
            cursor: self.cursor.and_then(|c| Some((ix(c)?, c))),
            anchor: self.anchor.and_then(ix),
            renaming: self.renaming.as_ref().and_then(|(i, _)| self.path_of(*i)),
        }
    }

    /// Puts the selection, the cursor and a rename back where `p` says, after the entries
    /// changed. The cursor's item gone: the cursor keeps its place in the list.
    pub(super) fn restore_place(&mut self, p: Place) {
        let mut want: HashSet<&Path> = p.selected.iter().map(PathBuf::as_path).collect();
        want.extend(p.cursor.as_ref().map(|c| c.0.as_path()));
        want.extend(p.anchor.as_deref());
        want.extend(p.renaming.as_deref());
        let names: HashSet<&std::ffi::OsStr> = want.iter().filter_map(|w| w.file_name()).collect();
        let mut at: HashMap<PathBuf, u32> = HashMap::new();
        if !names.is_empty() {
            for i in 0..self.entries.len() as u32 {
                if names.contains(std::ffi::OsStr::new(&*self.entries[i as usize].name))
                    && let Some(path) = self.path_of(i).filter(|path| want.contains(path.as_path()))
                {
                    at.insert(path, i);
                }
            }
        }
        let vi_of = |this: &Self, path: &PathBuf| at.get(path).and_then(|ei| this.visible.iter().position(|v| v == ei));
        self.selected = p.selected.iter().filter_map(|s| at.get(s).copied()).collect();
        self.cursor = p
            .cursor
            .and_then(|(path, old)| vi_of(self, &path).or_else(|| (!self.visible.is_empty()).then(|| old.min(self.visible.len() - 1))));
        self.anchor = p.anchor.and_then(|a| vi_of(self, &a));
        if let Some(r) = p.renaming {
            match at.get(&r) {
                Some(&i) => {
                    if let Some(x) = self.renaming.as_mut() {
                        x.0 = i
                    }
                }
                None => {
                    self.renaming = None;
                    self._rename_sub = None;
                }
            }
        }
        // never act on items the user can't see
        let vis: HashSet<u32> = self.visible.iter().copied().collect();
        self.selected.retain(|e| vis.contains(e));
    }

    /// The open folders changed (or one was listed again): entries, view and place.
    fn tree_changed(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let p = self.place();
        self.attach_kids();
        self.rebuild_visible();
        self.restore_place(p);
        cx.notify();
    }

    /// The arrow before a folder's name (or Right / Left): opens it in place, or closes it
    /// and every folder open inside it.
    pub(crate) fn toggle_open(&mut self, ei: u32, cx: &mut Context<Self>) {
        let Some(path) = self.path_of(ei).filter(|_| self.entries.get(ei as usize).is_some_and(|e| e.is_dir())) else { return };
        if self.tree.open.contains(&path) {
            let t = &mut self.tree;
            t.open.retain(|d| !d.starts_with(&path));
            t.lists.retain(|d, _| !d.starts_with(&path));
            t.watches.retain(|d, _| !d.starts_with(&path));
            // the cursor inside it goes to the folder
            let inside = self.cursor.and_then(|c| self.visible.get(c)).and_then(|&e| self.path_of(e)).is_some_and(|p| p != path && p.starts_with(&path));
            self.tree_changed(cx);
            if inside && let Some(vi) = self.visible.iter().position(|&e| self.path_of(e).as_ref() == Some(&path)) {
                self.select_only(vi);
            }
            cx.notify();
        } else {
            self.tree.open.insert(path.clone());
            self.watch_kids(path.clone(), cx);
            self.list_kids(path, cx);
        }
    }

    pub(super) fn close_all_folders(&mut self, cx: &mut Context<Self>) {
        let t = &mut self.tree;
        t.open.clear();
        t.lists.clear();
        t.watches.clear();
        t.dirty.clear();
        self.tree_changed(cx);
    }

    /// Right in Details: opens the folder at the cursor, or steps into it when open.
    pub(super) fn tree_right(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.cursor else { return };
        let Some(&ei) = self.visible.get(c) else { return };
        if !self.entries[ei as usize].is_dir() {
            return;
        }
        if !self.is_open(ei) {
            self.toggle_open(ei, cx);
        } else if self.visible.get(c + 1).is_some_and(|&n| self.depth_of(n) > self.depth_of(ei)) {
            self.move_cursor(1, false, cx);
        }
    }

    /// Left in Details: closes the open folder at the cursor, or goes to the folder an item
    /// is in.
    pub(super) fn tree_left(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.cursor else { return };
        let Some(&ei) = self.visible.get(c) else { return };
        if self.is_open(ei) {
            self.toggle_open(ei, cx);
            return;
        }
        let d = self.depth_of(ei);
        if d == 0 {
            return;
        }
        if let Some(up) = (0..c).rev().find(|&vi| self.depth_of(self.visible[vi]) < d) {
            self.move_cursor(up as isize - c as isize, false, cx);
        }
    }

    fn list_kids(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if !self.tree.pending.insert(dir.clone()) {
            self.tree.dirty.insert(dir);
            return;
        }
        let d = dir.clone();
        let work = cx.background_spawn(async move {
            let mut v = Vec::new();
            let _ = rf_linux::list_dir(&d, 4096, &|| false, &mut |b| v.extend(b));
            v
        });
        cx.spawn(async move |this, cx| {
            let v = work.await;
            let _ = this.update(cx, |t, cx| {
                t.tree.pending.remove(&dir);
                if !t.tree.open.contains(&dir) {
                    return;
                }
                t.tree.lists.insert(dir.clone(), Arc::new(v));
                t.tree_changed(cx);
                if t.tree.dirty.remove(&dir) {
                    t.list_kids(dir, cx);
                }
            });
        })
        .detach();
    }

    /// Lists an open folder again whenever something in it changes.
    fn watch_kids(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let (tx, mut rx) = mpsc::unbounded::<()>();
        let Ok(w) = rf_linux::watch::watch_dir_changes(&dir, Duration::from_millis(150), move |_| {
            let _ = tx.unbounded_send(());
        }) else {
            return;
        };
        let d = dir.clone();
        let task = cx.spawn(async move |this, cx| {
            while rx.next().await.is_some() {
                if this.update(cx, |t, cx| t.list_kids(d.clone(), cx)).is_err() {
                    break;
                }
            }
        });
        self.tree.watches.insert(dir, (w, task));
    }
}

#[cfg(test)]
mod tests {
    use super::{Row, splice};

    #[test]
    fn an_open_folders_items_come_right_after_it() {
        // 0 "a" (open: 3, 4), 1 "b" (open: 5), 2 "c"; 4 is open too: 6
        let mut kids = |ei: u32| match ei {
            0 => Some(vec![3, 4]),
            4 => Some(vec![6]),
            1 => Some(vec![5]),
            _ => None,
        };
        let (v, rows, _) = splice(&[0, 1, 2], &[], &mut kids);
        assert_eq!(v, vec![0, 3, 4, 6, 1, 5, 2]);
        assert!(rows.is_empty());
    }

    #[test]
    fn grouped_rows_keep_their_headers() {
        let rows = vec![Row::Header("Folders".into(), 2), Row::Item(0), Row::Item(1), Row::Header("Files".into(), 1), Row::Item(2)];
        let mut kids = |ei: u32| (ei == 0).then(|| vec![7, 8]);
        let (v, rows, row_of) = splice(&[0, 1, 2], &rows, &mut kids);
        assert_eq!(v, vec![0, 7, 8, 1, 2]);
        assert_eq!(
            rows,
            vec![
                Row::Header("Folders".into(), 2),
                Row::Item(0),
                Row::Item(1),
                Row::Item(2),
                Row::Item(3),
                Row::Header("Files".into(), 1),
                Row::Item(4)
            ]
        );
        assert_eq!(row_of, vec![1, 2, 3, 4, 6]);
    }
}
