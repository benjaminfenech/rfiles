//! One tab's content: a location, its listing, selection, and the details view.
//!
//! Listing runs on a dedicated thread and streams batches back; the UI thread only
//! merges batches and paints. Navigating away cancels the in-flight listing.

use crate::t;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use futures::StreamExt;
use futures::channel::mpsc;
use gpui_kit::assets::IconName as L;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_core::entry::Filter;
use rf_core::{Entry, History, Location, SortDir, SortKey, SortSpec, SortThen, format};

use crate::actions::*;

#[path = "folder_tree.rs"]
mod tree;
/// The marks of a compared split tab ("Compare panes", Shift+F2).
pub(crate) mod compare;
/// The Photos layout: justified rows of pictures under month headers.
mod photos;
/// Combined duration of selected media files for the status bar.
mod sel_duration;
pub(crate) use sel_duration::SelectionDuration;
use crate::icons::{self, Category};
use crate::image_cache::ImageCache;
use crate::places::{self, Places};
use crate::theme::{self, Palette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Details,
    Grid,
    /// Finder-style Miller columns.
    Columns,
}

/// Look of the grid view (Files: Grid, Cards, List).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GridStyle {
    #[default]
    Tiles,
    /// Wide tiles with type and size next to the picture.
    Cards,
    /// Small icon + name, many per row.
    List,
    /// Pictures in justified rows at their own shapes, a header per month (`photos.rs`).
    Photos,
}

/// What the Photos layout was made for: the view's generation, the rows and items, the width and the target row height in px,
/// and the known shapes.
type PhotoKey = (u64, usize, usize, i32, i32, u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    None,
    Type,
    Modified,
    Size,
    Name,
    Created,
    /// The modified date by calendar year / month / day (newest first).
    Year,
    Month,
    Day,
    /// The item's first tag (needs the tag store: computed on the UI thread only).
    Tag,
    /// The folder the item is in (search results).
    Folder,
}

impl GroupBy {
    /// Stored in folder layouts and (by name) in the settings.
    pub const ALL: [(GroupBy, &'static str); 11] = [
        (GroupBy::None, "none"),
        (GroupBy::Name, "name"),
        (GroupBy::Type, "type"),
        (GroupBy::Modified, "modified"),
        (GroupBy::Size, "size"),
        (GroupBy::Created, "created"),
        (GroupBy::Year, "year"),
        (GroupBy::Month, "month"),
        (GroupBy::Day, "day"),
        (GroupBy::Tag, "tag"),
        (GroupBy::Folder, "folder"),
    ];

    pub fn index(self) -> u8 {
        Self::ALL.iter().position(|(g, _)| *g == self).unwrap_or(0) as u8
    }

    pub fn from_index(i: u8) -> GroupBy {
        Self::ALL.get(i as usize).map_or(GroupBy::None, |(g, _)| *g)
    }

    /// Keys that need more than the entry itself (see [`view_from_sorted`]'s `extra`).
    fn needs_extra(self) -> bool {
        matches!(self, GroupBy::Tag | GroupBy::Folder)
    }
}

/// A month's name in the interface language (1 = January).
fn month_name(m: u32) -> &'static str {
    match m {
        1 => t!("January"),
        2 => t!("February"),
        3 => t!("March"),
        4 => t!("April"),
        5 => t!("May"),
        6 => t!("June"),
        7 => t!("July"),
        8 => t!("August"),
        9 => t!("September"),
        10 => t!("October"),
        11 => t!("November"),
        _ => t!("December"),
    }
}

/// "Today / yesterday / this week / last week ..." of a time, newest first.
fn relative_day(ms: i64, now: chrono::DateTime<chrono::Local>) -> (u32, String) {
    use chrono::{Datelike, TimeZone};
    let Some(t) = chrono::Local.timestamp_millis_opt(ms).single().filter(|_| ms > 0) else {
        return (10, "Unknown".into());
    };
    let (day, today) = (t.date_naive(), now.date_naive());
    let days = (today - day).num_days();
    let last_week = (today - chrono::Duration::days(7)).iso_week();
    let (last_month_year, last_month) = if now.month() == 1 { (now.year() - 1, 12) } else { (now.year(), now.month() - 1) };
    match days {
        d if d < 0 => (0, "In the future".into()),
        0 => (1, "Today".into()),
        1 => (2, "Yesterday".into()),
        d if d < 7 && day.iso_week() == today.iso_week() => (3, "This week".into()),
        d if d < 14 && day.iso_week() == last_week => (4, "Last week".into()),
        _ if t.year() == now.year() && t.month() == now.month() => (5, "This month".into()),
        _ if t.year() == last_month_year && t.month() == last_month => (6, "Last month".into()),
        _ if t.year() == now.year() => (7, "This year".into()),
        _ if t.year() == now.year() - 1 => (8, "Last year".into()),
        _ => (9, "Older".into()),
    }
}

/// The calendar year, month or day of a time; the order puts the newest first.
fn calendar_key(g: GroupBy, ms: i64) -> (u32, String) {
    use chrono::{Datelike, TimeZone};
    let Some(t) = chrono::Local.timestamp_millis_opt(ms).single().filter(|_| ms > 0) else {
        return (u32::MAX, "Unknown".into());
    };
    let (y, m, d) = (t.year().clamp(0, 9999) as u32, t.month(), t.day());
    match g {
        GroupBy::Year => (10_000 - y, y.to_string()),
        GroupBy::Month => ((10_000 - y) * 12 + (12 - m), format!("{} {y}", month_name(m))),
        _ => ((10_000 - y) * 372 + (12 - m) * 31 + (31 - d), format::datetime_full(ms).split(' ').next().unwrap_or_default().to_string()),
    }
}

/// One line of the GROUPED Grid. The list draws lines of one height, so the grouped Grid is
/// made of slices one group header high: a header is one slice, a row of tiles spans
/// `grid_slices().0` of them, each slice showing its part of the row. From rustyfiles 0.9.4.
#[derive(Clone, Debug, PartialEq)]
enum GridUnit {
    Header(SharedString, usize),
    /// Part `part` of the row of tiles `start..start + len` (visible indices).
    Tiles { start: usize, len: usize, part: usize },
}

/// The grouped Grid's lines from the grouped rows: each group's items in rows of `cols` tiles
/// of `slices` slices each. Also, for every visible index, the line its row of tiles starts at.
fn grid_units(rows: &[Row], cols: usize, slices: usize) -> (Vec<GridUnit>, Vec<usize>) {
    let (cols, slices) = (cols.max(1), slices.max(1));
    let (mut units, mut first_of_vi) = (Vec::new(), Vec::new());
    let flush = |units: &mut Vec<GridUnit>, first_of_vi: &mut Vec<usize>, start: usize, end: usize| {
        let mut s = start;
        while s < end {
            let len = cols.min(end - s);
            let first = units.len();
            first_of_vi.extend(std::iter::repeat_n(first, len));
            units.extend((0..slices).map(|part| GridUnit::Tiles { start: s, len, part }));
            s += len;
        }
    };
    let mut run: Option<(usize, usize)> = None;
    for r in rows {
        match r {
            Row::Header(label, n) => {
                if let Some((a, b)) = run.take() {
                    flush(&mut units, &mut first_of_vi, a, b);
                }
                units.push(GridUnit::Header(label.clone(), *n));
            }
            Row::Item(vi) => {
                run = Some(match run {
                    Some((a, _)) => (a, vi + 1),
                    None => (*vi, vi + 1),
                });
            }
        }
    }
    if let Some((a, b)) = run {
        flush(&mut units, &mut first_of_vi, a, b);
    }
    (units, first_of_vi)
}

/// What every tile of one frame of the grid shares (see `FolderView::grid_cell`).
#[derive(Clone)]
struct GridCellCtx {
    p: Palette,
    tile_w: Pixels,
    row_h: Pixels,
    thumb_px: u32,
    style: GridStyle,
    visual_px: Pixels,
    show_ext: bool,
    /// The marks of a compared split tab (Shift+F2).
    compare_marks: Option<std::rc::Rc<rf_core::panecompare::Marks>>,
}

/// A line of the details list when grouping is on.
#[derive(Clone, Debug, PartialEq)]
enum Row {
    Header(SharedString, usize),
    Item(usize),
}

/// The first and last visible item of a group, for a click on its heading. A folded group keeps its count but has no
/// item rows: it selects nothing, and never the next group's files.
fn group_span(rows: &[Row], label: &str) -> Option<(usize, usize)> {
    let header = rows.iter().position(|row| matches!(row, Row::Header(name, _) if name.as_ref() == label))?;
    match &rows[header..] {
        [Row::Header(_, count), Row::Item(first), ..] if *count > 0 => Some((*first, first + count - 1)),
        _ => None,
    }
}

/// What the user typed in Select by pattern, as a pattern list: `;` or `,` between patterns,
/// and a part without `*` or `?` matching anywhere in the name ("2024" → "*2024*").
fn pattern_spec(input: &str) -> String {
    input
        .split([';', ','])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| if p.contains(['*', '?']) { p.to_string() } else { format!("*{p}*") })
        .collect::<Vec<_>>()
        .join(";")
}

fn group_key(g: GroupBy, e: &Entry, now: chrono::DateTime<chrono::Local>) -> (u32, String) {
    match g {
        GroupBy::None | GroupBy::Tag | GroupBy::Folder => (0, String::new()),
        GroupBy::Created => relative_day(e.created_ms, now),
        GroupBy::Year | GroupBy::Month | GroupBy::Day => calendar_key(g, e.modified_ms),
        GroupBy::Type => {
            if e.is_dir() { (0, "Folders".into()) } else { (1, icons::type_label(e)) }
        }
        GroupBy::Modified => relative_day(e.modified_ms, now),
        GroupBy::Size => {
            if e.is_dir() {
                return (0, "Folders".into());
            }
            match e.size {
                0 => (1, "Empty".into()),
                s if s < 16 * 1024 => (2, "Tiny (< 16 KB)".into()),
                s if s < 1024 * 1024 => (3, "Small (< 1 MB)".into()),
                s if s < 128 * 1024 * 1024 => (4, "Medium (< 128 MB)".into()),
                s if s < 1024 * 1024 * 1024 => (5, "Large (< 1 GB)".into()),
                _ => (6, "Huge (≥ 1 GB)".into()),
            }
        }
        GroupBy::Name => {
            let c = e.name.chars().next().unwrap_or('#');
            if c.is_alphabetic() {
                let up: String = if c == 'i' { "İ".into() } else { c.to_uppercase().collect() }; // i18n-ok: Turkish capital of i
                (1, up)
            } else {
                (0, "#".into())
            }
        }
    }
}

struct Marquee {
    start: Point<Pixels>,
    cur: Point<Pixels>,
    base: HashSet<u32>,
}

pub enum FolderEvent {
    OpenInNewTab(Location),
    BulkRename(Vec<PathBuf>),
    AddToShelf(Vec<PathBuf>),
    /// Dual pane: copy/move the items into the other pane's folder.
    ToOtherPane(rf_linux::fileops::Transfer, Vec<PathBuf>),
    /// Dual pane: show a folder in the other pane.
    OpenInOtherPane(Location),
    OpenInNewWindow(Location),
    /// Space / Esc: open or close Quick Look for the focused item.
    QuickLook,
    /// Browsing into a protected archive: (archive, the given password was wrong).
    NeedPassword(PathBuf, bool),
    /// Open/Save dialog: files opened (double-click, Enter) are its answer.
    Picked(Vec<PathBuf>),
}

/// Details columns shown right now (see `FolderView::visible_cols`).
#[derive(Clone, Copy)]
struct Cols {
    modified: bool,
    created: bool,
    kind: bool,
    size: bool,
    tags: bool,
    git: bool,
    sync: bool,
    /// commit message, author, date, hash
    commit: [bool; 4],
    /// owner, group, permissions
    unix: [bool; 3],
}

/// Drag payload of a details-header column edge.
#[derive(Clone)]
struct ColumnResize;
struct ColumnGhost;
/// Drag payload of the right edge of a column of the Columns view.
#[derive(Clone)]
struct MillerResize;
/// The details list's sideways scrollbar thumb in the hand.
struct SidewaysDrag;
/// A details column header in the hand, to be put in another place (as Explorer moves a
/// column by dragging its header). From rustyfiles 1.0.2.
#[derive(Clone, Copy)]
struct ColumnMove(ColKey);

/// The Name column's least width: with the other columns too wide for the pane, it keeps
/// this much and they scroll sideways beside it.
const NAME_MIN: f32 = 180.;

/// The details columns after Name that can be put in another order (Name stays first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColKey {
    Tags,
    Git,
    Sync,
    GitMessage,
    GitAuthor,
    GitDate,
    GitHash,
    Owner,
    Group,
    Permissions,
    Modified,
    Created,
    Kind,
    Size,
}

impl ColKey {
    /// The order they always stood in.
    pub(crate) const DEFAULT: [ColKey; 14] = [
        ColKey::Tags,
        ColKey::Git,
        ColKey::Sync,
        ColKey::GitMessage,
        ColKey::GitAuthor,
        ColKey::GitDate,
        ColKey::GitHash,
        ColKey::Owner,
        ColKey::Group,
        ColKey::Permissions,
        ColKey::Modified,
        ColKey::Created,
        ColKey::Kind,
        ColKey::Size,
    ];

    /// The name the order is saved under.
    pub(crate) fn name(self) -> &'static str {
        match self {
            ColKey::Tags => "tags",
            ColKey::Git => "git",
            ColKey::Sync => "sync",
            ColKey::GitMessage => "git_message",
            ColKey::GitAuthor => "git_author",
            ColKey::GitDate => "git_date",
            ColKey::GitHash => "git_hash",
            ColKey::Owner => "owner",
            ColKey::Group => "group",
            ColKey::Permissions => "permissions",
            ColKey::Modified => "modified",
            ColKey::Created => "created",
            ColKey::Kind => "type",
            ColKey::Size => "size",
        }
    }

    fn of_name(name: &str) -> Option<ColKey> {
        ColKey::DEFAULT.into_iter().find(|k| k.name() == name)
    }

    /// The commit column `i` (message, author, date, hash).
    fn commit(i: usize) -> ColKey {
        [ColKey::GitMessage, ColKey::GitAuthor, ColKey::GitDate, ColKey::GitHash][i.min(3)]
    }

    /// The owner, group or permissions column (`i` 0–2).
    fn unix(i: usize) -> ColKey {
        [ColKey::Owner, ColKey::Group, ColKey::Permissions][i.min(2)]
    }
}

