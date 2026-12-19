//! The file-list context menu (Files style): quick action buttons, our own commands, and the
//! shell's items loaded in the background into "Open with", "New" and "Show more options".
//! Shift+right-click still opens the classic Explorer menu.

use std::path::PathBuf;
use std::rc::Rc;

use futures::channel::oneshot;
use gpui_kit::assets::IconName as L;
use gpui_kit::*;
use rf_core::{Location, SortDir, SortKey};
use rf_linux::ctxmenu::{MenuOutcome, ShellItem, ShellTarget};
use rf_linux::fileops::Transfer;

use crate::fluent_menu::{self, Item, Menu, MenuIcon, Pending, Quick, Sub};
use crate::folder_view::{FolderEvent, FolderView, GroupBy, ViewMode};
use crate::t;

/// Shell verbs we show as our own commands (or that make no sense here), hidden from
/// "Show more options" — the same idea as Files' filter list.
const HIDDEN_VERBS: &[&str] = &[
    "open",
    "opennewwindow",
    "opennewtab",
    "opennewprocess",
    "explore",
    "cut",
    "copy",
    "paste",
    "pastelink",
    "delete",
    "rename",
    "properties",
    "link",
    "copyaspath",
    "pintohome",
    "pintohomefile",
    "windows.modernshare",
    "windows.share",
    "openas",
    "newfolder",
    // Windows Terminal's "Open in Terminal" (we have our own)
    "{9f156763-7844-4dc4-b2b1-901f640f5155}",
];

type Me = WeakEntity<FolderView>;

