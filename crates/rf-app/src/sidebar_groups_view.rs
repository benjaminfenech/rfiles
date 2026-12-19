//! The sidebar's folder groups as drawn (`crate::sidebar_groups` keeps them): under the pinned folders, each group under a heading with
//! its name, a + that adds the folder open in the tab, a ⋯ with the group's menu, and the chevron that folds it; a New group button
//! under the last one. Off by default (`Settings::sidebar_groups_on`).
//!
//! This is a child module of `workspace` (see the `#[path]` line there), as `sidebar_tree.rs` is, so the window file stays small.

use super::*;
use crate::settings::SidebarGroup;
use crate::sidebar_groups as groups;

/// Payload while a folder of a group is dragged: to another place in its group, into another group, or onto a group's heading (its end).
#[derive(Clone)]
pub(super) struct GroupFolderDrag {
    group: String,
    path: PathBuf,
    title: SharedString,
}

impl Render for GroupFolderDrag {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        div().px_3().py_1p5().rounded(theme::RADIUS).bg(p.card_bg).border_1().border_color(p.accent).text_sm().text_color(p.text).shadow_md().child(self.title.clone())
    }
}

impl Workspace {
    /// Adds the folder groups to the sidebar column, with the New group button under them, while they are on. Also says whether one
    /// of their rows is the open folder (the folder tree then draws no second selection).
    pub(super) fn append_sidebar_groups(&mut self, mut col: Stateful<Div>, cur: &Location, rail: bool, p: &Palette, cx: &mut Context<Self>) -> (Stateful<Div>, bool) {
        let s = cx.global::<crate::settings::Settings>();
        if !s.sidebar_groups_on {
            return (col, false);
        }
        let list: Vec<SidebarGroup> = s.sidebar_groups.clone();
        let mut active_shown = false;
        let count = list.len();
        for (gi, g) in list.into_iter().enumerate() {
            col = col.child(self.group_heading(gi, count, &g, rail, p, cx));
            // folded, its rows are not made at all (as the other sections'); not on the rail, which has no heading to open them with
            if g.folded && !rail {
                continue;
            }
            let labels = group_labels(&g.folders);
            for (j, (path, title)) in g.folders.iter().zip(labels).enumerate() {
                let loc = Location::Path(path.clone());
                let active = *cur == loc;
                active_shown |= active;
                let row = self.sidebar_item(("sb-grp-row", gi * 10_000 + j).into(), L::Folder, p.accent, title.clone(), loc, active, None, p, cx);
                col = col.child(self.group_row(gi * 10_000 + j, j, &g.name, path, title, row, p, cx));
            }
        }
        if !rail {
            col = col.child(self.new_group_button(p, cx));
        }
        (col, active_shown)
    }

