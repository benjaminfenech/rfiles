//! Persistent user settings (%APPDATA%\rfiles\settings.toml) as a GPUI global.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};

use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::i18n::Lang;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    #[default]
    System,
    Light,
    Dark,
}

/// Which pane goes when dual pane is switched off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DualPaneClose {
    /// The right (or lower) pane, as always.
    #[default]
    Right,
    Left,
    /// The pane that is not in use: the one with the focus stays.
    Inactive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DefaultView {
    Details,
    Grid,
    Columns,
    /// Picks per folder, like Explorer's folder types: mostly pictures/videos → grid, Pictures
    /// and Videos → grid, Downloads → newest first in date groups, otherwise details.
    #[default]
    Adaptive,
}

/// How drives are named in the sidebar and on the home page (Linux: there are no drive letters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DriveNames {
    /// The file system's label, else the share and server, else the mount point's folder.
    #[default]
    Auto,
    /// The whole mount point: "/mnt/media".
    MountPoint,
    /// The mount point's last folder: "media".
    Folder,
    /// The device or share: "nvme0n1p2", "//10.0.0.9/media".
    Device,
}

/// Checking copies after they are written (our engine).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CopyVerify {
    #[default]
    Off,
    /// Size and modification time.
    Quick,
    /// Every byte, read back from the disk.
    Full,
}

impl CopyVerify {
    pub fn engine(self) -> rf_linux::fastcopy::Verify {
        match self {
            CopyVerify::Off => rf_linux::fastcopy::Verify::Off,
            CopyVerify::Quick => rf_linux::fastcopy::Verify::Quick,
            CopyVerify::Full => rf_linux::fastcopy::Verify::Full,
        }
    }
}

/// The date choice of older versions (before the pattern field), read once by `migrate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DatePref {
    /// "5 dakika önce" for recent items.
    #[default]
    Application,
    System,
    Universal,
    /// "05/11/2026 13:45"
    DayMonthYear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StartupPref {
    /// Reopen last session's tabs.
    #[default]
    Continue,
    /// One Home tab.
    NewTab,
    /// The folders in `startup_pages`.
    Pages,
}

/// Settings → Appearance → Animations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AnimPref {
    /// Follow Windows (Settings → Accessibility → Visual effects → Animation effects).
    #[default]
    System,
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BackdropPref {
    /// Default, like Explorer: a quiet desktop tint.
    #[default]
    Mica,
    /// Files' default: a more colorful variant of Mica.
    MicaAlt,
    Acrylic,
    Solid,
}

impl BackdropPref {
    /// The window material for this setting (shared by the main and the Properties window).
    pub fn appearance(self) -> gpui_kit::WindowBackgroundAppearance {
        use gpui_kit::WindowBackgroundAppearance as W;
        match self {
            BackdropPref::Mica => W::MicaBackdrop,
            BackdropPref::MicaAlt => W::MicaAltBackdrop,
            BackdropPref::Acrylic => W::Blurred,
            // opaque surface painted by the palette; keep Mica under it so a switch back is instant
            BackdropPref::Solid => W::MicaBackdrop,
        }
    }
}

/// Hızlı Bakış penceresinin arka planı.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LookBackdrop {
    #[default]
    Mica,
    Acrylic,
    Tabbed,
    /// Düz renk (tema rengi ya da `look_backdrop_color`).
    None,
}

/// Hızlı Bakış resim görüntüleyicisinin zemini.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LookImageTheme {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DeletePref {
    Always,
    /// Only for permanent deletes (the Recycle Bin can undo the rest) — Explorer's behaviour.
    #[default]
    PermanentOnly,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ClickPref {
    #[default]
    Never,
    Folders,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum IdePref {
    #[default]
    GitRepos,
    Always,
    Never,
}

/// Which of our own entries the context menu shows (Settings → General → Context menu).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MenuPrefs {
    pub open_in_new_tab: bool,
    pub open_in_new_window: bool,
    pub copy_path: bool,
    pub pin: bool,
    pub compress: bool,
    /// "Convert": pictures, documents, tables and audio into another format, next to the originals (the converter).
    pub convert: bool,
    pub tags: bool,
    pub shelf: bool,
    pub terminal: bool,
    /// "Move to a folder": the selection into one of this folder's own folders, a new one or any
    /// other. Off by default, as a new row of the item menu is.
    pub move_to: bool,
    /// Shell extensions under "Show more options" (off = listed at the bottom of the menu).
    pub shell_submenu: bool,
}

impl Default for MenuPrefs {
    fn default() -> Self {
        Self {
            open_in_new_tab: true,
            open_in_new_window: true,
            copy_path: true,
            pin: true,
            compress: true,
            convert: true,
            tags: true,
            shelf: true,
            terminal: true,
            move_to: false,
            shell_submenu: true,
        }
    }
}

/// Details-view columns that can be hidden (name is always shown).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnPrefs {
    /// The order of the columns after Name, by name (`size`, `type`…), as their headers were
    /// dragged; columns it doesn't name keep their default place.
    pub order: Vec<String>,
    pub modified: bool,
    pub created: bool,
    pub kind: bool,
    pub size: bool,
    /// Widths (px) of modified, created, type, size; dragged in the header.
    pub widths: [u16; 4],
    /// Files' "File tag", "Git status" and "Sync status" columns. Git shows only inside a
    /// repository, sync only in folders with cloud files.
    pub tags: bool,
    pub git: bool,
    pub sync: bool,
    /// Widths of tags, git, sync.
    pub extra_widths: [u16; 3],
    /// Files' commit columns (inside a repository): last commit message, author, date, hash.
    pub git_message: bool,
    pub git_author: bool,
    pub git_date: bool,
    pub git_hash: bool,
    pub git_widths: [u16; 4],
    /// Owner, group and permissions (`rwxr-xr-x`).
    pub owner: bool,
    pub group: bool,
    pub permissions: bool,
    pub unix_widths: [u16; 3],
}