/// A menu action that runs on the folder view.
fn act(me: &Me, f: impl Fn(&mut FolderView, &mut Window, &mut Context<FolderView>) + 'static) -> impl Fn(&mut Window, &mut App) + 'static {
    let me = me.clone();
    move |w, cx| {
        let _ = me.update(cx, |v, cx| f(v, w, cx));
    }
}

fn icon(l: L) -> MenuIcon {
    MenuIcon::Lucide(l)
}

fn cursor() -> (i32, i32) {
    crate::sys::cursor_pos()
}

impl FolderView {
    /// Opens our context menu for the selection (or the folder background) at the mouse.
    pub fn show_context_menu(&mut self, background: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.current_dir() else { return };
        let items = if background { Vec::new() } else { self.selection_paths() };
        let background = background || items.is_empty();
        let me = cx.entity().downgrade();
        let menu = if background { self.background_menu(&me, &dir, cx) } else { self.items_menu(&me, &dir, &items, cx) };
        let menu_view = fluent_menu::show(menu, window.mouse_position(), window, cx);

        // Shell items in the background: QueryContextMenu can take a second with slow extensions.
        let target = if background { ShellTarget::Background(dir.clone()) } else { ShellTarget::Items(items.clone()) };
        let (tx, rx) = oneshot::channel();
        rf_linux::sta::run(move |owner| {
            let _ = tx.send(rf_linux::ctxmenu::build(owner, &target, false).map_err(|e| format!("{e:#}")));
        });
        let menu_weak = menu_view.downgrade();
        cx.spawn(async move |_, cx| {
            let result = rx.await.unwrap_or_else(|_| Err("cancelled".into()));
            let _ = cx.update(|cx| {
                let (more, open_with, new) = match result {
                    Ok((session, shell)) => split_shell_items(&me, session, shell, background, cx),
                    Err(e) => {
                        log::warn!("shell menu: {e}");
                        (Pending::Failed, Pending::Failed, Pending::Failed)
                    }
                };
                // no actions apply (or they couldn't be read): no empty submenu either
                let none = !matches!(&more, Pending::Ready(v) if !v.is_empty());
                let inline = none || !cx.global::<crate::settings::Settings>().menu.shell_submenu;
                if let Some(m) = menu_weak.upgrade() {
                    m.update(cx, |m, cx| {
                        m.set_pending("more", more, cx);
                        m.set_pending("openwith", open_with, cx);
                        m.set_pending("new", new, cx);
                        // Settings: shell extensions listed in the menu itself, not in a submenu
                        if inline {
                            m.inline_pending("more", cx);
                        }
                    });
                }
            });
        })
        .detach();
    }

    fn quick_clipboard(&self, me: &Me, with_items: bool) -> Vec<Quick> {
        // files, or an image or text that pastes as a new file
        let paste_ok = rf_linux::clipboard::has_files() || rf_linux::clipboard::has_content();
        if !with_items {
            return vec![
                Quick::new(L::ClipboardPaste, t!("Paste  (Ctrl+V)"), paste_ok, act(me, |v, w, cx| v.paste(w, cx))),
                Quick::new(L::Wrench, t!("Properties  (Alt+Enter)"), true, act(me, |v, _, cx| v.folder_properties(cx))),
            ];
        }
        vec![
            Quick::new(L::Scissors, t!("Cut  (Ctrl+X)"), true, act(me, |v, w, cx| v.copy_to_clipboard(Transfer::Move, w, cx))),
            Quick::new(L::Copy, t!("Copy  (Ctrl+C)"), true, act(me, |v, w, cx| v.copy_to_clipboard(Transfer::Copy, w, cx))),
            Quick::new(
                L::ClipboardPaste,
                t!("Paste  (Ctrl+V)"),
                paste_ok,
                act(me, |v, w, cx| if v.selected_is_single_dir() { v.paste_into_selected(w, cx) } else { v.paste(w, cx) }),
            ),
            Quick::new(L::TextCursorInput, t!("Rename  (F2)"), true, act(me, |v, w, cx| v.rename_selection(w, cx))),
            Quick::new(L::Trash, t!("Delete  (Del)"), true, act(me, |v, w, cx| v.delete_selected(false, w, cx))),
            Quick::new(L::Wrench, t!("Properties  (Alt+Enter)"), true, act(me, |v, _, cx| v.properties(cx))),
        ]
    }

    fn items_menu(&self, me: &Me, dir: &std::path::Path, items: &[PathBuf], cx: &mut Context<Self>) -> Menu {
        let single_dir = items.len() == 1 && self.selected_is_single_dir();
        let has_files = !self.selected_is_single_dir() || items.len() > 1;
        let target_dir = if single_dir { items[0].clone() } else { dir.to_path_buf() };
        let prefs = cx.global::<crate::settings::Settings>();
        let (mp, show_flatten) = (prefs.menu.clone(), prefs.show_flatten);
        let mut v: Vec<Item> = Vec::new();

        v.push(Item::action(t!("Open"), icon(L::SquareArrowOutUpRight), act(me, |v, _, cx| v.open_selected(cx))).hint("Enter"));
        if single_dir {
            let (a, b) = (target_dir.clone(), target_dir.clone());
            if mp.open_in_new_tab {
                v.push(Item::action(t!("Open in new tab"), icon(L::SquarePlus), act(me, move |_, _, cx| {
                    cx.emit(FolderEvent::OpenInNewTab(Location::Path(a.clone())))
                })));
            }
            if mp.open_in_new_window {
                v.push(Item::action(t!("Open in new window"), icon(L::AppWindow), act(me, move |_, _, cx| {
                    cx.emit(FolderEvent::OpenInNewWindow(Location::Path(b.clone())))
                })));
            }
            if self.dual {
                let c = target_dir.clone();
                v.push(Item::action(t!("Open in other pane"), icon(L::Columns2), act(me, move |_, _, cx| {
                    cx.emit(FolderEvent::OpenInOtherPane(Location::Path(c.clone())))
                })));
            }
        }
        if has_files {
            v.push(Item::Sub { label: t!("Open with").into(), icon: icon(L::LayoutGrid), items: Sub::Pending { key: "openwith", fallback: None } });
        }
        // a disk image: attach it as a drive (opening it shows it as an archive)
        if items.len() == 1 && rf_linux::udisks::is_disk_image(&items[0]) 
            // (not one inside another archive; an image itself splits as its own root)
            && !crate::archive_view::split_inside(&items[0]).is_some_and(|(_, inner)| !inner.as_os_str().is_empty())
        {
            let img = items[0].clone();
            v.push(Item::action(t!("Mount"), icon(L::HardDrive), act(me, move |v, _, cx| v.mount_image(img.clone(), cx))));
        }
        if self.is_search() && items.len() == 1 {
            let p = items[0].clone();
            v.push(Item::action(t!("Open file location"), icon(L::FolderOpen), act(me, move |v, _, cx| {
                if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
                    v.set_reselect(name.to_string_lossy().into_owned());
                    v.navigate(Location::Path(parent.to_path_buf()), cx);
                }
            })));
        }
        v.push(Item::Separator);
        if mp.copy_path {
            v.push(Item::action(t!("Copy item path"), icon(L::ClipboardCopy), act(me, |v, _, cx| v.copy_path(cx))).hint("Ctrl+Shift+C"));
        }
        if crate::archive_view::split(dir).is_none() {
            let sel = items.to_vec();
            v.push(Item::action(t!("Create link"), icon(L::Link), act(me, move |v, _, cx| v.create_links_beside(sel.clone(), cx))));
        }
        if crate::archive_view::split(dir).is_none() && !self.is_search() {
            v.push(Item::action(t!("Duplicate"), icon(L::CopyPlus), act(me, |v, _, cx| v.duplicate_selected(cx))).hint("Ctrl+Alt+D"));
        }
        if !self.is_search() {
            let sel = items.to_vec();
            v.push(Item::action(t!("New folder with selection"), icon(L::FolderInput), act(me, move |v, _, cx| v.folder_with_selection(sel.clone(), cx))));
        }
        if single_dir && crate::archive_view::split(&target_dir).is_none() {
            let d = target_dir.clone();
            v.push(Item::action(t!("Show disk usage"), icon(L::ChartPie), act(me, move |_, _, cx| {
                cx.emit(FolderEvent::OpenInNewTab(Location::DiskUsage(d.clone())))
            })));
        }
        if single_dir && mp.pin {
            let d = target_dir.clone();
            v.push(Item::action(t!("Pin to sidebar"), icon(L::Pin), act(me, move |v, _, cx| v.pin(d.clone(), cx))));
        }
        // the sidebar's folder groups, while they are on: Add to group, Remove from group
        if single_dir && crate::archive_view::split(&target_dir).is_none() && target_dir.parent().is_some() {
            v.extend(crate::sidebar_groups::menu_items(&target_dir, cx));
        }
        if single_dir && crate::archive_view::split(&target_dir).is_none() {
            let d = target_dir.clone();
            let label = match crate::aliases::name_of(&d) {
                Some(n) => format!("{} (@{n})…", t!("Edit alias")),
                None => format!("{}…", t!("Add alias")),
            };
            v.push(Item::action(label, icon(L::AtSign), move |w, cx| crate::aliases::edit_dialog(d.clone(), w, cx)));
        }
        // leave a folder (a build output, a huge cache) out of the search index (Linux: paths
        // are case-sensitive)
        if single_dir && cx.global::<crate::settings::Settings>().name_index && crate::archive_view::split(&target_dir).is_none() {
            let key = target_dir.to_string_lossy().trim_end_matches(std::path::MAIN_SEPARATOR).to_string();
            let key = if key.is_empty() { std::path::MAIN_SEPARATOR.to_string() } else { key };
            let same = |e: &String, k: &str| e == k;
            let out = cx.global::<crate::settings::Settings>().index_excluded.iter().any(|e| same(e, &key));
            v.push(
                Item::action(t!("Leave out of the search index"), icon(L::SearchSlash), move |_, cx| {
                    let key = key.clone();
                    crate::settings::update(cx, |s| {
                        if out {
                            s.index_excluded.retain(|e| !same(e, &key));
                        } else {
                            s.index_excluded.push(key);
                        }
                    });
                })
                .checked(out),
            );
        }
        if single_dir && show_flatten {
            let d = target_dir.clone();
            v.push(Item::action(t!("Flatten folder"), icon(L::FolderTree), act(me, move |v, w, cx| v.flatten_folder(d.clone(), w, cx))));
        }
        // type-specific actions (Files: rotate, set as background, install font)
        if !items.is_empty() && items.iter().all(|p| rf_linux::rotate::can_rotate(p) && crate::archive_view::split(p).is_none()) {
            v.push(Item::action(t!("Rotate right"), icon(L::RotateCw), act(me, |v, w, cx| v.rotate_selection(true, w, cx))));
            v.push(Item::action(t!("Rotate left"), icon(L::RotateCcw), act(me, |v, w, cx| v.rotate_selection(false, w, cx))));
        }
        // only where the desktop's portal can set wallpapers (KDE Plasma, GNOME)
        if items.len() == 1 && rf_linux::fileactions::is_image(&items[0]) && crate::archive_view::split(&items[0]).is_none() && rf_linux::fileactions::can_set_wallpaper() {
            let p = items[0].clone();
            v.push(Item::action(t!("Set as desktop background"), icon(L::Monitor), move |_, cx| {
                let p = p.clone();
                crate::status_center::start_with(cx, t!("Set as desktop background").to_string(), move |_| {
                    rf_linux::fileactions::set_wallpaper(&p)?;
                    Ok(true)
                }, None);
            }));
        }
        if !items.is_empty() && items.iter().all(|p| rf_linux::fileactions::is_font(p) && crate::archive_view::split(p).is_none()) {
            let fonts = items.to_vec();
            v.push(Item::action(t!("Install font"), icon(L::Type), move |w, cx| {
                let fonts = fonts.clone();
                let title = format!("{} {}", t!("Installing font:"), crate::i18n::items(fonts.len()));
                crate::status_center::start_with(cx, title, move |_| {
                    for f in &fonts {
                        rf_linux::fileactions::install_font_for_user(f)?;
                    }
                    Ok(true)
                }, None);
                let _ = w;
            }));
        }
        v.push(Item::Separator);

        // archives
        let zip_items = items.to_vec();
        let z7_items = items.to_vec();
        let dlg_items = items.to_vec();
        if mp.compress {
            v.push(Item::sub(
                t!("Compress"),
                icon(L::Archive),
                vec![
                    Item::action(t!("Create archive…"), icon(L::Archive), move |w, cx| create_archive_dialog(dlg_items.clone(), w, cx)),
                    Item::Separator,
                    Item::action(t!("Compress to ZIP"), icon(L::FileArchive), move |_, cx| compress(cx, zip_items.clone(), rf_archive::Format::Zip)),
                    Item::action(t!("Compress to 7z"), icon(L::FileArchive), move |_, cx| compress(cx, z7_items.clone(), rf_archive::Format::SevenZ)),
                ]
                .into_iter()
                .chain(crate::archive_view::winrar().is_some().then(|| {
                    let rar_items = items.to_vec();
                    Item::action(t!("Compress to RAR"), icon(L::FileArchive), move |_, cx| {
                        if let Some((dir, stem)) = archive_stem(&rar_items) {
                            let dest = rf_linux::fileops::unique_name(&dir, &stem, ".rar");
                            crate::status_center::compress_rar(cx, rar_items.clone(), dest, 5, None);
                        }
                    })
                }))
                .collect(),
            ));
        }
        if mp.compress && !items.is_empty() && items.iter().all(|p| rf_archive::is_supported(p) && crate::archive_view::split_inside(p).is_none()) {
            v.push(Item::sub(t!("Extract"), icon(L::FolderOutput), extract_items(items)));
        }
        // archives: into another archive format, each beside itself
        if mp.compress && items.iter().all(|p| crate::archive_view::split_inside(p).is_none()) {
            let targets = archive_convert_targets(items);
            if !targets.is_empty() {
                v.push(Item::sub(t!("Convert"), icon(L::Replace), archive_convert_menu(items, &targets)));
            }
        }
        if mp.tags {
            v.push(Item::sub(t!("Tags"), icon(L::Tag), tag_items(me, items, cx)));
        }
        if mp.shelf {
            let shelf_items = items.to_vec();
            v.push(Item::action(t!("Add to shelf"), icon(L::Inbox), act(me, move |_, _, cx| cx.emit(FolderEvent::AddToShelf(shelf_items.clone())))).hint("Ctrl+Shift+S"));
        }
        // lowercase, kebab-case… right away, for one item or many
        if !items.is_empty() && items.iter().all(|p| crate::archive_view::split_inside(p).is_none()) {
            let case_items = rf_core::rename::CaseKind::ALL
                .into_iter()
                .map(|k| {
                    let paths = items.to_vec();
                    Item::action(crate::bulk_rename::case_label(k), MenuIcon::None, move |w, cx| {
                        crate::bulk_rename::change_case_now(paths.clone(), k, w.window_handle(), cx)
                    })
                })
                .collect();
            v.push(Item::sub(t!("Change case"), icon(L::ALargeSmall), case_items));
        }
        v.push(Item::action(t!("Select the same type"), icon(L::Files), act(me, |v, _, cx| v.select_same_type(cx))));
        if items.len() > 1 && !self.is_search() {
            let b = items.to_vec();
            v.push(Item::action(t!("Bulk rename…"), icon(L::PencilLine), act(me, move |_, _, cx| cx.emit(FolderEvent::BulkRename(b.clone())))).hint("F2"));
        }
        // "Move to a folder": the selection into one of this folder's own folders, a new one made
        // for it, or any folder chosen, without opening the folder or cutting and pasting. Only in
        // a plain folder: search results come from many folders. Off by default, as a new row of
        // the item menu is.
        if mp.move_to && !self.is_search() && matches!(self.location(), Location::Path(_)) && crate::archive_view::split(dir).is_none() {
            v.push(Item::sub(t!("Move to a folder"), icon(L::FolderInput), self.move_to_items(me, dir, items)));
        }
        if self.dual {
            let (c, m) = (items.to_vec(), items.to_vec());
            v.push(Item::action(t!("Copy to other pane"), icon(L::CopyPlus), act(me, move |_, _, cx| cx.emit(FolderEvent::ToOtherPane(Transfer::Copy, c.clone())))));
            v.push(Item::action(t!("Move to other pane"), icon(L::MoveRight), act(me, move |_, _, cx| cx.emit(FolderEvent::ToOtherPane(Transfer::Move, m.clone())))));
        }
        // the user's actions (Dolphin service menus, Nautilus scripts), filled in once read;
        // dropped when none apply
        if crate::archive_view::split_inside(&items[0]).is_none_or(|(_, inner)| inner.as_os_str().is_empty()) {
            v.push(Item::Sub { label: t!("Actions").into(), icon: icon(L::Zap), items: Sub::Pending { key: "more", fallback: None } });
        }
        if single_dir && mp.terminal {
            v.push(Item::Separator);
            let d = target_dir.clone();
            v.push(Item::action(t!("Open in terminal"), icon(L::SquareTerminal), move |w, cx| open_terminal(d.clone(), w, cx)).hint("Ctrl+Shift+`"));
        }
        Menu { quick: self.quick_clipboard(me, true), items: v }
    }

    /// The rows of "Move to a folder": a new folder for the selection (made, filled and then named
    /// in the list, as "New folder with selection" does), any other folder, then the folders the
    /// list shows here. From the loaded listing, so opening the menu reads nothing from the disk;
    /// the move itself goes through the Status Center (progress, the same-name question, Undo).
    fn move_to_items(&self, me: &Me, dir: &std::path::Path, items: &[PathBuf]) -> Vec<Item> {
        let (sel, any) = (items.to_vec(), items.to_vec());
        let mut v = vec![
            Item::action(t!("New folder"), icon(L::FolderPlus), act(me, move |v, _, cx| v.folder_with_selection(sel.clone(), cx))),
            Item::action(t!("Choose a folder…"), icon(L::FolderSearch), move |_, cx| crate::status_center::move_pick(cx, any.clone())),
        ];
        let shown = self.visible.iter().map(|&ei| self.entry(ei)).filter(|e| e.is_dir()).map(|e| &*e.name);
        let targets = move_targets(shown, items);
        if !targets.is_empty() {
            v.push(Item::Separator);
        }
        let folder = MenuIcon::Tinted(L::Folder, crate::theme::kind_color(crate::icons::Category::Folder, true));
        for name in targets {
            let (sources, dest) = (items.to_vec(), dir.join(&name));
            v.push(Item::action(name, folder.clone(), move |_, cx| crate::status_center::transfer(cx, Transfer::Move, sources.clone(), dest.clone())));
        }
        v
    }

    fn background_menu(&self, me: &Me, dir: &std::path::Path, _cx: &mut Context<Self>) -> Menu {
        let mode = self.view_mode;
        let sort = self.sort;
        let group = self.group;
        let mut v: Vec<Item> = Vec::new();
        v.push(Item::sub(t!("Layout"), icon(L::LayoutGrid), layout_items(me, mode, self.grid_style)));
        v.push(Item::sub(t!("Sort"), icon(L::ArrowUpDown), sort_items(me, sort)));
        v.push(Item::sub(t!("Group by"), icon(L::ListTree), group_items(me, group)));
        // grouped details: fold or open every group at once
        if group != crate::folder_view::GroupBy::None && self.view_mode == ViewMode::Details {
            let label = if self.all_groups_folded() { t!("Expand all groups") } else { t!("Collapse all groups") };
            v.push(Item::action(label, icon(L::ChevronsDownUp), act(me, |v, _, cx| v.toggle_all_groups(cx))).hint("Ctrl+Shift+G"));
        }
        v.push(Item::action(t!("Refresh"), icon(L::RotateCw), act(me, |v, _, cx| v.refresh(cx))).hint("Ctrl+R"));
        // a compared split tab (Shift+F2): what is worth copying to the other pane
        if self.is_compared() {
            v.push(Item::action(t!("Select what's different"), icon(L::ListChecks), act(me, |v, _, cx| v.select_compare_differences(cx))));
        }
        v.push(Item::Separator);
        let fallback = Rc::new(own_new_items(me));
        v.push(Item::Sub { label: t!("New").into(), icon: icon(L::CirclePlus), items: Sub::Pending { key: "new", fallback: Some(fallback) } });
        if crate::archive_view::split(dir).is_none() && rf_linux::clipboard::has_files() {
            v.push(Item::action(t!("Paste as link"), icon(L::Link), act(me, |v, _, cx| v.paste_as_link(cx))));
        }
        let d = dir.to_path_buf();
        v.push(Item::action(t!("Pin to sidebar"), icon(L::Pin), act(me, move |v, _, cx| v.pin(d.clone(), cx))));
        v.push(Item::action(t!("Copy path"), icon(L::ClipboardCopy), act(me, |v, _, cx| v.copy_path(cx))));
        if !self.is_search() && !crate::archive_view::is_browsable_path(dir) {
            let d = dir.to_path_buf();
            v.push(Item::action(t!("Show disk usage"), icon(L::ChartPie), act(me, move |_, _, cx| {
                cx.emit(FolderEvent::OpenInNewTab(Location::DiskUsage(d.clone())))
            })));
        }
        let show_hidden = self.filter.show_hidden;
        v.push(Item::action(t!("Show hidden items"), icon(L::Eye), act(me, |v, _, cx| v.toggle_hidden(cx))).checked(show_hidden).hint("Ctrl+H"));
        v.push(Item::Separator);
        let d = dir.to_path_buf();
        v.push(Item::action(t!("Open in terminal"), icon(L::SquareTerminal), move |w, cx| open_terminal(d.clone(), w, cx)).hint("Ctrl+Shift+`"));
        v.push(Item::action(t!("Run command here…"), icon(L::Terminal), |w, cx| w.dispatch_action(Box::new(crate::actions::RunCommand), cx)));
        // Git (Files: initialize / clone from the folder background)
        if !self.is_search() && !crate::archive_view::is_browsable_path(dir) {
            let mut git_items = Vec::new();
            if self.git.is_none() {
                let (m, d) = (me.clone(), dir.to_path_buf());
                git_items.push(Item::action(t!("Initialize Git repository"), icon(L::GitBranchPlus), move |_, cx| crate::git_ui::init_repo(m.clone(), d.clone(), cx)));
            }
            let (m, d) = (me.clone(), dir.to_path_buf());
            git_items.push(Item::action(t!("Clone repository…"), icon(L::GitFork), move |w, cx| crate::git_ui::clone_dialog(m.clone(), d.clone(), w, cx)));
            v.push(Item::sub("Git", icon(L::GitBranch), git_items));
        }
        // the user's actions (Dolphin service menus, Nautilus scripts), filled in once read;
        // dropped when none apply
        if crate::archive_view::split_inside(dir).is_none_or(|(_, inner)| inner.as_os_str().is_empty()) {
            v.push(Item::Sub { label: t!("Actions").into(), icon: icon(L::Zap), items: Sub::Pending { key: "more", fallback: None } });
        }
        Menu { quick: self.quick_clipboard(me, false), items: v }
    }

    /// F2 from the menu: bulk rename for several items, inline for one.
    pub(crate) fn rename_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection_paths().len() > 1 {
            cx.emit(FolderEvent::BulkRename(self.selection_paths()));
        } else {
            self.begin_rename(window, cx);
        }
    }

    /// Properties of the current folder (background menu).
    pub(crate) fn folder_properties(&self, cx: &mut App) {
        let Some(dir) = self.current_dir() else { return };
        crate::properties_view::open(vec![dir], self.images.clone(), cx);
    }
}

