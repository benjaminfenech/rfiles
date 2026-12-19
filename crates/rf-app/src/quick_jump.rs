//! Quick jump overlay (Ctrl+G): switch straight to a folder open in an rfiles window, a pinned or recent folder, or fuzzy-search
//! folders and files across every indexed root (Settings → the file index). Index queries run off the UI thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{self, Palette};

/// Where a candidate came from (earlier origins win on duplicates and carry a short tag).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    Open = 0,
    Pinned = 1,
    Recent = 2,
    Indexed = 3,
}

impl Origin {
    fn tag(self) -> Option<&'static str> {
        match self {
            Origin::Open => Some(crate::t!("Open")),
            Origin::Pinned => Some(crate::t!("Pinned")),
            Origin::Recent => Some(crate::t!("Recent")),
            Origin::Indexed => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub origin: Origin,
}

impl Entry {
    pub fn folder(path: PathBuf, origin: Origin) -> Self {
        let name = rf_core::history::display_name(&path);
        Self { path, name, is_dir: true, origin }
    }

    pub fn named(path: PathBuf, name: String, origin: Origin) -> Self {
        let name = if name.trim().is_empty() { rf_core::history::display_name(&path) } else { name };
        Self { path, name, is_dir: true, origin }
    }

    pub fn from_disk(path: PathBuf, is_dir: bool) -> Self {
        let name = if is_dir {
            rf_core::history::display_name(&path)
        } else {
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        };
        Self { path, name, is_dir, origin: Origin::Indexed }
    }
}

/// What happened when searching the index (for a quiet hint when no root answered).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexHint {
    Ready,
    Building,
    Off,
}

pub enum QuickJumpEvent {
    Dismiss,
    /// Open this folder in the active tab.
    NavigateFolder(PathBuf),
    /// Show this file selected in its folder.
    RevealFile(PathBuf),
    /// A path typed in full (`/…` or `~/…`), resolved by the workspace.
    TypedPath(String),
}

impl EventEmitter<QuickJumpEvent> for QuickJump {}

const VISIBLE: usize = 11;
const MAX_ROWS: usize = 40;
const ROW_H: f32 = 38.;
const ROW_GAP: f32 = 2.;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(60);

/// A key for telling the same folder apart whatever trailing slash it was written with (Linux paths keep their case).
pub(crate) fn path_key(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() { "/".to_string() } else { trimmed.to_string() }
}

/// Whether `q` looks like a path typed in full (`/usr/share`, `~/Documents`).
fn as_typed_path(q: &str) -> Option<String> {
    let t = q.trim().trim_matches('"');
    (t.starts_with('/') || t == "~" || t.starts_with("~/")).then(|| t.to_string())
}

/// The best single word of a query for the index (`nameindex` matches one pattern): the longest word, the last on a tie, which
/// is usually the file's or folder's own name.
pub(crate) fn index_search_token(query: &str) -> Option<String> {
    let mut best: Option<&str> = None;
    for w in query.split_whitespace() {
        let trimmed = w.trim_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        if best.is_none_or(|prev| trimmed.chars().count() >= prev.chars().count()) {
            best = Some(trimmed);
        }
    }
    best.map(str::to_string)
}

/// A score for an entry against every word of the query: each word must match its name (worth more) or its full path.
pub(crate) fn match_entry(name: &str, path_str: &str, words: &[String]) -> Option<i32> {
    if words.is_empty() {
        return Some(0);
    }
    let folded_name = crate::quick_search::fold(name);
    let folded_path = crate::quick_search::fold(path_str);
    let mut total = 0i32;
    for w in words {
        let exact = if folded_name == *w {
            120
        } else if folded_name.starts_with(w.as_str()) {
            40
        } else {
            0
        };
        let short = (32 - folded_name.chars().count() as i32).max(0);
        let by_name = crate::command_palette::score(&folded_name, w).map(|s| s + 40 + exact + short);
        let by_path = crate::command_palette::score(&folded_path, w);
        total += by_name.max(by_path)?;
    }
    Some(total)
}

fn origin_bonus(origin: Origin, is_dir: bool) -> i32 {
    let base = match origin {
        Origin::Open => 160,
        Origin::Pinned => 95,
        Origin::Recent => 50,
        Origin::Indexed => 0,
    };
    base + if is_dir { 25 } else { 0 }
}

