//! Total Commander's questions of F5, F6 and F8 (Settings → `tc_confirm_ops`, with `tc_keys`): a dialog that says what is about to be
//! copied, moved or deleted, lists the items, and for a copy or a move holds the target folder in a box that can be edited.
//! OK (Enter) does it, Cancel (Esc) does not.

use std::path::PathBuf;

use gpui_kit::{App, Window};
use rf_linux::fileops::Transfer;

use crate::prompt::{Button, Kind};
use crate::t;

/// How many names the question lists before it says how many more there are.
const LISTED: usize = 12;

/// The names the list shows, one per item, in the order given: the last part of each path (the root shows whole).
pub(crate) fn item_names(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().map(|p| rf_core::history::display_name(p)).collect()
}

/// The list as the question's text: a name a line, the first [`LISTED`] of them, then how many more there are.
pub(crate) fn listed(names: &[String]) -> String {
    let mut lines: Vec<String> = names.iter().take(LISTED).cloned().collect();
    if names.len() > LISTED {
        lines.push(t!("and {n} more").replace("{n}", &(names.len() - LISTED).to_string()));
    }
    lines.join("\n")
}

/// What the target box holds, made into the folder to copy or move into: its edges trimmed and quotes taken off. `None` when it is
/// empty.
pub(crate) fn target_from_text(text: &str) -> Option<PathBuf> {
    let t = text.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    (!t.is_empty()).then(|| PathBuf::from(t))
}

/// F5 / F6: asks where `paths` go (`target` is what the box holds at first, the other pane's folder) and copies or moves them there
/// when OK is pressed. A folder that is not there yet is made first, on a worker.
pub(crate) fn show_transfer(kind: Transfer, paths: Vec<PathBuf>, target: String, window: &mut Window, cx: &mut App) {
    let n = crate::i18n::items(paths.len());
    let (title, question) = match kind {
        Transfer::Copy => (t!("Copy"), t!("Copy {items} to:").replace("{items}", &n)),
        _ => (t!("Move"), t!("Move {items} to:").replace("{items}", &n)),
    };
    let message = format!("{}\n\n{question}", listed(&item_names(&paths)));
    let ok = Button::new(t!("OK"), Kind::Primary, move |text, _, cx| {
        let Some(dest) = target_from_text(&text.unwrap_or_default()) else { return Err(t!("Type the target folder.").to_string()) };
        start_transfer(kind, paths.clone(), dest, cx);
        Ok(())
    });
    crate::prompt::show(title, Some(message), Some((target, t!("Target folder").to_string())), vec![ok, Button::cancel()], window, cx);
}

/// Copies or moves `paths` into `dest`, making `dest` first when it is a folder that is missing.
fn start_transfer(kind: Transfer, paths: Vec<PathBuf>, dest: PathBuf, cx: &mut App) {
    if rf_linux::remote::is_remote(&dest) {
        crate::status_center::transfer(cx, kind, paths, dest);
        return;
    }
    cx.spawn(async move |cx| {
        let made = dest.clone();
        // (the disk is asked on a worker: a network folder can take its time)
        let ready = cx.background_executor().spawn(async move { made.is_dir() || std::fs::create_dir_all(&made).is_ok() }).await;
        cx.update(|cx| {
            if ready {
                crate::status_center::transfer(cx, kind, paths, dest);
            } else {
                log::warn!("tc confirm: the folder {} cannot be made", dest.display());
            }
        });
    })
    .detach();
}

/// F8 / Delete: lists `paths` and says where they go (the Trash, or gone for good); OK deletes them.
pub(crate) fn show_delete(paths: Vec<PathBuf>, permanent: bool, window: &mut Window, cx: &mut App) {
    let n = crate::i18n::items(paths.len());
    let question = if permanent {
        t!("Delete {items} for good? This cannot be undone.").replace("{items}", &n)
    } else {
        t!("Move {items} to the Trash?").replace("{items}", &n)
    };
    let message = format!("{}\n\n{question}", listed(&item_names(&paths)));
    let ok = Button::new(t!("Delete"), if permanent { Kind::Danger } else { Kind::Primary }, move |_, _, cx| {
        crate::status_center::delete(cx, paths.clone(), permanent);
        Ok(())
    })
    .on_enter();
    crate::prompt::show(t!("Delete"), Some(message), None, vec![ok, Button::cancel()], window, cx);
}

#[cfg(test)]
mod tests {
    use super::{item_names, listed, target_from_text, LISTED};
    use std::path::PathBuf;

    #[test]
    fn the_target_box_is_a_folder_with_its_edges_and_quotes_taken_off() {
        assert_eq!(target_from_text(r#"  "/mnt/backup/new"  "#), Some(PathBuf::from("/mnt/backup/new")));
        assert_eq!(target_from_text("'/home/u/My Files'"), Some(PathBuf::from("/home/u/My Files")));
        assert_eq!(target_from_text("/x"), Some(PathBuf::from("/x")));
        assert_eq!(target_from_text("   "), None);
        assert_eq!(target_from_text(""), None);
    }

    #[test]
    fn the_list_names_each_item_by_its_last_part() {
        let names = item_names(&[PathBuf::from("/home/u/report.txt"), PathBuf::from("/home/u/Photos")]);
        assert_eq!(names, vec!["report.txt".to_string(), "Photos".to_string()]);
    }

    #[test]
    fn a_long_list_says_how_many_more_there_are() {
        let names: Vec<String> = (0..LISTED + 3).map(|i| format!("f{i}")).collect();
        let text = listed(&names);
        assert_eq!(text.lines().count(), LISTED + 1);
        assert!(text.lines().last().unwrap().contains('3'));
        assert_eq!(listed(&names[..2]), "f0\nf1");
    }
}