fn layout_items(me: &Me, mode: ViewMode, style: crate::folder_view::GridStyle) -> Vec<Item> {
    use crate::folder_view::GridStyle;
    let layout = |label: &str, l: L, m: ViewMode, st: GridStyle, hint: &str| {
        let on = mode == m && (m != ViewMode::Grid || style == st);
        Item::action(label.to_string(), icon(l), act(me, move |v, _, cx| v.set_layout(m, st, cx))).checked(on).hint(hint.to_string())
    };
    vec![
        layout(t!("Details"), L::List, ViewMode::Details, GridStyle::Tiles, "Ctrl+Shift+1"),
        layout(t!("List"), L::TextAlignJustify, ViewMode::Grid, GridStyle::List, "Ctrl+Shift+5"),
        layout(t!("Photos"), L::Images, ViewMode::Grid, GridStyle::Photos, "Ctrl+Shift+6"),
        layout(t!("Cards"), L::LayoutList, ViewMode::Grid, GridStyle::Cards, "Ctrl+Shift+4"),
        layout(t!("Grid"), L::LayoutGrid, ViewMode::Grid, GridStyle::Tiles, "Ctrl+Shift+2"),
        layout(t!("Columns"), L::Columns3, ViewMode::Columns, GridStyle::Tiles, "Ctrl+Shift+3"),
    ]
}