/// The rows for `raw_query`: the folders at hand (open, pinned, recent) and the index's hits, best first, without the folder that
/// is open now and without repeats. With nothing typed, the folders at hand in their order. Pure.
pub(crate) fn merge_rows(current_dir: Option<&Path>, raw_query: &str, locals: &[Entry], indexed: &[Entry]) -> (Option<String>, Vec<Entry>) {
    let typed = as_typed_path(raw_query);
    let folded = crate::quick_search::fold(raw_query.trim());
    let words: Vec<String> = folded.split_whitespace().map(str::to_string).collect();
    let current_key = current_dir.map(path_key);

    if words.is_empty() {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for e in locals {
            let k = path_key(&e.path);
            if current_key.as_deref() == Some(k.as_str()) {
                continue;
            }
            if seen.insert(k) {
                out.push(e.clone());
                if out.len() >= MAX_ROWS {
                    break;
                }
            }
        }
        return (typed, out);
    }

    let mut seen = HashSet::new();
    let mut scored: Vec<(i32, Origin, usize, Entry)> = Vec::new();
    for (idx, e) in locals.iter().chain(indexed.iter()).enumerate() {
        if !seen.insert(path_key(&e.path)) {
            continue;
        }
        let path_str = e.path.to_string_lossy();
        let Some(m) = match_entry(&e.name, &path_str, &words) else { continue };
        let depth = e.path.components().count() as i32;
        let total = m + origin_bonus(e.origin, e.is_dir) - depth * 3;
        scored.push((total, e.origin, idx, e.clone()));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    scored.truncate(MAX_ROWS);
    (typed, scored.into_iter().map(|(_, _, _, e)| e).collect())
}

/// Asks rfiles' name index, every root that is ready. Blocking: off the UI thread.
fn search_disk(query: &str, index_on: bool, include_hidden: bool) -> (Vec<Entry>, IndexHint) {
    let trimmed = query.trim();
    let folded = crate::quick_search::fold(trimmed);
    let words: Vec<String> = folded.split_whitespace().map(str::to_string).collect();
    let Some(token) = (!words.is_empty()).then(|| index_search_token(trimmed)).flatten() else {
        return (Vec::new(), IndexHint::Ready);
    };
    let token_folded = crate::quick_search::fold(&token);
    let glob = token.contains(['*', '?']);
    let per_root = if words.len() > 1 { 180 } else { 60 };

    let status = rf_linux::indexer::status();
    let mut ready_roots = 0usize;
    let mut building = index_on && status.is_empty();
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for (root, state, _, _) in status {
        match state {
            rf_linux::indexer::State::Ready => ready_roots += 1,
            rf_linux::indexer::State::Building => {
                building = true;
                continue;
            }
            _ => continue,
        }
        let rank = |name: &str| if glob { Some(500) } else { crate::quick_search::score(name, &token_folded) };
        let Some(found) = rf_linux::indexer::search_ranked_entries(&token, &root, include_hidden, false, per_root, &rank) else { continue };
        for (_, path, is_dir) in found {
            if !seen.insert(path_key(&path)) {
                continue;
            }
            let entry = Entry::from_disk(path, is_dir);
            if words.len() == 1 || match_entry(&entry.name, &entry.path.to_string_lossy(), &words).is_some() {
                entries.push(entry);
            }
        }
    }
    let hint = if ready_roots > 0 {
        IndexHint::Ready
    } else if building {
        IndexHint::Building
    } else if !index_on {
        IndexHint::Off
    } else {
        IndexHint::Ready
    };
    (entries, hint)
}

pub struct QuickJump {
    input: Entity<InputState>,
    current_dir: Option<PathBuf>,
    index_on: bool,
    include_hidden: bool,
    /// Open, pinned and recent folders.
    locals: Vec<Entry>,
    /// The index's hits for the current query.
    indexed: Vec<Entry>,
    typed_path: Option<String>,
    rows: Vec<Entry>,
    selected: usize,
    hint: IndexHint,
    search_gen: u64,
    scroll: ScrollHandle,
    _sub: Subscription,
    _search_task: Option<Task<()>>,
}

impl QuickJump {
    pub fn new(current_dir: Option<PathBuf>, locals: Vec<Entry>, index_on: bool, include_hidden: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(crate::t!("Quick jump: open, pinned and recent folders, or search the index…")));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => this.on_query_change(window, cx),
            InputEvent::PressEnter { .. } => this.activate_selected(cx),
            _ => {}
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        let mut this = Self {
            input,
            current_dir,
            index_on,
            include_hidden,
            locals,
            indexed: Vec::new(),
            typed_path: None,
            rows: Vec::new(),
            selected: 0,
            hint: IndexHint::Ready,
            search_gen: 0,
            scroll: ScrollHandle::new(),
            _sub: sub,
            _search_task: None,
        };
        this.rebuild_rows(true, cx);
        this
    }

    fn on_query_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let generation = self.search_gen;
        let raw = self.input.read(cx).value().to_string();
        // the folders at hand are filtered at once; the index's hits follow
        self.indexed.clear();
        self.hint = IndexHint::Ready;
        self.rebuild_rows(true, cx);
        if raw.trim().is_empty() {
            self._search_task = None;
            return;
        }
        let (index_on, include_hidden) = (self.index_on, self.include_hidden);
        self._search_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let (hits, hint) = cx.background_executor().spawn(async move { search_disk(&raw, index_on, include_hidden) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.search_gen != generation {
                    return;
                }
                this.indexed = hits;
                this.hint = hint;
                this.rebuild_rows(false, cx);
            });
        }));
    }

    fn rebuild_rows(&mut self, reset_selection: bool, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().to_string();
        let (typed, rows) = merge_rows(self.current_dir.as_deref(), &raw, &self.locals, &self.indexed);
        self.typed_path = typed;
        self.rows = rows;
        let total = self.row_count();
        if reset_selection || total == 0 {
            self.selected = 0;
            self.scroll.set_offset(point(px(0.), px(0.)));
        } else if self.selected >= total {
            self.selected = total - 1;
        }
        cx.notify();
    }

    fn row_count(&self) -> usize {
        self.rows.len() + usize::from(self.typed_path.is_some())
    }

    fn activate_selected(&mut self, cx: &mut Context<Self>) {
        let mut ix = self.selected;
        if let Some(raw) = &self.typed_path {
            if ix == 0 {
                cx.emit(QuickJumpEvent::TypedPath(raw.clone()));
                return;
            }
            ix -= 1;
        }
        let Some(entry) = self.rows.get(ix) else { return };
        cx.emit(if entry.is_dir { QuickJumpEvent::NavigateFolder(entry.path.clone()) } else { QuickJumpEvent::RevealFile(entry.path.clone()) });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_row(&self, ix: usize, icon: L, label: String, tag: Option<&'static str>, detail: String, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let sel = ix == self.selected;
        h_flex()
            .id(("qj-row", ix))
            .h(px(ROW_H))
            .flex_shrink_0()
            .px_3()
            .gap_2p5()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .cursor_pointer()
            .when(sel, |d| d.bg(p.selection))
            .when(!sel, |d| d.hover(|s| s.bg(p.hover)))
            .child(Icon::new(icon).size(px(16.)).text_color(if sel { p.accent } else { p.text_secondary }))
            .child(div().flex_shrink_0().max_w(px(220.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
            .when_some(tag, |d, t| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.hover)
                        .border_1()
                        .border_color(p.border)
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(t),
                )
            })
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_right().text_xs().text_color(p.text_tertiary).child(detail))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.selected = ix;
                this.activate_selected(cx);
            }))
            .into_any_element()
    }
}