impl Default for ColumnPrefs {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            modified: true,
            created: false,
            kind: true,
            size: true,
            widths: [150, 150, 150, 100],
            tags: true,
            git: true,
            sync: true,
            extra_widths: [130, 120, 150],
            git_message: false,
            git_author: false,
            git_date: false,
            git_hash: false,
            git_widths: [240, 130, 140, 90],
            owner: false,
            group: false,
            permissions: false,
            unix_widths: [110, 110, 100],
        }
    }
}

/// Where the quick search's "search the web" row sends the query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WebSearch {
    #[default]
    Google,
    Bing,
    DuckDuckGo,
    Yandex,
}

/// Which buttons the navigation row shows. Shortcuts and commands work regardless.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AddressBarButtons {
    pub command_palette: bool,
    pub search: bool,
    pub hidden_items: bool,
    pub split_view: bool,
    pub swap_panes: bool,
}

impl Default for AddressBarButtons {
    fn default() -> Self {
        Self { command_palette: true, search: true, hidden_items: false, split_view: false, swap_panes: false }
    }
}

/// A tab of the saved session that is pinned or has a name of its own. Kept apart from
/// `session_tabs` (a list of places) so a settings file from before tabs could be pinned or named
/// still loads: it simply has none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionTabMark {
    /// The tab it belongs to: an index into `session_tabs`.
    pub tab: usize,
    pub pinned: bool,
    /// The name the user gave the tab ("" = none, the folder's name shows).
    pub name: String,
}