fn sort_items(me: &Me, sort: rf_core::SortSpec) -> Vec<Item> {
    let by = |label: &str, k: SortKey| {
        Item::action(label.to_string(), MenuIcon::None, act(me, move |v, _, cx| {
            let mut s = v.sort;
            s.key = k;
            v.set_sort_spec(s, cx)
        }))
        .checked(sort.key == k)
    };
    let dir_item = |label: &str, d: SortDir| {
        Item::action(label.to_string(), MenuIcon::None, act(me, move |v, _, cx| {
            let mut s = v.sort;
            s.dir = d;
            v.set_sort_spec(s, cx)
        }))
        .checked(sort.dir == d)
    };
    vec![
        by(t!("Name"), SortKey::Name),
        by(t!("Date modified"), SortKey::Modified),
        by(t!("Date created"), SortKey::Created),
        by(t!("Type"), SortKey::Type),
        by(t!("Size"), SortKey::Size),
        by(t!("Owner"), SortKey::Owner),
        by(t!("Group"), SortKey::Group),
        by(t!("Permissions"), SortKey::Permissions),
        Item::Separator,
        dir_item(t!("Ascending"), SortDir::Asc),
        dir_item(t!("Descending"), SortDir::Desc),
    ]
}

/// Folders first / files first / mixed (Files' three radio items under Sort and Group).
fn order_items(me: &Me, sort: rf_core::SortSpec) -> Vec<Item> {
    let order = |label: &str, dirs: bool, files: bool| {
        Item::action(label.to_string(), MenuIcon::None, act(me, move |v, _, cx| {
            let mut s = v.sort;
            s.dirs_first = dirs;
            s.files_first = files;
            v.set_sort_spec(s, cx)
        }))
        .checked(sort.dirs_first == dirs && (dirs || sort.files_first == files))
    };
    vec![
        order(t!("Sort folders first"), true, false),
        order(t!("Sort files first"), false, true),
        order(t!("Sort files and folders together"), false, false),
    ]
}