impl Render for QuickJump {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let mut list = v_flex()
            .id("quick-jump-list")
            .gap(px(ROW_GAP))
            .max_h(px(VISIBLE as f32 * ROW_H + (VISIBLE - 1) as f32 * ROW_GAP))
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        let mut ix = 0usize;
        if let Some(raw) = self.typed_path.clone() {
            list = list.child(self.render_row(ix, L::FolderOpen, format!("{} {raw}", crate::t!("Go to:")), None, "Enter".into(), &p, cx));
            ix += 1;
        }
        for e in self.rows.clone() {
            let icon = match (e.origin, e.is_dir) {
                (Origin::Open, _) => L::FolderOpen,
                (Origin::Pinned, _) => L::Pin,
                (Origin::Recent, _) => L::Clock,
                (Origin::Indexed, true) => L::Folder,
                (Origin::Indexed, false) => L::File,
            };
            let detail = if e.is_dir { e.path.to_string_lossy().into_owned() } else { e.path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default() };
            list = list.child(self.render_row(ix, icon, e.name, e.origin.tag(), detail, &p, cx));
            ix += 1;
        }
        let total = self.row_count();
        let hint_text = match self.hint {
            IndexHint::Building => Some(crate::t!("The file index is still being built: showing open, pinned and recent folders")),
            IndexHint::Off => Some(crate::t!("Turn on the file index in Settings to search every folder")),
            IndexHint::Ready => None,
        };
        div()
            .id("quick-jump-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(hsla(0., 0., 0., 0.25))
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(QuickJumpEvent::Dismiss)))
            .child(
                v_flex()
                    .id("quick-jump")
                    .absolute()
                    .top(px(64.))
                    .left(relative(0.5))
                    .ml(px(-310.))
                    .w(px(620.))
                    .p_2()
                    .gap_2()
                    .rounded(theme::RADIUS)
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                        let n = this.row_count();
                        match ev.keystroke.key.as_str() {
                            "down" if n > 0 => {
                                this.selected = (this.selected + 1) % n;
                                this.scroll.scroll_to_item(this.selected);
                                cx.stop_propagation();
                                cx.notify();
                            }
                            "up" if n > 0 => {
                                this.selected = (this.selected + n - 1) % n;
                                this.scroll.scroll_to_item(this.selected);
                                cx.stop_propagation();
                                cx.notify();
                            }
                            "escape" => {
                                cx.stop_propagation();
                                cx.emit(QuickJumpEvent::Dismiss);
                            }
                            _ => {}
                        }
                    }))
                    .child(
                        div().h(px(38.)).px_2().flex().items_center().rounded(theme::RADIUS_SM).bg(p.hover).child(
                            Input::new(&self.input).appearance(false).prefix(Icon::new(L::Search).size(px(14.)).text_color(p.text_secondary)),
                        ),
                    )
                    .child(list)
                    .when(total == 0, |d| d.child(div().p_3().text_sm().text_color(p.text_secondary).child(crate::t!("No matching folders or files"))))
                    .child(
                        h_flex()
                            .px_2()
                            .pt_1()
                            .border_t_1()
                            .border_color(p.divider)
                            .justify_between()
                            .gap_2()
                            .text_xs()
                            .text_color(p.text_tertiary)
                            .child(crate::t!("Enter: go to the folder, or show the file in its folder  ·  Esc: close"))
                            .when_some(hint_text, |d, h| d.child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(h))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    // not `super::*`: gpui's `test` macro would shadow the built-in one
    use super::{Entry, Origin, as_typed_path, index_search_token, merge_rows, path_key};
    use std::path::{Path, PathBuf};

    fn dir(p: &str, origin: Origin) -> Entry {
        Entry::folder(PathBuf::from(p), origin)
    }

    fn file(p: &str) -> Entry {
        Entry::from_disk(PathBuf::from(p), false)
    }

    #[test]
    fn empty_query_keeps_the_order_skips_the_current_folder_and_repeats() {
        let locals = vec![
            dir("/home/me/work/current", Origin::Open),
            dir("/data/projects/app", Origin::Open),
            dir("/data/projects/app/", Origin::Pinned),
            dir("/home/me/docs", Origin::Pinned),
            dir("/home/me/work/current/", Origin::Recent),
            dir("/home/me/Downloads", Origin::Recent),
        ];
        let (typed, rows) = merge_rows(Some(Path::new("/home/me/work/current")), "", &locals, &[]);
        assert!(typed.is_none());
        let paths: Vec<_> = rows.iter().map(|r| (r.path.to_string_lossy().into_owned(), r.origin)).collect();
        assert_eq!(
            paths,
            vec![
                ("/data/projects/app".to_string(), Origin::Open),
                ("/home/me/docs".to_string(), Origin::Pinned),
                ("/home/me/Downloads".to_string(), Origin::Recent),
            ]
        );
    }

    #[test]
    fn several_words_match_across_the_path_and_the_name() {
        let indexed = vec![file("/home/me/rfiles/crates/rf-app/src/picker.rs"), file("/home/me/other/picker.rs"), dir("/home/me/rfiles/outputs", Origin::Indexed)];
        let (_, rows) = merge_rows(None, "rfiles picker", &[], &indexed);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, PathBuf::from("/home/me/rfiles/crates/rf-app/src/picker.rs"));
    }

    #[test]
    fn the_index_token_is_the_longest_word_the_last_on_a_tie() {
        assert_eq!(index_search_token("ai picker").as_deref(), Some("picker"));
        assert_eq!(index_search_token("work docs").as_deref(), Some("docs"));
        assert_eq!(index_search_token("  rfiles  ").as_deref(), Some("rfiles"));
        assert_eq!(index_search_token("   "), None);
    }

    #[test]
    fn an_exact_name_and_a_shallower_path_come_first() {
        let indexed = vec![file("/home/me/rfiles/target/debug/rfiles"), dir("/home/me/rfiles", Origin::Indexed)];
        let (_, rows) = merge_rows(None, "rfiles", &[], &indexed);
        assert_eq!(rows[0].path, PathBuf::from("/home/me/rfiles"));
    }

    #[test]
    fn an_open_folder_comes_before_an_indexed_one_of_the_same_name() {
        let locals = vec![dir("/data/deep/down/reports", Origin::Open)];
        let indexed = vec![dir("/home/reports", Origin::Indexed)];
        let (_, rows) = merge_rows(None, "reports", &locals, &indexed);
        assert_eq!(rows[0].origin, Origin::Open);
    }

    #[test]
    fn typed_paths_and_keys() {
        assert_eq!(as_typed_path("  /usr/share "), Some("/usr/share".into()));
        assert_eq!(as_typed_path("~/Documents"), Some("~/Documents".into()));
        assert_eq!(as_typed_path("docs"), None);
        assert_eq!(path_key(Path::new("/")), "/");
        assert_eq!(path_key(Path::new("/home/me/")), "/home/me");
        // Linux paths keep their case
        assert_ne!(path_key(Path::new("/Home")), path_key(Path::new("/home")));
    }
}