/// A group of folders in the sidebar (`Settings::sidebar_groups`): its name, its folders in the user's order, and whether it is folded
/// shut with a click on its heading. Groups are told apart by their names, which are kept unique (`sidebar_groups::checked_name`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarGroup {
    pub name: String,
    pub folders: Vec<std::path::PathBuf>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub folded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemePref,
    /// UI language (`system` follows the Windows UI language).
    pub language: Lang,
    pub default_view: DefaultView,
    /// Buttons shown in the navigation row.
    pub address_bar_buttons: AddressBarButtons,
    /// Columns view: the current folder stands in the leftmost column; its parents are still
    /// there, to the left, reached by scrolling.
    pub columns_from_folder: bool,
    pub show_hidden: bool,
    pub preview_open: bool,
    /// With two files selected (or one in each pane of a split tab) the preview pane offers to show their diff. Off: the bar would
    /// come up for any two files, most of which are not two versions of one file.
    pub preview_compare: bool,
    pub sidebar_open: bool,
    /// The sidebar as a narrow strip of icons (drag it narrow to get there).
    pub sidebar_rail: bool,
    /// Pane widths (drag the pane edge to resize).
    pub sidebar_width: f32,
    /// Sidebar sections the user turned off ("drives", "cloud", "network", "tags").
    pub sidebar_hidden: Vec<String>,
    /// Sidebar sections folded shut with a click on their heading ("pinned", "drives", "cloud", "network", "tags"): the
    /// heading stays, the rows under it go. Not a choice of Settings but where the user left the sidebar, kept across starts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sidebar_folded: Vec<String>,
    /// Pinned folders and drives open into their subfolders in the sidebar.
    pub sidebar_tree: bool,
    /// Groups of folders in the sidebar under names of the user's own, under the pinned folders, as OneCommander has them
    /// (`crate::sidebar_groups`). Shown while `sidebar_groups_on` is; kept when it is switched off. The pins stay a list of their own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sidebar_groups: Vec<SidebarGroup>,
    /// The sidebar's folder groups and their New group button (Settings › Appearance › Sidebar sections; off by default).
    pub sidebar_groups_on: bool,
    /// How many folders the sidebar's "Recent folders" section lists, the last visited ones, under the pins; 0, the
    /// default: no such section.
    pub sidebar_recent: usize,
    /// The List layout fills each column from top to bottom and scrolls sideways, as
    /// Explorer's List does.
    pub list_columns_first: bool,
    /// Details: an arrow before each folder opens it in place, under its row (Dolphin's
    /// expandable folders).
    pub expand_folders: bool,
    pub preview_width: f32,
    /// The picture's height in the preview pane (drag the line under it). `None`: the usual 232 px; written only
    /// once the user has moved it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_picture_height: Option<f32>,
    /// The terminal pane's height (drag its top edge).
    pub terminal_height: f32,
    pub restore_session: bool,
    /// Last session's tab locations ("" = Home).
    pub session_tabs: Vec<String>,
    pub session_active: usize,
    /// The tabs of the last session that were pinned or named (see [`SessionTabMark`]).
    pub session_tab_marks: Vec<SessionTabMark>,
    /// User pins. `None` = the default known folders.
    pub pinned: Option<Vec<PathBuf>>,
    /// Folder aliases: `@name` in the address box (Files' folder aliases).
    pub folder_aliases: std::collections::BTreeMap<String, PathBuf>,
    /// Closing the last window keeps rfiles in the notification area (Files' "leave app
    /// running in the background"): the next window opens instantly.
    pub run_in_background: bool,
    /// Status bar: how long the folder took to list (developer info).
    pub show_perf_info: bool,
    /// A notification when a long operation finishes while rfiles is not in front.
    pub notify_long_ops: bool,
    /// A sound when a copy, move or other long operation ends (off; "like in TeraCopy"): the desktop's own event sounds.
    pub sound_long_ops: bool,
    /// Disk usage's Duplicates tab leaves out files under this many MB (0: every file that is not empty). 1 MB by default: small
    /// files are many, take long to compare and free little.
    pub duplicates_min_mb: u32,
    /// Newer releases (GitHub Releases) are looked for in the background (never installed
    /// without asking).
    pub auto_update: bool,
    /// The one-time "star it on GitHub" strip: first start (Unix ms), starts so far, and
    /// whether it was answered (starred or dismissed).
    pub first_start_ms: i64,
    pub starts: u32,
    pub star_asked: bool,
    /// The one-time move from "details" to "adaptive" (0.3.3) has been made.
    pub adaptive_offered: bool,
    pub show_extensions: bool,
    /// A line with the size under each tile's name in the grid (off). A folder's size when it is known (Calculate folder
    /// sizes, or measured by hand).
    pub tile_size_line: bool,
    /// Custom shortcuts: keystroke → action, e.g. `"ctrl-k" = "NewFolder"` (names as in the
    /// command palette's actions; `rfiles::` prefix optional). Applied at startup.
    pub keybindings: std::collections::BTreeMap<String, String>,
    /// Last window placement: [x, y, width, height, maximized (0/1)].
    pub window: Option<[f32; 5]>,

    // ---- General
    /// Older versions' date choice: turned into `date_pattern` / `relative_dates` once, never
    /// written again.
    #[serde(skip_serializing)]
    pub date_format: DatePref,
    /// How dates are written, e.g. "dd/mm/yyyy hh:mm" (see `rf_core::format::parse_date_pattern`).
    /// Empty only in files from before the field (see `migrate`).
    pub date_pattern: String,
    /// The file list shows recent times as "5 min ago".
    pub relative_dates: bool,
    pub startup: StartupPref,
    pub startup_pages: Vec<String>,
    /// Switch to tabs opened with Ctrl+click / middle click / "Open in new tab".
    pub focus_new_tab: bool,
    /// The tabs stand in a column down the left of the window instead of a strip across the top, as browsers' vertical tabs.
    /// Off by default.
    pub vertical_tabs: bool,
    /// How wide that column is while it is out: its edge is dragged, and the width is kept here (200 px by default). A
    /// collapsed column is `VTAB_COLLAPSED_W` wide whatever this says.
    pub vertical_tabs_width: f32,
    /// The column at the left is collapsed to a narrow strip of icons, as a browser's vertical tabs. Off by default.
    pub vertical_tabs_collapsed: bool,
    /// A new tab stands right after the one in front instead of at the end of the row.
    pub new_tabs_beside: bool,
    /// A folder asked for in a new tab that a tab already shows switches to that tab instead.
    pub reuse_existing_tab: bool,
    /// New tabs start split in two panes.
    pub dual_pane_new_tabs: bool,
    /// Which pane closes when dual pane is switched off (the right one by default).
    pub dual_pane_close: DualPaneClose,
    /// Dual pane side by side (true) or stacked (false).
    pub dual_pane_vertical: bool,
    /// In dual pane, each pane shows its own folder's path above it, every folder of it a step to click: the address bar
    /// shows only the active pane's.
    pub dual_pane_paths: bool,
    /// In dual pane, the strip above each pane also has that pane's own Back and Up buttons (they act on that pane,
    /// whichever is in front). Off by default.
    pub pane_nav_buttons: bool,
    /// The first pane's share of a split tab (drag the divider; a double click halves it).
    pub dual_pane_split: f32,
    pub menu: MenuPrefs,
    pub smooth_scroll: bool,

    // ---- Appearance
    /// A scrollbar over the Details and Grid lists.
    pub show_scrollbar: bool,
    pub animations: AnimPref,
    pub backdrop: BackdropPref,
    /// Background tint color (0xRRGGBB), `None` = the backdrop as is.
    pub tint: Option<u32>,
    pub background_image: Option<PathBuf>,
    /// 0.05 … 0.6
    pub background_opacity: f32,
    /// UI font family; `None` = Segoe UI Variable / system.
    pub font: Option<String>,
    /// The text size of the windows, percent of the usual (87, 93, 100, 112 or 125). It sets the windows' base size, which the
    /// texts are measured in. A theme folder's `text_percent` wins while the theme is chosen.
    pub text_percent: u16,
    /// The theme folder in use (`themes/<name>` in the settings folder: colours, icons, font, text size); empty: none.
    pub theme_folder: String,
    pub show_toolbar: bool,
    pub show_statusbar: bool,
    /// Show the combined duration of selected video/audio files in the status bar. Off by default.
    pub statusbar_media_duration: bool,

    // ---- Layout
    /// One layout/sort for every folder (off = each folder remembers its own).
    pub sync_layout: bool,
    pub default_sort: rf_core::SortKey,
    pub default_sort_desc: bool,
    pub default_group: String,
    pub folders_first: bool,
    /// Files before folders (ignored while `folders_first` is on).
    pub files_first: bool,
    pub columns: ColumnPrefs,

    // ---- Files & folders
    pub show_system_files: bool,
    /// Names starting with "." count as hidden when off.
    pub show_dot_files: bool,
    /// Linux: how drives are named.
    pub drive_names: DriveNames,
    /// Linux: the address bar shows a network folder as its address (`smb://nas/media`)
    /// rather than where it is mounted (`/run/user/1000/kio-fuse-…/smb/nas/media`).
    pub address_shows_url: bool,
    pub show_thumbnails: bool,
    pub show_checkboxes: bool,
    pub single_click: ClickPref,
    pub open_folders_in_new_tab: bool,
    pub confirm_delete: DeletePref,
    pub warn_extension_change: bool,
    pub select_on_hover: bool,
    /// Total Commander's keys in the file list: F5 copies and F6 moves the selection to the other pane, F7 makes a folder, Insert
    /// marks the item under the keyboard and steps on, Space marks, * marks all, F3 previews. Off: F5 refreshes and F6 switches
    /// panes, as before.
    pub tc_keys: bool,
    /// Tab and Shift+Tab go round the window's parts: the tab bar (Left and Right pick a tab, Enter brings it forward), the sidebar
    /// (Up and Down move, Enter opens), the left pane and the right one of a split tab. Off by default.
    pub tab_focus_cycle: bool,
    /// With `tc_keys`: F5, F6 and F8 (Delete) first show Total Commander's question: the items, and for a copy or a move the target
    /// folder in a box that can be edited. Off: they act at once, as before.
    pub tc_confirm_ops: bool,
    /// Files dragged over a folder and held there for a moment open that folder (a list row, a sidebar place, a folder of the
    /// address bar), as in Finder, so the drop can go deeper (`spring_load`).
    pub spring_folders: bool,
    /// The conversion dialogs' remembered rows, by family and format ("picture:JPEG"): see `convert_defaults`.
    pub convert_defaults: std::collections::BTreeMap<String, Vec<usize>>,
    /// A new file or folder opens its rename box as soon as it is listed, its name selected, so the name can be typed
    /// right away. Off: the new item is only selected.
    pub rename_new_item: bool,
    pub double_click_up: bool,
    /// A ".." row first in the file list, the folder above, as in Total Commander: a double click
    /// or Enter on it goes up. It is no item (nothing selects, counts, drags or deletes it). Off.
    pub parent_row: bool,
    pub select_previous_on_up: bool,
    pub decimal_sizes: bool,
    pub calculate_folder_sizes: bool,
    /// Folders show their size on disk (files rounded up to whole clusters) instead of the sum
    /// of their file sizes.
    pub folder_size_on_disk: bool,
    /// Our own parallel engine for copies, moves to other drives and permanent deletes
    /// (off: Windows' engine for everything, like Explorer).
    pub fast_file_ops: bool,
    /// Check copies after writing them.
    pub copy_verify: CopyVerify,
    /// Copy speed limit in MB/s (0 = none).
    pub copy_speed_limit: u32,
    /// Double-clicking a ZIP/7z/tar opens it like a folder (read-only).
    pub browse_archives: bool,
    /// After extracting an archive into a new folder, that folder opens in a tab.
    pub open_after_extract: bool,
    /// Our own name index of the local drives: searching in subfolders takes milliseconds.
    pub name_index: bool,
    /// Folders left out of the name index (searching inside them walks the disk).
    pub index_excluded: Vec<String>,

    // ---- Developer tools
    pub ide_button: IdePref,
    /// Editor to open folders with ("code" when empty and VS Code is installed).
    pub ide_path: String,

    // ---- Advanced
    pub show_flatten: bool,
    /// The terminal "Open in terminal" and "Run command here" use (its program, maybe with
    /// options); empty = the desktop's.
    pub terminal: String,

    // ---- DirectLook (Hızlı Bakış, ayrı program): ayarları kendi dosyasında (`look::config`)
    /// DirectLook kullanılsın mı (kapalıyken rfiles onu başlatmaz, Boşluk bir şey yapmaz).
    pub directlook_enabled: bool,

    // ---- Quick search (quick_search.rs)
    /// The quick search: apps, files, bookmarks, the web (a desktop shortcut opens it).
    pub quick_search: bool,
    /// A global shortcut for it through the desktop portal (`global_keys`).
    pub global_shortcut: bool,
    pub web_search: WebSearch,
    /// Chrome's and Edge's bookmarks are searched too (read on this PC only).
    pub quick_search_bookmarks: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemePref::System,
            language: Lang::System,
            default_view: DefaultView::Adaptive,
            address_bar_buttons: AddressBarButtons::default(),
            columns_from_folder: false,
            show_hidden: false,
            preview_open: true,
            preview_compare: false,
            sidebar_open: true,
            sidebar_rail: false,
            sidebar_width: 232.,
            sidebar_hidden: Vec::new(),
            sidebar_folded: Vec::new(),
            sidebar_tree: false,
            sidebar_groups: Vec::new(),
            sidebar_groups_on: false,
            sidebar_recent: 0,
            list_columns_first: false,
            expand_folders: true,
            preview_width: 300.,
            preview_picture_height: None,
            terminal_height: 260.,
            restore_session: true,
            session_tabs: Vec::new(),
            session_active: 0,
            session_tab_marks: Vec::new(),
            pinned: None,
            folder_aliases: Default::default(),
            run_in_background: false,
            show_perf_info: false,
            notify_long_ops: true,
            sound_long_ops: false,
            duplicates_min_mb: 1,
            auto_update: true,
            first_start_ms: 0,
            starts: 0,
            star_asked: false,
            adaptive_offered: false,
            show_extensions: true,
            tile_size_line: false,
            keybindings: Default::default(),
            window: None,
            date_format: DatePref::Application,
            date_pattern: String::new(),
            relative_dates: true,
            startup: StartupPref::Continue,
            startup_pages: Vec::new(),
            focus_new_tab: false,
            vertical_tabs: false,
            vertical_tabs_width: 200.0,
            vertical_tabs_collapsed: false,
            new_tabs_beside: false,
            reuse_existing_tab: false,
            dual_pane_new_tabs: false,
            dual_pane_close: DualPaneClose::Right,
            dual_pane_vertical: true,
            dual_pane_paths: true,
            pane_nav_buttons: false,
            dual_pane_split: 0.5,
            menu: MenuPrefs::default(),
            smooth_scroll: true,
            show_scrollbar: true,
            animations: AnimPref::System,
            backdrop: BackdropPref::Mica,
            tint: None,
            background_image: None,
            background_opacity: 0.2,
            font: None,
            text_percent: 100,
            theme_folder: String::new(),
            show_toolbar: true,
            show_statusbar: true,
            statusbar_media_duration: false,
            sync_layout: false,
            default_sort: rf_core::SortKey::Name,
            default_sort_desc: false,
            default_group: "none".into(),
            folders_first: true,
            files_first: false,
            columns: ColumnPrefs::default(),
            show_system_files: false,
            show_dot_files: true,
            drive_names: DriveNames::Auto,
            address_shows_url: true,
            show_thumbnails: true,
            show_checkboxes: false,
            single_click: ClickPref::Never,
            open_folders_in_new_tab: false,
            confirm_delete: DeletePref::PermanentOnly,
            warn_extension_change: true,
            select_on_hover: false,
            tc_keys: false,
            tab_focus_cycle: false,
            tc_confirm_ops: false,
            spring_folders: false,
            convert_defaults: Default::default(),
            rename_new_item: true,
            double_click_up: true,
            parent_row: false,
            select_previous_on_up: true,
            decimal_sizes: false,
            calculate_folder_sizes: false,
            folder_size_on_disk: false,
            fast_file_ops: true,
            copy_verify: CopyVerify::Off,
            copy_speed_limit: 0,
            browse_archives: true,
            open_after_extract: false,
            name_index: true,
            index_excluded: Vec::new(),
            ide_button: IdePref::GitRepos,
            ide_path: String::new(),
            show_flatten: false,
            terminal: String::new(),
            directlook_enabled: true,
            quick_search: true,
            global_shortcut: false,
            web_search: WebSearch::Google,
            quick_search_bookmarks: true,
        }
    }
}