/// The order the columns stand in: the saved names first (unknown ones and repeats skipped),
/// then every column they don't name, in its default place.
pub(crate) fn col_order(saved: &[String]) -> Vec<ColKey> {
    let mut out: Vec<ColKey> = Vec::with_capacity(ColKey::DEFAULT.len());
    for k in saved.iter().filter_map(|n| ColKey::of_name(n)) {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    for k in ColKey::DEFAULT {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

/// The order after column `from` was dropped on column `to`: it takes `to`'s place, and `to`
/// and those between move one place towards where `from` was.
pub(crate) fn col_moved(order: &[ColKey], from: ColKey, to: ColKey) -> Vec<ColKey> {
    let mut v = order.to_vec();
    let (Some(a), Some(b)) = (v.iter().position(|k| *k == from), v.iter().position(|k| *k == to)) else { return v };
    let k = v.remove(a);
    v.insert(b, k);
    v
}

/// Cells (or header cells) in the order of `order`; a column without a cell (switched off, or
/// not shown here) is skipped.
fn in_col_order(order: &[ColKey], mut cells: Vec<(ColKey, AnyElement)>) -> Vec<AnyElement> {
    let mut out = Vec::with_capacity(cells.len());
    for k in order {
        if let Some(i) = cells.iter().position(|(c, _)| c == k) {
            out.push(cells.swap_remove(i).1);
        }
    }
    out
}

#[cfg(test)]
mod col_order_tests {
    use super::{ColKey, col_moved, col_order};

    #[test]
    fn the_saved_order_comes_first_and_the_rest_keep_their_places() {
        assert_eq!(col_order(&[]), ColKey::DEFAULT.to_vec());
        let saved: Vec<String> = ["size", "type", "nonsense", "size"].iter().map(|s| s.to_string()).collect();
        let o = col_order(&saved);
        assert_eq!(&o[..2], &[ColKey::Size, ColKey::Kind]);
        assert_eq!(o.len(), ColKey::DEFAULT.len(), "every column once");
        assert_eq!(o[2], ColKey::Tags, "then the default order");
    }

    #[test]
    fn a_dropped_header_takes_the_place_of_the_one_it_was_dropped_on() {
        let o = [ColKey::Modified, ColKey::Created, ColKey::Kind, ColKey::Size];
        assert_eq!(col_moved(&o, ColKey::Size, ColKey::Modified), vec![ColKey::Size, ColKey::Modified, ColKey::Created, ColKey::Kind]);
        assert_eq!(col_moved(&o, ColKey::Modified, ColKey::Size), vec![ColKey::Created, ColKey::Kind, ColKey::Size, ColKey::Modified]);
        assert_eq!(col_moved(&o, ColKey::Kind, ColKey::Kind), o.to_vec(), "on itself: nothing");
    }
}

impl Render for ColumnGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Quick Look is showing (Esc closes it instead of clearing the selection).
pub static QUICK_LOOK_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Filter + sort + grouping result, computable on any thread.
struct View {
    visible: Vec<u32>,
    /// Every entry in sort order (filter applied after): a filter change reuses it, no sort.
    sorted: Arc<Vec<u32>>,
    rows: Vec<Row>,
    row_of_vi: Vec<usize>,
    /// What it was computed with (discarded if the user changed any of these meanwhile).
    spec: (Filter, SortSpec, GroupBy, SortThen),
    len: usize,
}

fn compute_view(entries: &[Entry], filter: &Filter, sort: SortSpec, then: SortThen, group: GroupBy, extra: Extra) -> View {
    let mut all: Vec<u32> = (0..entries.len() as u32).collect();
    sort.sort_indices_then(&then, entries, &mut all);
    view_from_sorted(entries, Arc::new(all), filter, sort, then, group, extra)
}

/// The group of an entry (by its index) for the keys the entry alone can't give: its tag, its
/// folder. Without it such a grouping puts everything in one nameless group.
type Extra<'a> = Option<&'a dyn Fn(u32) -> (u32, String)>;

/// [`compute_view`] from entries already in sort order: filtering only (typing in the filter
/// box of a 100,000-file folder costs a pass over the names, not a sort per keystroke).
fn view_from_sorted(entries: &[Entry], sorted: Arc<Vec<u32>>, filter: &Filter, sort: SortSpec, then: SortThen, group: GroupBy, extra: Extra) -> View {
    let mut v: Vec<u32> = sorted.iter().copied().filter(|&i| filter.accepts(&entries[i as usize])).collect();
    let mut rows = Vec::new();
    let mut row_of_vi = Vec::new();
    if group != GroupBy::None {
        let now = chrono::Local::now();
        let keys: std::collections::HashMap<u32, (u32, String)> = v
            .iter()
            .map(|&i| match extra {
                Some(f) if group.needs_extra() => (i, f(i)),
                _ => (i, group_key(group, &entries[i as usize], now)),
            })
            .collect();
        // stable: keeps the sort order inside each group
        v.sort_by(|a, b| keys[a].cmp(&keys[b]));
        let mut current: Option<&(u32, String)> = None;
        let mut header_ix = 0;
        row_of_vi = Vec::with_capacity(v.len());
        for (vi, i) in v.iter().enumerate() {
            let k = &keys[i];
            if current != Some(k) {
                current = Some(k);
                header_ix = rows.len();
                rows.push(Row::Header(k.1.clone().into(), 0));
            }
            if let Row::Header(_, n) = &mut rows[header_ix] {
                *n += 1;
            }
            row_of_vi.push(rows.len());
            rows.push(Row::Item(vi));
        }
    }
    View { visible: v, sorted, rows, row_of_vi, spec: (filter.clone(), sort, group, then), len: entries.len() }
}

enum Msg {
    Batch(Vec<Entry>),
    /// Final sorted view computed on the listing thread (keeps big sorts off the UI thread).
    View(View),
    /// Search hits: entries plus their parent folders.
    Hits(Vec<Entry>, Vec<Arc<std::path::Path>>),
    Done(Result<usize, String>),
}

/// A folder's size in the Size column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirSize {
    /// Being measured: bytes counted so far.
    Partial(u64),
    Done(rf_linux::foldersize::FolderSize),
}

impl From<rf_linux::foldersize::SizeState> for DirSize {
    fn from(s: rf_linux::foldersize::SizeState) -> Self {
        match s {
            rf_linux::foldersize::SizeState::Partial(b) => DirSize::Partial(b),
            // a size remembered from the last run stands in until the new measurement ends; the
            // fresh value then replaces it without any marking
            rf_linux::foldersize::SizeState::Provisional(s) | rf_linux::foldersize::SizeState::Done(s) => DirSize::Done(s),
        }
    }
}

impl DirSize {
    /// "…" until something is counted, then the running total with "…", then the size.
    pub(crate) fn text(self, on_disk: bool) -> String {
        match self {
            DirSize::Partial(0) => "…".into(),
            DirSize::Partial(b) => format!("{}…", format::size(b)),
            DirSize::Done(s) => format::size(Self::bytes(s, on_disk)),
        }
    }

    /// The size to show and sort by; without a known cluster size the logical size stands in.
    fn bytes(s: rf_linux::foldersize::FolderSize, on_disk: bool) -> u64 {
        if on_disk { s.allocated.unwrap_or(s.bytes) } else { s.bytes }
    }
}

pub struct FolderView {
    pub history: History,
    /// In an Open/Save dialog: opening a file picks it instead of starting its app.
    pub(crate) picker: bool,
    /// Set by the workspace while this view is one of two panes.
    pub(crate) dual: bool,
    /// Set by the workspace while the two panes of this view's tab are compared (Shift+F2).
    pub(crate) compare: Option<compare::CompareLink>,
    places: Entity<Places>,
    pub(crate) images: Entity<ImageCache>,
    pub view_mode: ViewMode,
    grid_cols: usize,
    /// Index into GRID_SIZES.
    grid_size: u8,
    /// Index into ROW_SIZES (Details row height), the "Size" slider in Details.
    row_size: u8,
    /// Column resize in progress: (column, mouse x at start, width at start), live widths.
    col_drag: Option<(usize, f32, f32)>,
    /// The grouped Grid's lines and, per visible index, the line its row of tiles starts at;
    /// with what they were made for (rows, visible items, columns, slices per row).
    grid_units: std::rc::Rc<(Vec<GridUnit>, Vec<usize>)>,
    grid_units_for: (usize, usize, usize, usize),
    /// The Photos layout (`photos.rs`) and what it was made for (`PhotoKey`).
    photo_layout: Option<(PhotoKey, std::rc::Rc<photos::Layout>)>,
    /// The listing's generation: it changes with every new view (sort, filter, grouping, entries), which the Photos layout follows.
    view_gen: u64,
    /// The shape (width / height) of each picture whose thumbnail has been seen, by name (a soft reload renumbers the entries); and
    /// how many changed since. A picture not seen yet is laid out as a square.
    photo_aspects: std::collections::HashMap<Arc<str>, f32>,
    photo_aspect_gen: u32,
    /// The Month grouping was put on by the Photos layout (so leaving it takes it off again; one the user chose stays).
    photo_group: bool,
    /// Rows per column of the List filled column by column, as drawn last; 0 when the folder
    /// isn't shown so.
    list_rows: usize,
    /// How far the details columns after Name are scrolled sideways, px: columns that don't
    /// fit the pane are scrolled to, with the Name column standing still. Kept within
    /// `sideways_most` where it's used.
    h_off: f32,
    /// The sideways bar: its track's left edge and width (measured where it's drawn) and where
    /// in the thumb the pointer took it.
    hbar_track: std::rc::Rc<std::cell::Cell<(f32, f32)>>,
    hbar_grab: std::rc::Rc<std::cell::Cell<f32>>,
    col_live: Option<[f32; 14]>,
    col_save_gen: u64,
    pub(crate) grid_style: GridStyle,
    content_width: Pixels,
    pub(crate) entries: Vec<Entry>,
    /// Search mode only: parent folder of each entry (aligned with `entries`).
    parents: Vec<Arc<std::path::Path>>,
    pub(crate) visible: Vec<u32>,
    /// The entries in sort order, for the sort (with its further keys) and the entries generation
    /// it was made with.
    sorted_cache: Option<((SortSpec, SortThen), u64, Arc<Vec<u32>>)>,
    /// Changes whenever `entries` do (cache key of `sorted_cache`).
    entries_gen: u64,
    /// Whether any entry is a cloud file, for the entries generation it was worked out for (the
    /// Sync column; asked several times per frame).
    cloud_cache: std::cell::Cell<Option<(u64, bool)>>,
    pub sort: SortSpec,
    /// The columns after `sort.key` in a sort by several (Shift+click on headers, Details). Empty
    /// for a plain click.
    pub sort_then: SortThen,
    pub group: GroupBy,
    /// Labels of the groups folded away (their header stays; a click on it toggles).
    collapsed: HashSet<String>,
    /// Tagged paths → (order, name) of their first tag, as of the last grouping by tag.
    tag_snap: Arc<std::collections::HashMap<PathBuf, (u32, String)>>,
    /// Details rows (headers + items) when grouping; empty = identity with `visible`.
    rows: Vec<Row>,
    /// visible index → row index (grouping only).
    row_of_vi: Vec<usize>,
    pub filter: Filter,
    pub(crate) selected: HashSet<u32>,
    cursor: Option<usize>,
    /// The keyboard is on the ".." row (Settings → `parent_row`): Up from the first item, or a
    /// click on it, put it there. It counts only while no item is selected or has the cursor (see
    /// `parent_row_focused`), so any click or move onto an item ends it.
    parent_focus: bool,
    /// The height of the ".." row drawn above the list in this frame (zero without it): the
    /// selection box is drawn that much lower, where the list's own rows begin.
    parent_row_h: Pixels,
    anchor: Option<usize>,
    pub loading: bool,
    pub error: Option<String>,
    pub load_ms: Option<u128>,
    cancel: Arc<AtomicBool>,
    generation: u64,
    /// Bumped on every navigation; a late watcher for an old folder is discarded.
    watch_gen: u64,
    load_started: Instant,
    _load_task: Option<Task<()>>,
    scroll: UniformListScrollHandle,
    /// A drag held near the list's top or bottom edge: the scroll's speed (px a frame, negative
    /// up) and when a drag event last said so. See [`FolderView::drag_near_edge`].
    drag_edge: Option<(f32, Instant)>,
    pub focus: FocusHandle,
    /// Re-select this name after the next load (e.g. after going up a level).
    reselect: Option<String>,
    /// Columns view: the folder whose first row gets selected once it is listed (→ into it, or
    /// opened from the sidebar or a side column), as in the Finder.
    select_first_in: Option<PathBuf>,
    /// The last click in a side column (the file it picked, if one): a second click of a double
    /// click lands on whatever moved under the pointer, so it is answered from here.
    side_pick: Option<(Option<PathBuf>, Instant)>,
    /// A right click in a side column: the menu to open once that column's folder is the
    /// listed one (`true`: the folder's own menu).
    menu_after_load: Option<(PathBuf, bool, AnyWindowHandle)>,
    /// Columns view: the folders of the columns as last drawn, left to right.
    col_shown: Vec<PathBuf>,
    /// The columns to stay as they are while this folder is the listed one: a right click
    /// makes a column the current one, and nothing may move under the menu.
    col_keep: Option<(PathBuf, Vec<PathBuf>)>,
    /// How far down the clicked column was scrolled, for the list that takes its place.
    col_carry: Option<Pixels>,
    /// A menu was open when the button now down was pressed: that press closes it.
    press_closes_menu: bool,
    /// Start inline rename on `reselect` once it appears (new folder flow).
    rename_after_load: bool,
    /// Items that just arrived (a paste): selected as they show up in the list, until all are
    /// there or the deadline passes (the watcher can lag behind the copy).
    reselect_many: Option<(Vec<String>, Instant)>,
    /// Begin inline rename on the next render (needs a Window).
    pending_rename: bool,
    /// The mouse went down on an item's name (set by the name label, read by the row).
    name_hit: bool,
    /// Explorer's "click the name of the selected item again": (entry, serial) armed until the
    /// double-click time passes without a second click or a drag.
    slow_click: Option<(u32, u64)>,
    slow_click_serial: u64,
    /// Entries of an in-flight background refresh (swapped in atomically when complete).
    soft_pending: Option<Vec<Entry>>,
    /// When Space opened Quick Look (a long press closes it again on release).
    space_hold: Option<Instant>,
    /// When the current soft reload (watcher) started (for the live trace).
    soft_started: Instant,
    _watch: Option<rf_linux::watch::DirWatch>,
    _watch_task: Option<Task<()>>,
    pub renaming: Option<(u32, Entity<gpui_kit::component::input::InputState>)>,
    /// Settings → `tc_keys` is on (set at every paint): with no item marked, the commands act on the item under the cursor, as in
    /// Total Commander, and the arrow keys move the cursor and leave the marks alone.
    pub(crate) tc_on: bool,
    recycle: Option<Entity<crate::recycle_view::RecycleView>>,
    /// The disk usage page of this tab (kept while the tab stays on that folder).
    disk_usage: Option<Entity<crate::disk_usage::DiskUsageView>>,
    /// Git status of the repository containing this folder (if any).
    pub git: Option<Arc<rf_linux::git::GitStatus>>,
    /// Last commit per child of the current folder (commit columns), keyed by name.
    git_commits: Option<Arc<std::collections::HashMap<String, rf_linux::git::Commit>>>,
    /// Columns view: listings of ancestor / next folders (sorted, filtered).
    column_cache: std::collections::HashMap<PathBuf, Arc<Vec<Entry>>>,
    column_pending: HashSet<PathBuf>,
    /// Folder sizes for the Size column: clicked ("Boyutu hesapla") or all visible ones
    /// (Settings → "Calculate folder sizes").
    folder_sizes: std::collections::HashMap<PathBuf, DirSize>,
    /// Settings → Layout → "Adaptive": decide details/grid once this folder's listing is in.
    adaptive_pending: bool,
    /// Requested this frame; started together as one batch.
    size_queue: Vec<PathBuf>,
    size_batches: Vec<(Arc<rf_linux::foldersize::SizeBatch>, Vec<PathBuf>)>,
    size_polling: bool,
    col_scroll: ScrollHandle,
    col_key: Option<(PathBuf, Option<PathBuf>)>,
    /// Columns "from the folder": frames left in which the strip is put with the current folder
    /// at its left edge (needs the strip's size, known from the frame before).
    col_align: u8,
    /// Columns "from the folder": the folder whose column stands at the strip's left edge (the
    /// one that holds the opened folder as a row). It stays while the folder opened later is
    /// inside it.
    col_anchor: Option<PathBuf>,
    /// Set by navigation that happens inside the shown columns (left/right keys, a click on a
    /// row in a column); every other way to a folder (sidebar, breadcrumb, address, back/forward…)
    /// leaves it unset and aligns the columns again. Taken by `render_columns`.
    col_inner: bool,
    /// The current folder `render_columns` saw last, to tell a move from a re-render.
    col_last_cur: Option<PathBuf>,
    /// Columns view: widths the user set, per folder (for this session).
    miller_widths: std::collections::HashMap<PathBuf, f32>,
    /// The column edge in the hand: its folder, where the press was and the width then.
    miller_drag: Option<(PathBuf, f32, f32)>,
    /// Per-ancestor-column scroll handles, and which (dir, highlighted child) we already scrolled to.
    col_scrolls: std::collections::HashMap<PathBuf, UniformListScrollHandle>,
    col_scrolled: HashSet<(PathBuf, String)>,
    _git_task: Option<Task<()>>,
    /// When git status was last asked for, and a later ask waiting (changes coming in fast).
    git_last: Option<Instant>,
    git_soon: Option<Task<()>>,
    /// Re-renders once a load has been running for a while (shows the "loading" placeholder).
    _slow_task: Option<Task<()>>,
    /// Where a left-button press started on a row (for drag-out detection).
    drag_origin: Option<Point<Pixels>>,
    /// Rubber-band selection in list-content coordinates.
    marquee: Option<Marquee>,
    /// Combined duration of selected media files for the status bar.
    sel_dur: sel_duration::SelDurationState,
    /// Type-to-select buffer and when it was last extended.
    typeahead: (String, Instant),
    _rename_sub: Option<Subscription>,
    /// Details: folders opened in place under their row.
    tree: tree::Tree,
}

impl EventEmitter<FolderEvent> for FolderView {}

impl Focusable for FolderView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FolderView {
    pub fn new(location: Location, places: Entity<Places>, images: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        cx.observe(&places, |_, _, cx| cx.notify()).detach();
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        // a tag given or taken: the groups by tag follow
        cx.observe_global::<crate::tags::Tags>(|this, cx| {
            if this.group == GroupBy::Tag {
                this.refresh_tag_snap(cx);
                this.rebuild_visible();
                cx.notify();
            }
        })
        .detach();
        cx.observe_global::<crate::settings::Settings>(|this, cx| {
            let s = cx.global::<crate::settings::Settings>();
            let (hidden, system, dot) = (s.show_hidden, s.show_system_files, !s.show_dot_files);
            if (this.filter.show_hidden, this.filter.show_system, this.filter.dot_hidden) != (hidden, system, dot) {
                this.filter.show_hidden = hidden;
                this.filter.show_system = system;
                this.filter.dot_hidden = dot;
                this.rebuild_visible();
            }
            // folders show (and sort by) size on disk or the sum of their files, as set
            this.resort_for_sizes(cx);
            // turning a commit column on loads the commits
            if this.git.is_some() && this.git_commits.is_none() && Self::commit_cols_on(cx) {
                this.refresh_git(cx);
            }
            cx.notify();
        })
        .detach();
        let prefs = cx.global::<crate::settings::Settings>().clone();
        let mut this = Self {
            history: History::new(location),
            picker: false,
            dual: false,
            compare: None,
            places,
            images,
            view_mode: match prefs.default_view {
                // Adaptive starts in details and switches once the listing shows a media folder
                crate::settings::DefaultView::Details | crate::settings::DefaultView::Adaptive => ViewMode::Details,
                crate::settings::DefaultView::Grid => ViewMode::Grid,
                crate::settings::DefaultView::Columns => ViewMode::Columns,
            },
            grid_cols: 1,
            grid_size: DEFAULT_GRID_SIZE,
            row_size: DEFAULT_ROW_SIZE,
            col_drag: None,
            grid_units: Default::default(),
            grid_units_for: (0, 0, 0, 0),
            photo_layout: None,
            view_gen: 0,
            photo_aspects: Default::default(),
            photo_aspect_gen: 0,
            photo_group: false,
            list_rows: 0,
            h_off: 0.,
            hbar_track: std::rc::Rc::new(std::cell::Cell::new((0., 0.))),
            hbar_grab: std::rc::Rc::new(std::cell::Cell::new(0.)),
            col_live: None,
            col_save_gen: 0,
            grid_style: GridStyle::Tiles,
            content_width: px(900.),
            entries: Vec::new(),
            sorted_cache: None,
            entries_gen: 0,
            cloud_cache: Default::default(),
            parents: Vec::new(),
            visible: Vec::new(),
            sort: SortSpec {
                key: prefs.default_sort,
                dir: if prefs.default_sort_desc { SortDir::Desc } else { SortDir::Asc },
                dirs_first: prefs.folders_first,
                files_first: !prefs.folders_first && prefs.files_first,
            },
            sort_then: SortThen::NONE,
            group: GroupBy::None,
            collapsed: HashSet::new(),
            tag_snap: Default::default(),
            rows: Vec::new(),
            row_of_vi: Vec::new(),
            filter: Filter {
                show_hidden: prefs.show_hidden,
                show_system: prefs.show_system_files,
                dot_hidden: !prefs.show_dot_files,
                ..Filter::default()
            },
            selected: HashSet::new(),
            cursor: None,
            parent_focus: false,
            parent_row_h: px(0.),
            anchor: None,
            loading: false,
            error: None,
            load_ms: None,
            cancel: Arc::new(AtomicBool::new(false)),
            generation: 0,
            watch_gen: 0,
            load_started: Instant::now(),
            _load_task: None,
            scroll: UniformListScrollHandle::new(),
            drag_edge: None,
            focus: cx.focus_handle(),
            reselect: None,
            select_first_in: None,
            side_pick: None,
            menu_after_load: None,
            col_shown: Vec::new(),
            col_keep: None,
            col_carry: None,
            press_closes_menu: false,
            rename_after_load: false,
            reselect_many: None,
            pending_rename: false,
            name_hit: false,
            slow_click: None,
            slow_click_serial: 0,
            soft_pending: None,
            space_hold: None,
            soft_started: Instant::now(),
            _watch: None,
            _watch_task: None,
            renaming: None,
            tc_on: false,
            _rename_sub: None,
            tree: tree::Tree::default(),
            drag_origin: None,
            marquee: None,
            sel_dur: sel_duration::SelDurationState::default(),
            typeahead: (String::new(), Instant::now()),
            recycle: None,
            disk_usage: None,
            git: None,
            git_commits: None,
            column_cache: Default::default(),
            column_pending: HashSet::new(),
            folder_sizes: Default::default(),
            adaptive_pending: false,
            size_queue: Default::default(),
            size_batches: Default::default(),
            size_polling: false,
            col_scroll: ScrollHandle::new(),
            col_key: None,
            col_align: 0,
            col_anchor: None,
            col_inner: false,
            col_last_cur: None,
            miller_widths: Default::default(),
            miller_drag: None,
            col_scrolls: Default::default(),
            col_scrolled: HashSet::new(),
            _git_task: None,
            git_last: None,
            git_soon: None,
            _slow_task: None,
        };
        // Linux: a tab or window that starts at a drive or network location to mount (from
        // the command line, another app, the sidebar's "open in new tab") starts at Home and
        // goes there once it is mounted
        if let Location::Path(target) = this.location().clone()
            && (is_block_device(&target) || rf_linux::remote::is_remote(&target))
        {
            this.history = History::new(Location::Home);
            this.load(cx);
            this.navigate(Location::Path(target), cx);
            return this;
        }
        this.load(cx);
        this
    }

    pub fn location(&self) -> &Location {
        self.history.current()
    }

    pub fn title(&self, cx: &App) -> String {
        if let Location::Tag(id) = self.location() {
            if let Some(d) = cx.global::<crate::tags::Tags>().0.def(*id) {
                return format!("{} {}", crate::t!("Tag:"), crate::i18n::td(&d.name));
            }
        }
        if let Location::Path(p) = self.location() {
            if let Some(l) = rf_linux::localized::folder_label(p, None) {
                return l.to_string();
            }
        }
        if let Location::DiskUsage(p) = self.location() {
            return crate::disk_usage::title(p);
        }
        crate::i18n::td(&self.location().title())
    }

    pub fn tab_icon(&self) -> L {
        match self.location() {
            Location::Home => L::LayoutDashboard,
            Location::Settings => L::Settings,
            Location::RecycleBin => L::Trash,
            Location::Search { .. } => L::Search,
            Location::Tag(_) => L::Tag,
            Location::DiskUsage(_) => L::ChartPie,
            Location::Path(p) if rf_linux::network::server_root(p).is_some() => L::Server,
            // the archive itself or a folder inside it (name check only: no disk access here)
            Location::Path(p) if crate::archive_view::is_browsable_path(p) => L::FileArchive,
            Location::Path(p) => {
                if p.parent().is_none() {
                    L::HardDrive
                } else {
                    L::Folder
                }
            }
        }
    }

    // ---------- navigation ----------

    pub fn navigate(&mut self, to: Location, cx: &mut Context<Self>) {
        // the subfolders of a compared tab: the other pane opens the same folder (`compare::compare_follow`), once this one is done
        if let Some((other, there)) = self.compare_follow(&to, cx) {
            cx.defer(move |cx| {
                let _ = other.update(cx, |v, cx| v.navigate(there, cx));
            });
        }
        // Linux: an unmounted drive (sidebar, Home) is its device, a network location a URL
        // (smb://, sftp://, ftp://… or \\server\share): mount it, then go there
        if let Location::Path(target) = &to
            && (is_block_device(target) || rf_linux::remote::is_remote(target))
        {
            let text = target.to_string_lossy().into_owned();
            self.mount_and_open(target.clone(), text, None, cx);
            return;
        }
        if to == Location::RecycleBin {
            self.recycle = None; // fresh listing each visit
        }
        self.history.navigate(to);
        self.filter.query.clear();
        self.load(cx);
    }

    /// Mounts `target` and opens it: a drive through UDisks (it may ask for a password), a
    /// network location through kio-fuse / gvfs (`url` is `target`, maybe with a login added);
    /// asks for a user name and password when the server wants one, and tells the user why
    /// when it can't.
    ///
    /// An encrypted (LUKS) drive asks for its passphrase; `passphrase` is that answer.
    fn mount_and_open(&mut self, target: PathBuf, url: String, passphrase: Option<String>, cx: &mut Context<Self>) {
        let remote = rf_linux::remote::is_remote(&target);
        let work = cx.background_spawn({
            let (target, url) = (target.clone(), url.clone());
            async move {
                match (remote, passphrase) {
                    (true, _) => rf_linux::remote::mount(&url),
                    (false, Some(pass)) => rf_linux::udisks::unlock_and_mount(&target, &pass),
                    (false, None) => rf_linux::udisks::mount(&target),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let r = work.await;
            // the window in front when the answer comes (a new window had none at the start)
            let _ = this.update(cx, |v, cx| match (r, cx.active_window()) {
                (Ok(point), _) => {
                    v.navigate(Location::Path(point), cx);
                    if !remote {
                        v.places.update(cx, |p, cx| p.refresh(cx));
                    }
                }
                (Err(e), Some(win)) if e.is::<rf_linux::udisks::NeedsPassphrase>() || e.is::<rf_linux::udisks::WrongPassphrase>() => {
                    v.ask_passphrase(target, e.is::<rf_linux::udisks::WrongPassphrase>(), win, cx);
                }
                (Err(e), Some(win)) if e.is::<rf_linux::remote::NeedsLogin>() => {
                    // a login was already tried: say so above the new prompt
                    let retry = url != target.to_string_lossy();
                    v.ask_login(target, url, retry, win, cx);
                }
                (Err(e), win) => {
                    // the target, not the URL: it may hold a password
                    log::warn!("open {}: {e:#}", target.display());
                    if let Some(win) = win {
                        let title = if remote { t!("Couldn't open the network location") } else { t!("Couldn't open the drive") };
                        crate::ops::alert_box(title.to_string(), format!("{e}"), win, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// "Mount": attaches a disk image (ISO, IMG) as a read-only drive and opens it. Eject in the
    /// sidebar lets it go again.
    pub fn mount_image(&mut self, image: PathBuf, cx: &mut Context<Self>) {
        let work = cx.background_spawn({
            let image = image.clone();
            async move { rf_linux::udisks::mount_image(&image) }
        });
        cx.spawn(async move |this, cx| {
            let r = work.await;
            let _ = this.update(cx, |v, cx| match r {
                Ok(point) => {
                    v.navigate(Location::Path(point), cx);
                    v.places.update(cx, |p, cx| p.refresh(cx));
                }
                Err(e) => {
                    log::warn!("mount {}: {e:#}", image.display());
                    if let Some(win) = cx.active_window() {
                        crate::ops::alert_box(t!("Couldn't mount the disk image").to_string(), format!("{e}"), win, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// An encrypted drive: asks for its passphrase, then unlocks and opens it.
    fn ask_passphrase(&mut self, device: PathBuf, retry: bool, win: AnyWindowHandle, cx: &mut Context<Self>) {
        use crate::prompt::{self, Button, Kind};
        let me = cx.entity().downgrade();
        let name = self
            .places
            .read(cx)
            .drives
            .iter()
            .find(|d| d.root == device)
            .map(places::drive_name)
            .unwrap_or_else(|| device.to_string_lossy().into_owned());
        let msg = if retry {
            format!("{}\n{name}", t!("Wrong passphrase. Try again:"))
        } else {
            format!("{}\n{name}", t!("This drive is encrypted. Enter its passphrase to unlock it:"))
        };
        let _ = win.update(cx, move |_, window, cx| {
            let unlock = Button::new(t!("Unlock"), Kind::Primary, move |pass, _, cx| {
                let pass = pass.unwrap_or_default();
                if pass.is_empty() {
                    return Err(t!("Enter the passphrase").to_string());
                }
                let device = device.clone();
                let url = device.to_string_lossy().into_owned();
                let _ = me.update(cx, |v, cx| v.mount_and_open(device, url, Some(pass), cx));
                Ok(())
            });
            prompt::show_secret(t!("Unlock drive"), Some(msg), t!("Passphrase").to_string(), vec![unlock, Button::cancel()], window, cx);
        });
    }

    /// The server wants a login: asks for the user name, then the password, then tries again.
    fn ask_login(&mut self, target: PathBuf, url: String, retry: bool, win: AnyWindowHandle, cx: &mut Context<Self>) {
        use crate::prompt::{self, Button, Kind};
        let me = cx.entity().downgrade();
        let user0 = rf_linux::remote::login_user(&url).unwrap_or_else(|| std::env::var("USER").unwrap_or_default());
        let place = target.to_string_lossy().into_owned();
        let msg = if retry {
            format!("{}\n{place}", t!("Wrong user name or password. Try again:"))
        } else {
            format!("{}\n{place}", t!("The server asks for a user name and password:"))
        };
        let _ = win.update(cx, move |_, window, cx| {
            let next = Button::new(t!("Next"), Kind::Primary, move |user, window, cx| {
                let user = user.unwrap_or_default().trim().to_string();
                if user.is_empty() {
                    return Err(t!("Enter a user name").to_string());
                }
                let (me, target, place) = (me.clone(), target.clone(), place.clone());
                // the first dialog closes when this returns: the next one opens after it
                window.defer(cx, move |window, cx| {
                    let connect = Button::new(t!("Connect"), Kind::Primary, move |pass, _, cx| {
                        let Some(url) = rf_linux::remote::with_login(&target.to_string_lossy(), &user, &pass.unwrap_or_default()) else {
                            return Ok(());
                        };
                        let target = target.clone();
                        let _ = me.update(cx, |v, cx| v.mount_and_open(target, url, None, cx));
                        Ok(())
                    });
                    prompt::show_secret(t!("Password"), Some(place), t!("Password").to_string(), vec![connect, Button::cancel()], window, cx);
                });
                Ok(())
            });
            prompt::show(t!("Sign in"), Some(msg), Some((user0, t!("User name").to_string())), vec![next, Button::cancel()], window, cx);
        });
    }

    pub fn back(&mut self, cx: &mut Context<Self>) {
        let from = self.location().clone();
        if self.history.back().is_some() {
            self.select_came_from(&from, cx);
            self.load(cx);
        }
    }

    pub fn forward(&mut self, cx: &mut Context<Self>) {
        let from = self.location().clone();
        if self.history.forward().is_some() {
            self.select_came_from(&from, cx);
            self.load(cx);
        }
    }

    /// Jumps `n` steps through history (from the back/forward button menus).
    pub fn jump(&mut self, back: bool, n: usize, cx: &mut Context<Self>) {
        let from = self.location().clone();
        let moved = if back { self.history.back_n(n) } else { self.history.forward_n(n) };
        if moved {
            self.select_came_from(&from, cx);
            self.load(cx);
        }
    }

    /// Back (or forward) from a folder inside the one now shown: the subfolder that leads to
    /// it gets selected, as going up does (Settings → "Select the previous folder when going
    /// up").
    fn select_came_from(&mut self, from: &Location, cx: &mut Context<Self>) {
        if !cx.global::<crate::settings::Settings>().select_previous_on_up {
            return;
        }
        if let Some(name) = came_from_child(from.path(), self.location().path()) {
            self.reselect = Some(name);
        }
    }

    pub fn up(&mut self, cx: &mut Context<Self>) {
        let cur = self.location().clone();
        if let Some(parent) = cur.parent() {
            // Settings → "Select the previous folder when going up"
            if cx.global::<crate::settings::Settings>().select_previous_on_up {
                self.reselect = cur.path().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
            }
            self.navigate(parent, cx);
        }
    }

    /// Goes up to `to`, a folder above the one shown (a step of a pane's path): as Up does, the folder that led
    /// down from it gets selected (Settings → "Select the previous folder when going up").
    pub fn go_up_to(&mut self, to: Location, cx: &mut Context<Self>) {
        let from = self.location().clone();
        if from == to {
            return;
        }
        if cx.global::<crate::settings::Settings>().select_previous_on_up {
            if let Some(name) = came_from_child(from.path(), to.path()) {
                self.reselect = Some(name);
            }
        }
        self.navigate(to, cx);
    }

    /// Of the columns kept in place, lets go of those right of the listed folder's. True if
    /// there were any.
    fn close_kept_columns(&mut self) -> bool {
        let Some((dir, chain)) = &mut self.col_keep else { return false };
        let Some(i) = chain.iter().position(|d| d == dir) else { return false };
        let had = chain.len() > i + 1;
        chain.truncate(i + 1);
        had
    }

    fn miller_width(&self, dir: &std::path::Path) -> f32 {
        self.miller_widths.get(dir).copied().unwrap_or(f32::from(COL_W))
    }

    /// A press on a column's right edge: the drag starts there, a double click fits the column
    /// to its longest name.
    fn miller_edge_down(&mut self, dir: PathBuf, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.click_count >= 2 {
            self.miller_drag = None;
            self.fit_miller_column(dir, window, cx);
        } else {
            let width = self.miller_width(&dir);
            self.miller_drag = Some((dir, f32::from(ev.position.x), width));
        }
    }

    fn fit_miller_column(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<String> = if self.current_dir().as_ref() == Some(&dir) {
            self.visible.iter().take(5000).map(|&ei| self.entries[ei as usize].name.to_string()).collect()
        } else {
            self.column_cache.get(&dir).map(|l| l.iter().take(5000).map(|e| e.name.to_string()).collect()).unwrap_or_default()
        };
        if names.is_empty() {
            return;
        }
        let size = px(f32::from(window.rem_size()) * 0.875);
        let mut font = window.text_style().font();
        // the highlighted row is drawn a little bolder
        font.weight = FontWeight::MEDIUM;
        let widest = names.into_iter().fold(0f32, |most, name| {
            let run = TextRun { len: name.len(), font: font.clone(), color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
            most.max(f32::from(window.text_system().shape_line(name.into(), size, &[run], None).width))
        });
        // around the name: the list's and the row's padding, the icon, the chevron, the gaps
        // and the divider
        self.miller_widths.insert(dir, (widest + 76.).ceil().clamp(MILLER_MIN, MILLER_MAX));
        cx.notify();
    }

    fn ensure_column(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if self.column_cache.contains_key(&dir) || !self.column_pending.insert(dir.clone()) {
            return;
        }
        if self.column_cache.len() > 48 {
            self.column_cache.clear();
        }
        let show_hidden = self.filter.show_hidden;
        let d2 = dir.clone();
        let work = cx.background_spawn(async move {
            let mut v = Vec::new();
            // a folder inside an archive is not on disk: its column lists the archive's entries as the main list does
            // (switching to Columns inside an archive left the side columns empty)
            match crate::archive_view::split(&d2) {
                Some((archive, inner)) => {
                    if crate::archive_view::password_gate(&archive).is_none() {
                        let (archive, inner) = crate::archive_view::resolved(archive, inner);
                        v = crate::archive_view::list_inside(&archive, &inner).unwrap_or_default();
                    }
                }
                None => {
                    let _ = rf_linux::list_dir(&d2, 4096, &|| false, &mut |b| v.extend(b));
                }
            }
            v.retain(|e| show_hidden || !e.is_hidden());
            let spec = SortSpec::default();
            v.sort_by(|a, b| spec.compare(a, b));
            v
        });
        cx.spawn(async move |this, cx| {
            let v = work.await;
            let _ = this.update(cx, |t, cx| {
                t.column_pending.remove(&dir);
                t.column_cache.insert(dir, Arc::new(v));
                cx.notify();
            });
        })
        .detach();
    }

    fn render_col_rows(&mut self, range: std::ops::Range<usize>, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = Palette::for_window(window);
        let compare_marks = self.compare_marks(cx);
        let mut out = Vec::with_capacity(range.len());
        for vi in range {
            let Some(&ei) = self.visible.get(vi) else { break };
            let e = &self.entries[ei as usize];
            let selected = self.selected.contains(&ei);
            // its column is still open next door, though it isn't selected
            let on_path = !selected
                && self.col_keep.as_ref().is_some_and(|(cur, chain)| {
                    let next = chain.iter().position(|d| d == cur).and_then(|i| chain.get(i + 1));
                    next.is_some() && self.path_of(ei).as_ref() == next
                });
            let cat = icons::category(e);
            let shell_icon = self.parent_of(ei).map(|d| d.to_path_buf()).and_then(|d| self.images.update(cx, |c, cx| c.icon(&d, e, cx)));
            let is_dir = e.is_dir();
            let row = h_flex()
                    .id(("crow", vi))
                    // as a Details row (see `render_rows`)
                    .role(Role::ListBoxOption)
                    .aria_label(e.name.to_string())
                    .aria_description(a11y_item_description(e, None))
                    .aria_selected(selected)
                    .when(self.cursor == Some(vi), |d| d.aria_active_descendant())
                    .w_full()
                    .h(px(28.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .text_sm()
                    .relative()
                    .when(selected, |d| d.bg(p.selection).child(theme::selection_pill(&p)))
                    .when(!selected, |d| d.hover(|s| s.bg(p.hover)))
                    .when(on_path, |d| d.bg(p.hover).font_weight(FontWeight::MEDIUM))
                    .child(match &shell_icon {
                        Some(im) => img(im.clone()).size(px(16.)).flex_shrink_0().into_any_element(),
                        None => Icon::new(icons::icon_for(cat)).size(px(16.)).text_color(theme::kind_color(cat, p.dark)).into_any_element(),
                    })
                    .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, _| this.name_hit = true)).child(SharedString::from(e.name.to_string())))
                    .children(compare_marks.as_ref().and_then(|m| self.compare_mark_of(m, ei)).map(|m| compare::badge(m, vi)))
                    .when(is_dir, |d| d.child(Icon::new(L::ChevronRight).size(px(12.)).text_color(p.text_tertiary)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| this.on_row_mouse_down(vi, ev, window, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| this.on_row_right_down(vi, window, cx)),
                    );
            let row = self.draggable(row, ei, cx);
            out.push(row.into_any_element());
        }
        out
    }

    fn render_columns(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(cur) = self.current_dir() else { return div().into_any_element() };
        let next_dir = self.cursor_entry().filter(|&ei| self.entries[ei as usize].is_dir()).and_then(|ei| self.path_of(ei));
        // the columns kept from before a right click, while its folder is the listed one
        if self.col_keep.as_ref().is_some_and(|(d, _)| d != &cur) {
            self.col_keep = None;
        }
        // once something else is selected there, what was right of it is gone for good;
        // the columns to the left stay where they are
        let next_is_other = self.col_keep.as_ref().is_some_and(|(_, chain)| {
            let after = chain.iter().position(|d| d == &cur).and_then(|i| chain.get(i + 1));
            self.cursor_entry().is_some() && next_dir.as_ref() != after
        });
        if next_is_other {
            self.close_kept_columns();
        }
        let keep = self.col_keep.as_ref().and_then(|(_, chain)| chain.iter().position(|d| d == &cur).map(|i| (chain.clone(), i)));
        // Left of the current column: up to two ancestors (or those kept), each highlighting
        // the child on the current path. Right of it: the selected folder (or those kept).
        let from_folder = cx.global::<crate::settings::Settings>().columns_from_folder;
        let left: Vec<PathBuf> = match &keep {
            Some((chain, i)) => chain[..*i].to_vec(),
            None => {
                let mut up: Vec<PathBuf> = cur
                    .ancestors()
                    .skip(1)
                    // "from the folder": every parent is there (scrolled out of view)
                    .take(if from_folder { 32 } else { 2 })
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| p.to_path_buf())
                    .collect();
                up.reverse();
                up
            }
        };
        let right: Vec<PathBuf> = match &keep {
            // the kept ones, unless something else has been selected since
            Some((chain, i))
                if chain.get(i + 1).is_some_and(|d| next_dir.as_ref() == Some(d) || (next_dir.is_none() && self.cursor_entry().is_none())) =>
            {
                chain[i + 1..].to_vec()
            }
            _ => next_dir.iter().cloned().collect(),
        };
        let prev_shown = std::mem::take(&mut self.col_shown);
        let inner = std::mem::take(&mut self.col_inner);
        let moved = self.col_last_cur.replace(cur.clone()).as_ref() != Some(&cur);
        // a move that did not come from inside the shown columns aligns them again, even onto a column already shown
        let external = from_folder && moved && !inner && self.col_anchor.is_some();
        self.col_shown = left.iter().chain(std::iter::once(&cur)).chain(right.iter()).cloned().collect();
        let ancestors: Vec<(PathBuf, String)> = (0..left.len())
            .map(|k| (left[k].clone(), rf_core::history::display_name(left.get(k + 1).unwrap_or(&cur))))
            .collect();
        for d in left.iter().chain(right.iter()) {
            self.ensure_column(d.clone(), cx);
        }
        // "from the folder": only a new current folder moves the columns, so scrolling left to
        // the parents stays where the user put it. The column that holds the opened folder as a row goes to the left edge when a folder
        // is opened from outside the shown columns; going on inside them leaves the strip where
        // it is (the focused column is only brought fully into view, minimally).
        let mut a_idx = 0;
        if !from_folder {
            // switched off: drop the leftover offset and alignment, the old behaviour applies
            // (an unfinished alignment would block scroll_to_item even without an anchor)
            self.col_align = 0;
            if self.col_anchor.take().is_some() {
                self.col_scroll.set_offset(point(px(0.), px(0.)));
                // once, on switching off: the old behaviour aligns the strip again on the next frame
                self.col_key = None;
                self.col_last_cur = None;
            }
        }
        if from_folder && keep.is_none() {
            let found = if external { None } else { self.col_anchor.as_ref().and_then(|a| left.iter().position(|d| d == a)) };
            match found {
                Some(i) => a_idx = i,
                None => {
                    a_idx = left.len().saturating_sub(1);
                    let new = left.last().cloned();
                    if !external && self.col_anchor.is_some() && prev_shown.contains(&cur) {
                        // moved inside the shown columns (e.g. left onto the anchor or above it): the
                        // anchor follows, the strip is not aligned again, only the focus is brought into view
                        self.col_anchor = new;
                    } else if external || new != self.col_anchor {
                        self.col_anchor = new;
                        self.col_align = 4;
                        // freshly aligned: the anchor stays whole at the left edge, nothing scrolls into view
                        self.col_key = Some((cur.clone(), next_dir.clone()));
                    }
                }
            }
        }
        let key = (cur.clone(), next_dir.clone());
        // (while aligning, the key stays and is handled afterwards; kept columns don't move sideways)
        // "from the folder": the focus is the current column, so only a new current folder moves
        // the strip (left/right navigation); up/down changes only next_dir and never scrolls.
        let key_changed = if from_folder { self.col_key.as_ref().map(|k| &k.0) != Some(&cur) } else { self.col_key.as_ref() != Some(&key) };
        if key_changed && (keep.is_some() || self.col_align == 0) {
            if !from_folder || keep.is_some() {
                self.col_key = Some(key.clone());
            }
            if keep.is_none() {
                if from_folder {
                    // the focused column is brought fully into view, as little as possible
                    let w = f32::from(self.col_scroll.bounds().size.width);
                    if w > 0.0 {
                        // (without the strip's size nothing can be checked: the key stays, try again next frame)
                        self.col_key = Some(key);
                        let l: f32 = left.iter().map(|d| self.miller_width(d)).sum();
                        let r = l + self.miller_width(&cur);
                        let off = -f32::from(self.col_scroll.offset().x);
                        let new = if l < off { l } else if r > off + w { r - w } else { off };
                        if new != off {
                            self.col_scroll.set_offset(point(px(-new), px(0.)));
                        }
                    }
                } else {
                    self.col_scroll.scroll_to_item(self.col_shown.len().saturating_sub(1));
                }
            }
        }

        // "from the folder": the anchor column goes to the strip's left edge. gpui
        // can't scroll a child to the left edge, and without enough columns to its right the
        // strip couldn't be scrolled that far: a spacer fills what the columns lack.
        let mut tail = 0.0;
        if from_folder && keep.is_none() {
            let left_w: f32 = left[..a_idx].iter().map(|d| self.miller_width(d)).sum();
            let tail_w: f32 = left[a_idx..].iter().chain(std::iter::once(&cur)).chain(right.iter()).map(|d| self.miller_width(d)).sum();
            tail = (f32::from(self.col_scroll.bounds().size.width) - tail_w).max(0.0);
            if self.col_align > 0 {
                // a few frames: the spacer needs the strip's size and a layout of its own
                // the focused column has priority over the anchor: if both don't fit, the anchor is cut at the left
                let strip_w = f32::from(self.col_scroll.bounds().size.width);
                let cur_right: f32 = left.iter().map(|d| self.miller_width(d)).sum::<f32>() + self.miller_width(&cur);
                let off = if strip_w > 0.0 { left_w.max(cur_right - strip_w) } else { left_w };
                self.col_scroll.set_offset(point(px(-off), px(0.)));
                self.col_align -= 1;
                cx.notify();
            }
        }
        let entity = cx.entity();
        let mut strip = h_flex()
            .id("columns")
            .size_full()
            .overflow_x_scroll()
            .track_scroll(&self.col_scroll)
            .on_drag_move(cx.listener(|this, e: &DragMoveEvent<MillerResize>, _, cx| {
                let Some((dir, start_x, start_w)) = this.miller_drag.clone() else { return };
                let width = (start_w + f32::from(e.event.position.x) - start_x).clamp(MILLER_MIN, MILLER_MAX);
                this.miller_widths.insert(dir, width.round());
                cx.notify();
            }));
        for (k, (dir, on_path)) in ancestors.into_iter().enumerate() {
            let list = self.column_cache.get(&dir).cloned();
            let handle = self.col_scrolls.entry(dir.clone()).or_insert_with(UniformListScrollHandle::new).clone();
            // Bring the highlighted child into view once its listing is loaded.
            if let Some(l) = &list {
                if self.col_scrolled.insert((dir.clone(), on_path.clone())) {
                    if let Some(i) = l.iter().position(|e| *e.name == *on_path) {
                        handle.scroll_to_item(i, ScrollStrategy::Center);
                    }
                }
            }
            let width = self.miller_width(&dir);
            strip = strip.child(static_column(("col-anc", k).into(), dir, width, list, Some(on_path), Some(handle), p, entity.clone()));
        }
        let count = self.visible.len();
        // nothing to list: why, where the rows would be
        let note = (count == 0).then(|| {
            if self.loading {
                (self.load_started.elapsed() >= SLOW_LOAD).then(|| t!("Loading…").to_string())
            } else if self.filter.query.is_empty() {
                Some(t!("This folder is empty").to_string())
            } else {
                Some(t!("No matching items").to_string())
            }
        });
        strip = strip.child(
            div()
                .w(px(self.miller_width(&cur)))
                .flex_shrink_0()
                .h_full()
                .border_r_1()
                .border_color(p.divider)
                .relative()
                .when_some(note.flatten(), |d, n| d.child(div().absolute().p_3().text_xs().text_color(p.text_tertiary).child(n)))
                .child(
                    uniform_list("col-cur", count, cx.processor(|this, range, window, cx| this.render_col_rows(range, window, cx)))
                        .track_scroll(&self.scroll)
                        .size_full()
                        .p_1(),
                )
                .child(miller_edge(cur.clone(), entity.clone())),
        );
        for (k, dir) in right.iter().enumerate() {
            let list = self.column_cache.get(dir).cloned();
            let width = self.miller_width(dir);
            let handle = self.col_scrolls.entry(dir.clone()).or_insert_with(UniformListScrollHandle::new).clone();
            let on_path = right.get(k + 1).map(|d| rf_core::history::display_name(d));
            strip = strip.child(static_column(("col-next", k).into(), dir.clone(), width, list, on_path, Some(handle), p, entity.clone()));
        }
        if tail > 0.0 {
            strip = strip.child(div().w(px(tail)).flex_shrink_0().h_full());
        }
        // the columns pass the window's width: a bar to scroll through them
        div()
            .relative()
            .size_full()
            .child(strip)
            .child(Scrollbar::horizontal(&self.col_scroll).id("columns-hscrollbar").mode(ScrollbarMode::Scrolling))
            .into_any_element()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.column_cache.clear();
        // F5 measures folder sizes afresh (deep changes don't move a folder's own date)
        if let Some(p) = self.location().path() {
            rf_linux::foldersize::shared_cache().invalidate(p);
        }
        if matches!(self.location(), Location::Home) {
            self.places.update(cx, |p, cx| p.refresh(cx));
        }
        if let (Location::RecycleBin, Some(rv)) = (self.location(), self.recycle.clone()) {
            rv.update(cx, |r, cx| r.reload(cx));
        }
        // folders whose size was asked for are measured again, not forgotten
        let measured: Vec<PathBuf> = self.folder_sizes.keys().cloned().collect();
        self.load(cx);
        for p in measured {
            self.folder_size(p, cx);
        }
    }

    /// Re-reads git status for the current folder in the background (no-op outside a repo).
    /// [`Self::refresh_git`] for changes on the disk: at most every 2 s (each one runs `git
    /// status`, a process; a folder being written to would start one per change), the last
    /// change always followed by one.
    fn refresh_git_soon(&mut self, cx: &mut Context<Self>) {
        const GAP: std::time::Duration = std::time::Duration::from_secs(2);
        if self.git_soon.is_some() {
            return; // one is already waiting
        }
        let wait = self.git_last.map_or(std::time::Duration::ZERO, |t| GAP.saturating_sub(t.elapsed()));
        if wait.is_zero() {
            self.refresh_git(cx);
            return;
        }
        self.git_soon = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |v, cx| {
                v.git_soon = None;
                if v.git.is_some() {
                    v.refresh_git(cx);
                }
            });
        }));
    }

    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        self.git_last = Some(Instant::now());
        let Some(dir) = self.location().path().map(|p| p.to_path_buf()).filter(|_| !self.is_search()) else {
            self.git = None;
            return;
        };
        let commits = Self::commit_cols_on(cx);
        let d = dir.clone();
        let work = cx.background_spawn(async move {
            let root = rf_linux::git::repo_root(&d)?;
            Some((rf_linux::git::status(&root).ok().map(Arc::new)?, root))
        });
        self._git_task = Some(cx.spawn(async move |this, cx| {
            let got = work.await;
            let Ok(Some(log)) = this.update(cx, |v, cx| {
                let (st, root) = got.map_or((None, None), |(s, r)| (Some(s), Some(r)));
                v.git = st.clone();
                cx.notify();
                // the status shows first; the commit columns follow from a slower `git log`
                let (st, root) = (st?, root?);
                commits.then(|| {
                    cx.background_spawn(async move {
                        // untracked / ignored children have no commit: don't scan history for them
                        let names: Vec<String> = std::fs::read_dir(&dir)
                            .map(|rd| {
                                rd.flatten()
                                    .map(|e| e.file_name().to_string_lossy().into_owned())
                                    .filter(|n| n != ".git")
                                    .filter(|n| {
                                        !matches!(
                                            rf_linux::git::state_for_child(&st, &dir, n),
                                            Some(rf_linux::git::FileState::Untracked | rf_linux::git::FileState::Ignored)
                                        )
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        Arc::new(rf_linux::git::last_commits_of_children(&root, &dir, &names, 5_000))
                    })
                })
            }) else {
                return;
            };
            let log = log.await;
            let _ = this.update(cx, |v, cx| {
                v.git_commits = Some(log);
                cx.notify();
            });
        }));
    }

    fn commit_cols_on(cx: &App) -> bool {
        let c = &cx.global::<crate::settings::Settings>().columns;
        c.git_message || c.git_author || c.git_date || c.git_hash
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        // (the ".." row of the folder that goes does not keep the keyboard in the next one)
        self.parent_focus = false;
        // (the sidebar's recent folders: Settings → Sidebar sections → Recent folders)
        crate::folder_history::record(self.location());
        self.apply_folder_layout(cx);
        self.images.update(cx, |c, _| c.cancel_pending());
        self.git = None;
        self.git_commits = None;
        self.refresh_git(cx);
        self.renaming = None;
        self._rename_sub = None;
        self.load_inner(false, cx);
        self.start_watch(cx);
    }

    /// Re-lists the current folder in the background and swaps the result in, keeping
    /// selection and scroll position (used by the folder watcher and after file operations).
    pub fn soft_reload(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.location().path().is_none() || self.is_search() {
            return;
        }
        if self.git.is_some() {
            self.refresh_git_soon(cx);
        }
        self.load_inner(true, cx);
    }

    fn start_watch(&mut self, cx: &mut Context<Self>) {
        self._watch = None;
        self._watch_task = None;
        if self.is_search() {
            return;
        }
        let Some(path) = self.location().path().map(|p| p.to_path_buf()) else { return };
        let (tx, mut rx) = mpsc::unbounded::<Option<Vec<(String, Option<Entry>)>>>();
        // a plain folder is patched with what changed; inside an archive it is listed again
        let patchable = crate::archive_view::split(&path).is_none();
        // Opening the directory handle can block (offline network share): do it off the UI thread.
        let setup = cx.background_spawn(async move {
            // an fstab share away from its network: watching would only start another mount
            // attempt that times out (the listing already said why it's empty)
            if rf_linux::drives::unreachable_share(&path, std::time::Duration::from_millis(1500)).is_some() {
                return None;
            }
            let dir = path.clone();
            rf_linux::watch::watch_dir_changes(&path, std::time::Duration::from_millis(150), move |ch| {
                // the changed names read from the disk here, on the watcher's own thread (in
                // order, off the UI thread); None: list the whole folder again
                let patch = (patchable && !ch.rescan && !ch.names.is_empty())
                    .then(|| ch.names.into_iter().map(|n| rf_linux::stat_entry(&dir, &n).map(|e| (n, e))).collect::<Result<Vec<_>, _>>().ok())
                    .flatten()
                    .filter(|p| !case_twins(p));
                let _ = tx.unbounded_send(patch);
            })
            .map_err(|e| log::warn!("watch {path:?}: {e}"))
            .ok()
        });
        self.watch_gen += 1;
        let generation = self.watch_gen;
        self._watch_task = Some(cx.spawn(async move |this, cx| {
            let Some(w) = setup.await else { return };
            let keep = this
                .update(cx, |v, _| {
                    if v.watch_gen == generation {
                        v._watch = Some(w);
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if !keep {
                return;
            }
            while let Some(patch) = rx.next().await {
                let r = this.update(cx, |v, cx| match patch {
                    Some(p) if !v.loading && v.soft_pending.is_none() && !v.is_search() => v.apply_patch(p, cx),
                    _ => v.soft_reload(cx),
                });
                if r.is_err() {
                    break;
                }
            }
        }));
    }

    pub(crate) fn selected_is_single_dir(&self) -> bool {
        self.selected.len() == 1 && self.selected.iter().all(|&i| self.entries[i as usize].is_dir())
    }

    fn load_inner(&mut self, soft: bool, cx: &mut Context<Self>) {
        // What a side column remembers of this folder is out of date once it is listed (and
        // changed) here: it is read again when it becomes a side column
        if let Some(d) = self.current_dir() {
            self.column_cache.remove(&d);
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.generation += 1;
        self._load_task = None;
        self.sel_duration_reset();
        // a soft reload (watcher) keeps sizes and running walks; a real load starts over
        if !soft {
            self.folder_sizes.clear();
            self.size_queue.clear();
            for (b, _) in self.size_batches.drain(..) {
                b.cancel();
            }
        }
        if soft {
            self.soft_pending = Some(Vec::new());
            self.soft_started = Instant::now();
        } else {
            self.soft_pending = None;
            self.entries.clear();
            self.photo_aspects.clear();
            self.entries_gen += 1;
            self.parents.clear();
            self.tree_reset(cx);
            self.visible.clear();
            self.selected.clear();
            self.cursor = None;
            self.anchor = None;
            self.error = None;
            self.load_ms = None;
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            // slow sources (offline share, FTP, big network folder): show a placeholder after a
            // moment instead of a blank pane; fast folders never see it
            self._slow_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SLOW_LOAD).await;
                let _ = this.update(cx, |v, cx| {
                    if v.loading {
                        cx.notify();
                    }
                });
            }));
        }

        if let Location::Tag(id) = self.location().clone() {
            let paths = cx.global::<crate::tags::Tags>().0.paths_with(id);
            self.loading = true;
            self.load_started = Instant::now();
            let generation = self.generation;
            let (tx, mut rx) = mpsc::unbounded::<Msg>();
            std::thread::spawn(move || {
                let ms = |t: std::io::Result<std::time::SystemTime>| {
                    t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64)
                };
                let mut es = Vec::new();
                let mut ps: Vec<Arc<std::path::Path>> = Vec::new();
                for p in paths {
                    let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let kind = if m.is_dir() { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File };
                    es.push(Entry::new(
                        &name,
                        kind,
                        m.len(),
                        ms(m.modified()),
                        ms(m.created()),
                        crate::sys::file_attributes(&p, &m),
                    ));
                    ps.push(p.parent().unwrap_or(&p).into());
                }
                let n = es.len();
                let _ = tx.unbounded_send(Msg::Hits(es, ps));
                let _ = tx.unbounded_send(Msg::Done(Ok(n)));
            });
            self._load_task = Some(cx.spawn(async move |this, cx| {
                let mut msgs = Vec::new();
                while let Some(m) = rx.next().await {
                    msgs.push(m);
                }
                let _ = this.update(cx, |v, cx| v.apply(generation, msgs, cx));
            }));
            cx.notify();
            return;
        }
        let Some(path) = self.location().path().map(|p| p.to_path_buf()) else {
            self.loading = false;
            cx.notify();
            return;
        };
        if !soft {
            self.loading = true;
            self.load_started = Instant::now();
        }
        let generation = self.generation;
        let cancel = self.cancel.clone();
        let (tx, mut rx) = mpsc::unbounded::<Msg>();
        if let Some(server) = rf_linux::network::server_root(&path) {
            std::thread::Builder::new()
                .name("rf-shares".into())
                .spawn(move || {
                    let r = rf_linux::network::shares(&server).map(|list| {
                        let es: Vec<Entry> = list
                            .iter()
                            .map(|s| Entry::new(&s.name, rf_core::EntryKind::Dir, 0, 0, 0, 0x10))
                            .collect();
                        let n = es.len();
                        let _ = tx.unbounded_send(Msg::Batch(es));
                        n
                    });
                    let _ = tx.unbounded_send(Msg::Done(r.map_err(|e| e.to_string())));
                })
                .ok();
        } else if let Location::Search { root, query } = self.location().clone() {
            let include_hidden = self.filter.show_hidden;
            // "size:>10M", "modified:7d", "type:image": filters, taken out of what is searched for
            let (query, filters) = crate::search_filters::parse(&query, chrono::Local::now());
            let filters = Arc::new(filters);
            let keep = {
                let f = filters.clone();
                move |e: &Entry| f.is_empty() || f.keep(e)
            };
            // "content:budget": files with the text inside them
            let contents = rf_linux::content_search::content_query(&query).map(str::to_string);
            // "tag:Kırmızı" / "etiket:kırmızı": tagged items under this folder (Files' tag: query)
            let tag_paths: Option<Vec<PathBuf>> = {
                let lower = rf_core::entry::fold_case(&query);
                lower.strip_prefix("tag:").or_else(|| lower.strip_prefix("etiket:")).map(|expr| {
                    // "tag:red AND work", "tag:red OR blue NOT done" (left to right)
                    let store = &cx.global::<crate::tags::Tags>().0;
                    let with = |name: &str| -> Vec<PathBuf> {
                        store
                            .defs
                            .iter()
                            .filter(|d| rf_core::entry::fold_case(&d.name) == name || rf_core::entry::fold_case(&crate::i18n::td(&d.name)) == name)
                            .flat_map(|d| store.paths_with(d.id))
                            .filter(|p| p.starts_with(&root))
                            .collect()
                    };
                    let all = || -> Vec<PathBuf> { store.defs.iter().flat_map(|d| store.paths_with(d.id)).filter(|p| p.starts_with(&root)).collect() };
                    crate::tags::eval_query(&crate::tags::parse_query(expr), &with, &all)
                })
            };
            std::thread::Builder::new()
                .name("rf-search".into())
                .spawn(move || {
                    if let Some(paths) = tag_paths {
                        let mut es = Vec::new();
                        let mut ps: Vec<Arc<std::path::Path>> = Vec::new();
                        for p in paths {
                            let Ok(m) = std::fs::metadata(&p) else { continue };
                            let ms = |t: std::io::Result<std::time::SystemTime>| {
                                t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64)
                            };
                            let kind = if m.is_dir() { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File };
                            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            let e = Entry::new(&name, kind, if m.is_dir() { 0 } else { m.len() }, ms(m.modified()), ms(m.created()), crate::sys::file_attributes(&p, &m));
                            if !keep(&e) {
                                continue;
                            }
                            es.push(e);
                            ps.push(p.parent().unwrap_or(&p).into());
                        }
                        let n = es.len();
                        let _ = tx.unbounded_send(Msg::Hits(es, ps));
                        let _ = tx.unbounded_send(Msg::Done(Ok(n)));
                        return;
                    }
                    let t_index = std::time::Instant::now();
                    if let Some(text) = &contents {
                        // 1. the desktop's index (Baloo, Tracker) when it covers this folder
                        if let Some((source, paths)) = rf_linux::content_search::indexed(&root, text, 50_000) {
                            let found = send_index_hits(&paths, &tx, &cancel, &keep);
                            log::info!("search: {} found \"{text}\" inside {found} files in {} ({:?})", source.name(), root.display(), t_index.elapsed());
                            let _ = tx.unbounded_send(Msg::Done(Ok(found)));
                            return;
                        }
                        log::info!("search: no desktop index covers {}; reading the files", root.display());
                    }
                    // 1. our name index (milliseconds) when it covers this folder
                    // (filters alone: walk, the index answers names)
                    if let Some(paths) = (contents.is_none() && !query.trim().is_empty()).then(|| rf_linux::indexer::search(&query, &root, include_hidden, 50_000)).flatten() {
                        let looked_up = t_index.elapsed();
                        let found = send_index_hits(&paths, &tx, &cancel, &keep);
                        log::info!("search: the index answered \"{query}\" in {} with {} hits ({looked_up:?} to find, {:?} with details)", root.display(), found, t_index.elapsed());
                        let _ = tx.unbounded_send(Msg::Done(Ok(found)));
                        return;
                    }
                    // 2. walking the disk
                    let (pattern, walk): (String, fn(_, _, _) -> _) = match contents {
                        Some(text) => (text, rf_linux::search::search_contents),
                        None => (query, rf_linux::search::search),
                    };
                    let q = rf_linux::search::SearchQuery { root, pattern, include_hidden, max_results: 50_000 };
                    let tx2 = tx.clone();
                    let mut kept = 0usize;
                    let r = walk(&q, &|| cancel.load(Ordering::Relaxed), &mut |hits| {
                        let mut es = Vec::with_capacity(hits.len());
                        let mut ps = Vec::with_capacity(hits.len());
                        for h in hits.into_iter().filter(|h| keep(&h.entry)) {
                            kept += 1;
                            let parent: Arc<std::path::Path> = h.path.parent().unwrap_or(&h.path).into();
                            ps.push(parent);
                            es.push(h.entry);
                        }
                        let _ = tx2.unbounded_send(Msg::Hits(es, ps));
                    });
                    let _ = tx.unbounded_send(Msg::Done(r.map(|_| kept).map_err(|e| e.to_string())));
                })
                .ok();
        } else {
        let spec = (self.filter.clone(), self.sort, self.group, self.sort_then);
        std::thread::Builder::new()
            .name("rf-list".into())
            .spawn(move || {
                let tx2 = tx.clone();
                let mut all: Vec<Entry> = Vec::new();
                let r = match crate::archive_view::split(&path) {
                    // inside an archive: list its entries like a folder
                    // a protected archive asks for its password first (zip lists without one,
                    // but every open/copy would fail later)
                    Some((archive, inner)) => match crate::archive_view::password_gate(&archive) {
                        Some(wrong) => Err(format!("{}{}{}", crate::archive_view::PASSWORD_MARK, wrong as u8, archive.display())),
                        // an archive inside the archive is read from its copy, and asks for its own password when it
                        // has one
                        None => {
                            let (archive, inner) = crate::archive_view::resolved(archive, inner);
                            match crate::archive_view::password_gate(&archive) {
                                Some(wrong) => Err(format!("{}{}{}", crate::archive_view::PASSWORD_MARK, wrong as u8, archive.display())),
                                None => crate::archive_view::list_inside(&archive, &inner)
                                    .map(|es| {
                                        let n = es.len();
                                        all.extend(es.iter().cloned());
                                        let _ = tx2.unbounded_send(Msg::Batch(es));
                                        n
                                    })
                                    .map_err(|e| match crate::archive_view::password_problem(&e) {
                                        Some(wrong) => format!("{}{}{}", crate::archive_view::PASSWORD_MARK, wrong as u8, archive.display()),
                                        None => format!("{e:#}"),
                                    }),
                            }
                        }
                    },
                    None => rf_linux::list_dir(&path, 512, &|| cancel.load(Ordering::Relaxed), &mut |b| {
                        all.extend(b.iter().cloned());
                        let _ = tx2.unbounded_send(Msg::Batch(b));
                    })
                    .map_err(|e| e.to_string()),
                };
                if r.is_ok() && !cancel.load(Ordering::Relaxed) {
                    let _ = tx.unbounded_send(Msg::View(compute_view(&all, &spec.0, spec.1, spec.3, spec.2, None)));
                }
                let _ = tx.unbounded_send(Msg::Done(r.map_err(|e| e.to_string())));
            })
            .ok();
        }

        self._load_task = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut msgs = vec![first];
                while let Ok(m) = rx.try_recv() {
                    msgs.push(m);
                }
                let alive = this.update(cx, |v, cx| v.apply(generation, msgs, cx)).is_ok();
                if !alive {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn apply(&mut self, generation: u64, msgs: Vec<Msg>, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        if self.soft_pending.is_some() {
            self.apply_soft(msgs, cx);
            return;
        }
        let mut done = false;
        let mut view = None;
        for m in msgs {
            match m {
                Msg::View(v) => view = Some(v),
                Msg::Batch(b) => {
                    self.entries.extend(b);
                    self.entries_gen += 1;
                    self.tree.top = self.entries.len();
                }
                Msg::Hits(es, ps) => {
                    self.entries.extend(es);
                    self.entries_gen += 1;
                    self.parents.extend(ps);
                    self.tree.top = self.entries.len();
                }
                Msg::Done(r) => {
                    done = true;
                    self.loading = false;
                    self.apply_adaptive();
                    self.load_ms = Some(self.load_started.elapsed().as_millis());
                    if trace_live() {
                        log::info!("live: listed {} entries in {} ms", self.entries.len(), self.load_started.elapsed().as_millis());
                    }
                    if let Err(e) = r {
                        if let Some(rest) = e.strip_prefix(crate::archive_view::PASSWORD_MARK) {
                            // "<0|1><archive path>": ask the workspace to prompt for it
                            let wrong = rest.starts_with('1');
                            let archive = PathBuf::from(&rest[1..]);
                            self.error = Some(t!("This archive is password protected").to_string());
                            cx.emit(FolderEvent::NeedPassword(archive, wrong));
                        } else if e != "Cancelled" {
                            self.error = Some(e);
                        }
                    }
                }
            }
        }
        if done {
            // the open folders listed meanwhile (F5)
            self.attach_kids();
        }
        // Small folders: keep fully sorted while streaming. Huge folders: append now, sort once at the end.
        if done && self.try_install_view(view) {
            // sorted on the listing thread
        } else if done || self.entries.len() <= 20_000 || self.group != GroupBy::None {
            self.rebuild_visible();
        } else {
            let start = self.visible.len() as u32;
            self.visible.extend(start..self.entries.len() as u32);
        }
        if done {
            self.resort_for_sizes(cx);
            self.apply_reselect(cx);
        }
        cx.notify();
    }

    /// Columns view: selects the first row of `dir` once it is shown.
    pub(crate) fn mark_first_on_arrival(&mut self, dir: PathBuf) {
        self.select_first_in = Some(dir);
    }

    /// ← in the Columns view: up, always selecting the folder left (its column opens again at
    /// the right), whatever "Select the previous folder when going up" says.
    fn up_marking(&mut self, cx: &mut Context<Self>) {
        if let Some(name) = self.location().path().and_then(|p| p.file_name()) {
            self.reselect = Some(name.to_string_lossy().into_owned());
        }
        self.col_inner = true;
        self.up(cx);
    }

    /// The second click of a double click that began in a side column: opens the file picked
    /// there. `true`: the click is used up.
    fn side_double(&mut self, click_count: usize, cx: &mut Context<Self>) -> bool {
        let pick = self.side_pick.take();
        match pick {
            Some((file, at)) if click_count >= 2 && at.elapsed() < std::time::Duration::from_millis(600) => {
                if let Some(f) = file {
                    open_in_background(f, cx);
                }
                true
            }
            _ => false,
        }
    }

    /// A click in a side column of the Columns view, as on macOS: a folder opens with its first
    /// row selected (up the path: the folder left), a file is selected in its folder and a
    /// double click opens it. The list takes the keyboard.
    fn side_click(&mut self, path: PathBuf, is_dir: bool, click_count: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.side_double(click_count, cx) {
            return;
        }
        window.focus(&self.focus, cx);
        let current = self.current_dir();
        if is_dir {
            self.side_pick = Some((None, Instant::now()));
            if current.as_ref() == Some(&path) {
                return;
            }
            let origin = came_from_child(current.as_deref(), Some(&path));
            let up_the_path = origin.is_some();
            if up_the_path {
                self.reselect = origin;
            }
            self.col_inner = true;
            self.navigate(Location::Path(path.clone()), cx);
            if !up_the_path {
                self.mark_first_on_arrival(path);
            }
        } else {
            self.side_pick = Some((Some(path.clone()), Instant::now()));
            if matches!(cx.global::<crate::settings::Settings>().single_click, crate::settings::ClickPref::Always) {
                open_in_background(path, cx);
                return;
            }
            if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
                self.reselect = Some(name.to_string_lossy().into_owned());
                self.col_inner = true;
                self.navigate(Location::Path(dir.to_path_buf()), cx);
            }
        }
    }

    /// A right click in a side column of the Columns view, on `name` or on empty space: that
    /// column's folder becomes the listed one, with the item selected, and its menu opens.
    fn menu_in_column(&mut self, dir: PathBuf, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.side_pick = None;
        self.select_first_in = None;
        self.menu_after_load = Some((dir.clone(), name.is_none(), window.window_handle()));
        let chain = self.col_shown.clone();
        self.reselect = name;
        self.col_carry = self.col_scrolls.get(&dir).map(|h| h.0.borrow().base_handle.offset().y);
        self.col_keep = Some((dir.clone(), chain));
        self.navigate(Location::Path(dir), cx);
    }

    /// Opens the menu a right click in a side column asked for. After the update in hand: the
    /// menu needs the window.
    fn show_pending_menu(&mut self, cx: &mut Context<Self>) {
        let Some((dir, background, window)) = self.menu_after_load.take() else { return };
        // gone somewhere else meanwhile, or the item is no longer there
        if self.location().path() != Some(dir.as_path()) || (!background && self.selected.is_empty()) {
            return;
        }
        if let Some(y) = self.col_carry.take() {
            let list = self.scroll.0.borrow().base_handle.clone();
            list.set_offset(point(list.offset().x, y));
        }
        if background {
            // the folder's own menu acts on the folder
            self.selected.clear();
        }
        let view = cx.entity();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| view.update(cx, |v, cx| v.show_context_menu(background, window, cx)));
        });
    }

    fn apply_reselect(&mut self, cx: &mut Context<Self>) {
        if let Some((names, until)) = self.reselect_many.take() {
            let want: HashSet<&str> = names.iter().map(String::as_str).collect();
            let found: Vec<usize> = self.visible.iter().enumerate().filter(|&(_, &i)| want.contains(&*self.entries[i as usize].name)).map(|(vi, _)| vi).collect();
            if !found.is_empty() {
                self.selected.clear();
                for &vi in &found {
                    self.selected.insert(self.visible[vi]);
                }
                self.cursor = found.first().copied();
                self.anchor = found.first().copied();
                self.scroll.scroll_to_item(self.list_row(found[0]), ScrollStrategy::Center);
                cx.notify();
            }
            // keep waiting for the rest while the watcher catches up
            if found.len() < want.len() && Instant::now() < until {
                self.reselect_many = Some((names, until));
            }
        }
        if let Some(name) = self.reselect.take() {
            if let Some(vi) = self.visible.iter().position(|&i| &*self.entries[i as usize].name == name) {
                self.select_only(vi);
                self.scroll.scroll_to_item(self.list_row(vi), ScrollStrategy::Nearest);
                if std::mem::take(&mut self.rename_after_load) {
                    self.pending_rename = true;
                }
            } else if self.rename_after_load {
                // not there yet (watcher lag) — keep waiting for the next refresh
                self.reselect = Some(name);
            }
        }
        // (a selection that was saved or handed over is never replaced)
        if let Some(dir) = self.select_first_in.take()
            && self.view_mode == ViewMode::Columns
            && self.location().path() == Some(dir.as_path())
            && self.selected.is_empty()
            && !self.visible.is_empty()
        {
            self.select_only(0);
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.show_pending_menu(cx);
    }

    fn apply_soft(&mut self, msgs: Vec<Msg>, cx: &mut Context<Self>) {
        let mut done = false;
        let mut view = None;
        for m in msgs {
            match m {
                Msg::View(v) => view = Some(v),
                Msg::Batch(b) => {
                    if let Some(p) = self.soft_pending.as_mut() {
                        p.extend(b)
                    }
                }
                Msg::Hits(..) => {}
                Msg::Done(Err(e)) if e.contains("not found") => {
                    // The folder we are showing was deleted/renamed away: step up.
                    self.soft_pending = None;
                    if let Some(parent) = self.location().parent() {
                        self.navigate(parent, cx);
                    }
                    return;
                }
                Msg::Done(_) => done = true,
            }
        }
        if !done {
            return;
        }
        let Some(new_entries) = self.soft_pending.take() else { return };
        self.swap_in(new_entries, view, None, cx);
    }

    /// Changed entries read from the disk (the folder watcher): `found` is each changed name
    /// with what is there now (None: gone). The rest of the listing is kept; the sort order is
    /// patched too (no relisting, no sort: a file added to a 100,000-file folder costs a pass).
    fn apply_patch(&mut self, found: Vec<(String, Option<Entry>)>, cx: &mut Context<Self>) {
        fn fold(s: &str) -> std::borrow::Cow<'_, str> {
            if s.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) { s.into() } else { s.to_lowercase().into() }
        }
        if self.git.is_some() {
            self.refresh_git_soon(cx);
        }
        // (Windows names ignore case: a rename that only changes case reports the old spelling)
        let mut gone: HashSet<String> = found.iter().map(|(n, _)| fold(n).into_owned()).collect();
        gone.extend(found.iter().filter_map(|(_, e)| e.as_ref()).map(|e| fold(&e.name).into_owned()));
        // (the current folder's own items; the open folders' are put back after)
        let old_n = self.tree.top;
        let mut remap = vec![u32::MAX; old_n];
        let mut fresh = Vec::with_capacity(old_n + found.len());
        for (i, e) in self.entries[..old_n].iter().enumerate() {
            if gone.contains(fold(&e.name).as_ref()) {
                continue;
            }
            remap[i] = fresh.len() as u32;
            fresh.push(e.clone());
        }
        let kept = fresh.len();
        let mut added = HashSet::new();
        for e in found.into_iter().filter_map(|(_, e)| e) {
            if added.insert(e.name.clone()) {
                fresh.push(e);
            }
        }
        let sorted = match &self.sorted_cache {
            Some((sort, generation, s)) if *sort == (self.sort, self.sort_then) && *generation == self.entries_gen && s.len() == old_n => {
                let mut v: Vec<u32> = s.iter().filter_map(|&i| Some(remap[i as usize]).filter(|&j| j != u32::MAX)).collect();
                for j in kept..fresh.len() {
                    let pos = v.partition_point(|&x| self.sort.compare_then(&self.sort_then, &fresh[x as usize], &fresh[j]) == std::cmp::Ordering::Less);
                    v.insert(pos, j as u32);
                }
                Some(v)
            }
            _ => None,
        };
        self.soft_started = Instant::now();
        self.swap_in(fresh, None, sorted, cx);
    }

    /// Puts a new listing of the same folder in place, keeping the selection, the cursor and a
    /// rename by name. `sorted`: the new entries' sort order when already known.
    fn swap_in(&mut self, new_entries: Vec<Entry>, view: Option<View>, sorted: Option<Vec<u32>>, cx: &mut Context<Self>) {
        let (was_selected, applying) = (self.selected.len(), Instant::now());
        let place = self.place();
        self.entries = new_entries;
        self.entries_gen += 1;
        self.tree.top = self.entries.len();
        self.attach_kids();
        if let Some(s) = sorted {
            self.sorted_cache = Some(((self.sort, self.sort_then), self.entries_gen, Arc::new(s)));
        }
        if !self.try_install_view(view) {
            self.rebuild_visible();
        }
        // measured folder sizes go back into the fresh entries (before the cursor is placed)
        self.resort_for_sizes(cx);
        // the cursor's file renamed or deleted in the background: keep the place, not lose it
        self.restore_place(place);
        if trace_live() {
            log::info!(
                "live: update of {} entries, relisted in {} ms, applied in {} ms; selected {} of {}, cursor {:?}",
                self.entries.len(),
                self.soft_started.elapsed().as_millis(),
                applying.elapsed().as_millis(),
                self.selected.len(),
                was_selected,
                self.cursor
            );
        }
        self.apply_reselect(cx);
        cx.notify();
    }

    fn rebuild_visible(&mut self) {
        let view = {
            let tags = self.tag_snap.clone();
            let group = self.group;
            let key = |i: u32| -> (u32, String) {
                match group {
                    GroupBy::Tag => self.path_of(i).and_then(|p| tags.get(&p).cloned()).unwrap_or((u32::MAX, t!("No tag").into())),
                    _ => (0, self.parent_of(i).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()),
                }
            };
            let extra: Extra = if group.needs_extra() { Some(&key) } else { None };
            match &self.sorted_cache {
                // the same entries in the same order: only the filter or grouping changed
                Some((sort, generation, sorted)) if *sort == (self.sort, self.sort_then) && *generation == self.entries_gen && sorted.len() == self.tree.top => {
                    view_from_sorted(&self.entries[..self.tree.top], sorted.clone(), &self.filter, self.sort, self.sort_then, self.group, extra)
                }
                _ => compute_view(&self.entries[..self.tree.top], &self.filter, self.sort, self.sort_then, self.group, extra),
            }
        };
        self.install_view(view);
    }

    /// Path → (order, name) of the first tag of every tagged item (for grouping by tag).
    fn refresh_tag_snap(&mut self, cx: &App) {
        let store = &cx.global::<crate::tags::Tags>().0;
        let mut map = std::collections::HashMap::new();
        for (order, d) in store.defs.iter().enumerate() {
            for p in store.paths_with(d.id) {
                map.entry(p).or_insert((order as u32, d.name.clone()));
            }
        }
        self.tag_snap = Arc::new(map);
    }

    /// A click on a group's header: the group folds away, or comes back.
    /// The labels of the groups the list is split into now (folded ones too).
    fn group_labels(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter_map(|r| match r {
                Row::Header(label, _) => Some(label.to_string()),
                Row::Item(_) => None,
            })
            .collect()
    }

    /// Whether every group is folded (then "expand all" is what's offered).
    pub(crate) fn all_groups_folded(&self) -> bool {
        let labels = self.group_labels();
        !labels.is_empty() && labels.iter().all(|l| self.collapsed.contains(l))
    }

    /// Ctrl+Shift+G: folds every group, or opens them all when they're all folded. From
    /// rustyfiles 0.9.6.
    pub(crate) fn toggle_all_groups(&mut self, cx: &mut Context<Self>) {
        if self.group == GroupBy::None {
            return;
        }
        if self.all_groups_folded() {
            self.collapsed.clear();
        } else {
            self.collapsed.extend(self.group_labels());
        }
        self.rebuild_visible();
        cx.notify();
    }

    /// A click on a group's heading selects its files (a folded group opens first).
    fn select_group(&mut self, label: &str, cx: &mut Context<Self>) {
        if self.collapsed.remove(label) {
            self.rebuild_visible();
        }
        if let Some((first, last)) = group_span(&self.rows, label) {
            self.select_range(first, last);
            self.anchor = Some(first);
        }
        cx.notify();
    }

    /// The arrow of a group's heading: only it folds the group away, or brings it back.
    fn group_arrow(&self, label: &SharedString, cx: &mut Context<Self>) -> Stateful<Div> {
        let folded = self.collapsed.contains(label.as_ref());
        let key = label.clone();
        div()
            .id("fold-group")
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_group(key.as_ref(), cx);
            }))
            .child(Icon::new(if folded { L::ChevronRight } else { L::ChevronDown }).size(px(12.)))
    }

    fn toggle_group(&mut self, label: &str, cx: &mut Context<Self>) {
        if !self.collapsed.remove(label) {
            self.collapsed.insert(label.to_string());
        }
        self.rebuild_visible();
        cx.notify();
    }

    /// Uses a view computed elsewhere if it still matches the current entries and settings.
    fn try_install_view(&mut self, view: Option<View>) -> bool {
        match view {
            // (a grouping that needs the tag store or the parents was not computed off this thread)
            Some(v) if v.len == self.tree.top && v.spec == (self.filter.clone(), self.sort, self.group, self.sort_then) && !self.group.needs_extra() => {
                self.install_view(v);
                true
            }
            _ => false,
        }
    }

    fn install_view(&mut self, view: View) {
        // (installed only when it matches the current entries: see try_install_view)
        self.sorted_cache = Some(((view.spec.1, view.spec.3), self.entries_gen, view.sorted));
        self.view_gen += 1;
        self.rows = view.rows;
        self.row_of_vi = view.row_of_vi;
        self.visible = view.visible;
        // folded groups: their header stays, their items are not in the list
        if !self.collapsed.is_empty() && !self.rows.is_empty() && matches!(self.view_mode, ViewMode::Details | ViewMode::Grid) {
            let (mut rows, mut row_of_vi, mut visible) = (Vec::with_capacity(self.rows.len()), Vec::new(), Vec::new());
            let mut hide = false;
            for r in std::mem::take(&mut self.rows) {
                match r {
                    Row::Header(label, n) => {
                        hide = self.collapsed.contains(label.as_ref());
                        rows.push(Row::Header(label, n));
                    }
                    Row::Item(vi) if !hide => {
                        row_of_vi.push(rows.len());
                        rows.push(Row::Item(visible.len()));
                        visible.push(self.visible[vi]);
                    }
                    Row::Item(_) => {}
                }
            }
            (self.rows, self.row_of_vi, self.visible) = (rows, row_of_vi, visible);
        }
        // the open folders' items under their rows
        self.splice_kids();
        // Never act on items the user can't see (filtered out / hidden).
        if !self.selected.is_empty() {
            let vis: HashSet<u32> = self.visible.iter().copied().collect();
            self.selected.retain(|e| vis.contains(e));
        }
        if let Some(c) = self.cursor {
            if c >= self.visible.len() {
                self.cursor = None;
            }
        }
    }

    pub fn set_group(&mut self, g: GroupBy, cx: &mut Context<Self>) {
        self.group = g;
        self.collapsed.clear();
        if g == GroupBy::Tag {
            self.refresh_tag_snap(cx);
        }
        self.rebuild_visible();
        self.remember_layout(cx);
        cx.notify();
    }

    fn layout_now(&self) -> crate::layouts::FolderLayout {
        crate::layouts::FolderLayout {
            view: match self.view_mode {
                ViewMode::Details => 0,
                ViewMode::Grid => match self.grid_style {
                    GridStyle::Tiles => 1,
                    GridStyle::Cards => 3,
                    GridStyle::List => 4,
                    GridStyle::Photos => 5,
                },
                ViewMode::Columns => 2,
            },
            sort: self.sort.key,
            desc: self.sort.dir == SortDir::Desc,
            dirs_first: self.sort.dirs_first,
            files_first: self.sort.files_first,
            row_size: self.row_size,
            grid_size: self.grid_size,
            group: self.group.index(),
            then: self.sort_then,
        }
    }

    /// "Make this the default for all folders": the folder's view, sort and grouping become the
    /// Settings defaults (folders with their own remembered layout keep it).
    pub fn make_layout_default(&mut self, cx: &mut Context<Self>) {
        use crate::settings::DefaultView;
        let l = self.layout_now();
        let group = GroupBy::ALL[GroupBy::from_index(l.group).index() as usize].1.to_string();
        crate::settings::update(cx, move |s| {
            s.default_view = match l.view {
                1 | 3 | 4 | 5 => DefaultView::Grid,
                2 => DefaultView::Columns,
                _ => DefaultView::Details,
            };
            s.default_sort = l.sort;
            s.default_sort_desc = l.desc;
            s.folders_first = l.dirs_first;
            s.files_first = l.files_first;
            s.default_group = group;
        });
    }

    /// Per-folder memory: the user changed the view, sort or grouping of this folder.
    fn remember_layout(&mut self, cx: &mut Context<Self>) {
        self.adaptive_pending = false;
        if cx.global::<crate::settings::Settings>().sync_layout {
            return;
        }
        if let Location::Path(p) = self.location().clone() {
            let l = self.layout_now();
            crate::layouts::set(&p, l, cx);
        }
    }

    /// On entering a folder: its remembered layout, else the defaults from Settings (and the
    /// adaptive choice once the listing is in). With "sync layout" on the tab keeps its own.
    fn apply_folder_layout(&mut self, cx: &mut Context<Self>) {
        let s = cx.global::<crate::settings::Settings>().clone();
        if s.sync_layout {
            return;
        }
        let Location::Path(p) = self.location().clone() else { return };
        let (l, adaptive) = match crate::layouts::get(&p, cx) {
            Some(l) => (l, false),
            // Adaptive, like Explorer's folder types: Pictures and Videos as a grid, Downloads
            // newest first in date groups (the rest is decided once the folder is listed)
            None if s.default_view == crate::settings::DefaultView::Adaptive && known_kind(&p).is_some() => {
                let grid = known_kind(&p) != Some(KnownKind::Downloads);
                (
                    crate::layouts::FolderLayout {
                        view: if grid { 1 } else { 0 },
                        sort: if grid { s.default_sort } else { rf_core::SortKey::Modified },
                        desc: if grid { s.default_sort_desc } else { true },
                        dirs_first: s.folders_first,
                        files_first: !s.folders_first && s.files_first,
                        row_size: DEFAULT_ROW_SIZE,
                        grid_size: DEFAULT_GRID_SIZE,
                        group: if grid { crate::settings_view::group_ix(&s.default_group) as u8 } else { 3 },
                        then: SortThen::NONE,
                    },
                    false,
                )
            }
            None => (
                crate::layouts::FolderLayout {
                    view: match s.default_view {
                        crate::settings::DefaultView::Grid => 1,
                        crate::settings::DefaultView::Columns => 2,
                        _ => 0,
                    },
                    sort: s.default_sort,
                    desc: s.default_sort_desc,
                    dirs_first: s.folders_first,
                    files_first: !s.folders_first && s.files_first,
                    row_size: DEFAULT_ROW_SIZE,
                    grid_size: DEFAULT_GRID_SIZE,
                    group: crate::settings_view::group_ix(&s.default_group) as u8,
                    then: SortThen::NONE,
                },
                s.default_view == crate::settings::DefaultView::Adaptive,
            ),
        };
        self.view_mode = match l.view {
            1 | 3 | 4 | 5 => ViewMode::Grid,
            2 => ViewMode::Columns,
            _ => ViewMode::Details,
        };
        self.grid_style = match l.view {
            3 => GridStyle::Cards,
            4 => GridStyle::List,
            5 => GridStyle::Photos,
            _ => GridStyle::Tiles,
        };
        self.sort = SortSpec { key: l.sort, dir: if l.desc { SortDir::Desc } else { SortDir::Asc }, dirs_first: l.dirs_first, files_first: l.files_first };
        // (cleaned on reading: a repeat, the first key itself or keys past the limit are dropped)
        self.sort_then = SortThen::from_list(l.sort, &l.then.to_list());
        self.row_size = l.row_size.min(ROW_SIZES.len() as u8 - 1);
        self.grid_size = l.grid_size.min(GRID_SIZES.len() as u8 - 1);
        self.group = GroupBy::from_index(l.group);
        self.photo_group = false;
        self.collapsed.clear();
        if self.group == GroupBy::Tag {
            self.refresh_tag_snap(cx);
        }
        self.adaptive_pending = adaptive;
    }
}

/// Known folders with a layout of their own in adaptive mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KnownKind {
    Pictures,
    Downloads,
}

/// Pictures and Videos (and folders inside them), or Downloads itself.
fn known_kind(p: &std::path::Path) -> Option<KnownKind> {
    use rf_linux::known::KnownFolder;
    static PATHS: std::sync::OnceLock<Vec<(std::path::PathBuf, KnownKind)>> = std::sync::OnceLock::new();
    let paths = PATHS.get_or_init(|| {
        [(KnownFolder::Pictures, KnownKind::Pictures), (KnownFolder::Videos, KnownKind::Pictures), (KnownFolder::Downloads, KnownKind::Downloads)]
            .into_iter()
            .filter_map(|(k, kind)| k.path().map(|p| (p, kind)))
            .collect()
    });
    // Linux: paths are case-sensitive and '/'-separated; compare them part by part
    return paths.iter().find_map(|(root, kind)| match kind {
        KnownKind::Downloads => (p == root.as_path()).then_some(*kind),
        KnownKind::Pictures => p.starts_with(root).then_some(*kind),
    });
    #[allow(unreachable_code)]
    let lower = |q: &std::path::Path| q.to_string_lossy().to_lowercase();
    let here = lower(p);
    paths.iter().find_map(|(root, kind)| {
        let r = lower(root);
        match kind {
            KnownKind::Downloads => (here == r).then_some(*kind),
            KnownKind::Pictures => (here == r || here.starts_with(&format!("{r}\\"))).then_some(*kind),
        }
    })
}

impl FolderView {
    /// Adaptive layout: a folder of mostly pictures and videos opens as a grid.
    fn apply_adaptive(&mut self) {
        if !self.adaptive_pending {
            return;
        }
        self.adaptive_pending = false;
        let files: Vec<&Entry> = self.entries.iter().filter(|e| !e.is_dir()).collect();
        let media = files
            .iter()
            .filter(|e| matches!(icons::category(e), icons::Category::Image | icons::Category::Video))
            .count();
        if files.len() >= 4 && media * 2 >= files.len() {
            self.view_mode = ViewMode::Grid;
            self.grid_style = GridStyle::Tiles;
        }
    }

    fn grouped(&self) -> bool {
        self.view_mode == ViewMode::Details && !self.rows.is_empty()
    }

    /// The Grid with group headers (`GridUnit`).
    fn grid_grouped(&self) -> bool {
        self.view_mode == ViewMode::Grid && !self.rows.is_empty()
    }

    /// The Photos layout is on (`photos.rs`).
    fn photos(&self) -> bool {
        self.view_mode == ViewMode::Grid && self.grid_style == GridStyle::Photos
    }

    /// The row height Photos aims for, from the Size slider: 1.4 times the Grid's tile width at that size (124 px tiles: 174 px rows).
    fn photo_target_h(&self) -> f32 {
        (GRID_SIZES[self.grid_size as usize].0 * 1.4).round()
    }

    /// The Photos layout for the width the list has now, made again when what it comes from changed (the listing, the width, the size,
    /// or a picture whose shape became known).
    fn photo_layout_now(&mut self) -> std::rc::Rc<photos::Layout> {
        let width = (f32::from(self.content_width) - 12.).max(1.);
        let target = self.photo_target_h();
        let key: PhotoKey = (self.view_gen, self.rows.len(), self.visible.len(), width as i32, target as i32, self.photo_aspect_gen);
        if let Some((k, l)) = &self.photo_layout
            && *k == key
        {
            return l.clone();
        }
        let sections = photos::sections(&self.rows, self.visible.len());
        let (entries, visible, aspects) = (&self.entries, &self.visible, &self.photo_aspects);
        let is_pic = |vi: usize| is_photo(&entries[visible[vi] as usize]);
        let aspect = |vi: usize| aspects.get(&entries[visible[vi] as usize].name).copied().unwrap_or(1.);
        let l = std::rc::Rc::new(photos::layout(&sections, self.visible.len(), is_pic, aspect, width.floor(), target));
        self.photo_layout = Some((key, l.clone()));
        l
    }

    /// A picture's shape became known (its thumbnail came): the layout is made again when it differs from the one it was made with.
    fn note_photo_aspect(&mut self, ei: u32, aspect: f32) {
        let name = self.entries[ei as usize].name.clone();
        if self.photo_aspects.get(&name).is_none_or(|a| (a / aspect - 1.).abs() > 0.01) {
            self.photo_aspects.insert(name, aspect);
            self.photo_aspect_gen += 1;
        }
    }

    /// Up from the cursor would leave the items (onto the ".." row): the cursor is on the first row of items.
    fn cursor_on_first_row(&mut self) -> bool {
        let Some(c) = self.cursor else { return false };
        if self.photos() {
            return self.photo_layout_now().vertical(c, false) == c;
        }
        (c as isize) < self.row_step().max(1)
    }

    /// Slices per row of tiles in the grouped Grid, and a slice's height (a group header's).
    fn grid_slices(&self) -> (usize, Pixels) {
        let rh = f32::from(self.grid_row_h());
        let m = (rh / 30.).round().max(2.) as usize;
        (m, px(rh / m as f32))
    }

    /// The grouped Grid's lines, made again when what they come from changed.
    fn grid_units_now(&mut self) -> std::rc::Rc<(Vec<GridUnit>, Vec<usize>)> {
        let key = (self.rows.len(), self.visible.len(), self.grid_cols.max(1), self.grid_slices().0);
        if key != self.grid_units_for || self.grid_units.0.is_empty() {
            self.grid_units = std::rc::Rc::new(grid_units(&self.rows, key.2, key.3));
            self.grid_units_for = key;
        }
        self.grid_units.clone()
    }

    /// The list line to scroll to for visible index `vi`: in the grouped Grid the first or the
    /// last slice of its row of tiles, whichever brings the whole row into view.
    fn grid_line_of(&mut self, vi: usize) -> usize {
        if self.photos() {
            let layout = self.photo_layout_now();
            let Some(line) = layout.line_of.get(vi).and_then(|&li| layout.lines.get(li)) else { return 0 };
            let top = (-f32::from(self.scroll.0.borrow().base_handle.offset().y) / photos::UNIT).max(0.) as usize;
            return if line.first < top { line.first } else { line.first + line.units - 1 };
        }
        if !self.grid_grouped() {
            return vi / self.grid_cols.max(1);
        }
        let units = self.grid_units_now();
        let first = units.1.get(vi).copied().unwrap_or(0);
        let (m, unit) = self.grid_slices();
        let top = (-f32::from(self.scroll.0.borrow().base_handle.offset().y) / f32::from(unit)).max(0.) as usize;
        if first < top { first } else { first + m - 1 }
    }

    /// Up or down one row of tiles in the grouped Grid: the same column of the next (previous)
    /// row, across a group header, or that row's last tile when it is shorter.
    fn grid_vertical(&mut self, vi: usize, down: bool) -> usize {
        let units = self.grid_units_now();
        let m = self.grid_slices().0;
        let Some(&first) = units.1.get(vi) else { return vi };
        let GridUnit::Tiles { start, .. } = units.0[first] else { return vi };
        let col = vi - start;
        let mut u = first as isize;
        loop {
            u += if down { m as isize } else { -1 };
            match usize::try_from(u).ok().and_then(|u| units.0.get(u)) {
                None => return vi,
                Some(GridUnit::Header(..)) => {
                    if down {
                        u -= m as isize - 1;
                    }
                }
                Some(GridUnit::Tiles { start, len, .. }) => return start + col.min(len - 1),
            }
        }
    }

    /// Details-list row for a visible index (accounts for group headers).
    fn list_row(&self, vi: usize) -> usize {
        if self.grouped() { self.row_of_vi.get(vi).copied().unwrap_or(vi) } else { vi }
    }

    pub fn set_query(&mut self, q: String, cx: &mut Context<Self>) {
        if self.filter.query != q {
            self.filter.query = q;
            self.rebuild_visible();
            cx.notify();
        }
    }

    pub fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        let v = !self.filter.show_hidden;
        crate::settings::update(cx, |s| s.show_hidden = v);
    }

    pub fn set_sort_spec(&mut self, spec: SortSpec, cx: &mut Context<Self>) {
        // the menu's "Sort by" another column sets one key; its direction and folders-first keep
        // the further keys
        if spec.key != self.sort.key {
            self.sort_then = SortThen::NONE;
        }
        self.sort = spec;
        self.rebuild_visible();
        self.remember_layout(cx);
        cx.notify();
    }

    /// A plain click on a column header: that column alone (the second click on it flips it).
    pub fn set_sort(&mut self, key: SortKey, cx: &mut Context<Self>) {
        self.sort = self.sort.toggled(key);
        self.sort_then = SortThen::NONE;
        self.rebuild_visible();
        self.remember_layout(cx);
        cx.notify();
    }

    /// Shift+click on a column header: sorts by several columns. A column not sorting yet becomes
    /// the next key, one that sorts flips its direction (see `SortSpec::shift_toggled`).
    pub fn set_sort_added(&mut self, key: SortKey, cx: &mut Context<Self>) {
        (self.sort, self.sort_then) = self.sort.shift_toggled(self.sort_then, key);
        self.rebuild_visible();
        self.remember_layout(cx);
        cx.notify();
    }

    /// The arrow of a sorting header, and the key's number (1, 2, 3) beside it once more than
    /// one column sorts.
    fn sort_mark(&self, place: (usize, SortDir), p: &Palette) -> Div {
        let arrow = if place.1 == SortDir::Asc { L::ChevronUp } else { L::ChevronDown };
        h_flex()
            .flex_shrink_0()
            .items_center()
            .child(Icon::new(arrow).size(px(12.)).flex_shrink_0().text_color(p.text_secondary))
            .when(!self.sort_then.is_empty(), |d| d.child(div().text_size(px(10.)).text_color(p.text_secondary).child(format!("{}", place.0 + 1))))
    }

    // ---------- selection ----------

    pub(crate) fn select_only(&mut self, vi: usize) {
        self.selected.clear();
        if let Some(&ei) = self.visible.get(vi) {
            self.selected.insert(ei);
            self.cursor = Some(vi);
            self.anchor = Some(vi);
        }
    }

    fn select_range(&mut self, from: usize, to: usize) {
        self.selected.clear();
        self.add_range(from, to);
    }

    /// Adds `visible[from..=to]` (either way round) to the selection; the cursor goes to `to`.
    /// Ctrl+Shift and a click: a second run of items beside the first, as in File Explorer.
    fn add_range(&mut self, from: usize, to: usize) {
        let (a, b) = if from <= to { (from, to) } else { (to, from) };
        for vi in a..=b.min(self.visible.len().saturating_sub(1)) {
            self.selected.insert(self.visible[vi]);
        }
        self.cursor = Some(to);
    }

    /// The shown items of the selected items' types become the selection: the same extensions
    /// (in any case), and the folders when a folder is selected. With nothing selected, the
    /// cursor's item counts.
    pub(crate) fn select_same_type(&mut self, cx: &mut Context<Self>) {
        let key = |e: &Entry| same_type_key(&e.name, e.is_dir());
        let mut from: Vec<u32> = self.selected.iter().copied().collect();
        if from.is_empty() {
            from.extend(self.cursor_entry());
        }
        let kinds: HashSet<Option<String>> = from.iter().filter_map(|&i| self.entries.get(i as usize)).map(key).collect();
        if kinds.is_empty() {
            return;
        }
        self.selected = self.visible.iter().copied().filter(|&i| self.entries.get(i as usize).is_some_and(|e| kinds.contains(&key(e)))).collect();
        cx.notify();
    }

    /// Where a step of `delta` from the keyboard cursor lands (`None`: an empty list).
    fn cursor_step(&mut self, delta: isize) -> Option<usize> {
        if self.visible.is_empty() {
            return None;
        }
        let last = self.visible.len() as isize - 1;
        Some(match self.cursor {
            None => {
                if delta >= 0 {
                    0
                } else {
                    last
                }
            }
            // Photos: a step down or up goes to the picture under or over, the others by the order the items are drawn in
            Some(c) if self.photos() => {
                let layout = self.photo_layout_now();
                match layout.pos_of.get(c).copied().filter(|&p| p != usize::MAX) {
                    None => c as isize,
                    Some(_) if delta.unsigned_abs() == PHOTO_ROW_STEP as usize => layout.vertical(c, delta > 0) as isize,
                    Some(pos) => layout.order[(pos as isize + delta).clamp(0, layout.order.len() as isize - 1) as usize] as isize,
                }
            }
            // (in the grouped Grid a step of a row's width is a step to the row below or above,
            // across group headers)
            Some(c) if self.grid_grouped() && self.grid_cols > 1 && delta.unsigned_abs() == self.grid_cols => self.grid_vertical(c, delta > 0) as isize,
            Some(c) => (c as isize + delta).clamp(0, last),
        } as usize)
    }

    /// Scrolls the list so the item `vi` is in view.
    fn reveal_item(&mut self, vi: usize) {
        if self.list_rows > 0 {
            self.reveal_list_column(vi);
        } else {
            let row = if self.view_mode == ViewMode::Grid { self.grid_line_of(vi) } else { self.list_row(vi) };
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    fn move_cursor(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        let Some(next) = self.cursor_step(delta) else { return };
        if extend {
            let anchor = self.anchor.unwrap_or(next);
            self.anchor = Some(anchor);
            self.select_range(anchor, next);
        } else {
            self.select_only(next);
        }
        self.reveal_item(next);
        cx.notify();
    }

    /// Moves the keyboard cursor without touching the marks (Total Commander's keys).
    fn move_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(next) = self.cursor_step(delta) else { return };
        self.cursor = Some(next);
        self.anchor = Some(next);
        self.reveal_item(next);
        cx.notify();
    }

    /// A move of the keyboard by an arrow, Page or Home / End key. In Total Commander's keys (Settings → `tc_keys`) it moves the
    /// cursor only and the marks stay (they are what Insert, Space and * made); otherwise the selection follows the keyboard.
    fn key_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.tc_on && self.view_mode != ViewMode::Columns {
            self.move_focus(delta, cx);
        } else {
            self.move_cursor(delta, false, cx);
        }
    }

    /// Space in Total Commander's keys: the item under the cursor is marked, or unmarked, and the cursor stays (a list just opened:
    /// the first item). False when the key is not ours: a rename, an empty list.
    pub(crate) fn tc_space(&mut self, cx: &mut Context<Self>) -> bool {
        if self.renaming.is_some() {
            return false;
        }
        let Some(vi) = space_target(self.cursor, self.visible.len()) else { return false };
        toggle_mark(&mut self.selected, self.visible[vi]);
        self.cursor = Some(vi);
        self.anchor = Some(vi);
        self.reveal_item(vi);
        cx.notify();
        true
    }

    /// * in Total Commander's keys: every item marked when one is not, else every mark taken off. The cursor stays where it is.
    pub(crate) fn tc_mark_all(&mut self, cx: &mut Context<Self>) -> bool {
        if self.renaming.is_some() || self.visible.is_empty() {
            return false;
        }
        toggle_all(&self.visible, &mut self.selected);
        cx.notify();
        true
    }

    /// Insert in Total Commander's keys: the item under the keyboard cursor is marked, or unmarked, and the others stay as they
    /// are; then the cursor goes to the next item ([`insert_step`]).
    pub(crate) fn mark_and_step(&mut self, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            return;
        }
        let Some((mark, next)) = insert_step(self.cursor, self.visible.len()) else { return };
        if let Some(&ei) = mark.and_then(|vi| self.visible.get(vi)) {
            toggle_mark(&mut self.selected, ei);
        }
        self.cursor = Some(next);
        self.anchor = Some(next);
        self.reveal_item(next);
        cx.notify();
    }

    /// Items a command acts on: the marked ones, else (Total Commander's keys) the one under the cursor. Entry numbers, in order.
    fn acted_on(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.selected.iter().copied().collect();
        if v.is_empty() && self.tc_on {
            v.extend(self.cursor.and_then(|c| self.visible.get(c)).copied());
        }
        v.sort_unstable();
        v
    }

    fn grid_tile_w(&self) -> Pixels {
        match self.grid_style {
            GridStyle::Tiles => px(GRID_SIZES[self.grid_size as usize].0),
            GridStyle::Cards => px(300.),
            GridStyle::List => px(240.),
            // (what is not a picture is drawn as the Grid's smallest tile)
            GridStyle::Photos => px(photos::OTHER_W),
        }
    }
    fn grid_row_h(&self) -> Pixels {
        match self.grid_style {
            GridStyle::Tiles => px(GRID_SIZES[self.grid_size as usize].1 + if crate::settings::tile_size_line() { TILE_SIZE_LINE } else { 0. }),
            GridStyle::Cards => px(84.),
            GridStyle::List => px(32.),
            GridStyle::Photos => px(photos::OTHER_PITCH),
        }
    }
    fn grid_thumb_px(&self) -> u32 {
        match self.grid_style {
            GridStyle::Tiles => GRID_SIZES[self.grid_size as usize].2,
            GridStyle::Cards => 96,
            GridStyle::List => 32,
            // (a picture's own thumbnail is asked for at its row's size, `render_photo_units`; this is for the tiles of the others)
            GridStyle::Photos => GRID_SIZES[0].2,
        }
    }

    pub fn row_h(&self) -> Pixels {
        px(ROW_SIZES[(self.row_size as usize).min(ROW_SIZES.len() - 1)])
    }

    /// The "Size" slider's position for the current layout (`None`: it has no sizes).
    pub fn layout_size(&self) -> Option<u8> {
        match (self.view_mode, self.grid_style) {
            (ViewMode::Details, _) => Some(self.row_size),
            (ViewMode::Grid, GridStyle::Tiles | GridStyle::Photos) => Some(self.grid_size),
            _ => None,
        }
    }

    pub fn set_layout_size(&mut self, n: u8, cx: &mut Context<Self>) {
        match (self.view_mode, self.grid_style) {
            (ViewMode::Details, _) => self.row_size = n.min(ROW_SIZES.len() as u8 - 1),
            (ViewMode::Grid, GridStyle::Tiles | GridStyle::Photos) => self.grid_size = n.min(GRID_SIZES.len() as u8 - 1),
            _ => return,
        }
        self.remember_layout(cx);
        cx.notify();
    }

    pub fn zoom(&mut self, delta: i32, cx: &mut Context<Self>) {
        // (Photos has the sizes of the Grid's tiles and stays Photos while they change)
        if self.view_mode != ViewMode::Grid || !matches!(self.grid_style, GridStyle::Tiles | GridStyle::Photos) {
            self.set_view_mode(ViewMode::Grid, cx);
            return;
        }
        let n = (self.grid_size as i32 + delta).clamp(0, GRID_SIZES.len() as i32 - 1) as u8;
        if n != self.grid_size {
            self.grid_size = n;
            self.remember_layout(cx);
            cx.notify();
        }
    }

    fn row_step(&self) -> isize {
        if self.photos() {
            // (rows of pictures hold any number of them: a step down is told from a step of items by this size, see `cursor_step`)
            PHOTO_ROW_STEP
        } else if self.view_mode == ViewMode::Grid && self.list_rows == 0 {
            self.grid_cols.max(1) as isize
        } else {
            1
        }
    }

    /// A step sideways: an item in the grid, a column in the List filled column by column.
    fn side_step(&self) -> isize {
        if self.list_rows > 0 { self.list_rows as isize } else { 1 }
    }

    /// Whether the folder shows the List layout filled column by column (Layout → "Fill the
    /// List column by column"). From rustyfiles 0.9.5.
    fn column_list(&self, cx: &App) -> bool {
        self.view_mode == ViewMode::Grid && self.grid_style == GridStyle::List && !self.grid_grouped() && cx.global::<crate::settings::Settings>().list_columns_first
    }

    /// The List filled column by column, as Explorer's: each column as many rows as the view is
    /// tall, the columns side by side and scrolled sideways (the wheel too). Only the columns in
    /// view are built. `before`: the rows per column of the last frame (the view's height is
    /// known from the frame before: a change draws once more).
    fn render_column_list(&mut self, before: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let count = self.visible.len();
        let base = self.scroll.0.borrow().base_handle.clone();
        let view = base.bounds();
        let (row_h, tile_w) = (self.grid_row_h(), self.grid_tile_w());
        let cw = f32::from(tile_w + GRID_GAP);
        let view_h = if view.size.height > px(1.) { f32::from(view.size.height) } else { 480. };
        let rows = (((view_h - LIST_PAD_TOP * 2.) / f32::from(row_h)).floor() as usize).max(1);
        self.list_rows = rows;
        self.grid_cols = 1;
        if rows != before || view.size.height <= px(1.) {
            window.request_animation_frame();
        }
        let cols = count.div_ceil(rows);
        let off = -f32::from(base.offset().x);
        let width = if view.size.width > px(1.) { f32::from(view.size.width) } else { f32::from(self.content_width) };
        let first = (((off - LIST_PAD_LEFT) / cw).floor().max(0.) as usize).min(cols);
        let last = (((off + width) / cw).ceil() as usize + 1).min(cols);
        let g = GridCellCtx {
            p: Palette::for_window(window),
            tile_w,
            row_h,
            thumb_px: self.grid_thumb_px(),
            style: GridStyle::List,
            visual_px: px(20.),
            show_ext: cx.global::<crate::settings::Settings>().show_extensions,
            compare_marks: self.compare_marks(cx),
        };
        let mut columns = Vec::with_capacity(last.saturating_sub(first));
        for c in first..last {
            let mut col = v_flex().absolute().top(px(LIST_PAD_TOP)).left(px(LIST_PAD_LEFT + c as f32 * cw)).w(tile_w);
            for vi in c * rows..((c + 1) * rows).min(count) {
                if let Some(cell) = self.grid_cell(vi, &g, cx) {
                    col = col.child(div().h(row_h).child(cell));
                }
            }
            columns.push(col);
        }
        div()
            .id("list-columns")
            .flex_1()
            .min_h_0()
            .overflow_x_scroll()
            .track_scroll(&base)
            // the wheel's turn up and down moves the columns sideways, as in Explorer's List
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, window, cx| {
                let d = ev.delta.pixel_delta(window.line_height());
                if d.x.abs() > px(0.5) || d.y.abs() < px(0.5) {
                    return;
                }
                let base = this.scroll.0.borrow().base_handle.clone();
                let most = base.max_offset().x;
                let mut o = base.offset();
                o.x = (o.x + d.y).clamp(-most, px(0.));
                base.set_offset(o);
                cx.stop_propagation();
                cx.notify();
            }))
            .child(div().relative().h_full().w(px(LIST_PAD_LEFT * 2. + cols as f32 * cw)).children(columns))
            .into_any_element()
    }

    /// Scrolls the List filled column by column so the column of visible index `vi` is in view.
    fn reveal_list_column(&mut self, vi: usize) {
        let rows = self.list_rows.max(1);
        let base = self.scroll.0.borrow().base_handle.clone();
        let width = f32::from(base.bounds().size.width);
        let cw = f32::from(self.grid_tile_w() + GRID_GAP);
        let left = LIST_PAD_LEFT + (vi / rows) as f32 * cw;
        let right = left + cw + LIST_PAD_LEFT;
        let mut o = base.offset();
        let off = -f32::from(o.x);
        if left - LIST_PAD_LEFT < off {
            o.x = px(-(left - LIST_PAD_LEFT).max(0.));
        } else if width > 1. && right > off + width {
            o.x = px(-(right - width));
        } else {
            return;
        }
        base.set_offset(o);
    }

    pub fn set_view_mode(&mut self, m: ViewMode, cx: &mut Context<Self>) {
        self.set_layout(m, GridStyle::Tiles, cx)
    }

    /// View + grid look (Cards and List are grid styles).
    pub fn set_layout(&mut self, m: ViewMode, style: GridStyle, cx: &mut Context<Self>) {
        let style = if m == ViewMode::Grid { style } else { self.grid_style };
        if self.view_mode != m || self.grid_style != style {
            let was_photos = self.photos();
            self.view_mode = m;
            self.grid_style = style;
            // Photos groups by month (the headers are its months); what it put on it takes off again on leaving, one the user chose stays
            if self.photos() && self.group == GroupBy::None {
                self.group = GroupBy::Month;
                self.photo_group = true;
                self.rebuild_visible();
            } else if was_photos && !self.photos() && std::mem::take(&mut self.photo_group) && self.group == GroupBy::Month {
                self.group = GroupBy::None;
                self.rebuild_visible();
            }
            // (folding is the details list's and the grid's: every item is back in Columns)
            if !self.collapsed.is_empty() && m == ViewMode::Columns {
                self.collapsed.clear();
                self.rebuild_visible();
            }
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            self.remember_layout(cx);
            cx.notify();
        }
    }

    /// A group's header line of the grouped Grid (and of Photos), `height` high; a click selects the group, its arrow folds it.
    fn grid_header(&self, label: &SharedString, n: usize, row: usize, height: Pixels, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let key = label.to_string();
        h_flex()
            .id(("ggrp", row))
            .w_full()
            .h(height)
            .px_2()
            .gap_2()
            .items_end()
            .pb_1()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text_secondary)
            .cursor_pointer()
            .hover(|s| s.text_color(p.text))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| this.select_group(&key, cx)))
            .child(self.group_arrow(label, cx))
            .child(crate::i18n::td(label))
            .child(div().text_color(p.text_tertiary).child(format!("{n}")))
            .child(div().flex_1().mb(px(6.)).h(px(1.)).bg(p.divider))
            .into_any_element()
    }

    /// The Photos layout's list lines (units, see `photos.rs`): the first unit asked for of a header or a row draws it whole, moved up
    /// by the units above it, and the rest of its units only keep its height (as the grouped Grid's slices do).
    fn render_photo_units(&mut self, range: std::ops::Range<usize>, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let layout = self.photo_layout_now();
        let p = Palette::for_window(window);
        let scale = window.scale_factor();
        let unit = px(photos::UNIT);
        let small = GRID_SIZES[0].2;
        let mut g = GridCellCtx {
            p,
            tile_w: px(photos::OTHER_W),
            row_h: px(photos::OTHER_PITCH),
            thumb_px: small,
            style: GridStyle::Tiles,
            visual_px: px(small as f32 * 0.75),
            show_ext: cx.global::<crate::settings::Settings>().show_extensions,
            compare_marks: self.compare_marks(cx),
        };
        let mut out = Vec::with_capacity(range.len());
        let mut drawn = None;
        for u in range {
            if u >= layout.total {
                break;
            }
            let li = layout.line_at(u);
            let line = &layout.lines[li];
            if drawn == Some(li) {
                out.push(div().w_full().h(unit).into_any_element());
                continue;
            }
            drawn = Some(li);
            let above = unit * (u - line.first) as f32;
            let whole: AnyElement = match &line.kind {
                photos::LineKind::Header(label, n) => self.grid_header(label, *n, li, unit * line.units as f32, &p, cx),
                photos::LineKind::Pics { items, height } => {
                    let mut r = div().relative().w_full().h(unit * line.units as f32);
                    for &(vi, x, w) in items {
                        // the thumbnail is asked for in steps of 64 px of the cell's long side, so a row that grows or shrinks a little
                        // as shapes become known does not ask for every picture again
                        let long = ((w.max(*height) * scale / 64.).ceil().max(1.) * 64.).min(1024.);
                        (g.tile_w, g.row_h, g.style, g.thumb_px) = (px(w), px(*height + 4.), GridStyle::Photos, long as u32);
                        if let Some(cell) = self.grid_cell(vi, &g, cx) {
                            r = r.child(div().absolute().left(px(x)).top_0().child(cell));
                        }
                    }
                    r.into_any_element()
                }
                photos::LineKind::Others { items } => {
                    let mut r = div().relative().w_full().h(unit * line.units as f32);
                    for &(vi, x) in items {
                        (g.tile_w, g.row_h, g.style, g.thumb_px) = (px(photos::OTHER_W), px(photos::OTHER_PITCH), GridStyle::Tiles, small);
                        if let Some(cell) = self.grid_cell(vi, &g, cx) {
                            r = r.child(div().absolute().left(px(x)).top_0().child(cell));
                        }
                    }
                    r.into_any_element()
                }
            };
            out.push(div().w_full().h(unit).child(div().relative().top(-above).w_full().child(whole)).into_any_element());
        }
        out
    }

    fn render_grid_rows(&mut self, range: std::ops::Range<usize>, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = Palette::for_window(window);
        let cols = self.grid_cols.max(1);
        let (tile_w, row_h, thumb_px) = (self.grid_tile_w(), self.grid_row_h(), self.grid_thumb_px());
        let style = self.grid_style;
        let visual_px = match style {
            GridStyle::Tiles | GridStyle::Photos => px(thumb_px as f32 * 0.75),
            GridStyle::Cards => px(60.),
            GridStyle::List => px(20.),
        };
        let show_ext = cx.global::<crate::settings::Settings>().show_extensions;
        let mut out = Vec::with_capacity(range.len());
        let units = self.grid_grouped().then(|| self.grid_units_now());
        let (_, slice_h) = self.grid_slices();
        let compare_marks = self.compare_marks(cx);
        let g = GridCellCtx { p, tile_w, row_h, thumb_px, style, visual_px, show_ext, compare_marks };
        for row in range {
            // (start, how many, the slice of the row) in the grouped Grid; a whole row otherwise
            let (start, len, part) = match units.as_ref().map(|u| u.0.get(row).cloned()) {
                None => (row * cols, cols, None),
                Some(Some(GridUnit::Tiles { start, len, part })) => (start, len, Some(part)),
                Some(Some(GridUnit::Header(label, n))) => {
                    out.push(self.grid_header(&label, n, row, slice_h, &p, cx));
                    continue;
                }
                Some(None) => break,
            };
            let mut r = h_flex().w_full().h(self.grid_row_h()).gap(GRID_GAP).items_start();
            for c in 0..len {
                let vi = start + c;
                let Some(cell) = self.grid_cell(vi, &g, cx) else { break };
                r = r.child(cell);
            }
            match part {
                None => out.push(r.into_any_element()),
                // one slice of the row: the row drawn whole, moved up by the slices above this
                // one and cut to this slice
                Some(part) => out.push(
                    div()
                        .id(("gslice", row))
                        .w_full()
                        .h(slice_h)
                        .overflow_hidden()
                        .child(div().relative().top(-(slice_h * part as f32)).w_full().child(r))
                        .into_any_element(),
                ),
            }
        }
        out
    }

    /// One tile of the grid (Tiles, Cards or List) for visible index `vi`; None past the end.
    fn grid_cell(&mut self, vi: usize, g: &GridCellCtx, cx: &mut Context<Self>) -> Option<AnyElement> {
        let GridCellCtx { p, thumb_px, style, visual_px, show_ext, .. } = *g;
        let Some(&ei) = self.visible.get(vi) else { return None };
        let e = &self.entries[ei as usize];
        let cat = icons::category(e);
        let dim = e.is_hidden() || e.is_cloud_placeholder() || (crate::cut_marks::any() && self.path_of(ei).is_some_and(|p| crate::cut_marks::is_cut(&p)));
        // Settings → "Show thumbnails" off: the file type's icon instead of a preview
        let thumbs_on = cx.global::<crate::settings::Settings>().show_thumbnails;
        let thumb = self.parent_of(ei).map(|d| d.to_path_buf()).and_then(|d| {
            self.images.update(cx, |c, cx| if thumbs_on { c.thumbnail(&d, e, thumb_px, cx) } else { c.icon(&d, e, cx) })
        });
        let is_thumb = icons::has_thumbnail(e);
        // The Photos layout draws a picture at its row's own size, not in a square box (`photo_cell`).
        if style == GridStyle::Photos && is_photo(e) {
            return Some(self.photo_cell(vi, ei, thumb, cat, dim, g, cx));
        }
        let visual: AnyElement = match thumb {
            Some(im) => img(im)
                .size(visual_px)
                .object_fit(ObjectFit::Contain)
                .when(is_thumb, |i| i.rounded(px(4.)))
                .into_any_element(),
            None => Icon::new(icons::icon_for(cat))
                .size(visual_px * 0.6)
                .text_color(theme::kind_color(cat, p.dark))
                .into_any_element(),
        };
        // a symbolic link: a badge on the icon's corner
        let visual = if e.is_symlink() {
            div()
                .relative()
                .child(visual)
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .bottom_0()
                        .p(px(2.))
                        .rounded(px(4.))
                        .bg(p.card_bg)
                        .border_1()
                        .border_color(p.border)
                        .child(Icon::new(L::Link).size(px(12.)).text_color(p.text_secondary)),
                )
                .into_any_element()
        } else {
            visual
        };
        let rename_input = self.renaming.as_ref().filter(|(i, _)| *i == ei).map(|(_, inp)| inp.clone());
        let label: AnyElement = match rename_input {
            // the text stays where the label was: centered, the label's size
            Some(inp) => div()
                .w_full()
                .h(px(24.))
                // the label's line is shorter than the box: center the box on it
                .mt(px(-4.))
                .rounded(px(4.))
                .bg(p.card_bg)
                .border_1()
                .border_color(p.accent)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .key_context("RenameBox")
                .map(rename_box_keys)
                .child(gpui_kit::component::input::Input::new(&inp).appearance(false).small().px_1().text_xs().text_center())
                .into_any_element(),
            None => div()
                .w_full()
                .text_xs()
                .text_center()
                .line_clamp(2)
                // a longer name ends in "…" on its second line, instead of that line being
                // cut at both ends by the tile ("ding Page HTML Tem")
                .text_ellipsis()
                .when(dim, |d| d.opacity(0.6))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, _| this.name_hit = true))
                .child(SharedString::from(shown_name(e, show_ext)))
                .into_any_element(),
        };
        let facts = (style == GridStyle::Cards).then(|| {
            let mut f = vec![icons::type_label(e).to_string()];
            if !e.is_dir() {
                f.push(format::size(e.size));
            }
            f.push(format::datetime(e.modified_ms));
            f
        });
        // Settings › "Size under the name in the grid": a file's size, a folder's when it has been measured
        let size_line = (style == GridStyle::Tiles && crate::settings::tile_size_line())
            .then(|| {
                if !e.is_dir() {
                    return Some(format::size(e.size));
                }
                let path = self.path_of(ei)?;
                matches!(self.folder_sizes.get(&path), Some(DirSize::Done(_))).then(|| format::size(e.size))
            })
            .flatten()
            .map(|s| div().w_full().text_xs().line_height(px(TILE_SIZE_LINE)).text_center().text_color(p.text_tertiary).whitespace_nowrap().child(s));
        let name_text = SharedString::from(shown_name(e, show_ext));
        let base = match style {
            // (Photos has no tile of this kind: its pictures are `photo_cell`s, what is not a picture is drawn as Tiles)
            GridStyle::Tiles | GridStyle::Photos => v_flex()
                .p_1()
                .gap_1()
                .items_center()
                .child(div().size(visual_px + px(4.)).flex().items_center().justify_center().child(visual))
                .child(label)
                .children(size_line),
            GridStyle::Cards => h_flex()
                .px_2()
                .gap_3()
                .items_center()
                .child(div().size(visual_px + px(4.)).flex_shrink_0().flex().items_center().justify_center().child(visual))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).whitespace_nowrap().overflow_hidden().text_ellipsis().when(dim, |d| d.opacity(0.6)).on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, _| this.name_hit = true)).child(name_text.clone()))
                        .children(facts.unwrap_or_default().into_iter().map(|t| div().text_xs().text_color(p.text_secondary).whitespace_nowrap().overflow_hidden().text_ellipsis().child(t))),
                ),
            GridStyle::List => h_flex()
                .px_2()
                .gap_2()
                .items_center()
                .child(div().size(visual_px).flex_shrink_0().flex().items_center().justify_center().child(visual))
                .child(div().flex_1().min_w_0().text_sm().whitespace_nowrap().overflow_hidden().text_ellipsis().when(dim, |d| d.opacity(0.6)).on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, _| this.name_hit = true)).child(name_text.clone())),
        };
        let renaming_here = self.renaming.as_ref().is_some_and(|(i, _)| *i == ei);
        let base = if !matches!(style, GridStyle::Tiles | GridStyle::Photos) && renaming_here {
            // the rename box replaces the name line
            let inp = self.renaming.as_ref().map(|(_, i)| i.clone()).unwrap();
            h_flex().px_2().gap_2().items_center().child(div().size(visual_px).flex_shrink_0()).child(
                // the box grows to the left (border + padding) so the text keeps its place
                div()
                    .flex_1()
                    .h(px(24.))
                    .ml(px(-RENAME_INSET))
                    .px(px(RENAME_INSET - 1.))
                    .rounded(px(4.))
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.accent)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(gpui_kit::component::input::Input::new(&inp).appearance(false).small().px_0()),
            )
        } else {
            base
        };
        Some(self.finish_cell(base, vi, ei, name_text, g, cx))
    }

    /// One picture of the Photos layout: its thumbnail over the whole cell (`g.tile_w` by `g.row_h - 4`, which the layout made the
    /// picture's own shape, so nothing is cropped but a pixel or two), a play mark on a video and the selection over it.
    #[allow(clippy::too_many_arguments)]
    fn photo_cell(&mut self, vi: usize, ei: u32, thumb: Option<Arc<RenderImage>>, cat: icons::Category, dim: bool, g: &GridCellCtx, cx: &mut Context<Self>) -> AnyElement {
        let p = g.p;
        let (w, h) = (g.tile_w, g.row_h - px(4.));
        let selected = self.selected.contains(&ei);
        let rename_input = self.renaming.as_ref().filter(|(i, _)| *i == ei).map(|(_, inp)| inp.clone());
        let renaming_here = rename_input.is_some();
        let centered = |inner: AnyElement| div().size_full().flex().items_center().justify_center().rounded(px(4.)).bg(p.card_bg).child(inner).into_any_element();
        let visual: AnyElement = match thumb {
            Some(im) => {
                let size = im.size(0);
                self.note_photo_aspect(ei, (size.width.0 as f32).max(1.) / (size.height.0 as f32).max(1.));
                img(im).size_full().object_fit(ObjectFit::Cover).rounded(px(4.)).into_any_element()
            }
            // (still being made: the type's icon, small and in the middle)
            None => centered(Icon::new(icons::icon_for(cat)).size(w.min(h) * 0.4).text_color(theme::kind_color(cat, p.dark)).into_any_element()),
        };
        let name_text = SharedString::from(shown_name(&self.entries[ei as usize], g.show_ext));
        let base = div()
            .relative()
            .overflow_hidden()
            .child(div().size_full().when(dim, |d| d.opacity(0.6)).child(visual))
            .when(cat == icons::Category::Video, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(6.))
                        .bottom(px(6.))
                        .size(px(22.))
                        .rounded_full()
                        .bg(gpui_kit::black().opacity(0.55))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(L::Play).size(px(12.)).text_color(gpui_kit::white())),
                )
            })
            // (the picture hides the cell's own fill: the selection is drawn over it)
            .when(selected && !renaming_here, |d| d.child(div().absolute().inset_0().rounded(px(4.)).border_2().border_color(p.accent).bg(p.selection.opacity(0.35))))
            // F2: the name box sits along the picture's bottom edge
            .when_some(rename_input, |d, inp| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(px(24.))
                        .rounded(px(4.))
                        .bg(p.card_bg)
                        .border_1()
                        .border_color(p.accent)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .key_context("RenameBox")
                        .map(rename_box_keys)
                        .child(gpui_kit::component::input::Input::new(&inp).appearance(false).small().px_1().text_xs()),
                )
            });
        self.finish_cell(base, vi, ei, name_text, g, cx)
    }

    /// What every tile of the grid shares once its inside is made (`base`): its box, selection look, mouse and drag handling.
    fn finish_cell(&mut self, base: Div, vi: usize, ei: u32, name_text: SharedString, g: &GridCellCtx, cx: &mut Context<Self>) -> AnyElement {
        let GridCellCtx { p, tile_w, row_h, .. } = *g;
        let (drop_bg, drop_border) = (p.selection, p.accent);
        let e = &self.entries[ei as usize];
        let selected = self.selected.contains(&ei);
        // the mark of a compared split tab (Shift+F2): in the top right corner
        let compare_mark = g.compare_marks.as_ref().and_then(|m| self.compare_mark_of(m, ei)).map(|m| compare::badge(m, vi));
        let cell = base
            .id(("cell", vi))
            // the same reading as a Details row (see `render_rows`): the name, then what the file is, its size and date
            .role(Role::ListBoxOption)
            .aria_label(name_text.clone())
            .aria_description(a11y_item_description(e, None))
            .aria_selected(selected)
            .when(self.cursor == Some(vi), |d| d.aria_active_descendant())
            .w(tile_w)
            .h(row_h - px(4.))
            .when_some(compare_mark, |d, m| d.relative().child(div().absolute().top(px(5.)).right(px(5.)).child(m)))
            .rounded(theme::RADIUS)
            // tiles: quiet fill + a thin accent outline (a pill would read as a crop)
            .when(selected, |d| d.bg(p.selection).border_1().border_color(p.selection_border))
            // (Total Commander's keys: the cursor on an unmarked tile has an outline of its own)
            .when(!selected, |d| d.border_1().border_color(if self.tc_on && self.cursor == Some(vi) { p.selection_border } else { transparent_black() }))
            .when(!selected, |d| d.hover(|s| s.bg(p.hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| this.on_row_mouse_down(vi, ev, window, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| this.on_row_right_down(vi, window, cx)),
            )
            .when(e.is_dir(), |d| {
                spring_target(d, self.path_of(ei), drop_bg, drop_border, cx)
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                        if let Some(dest) = this.drop_target_row(ei) {
                            this.drop_into(dest, paths, cx);
                        }
                    }))
            });
        let cell = self.draggable(cell, ei, cx);
        cell.into_any_element()
    }

    fn on_row_mouse_down(&mut self, vi: usize, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.side_double(ev.click_count, cx) {
            return;
        }
        // before anything changes: was this the only selected item, in a focused, active list?
        let on_name = std::mem::take(&mut self.name_hit);
        let was_renaming = self.renaming.is_some();
        let had_focus = window.is_window_active() && self.focus.is_focused(window);
        let was_only = self.visible.get(vi).is_some_and(|ei| self.selected.len() == 1 && self.selected.contains(ei));
        self.slow_click = None;
        if self.renaming.is_some() {
            self.cancel_rename(window, cx);
        }
        window.focus(&self.focus, cx);
        let Some(&ei) = self.visible.get(vi) else { return };
        let plain = !ev.modifiers.control && !ev.modifiers.shift;
        // Settings → "Open items with a single click"
        let single = match cx.global::<crate::settings::Settings>().single_click {
            crate::settings::ClickPref::Never => false,
            crate::settings::ClickPref::Folders => self.entries[ei as usize].is_dir(),
            crate::settings::ClickPref::Always => true,
        };
        if plain && (ev.click_count >= 2 || (single && ev.click_count == 1)) {
            self.select_only(vi);
            self.open_entry(ei, cx);
            return;
        }
        if ev.modifiers.shift {
            let anchor = self.anchor.unwrap_or(vi);
            if ev.modifiers.control {
                self.add_range(anchor, vi);
            } else {
                self.select_range(anchor, vi);
            }
            self.anchor = Some(anchor);
        } else if ev.modifiers.control {
            if !self.selected.remove(&ei) {
                self.selected.insert(ei);
            }
            self.cursor = Some(vi);
            self.anchor = Some(vi);
        } else if !self.selected.contains(&ei) {
            self.select_only(vi);
        } else {
            // Clicking inside an existing multi-selection keeps it (so it can be dragged).
            self.cursor = Some(vi);
        }
        self.drag_origin = Some(ev.position);
        // Explorer: a click on the name of the item that was already the only one selected
        // renames it, once the double-click time passes without a second click or a drag
        if plain && ev.click_count == 1 && on_name && was_only && had_focus && !was_renaming {
            self.arm_slow_click(ei, cx);
        }
        cx.notify();
    }

    fn arm_slow_click(&mut self, ei: u32, cx: &mut Context<Self>) {
        self.slow_click_serial += 1;
        let serial = self.slow_click_serial;
        self.slow_click = Some((ei, serial));
        let wait = std::time::Duration::from_millis(crate::sys::double_click_ms() as u64);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |v, cx| {
                if v.slow_click != Some((ei, serial)) {
                    return;
                }
                v.slow_click = None;
                // the selection must still be just this item, under the cursor
                let still = v.selected.len() == 1 && v.selected.contains(&ei) && v.cursor_entry() == Some(ei);
                if still && v.renaming.is_none() {
                    v.request_rename();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn on_drag_motion(&mut self, ev: &MouseMoveEvent) {
        let Some(start) = self.drag_origin else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.drag_origin = None;
            return;
        }
        let d = ev.position - start;
        if d.x.abs() + d.y.abs() > px(8.) {
            self.drag_origin = None;
            // (the row itself is the drag source, see `draggable`)
            self.slow_click = None;
        }
    }

    /// Window position → coordinates inside the scrolled list content.
    fn content_point(&self, pos: Point<Pixels>) -> Point<Pixels> {
        let st = self.scroll.0.borrow();
        let b = st.base_handle.bounds();
        let off = st.base_handle.offset();
        point(pos.x - b.origin.x - off.x, pos.y - b.origin.y - off.y)
    }

    fn begin_marquee(&mut self, ev: &MouseDownEvent) {
        let p = self.content_point(ev.position);
        let base = if ev.modifiers.control || ev.modifiers.shift { self.selected.clone() } else { HashSet::new() };
        self.marquee = Some(Marquee { start: p, cur: p, base });
    }

    fn update_marquee(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let cur = self.content_point(pos);
        let Some(m) = self.marquee.as_mut() else { return };
        m.cur = cur;
        let (x0, x1) = (f32::from(m.start.x.min(cur.x)), f32::from(m.start.x.max(cur.x)));
        let (y0, y1) = (f32::from(m.start.y.min(cur.y)), f32::from(m.start.y.max(cur.y)));
        let mut sel = m.base.clone();
        let n = self.visible.len();
        if n > 0 && (y1 - y0 > 2.0 || x1 - x0 > 2.0) {
            match self.view_mode {
                ViewMode::Details => {
                    let pad = 4.0;
                    let h = f32::from(self.row_h());
                    if y1 >= pad {
                        let rows = if self.grouped() { self.rows.len() } else { n };
                        let first = ((y0 - pad).max(0.0) / h) as usize;
                        let last = (((y1 - pad) / h) as usize).min(rows - 1);
                        for r in first..=last.max(first).min(rows - 1) {
                            let vi = if self.grouped() {
                                match self.rows[r] {
                                    Row::Item(vi) => vi,
                                    Row::Header(..) => continue,
                                }
                            } else {
                                r
                            };
                            if let Some(&ei) = self.visible.get(vi) {
                                sel.insert(ei);
                            }
                        }
                    }
                }
                ViewMode::Columns => {}
                ViewMode::Grid => {
                    let (pt, pl) = (8.0, 6.0);
                    let cw = f32::from(self.grid_tile_w() + GRID_GAP);
                    let rh = f32::from(self.grid_row_h());
                    let cols = self.grid_cols.max(1);
                    if self.list_rows > 0 {
                        // the List filled column by column: the rows and columns the band touches
                        let rows = self.list_rows;
                        let (pt, pl) = (LIST_PAD_TOP, LIST_PAD_LEFT);
                        if y1 >= pt && x1 >= pl {
                            let r0 = ((y0 - pt).max(0.0) / rh) as usize;
                            let r1 = (((y1 - pt) / rh) as usize).min(rows - 1);
                            let c0 = ((x0 - pl).max(0.0) / cw) as usize;
                            let c1 = ((x1 - pl) / cw) as usize;
                            for c in c0..=c1 {
                                for r in r0..=r1.max(r0) {
                                    if let Some(&ei) = self.visible.get(c * rows + r) {
                                        sel.insert(ei);
                                    }
                                }
                            }
                        }
                    } else if self.photos() && y1 >= pt && x1 >= pl {
                        // the pictures and tiles the band touches, from the Photos layout's own rows
                        let layout = self.photo_layout_now();
                        for vi in layout.hit((y0 - pt).max(0.)..(y1 - pt), (x0 - pl).max(0.)..(x1 - pl)) {
                            if let Some(&ei) = self.visible.get(vi) {
                                sel.insert(ei);
                            }
                        }
                    } else if self.grid_grouped() && y1 >= pt && x1 >= pl {
                        // lines one slice high: every row of tiles a slice of the band touches
                        let units = self.grid_units_now();
                        let unit = f32::from(self.grid_slices().1);
                        let u0 = ((y0 - pt).max(0.0) / unit) as usize;
                        let u1 = (((y1 - pt) / unit) as usize).min(units.0.len().saturating_sub(1));
                        let c0 = ((x0 - pl).max(0.0) / cw) as usize;
                        let c1 = (((x1 - pl) / cw) as usize).min(cols - 1);
                        for u in u0..=u1 {
                            if let Some(GridUnit::Tiles { start, len, .. }) = units.0.get(u) {
                                for c in c0..=c1.min(len - 1) {
                                    if let Some(&ei) = self.visible.get(start + c) {
                                        sel.insert(ei);
                                    }
                                }
                            }
                        }
                    } else if y1 >= pt && x1 >= pl {
                        let r0 = ((y0 - pt).max(0.0) / rh) as usize;
                        let r1 = ((y1 - pt) / rh) as usize;
                        let c0 = ((x0 - pl).max(0.0) / cw) as usize;
                        let c1 = (((x1 - pl) / cw) as usize).min(cols - 1);
                        for r in r0..=r1 {
                            for c in c0..=c1 {
                                let vi = r * cols + c;
                                if vi < n {
                                    sel.insert(self.visible[vi]);
                                }
                            }
                        }
                    }
                }
            }
        }
        self.selected = sel;
        cx.notify();
    }

    /// Whether the list shows the ".." row now (Settings → `parent_row`; Details and Grid, the
    /// Columns view has its own parents).
    pub(crate) fn has_parent_row(&self, cx: &App) -> bool {
        self.view_mode != ViewMode::Columns && shows_parent_row(cx.global::<crate::settings::Settings>().parent_row, self.location())
    }

    /// The keyboard is on the ".." row: put there by Up or a click, and no item has been selected
    /// or given the cursor since.
    fn parent_row_focused(&self, cx: &App) -> bool {
        self.parent_focus && self.cursor.is_none() && self.selected.is_empty() && self.renaming.is_none() && self.has_parent_row(cx)
    }

    /// The keyboard goes onto the ".." row. It is never selected: the items are let go.
    fn focus_parent_row(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        self.cursor = None;
        self.parent_focus = true;
        cx.notify();
    }

    /// Total Commander's ".." row (Settings → `parent_row`, off by default): the folder above,
    /// over the list's items and outside their order, so it stays first whatever the sort. It is
    /// no item: Select All, the item count, a drag, a copy and the item menus never see it. A
    /// double click on it (one click with "open with a single click" for folders), or Enter while
    /// the keyboard is on it, is Up. Sets `parent_row_h` for the selection box either way.
    fn render_parent_row(&mut self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.has_parent_row(cx) {
            self.parent_row_h = px(0.);
            return None;
        }
        let h = if self.view_mode == ViewMode::Details { self.row_h() } else { px(28.) };
        self.parent_row_h = h;
        let focused = self.parent_row_focused(cx);
        Some(
            h_flex()
                .id("parent-row")
                .flex_shrink_0()
                .h(h)
                .mx(px(6.))
                .px(px(4.))
                .gap_2()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .text_sm()
                .text_color(p.text)
                .cursor_pointer()
                .when(focused, |d| d.bg(p.selection))
                .when(!focused, |d| d.hover(|s| s.bg(p.hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                        // (the list's own press would clear the selection and start a selection box)
                        cx.stop_propagation();
                        window.focus(&this.focus, cx);
                        let single = matches!(cx.global::<crate::settings::Settings>().single_click, crate::settings::ClickPref::Folders | crate::settings::ClickPref::Always);
                        if ev.click_count >= 2 || single {
                            this.up(cx);
                        } else {
                            this.focus_parent_row(cx);
                        }
                    }),
                )
                // (no item menu: the row is no file; nor the folder's own menu)
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(Icon::new(L::FolderUp).size(px(16.)).text_color(p.accent).flex_shrink_0())
                .child("..")
                .into_any_element(),
        )
    }

    fn render_marquee(&self, p: &Palette) -> Option<AnyElement> {
        let m = self.marquee.as_ref()?;
        let off = self.scroll.0.borrow().base_handle.offset();
        let x0 = m.start.x.min(m.cur.x) + off.x;
        // (over the ".." row the list's rows begin that much lower)
        let y0 = m.start.y.min(m.cur.y) + off.y + self.parent_row_h;
        let w = (m.start.x - m.cur.x).abs();
        let h = (m.start.y - m.cur.y).abs();
        if w < px(3.) && h < px(3.) {
            return None;
        }
        Some(
            div()
                .absolute()
                .left(x0)
                .top(y0)
                .w(w)
                .h(h)
                .bg(p.selection)
                .border_1()
                .border_color(p.selection_border)
                .into_any_element(),
        )
    }

    /// Space held to peek (QuickLook's "hold to preview"): released after a long press, the
    /// preview it opened closes. A short press keeps toggling as before.
    fn on_key_up(&mut self, ev: &KeyUpEvent, cx: &mut Context<Self>) {
        if ev.keystroke.key != "space" {
            return;
        }
        let Some(pressed) = self.space_hold.take() else { return };
        if pressed.elapsed() >= std::time::Duration::from_millis(400)
            && QUICK_LOOK_OPEN.load(Ordering::Relaxed)
            && crate::look::config::LookSettings::load().look_hold_to_close
        {
            cx.emit(FolderEvent::QuickLook);
        }
    }

    /// Explorer-style type-ahead: typing selects the next item whose name starts with the typed text.
    fn on_typeahead(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        // Ctrl+Alt together is AltGr on Windows (Turkish Q: AltGr+ı = i, AltGr+Q = @): that is text
        let altgr = m.control && m.alt;
        if ((m.control || m.alt) && !altgr) || m.platform || self.renaming.is_some() {
            return;
        }
        let now = Instant::now();
        // Settings → "tc_keys", Total Commander's keys: Space marks or unmarks the item under the cursor (it stays), * marks all or
        // none, F3 is the preview (Space's otherwise). The list has the keyboard here, so a text box never gets these; a name being
        // typed ahead keeps its Space.
        let tc_list = self.tc_on && !matches!(self.location(), Location::Home | Location::Settings);
        if tc_list && !m.control && !m.alt && !m.platform {
            let typing = !self.typeahead.0.is_empty() && now.duration_since(self.typeahead.1) <= std::time::Duration::from_millis(900);
            let star = ev.keystroke.key_char.as_deref() == Some("*");
            let space = ev.keystroke.key == "space" && !m.shift;
            let f3 = ev.keystroke.key == "f3" && !m.shift;
            if !typing && (star || space || f3) {
                // (holding the key repeats it: one action per press)
                let done = ev.is_held
                    || if star {
                        self.tc_mark_all(cx)
                    } else if space {
                        self.tc_space(cx)
                    } else if self.cursor_entry().is_some() || QUICK_LOOK_OPEN.load(Ordering::Relaxed) {
                        cx.emit(FolderEvent::QuickLook);
                        true
                    } else {
                        false
                    };
                if done {
                    cx.stop_propagation();
                    return;
                }
            }
        }
        // Space: Quick Look — unless a type-ahead name is being typed ("my file")
        if ev.keystroke.key == "space" && !m.shift && !tc_list {
            let typing = !self.typeahead.0.is_empty() && now.duration_since(self.typeahead.1) <= std::time::Duration::from_millis(900);
            if !typing {
                // holding Space repeats the key: one toggle per press
                if ev.is_held {
                    cx.stop_propagation();
                    return;
                }
                if self.cursor_entry().is_some() || QUICK_LOOK_OPEN.load(Ordering::Relaxed) {
                    self.space_hold = (!QUICK_LOOK_OPEN.load(Ordering::Relaxed)).then_some(now);
                    cx.emit(FolderEvent::QuickLook);
                    cx.stop_propagation();
                }
                return;
            }
        }
        let Some(ch) = ev.keystroke.key_char.as_ref().filter(|c| !c.chars().any(|c| c.is_control())) else { return };
        if ch.is_empty() || self.visible.is_empty() {
            return;
        }
        let fresh = now.duration_since(self.typeahead.1) > std::time::Duration::from_millis(900);
        if fresh {
            self.typeahead.0.clear();
        }
        self.typeahead.0.push_str(&rf_core::entry::fold_case(ch));
        self.typeahead.1 = now;
        let needle = self.typeahead.0.clone();
        // Repeating one letter cycles through matches; otherwise search from the cursor.
        let single_repeat = needle.chars().count() > 1 && needle.chars().all(|c| Some(c) == needle.chars().next());
        let needle = if single_repeat { needle.chars().next().unwrap().to_string() } else { needle };
        let n = self.visible.len();
        let start = match self.cursor {
            Some(c) if fresh || single_repeat => c + 1,
            Some(c) => c,
            None => 0,
        };
        for k in 0..n {
            let vi = (start + k) % n;
            let name = rf_core::entry::fold_case(self.entries[self.visible[vi] as usize].shown());
            if name.starts_with(&needle) {
                self.select_only(vi);
                let row = if self.view_mode == ViewMode::Grid { self.grid_line_of(vi) } else { self.list_row(vi) };
                self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }
    }

    fn drop_target_row(&self, ei: u32) -> Option<PathBuf> {
        // `ei` was captured at render time; the listing may have changed since.
        let e = self.entries.get(ei as usize)?;
        if e.is_dir() { self.path_of(ei) } else { None }
    }

    pub fn selection_paths(&self) -> Vec<PathBuf> {
        self.acted_on().into_iter().filter_map(|i| self.path_of(i)).collect()
    }

    /// The selected items with whether each is a folder, in list order.
    /// [`Self::selection_with_kind`] in the order the list shows the items, the upper one first (only what is shown: an item a
    /// filter hides is left out).
    pub fn selection_shown_with_kind(&self) -> Vec<(PathBuf, bool)> {
        self.visible.iter().filter(|ei| self.selected.contains(ei)).filter_map(|&ei| self.path_of(ei).map(|p| (p, self.entries[ei as usize].is_dir()))).collect()
    }

    pub fn selection_with_kind(&self) -> Vec<(PathBuf, bool)> {
        self.acted_on().into_iter().filter_map(|i| Some((self.path_of(i)?, self.entries.get(i as usize)?.is_dir()))).collect()
    }

    pub fn item_count(&self) -> usize {
        self.visible.len()
    }

    pub fn selection_summary(&self) -> (usize, u64, bool) {
        let mut size = 0;
        let mut has_dir = false;
        for &i in &self.selected {
            let e = &self.entries[i as usize];
            size += e.size;
            has_dir |= e.is_dir();
        }
        (self.selected.len(), size, has_dir)
    }

    /// Folders whose size was measured carry it in their entry, so sorting by Size puts them
    /// among the files by their real size. Returns whether anything changed.
    fn apply_dir_sizes(&mut self, on_disk: bool) -> bool {
        if self.folder_sizes.is_empty() {
            return false;
        }
        let mut changed = false;
        for i in 0..self.entries.len() {
            if !self.entries[i].is_dir() {
                continue;
            }
            let Some(p) = self.path_of(i as u32) else { continue };
            if let Some(DirSize::Done(s)) = self.folder_sizes.get(&p) {
                let b = DirSize::bytes(*s, on_disk);
                if self.entries[i].size != b {
                    self.entries[i].size = b;
                    self.entries_gen += 1;
                    changed = true;
                }
            }
        }
        changed
    }

    /// Re-sorts when measured folder sizes changed what a Size sort shows.
    fn resort_for_sizes(&mut self, cx: &App) {
        let on_disk = cx.global::<crate::settings::Settings>().folder_size_on_disk;
        if self.apply_dir_sizes(on_disk) && self.sort.place_of(&self.sort_then, SortKey::Size).is_some() {
            self.rebuild_visible();
        }
    }

    /// Narrow panes (dual pane, small windows) drop columns: Type first, then Date.
    /// Size of folder `p` as far as known; asks for it when it was never requested. Requests of
    /// one frame start together as one batch (all folders walk in parallel, each shows up as soon
    /// as it is done; running totals in between).
    fn folder_size(&mut self, p: PathBuf, cx: &mut Context<Self>) -> DirSize {
        if let Some(v) = self.folder_sizes.get(&p) {
            return *v;
        }
        self.folder_sizes.insert(p.clone(), DirSize::Partial(0));
        if self.size_queue.is_empty() {
            let this = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = this.update(cx, |v, cx| v.start_size_batch(cx));
            });
        }
        self.size_queue.push(p);
        DirSize::Partial(0)
    }

    fn start_size_batch(&mut self, cx: &mut Context<Self>) {
        let dirs = std::mem::take(&mut self.size_queue);
        if dirs.is_empty() {
            return;
        }
        self.size_batches.push((rf_linux::foldersize::SizeBatch::start(dirs.clone()), dirs));
        if self.size_polling {
            return;
        }
        self.size_polling = true;
        cx.spawn(async move |this, cx| {
            // quick first look (small folders and cache hits are done within milliseconds),
            // then running totals ten times a second
            let mut wait = std::time::Duration::from_millis(15);
            loop {
                cx.background_executor().timer(wait).await;
                wait = std::time::Duration::from_millis(100);
                let more = this
                    .update(cx, |v, cx| {
                        let (mut changed, mut finished) = (false, false);
                        for (b, dirs) in &v.size_batches {
                            for (i, d) in dirs.iter().enumerate() {
                                let now = DirSize::from(b.state(i));
                                if v.folder_sizes.get(d) != Some(&now) {
                                    finished |= matches!(now, DirSize::Done(_));
                                    v.folder_sizes.insert(d.clone(), now);
                                    changed = true;
                                }
                            }
                        }
                        v.size_batches.retain(|(b, _)| !b.finished());
                        if changed {
                            // running totals only redraw; a finished size goes into the entries
                            // (a pass over every folder of the listing), not ten times a second
                            if finished {
                                v.resort_for_sizes(cx);
                            }
                            cx.notify();
                        }
                        let more = !v.size_batches.is_empty();
                        v.size_polling = more;
                        more
                    })
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        })
        .detach();
    }

    fn type_col_w(&self, cx: &App) -> Pixels {
        if self.is_search() {
            // location shares the free width with the name instead of squeezing it
            let free = f32::from(self.content_width) - 150. - 100. - 40.;
            px((free * 0.45).clamp(160., 460.))
        } else {
            px(self.col_widths(cx)[2])
        }
    }

    /// Results from many folders (search, tag): entries carry their own parent folder.
    pub fn is_search(&self) -> bool {
        matches!(self.location(), Location::Search { .. } | Location::Tag(_))
    }

    /// Folder containing entry `ei` (differs per entry in search results).
    pub(crate) fn parent_of(&self, ei: u32) -> Option<&std::path::Path> {
        if let Some(k) = (ei as usize).checked_sub(self.tree.top).filter(|_| !self.tree.parent.is_empty()) {
            return self.tree.parent.get(k).map(|p| &**p);
        }
        match self.parents.get(ei as usize) {
            Some(p) => Some(p),
            None => self.location().path(),
        }
    }

    /// The row of entry `ei` can be dragged — onto folders, tabs, the sidebar, other windows,
    /// and out to other apps (see `file_drag`).
    fn draggable<E: StatefulInteractiveElement>(&self, el: E, ei: u32, cx: &mut Context<Self>) -> E {
        let Some(path) = self.path_of(ei) else { return el };
        let me = cx.entity().downgrade();
        el.on_drag(ExternalPaths(smallvec::smallvec![path]), move |p: &ExternalPaths, _, _, cx| {
            let anchor = p.paths()[0].clone();
            // the whole selection when the row is in it, else just the row
            let items = me
                .upgrade()
                .map(|v| v.read(cx).selection_paths())
                .filter(|sel| sel.contains(&anchor))
                .unwrap_or_else(|| vec![anchor.clone()]);
            let label = if items.len() == 1 { rf_core::history::display_name(&anchor) } else { crate::i18n::items(items.len()) };
            crate::file_drag::begin(anchor, items);
            cx.new(|_| crate::file_drag::Ghost(label.into()))
        })
        .external_drag_payload::<ExternalPaths>(|p, _, _| crate::file_drag::payload(p))
    }

    pub(crate) fn path_of(&self, ei: u32) -> Option<PathBuf> {
        Some(self.parent_of(ei)?.join(&*self.entries.get(ei as usize)?.name))
    }

    pub(crate) fn places_pinned_paths(&self, cx: &App) -> Vec<PathBuf> {
        self.places.read(cx).pinned.iter().map(|p| p.path.clone()).collect()
    }

    pub(crate) fn refresh_places(&self, cx: &mut Context<Self>) {
        self.places.update(cx, |p, cx| p.refresh(cx));
    }

    /// Item shown in the preview pane.
    pub fn preview_target(&self) -> Option<(PathBuf, Entry)> {
        let ei = self.cursor_entry()?;
        let e = self.entries.get(ei as usize)?;
        Some((self.path_of(ei)?, e.clone()))
    }

    pub(crate) fn entry(&self, ei: u32) -> &Entry {
        &self.entries[ei as usize]
    }

    /// Entry under the keyboard cursor, or the single selected entry.
    pub(crate) fn cursor_entry(&self) -> Option<u32> {
        self.cursor
            .and_then(|c| self.visible.get(c).copied())
            .filter(|ei| self.selected.contains(ei))
            .or_else(|| (self.selected.len() == 1).then(|| *self.selected.iter().next().unwrap()))
            // Total Commander's keys: with nothing marked, the item under the cursor is the one acted on
            .or_else(|| self.cursor.filter(|_| self.tc_on && self.selected.is_empty()).and_then(|c| self.visible.get(c).copied()))
    }

    pub(crate) fn set_renaming(
        &mut self,
        r: Option<(u32, Entity<gpui_kit::component::input::InputState>)>,
        sub: Option<Subscription>,
    ) {
        self.renaming = r;
        self._rename_sub = sub;
    }

    /// Select these names (in the current folder) as soon as they're listed: a paste or a copy
    /// into this folder shows what arrived, like Explorer does.
    /// Ctrl+S: asks for name patterns, then selects (or deselects) the items they match.
    fn ask_select_pattern(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        static LAST: parking_lot::Mutex<String> = parking_lot::Mutex::new(String::new());
        let me = cx.entity().downgrade();
        let run = move |select: bool| {
            let me = me.clone();
            move |text: Option<String>, _: &mut Window, cx: &mut App| {
                let text = text.unwrap_or_default();
                if text.trim().is_empty() {
                    return Err(t!("Type a name or a pattern such as *.jpg").to_string());
                }
                *LAST.lock() = text.clone();
                let _ = me.update(cx, |v, cx| v.select_matching(&text, select, cx));
                Ok(())
            }
        };
        let last = LAST.lock().clone();
        crate::prompt::show(
            t!("Select by pattern"),
            Some(t!("Names like *.jpg or report-??.pdf; separate several with ;. A word without * or ? matches anywhere in the name.").to_string()),
            Some((last, "*.jpg; *.png".into())),
            vec![
                crate::prompt::Button::new(t!("Select"), crate::prompt::Kind::Primary, run(true)),
                crate::prompt::Button::new(t!("Deselect"), crate::prompt::Kind::Normal, run(false)),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    /// Adds the shown items whose names match `patterns` to the selection (or takes them out).
    pub(crate) fn select_matching(&mut self, patterns: &str, select: bool, cx: &mut Context<Self>) {
        let spec = pattern_spec(patterns);
        let hits: Vec<u32> = self.visible.iter().copied().filter(|&ei| rf_core::entry::matches_patterns(&spec, &self.entries[ei as usize].name)).collect();
        for ei in hits {
            if select {
                self.selected.insert(ei);
            } else {
                self.selected.remove(&ei);
            }
        }
        cx.notify();
    }

    pub(crate) fn select_when_listed(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        if names.is_empty() {
            return;
        }
        self.reselect_many = Some((names, Instant::now() + std::time::Duration::from_secs(6)));
        self.soft_reload(cx);
    }

    pub(crate) fn set_reselect(&mut self, name: String) {
        self.reselect = Some(name);
    }

    /// Selects `name` and scrolls to it: now when the folder is listed, or once it is.
    pub(crate) fn select_now(&mut self, name: String, cx: &mut Context<Self>) {
        self.reselect = Some(name);
        if !self.loading {
            self.apply_reselect(cx);
        }
        cx.notify();
    }

    pub(crate) fn clear_reselect(&mut self) {
        self.reselect = None;
        self.rename_after_load = false;
    }

    pub(crate) fn request_rename(&mut self) {
        self.pending_rename = true;
    }

    /// A new item was created; select it and start rename as soon as the watcher lists it.
    pub(crate) fn expect_new_item(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if let Some(n) = name {
            self.reselect = Some(n);
            self.rename_after_load = true;
            self.soft_reload(cx);
        }
    }

    fn on_row_right_down(&mut self, vi: usize, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        if let Some(&ei) = self.visible.get(vi) {
            if !self.selected.contains(&ei) {
                self.select_only(vi);
            }
        }
        cx.notify();
        self.show_context_menu(false, window, cx);
    }

    // ---------- opening ----------

    /// Makes this an Open/Save dialog's list: files shown only when they match `patterns`
    /// (`*.png;*.jpg`, empty = all), or no files at all.
    pub(crate) fn set_picker(&mut self, patterns: String, folders_only: bool, cx: &mut Context<Self>) {
        self.picker = true;
        if (self.filter.patterns.as_str(), self.filter.folders_only) != (patterns.as_str(), folders_only) {
            self.filter.patterns = patterns;
            self.filter.folders_only = folders_only;
            self.rebuild_visible();
        }
        cx.notify();
    }

    fn open_entry(&mut self, ei: u32, cx: &mut Context<Self>) {
        let Some(path) = self.path_of(ei) else { return };
        let e = &self.entries[ei as usize];
        if self.picker {
            if e.is_dir() {
                self.col_inner = self.view_mode == ViewMode::Columns;
                self.navigate(Location::Path(path), cx);
            } else {
                cx.emit(FolderEvent::Picked(vec![path]));
            }
            return;
        }
        let browse = !e.is_dir()
            && cx.global::<crate::settings::Settings>().browse_archives
            && crate::archive_view::is_browsable(&path);
        if e.is_dir() || browse {
            if cx.global::<crate::settings::Settings>().open_folders_in_new_tab {
                cx.emit(FolderEvent::OpenInNewTab(Location::Path(path)));
            } else {
                // only the Columns view takes the flag back, so only it may set it
                self.col_inner = self.view_mode == ViewMode::Columns;
                self.navigate(Location::Path(path), cx);
            }
        } else {
            open_in_background(path, cx);
        }
    }

    pub fn open_selected(&mut self, cx: &mut Context<Self>) {
        let sel: Vec<u32> = match self.cursor.and_then(|c| self.visible.get(c)).copied() {
            Some(c) if self.selected.len() <= 1 => vec![c],
            _ => self.selected.iter().copied().collect(),
        };
        if sel.len() == 1 {
            self.open_entry(sel[0], cx);
        } else if self.picker {
            let files: Vec<PathBuf> = sel.into_iter().filter(|&i| !self.entries[i as usize].is_dir()).filter_map(|i| self.path_of(i)).collect();
            if !files.is_empty() {
                cx.emit(FolderEvent::Picked(files));
            }
        } else {
            let mut in_archive = Vec::new();
            for i in sel {
                if !self.entries[i as usize].is_dir() {
                    if let Some(p) = self.path_of(i) {
                        if !p.exists() && crate::archive_view::split(&p).is_some() {
                            // extracted together, one Status Center entry
                            in_archive.push(p);
                        } else {
                            open_in_background(p, cx);
                        }
                    }
                }
            }
            crate::archive_view::open_items(cx, in_archive);
        }
    }

    // ---------- rendering ----------

    /// Column widths (modified, created, type, size, tags, git, sync): the live drag, else Settings.
    /// …then the commit columns (message, author, date, hash) at 7..11.
    fn col_widths(&self, cx: &App) -> [f32; 14] {
        self.col_live.unwrap_or_else(|| {
            let c = &cx.global::<crate::settings::Settings>().columns;
            let (a, b, g, u) = (c.widths, c.extra_widths, c.git_widths, c.unix_widths);
            [a[0], a[1], a[2], a[3], b[0], b[1], b[2], g[0], g[1], g[2], g[3], u[0], u[1], u[2]].map(f32::from)
        })
    }

    /// Which Details columns show: the ones turned on that make sense here (git inside a
    /// repository, sync with cloud files, location in search), then as many as fit the pane
    /// in priority order — the name column keeps at least 180 px.
    fn visible_cols(&self, cx: &App) -> Cols {
        let c = &cx.global::<crate::settings::Settings>().columns;
        const PINNED: u32 = 0x80000;
        let cloud = c.sync && self.location().path().is_some() && {
            match self.cloud_cache.get() {
                Some((g, any)) if g == self.entries_gen => any,
                _ => {
                    let any = self.entries.iter().any(|e| e.is_cloud_placeholder() || e.attrs & PINNED != 0);
                    self.cloud_cache.set(Some((self.entries_gen, any)));
                    any
                }
            }
        };
        let w = self.col_widths(cx);
        // every column that's on and makes sense here is shown: what doesn't fit the pane is
        // scrolled to sideways, with the Name column standing still (they used to be left out)
        let take = |want: bool, _width: f32| -> bool { want };
        let size = take(c.size, w[3]);
        let modified = take(c.modified, w[0]);
        let kind = take(c.kind, f32::from(self.type_col_w(cx)));
        let git = take(c.git && self.git.is_some(), w[5]);
        let tags = take(c.tags && !self.is_search(), w[4]);
        let sync = take(cloud, w[6]);
        let created = take(c.created && !self.is_search(), w[1]);
        let repo = self.git.is_some() && !self.is_search();
        let message = take(c.git_message && repo, w[7]);
        let date = take(c.git_date && repo, w[9]);
        let author = take(c.git_author && repo, w[8]);
        let hash = take(c.git_hash && repo, w[10]);
        // only where items have them (not inside archives)
        let unix = self.location().path().is_some_and(|p| !crate::archive_view::is_browsable_path(p));
        let owner = take(c.owner && unix, w[11]);
        let group = take(c.group && unix, w[12]);
        let perms = take(c.permissions && unix, w[13]);
        Cols { modified, created, kind, size, tags, git, sync, commit: [message, author, date, hash], unix: [owner, group, perms] }
    }

    /// Width the shown details columns after Name take together.
    fn used_width(&self, cx: &App) -> f32 {
        let vis = self.visible_cols(cx);
        let w = self.col_widths(cx);
        let mut used = 0.;
        for (on, width) in [(vis.modified, w[0]), (vis.created, w[1]), (vis.size, w[3]), (vis.tags, w[4]), (vis.git, w[5]), (vis.sync, w[6])] {
            if on {
                used += width;
            }
        }
        if vis.kind {
            used += f32::from(self.type_col_w(cx));
        }
        for (i, on) in vis.commit.iter().enumerate() {
            if *on {
                used += w[7 + i];
            }
        }
        for (i, on) in vis.unix.iter().enumerate() {
            if *on {
                used += w[11 + i];
            }
        }
        used
    }

    /// The details columns after Name, sideways: how wide they are together, and how much of
    /// that the pane shows beside the Name column (which keeps 180 px). More than it shows is
    /// scrolled to (`h_off`).
    fn sideways_room(&self, cx: &App) -> (f32, f32) {
        let used = self.used_width(cx);
        let avail = f32::from(self.content_width) - 20.;
        (used, (avail - NAME_MIN).max(0.).min(used))
    }

    /// How far the columns after Name can be scrolled sideways (0: they all fit).
    fn sideways_most(&self, cx: &App) -> f32 {
        let (used, shown) = self.sideways_room(cx);
        (used - shown).max(0.)
    }

    /// Scrolls the columns after Name sideways to `x` (a wheel, the bar).
    fn scroll_sideways_to(&mut self, x: f32, cx: &mut Context<Self>) {
        let x = x.clamp(0., self.sideways_most(cx)).round();
        if (x - self.h_off).abs() >= 0.5 {
            self.h_off = x;
            cx.notify();
        }
    }

    /// The details list's sideways scrollbar, under the columns after Name, while they don't
    /// all fit. Its thumb is dragged; a click on the track puts the thumb's middle there.
    fn sideways_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::sidebar_tree::{BAR_H, bar_thumb};
        let (used, shown) = self.sideways_room(cx);
        let most = (used - shown).max(0.);
        if most < 1. {
            return None;
        }
        let (start, share) = bar_thumb(self.h_off.clamp(0., most), most, shown);
        let (track, grab) = (self.hbar_track.clone(), self.hbar_grab.clone());
        let probe = canvas(
            {
                let track = track.clone();
                move |b, _, _| track.set((f32::from(b.origin.x), f32::from(b.size.width)))
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let (thumb, thumb_hover) = (p.text_tertiary.opacity(0.55), p.text_secondary.opacity(0.8));
        let thumb_el = div()
            .id("list-sideways-thumb")
            .group("list-sideways-thumb")
            .absolute()
            .top_0()
            .h_full()
            .left(relative(start))
            .w(relative(share))
            .flex()
            .items_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_drag(SidewaysDrag, move |_, at: gpui_kit::Point<Pixels>, _, cx| {
                grab.set(f32::from(at.x));
                cx.new(|_| ColumnGhost)
            })
            .child(div().w_full().h(px(4.)).rounded_full().bg(thumb).group_hover("list-sideways-thumb", move |s| s.h(px(6.)).bg(thumb_hover)));
        Some(
            div()
                .id("list-sideways-bar")
                .absolute()
                .left(px(10. + NAME_MIN))
                .right(px(10.))
                .bottom_0()
                .h(px(BAR_H))
                .occlude()
                .child(probe)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let (left, wide) = track.get();
                        if wide > 1. {
                            let at = f32::from(ev.position.x) - left - wide * share / 2.;
                            this.slide_sideways_bar(at, wide, cx);
                        }
                    }),
                )
                .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<SidewaysDrag>, _, cx| {
                    let (left, wide) = (f32::from(ev.bounds.origin.x), f32::from(ev.bounds.size.width));
                    let at = f32::from(ev.event.position.x) - left - this.hbar_grab.get();
                    this.slide_sideways_bar(at, wide, cx);
                }))
                .child(thumb_el)
                .into_any_element(),
        )
    }

    /// The bar's thumb was put `left` pixels into its track `track` wide: the columns go there.
    fn slide_sideways_bar(&mut self, left: f32, track: f32, cx: &mut Context<Self>) {
        let (used, shown) = self.sideways_room(cx);
        let most = (used - shown).max(0.);
        let to = crate::sidebar_tree::bar_slide(left, track, most, shown);
        self.scroll_sideways_to(to, cx);
    }

    fn render_header(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let w = self.col_widths(cx);
        let search = self.is_search();
        // drag handle on a column's left edge: dragging left widens it (the name column gives way)
        let order = col_order(&cx.global::<crate::settings::Settings>().columns.order);
        let handle = |ix: usize, cx: &mut Context<Self>| {
            div()
                .id(("col-resize", ix))
                .absolute()
                .left(px(-4.))
                .top_0()
                .h_full()
                .w(px(8.))
                .cursor_col_resize()
                .child(div().mx_auto().w(px(1.)).h_full().bg(p.divider))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        // a double click fits the column to what's in it, as Excel does
                        if ev.click_count == 2 {
                            this.col_drag = None;
                            this.fit_column(ix, window, cx);
                            return;
                        }
                        let cur = this.col_widths(cx)[ix];
                        this.col_drag = Some((ix, f32::from(ev.position.x), cur));
                    }),
                )
                .on_drag(ColumnResize, |_, _, _, cx| cx.new(|_| ColumnGhost))
        };
        let vis = self.visible_cols(cx);
        let (show_tags, show_git, show_sync) = (vis.tags, vis.git, vis.sync);
        // columns that don't sort: plain label + resize handle
        let plain = |id: &'static str, label: &'static str, width: f32| {
            h_flex()
                .id(id)
                .h_full()
                .px_2()
                .items_center()
                .w(px(width))
                .flex_shrink_0()
                .overflow_hidden()
                .text_color(p.text_secondary)
                .child(div().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().child(label))
                .relative()
        };
        let col = |id: &'static str, label: &'static str, key: SortKey, w: Option<Pixels>, right: bool, cx: &mut Context<Self>| {
            let place = self.sort.place_of(&self.sort_then, key);
            let active = place.is_some();
            let mut d = h_flex()
                .id(id)
                .h_full()
                .px_2()
                .gap_1()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .cursor_pointer()
                .hover(|s| s.bg(p.hover))
                .text_color(if active { p.text } else { p.text_secondary })
                .when(right, |d| d.justify_end())
                .overflow_hidden()
                .child(div().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().child(label))
                .when_some(place, |d, place| d.child(self.sort_mark(place, p)))
                // (Shift: one more column in the sort, or flips the direction of one that is)
                .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                    if ev.modifiers().shift { this.set_sort_added(key, cx) } else { this.set_sort(key, cx) }
                }));
            d = match w {
                Some(w) => d.w(w).flex_shrink_0(),
                None => d.flex_1().min_w(px(180.)),
            };
            d
        };
        h_flex()
            .h(px(30.))
            .px(px(10.))
            .overflow_hidden()
            .text_xs()
            .border_b_1()
            .border_color(p.divider)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let me = cx.entity().downgrade();
                    let fit = crate::fluent_menu::Item::action(t!("Size all columns to fit"), crate::fluent_menu::MenuIcon::Lucide(L::MoveHorizontal), move |window, cx| {
                        let _ = me.update(cx, |v, cx| v.fit_all_columns(window, cx));
                    });
                    crate::fluent_menu::show(crate::fluent_menu::Menu { quick: Vec::new(), items: vec![fit] }, window.mouse_position(), window, cx);
                }),
            )
            .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ColumnResize>, _, cx| {
                let Some((ix, sx, sw)) = this.col_drag else { return };
                let mut w = this.col_widths(cx);
                // the columns after Name scroll sideways: a column may grow past the pane's edge
                w[ix] = (sw - (f32::from(e.event.position.x) - sx)).clamp(70., 1000.).round();
                this.col_live = Some(w);
                this.schedule_col_save(cx);
                cx.notify();
            }))
            .child(col("h-name", t!("Name"), SortKey::Name, None, false, cx))
            // the columns after Name: clipped to what the pane shows and scrolled sideways as the
            // rows are (Name stands still)
            .child(div().h_full().flex().flex_shrink(1.).min_w_0().overflow_hidden().child(h_flex().h_full().flex_shrink_0().relative().left(px(-self.h_off)).children({
                // in the order the user dragged them to: a header picked up and dropped on
                // another takes its place
                let mut cells: Vec<(ColKey, Stateful<Div>)> = Vec::new();
                if show_tags {
                    cells.push((ColKey::Tags, plain("h-tags", t!("File tag"), w[4]).child(handle(4, cx))));
                }
                if show_git {
                    cells.push((ColKey::Git, plain("h-git", t!("Git status"), w[5]).child(handle(5, cx))));
                }
                if show_sync {
                    cells.push((ColKey::Sync, plain("h-sync", t!("Sync status"), w[6]).child(handle(6, cx))));
                }
                let commit = [("h-gmsg", t!("Last commit message")), ("h-gauth", t!("Commit author")), ("h-gdate", t!("Commit date")), ("h-ghash", t!("Commit hash"))];
                for (i, (id, label)) in commit.into_iter().enumerate() {
                    if vis.commit[i] {
                        cells.push((ColKey::commit(i), plain(id, label, w[7 + i]).child(handle(7 + i, cx))));
                    }
                }
                let unix = [("h-owner", t!("Owner"), SortKey::Owner), ("h-group", t!("Group"), SortKey::Group), ("h-perms", t!("Permissions"), SortKey::Permissions)];
                for (i, (id, label, key)) in unix.into_iter().enumerate() {
                    if vis.unix[i] {
                        cells.push((ColKey::unix(i), col(id, label, key, Some(px(w[11 + i])), false, cx).relative().child(handle(11 + i, cx))));
                    }
                }
                if vis.modified {
                    cells.push((ColKey::Modified, col("h-mod", t!("Date modified"), SortKey::Modified, Some(px(w[0])), false, cx).relative().child(handle(0, cx))));
                }
                if vis.created {
                    cells.push((ColKey::Created, col("h-created", t!("Date created"), SortKey::Created, Some(px(w[1])), false, cx).relative().child(handle(1, cx))));
                }
                if vis.kind {
                    let c = col("h-type", if search { t!("Location") } else { t!("Type") }, SortKey::Type, Some(self.type_col_w(cx)), false, cx).relative();
                    cells.push((ColKey::Kind, if search { c } else { c.child(handle(2, cx)) }));
                }
                if vis.size {
                    cells.push((ColKey::Size, col("h-size", t!("Size"), SortKey::Size, Some(px(w[3])), true, cx).relative().child(handle(3, cx))));
                }
                let (drop_bg, drop_line) = (p.hover, p.accent);
                let cells: Vec<(ColKey, AnyElement)> = cells
                    .into_iter()
                    .map(|(k, c)| {
                        let c = c
                            .on_drag(ColumnMove(k), |_, _, _, cx| cx.new(|_| ColumnGhost))
                            .drag_over::<ColumnMove>(move |s, _, _, _| s.bg(drop_bg).border_l_2().border_color(drop_line))
                            .on_drop(cx.listener(move |this, m: &ColumnMove, _, cx| this.move_column(m.0, k, cx)));
                        (k, c.into_any_element())
                    })
                    .collect();
                in_col_order(&order, cells)
            })))
    }

    /// The text column `ix` shows for entry `ei`, and what goes before it (a tag's dot, the
    /// sync icon), px. Empty where the cell is.
    fn cell_text(&self, ix: usize, ei: u32, cx: &App) -> (String, f32) {
        let e = &self.entries[ei as usize];
        let prefs = cx.global::<crate::settings::Settings>();
        match ix {
            0 => (format::datetime(e.modified_ms), 0.),
            1 => (format::datetime(e.created_ms), 0.),
            2 => (icons::type_label(e).to_string(), 0.),
            3 if !e.is_dir() => (format::size(e.size), 0.),
            3 => {
                let on_disk = prefs.folder_size_on_disk;
                let known = self.path_of(ei).and_then(|p| self.folder_sizes.get(&p).map(|s| s.text(on_disk)));
                (known.unwrap_or_default(), 0.)
            }
            4 => {
                let store = &cx.global::<crate::tags::Tags>().0;
                let first = self.path_of(ei).and_then(|p| store.tags_of(&p).first().and_then(|id| store.def(*id)).map(|d| crate::i18n::td(&d.name).to_string()));
                first.map_or((String::new(), 0.), |n| (n, 12.))
            }
            5 => {
                let st = self.git.as_ref().and_then(|g| rf_linux::git::state_for_child(g, self.parent_of(ei)?, &e.name));
                (st.map(git_label).unwrap_or("").to_string(), 0.)
            }
            6 => {
                const PINNED: u32 = 0x80000;
                let label = if e.is_cloud_placeholder() {
                    t!("Online-only")
                } else if e.attrs & PINNED != 0 {
                    t!("Always keep on this device")
                } else {
                    t!("Available on this device")
                };
                (label.to_string(), 18.)
            }
            7..=10 => {
                let c = self.git_commits.as_ref().filter(|_| self.parent_of(ei) == self.location().path()).and_then(|m| m.get(&*e.name));
                let text = match (ix, c) {
                    (_, None) => String::new(),
                    (7, Some(c)) => c.message.clone(),
                    (8, Some(c)) => c.author.clone(),
                    (9, Some(c)) => format::datetime(c.time_ms),
                    (_, Some(c)) => c.sha.clone(),
                };
                (text, 0.)
            }
            _ if e.mode == 0 => (String::new(), 0.),
            11 => (rf_linux::perms::user_label(e.uid).to_string(), 0.),
            12 => (rf_linux::perms::group_label(e.gid).to_string(), 0.),
            _ => (rf_linux::perms::mode_string(e.mode).to_string(), 0.),
        }
    }

    /// Double click on a column's resize handle: the column takes the width of its widest
    /// entry or its header, whichever is wider (the first 5,000 items are measured).
    /// A drag over the list, `speed` px a frame from [`drag_edge_speed`] (0: away from the
    /// edges). Near an edge the list scrolls by itself while the drag stays there, so a file
    /// can be dropped on a folder further down a long list (the wheel doesn't turn during a
    /// drag). The scroll runs on its own timer and stops once no drag event has come for a
    /// moment: the drag left the list or ended.
    fn drag_near_edge(&mut self, speed: f32, window: &mut Window, cx: &mut Context<Self>) {
        if speed == 0. {
            self.drag_edge = None;
            return;
        }
        let running = self.drag_edge.is_some();
        self.drag_edge = Some((speed, Instant::now()));
        if running || self.view_mode == ViewMode::Columns {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                let go = this
                    .update(cx, |v, cx| {
                        let Some((speed, seen)) = v.drag_edge else { return false };
                        if seen.elapsed() > std::time::Duration::from_millis(300) {
                            v.drag_edge = None;
                            return false;
                        }
                        let handle = v.scroll.0.borrow().base_handle.clone();
                        let (off, max) = (handle.offset(), handle.max_offset());
                        let y = (f32::from(off.y) - speed).clamp(-f32::from(max.y), 0.);
                        if (y - f32::from(off.y)).abs() > f32::EPSILON {
                            handle.set_offset(point(off.x, px(y)));
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        })
        .detach();
    }

    fn fit_column(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mut w = self.col_widths(cx);
        w[ix] = self.fit_width(ix, window, cx);
        self.col_live = Some(w);
        self.schedule_col_save(cx);
        cx.notify();
    }

    /// Every shown column after Name fitted to its contents at once (the header's right-click
    /// menu). Name fills the rest of the row anyway.
    fn fit_all_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let v = self.visible_cols(cx);
        let shown = [v.modified, v.created, v.kind, v.size, v.tags, v.git, v.sync]
            .into_iter()
            .chain(v.commit)
            .chain(v.unix);
        let mut w = self.col_widths(cx);
        for (ix, on) in shown.enumerate() {
            if on {
                w[ix] = self.fit_width(ix, window, cx);
            }
        }
        self.col_live = Some(w);
        self.schedule_col_save(cx);
        cx.notify();
    }

    /// The width column `ix` needs for its title and its widest entry, px.
    fn fit_width(&self, ix: usize, window: &mut Window, cx: &App) -> f32 {
        let rem = f32::from(window.rem_size());
        let font = window.text_style().font();
        let measure = |s: &str, size: f32, mono: bool| -> f32 {
            if s.is_empty() {
                return 0.;
            }
            let mut f = font.clone();
            if mono {
                f.family = "monospace".into();
            }
            let run = TextRun { len: s.len(), font: f, color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
            f32::from(window.text_system().shape_line(s.to_string().into(), px(size), &[run], None).width)
        };
        let header = match ix {
            0 => t!("Date modified"),
            1 => t!("Date created"),
            2 => t!("Type"),
            3 => t!("Size"),
            4 => t!("File tag"),
            5 => t!("Git status"),
            6 => t!("Sync status"),
            7 => t!("Last commit message"),
            8 => t!("Commit author"),
            9 => t!("Commit date"),
            10 => t!("Commit hash"),
            11 => t!("Owner"),
            12 => t!("Group"),
            _ => t!("Permissions"),
        };
        // the label, and the sort arrow it may carry
        let mut widest = measure(header, rem * 0.75, false) + 16.;
        let mut seen = HashSet::new();
        for &ei in self.visible.iter().take(5000) {
            let (text, before) = self.cell_text(ix, ei, cx);
            if seen.insert(text.clone()) || before > 0. {
                widest = widest.max(before + measure(&text, rem * 0.875, ix == 13));
            }
        }
        // the cell's padding, and a little room so the text isn't cut by a pixel
        (widest + 16. + 6.).clamp(70., 1000.).round()
    }

    /// A column header dropped on another: it takes that one's place, and the order is saved.
    fn move_column(&mut self, from: ColKey, to: ColKey, cx: &mut Context<Self>) {
        if from == to {
            return;
        }
        let order = col_moved(&col_order(&cx.global::<crate::settings::Settings>().columns.order), from, to);
        let names: Vec<String> = order.iter().map(|k| k.name().to_string()).collect();
        crate::settings::update(cx, |s| s.columns.order = names);
        cx.notify();
    }

    /// Writes dragged column widths to Settings once the drag pauses (a save per move would
    /// rewrite settings.toml dozens of times a second).
    fn schedule_col_save(&mut self, cx: &mut Context<Self>) {
        self.col_save_gen += 1;
        let generation = self.col_save_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
            let _ = this.update(cx, |v, cx| {
                if v.col_save_gen != generation {
                    return;
                }
                if let Some(w) = v.col_live.take() {
                    v.col_drag = None;
                    crate::settings::update(cx, |s| {
                        s.columns.widths = [w[0], w[1], w[2], w[3]].map(|x| x as u16);
                        s.columns.extra_widths = [w[4], w[5], w[6]].map(|x| x as u16);
                        s.columns.git_widths = [w[7], w[8], w[9], w[10]].map(|x| x as u16);
                        s.columns.unix_widths = [w[11], w[12], w[13]].map(|x| x as u16);
                    });
                }
            });
        })
        .detach();
    }

    fn render_rows(&mut self, range: std::ops::Range<usize>, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = Palette::for_window(window);
        // the marks of a compared split tab (Shift+F2)
        let compare_marks = self.compare_marks(cx);
        let h_off = self.h_off;
        let drop_bg = p.selection;
        let drop_border = p.accent;
        let search_mode = self.is_search();
        let prefs = cx.global::<crate::settings::Settings>();
        let show_ext = prefs.show_extensions;
        let checkboxes = prefs.show_checkboxes;
        let hover_select = prefs.select_on_hover;
        // folders inside an archive have no size of their own to measure
        let measurable = !self.location().path().is_some_and(crate::archive_view::is_browsable_path);
        let folder_sizes = prefs.calculate_folder_sizes;
        let on_disk = prefs.folder_size_on_disk;
        let order = col_order(&prefs.columns.order);
        let vis = self.visible_cols(cx);
        let show_date = vis.modified;
        let show_created = vis.created;
        let show_type = vis.kind;
        let show_size = vis.size;
        let type_w = self.type_col_w(cx);
        let cw = self.col_widths(cx);
        let grouped = self.grouped();
        let row_h = self.row_h();
        let (col_tags, col_git, col_sync) = (vis.tags, vis.git, vis.sync);
        let tree_on = self.tree_on(cx);
        let mut out = Vec::with_capacity(range.len());
        for r in range {
            let vi = if grouped {
                match self.rows.get(r).cloned() {
                    Some(Row::Item(vi)) => vi,
                    Some(Row::Header(label, n)) => {
                        let key = label.to_string();
                        out.push(
                            h_flex()
                                .id(("grp", r))
                                .w_full()
                                .h(row_h)
                                .px_2()
                                .pt_2()
                                .gap_2()
                                .items_center()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_secondary)
                                .cursor_pointer()
                                .hover(|s| s.text_color(p.text))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _, cx| this.select_group(&key, cx)))
                                .child(self.group_arrow(&label, cx))
                                .child(crate::i18n::td(&label))
                                .child(div().text_color(p.text_tertiary).child(format!("{n}")))
                                .child(div().flex_1().h(px(1.)).bg(p.divider))
                                .into_any_element(),
                        );
                        continue;
                    }
                    None => break,
                }
            } else {
                r
            };
            let Some(&ei) = self.visible.get(vi) else { break };
            // Folder sizes: every visible one with Settings → "Calculate folder sizes", otherwise
            // only those clicked ("Boyutu hesapla"); measured in the background.
            let dir_path = (show_size && measurable && self.entries[ei as usize].is_dir()).then(|| self.path_of(ei)).flatten();
            let dir_size: Option<String> = dir_path.clone().and_then(|p| {
                if folder_sizes {
                    Some(self.folder_size(p, cx).text(on_disk))
                } else {
                    self.folder_sizes.get(&p).map(|s| s.text(on_disk))
                }
            });
            let calc_link = dir_path.filter(|_| dir_size.is_none());
            let e = &self.entries[ei as usize];
            let selected = self.selected.contains(&ei);
            let is_cursor = self.cursor == Some(vi);
            let cat = icons::category(e);
            let dim = e.is_hidden() || e.is_cloud_placeholder() || (crate::cut_marks::any() && self.path_of(ei).is_some_and(|p| crate::cut_marks::is_cut(&p)));
            let name: SharedString = shown_name(e, show_ext).into();
            let a11y_name = name.clone();
            let shell_icon = self
                .parent_of(ei)
                .map(|d| d.to_path_buf())
                .and_then(|d| self.images.update(cx, |c, cx| c.icon(&d, e, cx)));
            let git_state = self.git.as_ref().and_then(|g| rf_linux::git::state_for_child(g, self.parent_of(ei)?, &e.name));
            let git_cell = col_git.then(|| {
                let (label, color) = match git_state {
                    Some(st) => (git_label(st), git_style(st).1),
                    None => ("", p.text_secondary),
                };
                div().w(px(cw[5])).flex_shrink_0().px_2().text_color(color).whitespace_nowrap().overflow_hidden().text_ellipsis().child(label)
            });
            let git_badge = (!col_git).then_some(()).and(self.git.as_ref()).and_then(|g| {
                let dir = self.parent_of(ei)?;
                let st = rf_linux::git::state_for_child(g, dir, &e.name)?;
                let (letter, color) = git_style(st);
                Some(
                    div()
                        .flex_shrink_0()
                        .px_1()
                        .rounded(px(3.))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color)
                        .child(letter),
                )
            });
            // commit columns: only for the current folder's own children
            let commit = vis
                .commit
                .iter()
                .any(|&b| b)
                .then_some(self.git_commits.as_ref())
                .flatten()
                .filter(|_| self.parent_of(ei) == self.location().path())
                .and_then(|m| m.get(&*e.name));
            let commit_cells: Vec<AnyElement> = (0..4)
                .filter(|&i| vis.commit[i])
                .map(|i| {
                    let text: String = match (i, commit) {
                        (_, None) => String::new(),
                        (0, Some(c)) => c.message.clone(),
                        (1, Some(c)) => c.author.clone(),
                        (2, Some(c)) => format::datetime(c.time_ms),
                        (_, Some(c)) => c.sha.clone(),
                    };
                    div()
                        .w(px(cw[7 + i]))
                        .flex_shrink_0()
                        .px_2()
                        .text_color(p.text_secondary)
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(text)
                        .into_any_element()
                })
                .collect();
            // owner, group, permissions (empty where an item has none: inside an archive)
            let unix_cells: Vec<AnyElement> = (0..3)
                .filter(|&i| vis.unix[i])
                .map(|i| {
                    let text: SharedString = match i {
                        _ if e.mode == 0 => SharedString::default(),
                        0 => rf_linux::perms::user_label(e.uid).to_string().into(),
                        1 => rf_linux::perms::group_label(e.gid).to_string().into(),
                        _ => rf_linux::perms::mode_string(e.mode).into(),
                    };
                    div()
                        .w(px(cw[11 + i]))
                        .flex_shrink_0()
                        .px_2()
                        .text_color(p.text_secondary)
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .when(i == 2, |d| d.font_family("monospace"))
                        .child(text)
                        .into_any_element()
                })
                .collect();
            let tag_cell = col_tags.then(|| {
                let store = &cx.global::<crate::tags::Tags>().0;
                let ids: Vec<u32> = self.path_of(ei).map(|path| store.tags_of(&path).to_vec()).unwrap_or_default();
                let mut cell = h_flex().w(px(cw[4])).flex_shrink_0().px_2().gap_1().items_center().overflow_hidden().text_color(p.text_secondary);
                for (i, id) in ids.iter().enumerate() {
                    if let Some(d) = store.def(*id) {
                        cell = cell.child(div().size(px(8.)).flex_shrink_0().rounded_full().bg(crate::tags::color(d.color)));
                        if i == 0 {
                            cell = cell.child(div().whitespace_nowrap().overflow_hidden().text_ellipsis().child(crate::i18n::td(&d.name)));
                        }
                    }
                }
                cell
            });
            let tag_dots = (!col_tags).then_some(()).and(self.path_of(ei)).and_then(|path| {
                let store = &cx.global::<crate::tags::Tags>().0;
                let ids = store.tags_of(&path);
                (!ids.is_empty()).then(|| {
                    let mut row = h_flex().gap_0p5().flex_shrink_0();
                    for id in ids {
                        if let Some(d) = store.def(*id) {
                            row = row.child(div().size(px(8.)).rounded_full().bg(crate::tags::color(d.color)));
                        }
                    }
                    row
                })
            });
            // OneDrive & co. (Files' sync status): online-only = cloud, always kept here = check
            let sync_cell = col_sync.then(|| {
                const PINNED: u32 = 0x80000;
                let (icon, color, label) = if e.is_cloud_placeholder() {
                    (Some(L::Cloud), p.accent, t!("Online-only"))
                } else if e.attrs & PINNED != 0 {
                    (Some(L::CircleCheck), gpui_kit::rgb(0x2EA043).into(), t!("Always keep on this device"))
                } else {
                    (Some(L::CircleCheck), p.text_tertiary, t!("Available on this device"))
                };
                h_flex()
                    .w(px(cw[6]))
                    .flex_shrink_0()
                    .px_2()
                    .gap_1()
                    .items_center()
                    .overflow_hidden()
                    .text_color(p.text_secondary)
                    .children(icon.map(|ic| Icon::new(ic).size(px(14.)).text_color(color)))
                    .child(div().whitespace_nowrap().overflow_hidden().text_ellipsis().child(label))
            });
            let cloud_badge = if col_sync { None } else {
                const PINNED: u32 = 0x80000;
                let (icon, color, tip) = if e.is_cloud_placeholder() {
                    (Some(L::Cloud), p.accent, t!("Online-only"))
                } else if e.attrs & PINNED != 0 {
                    (Some(L::CircleCheck), gpui_kit::rgb(0x2EA043).into(), t!("Always keep on this device"))
                } else {
                    (None, p.text, "")
                };
                icon.map(|ic| {
                    div()
                        .id(("cloud", vi))
                        .flex_shrink_0()
                        .px_1()
                        .child(Icon::new(ic).size(px(14.)).text_color(color))
                        .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(w, cx))
                })
            };
            let rename_input = self.renaming.as_ref().filter(|(i, _)| *i == ei).map(|(_, inp)| inp.clone());
            let name_el: AnyElement = match rename_input {
                // the box grows to the left (border + padding) so the text keeps its place
                Some(inp) => div()
                    .flex_1()
                    .h(px(24.))
                    .ml(px(-RENAME_INSET))
                    .px(px(RENAME_INSET - 1.))
                    .rounded(px(4.))
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.accent)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .key_context("RenameBox")
                    .map(rename_box_keys)
                    .child(gpui_kit::component::input::Input::new(&inp).appearance(false).small().px_0())
                    .into_any_element(),
                None => div()
                    .min_w_0()
                    .flex_shrink(1.)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .when(dim, |d| d.opacity(0.6))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, _| this.name_hit = true))
                    .child(name)
                    .into_any_element(),
            };
            let row = h_flex()
                .id(("row", vi))
                // For a screen reader the list is a ListBox and a row a ListBoxOption: the name is the row's label, what it is, its
                // size and date follow as its description, and the row with the keyboard focus is the active descendant, so an arrow
                // key is announced. (A table would read every cell of the row on every move; the columns are only a layout of the item.)
                .role(Role::ListBoxOption)
                .aria_label(a11y_name.clone())
                .aria_description(a11y_item_description(e, dir_size.as_deref()))
                .aria_selected(selected)
                .when(is_cursor, |d| d.aria_active_descendant())
                .group("rowgrp")
                .h(row_h)
                .w_full()
                .px(px(4.))
                .rounded(theme::RADIUS_SM)
                .items_center()
                .text_sm()
                .relative()
                .when(selected, |d| d.bg(p.selection).child(theme::selection_pill(&p)))
                .when(!selected, |d| d.hover(|s| s.bg(p.hover)))
                .when(cursor_outline(is_cursor, selected, self.selected.len(), self.tc_on), |d| {
                    d.border_1().border_color(p.selection_border)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| this.on_row_mouse_down(vi, ev, window, cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| this.on_row_right_down(vi, window, cx)),
                )
                .when(e.is_dir(), |d| {
                    spring_target(d, self.path_of(ei), drop_bg, drop_border, cx)
                        .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                            if let Some(dest) = this.drop_target_row(ei) {
                                this.drop_into(dest, paths, cx);
                            }
                        }))
                })
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        let Some(&ei) = this.visible.get(vi) else { return };
                        if this.entries[ei as usize].is_dir() {
                            if let Some(p) = this.path_of(ei) {
                                cx.emit(FolderEvent::OpenInNewTab(Location::Path(p)));
                            }
                        }
                    }),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(180.))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .overflow_hidden()
                        // folders open in place: indented under theirs, an arrow on each folder
                        .when(tree_on, |d| {
                            let depth = self.depth_of(ei) as f32;
                            let is_dir = e.is_dir();
                            let open = is_dir && self.is_open(ei);
                            d.child(
                                div()
                                    .id(("twisty", vi))
                                    .ml(px(depth * TREE_INDENT))
                                    .size(px(16.))
                                    .mr(px(-4.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(3.))
                                    .when(is_dir, |d| {
                                        d.text_color(p.text_secondary)
                                            .hover(|s| s.text_color(p.text).bg(p.hover))
                                            .child(Icon::new(if open { L::ChevronDown } else { L::ChevronRight }).size(px(12.)))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_open(ei, cx);
                                                }),
                                            )
                                    }),
                            )
                        })
                        // Settings → "Show checkboxes when selecting items"
                        .when(checkboxes, |d| {
                            d.child(
                                div()
                                    .id(("chk", vi))
                                    .size(px(16.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .border_1()
                                    .when(selected, |d| d.bg(p.accent).border_color(p.accent))
                                    .when(!selected, |d| d.border_color(p.text_tertiary).invisible().group_hover("rowgrp", |s| s.visible()))
                                    .when(selected, |d| d.child(Icon::new(L::Check).size(px(11.)).text_color(p.accent_text)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            let Some(&ei) = this.visible.get(vi) else { return };
                                            if !this.selected.remove(&ei) {
                                                this.selected.insert(ei);
                                            }
                                            this.cursor = Some(vi);
                                            this.anchor = Some(vi);
                                            cx.notify();
                                        }),
                                    ),
                            )
                        })
                        .child(match &shell_icon {
                            Some(im) => img(im.clone()).size(px(16.)).flex_shrink_0().into_any_element(),
                            None => Icon::new(icons::icon_for(cat))
                                .size(px(16.))
                                .flex_shrink_0()
                                .text_color(theme::kind_color(cat, p.dark))
                                .into_any_element(),
                        })
                        .child(name_el)
                        // a symbolic link: a small badge, as other file managers show
                        .children(e.is_symlink().then(|| Icon::new(L::Link).size(px(12.)).flex_shrink_0().text_color(p.text_secondary)))
                        // encrypted: an archive member that needs a password, or an EFS file
                        .children((e.attrs & rf_core::attrs::ENCRYPTED != 0).then(|| Icon::new(L::Lock).size(px(12.)).flex_shrink_0().text_color(p.text_secondary)))
                        .children(tag_dots)
                        .children(git_badge)
                        .children(compare_marks.as_ref().and_then(|m| self.compare_mark_of(m, ei)).map(|m| compare::badge(m, vi)))
                        .child(div().flex_1())
                        .children(cloud_badge),
                )
                // the columns after Name, in the order their headers were dragged to
                // clipped to what the pane shows and scrolled sideways with the header
                .child(div().h_full().flex().items_center().flex_shrink(1.).min_w_0().overflow_hidden().child(h_flex().h_full().items_center().flex_shrink_0().relative().left(px(-h_off)).children({
                    let mut cells: Vec<(ColKey, AnyElement)> = Vec::new();
                    cells.extend(tag_cell.map(|c| (ColKey::Tags, c.into_any_element())));
                    cells.extend(git_cell.map(|c| (ColKey::Git, c.into_any_element())));
                    cells.extend(sync_cell.map(|c| (ColKey::Sync, c.into_any_element())));
                    cells.extend((0..4).filter(|&i| vis.commit[i]).map(ColKey::commit).zip(commit_cells));
                    cells.extend((0..3).filter(|&i| vis.unix[i]).map(ColKey::unix).zip(unix_cells));
                    if show_date {
                        cells.push((ColKey::Modified, {
                            div()
                                .w(px(cw[0]))
                                .flex_shrink_0()
                                .px_2()
                                .text_color(p.text_secondary)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(format::datetime(e.modified_ms))
                        }.into_any_element()));
                    }
                    if show_created {
                        cells.push((ColKey::Created, {
                            div()
                                .w(px(cw[1]))
                                .flex_shrink_0()
                                .px_2()
                                .text_color(p.text_secondary)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(format::datetime(e.created_ms))
                        }.into_any_element()));
                    }
                    if show_type {
                        cells.push((ColKey::Kind, div()
                        .w(type_w)
                        .flex_shrink_0()
                        .px_2()
                        .text_color(p.text_secondary)
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(if search_mode {
                            self.parent_of(ei).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
                        } else {
                            icons::type_label(e)
                        }).into_any_element()));
                    }
                    if show_size {
                        let cell = div().w(px(cw[3])).flex_shrink_0().px_2().flex().justify_end().whitespace_nowrap().overflow_hidden();
                        let cell = match calc_link {
                            // "Boyutu hesapla": measures just this folder (doesn't select the row)
                            Some(dir) => cell.child(
                                div()
                                    .id(("calc-size", vi))
                                    .text_xs()
                                    .text_color(p.text_tertiary)
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(p.accent).underline())
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(t!("Calculate size"))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.folder_size(dir.clone(), cx);
                                            cx.notify();
                                        }),
                                    ),
                            ),
                            None => {
                                let text = if !e.is_dir() { format::size(e.size) } else { dir_size.clone().unwrap_or_default() };
                                cell.text_color(p.text_secondary).child(text)
                            }
                        };
                        cells.push((ColKey::Size, cell.into_any_element()));
                    }
                    in_col_order(&order, cells)
                })))
                // Settings → "Select files and folders on hover"
                .when(hover_select, |row| {
                    row.on_hover(cx.listener(move |this, on: &bool, _, cx| {
                        if *on && this.drag_origin.is_none() && this.marquee.is_none() && this.renaming.is_none() {
                            this.select_only(vi);
                            cx.notify();
                        }
                    }))
                });
            let row = self.draggable(row, ei, cx);
            out.push(row.into_any_element());
        }
        out
    }

    /// A search that found nothing. A name search offers to look inside the files instead.
    fn empty_search(&self, p: &Palette, root: PathBuf, query: String, cx: &mut Context<Self>) -> AnyElement {
        let lower = rf_core::entry::fold_case(&query);
        if rf_linux::content_search::content_query(&query).is_some() {
            return empty_state(p, L::FileSearch, t!("No files contain this text").to_string(), "").into_any_element();
        }
        let state = empty_state(p, L::Search, t!("No matching items").to_string(), "");
        if lower.starts_with("tag:") || lower.starts_with("etiket:") {
            return state.into_any_element();
        }
        state
            .child(
                h_flex()
                    .id("search-contents")
                    .mt_2()
                    .h(px(30.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .text_sm()
                    .bg(p.hover)
                    .hover(|s| s.bg(p.pressed))
                    .cursor_pointer()
                    .child(Icon::new(L::FileSearch).size(px(14.)))
                    .child(t!("Search inside files"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.navigate(Location::Search { root: root.clone(), query: format!("content:{}", query.trim()) }, cx)
                    })),
            )
            .child(div().text_xs().text_color(p.text_tertiary).child(t!("Tip: start a search with \"content:\" to look inside files")))
            .into_any_element()
    }

    fn render_details(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let count = self.visible.len();
        let list_rows_before = std::mem::take(&mut self.list_rows);
        let mut side_bar = false;
        // every group folded leaves no items but the headers: not an empty folder
        let empty = count == 0 && self.rows.is_empty();
        // Details and Grid get a scrollbar over the list (Columns has one list per column).
        let mut list_body = false;
        // Columns keep their place for an empty folder (and a slow one): the open folder's column
        // says so, the others stay
        let columns = self.view_mode == ViewMode::Columns && self.current_dir().is_some() && !self.is_search();
        let body: AnyElement = if let Some(err) = &self.error {
            empty_state(p, L::TriangleAlert, crate::i18n::td(err), t!("Couldn't open folder")).into_any_element()
        } else if !columns && empty && self.loading && self.load_started.elapsed() >= SLOW_LOAD {
            empty_state(p, L::LoaderCircle, t!("Loading…").to_string(), "").into_any_element()
        } else if !columns && empty && !self.loading {
            if let Location::Search { root, query } = self.location().clone() {
                self.empty_search(p, root, query, cx)
            } else {
                let msg = if self.filter.query.is_empty() { t!("This folder is empty") } else { t!("No matching items") };
                empty_state(p, L::FolderOpen, msg.to_string(), "").into_any_element()
            }
        } else if self.view_mode == ViewMode::Columns {
            self.render_columns(p, cx)
        } else if self.column_list(cx) {
            side_bar = true;
            self.render_column_list(list_rows_before, window, cx)
        } else if self.view_mode == ViewMode::Grid {
            let avail = self.content_width - px(12.);
            let cols = ((avail / (self.grid_tile_w() + GRID_GAP)).floor() as usize).max(1);
            self.grid_cols = cols;
            list_body = true;
            if self.photos() {
                let total = self.photo_layout_now().total;
                uniform_list("photos", total, cx.processor(|this, range, window, cx| this.render_photo_units(range, window, cx)))
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .py_2()
                    .px(px(6.))
                    .into_any_element()
            } else {
                let rows = if self.grid_grouped() { self.grid_units_now().0.len() } else { count.div_ceil(cols) };
                uniform_list("grid", rows, cx.processor(|this, range, window, cx| this.render_grid_rows(range, window, cx)))
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .py_2()
                    .px(px(6.))
                    .into_any_element()
            }
        } else {
            let n_rows = if self.grouped() { self.rows.len() } else { count };
            list_body = true;
            uniform_list("rows", n_rows, cx.processor(|this, range, window, cx| this.render_rows(range, window, cx)))
                .track_scroll(&self.scroll)
                .flex_1()
                .py_1()
                .px(px(6.))
                .into_any_element()
        };
        // Photos: the month and year at the top of the view float at the top right once the list has moved off its first header
        let photo_pill = (list_body && self.photos())
            .then(|| {
                let off = -f32::from(self.scroll.0.borrow().base_handle.offset().y);
                let layout = self.photo_layout_now();
                let label = (off > 8. + photos::UNIT * 9.).then(|| layout.header_at(((off - 8.) / photos::UNIT) as usize).cloned()).flatten()?;
                Some(
                    div()
                        .absolute()
                        .top(px(10.))
                        .right(px(22.))
                        .px_3()
                        .py_1()
                        .rounded_full()
                        .bg(p.card_bg)
                        .border_1()
                        .border_color(p.border)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(crate::i18n::td(&label)),
                )
            })
            .flatten();
        let this = cx.entity();
        let width_probe = canvas(
            move |bounds, window, cx| {
                let changed = this.update(cx, |v, cx| {
                    let changed = v.content_width != bounds.size.width;
                    if changed {
                        v.content_width = bounds.size.width;
                        cx.notify();
                    }
                    changed
                });
                // Width-dependent layout (columns, grid) was built with the old width: redraw.
                if changed {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        // (the pane got wider, a column narrower: the sideways offset stays within what there
        // is to scroll to)
        let details = self.view_mode == ViewMode::Details && list_body;
        self.h_off = if details { self.h_off.clamp(0., self.sideways_most(cx)) } else { 0. };
        let sideways = if details { self.sideways_bar(p, cx) } else { None };
        // Shift and the wheel, or a sideways wheel (a touchpad): the details columns after Name
        // scroll sideways, when there's somewhere to go
        let me = cx.entity().downgrade();
        let wheel = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let side = me.clone();
                window.on_mouse_event(move |ev: &ScrollEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || ev.modifiers.control || !bounds.contains(&ev.position) {
                        return;
                    }
                    let (x, y) = match ev.delta {
                        ScrollDelta::Lines(p) => (p.x * 40., p.y * 40.),
                        ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
                    };
                    let dx = if x != 0. { x } else if ev.modifiers.shift { y } else { 0. };
                    if dx == 0. {
                        return;
                    }
                    let used = side
                        .update(cx, |v, cx| {
                            if v.view_mode != ViewMode::Details || v.sideways_most(cx) < 1. {
                                return false;
                            }
                            let to = v.h_off - dx;
                            v.scroll_sideways_to(to, cx);
                            true
                        })
                        .unwrap_or(false);
                    if used {
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .size_full();
        let header = (self.view_mode == ViewMode::Details).then(|| self.render_header(p, cx));
        let parent_row = self.render_parent_row(p, cx);
        v_flex()
            .size_full()
            .relative()
            .child(width_probe)
            .when(details, |d| d.child(wheel))
            .children(header)
            .child(
                div()
                    .id("rows-bg")
                    // the list a screen reader finds the rows in (Details, Grid and List; the rows say why it is a ListBox)
                    .role(Role::ListBox)
                    .aria_label(t!("File list"))
                    .flex_1()
                    .flex()
                    .flex_col()
                    // asked on the way down: the menu closes itself before the handlers below run
                    .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.press_closes_menu = crate::fluent_menu::is_open(cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus, cx);
                            // in the Columns view, closing a menu leaves the columns alone
                            if this.press_closes_menu && this.view_mode == ViewMode::Columns {
                                return;
                            }
                            if this.side_double(ev.click_count, cx) {
                                return;
                            }
                            // a left click on empty space closes what's right, as ever
                            if this.close_kept_columns() {
                                cx.notify();
                            }
                            // Settings → "Double-click an empty area to go up"
                            if ev.click_count == 2 && cx.global::<crate::settings::Settings>().double_click_up {
                                this.up(cx);
                                return;
                            }
                            if !(ev.modifiers.control || ev.modifiers.shift) && !this.selected.is_empty() {
                                this.selected.clear();
                                cx.notify();
                            }
                            this.begin_marquee(ev);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus, cx);
                            // the columns right of this one stay, though nothing is selected
                            if this.view_mode == ViewMode::Columns {
                                this.col_keep = this.current_dir().map(|d| (d, this.col_shown.clone()));
                            }
                            this.selected.clear();
                            cx.notify();
                            this.show_context_menu(true, window, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        if this.marquee.is_some() {
                            if ev.pressed_button == Some(MouseButton::Left) {
                                this.update_marquee(ev.position, cx);
                            } else {
                                this.marquee = None;
                                cx.notify();
                            }
                            return;
                        }
                        this.on_drag_motion(ev)
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, cx| {
                            this.drag_origin = None;
                            if this.marquee.take().is_some() {
                                cx.notify();
                            }
                        }),
                    )
                    .relative()
                    .children(self.render_marquee(p))
                    .on_drag_move::<ExternalPaths>(cx.listener(|this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                        // every listener hears every move: only over the list
                        let speed = if ev.bounds.contains(&ev.event.position) {
                            drag_edge_speed(f32::from(ev.event.position.y - ev.bounds.top()), f32::from(ev.bounds.size.height))
                        } else {
                            0.
                        };
                        this.drag_near_edge(speed, window, cx);
                    }))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        this.drag_edge = None;
                        if let Some(dir) = this.current_dir() {
                            this.drop_into(dir, paths, cx);
                        }
                    }))
                    .children(parent_row)
                    .child(body)
                    .children(photo_pill)
                    // last child: painted over the list, so its clicks and drags come first. Shown
                    // while scrolling and fading out after, like File Explorer's on Windows 11,
                    // so it doesn't sit over the right-aligned Size column
                    .when(list_body && cx.global::<crate::settings::Settings>().show_scrollbar, |d| {
                        d.child(Scrollbar::vertical(&self.scroll).id("list-scrollbar").mode(ScrollbarMode::Scrolling))
                    })
                    .when(side_bar && cx.global::<crate::settings::Settings>().show_scrollbar, |d| {
                        let base = self.scroll.0.borrow().base_handle.clone();
                        d.child(Scrollbar::horizontal(&base).id("list-hscrollbar").mode(ScrollbarMode::Scrolling))
                    })
                    .children(sideways),
            )
            .into_any_element()
    }

    fn render_home(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let places = self.places.read(cx);
        let pinned = places.pinned.clone();
        let drives = places.drives.clone();
        let offline = places.offline.clone();
        let recent = places.recent.clone();
        let saved_net = places.network.clone();
        let servers = places.servers.clone();
        let card = |id: ElementId| {
            v_flex()
                .id(id)
                .p_3()
                .gap_2()
                .min_w_0()
                .rounded(theme::RADIUS)
                .bg(p.tile_bg)
                .border_1()
                .border_color(p.border)
                .cursor_pointer()
                .hover(|s| s.bg(p.tile_hover))
        };
        let section = |title: &'static str| div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title);

        // equal-width columns: a card alone on the last row is as wide as the others
        let avail = f32::from(self.content_width) - 48.; // p_6 on both sides
        let mut pinned_grid = div().grid().grid_cols(tile_cols(avail, 140., 220., 12.)).gap_3();
        // the home folder first (the Overview page itself is what Windows calls Home)
        if let Some(home) = dirs::home_dir() {
            pinned_grid = pinned_grid.child(
                card("pin-home".into())
                    .child(Icon::new(L::House).size(px(28.)).text_color(p.accent))
                    .child(div().text_sm().child(t!("Home")))
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(Location::Path(home.clone()), cx))),
            );
        }
        for (i, f) in pinned.into_iter().enumerate() {
            let path = f.path.clone();
            pinned_grid = pinned_grid.child(
                card(("pin", i).into())
                    .child(Icon::new(f.icon).size(px(28.)).text_color(p.accent))
                    .child(div().text_sm().child(crate::i18n::td(&f.title)))
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(Location::Path(path.clone()), cx))),
            );
        }

        // network shares get their own section, as in the sidebar
        let cols = tile_cols(avail, 240., 340., 12.);
        let mut drive_grid = div().grid().grid_cols(cols).gap_3();
        let mut net_grid = div().grid().grid_cols(cols).gap_3();
        let mut has_drives = false;
        let mut has_net = false;
        for (i, d) in drives.into_iter().enumerate() {
            let is_share = d.kind == rf_linux::DriveKind::Network;
            let root = d.root.clone();
            let usage_root = d.root.clone();
            let frac = d.used_fraction();
            let bar_color = if frac > 0.9 { p.danger } else { p.accent };
            let unmounted = places::unmounted(&d);
            // a share whose server doesn't answer (away from home)
            let offline_at = offline.get(&d.root).cloned();
            let tile =
                card(("drive", i).into())
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(Icon::new(places::drive_icon(&d)).size(px(28.)).text_color(if offline_at.is_some() { p.text_tertiary } else { p.text_secondary }))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1()
                                    .child(div().text_sm().child(crate::places::drive_name(&d)))
                                    .when(!unmounted, |c| {
                                        c.child(
                                            div()
                                                .h(px(6.))
                                                .w_full()
                                                .rounded_full()
                                                .bg(p.pressed)
                                                .child(div().h_full().rounded_full().bg(bar_color).w(relative(frac))),
                                        )
                                    })
                                    .child(div().text_xs().text_color(p.text_secondary).child(if let Some(server) = &offline_at {
                                        format!("{} · {}", t!("Offline"), t!("can't reach {server}", server = server))
                                    } else if unmounted {
                                        // Linux: connected, not mounted yet (a click mounts it)
                                        format!("{} · {}", format::size(d.total), if places::locked(&d) { t!("Locked") } else { t!("Not mounted") })
                                    } else if d.total > 0 {
                                        format!("{} {} / {}", format::size(d.free), t!("free"), format::size(d.total))
                                    } else {
                                        String::new()
                                    })),
                            )
                            // where the space goes, as its own tab (the card itself opens the drive)
                            .child(
                                div()
                                    .id(("drive-usage", i))
                                    .size(px(28.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(theme::RADIUS_SM)
                                    .hover(|s| s.bg(p.hover))
                                    .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Show disk usage")).build(w, cx))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.stop_propagation();
                                        cx.emit(FolderEvent::OpenInNewTab(Location::DiskUsage(usage_root.clone())))
                                    }))
                                    .child(Icon::new(L::ChartPie).size(px(16.)).text_color(p.text_secondary)),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(Location::Path(root.clone()), cx)));
            if is_share {
                has_net = true;
                net_grid = net_grid.child(tile);
            } else {
                has_drives = true;
                drive_grid = drive_grid.child(tile);
            }
        }
        // saved network locations and servers found on the network (not already listed)
        let mut net_items: Vec<(L, String, String)> = saved_net.iter().map(|(name, t)| (L::Network, name.clone(), t.to_string_lossy().into_owned())).collect();
        for sv in &servers {
            if !net_items.iter().any(|(_, _, u)| u.trim_end_matches('/') == sv.url.trim_end_matches('/')) {
                net_items.push((L::Server, sv.name.clone(), sv.url.clone()));
            }
        }
        for (i, (icon, name, url)) in net_items.into_iter().enumerate() {
            has_net = true;
            let target = PathBuf::from(&url);
            net_grid = net_grid.child(
                card(("net", i).into())
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(Icon::new(icon).size(px(28.)).text_color(p.text_secondary))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(div().text_sm().child(name))
                                    .child(div().text_xs().text_color(p.text_secondary).overflow_hidden().text_ellipsis().whitespace_nowrap().child(url)),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(Location::Path(target.clone()), cx))),
            );
        }


        let has_recent = !recent.is_empty();
        let mut recent_list = v_flex().gap_0p5().max_w(px(900.));
        for (i, r) in recent.into_iter().enumerate() {
            let e = rf_core::Entry::new(&r.name, if r.is_dir { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File }, 0, 0, 0, 0);
            let cat = icons::category(&e);
            let parent = r.target.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let target = r.target.clone();
            let is_dir = r.is_dir;
            // folders under their Explorer name (Downloads → İndirilenler)
            let shown: String = if is_dir { rf_linux::localized::folder_label(&target, None).map_or_else(|| r.name.clone(), |l| l.to_string()) } else { r.name.clone() };
            recent_list = recent_list.child(
                h_flex()
                    .id(("recent", i))
                    .h(theme::ROW_H)
                    .px_2()
                    .gap_3()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .text_sm()
                    .hover(|s| s.bg(p.hover))
                    .cursor_pointer()
                    .child(Icon::new(icons::icon_for(cat)).size(px(16.)).text_color(theme::kind_color(cat, p.dark)))
                    .child(div().w(px(260.)).flex_shrink_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(shown))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(p.text_tertiary)
                            .child(parent),
                    )
                    .child(div().w(px(130.)).flex_shrink_0().text_color(p.text_secondary).child(format::datetime(r.used_ms)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_dir {
                            this.navigate(Location::Path(target.clone()), cx);
                        } else {
                            open_in_background(target.clone(), cx);
                        }
                    })),
            );
        }

        // the Home page measures its own width (the list's probe isn't drawn here)
        let this = cx.entity();
        let width_probe = canvas(
            move |bounds, window, cx| {
                let changed = this.update(cx, |v, cx| {
                    let changed = v.content_width != bounds.size.width;
                    if changed {
                        v.content_width = bounds.size.width;
                        cx.notify();
                    }
                    changed
                });
                if changed {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        div()
            .id("home")
            .size_full()
            .relative()
            .overflow_y_scroll()
            .child(width_probe)
            .child(
                v_flex()
                    .p_6()
                    .gap_4()
                    .child(section(t!("Quick access")))
                    .child(pinned_grid)
                    .child(div().h_2())
                    .when(has_drives, |d| d.child(section(t!("Drives"))).child(drive_grid))
                    .when(has_net, |d| d.child(div().h_2()).child(section(t!("Network"))).child(net_grid))
                    .when(has_recent, |d| d.child(div().h_2()).child(section(t!("Recent"))))
                    .child(recent_list),
            )
            .into_any_element()
    }
}

/// The child of `to` that leads to `from` (`/a` from `/a/b/c` → `b`), when `from` is inside
/// `to`.
fn came_from_child(from: Option<&std::path::Path>, to: Option<&std::path::Path>) -> Option<String> {
    let rest = from?.strip_prefix(to?).ok()?;
    rest.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned())
}

