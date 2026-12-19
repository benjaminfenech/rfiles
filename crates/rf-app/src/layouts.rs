//! Per-folder layout memory (Settings → Layout → "Sync layout across folders" off): each
//! folder remembers its view, sort and grouping, like Files. Stored in
//! `%APPDATA%\rfiles\layouts.json`, written in the background after a change.

use std::collections::HashMap;
use std::path::Path;

use gpui_kit::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderLayout {
    /// 0 details, 1 grid, 2 columns
    pub view: u8,
    pub sort: rf_core::SortKey,
    pub desc: bool,
    pub dirs_first: bool,
    #[serde(default)]
    pub files_first: bool,
    /// "Size" slider: Details row height / grid tile size (indices).
    #[serde(default = "default_row")]
    pub row_size: u8,
    #[serde(default = "default_grid")]
    pub grid_size: u8,
    /// 0 none, 1 name, 2 type, 3 modified, 4 size
    pub group: u8,
    /// The keys after `sort` when the list is sorted by several columns (Shift+click on headers).
    /// Stored as a list; a file without it (or from an older build) reads as no further keys, and
    /// nothing is written when there are none.
    #[serde(default, skip_serializing_if = "rf_core::SortThen::is_empty", with = "then_list")]
    pub then: rf_core::SortThen,
}

mod then_list {
    use rf_core::{SortDir, SortKey, SortThen};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(t: &SortThen, s: S) -> Result<S::Ok, S::Error> {
        t.to_list().serialize(s)
    }

    /// (repeats and keys past the limit go here; the layout's own key is dropped when applied)
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<SortThen, D::Error> {
        let list = Vec::<(SortKey, SortDir)>::deserialize(d)?;
        Ok(SortThen::from_list_any(&list))
    }
}

fn default_row() -> u8 {
    1
}
fn default_grid() -> u8 {
    2
}

#[derive(Default)]
struct Layouts {
    map: HashMap<String, FolderLayout>,
    loaded: bool,
    dirty_gen: u64,
}
impl Global for Layouts {}

const MAX: usize = 4000;

fn file() -> Option<std::path::PathBuf> {
    crate::settings::app_dir().map(|d| d.join("layouts.json"))
}

fn key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

fn store(cx: &mut App) -> &mut Layouts {
    if !cx.has_global::<Layouts>() {
        cx.set_global(Layouts::default());
    }
    let l = cx.global_mut::<Layouts>();
    if !l.loaded {
        l.loaded = true;
        if let Some(text) = file().and_then(|f| std::fs::read_to_string(f).ok()) {
            l.map = serde_json::from_str(&text).unwrap_or_default();
        }
    }
    l
}

pub fn get(path: &Path, cx: &mut App) -> Option<FolderLayout> {
    store(cx).map.get(&key(path)).copied()
}

pub fn set(path: &Path, layout: FolderLayout, cx: &mut App) {
    let s = store(cx);
    if s.map.get(&key(path)) == Some(&layout) {
        return;
    }
    if s.map.len() >= MAX {
        // forget an arbitrary half; layouts are a convenience, not data
        let drop: Vec<String> = s.map.keys().take(MAX / 2).cloned().collect();
        for k in drop {
            s.map.remove(&k);
        }
    }
    s.map.insert(key(path), layout);
    s.dirty_gen += 1;
    let gen_ = s.dirty_gen;
    // coalesce bursts (sort clicks) into one write
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_millis(800)).await;
        let _ = cx.update(|cx| {
            let s = store(cx);
            if s.dirty_gen != gen_ {
                return;
            }
            let Ok(text) = serde_json::to_string(&s.map) else { return };
            if let Some(f) = file() {
                std::thread::spawn(move || {
                    if let Some(d) = f.parent() {
                        let _ = std::fs::create_dir_all(d);
                    }
                    let tmp = f.with_extension("json.tmp");
                    if std::fs::write(&tmp, text).is_ok() {
                        let _ = std::fs::rename(&tmp, &f);
                    }
                });
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    // (not `use super::*`: that brings gpui's `test` attribute macro into scope)
    use super::FolderLayout;
    use rf_core::{SortDir, SortKey, SortThen};

    fn layout(sort: SortKey) -> FolderLayout {
        FolderLayout { view: 0, sort, desc: true, dirs_first: true, files_first: false, row_size: 1, grid_size: 2, group: 0, then: SortThen::NONE }
    }

    #[test]
    fn the_keys_after_the_first_are_kept_per_folder_and_an_old_file_has_none() {
        let then = SortThen::from_list(SortKey::Name, &[(SortKey::Size, SortDir::Desc), (SortKey::Type, SortDir::Asc)]);
        let with = FolderLayout { then, ..layout(SortKey::Name) };
        let text = serde_json::to_string(&with).unwrap();
        let back: FolderLayout = serde_json::from_str(&text).unwrap();
        assert_eq!(back.then.to_list(), vec![(SortKey::Size, SortDir::Desc), (SortKey::Type, SortDir::Asc)]);
        // no chain: nothing is written, and a file without the field reads as none
        assert!(!serde_json::to_string(&layout(SortKey::Size)).unwrap().contains("then"));
        let old_file = r#"{"view":0,"sort":"Size","desc":true,"dirs_first":true,"group":0}"#;
        assert!(serde_json::from_str::<FolderLayout>(old_file).unwrap().then.is_empty());
        // repeats are dropped on reading (the layout's own key goes when the layout is applied)
        let odd = r#"{"view":0,"sort":"Size","desc":true,"dirs_first":true,"group":0,"then":[["Name","Desc"],["Name","Asc"],["Size","Asc"]]}"#;
        let l = serde_json::from_str::<FolderLayout>(odd).unwrap();
        assert_eq!(l.then.to_list(), vec![(SortKey::Name, SortDir::Desc), (SortKey::Size, SortDir::Asc)]);
        assert_eq!(SortThen::from_list(l.sort, &l.then.to_list()).to_list(), vec![(SortKey::Name, SortDir::Desc)]);
    }
}