fn group_items(me: &Me, group: GroupBy) -> Vec<Item> {
    let grp = |label: &str, g: GroupBy| Item::action(label.to_string(), MenuIcon::None, act(me, move |v, _, cx| v.set_group(g, cx))).checked(group == g);
    vec![
        grp(t!("None"), GroupBy::None),
        grp(t!("Name"), GroupBy::Name),
        grp(t!("Type"), GroupBy::Type),
        grp(t!("Date modified"), GroupBy::Modified),
        grp(t!("Year"), GroupBy::Year),
        grp(t!("Month"), GroupBy::Month),
        grp(t!("Day"), GroupBy::Day),
        grp(t!("Date created"), GroupBy::Created),
        grp(t!("Size"), GroupBy::Size),
        grp(t!("Tag"), GroupBy::Tag),
        grp(t!("Folder"), GroupBy::Folder),
    ]
}

/// Extract here / smartly / to a folder named after it / to… for archive files on the disk.
fn extract_items(items: &[PathBuf]) -> Vec<Item> {
    use crate::status_center::{ExtractTo, extract_pick, extract_to};
    let act = |label: String, ic: L, to: ExtractTo| {
        let list = items.to_vec();
        Item::action(label, icon(ic), move |_, cx| extract_to(cx, list.clone(), to.clone()))
    };
    let named = if items.len() == 1 {
        format!("{} {}/", t!("Extract to folder:"), crate::ops::archive_stem(&items[0]))
    } else {
        t!("Extract each to its own folder").to_string()
    };
    let pick = items.to_vec();
    vec![
        act(t!("Extract here").to_string(), L::FolderDown, ExtractTo::Here),
        act(t!("Extract smartly").to_string(), L::Zap, ExtractTo::Smart),
        act(named, L::FolderInput, ExtractTo::Named),
        Item::action(t!("Extract to…"), icon(L::FolderSearch), move |_, cx| extract_pick(cx, pick.clone())),
    ]
}

/// Drop-down menus of the command bar.
pub enum BarMenu {
    New,
    /// Inside an archive opened like a folder: extracting that archive (its file on the disk).
    Extract(PathBuf),
    Sort,
    /// Layout + view toggles; the flags are workspace state shown as check marks.
    View { dual: bool, shelf: bool },
}

impl FolderView {
    pub fn show_bar_menu(&mut self, which: BarMenu, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let items = match which {
            BarMenu::New => {
                let Some(dir) = self.current_dir() else { return };
                let view = fluent_menu::show(Menu { quick: Vec::new(), items: own_new_items(&me) }, pos, window, cx);
                // the shell's templates (Word, Excel…) join as soon as the shell answers
                let (tx, rx) = oneshot::channel();
                rf_linux::sta::run(move |owner| {
                    let _ = tx.send(rf_linux::ctxmenu::build(owner, &ShellTarget::Background(dir), false).ok());
                });
                let weak = view.downgrade();
                cx.spawn(async move |_, cx| {
                    let Ok(Some((session, shell))) = rx.await else { return };
                    let _ = cx.update(|cx| {
                        if let (_, _, Pending::Ready(items)) = split_shell_items(&me, session, shell, true, cx) {
                            if let Some(m) = weak.upgrade() {
                                m.update(cx, |m, cx| m.set_root((*items).clone(), cx));
                            }
                        }
                    });
                })
                .detach();
                return;
            }
            BarMenu::Extract(archive) => extract_items(&[archive]),
            BarMenu::Sort => {
                // Files' layout: Sort ▸ / Group ▸, then the folder/file order; these apply to
                // this folder only (each folder remembers its own) unless "sync" is on
                let mut v = vec![
                    Item::sub(t!("Sort"), icon(L::ArrowUpDown), sort_items(&me, self.sort)),
                    Item::sub(t!("Group by"), icon(L::ListTree), group_items(&me, self.group)),
                    Item::Separator,
                ];
                v.extend(order_items(&me, self.sort));
                if !cx.global::<crate::settings::Settings>().sync_layout && matches!(self.location(), Location::Path(_)) {
                    v.push(Item::Separator);
                    v.push(Item::action(t!("Make default for all folders"), icon(L::CopyCheck), act(&me, |v, _, cx| v.make_layout_default(cx))));
                }
                v
            }
            BarMenu::View { dual, shelf } => {
                // Files' layout flyout (tiles, size slider, switches)
                // opened after this update: its first frame reads this view
                window.defer(cx, move |window, cx| crate::layout_panel::open(me, dual, shelf, pos, window, cx));
                return;
            }
        };
        fluent_menu::show(Menu { quick: Vec::new(), items }, pos, window, cx);
    }
}