/// Columns for a row of equal cards: as many as fit at `min` width, but enough that none is
/// wider than `max` (all columns share the width evenly).
/// The rename box keeps the keys it doesn't use: past either end of the name, the arrows,
/// Home / End, Backspace and Delete would otherwise go on to the folder (another item
/// selected, back a folder, the file deleted), as would Ctrl+C / X / V / Z / Y with nothing to
/// copy or undo in the box.
fn rename_box_keys(d: Div) -> Div {
    d.on_action(|_: &GoBack, _, _| {})
        .on_action(|_: &SelectNext, _, _| {})
        .on_action(|_: &SelectPrev, _, _| {})
        .on_action(|_: &SelectFirst, _, _| {})
        .on_action(|_: &SelectLast, _, _| {})
        .on_action(|_: &SelectLeft, _, _| {})
        .on_action(|_: &SelectRight, _, _| {})
        .on_action(|_: &ExtendNext, _, _| {})
        .on_action(|_: &ExtendPrev, _, _| {})
        .on_action(|_: &PageUp, _, _| {})
        .on_action(|_: &PageDown, _, _| {})
        .on_action(|_: &SelectAll, _, _| {})
        .on_action(|_: &DeleteItems, _, _| {})
        .on_action(|_: &DeletePermanently, _, _| {})
        .on_action(|_: &DuplicateItems, _, _| {})
        .on_action(|_: &CopyItems, _, _| {})
        .on_action(|_: &CutItems, _, _| {})
        .on_action(|_: &PasteItems, _, _| {})
        .on_action(|_: &PasteIntoSelected, _, _| {})
        .on_action(|_: &Undo, _, _| {})
        .on_action(|_: &Redo, _, _| {})
}