impl Global for Settings {}

static THEME: AtomicU8 = AtomicU8::new(0);
static SOLID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static ANIM: AtomicU8 = AtomicU8::new(0);

static DRIVE_NAMES: AtomicU8 = AtomicU8::new(0);

static TILE_SIZE_LINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A grid tile has a line with the item's size under its name (`Settings::tile_size_line`).
pub fn tile_size_line() -> bool {
    TILE_SIZE_LINE.load(Ordering::Relaxed)
}

static ADDRESS_URL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Linux: whether the address bar shows network folders as their address (Settings → Files
/// and folders), readable without an `App`.
// used by the Linux build only
pub fn address_shows_url() -> bool {
    ADDRESS_URL.load(Ordering::Relaxed)
}

/// How drives are named (Settings → Files and folders), readable without an `App`.
// used by the Linux build only
pub fn drive_names() -> DriveNames {
    match DRIVE_NAMES.load(Ordering::Relaxed) {
        1 => DriveNames::MountPoint,
        2 => DriveNames::Folder,
        3 => DriveNames::Device,
        _ => DriveNames::Auto,
    }
}

/// Whether UI animations play (Settings → Appearance → Animations; "System" follows Windows'
/// Animation effects, read each time: it's one cheap call and may change while we run).
pub fn animations() -> bool {
    match ANIM.load(Ordering::Relaxed) {
        x if x == AnimPref::On as u8 => true,
        x if x == AnimPref::Off as u8 => false,
        _ => rf_linux::sysparams::client_area_animation(),
    }
}

/// "Solid" background material: the palette paints an opaque window background.
pub fn solid_backdrop() -> bool {
    SOLID.load(Ordering::Relaxed)
}

/// Read by `Palette::for_window` without needing an `App`.
pub fn theme_override() -> ThemePref {
    match THEME.load(Ordering::Relaxed) {
        1 => ThemePref::Light,
        2 => ThemePref::Dark,
        _ => ThemePref::System,
    }
}

pub fn path() -> Option<PathBuf> {
    app_dir().map(|d| d.join("settings.toml"))
}

impl Settings {
    /// Whether a sidebar section is folded shut (`sidebar_folded`).
    pub(crate) fn sidebar_section_folded(&self, key: &str) -> bool {
        self.sidebar_folded.iter().any(|k| k == key)
    }

    /// Folds a sidebar section shut, or opens a folded one again (a click on its heading).
    pub(crate) fn toggle_sidebar_section(&mut self, key: &str) {
        if self.sidebar_section_folded(key) {
            self.sidebar_folded.retain(|k| k != key);
        } else {
            self.sidebar_folded.push(key.to_string());
        }
    }
}

#[cfg(test)]
mod sidebar_fold_tests {
    use super::Settings;

    /// A click on a sidebar section's heading folds it, a second click opens it; the other sections stay as they were,
    /// and the state survives the settings file. A file from before folding has every section open.
    #[test]
    fn a_sidebar_section_folds_and_opens_again_and_is_kept() {
        let mut s = Settings::default();
        assert!(!s.sidebar_section_folded("drives"), "every section starts open");
        assert!(!toml::to_string_pretty(&s).unwrap().contains("sidebar_folded"), "default settings must not gain keys");
        s.toggle_sidebar_section("drives");
        s.toggle_sidebar_section("tags");
        assert!(s.sidebar_section_folded("drives") && s.sidebar_section_folded("tags"));
        assert!(!s.sidebar_section_folded("pinned"), "folding one section leaves the others open");
        let back: Settings = toml::from_str(&toml::to_string_pretty(&s).unwrap()).unwrap();
        assert!(back.sidebar_section_folded("drives") && back.sidebar_section_folded("tags"), "kept across a restart");
        s.toggle_sidebar_section("drives");
        assert!(!s.sidebar_section_folded("drives"), "a second click opens it again");
        assert_eq!(s.sidebar_folded, ["tags"], "opened, it leaves nothing behind");
    }
}

impl Settings {
    pub fn load() -> Self {
        let s: Settings = path()
            .and_then(|p| {
                let text = match rf_core::read_config(&p) {
                    Ok(t) => t,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                    Err(e) => {
                        // unreadable (not UTF-8, locked): keep it aside rather than overwrite it
                        log::warn!("settings: {e}");
                        rf_core::backup_corrupt(&p);
                        return None;
                    }
                };
                match Self::parse_lenient(text.trim_start_matches('\u{feff}')) {
                    Ok(s) => Some(s),
                    Err(e) => {
                        // a typo while hand-editing must not cost the user every setting:
                        // keep the file aside, start with defaults
                        log::warn!("settings: {e}");
                        rf_core::backup_corrupt(&p);
                        None
                    }
                }
            })
            .unwrap_or_default();
        let mut s = s;
        s.migrate();
        s.apply_side_effects();
        s
    }

    /// Brings settings written by older versions up to date.
    fn migrate(&mut self) {
        // the date dropdown became a pattern and a switch: carry the old choice over
        if self.date_pattern.trim().is_empty() {
            self.date_pattern = match self.date_format {
                DatePref::Universal => "yyyy-mm-dd hh:mm",
                DatePref::DayMonthYear => "dd/mm/yyyy hh:mm",
                DatePref::Application | DatePref::System => rf_core::format::DEFAULT_DATE_PATTERN,
            }
            .to_string();
            self.relative_dates = self.date_format == DatePref::Application;
        }
        // older files: "restore_session = false" means "start with a new tab"
        if !self.restore_session && self.startup == StartupPref::Continue {
            self.startup = StartupPref::NewTab;
            self.restore_session = true;
        }
        // "details" was the default before 0.3.3, so it says nothing about a choice: move it
        // once to "adaptive" (plain folders still open as details). Grid and columns stay.
        if !self.adaptive_offered {
            if self.default_view == DefaultView::Details {
                self.default_view = DefaultView::Adaptive;
            }
            self.adaptive_offered = true;
        }
    }

    /// Field by field: a value this version doesn't understand (a newer build's theme, a
    /// mistyped enum) falls back to its default instead of resetting every setting. Only a
    /// TOML syntax error fails.
    fn parse_lenient(text: &str) -> Result<Settings, toml::de::Error> {
        let table: toml::Table = toml::from_str(text)?;
        let mut base = toml::Table::try_from(Settings::default()).unwrap_or_default();
        for (k, v) in table {
            let mut trial = base.clone();
            trial.insert(k.clone(), v);
            if Settings::deserialize(toml::Value::Table(trial.clone())).is_ok() {
                base = trial;
            } else {
                log::warn!("settings: ignoring invalid value for '{k}'");
            }
        }
        Ok(Settings::deserialize(toml::Value::Table(base)).unwrap_or_default())
    }

    /// For "Import settings".
    pub fn parse_lenient_pub(text: &str) -> Result<Settings, toml::de::Error> {
        let mut s = Self::parse_lenient(text)?;
        s.migrate();
        Ok(s)
    }

    fn apply_side_effects(&self) {
        sync_name_index(self.name_index, &self.index_excluded);
        crate::i18n::set(self.language);
        crate::aliases::set(self.folder_aliases.clone());
        crate::background::sync_tray(self.run_in_background);
        rf_core::format::set_date_format(&self.date_pattern, self.relative_dates);
        rf_core::format::set_decimal_sizes(self.decimal_sizes);
        // the theme first: its text size wins over the personal one
        crate::themes::set(&self.theme_folder);
        TEXT_PERCENT.store(crate::themes::text_percent().unwrap_or(self.text_percent), Ordering::Relaxed);
        SOLID.store(self.backdrop == BackdropPref::Solid, Ordering::Relaxed);
        ANIM.store(self.animations as u8, Ordering::Relaxed);
        DRIVE_NAMES.store(self.drive_names as u8, Ordering::Relaxed);
        ADDRESS_URL.store(self.address_shows_url, Ordering::Relaxed);
        TILE_SIZE_LINE.store(self.tile_size_line, Ordering::Relaxed);
        THEME.store(
            match self.theme {
                ThemePref::System => 0,
                ThemePref::Light => 1,
                ThemePref::Dark => 2,
            },
            Ordering::Relaxed,
        );
    }

    pub fn save(&self) {
        // One writer at a time; a unique temp name per write (saves come from several threads).
        static LOCK: parking_lot::Mutex<u64> = parking_lot::Mutex::new(0);
        let mut n = LOCK.lock();
        *n += 1;
        let Some(p) = path() else { return };
        match toml::to_string_pretty(self) {
            Ok(text) => {
                if let Some(dir) = p.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                // write-then-rename so a crash never leaves a half-written file
                let tmp = p.with_extension(format!("toml.{}.{}.tmp", std::process::id(), *n));
                if std::fs::write(&tmp, text).is_ok() {
                    let _ = std::fs::rename(&tmp, &p);
                }
            }
            Err(e) => log::warn!("settings save: {e}"),
        }
    }
}

/// Keeps gpui-component widgets (inputs, menus) in the same light/dark mode as our palette.
pub fn apply_component_theme(cx: &mut App) {
    use gpui_kit::component::theme::{Theme, ThemeMode};
    match cx.global::<Settings>().theme {
        ThemePref::Light => Theme::change(ThemeMode::Light, None, cx),
        ThemePref::Dark => Theme::change(ThemeMode::Dark, None, cx),
        ThemePref::System => Theme::sync_system_appearance(None, cx),
    }
    // The component root paints the theme background under every window; keep it clear so
    // the Mica backdrop shows through (our own surfaces bring their own fills).
    Theme::update(cx, |t| t.background = gpui_kit::transparent_black());
    // the theme folder's font while it is available, else the chosen font, else the desktop's
    crate::themes::prepare_font(cx);
    if let Some(f) = crate::themes::font().or_else(|| cx.global::<Settings>().font.clone()) {
        Theme::update(cx, |t| t.font_family = f.into());
    } else if std::path::Path::new(r"C:\Windows\Fonts\SegUIVar.ttf").exists() {
        Theme::update(cx, |t| t.font_family = "Segoe UI Variable Text".into());
    } else if let Some(f) = crate::sys::ui_font() {
        // Linux: the desktop's own UI font
        Theme::update(cx, |t| t.font_family = f.into());
    }
}

/// Mutates the global settings, applies side effects, saves in the background and refreshes windows.
pub fn update(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    cx.update_global::<Settings, _>(|s, _| f(s));
    let s = cx.global::<Settings>().clone();
    s.apply_side_effects();
    apply_component_theme(cx);
    std::thread::spawn(move || s.save());
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_new_item_opens_its_rename_box_unless_turned_off() {
        // a file from before the switch: on, as rfiles always did
        assert!(super::Settings::parse_lenient("").unwrap().rename_new_item);
        let off = super::Settings::parse_lenient("rename_new_item = false\n").unwrap();
        assert!(!off.rename_new_item);
        let text = toml::to_string(&off).unwrap();
        assert!(!super::Settings::parse_lenient(&text).unwrap().rename_new_item, "kept off through a save");
    }

    #[test]
    fn old_date_choices_become_patterns() {
        let load = |text: &str| {
            let mut s = super::Settings::parse_lenient(text).unwrap();
            s.migrate();
            (s.date_pattern, s.relative_dates)
        };
        assert_eq!(load(""), ("dd.mm.yyyy hh:mm".to_string(), true));
        assert_eq!(load("date_format = \"application\"\n"), ("dd.mm.yyyy hh:mm".to_string(), true));
        assert_eq!(load("date_format = \"system\"\n"), ("dd.mm.yyyy hh:mm".to_string(), false));
        assert_eq!(load("date_format = \"universal\"\n"), ("yyyy-mm-dd hh:mm".to_string(), false));
        assert_eq!(load("date_format = \"daymonthyear\"\n"), ("dd/mm/yyyy hh:mm".to_string(), false));
        // once there is a pattern, the old field says nothing any more
        assert_eq!(load("date_format = \"universal\"\ndate_pattern = \"dd-mm-yyyy\"\nrelative_dates = true\n"), ("dd-mm-yyyy".to_string(), true));
        // and it isn't written back
        let text = toml::to_string(&super::Settings::default()).unwrap();
        assert!(!text.contains("date_format"), "{text}");
    }

    #[test]
    fn details_moves_to_adaptive_once() {
        // a file from before the move: details becomes adaptive
        let mut s = super::Settings::parse_lenient("default_view = \"details\"\n").unwrap();
        s.migrate();
        assert_eq!(s.default_view, super::DefaultView::Adaptive);
        assert!(s.adaptive_offered);
        // chosen afterwards: stays
        let mut s = super::Settings::parse_lenient("default_view = \"details\"\nadaptive_offered = true\n").unwrap();
        s.migrate();
        assert_eq!(s.default_view, super::DefaultView::Details);
        // grid was a real choice
        let mut s = super::Settings::parse_lenient("default_view = \"grid\"\n").unwrap();
        s.migrate();
        assert_eq!(s.default_view, super::DefaultView::Grid);
    }

    use super::{Settings, ThemePref};

    #[test]
    fn roundtrip_and_defaults() {
        let s = Settings { show_hidden: true, session_tabs: vec!["C:\\".into()], ..Default::default() };
        let t = toml::to_string_pretty(&s).unwrap();
        let back: Settings = toml::from_str(&t).unwrap();
        assert!(back.show_hidden);
        assert_eq!(back.session_tabs, vec!["C:\\".to_string()]);
        // unknown/missing keys fall back to defaults
        let partial: Settings = toml::from_str("theme = \"dark\"").unwrap();
        assert_eq!(partial.theme, ThemePref::Dark);
        assert!(partial.restore_session);
    }
}

/// Where data that can be rebuilt lives (remembered folder sizes): `%LOCALAPPDATA%\rfiles`,
/// or `RFILES_CONFIG_DIR` when set, so test copies keep their data apart.
pub fn local_data_dir() -> Option<std::path::PathBuf> {
    if let Some(d) = std::env::var_os("RFILES_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(std::path::PathBuf::from(d));
    }
    dirs::data_local_dir().map(|d| d.join("rfiles"))
}

/// The windows' text size, percent of the usual (`Settings::text_percent`, or the theme folder's).
static TEXT_PERCENT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(100);

/// The windows' base size (`rem`) for a text size in percent; 16 px is the usual.
pub fn rem_for(percent: u16) -> f32 {
    16.0 * f32::from(percent.clamp(75, 125)) / 100.0
}

/// The base size the windows' texts are measured in now.
pub fn text_rem() -> f32 {
    rem_for(TEXT_PERCENT.load(Ordering::Relaxed))
}

/// Gives a window the text size (Settings > Appearance > Text size). Called at the top of each window's render.
pub fn apply_text_size(window: &mut gpui_kit::Window) {
    let rem = gpui_kit::px(text_rem());
    if window.rem_size() != rem {
        window.set_rem_size(rem);
    }
}

/// `~/.config/rfiles`, or `RFILES_CONFIG_DIR` when set (portable use, tests).
pub fn app_dir() -> Option<std::path::PathBuf> {
    if let Some(d) = std::env::var_os("RFILES_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(std::path::PathBuf::from(d));
    }
    dirs::config_dir().map(|d| d.join("rfiles"))
}

#[cfg(test)]
mod text_size_tests {
    #[test]
    fn the_text_size_sets_the_base_size_within_its_range() {
        assert_eq!(super::rem_for(100), 16.0);
        assert_eq!(super::rem_for(125), 20.0);
        assert_eq!(super::rem_for(75), 12.0);
        assert_eq!(super::rem_for(0), 12.0, "a broken settings file cannot make the text vanish");
        assert_eq!(super::rem_for(400), 20.0);
        // an old settings file without the field reads as the usual size
        let s = super::Settings::parse_lenient("").unwrap();
        assert_eq!(s.text_percent, 100);
        assert!(s.theme_folder.is_empty());
    }
}

#[cfg(test)]
mod lenient_tests {
    use super::Settings;

    /// Reading the headers of selected clips costs disk reads: off until the user turns it on.
    #[test]
    fn statusbar_media_duration_defaults_off_and_round_trips() {
        assert!(!Settings::default().statusbar_media_duration);
        assert!(!Settings::parse_lenient("theme = \"dark\"\n").unwrap().statusbar_media_duration);
        let on = Settings { statusbar_media_duration: true, ..Default::default() };
        assert!(Settings::parse_lenient(&toml::to_string_pretty(&on).unwrap()).unwrap().statusbar_media_duration);
    }

    /// The round of Tab over the tab bar, the sidebar and the panes changes what Tab does: off until the user turns it on.
    #[test]
    fn tab_focus_cycle_defaults_off_and_round_trips() {
        assert!(!Settings::default().tab_focus_cycle);
        assert!(!Settings::parse_lenient("theme = \"dark\"\n").unwrap().tab_focus_cycle);
        let custom = Settings { tab_focus_cycle: true, ..Default::default() };
        assert!(Settings::parse_lenient(&toml::to_string_pretty(&custom).unwrap()).unwrap().tab_focus_cycle);
    }

    /// Total Commander's keys change what F5 and F6 do: off until the user turns them on, and kept once on.
    #[test]
    fn tc_keys_default_off_and_round_trip() {
        assert!(!Settings::default().tc_keys);
        assert!(!Settings::parse_lenient("theme = \"dark\"\n").unwrap().tc_keys);
        let custom = Settings { tc_keys: true, ..Default::default() };
        assert!(Settings::parse_lenient(&toml::to_string_pretty(&custom).unwrap()).unwrap().tc_keys);
        assert!(!Settings::default().tc_confirm_ops);
        let custom = Settings { tc_confirm_ops: true, ..Default::default() };
        assert!(Settings::parse_lenient(&toml::to_string_pretty(&custom).unwrap()).unwrap().tc_confirm_ops);
    }

    #[test]
    fn vertical_tabs_default_off_and_round_trip() {
        assert!(!Settings::default().vertical_tabs);
        assert_eq!(Settings::default().vertical_tabs_width, 200.0);
        assert!(!Settings::default().vertical_tabs_collapsed);
        assert!(!Settings::parse_lenient("theme = \"dark\"\n").unwrap().vertical_tabs);
        let custom = Settings { vertical_tabs: true, vertical_tabs_width: 240.0, vertical_tabs_collapsed: true, ..Default::default() };
        let parsed = Settings::parse_lenient(&toml::to_string_pretty(&custom).unwrap()).unwrap();
        assert!(parsed.vertical_tabs);
        assert_eq!(parsed.vertical_tabs_width, 240.0);
        assert!(parsed.vertical_tabs_collapsed);
    }

    #[test]
    fn folder_groups_default_off_and_round_trip_beside_the_pins() {
        let s = Settings::parse_lenient("pinned = ['/home/u/Work']\n").unwrap();
        assert!(!s.sidebar_groups_on && s.sidebar_groups.is_empty(), "older settings files have no groups");
        let groups = vec![
            super::SidebarGroup { name: "Projects".into(), folders: vec!["/home/u/Projects/website".into(), "/home/u/Projects/app".into()], folded: false },
            super::SidebarGroup { name: "Work".into(), folders: vec!["/home/u/Work/clients".into()], folded: true },
        ];
        let on = Settings { sidebar_groups_on: true, sidebar_groups: groups.clone(), pinned: s.pinned.clone(), ..Default::default() };
        let back = Settings::parse_lenient(&toml::to_string_pretty(&on).unwrap()).unwrap();
        assert!(back.sidebar_groups_on);
        assert_eq!(back.sidebar_groups, groups);
        assert_eq!(back.pinned, Some(vec![std::path::PathBuf::from("/home/u/Work")]), "the pins are a list of their own");
    }

    #[test]
    fn unknown_values_fall_back_per_field() {
        let s = Settings::parse_lenient("theme = \"mor\"
show_hidden = true
sidebar_width = \"geniş\"
yeni_alan = 3").unwrap();
        assert!(s.show_hidden, "valid fields survive");
        assert_eq!(s.sidebar_width, Settings::default().sidebar_width);
        assert!(Settings::parse_lenient("[[[bozuk").is_err(), "syntax errors still fail");
    }
}

/// Starts or stops the name index when the setting changes. The first start waits a few seconds
/// so it never competes with opening the window.
fn sync_name_index(on: bool, excluded: &[String]) {
    use std::sync::atomic::{AtomicU8, Ordering};
    // DirectLook reads these settings too: the index is rfiles' (a second indexer would walk
    // every drive again and write the same index files)
    if crate::background::DIRECTLOOK_PROCESS.load(Ordering::Relaxed) {
        return;
    }
    // 0 = not decided yet, 1 = off, 2 = on
    static STATE: AtomicU8 = AtomicU8::new(0);
    static EXCLUDED: parking_lot::Mutex<Option<Vec<String>>> = parking_lot::Mutex::new(None);
    let list_changed = {
        let mut e = EXCLUDED.lock();
        let changed = e.as_deref() != Some(excluded);
        if changed {
            *e = Some(excluded.to_vec());
            rf_linux::nameindex::set_excluded(&excluded.iter().map(std::path::PathBuf::from).collect::<Vec<_>>());
        }
        changed
    };
    let want = if on { 2 } else { 1 };
    let was = STATE.swap(want, Ordering::Relaxed);
    // a changed exclusion list rebuilds a running index (the fresh walk leaves the folders out)
    if was == want && !(on && list_changed && was != 0) {
        return;
    }
    if !on {
        std::thread::spawn(rf_linux::indexer::stop);
        return;
    }
    let delay = if was == 0 { 5 } else { 0 };
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(delay));
        // extra instances (tests, the speed test's) leave it to the main one
        // (RFILES_INDEX=1 indexes there too, for testing)
        // (the Open/Save dialog service too: it lives a couple of minutes)
        let extra = (std::env::var_os("RFILES_MULTI_INSTANCE").is_some() || crate::PICKER_SERVICE.load(Ordering::Relaxed)) && std::env::var_os("RFILES_INDEX").is_none();
        if STATE.load(Ordering::Relaxed) != 2 || std::env::var_os("RFILES_NO_INDEX").is_some() || extra {
            return;
        }
        // a copy with its own settings folder (tests, portable) keeps its index there too
        let dir = match std::env::var_os("RFILES_CONFIG_DIR").filter(|d| !d.is_empty()) {
            Some(cfg) => std::path::PathBuf::from(cfg).join("index"),
            // Linux: the cache folder (`~/.cache/rfiles/index`, never indexed itself)
            None => dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("rfiles").join("index"),
        };
        // RFILES_INDEX_ROOTS="E:\;F:\" picks the roots (testing; Linux: "/data;/home/me")
        let roots = match std::env::var("RFILES_INDEX_ROOTS") {
            Ok(v) => v.split(';').filter(|s| !s.is_empty()).map(std::path::PathBuf::from).collect(),
            Err(_) => rf_linux::indexer::local_roots(),
        };
        rf_linux::indexer::start(roots, dir);
    });
}