fn own_new_items(me: &Me) -> Vec<Item> {
    let mut v = vec![
        Item::action(t!("Folder"), MenuIcon::Tinted(L::Folder, crate::theme::kind_color(crate::icons::Category::Folder, true)), act(me, |v, _, cx| v.create_new(true, cx)))
            .hint("Ctrl+Shift+N"),
        Item::action(t!("Folders from a list…"), icon(L::FolderPlus), act(me, |v, w, cx| v.create_many_folders(w, cx))),
        Item::action(t!("Text document"), icon(L::FileText), act(me, |v, _, cx| v.create_new(false, cx))),
    ];
    // the user's templates (~/Templates), as other file managers offer them
    if let Some(dir) = rf_linux::templates::dir() {
        let templates = template_items(me, &rf_linux::templates::list(&dir));
        v.push(Item::Separator);
        v.extend(templates);
        v.push(Item::action(t!("Open templates folder"), icon(L::FolderOpen), act(me, move |v, _, cx| v.navigate(Location::Path(dir.clone()), cx))));
    }
    v
}

fn template_items(me: &Me, list: &[rf_linux::templates::Template]) -> Vec<Item> {
    use rf_linux::templates::Template;
    list.iter()
        .map(|t| match t {
            Template::Folder { label, items } => Item::sub(label.clone(), icon(L::Folder), template_items(me, items)),
            Template::File { path, label } => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let cat = crate::icons::category(&rf_core::Entry::new(&name, rf_core::EntryKind::File, 0, 0, 0, 0));
                let path = path.clone();
                Item::action(
                    label.clone(),
                    MenuIcon::Tinted(crate::icons::icon_for(cat), crate::theme::kind_color(cat, true)),
                    act(me, move |v, _, cx| v.create_from_template(path.clone(), cx)),
                )
            }
        })
        .collect()
}

fn tag_items(me: &Me, items: &[PathBuf], cx: &App) -> Vec<Item> {
    let store = &cx.global::<crate::tags::Tags>().0;
    store
        .defs
        .iter()
        .map(|d| {
            let all = items.iter().all(|p| store.has(p, d.id));
            let (paths, id) = (items.to_vec(), d.id);
            let color = crate::tags::color(d.color);
            Item::action(crate::i18n::td(&d.name), MenuIcon::Dot(color), act(me, move |_, _, cx| {
                crate::tags::update(cx, |t| t.toggle(&paths, id));
                cx.notify();
            }))
            .checked(all)
        })
        .collect()
}

/// Default archive name for `items`: the item's name (one) or the folder's name (several).
fn archive_stem(items: &[PathBuf]) -> Option<(PathBuf, String)> {
    let first = items.first()?;
    let dir = first.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let stem = if items.len() == 1 {
        if first.is_dir() {
            first.file_name().map(|s| s.to_string_lossy().into_owned())
        } else {
            first.file_stem().map(|s| s.to_string_lossy().into_owned())
        }
        .unwrap_or_else(|| "Archive".into())
    } else {
        rf_core::history::display_name(&dir)
    };
    Some((dir, stem))
}

fn compress(cx: &mut App, items: Vec<PathBuf>, format: rf_archive::Format) {
    let Some((dir, stem)) = archive_stem(&items) else { return };
    let dest = dir.join(format!("{stem}.{}", format.extension()));
    crate::status_center::compress(cx, items, dest, format);
}

/// Files' "Create archive" dialog: name, format and compression level.
fn create_archive_dialog(items: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Choice, Kind};
    let Some((dir, stem)) = archive_stem(&items) else { return };
    let count = items.len();
    let format = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let level = std::rc::Rc::new(std::cell::Cell::new(2usize));
    let protect = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let split = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let dict = std::rc::Rc::new(std::cell::Cell::new(0usize));
    // (None = RAR, WinRAR's format: offered only when its rar is installed)
    let mut formats = vec![
        ("ZIP", Some(rf_archive::Format::Zip)),
        ("7z", Some(rf_archive::Format::SevenZ)),
        ("tar.zst", Some(rf_archive::Format::TarZst)),
        ("tar.gz", Some(rf_archive::Format::TarGz)),
        ("tar", Some(rf_archive::Format::Tar)),
    ];
    if crate::archive_view::winrar().is_some() {
        formats.push(("RAR", None));
    }
    let choices = vec![
        Choice { label: t!("Format").into(), options: formats.iter().map(|(n, _)| SharedString::from(*n)).collect(), selected: format.clone() },
        Choice {
            label: t!("Compression level").into(),
            options: vec![t!("None").into(), t!("Fast").into(), t!("Normal").into(), t!("Maximum").into()],
            selected: level.clone(),
        },
        // ZIP: AES-256; 7z: AES-256 with encrypted names
        Choice { label: t!("Password").into(), options: vec![t!("None").into(), t!("Set password…").into()], selected: protect.clone() },
        // (parts as 7-Zip names them: name.zip.001, .002, ...)
        Choice {
            label: t!("Split into parts").into(),
            options: std::iter::once(SharedString::from(t!("None"))).chain(SPLIT_SIZES.iter().map(|(n, _)| SharedString::from(*n))).collect(),
            selected: split.clone(),
        },
        Choice {
            label: t!("Dictionary size (7z)").into(),
            options: std::iter::once(SharedString::from(t!("Automatic"))).chain(DICT_SIZES.iter().map(|(n, _)| SharedString::from(*n))).collect(),
            selected: dict.clone(),
        },
    ];
    let create = Button::new(t!("Create"), Kind::Primary, move |name, window, cx| {
        let name = name.unwrap_or_default();
        let name = name.trim();
        if name.is_empty() {
            return Err(t!("Enter a name").into());
        }
        if crate::ops::invalid_file_name(name) {
            return Err("A file name can't contain \"/\".".into());
        }
        let lvl = [0, 1, 5, 9][level.get().min(3)];
        let fmt = formats.get(format.get()).and_then(|f| f.1);
        let volume_size = split.get().checked_sub(1).and_then(|i| SPLIT_SIZES.get(i)).map(|s| s.1);
        let dict_size = dict.get().checked_sub(1).and_then(|i| DICT_SIZES.get(i)).map(|s| s.1);
        let Some(fmt) = fmt else {
            if volume_size.is_some() {
                return Err(t!("RAR can't be split here; choose ZIP or 7z").into());
            }
            let dest = dir.join(format!("{name}.rar"));
            let items = items.clone();
            if protect.get() == 1 {
                let finish: Finish = Rc::new(move |cx, pw| crate::status_center::compress_rar(cx, items.clone(), dest.clone(), lvl, Some(pw)));
                let d = dir.join(format!("{name}.rar"));
                window.defer(cx, move |window, cx| archive_password(d, finish, None, window, cx));
            } else {
                crate::status_center::compress_rar(cx, items, dest, lvl, None);
            }
            return Ok(());
        };
        let dest = dir.join(format!("{name}.{}", fmt.extension()));
        let opts = rf_archive::CompressOptions { password: None, dict_size, volume_size };
        if protect.get() == 1 {
            if !fmt.encrypts() {
                return Err(t!("tar formats don't support passwords; choose ZIP or 7z").into());
            }
            // asked after this dialog closes (one dialog at a time)
            let items = items.clone();
            let d = dest.clone();
            let finish: Finish = Rc::new(move |cx, pw| {
                let opts = rf_archive::CompressOptions { password: Some(pw), ..opts.clone() };
                crate::status_center::compress_opts(cx, items.clone(), dest.clone(), fmt, lvl, opts)
            });
            window.defer(cx, move |window, cx| archive_password(d, finish, None, window, cx));
            return Ok(());
        }
        crate::status_center::compress_opts(cx, items.clone(), dest, fmt, lvl, opts);
        Ok(())
    });
    crate::prompt::show_with(
        t!("Create archive"),
        Some(format!("{} — {}", crate::i18n::items(count),t!("the extension follows the format"))),
        Some((stem, t!("Archive name").to_string())),
        choices,
        vec![create, Button::cancel()],
        window,
        cx,
    );
}