fn tile_cols(avail: f32, min: f32, max: f32, gap: f32) -> u16 {
    let fit = ((avail + gap) / (min + gap)).floor().max(1.);
    let need = ((avail + gap) / (max + gap)).ceil().max(1.);
    need.min(fit) as u16
}

#[cfg(test)]
mod tile_tests {
    use super::tile_cols;

    #[test]
    fn back_selects_the_way_back() {
        use std::path::Path;
        let c = |f: &str, t: &str| super::came_from_child(Some(Path::new(f)), Some(Path::new(t)));
        assert_eq!(c("/a/b/c", "/a").as_deref(), Some("b"));
        assert_eq!(c("/a/b", "/a").as_deref(), Some("b"));
        assert_eq!(c("/a", "/a"), None);
        assert_eq!(c("/x/y", "/a"), None);
        assert_eq!(super::came_from_child(None, Some(Path::new("/a"))), None);
    }

    #[test]
    fn cards_stay_between_min_and_max_and_equal() {
        for avail in [300f32, 600., 893., 1000., 1400., 2000.] {
            for (min, max) in [(140f32, 220f32), (240., 340.)] {
                let n = tile_cols(avail, min, max, 12.) as f32;
                let w = (avail - 12. * (n - 1.)) / n;
                assert!(w <= max + 0.01 || n == 1., "{avail}: {n} cols of {w}");
                assert!(w >= min - 0.01 || n == 1., "{avail}: {n} cols of {w}");
            }
        }
        assert_eq!(tile_cols(100., 140., 220., 12.), 1); // narrow: one column
    }