    /// A group's heading: its name, + (the open folder into the group), ⋯ (the group's menu) and the chevron. A click folds the group;
    /// folders dropped on it go into the group (at its end), and so does a pinned folder or another group's folder dragged onto it.
    fn group_heading(&self, gi: usize, count: usize, g: &SidebarGroup, rail: bool, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if rail {
            // (on the rail every heading is a bare divider, the sections' too)
            return div().mx_2().my_2().h(px(1.)).bg(p.divider).into_any_element();
        }
        let name = g.name.clone();
        let folded = g.folded;
        let group_id: SharedString = format!("sb-grp-h-{gi}").into();
        let (drop_bg, accent, hover_text) = (p.selection, p.accent, p.text_secondary);
        let button = |id: &'static str, icon: L, tip: &'static str| {
            div()
                .id((id, gi))
                .size(px(20.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .hover(|d| d.bg(p.hover))
                .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(w, cx))
                // (a press on a button is not a press on the heading: it does not fold the group)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(Icon::new(icon).size(px(14.)).text_color(p.text_tertiary))
        };
        let add = {
            let name = name.clone();
            button("sb-grp-add", L::Plus, t!("Add the open folder to this group")).on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.add_open_folder_to_group(&name, cx);
            }))
        };
        let more = {
            let name = name.clone();
            button("sb-grp-more", L::Ellipsis, t!("Group options")).on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.group_menu(name.clone(), gi, count, window, cx);
            }))
        };
        h_flex()
            .id(ElementId::Name(group_id.clone()))
            .group(group_id.clone())
            .cursor_pointer()
            .px_2()
            .pt_3()
            .pb_1()
            .gap_1()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text_tertiary)
            .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().group_hover(group_id, move |s| s.text_color(hover_text)).child(name.clone()))
            .child(add)
            .child(more)
            .child(Icon::new(if folded { L::ChevronRight } else { L::ChevronDown }).size(px(12.)).flex_shrink_0().text_color(p.text_tertiary))
            .on_click({
                let name = name.clone();
                cx.listener(move |_, _, _, cx| {
                    let name = name.clone();
                    groups::update(cx, move |g| {
                        if let Some(i) = groups::find(g, &name) {
                            g[i].folded = !g[i].folded;
                        }
                    });
                })
            })
            .on_mouse_down(MouseButton::Right, {
                let name = name.clone();
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.group_menu(name.clone(), gi, count, window, cx);
                })
            })
            // (the folders are not moved: the group only lists them)
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
            .on_drop({
                let name = name.clone();
                cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                    this.sidebar_ext_drag = false;
                    groups::add_dropped(name.clone(), paths.paths().to_vec(), cx);
                })
            })
            .drag_over::<GroupFolderDrag>(move |s, _, _, _| s.border_b_2().border_color(accent))
            .on_drop({
                let name = name.clone();
                cx.listener(move |_, d: &GroupFolderDrag, _, cx| {
                    let (from, to, path) = (d.group.clone(), name.clone(), d.path.clone());
                    groups::update(cx, move |g| {
                        groups::move_folder(g, &from, &path, &to, None);
                    });
                })
            })
            // a pinned folder dragged onto a group's heading: into the group too (it stays pinned)
            .drag_over::<PinDrag>(move |s, _, _, _| s.bg(drop_bg))
            .on_drop({
                let name = name.clone();
                cx.listener(move |_, d: &PinDrag, _, cx| {
                    let (name, path) = (name.clone(), d.path.clone());
                    groups::update(cx, move |g| {
                        groups::add_folders(g, &name, &[path]);
                    });
                })
            })
            .into_any_element()
    }

    /// A folder's row in a group, which can be dragged to another place in it, into another group, or onto a group's heading.
    #[allow(clippy::too_many_arguments)]
    fn group_row(&self, id: usize, j: usize, group: &str, path: &Path, title: String, row: impl IntoElement, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let accent = p.accent;
        let drag = GroupFolderDrag { group: group.to_string(), path: path.to_path_buf(), title: title.into() };
        let (to, target) = (group.to_string(), path.to_path_buf());
        let same_group = group.to_string();
        div()
            .id(("sb-grp-wrap", id))
            .flex_shrink_0()
            .on_drag(drag, |d: &GroupFolderDrag, _, _, cx| cx.new(|_| d.clone()))
            .drag_over::<GroupFolderDrag>(move |s, d: &GroupFolderDrag, _, cx| {
                // within its own group, moving down puts it after this row, moving up before it; from another group it goes before it
                let down = d.group == same_group && groups_row_ix(cx, &d.group, &d.path).is_some_and(|from| from < j);
                if down { s.border_b_2().border_color(accent) } else { s.border_t_2().border_color(accent) }
            })
            .on_drop(cx.listener(move |_, d: &GroupFolderDrag, _, cx| {
                let (from, path, to, target) = (d.group.clone(), d.path.clone(), to.clone(), target.clone());
                groups::update(cx, move |g| {
                    groups::move_folder(g, &from, &path, &to, Some(&target));
                });
            }))
            .child(row)
            .into_any_element()
    }

    /// The button under the groups that makes a new one (it asks for the name).
    fn new_group_button(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .id("sb-new-group")
            .flex_shrink_0()
            .mx_2()
            .my_1()
            .h(px(28.))
            .gap_1()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .text_color(p.text_secondary)
            .hover(|d| d.bg(p.hover).text_color(p.text))
            .child(Icon::new(L::Plus).size(px(14.)))
            .child(t!("New group"))
            .on_click(cx.listener(|_, _, window, cx| groups::new_group_dialog(Vec::new(), window, cx)))
            .into_any_element()
    }

    /// The folder open in the tab in front, into the group `name` (nothing when the tab shows no folder: Home, the Trash…).
    fn add_open_folder_to_group(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(path) = self.active_tab().read(cx).location().path().map(Path::to_path_buf) else { return };
        let name = name.to_string();
        groups::update(cx, move |g| {
            groups::add_folders(g, &name, &[path]);
        });
    }

    /// A group's menu (its ⋯, or a right click on its heading): add the open folder, rename, move up or down, delete.
    fn group_menu(&mut self, name: String, gi: usize, count: usize, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let me = cx.entity().downgrade();
        let has_folder = self.active_tab().read(cx).location().path().is_some();
        let mut items = Vec::new();
        if has_folder {
            let (me, name) = (me.clone(), name.clone());
            items.push(Item::action(t!("Add the open folder to this group"), MenuIcon::Lucide(L::FolderPlus), move |_, cx: &mut App| {
                let _ = me.update(cx, |ws, cx| ws.add_open_folder_to_group(&name, cx));
            }));
        }
        let n = name.clone();
        items.push(Item::action(t!("Rename"), MenuIcon::Lucide(L::Pencil), move |w, cx| groups::rename_dialog(n.clone(), w, cx)));
        if gi > 0 {
            let n = name.clone();
            items.push(Item::action(t!("Move up"), MenuIcon::Lucide(L::ArrowUp), move |_, cx| groups::update(cx, |g| {
                groups::move_group(g, &n, true);
            })));
        }
        if gi + 1 < count {
            let n = name.clone();
            items.push(Item::action(t!("Move down"), MenuIcon::Lucide(L::ArrowDown), move |_, cx| groups::update(cx, |g| {
                groups::move_group(g, &n, false);
            })));
        }
        items.push(Item::Separator);
        items.push(Item::action(t!("Delete group"), MenuIcon::Lucide(L::Trash), move |w, cx| groups::delete_dialog(name.clone(), w, cx)));
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }
}

/// The rows' labels: each folder's name, and its parent's beside it when two folders of the group have the same name.
fn group_labels(folders: &[PathBuf]) -> Vec<String> {
    let names: Vec<String> = folders.iter().map(|f| rf_core::history::display_name(f)).collect();
    names
        .iter()
        .zip(folders)
        .map(|(n, f)| {
            let twice = names.iter().filter(|m| *m == n).count() > 1;
            match f.parent().and_then(|p| p.file_name()).filter(|_| twice) {
                Some(parent) => format!("{n} ({})", parent.to_string_lossy()),
                None => n.clone(),
            }
        })
        .collect()
}

/// Where `path` stands in the group `group` right now (the drawn rows may be a frame behind a change).
fn groups_row_ix(cx: &App, group: &str, path: &Path) -> Option<usize> {
    let g = &cx.global::<crate::settings::Settings>().sidebar_groups;
    groups::find(g, group).and_then(|i| g[i].folders.iter().position(|f| f == path))
}