/// "Split into parts" sizes: e-mail attachments, a CD, FAT32's file limit (4 GB less 1 MB).
const SPLIT_SIZES: &[(&str, u64)] = &[("25 MB", 25 << 20), ("100 MB", 100 << 20), ("700 MB", 700 << 20), ("1 GB", 1 << 30), ("4 GB", (4 << 30) - (1 << 20))];
const DICT_SIZES: &[(&str, u64)] = &[("1 MB", 1 << 20), ("16 MB", 16 << 20), ("64 MB", 64 << 20), ("256 MB", 256 << 20)];

type Finish = Rc<dyn Fn(&mut App, String)>;

/// "Create archive" with a password: typed twice (`first` = the first entry), then `finish`.
fn archive_password(dest: PathBuf, finish: Finish, first: Option<String>, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Kind};
    let again = first.is_some();
    let title = if again { t!("Enter the password again") } else { t!("Archive password") };
    let msg = format!("{} — {}", rf_core::history::display_name(&dest), t!("If you forget the password, the archive can't be opened."));
    let label = if again { t!("Create") } else { t!("Next") };
    crate::prompt::show_secret(
        title,
        Some(msg),
        t!("Password").to_string(),
        vec![
            Button::new(label, Kind::Primary, move |text, window, cx| {
                let pw = text.unwrap_or_default();
                if pw.is_empty() {
                    return Err(t!("The password can't be empty").into());
                }
                match &first {
                    None => {
                        let (d, f) = (dest.clone(), finish.clone());
                        window.defer(cx, move |window, cx| archive_password(d, f, Some(pw), window, cx));
                    }
                    Some(p) if *p == pw => finish(cx, pw),
                    Some(_) => return Err(t!("The passwords don't match").into()),
                }
                Ok(())
            }),
            Button::cancel(),
        ],
        window,
        cx,
    );
}

fn open_terminal(d: PathBuf, w: &mut Window, cx: &mut App) {
    crate::terminal::open(d, None, Some(w.window_handle()), cx);
}

/// Turns the shell menu into our three lazy lists: "Show more options" (what is left after
/// hiding our own commands), "Open with" and "New".
fn split_shell_items(me: &Me, session: u64, shell: Vec<ShellItem>, background: bool, cx: &mut App) -> (Pending, Pending, Pending) {
    let is_hidden = |it: &ShellItem| !it.verb.is_empty() && HIDDEN_VERBS.contains(&it.verb.to_ascii_lowercase().as_str());
    let has_child_verb = |it: &ShellItem, verb: &str| it.children.iter().any(|c| c.verb.eq_ignore_ascii_case(verb));

    let mut more_src = Vec::new();
    let mut open_with: Option<Vec<ShellItem>> = None;
    let mut new: Option<Vec<ShellItem>> = None;
    for it in shell {
        if !it.children.is_empty() && has_child_verb(&it, "openas") {
            open_with = Some(it.children.clone());
            continue;
        }
        if !it.children.is_empty() && has_child_verb(&it, "NewFolder") {
            new = Some(it.children.clone());
            continue;
        }
        if it.verb.eq_ignore_ascii_case("openas") && open_with.is_none() {
            // a single "Open with…" entry: say what it does
            open_with = Some(vec![ShellItem { label: t!("Choose another app").into(), ..it.clone() }]);
        }
        if is_hidden(&it) {
            continue;
        }
        more_src.push(it);
    }
    let more = to_items(me, session, &tidy(more_src), cx);

    let open_with = match open_with {
        Some(v) => Pending::Ready(Rc::new(to_items(me, session, &tidy(v), cx))),
        None => Pending::Ready(Rc::new(vec![Item::action(t!("Choose another app"), icon(L::LayoutGrid), act(me, |v, _, _| v.open_with()))])),
    };
    let new = match new.filter(|_| background) {
        Some(v) => {
            // ours for Folder and Text (inline rename), the shell for every other template
            let rest: Vec<ShellItem> = v
                .into_iter()
                .filter(|c| !c.verb.eq_ignore_ascii_case("NewFolder") && !c.verb.eq_ignore_ascii_case(".txt"))
                .collect();
            let mut items = own_new_items(me);
            let rest = to_items(me, session, &tidy(rest), cx);
            if !rest.is_empty() {
                items.push(Item::Separator);
                items.extend(rest);
            }
            Pending::Ready(Rc::new(items))
        }
        None => Pending::Failed,
    };
    (Pending::Ready(Rc::new(more)), open_with, new)
}