    /// Grouping by year / month puts the newest first; a key the entry can't give (tag, folder)
    /// comes from the caller, and without it everything is one group.
    #[test]
    fn calendar_and_extra_groups() {
        use super::{GroupBy, Row, compute_view};
        use chrono::TimeZone;
        use rf_core::{Entry, EntryKind, entry::Filter, sort::SortSpec};
        let at = |y: i32, m: u32, d: u32| chrono::Local.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap().timestamp_millis();
        let entries = vec![
            Entry::new("eski.txt", EntryKind::File, 1, at(2024, 3, 5), 0, 0),
            Entry::new("yeni.txt", EntryKind::File, 1, at(2026, 11, 11), 0, 0),
            Entry::new("ekim.txt", EntryKind::File, 1, at(2026, 10, 2), 0, 0),
        ];
        let headers = |g: GroupBy, extra: super::Extra| -> Vec<(String, usize)> {
            compute_view(&entries, &Filter::default(), SortSpec::default(), rf_core::SortThen::NONE, g, extra)
                .rows
                .iter()
                .filter_map(|r| match r {
                    Row::Header(l, n) => Some((l.to_string(), *n)),
                    Row::Item(_) => None,
                })
                .collect()
        };
        assert_eq!(headers(GroupBy::Year, None), vec![("2026".to_string(), 2), ("2024".to_string(), 1)]);
        let months = headers(GroupBy::Month, None);
        assert_eq!(months.len(), 3);
        assert!(months[0].0.ends_with("2026") && months[1].0.ends_with("2026") && months[2].0.ends_with("2024"), "{months:?}");
        assert_ne!(months[0].0, months[1].0);
        assert_eq!(headers(GroupBy::Day, None).len(), 3);
        // the first entry has a tag, the others none
        let tag = |i: u32| if i == 0 { (0, "Red".to_string()) } else { (u32::MAX, "Untagged".to_string()) };
        assert_eq!(headers(GroupBy::Tag, Some(&tag)), vec![("Red".to_string(), 1), ("Untagged".to_string(), 2)]);
        assert_eq!(headers(GroupBy::Tag, None).len(), 1);
        // every group has an index of its own, kept in folder layouts
        for (i, (g, _)) in GroupBy::ALL.iter().enumerate() {
            assert_eq!((g.index() as usize, GroupBy::from_index(i as u8)), (i, *g));
        }
        assert_eq!(GroupBy::from_index(200), GroupBy::None);
    }

    /// Filtering the cached sort order gives exactly what sorting the filtered entries gives.
    #[test]
    fn filtering_the_sorted_order_matches_a_full_sort() {
        use super::{GroupBy, compute_view, view_from_sorted};
        use rf_core::{Entry, EntryKind, entry::Filter, sort::{SortKey, SortSpec}};
        let names = ["Rapor 10.pdf", "rapor 2.pdf", "Çizim.png", "notlar.txt", ".gizli", "Proje", "ışık.svg", "RAPOR eski.docx", "a", "b10", "b9"];
        let entries: Vec<Entry> = names
            .iter()
            .enumerate()
            .map(|(i, n)| Entry::new(n, if *n == "Proje" { EntryKind::Dir } else { EntryKind::File }, (i as u64 * 37) % 11, i as i64, 0, 0))
            .collect();
        for key in [SortKey::Name, SortKey::Size, SortKey::Modified] {
            let sort = SortSpec { key, ..Default::default() };
            let base = compute_view(&entries, &Filter::default(), sort, rf_core::SortThen::NONE, GroupBy::None, None);
            for q in ["", "rapor", "R", "ı", "zzz"] {
                for dot_hidden in [false, true] {
                    let f = Filter { query: q.into(), dot_hidden, ..Default::default() };
                    let full = compute_view(&entries, &f, sort, rf_core::SortThen::NONE, GroupBy::None, None);
                    let fast = view_from_sorted(&entries, base.sorted.clone(), &f, sort, rf_core::SortThen::NONE, GroupBy::None, None);
                    assert_eq!(full.visible, fast.visible, "{key:?} {q:?}");
                }
            }
        }
    }
}