/// No leading/trailing/double separators.
fn tidy(items: Vec<ShellItem>) -> Vec<ShellItem> {
    let mut out: Vec<ShellItem> = Vec::with_capacity(items.len());
    for it in items {
        if it.separator && out.last().is_none_or(|l| l.separator) {
            continue;
        }
        out.push(it);
    }
    while out.last().is_some_and(|l| l.separator) {
        out.pop();
    }
    out
}

fn to_items(me: &Me, session: u64, items: &[ShellItem], cx: &mut App) -> Vec<Item> {
    items
        .iter()
        .map(|it| {
            if it.separator {
                return Item::Separator;
            }
            let icon = it.icon.as_ref().and_then(|i| fluent_menu::shell_icon(i, cx)).map(MenuIcon::Image).unwrap_or(MenuIcon::None);
            if !it.children.is_empty() {
                // rf-linux's submenu of Nautilus scripts
                let label = if it.label == "Scripts" { t!("Scripts").to_string() } else { crate::i18n::td(&it.label) };
                return Item::Sub { label: label.into(), icon, items: Sub::Items(Rc::new(to_items(me, session, &tidy(it.children.clone()), cx))) };
            }
            let (id, me) = (it.id, me.clone());
            // Windows hands labels over translated; Linux uses the app's source texts
            let mut item = Item::action(crate::i18n::td(&it.label), icon, move |_, cx| invoke_shell(&me, session, id, cx)).enabled(it.enabled);
            if let Some(h) = &it.hint {
                item = item.hint(h.clone());
            }
            item
        })
        .collect()
}

fn invoke_shell(me: &Me, session: u64, id: u32, cx: &mut App) {
    let (tx, rx) = oneshot::channel();
    rf_linux::sta::run(move |owner| {
        let r = rf_linux::ctxmenu::invoke(owner, session, id, cursor());
        if let Err(e) = &r {
            log::warn!("shell command: {e:#}");
        }
        let _ = tx.send(r.ok());
    });
    let me = me.clone();
    cx.spawn(async move |cx| {
        let outcome = rx.await;
        let _ = me.update(cx, |v, cx| {
            match outcome {
                Ok(Some(MenuOutcome::Rename)) => {
                    v.request_rename();
                    cx.notify();
                }
                _ => {}
            }
        });
    })
    .detach();
}

impl FolderView {
}

/// The most folders "Move to a folder" lists. A folder with thousands of folders in it (a
/// node_modules) made a menu that took long to open and was no way to find one anyway; the list
/// is in name order, so the ones left out are at its end.
const MOVE_TO_MAX: usize = 300;

/// The folders "Move to a folder" offers: `shown` are the names of the folders the list shows,
/// and the selected items are left out (a folder cannot be moved into itself). In natural name
/// order, at most [`MOVE_TO_MAX`].
fn move_targets<'a>(shown: impl Iterator<Item = &'a str>, selected: &[PathBuf]) -> Vec<String> {
    let picked: std::collections::HashSet<&std::ffi::OsStr> = selected.iter().filter_map(|p| p.file_name()).collect();
    let mut names: Vec<&str> = shown.filter(|n| !picked.contains(std::ffi::OsStr::new(n))).collect();
    names.sort_by(|a, b| rf_core::sort::natural_cmp(&a.to_lowercase(), &b.to_lowercase()));
    names.into_iter().take(MOVE_TO_MAX).map(str::to_string).collect()
}

/// The archive formats a selection of archives can be turned into: zip, 7z and tar.zst, less the one every item already is. Empty
/// when an item is no archive rfiles reads (told by the name).
fn archive_convert_targets(items: &[PathBuf]) -> Vec<rf_archive::Format> {
    use rf_archive::Format;
    if items.is_empty() || !items.iter().all(|p| crate::archive_view::is_browsable(p)) {
        return Vec::new();
    }
    let is = |p: &PathBuf, f: Format| p.to_string_lossy().to_lowercase().ends_with(&format!(".{}", f.extension()));
    [Format::Zip, Format::SevenZ, Format::TarZst].into_iter().filter(|&f| !items.iter().all(|p| is(p, f))).collect()
}

fn archive_convert_menu(items: &[PathBuf], targets: &[rf_archive::Format]) -> Vec<Item> {
    targets
        .iter()
        .map(|&format| {
            let items = items.to_vec();
            let label = match format {
                rf_archive::Format::Zip => "ZIP".to_string(),
                other => other.extension().to_string(),
            };
            Item::action(label, icon(L::FileArchive), move |_, cx| crate::status_center::convert_archives(cx, items.clone(), format))
        })
        .collect()
}

#[cfg(test)]
mod archive_convert_tests {
    use super::archive_convert_targets;
    use rf_archive::Format;
    use std::path::PathBuf;

    #[test]
    fn archives_are_offered_the_other_archive_formats() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(archive_convert_targets(&[p("a.zip")]), [Format::SevenZ, Format::TarZst]);
        assert_eq!(archive_convert_targets(&[p("a.RAR"), p("b.tar.gz")]), [Format::Zip, Format::SevenZ, Format::TarZst]);
        assert_eq!(archive_convert_targets(&[p("a.zip"), p("b.7z")]), [Format::Zip, Format::SevenZ, Format::TarZst], "a mixed selection");
        assert!(archive_convert_targets(&[p("a.zip"), p("b.txt")]).is_empty(), "not all archives");
        assert!(archive_convert_targets(&[]).is_empty());
    }
}

#[cfg(test)]
mod move_to_tests {
    use super::{MOVE_TO_MAX, move_targets};
    use std::path::PathBuf;

    #[test]
    fn folders_in_name_order_without_the_selected_ones() {
        let shown = ["photos 10", "Archive", "photos 2", "Work", "work", "beta"];
        let selected = [PathBuf::from("/x/work"), PathBuf::from("/x/notes.txt")];
        // "work" is selected; "Work" is another folder on Linux; numbers sort by their value
        assert_eq!(move_targets(shown.into_iter(), &selected), ["Archive", "beta", "photos 2", "photos 10", "Work"]);
    }

    #[test]
    fn no_folders_no_rows() {
        assert!(move_targets(std::iter::empty(), &[PathBuf::from("/x/a.txt")]).is_empty());
    }

    #[test]
    fn a_huge_folder_lists_its_first_folders_by_name() {
        let names: Vec<String> = (0..MOVE_TO_MAX + 50).rev().map(|i| format!("dir {i}")).collect();
        let got = move_targets(names.iter().map(String::as_str), &[]);
        assert_eq!(got.len(), MOVE_TO_MAX);
        assert_eq!(got.first().map(String::as_str), Some("dir 0"));
        assert_eq!(got.last(), Some(&format!("dir {}", MOVE_TO_MAX - 1)));
    }
}