/// Files' "Git status" column text.
fn git_label(s: rf_linux::git::FileState) -> &'static str {
    use rf_linux::git::FileState::*;
    match s {
        Modified => t!("Modified"),
        Added => t!("Added"),
        Deleted => t!("Deleted"),
        Renamed => t!("Renamed"),
        Untracked => t!("Untracked"),
        Ignored => t!("Ignored"),
        Conflicted => t!("Conflict"),
    }
}

fn git_style(s: rf_linux::git::FileState) -> (&'static str, Hsla) {
    use rf_linux::git::FileState::*;
    let c = |x: u32| -> Hsla { rgb(x).into() };
    match s {
        Modified => ("M", c(0xFF9F0A)),
        Added => ("A", c(0x30D158)),
        Deleted => ("D", c(0xFF453A)),
        Renamed => ("R", c(0x0A84FF)),
        Untracked => ("U", c(0x8E8E93)),
        Ignored => ("I", c(0x636366)),
        Conflicted => ("!", c(0xFF453A)),
    }
}

/// File name as displayed (extension hidden when the setting says so).
/// What a screen reader says after an item's name: what it is, its size and when it changed ("JPEG image, 2.1 MB, 3/12/2026").
/// `dir_size` is a folder's measured size, when there is one; a folder with none says nothing of size.
fn a11y_item_description(e: &Entry, dir_size: Option<&str>) -> String {
    let size = if e.is_dir() { dir_size.map(str::to_string) } else { Some(format::size(e.size)) };
    join_description(&[Some(icons::type_label(e)), size, Some(format::datetime(e.modified_ms))])
}

/// The parts that are there and not empty, joined with commas.
fn join_description(parts: &[Option<String>]) -> String {
    parts.iter().flatten().filter(|s| !s.is_empty()).map(String::as_str).collect::<Vec<_>>().join(", ")
}

/// A picture or a video: what the Photos layout draws at its own shape.
fn is_photo(e: &Entry) -> bool {
    !e.is_dir() && matches!(icons::category(e), icons::Category::Image | icons::Category::Video)
}

/// The step the Up and Down keys take in the Photos layout, where a row holds any number of items: no other step (a page is 20 or
/// so) is as big, so `cursor_step` knows it for "the picture below / above".
const PHOTO_ROW_STEP: isize = 1 << 20;

fn shown_name(e: &Entry, show_ext: bool) -> String {
    if show_ext || e.is_dir() || e.ext.is_empty() {
        e.shown().to_string()
    } else {
        e.name[..e.stem_len()].to_string()
    }
}

const COL_W: Pixels = px(250.);
const MILLER_MIN: f32 = 150.;
const MILLER_MAX: f32 = 600.;

/// The strip on a column's right edge that widens it: drag, or double-click to fit.
fn miller_edge(dir: PathBuf, view: Entity<FolderView>) -> impl IntoElement {
    div()
        .id(ElementId::Name(format!("miller-edge:{}", dir.display()).into()))
        .absolute()
        .top_0()
        .right_0()
        .h_full()
        .w(px(6.))
        .cursor_col_resize()
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            cx.stop_propagation();
            view.update(cx, |v, cx| v.miller_edge_down(dir.clone(), ev, window, cx));
        })
        .on_drag(MillerResize, |_, _, _, cx| cx.new(|_| ColumnGhost))
}

/// A read-only column (ancestor or next folder) in the columns view.
fn static_column(
    id: ElementId,
    dir: PathBuf,
    width: f32,
    list: Option<Arc<Vec<Entry>>>,
    highlight: Option<String>,
    scroll: Option<UniformListScrollHandle>,
    p: &Palette,
    view: Entity<FolderView>,
) -> impl IntoElement {
    let (drop_dir, over_dir) = (dir.clone(), dir.clone());
    let (menu_view, menu_dir) = (view.clone(), dir.clone());
    let edge = miller_edge(dir.clone(), view.clone());
    let body: AnyElement = match list {
        None => div().p_3().text_xs().text_color(p.text_tertiary).child(t!("Loading…")).into_any_element(),
        Some(list) if list.is_empty() => div().p_3().text_xs().text_color(p.text_tertiary).child(t!("Empty")).into_any_element(),
        Some(list) => {
            let n = list.len();
            let pal = *p;
            uniform_list(id.clone(), n, move |range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let e = &list[i];
                        let on = highlight.as_deref() == Some(&*e.name);
                        let cat = icons::category(e);
                        let target = dir.join(&*e.name);
                        let is_dir = e.is_dir();
                        // the same icons as the current column: the system theme's, when there is one
                        let shell_icon = view.update(cx, |v, cx| v.images.update(cx, |c, cx| c.icon(&dir, e, cx)));
                        let view = view.clone();
                        h_flex()
                            .id(("scol", i))
                            .w_full()
                            .h(px(28.))
                            .px_2()
                            .gap_2()
                            .items_center()
                            .rounded(theme::RADIUS_SM)
                            .text_sm()
                            // or the press reaches the view's empty-area handler, which drops the
                            // selection: the column to the right goes away and the click is lost
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_down(MouseButton::Right, {
                                let (view, dir, name) = (view.clone(), dir.clone(), e.name.to_string());
                                move |_, window, cx| {
                                    cx.stop_propagation();
                                    view.update(cx, |v, cx| v.menu_in_column(dir.clone(), Some(name.clone()), window, cx));
                                }
                            })
                            .when(on, |d| d.bg(pal.hover).font_weight(FontWeight::MEDIUM))
                            .when(!on, |d| d.hover(|s| s.bg(pal.hover)).text_color(pal.text_secondary))
                            .child(match &shell_icon {
                                Some(im) => img(im.clone()).size(px(16.)).flex_shrink_0().into_any_element(),
                                None => Icon::new(icons::icon_for(cat)).size(px(16.)).text_color(theme::kind_color(cat, pal.dark)).into_any_element(),
                            })
                            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(SharedString::from(e.name.to_string())))
                            .when(is_dir, |d| d.child(Icon::new(L::ChevronRight).size(px(12.)).text_color(pal.text_tertiary)))
                            .on_click(move |ev, window, cx| {
                                let count = ev.click_count();
                                view.update(cx, |v, cx| v.side_click(target.clone(), is_dir, count, window, cx));
                            })
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            })
            .when_some(scroll, |l, h| l.track_scroll(&h))
            .size_full()
            .p_1()
            .into_any_element()
        }
    };
    // Files dropped on the column's own space, or on one of its files, go into this column's folder, as in Finder.
    // Without this the drop reached the list around all the columns, which hands it to the current column's folder: for
    // a file dragged from there, the folder it came from, so nothing happened.
    let (drop_color, drop_border) = (p.selection, p.accent);
    div()
        .id(ElementId::Name(format!("col-drop-{}", drop_dir.display()).into()))
        .w(px(width))
        .relative()
        .flex_shrink_0()
        .h_full()
        .border_r_1()
        .border_color(p.divider)
        .drag_over::<ExternalPaths>(move |s, paths, _, _| {
            if rf_linux::dnd::is_invalid_drop(paths.paths(), &over_dir) { s } else { s.bg(drop_color).border_1().border_color(drop_border) }
        })
        .on_drop(move |paths: &ExternalPaths, _, cx| {
            cx.stop_propagation();
            crate::workspace::drop_files(paths, drop_dir.clone(), cx);
        })
        // empty space: that folder's own menu (New, Paste…), as in the current column
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            cx.stop_propagation();
            menu_view.update(cx, |v, cx| v.menu_in_column(menu_dir.clone(), None, window, cx));
        })
        .child(body)
        .child(edge)
}

const GRID_GAP: Pixels = px(4.);
/// The List filled column by column: room above its rows and left of its first column.
const LIST_PAD_TOP: f32 = 8.;
const LIST_PAD_LEFT: f32 = 6.;
/// Grid sizes (Ctrl+= / Ctrl+-): tile width, row height, thumbnail pixels.
/// The height of the size line under a grid tile's name (Settings › "Size under the name in the grid").
const TILE_SIZE_LINE: f32 = 16.;

const GRID_SIZES: [(f32, f32, u32); 5] = [(76., 94., 64), (92., 112., 80), (124., 150., 128), (172., 204., 192), (236., 276., 272)];
const DEFAULT_GRID_SIZE: u8 = 2;
/// Details row heights for the "Size" slider (30 = the classic one).
const ROW_SIZES: [f32; 5] = [26., 30., 36., 44., 52.];
const DEFAULT_ROW_SIZE: u8 = 1;

const SLOW_LOAD: std::time::Duration = std::time::Duration::from_millis(400);

fn empty_state(p: &Palette, icon: L, title: String, sub: &'static str) -> Div {
    v_flex()
        .flex_1()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(Icon::new(icon).size(px(40.)).text_color(p.text_tertiary))
        .child(div().text_color(p.text_secondary).child(title))
        .when(!sub.is_empty(), |d| d.child(div().text_xs().text_color(p.text_tertiary).child(sub)))
}

/// Inline rename: how far the edit box reaches left of the name (its border plus padding), so
/// the text inside starts exactly where the name was drawn.
/// How far each level of folders opened in place is indented, px.
const TREE_INDENT: f32 = 18.;
const RENAME_INSET: f32 = 5.;

pub(crate) fn open_in_background(path: PathBuf, cx: &mut App) {
    if !path.exists() && crate::archive_view::split(&path).is_some() {
        // an item inside an archive: extract just it (Status Center), open the real file
        crate::archive_view::open_items(cx, vec![path]);
        return;
    }
    std::thread::spawn(move || {
        if let Err(e) = rf_linux::shell::open(&path) {
            log::warn!("open {path:?}: {e}");
        }
    });
}

impl Render for FolderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tc_on = cx.global::<crate::settings::Settings>().tc_keys;
        if std::mem::take(&mut self.pending_rename) {
            // Create the editor now, but focus it on the next frame: a focus target that is not
            // part of the frame being drawn gets dropped by GPUI.
            self.begin_rename(window, cx);
            cx.on_next_frame(window, |this, window, cx| {
                if let Some((_, inp)) = this.renaming.clone() {
                    inp.update(cx, |s, cx| s.focus(window, cx));
                }
            });
        }
        // another layout, or the setting turned off: the folders opened in place close
        if !self.tree.open.is_empty() && !self.tree_on(cx) {
            self.close_all_folders(cx);
        }
        let p = Palette::for_window(window);
        let content = match self.location() {
            Location::Home => self.render_home(&p, cx),
            Location::Settings => crate::settings_view::render(&p, window, cx),
            Location::DiskUsage(root) => {
                let root = root.clone();
                let dv = match &self.disk_usage {
                    Some(dv) if dv.read(cx).root() == root => dv.clone(),
                    _ => {
                        let dv = cx.new(|cx| crate::disk_usage::DiskUsageView::new(root, cx));
                        cx.subscribe(&dv, |this, _, ev: &crate::disk_usage::DiskEvent, cx| match ev {
                            crate::disk_usage::DiskEvent::ShowInFolder(path) => {
                                if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
                                    this.set_reselect(name.to_string_lossy().into_owned());
                                    this.navigate(Location::Path(parent.to_path_buf()), cx);
                                }
                            }
                        })
                        .detach();
                        self.disk_usage = Some(dv.clone());
                        dv
                    }
                };
                div().size_full().child(dv).into_any_element()
            }
            Location::RecycleBin => {
                let rv = match &self.recycle {
                    Some(rv) => rv.clone(),
                    None => {
                        let rv = cx.new(crate::recycle_view::RecycleView::new);
                        self.recycle = Some(rv.clone());
                        rv
                    }
                };
                div().size_full().child(rv).into_any_element()
            }
            _ => self.render_details(&p, window, cx),
        };
        div()
            .id("folder-view")
            .key_context(FOLDER_CTX)
            .track_focus(&self.focus)
            .size_full()
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                // (from the ".." row the keyboard comes down onto the first item)
                this.parent_focus = false;
                this.key_move(this.row_step(), cx)
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                // Settings → "parent_row": Up from the first row goes onto the ".." row, as in
                // Total Commander, and Up there stays there
                if this.parent_row_focused(cx) {
                    return;
                }
                if this.renaming.is_none() && this.has_parent_row(cx) && this.cursor_on_first_row() {
                    this.focus_parent_row(cx);
                    return;
                }
                this.key_move(-this.row_step(), cx)
            }))
            .on_action(cx.listener(|this, _: &ExtendNext, _, cx| this.move_cursor(this.row_step(), true, cx)))
            .on_action(cx.listener(|this, _: &ExtendPrev, _, cx| this.move_cursor(-this.row_step(), true, cx)))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| match this.view_mode {
                ViewMode::Grid => this.key_move(-this.side_step(), cx),
                ViewMode::Columns => this.up_marking(cx),
                ViewMode::Details => this.tree_left(cx),
            }))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| match this.view_mode {
                ViewMode::Grid => this.key_move(this.side_step(), cx),
                ViewMode::Columns => {
                    if let Some(ei) = this.cursor_entry().filter(|&ei| this.entries[ei as usize].is_dir()) {
                        let dir = this.path_of(ei);
                        this.open_entry(ei, cx);
                        this.select_first_in = dir;
                    }
                }
                ViewMode::Details => this.tree_right(cx),
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| this.key_move(20, cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.key_move(-20, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.key_move(isize::MIN / 2, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.key_move(isize::MAX / 2, cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.selected = this.visible.iter().copied().collect();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &InvertSelection, _, cx| {
                let next: HashSet<u32> = this.visible.iter().copied().filter(|i| !this.selected.contains(i)).collect();
                this.selected = next;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SelectSameType, _, cx| this.select_same_type(cx)))
            .on_action(cx.listener(|this, _: &SelectByPattern, window, cx| this.ask_select_pattern(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleSelection, _, cx| {
                if let Some(ei) = this.cursor.and_then(|c| this.visible.get(c)).copied() {
                    if !this.selected.remove(&ei) {
                        this.selected.insert(ei);
                    }
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ClearSelection, window, cx| {
                if QUICK_LOOK_OPEN.load(Ordering::Relaxed) {
                    cx.emit(FolderEvent::QuickLook);
                    return;
                }
                if this.renaming.is_some() {
                    this.cancel_rename(window, cx);
                    return;
                }
                this.selected.clear();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &OpenSelected, window, cx| {
                if this.renaming.is_some() {
                    this.commit_rename(window, cx)
                } else if this.parent_row_focused(cx) {
                    // Enter on the ".." row is Up
                    this.up(cx)
                } else {
                    this.open_selected(cx)
                }
            }))
            .on_action(cx.listener(|this, _: &OpenInNewWindow, _, cx| {
                // the selected folders (a handful at most), or this folder with none selected
                let dirs: Vec<PathBuf> = this.selection_with_kind().into_iter().filter(|(_, d)| *d).map(|(p, _)| p).take(8).collect();
                if dirs.is_empty() && this.selected.is_empty() {
                    cx.emit(FolderEvent::OpenInNewWindow(this.location().clone()));
                }
                for d in dirs {
                    cx.emit(FolderEvent::OpenInNewWindow(Location::Path(d)));
                }
            }))
            .on_action(cx.listener(|this, _: &Properties, _, cx| this.properties(cx)))
            .on_action(cx.listener(|this, _: &OpenWith, _, _| this.open_with()))
            .on_action(cx.listener(|this, _: &CopyItems, window, cx| this.copy_to_clipboard(rf_linux::fileops::Transfer::Copy, window, cx)))
            .on_action(cx.listener(|this, _: &CutItems, window, cx| this.copy_to_clipboard(rf_linux::fileops::Transfer::Move, window, cx)))
            .on_action(cx.listener(|this, _: &PasteItems, window, cx| this.paste(window, cx)))
            .on_action(cx.listener(|this, _: &PasteIntoSelected, window, cx| this.paste_into_selected(window, cx)))
            .on_action(cx.listener(|this, _: &DeleteItems, w, cx| this.delete_selected(false, w, cx)))
            .on_action(cx.listener(|this, _: &DeletePermanently, w, cx| this.delete_selected(true, w, cx)))
            .on_action(cx.listener(|this, _: &ToggleAllGroups, _, cx| this.toggle_all_groups(cx)))
            .on_action(cx.listener(|this, _: &DuplicateItems, _, cx| this.duplicate_selected(cx)))
            .on_action(cx.listener(|this, _: &RenameNext, w, cx| this.rename_tab(false, w, cx)))
            .on_action(cx.listener(|this, _: &RenamePrev, w, cx| this.rename_tab(true, w, cx)))
            .on_action(cx.listener(|this, _: &RenameItem, window, cx| {
                if this.selected.len() > 1 {
                    cx.emit(FolderEvent::BulkRename(this.selection_paths()));
                } else {
                    this.begin_rename(window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &NewFolder, _, cx| this.create_new(true, cx)))
            .on_action(cx.listener(|this, _: &NewTextFile, _, cx| this.create_new(false, cx)))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_path(cx)))
            .on_action(cx.listener(|this, _: &CopyPathQuoted, _, cx| this.copy_path_with(true, cx)))
            .on_action(cx.listener(|this, _: &RotateRight, window, cx| this.rotate_selection(true, window, cx)))
            .on_action(cx.listener(|this, _: &RotateLeft, window, cx| this.rotate_selection(false, window, cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| {
                if this.renaming.is_none() {
                    crate::undo::redo(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(1, cx)))
            .on_action(cx.listener(|this, _: &AddToShelf, _, cx| {
                let paths = this.selection_paths();
                if !paths.is_empty() {
                    cx.emit(FolderEvent::AddToShelf(paths));
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(-1, cx)))
            .on_action(cx.listener(|this, _: &Undo, _, cx| {
                if this.renaming.is_none() {
                    crate::undo::undo(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                let bg = this.selected.is_empty();
                this.show_context_menu(bg, window, cx)
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| this.on_typeahead(ev, cx)))
            .on_key_up(cx.listener(|this, ev: &KeyUpEvent, _, cx| this.on_key_up(ev, cx)))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.back(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.forward(cx)),
            )
            .child(content)
    }
}

#[allow(dead_code)]
fn _assert_category_used(_: Category) {}

/// `RFILES_TRACE_LIVE=1`: log listing and live-update timings (benchmarks).
/// A watcher patch with two items found on disk whose names differ only in case: on a
/// case-insensitive mount (SMB) the old spelling of a case-only rename still stats, so the
/// patch would show the file twice. Such a patch is dropped and the folder listed again.
fn case_twins(found: &[(String, Option<Entry>)]) -> bool {
    let mut seen = HashSet::new();
    found.iter().filter(|(_, e)| e.is_some()).any(|(n, _)| !seen.insert(n.to_lowercase()))
}

fn trace_live() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RFILES_TRACE_LIVE").is_some())
}

/// A block device (`/dev/sdb1`): an unmounted drive in the sidebar.
fn is_block_device(p: &std::path::Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    p.starts_with("/dev/") && std::fs::metadata(p).is_ok_and(|m| m.file_type().is_block_device())
}

#[cfg(test)]
mod known_kind_tests {
    use super::{KnownKind, known_kind};
    use rf_linux::known::KnownFolder;

    #[test]
    fn pictures_and_downloads_are_recognised() {
        let (Some(pics), Some(dl)) = (KnownFolder::Pictures.path(), KnownFolder::Downloads.path()) else { return };
        assert_eq!(known_kind(&pics), Some(KnownKind::Pictures));
        assert_eq!(known_kind(&pics.join("Screenshots")), Some(KnownKind::Pictures));
        assert_eq!(known_kind(&dl), Some(KnownKind::Downloads));
        // only Downloads itself gets date groups, not the folders inside it
        assert_eq!(known_kind(&dl.join("project")), None);
        // a sibling whose name starts the same is not inside Pictures
        let sibling = std::path::PathBuf::from(format!("{} old", pics.display()));
        assert_eq!(known_kind(&sibling), None);
    }
}

/// Name-index hits to rows: each path is looked up (size, dates, attributes) on 8 threads, 2 000
/// at a time, and sent in order; paths gone since they were indexed are left out. Returns how
/// many were sent.
fn send_index_hits(paths: &[PathBuf], tx: &mpsc::UnboundedSender<Msg>, cancel: &AtomicBool, keep: &(dyn Fn(&Entry) -> bool + Sync)) -> usize {
    let ms = |t: std::io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
    let row = |p: &PathBuf| -> Option<(Entry, Arc<std::path::Path>)> {
        let m = std::fs::symlink_metadata(p).ok()?;
        let kind = if m.is_dir() { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File };
        let name = p.file_name()?.to_string_lossy().into_owned();
        let parent: Arc<std::path::Path> = p.parent().unwrap_or(p).into();
        Some((Entry::new(&name, kind, if m.is_dir() { 0 } else { m.len() }, ms(m.modified()), ms(m.created()), crate::sys::file_attributes(p, &m)), parent))
    };
    let mut sent = 0usize;
    for batch in paths.chunks(2000) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let per = batch.len().div_ceil(8).max(1);
        let parts: Vec<Vec<(Entry, Arc<std::path::Path>)>> = std::thread::scope(|s| {
            let handles: Vec<_> = batch.chunks(per).map(|c| s.spawn(move || c.iter().filter_map(row).filter(|(e, _)| keep(e)).collect::<Vec<_>>())).collect();
            handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
        });
        let (es, ps): (Vec<Entry>, Vec<Arc<std::path::Path>>) = parts.into_iter().flatten().unzip();
        sent += es.len();
        let _ = tx.unbounded_send(Msg::Hits(es, ps));
    }
    sent
}

#[cfg(test)]
mod pattern_tests {
    use super::pattern_spec;
    use rf_core::entry::matches_patterns;

    #[test]
    fn select_patterns() {
        assert_eq!(pattern_spec(" *.jpg; *.PNG ,2024;; "), "*.jpg;*.PNG;*2024*");
        let spec = pattern_spec("*.jpg; 2024");
        assert!(matches_patterns(&spec, "Holiday.JPG"), "any case");
        assert!(matches_patterns(&spec, "report-2024-q1.pdf"), "a word matches anywhere");
        assert!(!matches_patterns(&spec, "notes.txt"));
        assert!(matches_patterns(&pattern_spec("report-??.pdf"), "report-07.pdf"));
        assert!(!matches_patterns(&pattern_spec("report-??.pdf"), "report-7.pdf"));
    }
}

#[cfg(test)]
mod grid_units_tests {
    use super::{GridUnit, Row, grid_units};

    #[test]
    fn a_group_heading_selects_only_its_visible_files() {
        let mut r = rows(&[("Today", 2)]);
        r.push(Row::Header("Folded".to_string().into(), 5));
        r.extend([Row::Header("Yesterday".to_string().into(), 2), Row::Item(2), Row::Item(3)]);
        r.extend([Row::Header("Earlier".to_string().into(), 1), Row::Item(4)]);
        assert_eq!(super::group_span(&r, "Today"), Some((0, 1)));
        assert_eq!(super::group_span(&r, "Folded"), None);
        assert_eq!(super::group_span(&r, "Yesterday"), Some((2, 3)));
        assert_eq!(super::group_span(&r, "Earlier"), Some((4, 4)));
        assert_eq!(super::group_span(&r, "Missing"), None);
    }

    fn rows(groups: &[(&str, usize)]) -> Vec<Row> {
        let mut out = Vec::new();
        let mut vi = 0;
        for (label, n) in groups {
            out.push(Row::Header((*label).to_string().into(), *n));
            for _ in 0..*n {
                out.push(Row::Item(vi));
                vi += 1;
            }
        }
        out
    }

    #[test]
    fn each_group_starts_a_row_and_a_row_spans_its_slices() {
        // 5 items then 2, three tiles a row, two slices a row
        let (units, first) = grid_units(&rows(&[("Today", 5), ("Earlier", 2)]), 3, 2);
        let tiles = |start, len, part| GridUnit::Tiles { start, len, part };
        assert_eq!(
            units,
            vec![
                GridUnit::Header("Today".into(), 5),
                tiles(0, 3, 0),
                tiles(0, 3, 1),
                tiles(3, 2, 0),
                tiles(3, 2, 1),
                GridUnit::Header("Earlier".into(), 2),
                tiles(5, 2, 0),
                tiles(5, 2, 1),
            ]
        );
        assert_eq!(first, [1, 1, 1, 3, 3, 6, 6], "each item's row starts at its first slice");
    }

    #[test]
    fn a_folded_group_keeps_its_header_alone() {
        let mut r = rows(&[("A", 2)]);
        r.push(Row::Header("Folded".to_string().into(), 4));
        let (units, first) = grid_units(&r, 4, 3);
        assert_eq!(units.len(), 1 + 3 + 1);
        assert_eq!(units[4], GridUnit::Header("Folded".into(), 4));
        assert_eq!(first, [1, 1]);
    }
}

/// What counts as "the same type" for [`FolderView::select_same_type`]: a folder is `None`, a
/// file its extension in lower case ("" for none).
fn same_type_key(name: &str, is_dir: bool) -> Option<String> {
    if is_dir {
        return None;
    }
    Some(std::path::Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default())
}

#[cfg(test)]
mod same_type_tests {
    use super::same_type_key;

    #[test]
    fn the_same_type_is_the_extension_in_any_case_and_folders_are_one_kind() {
        assert_eq!(same_type_key("a.JPG", false), same_type_key("b.jpg", false));
        assert_ne!(same_type_key("a.jpg", false), same_type_key("a.jpeg", false));
        assert_eq!(same_type_key("Makefile", false), Some(String::new()));
        assert_eq!(same_type_key("photos.2024", true), None, "a folder's dot is no extension");
        assert_eq!(same_type_key("archive.tar.gz", false), Some("gz".into()));
    }
}

#[cfg(test)]
mod date_group_tests {
    use chrono::TimeZone;

    fn at(y: i32, m: u32, d: u32) -> chrono::DateTime<chrono::Local> {
        chrono::Local.with_ymd_and_hms(y, m, d, 12, 0, 0).single().unwrap()
    }

    #[test]
    fn dates_fall_into_their_groups_newest_first() {
        // Saturday 5 December 2026
        let now = at(2026, 12, 5);
        let group = |t: chrono::DateTime<chrono::Local>| super::relative_day(t.timestamp_millis(), now).1;
        assert_eq!(group(at(2026, 12, 9)), "In the future");
        assert_eq!(group(at(2026, 12, 5)), "Today");
        assert_eq!(group(at(2026, 12, 4)), "Yesterday");
        assert_eq!(group(at(2026, 12, 1)), "This week", "Tuesday of the same week");
        assert_eq!(group(at(2026, 11, 26)), "Last week");
        assert_eq!(group(at(2026, 11, 20)), "Last month");
        assert_eq!(group(at(2026, 6, 1)), "This year");
        assert_eq!(group(at(2025, 3, 1)), "Last year");
        assert_eq!(group(at(2020, 3, 1)), "Older");
        // in January, last month is December of the year before
        assert_eq!(super::relative_day(at(2026, 12, 20).timestamp_millis(), at(2027, 1, 20)).1, "Last month");
        let order: Vec<u32> = [at(2026, 12, 9), at(2026, 12, 5), at(2026, 12, 4), at(2026, 12, 1), at(2026, 11, 26), at(2026, 11, 20), at(2026, 6, 1), at(2025, 3, 1), at(2020, 3, 1)]
            .iter()
            .map(|t| super::relative_day(t.timestamp_millis(), now).0)
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
    }
}

/// How fast a drag scrolls the list, px a frame: 0 away from the edges, faster the nearer the
/// pointer is to the top (negative: up) or the bottom edge (positive). `y` is the pointer's
/// distance from the list's top, `height` the list's height.
fn drag_edge_speed(y: f32, height: f32) -> f32 {
    // the band at each edge that scrolls, smaller on a short list so its middle still takes a drop
    let band = (height / 5.).clamp(12., 48.);
    const FASTEST: f32 = 18.;
    if y < band {
        -FASTEST * (1. - y.max(0.) / band).max(0.15)
    } else if y > height - band {
        FASTEST * (1. - (height - y).max(0.) / band).max(0.15)
    } else {
        0.
    }
}

#[cfg(test)]
mod drag_edge_tests {
    #[test]
    fn a_drag_near_an_edge_scrolls_the_list_and_the_middle_does_not() {
        let h = 600.;
        assert_eq!(super::drag_edge_speed(300., h), 0., "the middle");
        assert!(super::drag_edge_speed(2., h) < 0., "the top edge scrolls up");
        assert!(super::drag_edge_speed(598., h) > 0., "the bottom edge scrolls down");
        assert!(super::drag_edge_speed(2., h).abs() > super::drag_edge_speed(40., h).abs(), "faster nearer the edge");
        assert_eq!(super::drag_edge_speed(60., h), 0., "outside the band");
        assert_eq!(super::drag_edge_speed(50., 100.), 0., "a short list keeps a middle that takes a drop");
    }
}

/// Whether a list shows the ".." row (Settings → `parent_row`, a Total Commander habit): in a
/// real folder, whose Up goes somewhere (`/` goes to Home, as the Up button does). Not in search
/// results, the Trash or Home, where Up is no step to a folder above.
fn shows_parent_row(on: bool, loc: &Location) -> bool {
    on && matches!(loc, Location::Path(_)) && loc.parent().is_some()
}

#[cfg(test)]
mod parent_row_tests {
    use super::shows_parent_row;
    use rf_core::Location;
    use std::path::PathBuf;

    #[test]
    fn the_parent_row_is_shown_only_in_a_folder_with_somewhere_to_go_up_to() {
        let folder = Location::Path(PathBuf::from("/home/me/Documents"));
        assert!(shows_parent_row(true, &folder));
        assert!(!shows_parent_row(false, &folder), "off by default: the setting decides");
        assert!(shows_parent_row(true, &Location::Path(PathBuf::from("/"))), "the root goes up to Home");
        assert!(!shows_parent_row(true, &Location::Home));
        assert!(!shows_parent_row(true, &Location::RecycleBin));
        let search = Location::Search { root: PathBuf::from("/home"), query: "x".into() };
        assert!(!shows_parent_row(true, &search), "search results are no folder");
    }
}

/// The drop highlight of a folder row or tile, plus spring-loading (`spring_load`, Settings): files held over it open it in
/// this view. `dir` is the path as rendered, so a refresh during a drag cannot retarget it by shifting row indices.
fn spring_target(d: Stateful<Div>, dir: Option<PathBuf>, bg: Hsla, border: Hsla, cx: &mut Context<FolderView>) -> Stateful<Div> {
    let Some(dir) = dir else {
        return d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(bg).border_1().border_color(border));
    };
    let (cue_dir, view) = (dir.clone(), cx.entity().downgrade());
    d.drag_over::<ExternalPaths>(move |s, _, _, cx| s.bg(crate::spring_load::cue(&cue_dir, bg, border, cx)).border_1().border_color(border))
        .on_drag_move::<ExternalPaths>(move |ev, window, cx| {
            let open = {
                let (view, dir) = (view.clone(), dir.clone());
                move |_: &mut Window, cx: &mut App| {
                    let _ = view.update(cx, |v, cx| v.navigate(Location::Path(dir.clone()), cx));
                }
            };
            let inside = ev.bounds.contains(&ev.event.position);
            crate::spring_load::hover(&dir, ev, inside, window, cx, &open);
        })
}

/// What Insert does in Total Commander's keys, for a list of `len` items whose keyboard cursor is `cursor`: which item to mark or
/// unmark and where the cursor goes, one item on (it stays on the last one). With nothing under the keyboard yet (a folder just
/// opened) nothing is marked: the cursor comes onto the first item, where the next Insert marks it. `None` for an empty list.
fn insert_step(cursor: Option<usize>, len: usize) -> Option<(Option<usize>, usize)> {
    let last = len.checked_sub(1)?;
    Some(match cursor {
        None => (None, 0),
        Some(c) => {
            let here = c.min(last);
            (Some(here), (here + 1).min(last))
        }
    })
}

/// The item Space marks in Total Commander's keys: the one under the cursor (a cursor left past the end by a shorter listing is the
/// last item), the first when nothing is under the keyboard yet; `None` for an empty list.
fn space_target(cursor: Option<usize>, len: usize) -> Option<usize> {
    let last = len.checked_sub(1)?;
    Some(cursor.map_or(0, |c| c.min(last)))
}

/// Marks `ei`, or takes its mark off; the other marks stay.
fn toggle_mark(selected: &mut HashSet<u32>, ei: u32) {
    if !selected.remove(&ei) {
        selected.insert(ei);
    }
}

/// * in Total Commander's keys: when any shown item is not marked, all of them are; when all are, no item is. Marks of items a
/// filter hides are dropped with the rest.
fn toggle_all(visible: &[u32], selected: &mut HashSet<u32>) {
    if !visible.is_empty() && visible.iter().all(|ei| selected.contains(ei)) {
        selected.clear();
    } else {
        *selected = visible.iter().copied().collect();
    }
}

/// Whether a row has the cursor's outline: the cursor on an item of several marked; with Total Commander's keys always (the
/// cursor and the marks are two things there).
fn cursor_outline(is_cursor: bool, marked: bool, marks: usize, tc: bool) -> bool {
    is_cursor && ((marked && marks > 1) || tc)
}

#[cfg(test)]
mod tc_marks_tests {
    use super::{cursor_outline, insert_step, space_target, toggle_all, toggle_mark};
    use std::collections::HashSet;

    #[test]
    fn star_marks_all_then_all_off() {
        let visible = [3u32, 5, 8];
        let mut s: HashSet<u32> = HashSet::new();
        toggle_all(&visible, &mut s);
        assert_eq!(s.len(), 3, "nothing marked: all");
        toggle_all(&visible, &mut s);
        assert!(s.is_empty(), "all marked: none");
        s.insert(5);
        toggle_all(&visible, &mut s);
        assert_eq!(s.len(), 3, "some marked: all");
        // a mark of an item the filter hides does not count; the result is the shown ones
        let mut s: HashSet<u32> = [3, 5, 8, 99].into_iter().collect();
        toggle_all(&visible, &mut s);
        assert!(s.is_empty());
        let mut s: HashSet<u32> = HashSet::new();
        toggle_all(&[], &mut s);
        assert!(s.is_empty(), "an empty list stays empty");
    }

    #[test]
    fn space_toggles_only_the_item_under_the_cursor() {
        let mut s: HashSet<u32> = [1, 2].into_iter().collect();
        toggle_mark(&mut s, 2);
        assert_eq!(s, [1].into_iter().collect(), "the one is unmarked, the other stays");
        toggle_mark(&mut s, 4);
        assert_eq!(s.len(), 2);
        assert_eq!(space_target(Some(2), 5), Some(2));
        assert_eq!(space_target(None, 5), Some(0), "nothing under the keyboard: the first");
        assert_eq!(space_target(Some(9), 3), Some(2));
        assert_eq!(space_target(None, 0), None);
    }

    #[test]
    fn the_cursor_has_an_outline_on_a_marked_row_only_in_total_commanders_keys() {
        assert!(cursor_outline(true, true, 1, true), "TC: the cursor on the one marked item");
        assert!(!cursor_outline(true, true, 1, false), "otherwise one item selected has no outline");
        assert!(cursor_outline(true, true, 3, false), "several marked: as always");
        assert!(cursor_outline(true, false, 0, true), "TC: the cursor on an unmarked item");
        assert!(!cursor_outline(false, true, 3, true), "not the cursor's row");
    }

    #[test]
    fn insert_marks_the_item_under_the_cursor_and_steps_on() {
        assert_eq!(insert_step(Some(2), 5), Some((Some(2), 3)));
        assert_eq!(insert_step(Some(4), 5), Some((Some(4), 4)), "the last item keeps the cursor");
        assert_eq!(insert_step(None, 5), Some((None, 0)), "nothing under the keyboard yet: it comes onto the first item, unmarked");
        // a cursor left past the end by a shorter listing is taken as the last item
        assert_eq!(insert_step(Some(9), 3), Some((Some(2), 2)));
        assert_eq!(insert_step(Some(0), 1), Some((Some(0), 0)));
        assert_eq!(insert_step(None, 0), None, "an empty list has nothing to mark");
    }
}

#[cfg(test)]
mod a11y_description_tests {
    use super::join_description;

    #[test]
    fn leaves_out_what_is_missing_or_empty() {
        let d = join_description(&[Some("JPEG image".into()), Some("2 MB".into()), Some(String::new())]);
        assert_eq!(d, "JPEG image, 2 MB");
        // a folder whose size is not measured says nothing of size
        let d = join_description(&[Some("Folder".into()), None, Some("1/2/2026".into())]);
        assert_eq!(d, "Folder, 1/2/2026");
        assert_eq!(join_description(&[None, Some(String::new())]), "");
    }
}
