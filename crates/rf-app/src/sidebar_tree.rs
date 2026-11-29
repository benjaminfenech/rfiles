//! The sidebar's folder tree (Settings → Sidebar sections → Folder tree): pinned folders and
//! drives open like Dolphin's Folders panel. A folder's subfolders are read when it is opened
//! (off the UI thread) and again whenever the current folder moves inside it, so a folder made
//! or deleted there shows up the next time you go in.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Tree {
    /// Folders opened in the tree.
    pub open: HashSet<PathBuf>,
    /// The subfolders of each opened folder, once read.
    pub kids: HashMap<PathBuf, Vec<PathBuf>>,
    /// The location the open folders were last re-read for.
    pub seen: Option<PathBuf>,
}

impl Tree {
    pub fn is_open(&self, p: &Path) -> bool {
        self.open.contains(p)
    }

    /// The opened folders holding `cur` (or `cur` itself): the ones to read again when
    /// the current folder becomes `cur`.
    pub fn holding(&self, cur: &Path) -> Vec<PathBuf> {
        self.open.iter().filter(|o| cur.starts_with(o)).cloned().collect()
    }
}

/// The folders in `dir` (links to folders too), in natural name order. Hidden ones only with
/// `hidden`. A folder that can't be read has none.
pub fn subfolders(dir: &Path, hidden: bool) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !hidden && name.starts_with('.') {
                return None;
            }
            let ft = e.file_type().ok()?;
            let is_dir = ft.is_dir() || (ft.is_symlink() && e.path().is_dir());
            is_dir.then(|| (name, e.path()))
        })
        .collect();
    out.sort_by(|a, b| rf_core::sort::natural_cmp(&a.0, &b.0));
    out.into_iter().map(|(_, p)| p).collect()
}

/// Height of the strip a sideways scrollbar stands in (the bar itself is thinner).
pub(crate) const BAR_H: f32 = 12.;
/// The least a sideways bar's thumb takes of its track, so that it can always be grabbed.
const BAR_THUMB_LEAST: f32 = 0.15;

/// A sideways bar's thumb for content `width` wide that stands moved `x` of at most `most`:
/// where it starts and how wide it is, both as a share of the track. From rustyfiles 1.0.
pub(crate) fn bar_thumb(x: f32, most: f32, width: f32) -> (f32, f32) {
    if most <= 0.0 || width <= 0.0 {
        return (0.0, 1.0);
    }
    let w = (width / (width + most)).clamp(BAR_THUMB_LEAST, 1.0);
    ((1.0 - w) * (x / most).clamp(0.0, 1.0), w)
}

/// The other way round: where the content stands when the thumb's left edge is `left` pixels
/// into a track `track` pixels wide.
pub(crate) fn bar_slide(left: f32, track: f32, most: f32, width: f32) -> f32 {
    let room = track * (1.0 - bar_thumb(0.0, most, width).1);
    if room <= 0.0 { 0.0 } else { most * (left / room).clamp(0.0, 1.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_only() {
        let root = std::env::temp_dir().join(format!("rf-sbtree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        struct Gone<'a>(&'a Path);
        impl Drop for Gone<'_> {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(self.0);
            }
        }
        let _gone = Gone(&root);
        let d = &*root;
        for n in ["b10", "b2", "a", ".hid"] {
            std::fs::create_dir(d.join(n)).unwrap();
        }
        std::fs::write(d.join("file.txt"), "x").unwrap();
        std::os::unix::fs::symlink(d.join("a"), d.join("link")).unwrap();
        std::os::unix::fs::symlink(d.join("file.txt"), d.join("flink")).unwrap();
        let names = |v: Vec<PathBuf>| v.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(subfolders(d, false)), ["a", "b2", "b10", "link"]);
        assert_eq!(names(subfolders(d, true)), [".hid", "a", "b2", "b10", "link"]);
        assert!(subfolders(&d.join("missing"), false).is_empty());
    }

    #[test]
    fn sideways_bar_thumb() {
        assert_eq!(bar_thumb(0., 0., 100.), (0., 1.));
        // shown 300 of 400: the thumb is three quarters wide, at the start
        let (start, w) = bar_thumb(0., 100., 300.);
        assert!((w - 0.75).abs() < 1e-6 && start == 0.);
        let (start, _) = bar_thumb(100., 100., 300.);
        assert!((start - 0.25).abs() < 1e-6, "at the end");
        assert!((bar_slide(25., 100., 100., 300.) - 100.).abs() < 1e-3, "thumb at its far end: scrolled all the way");
    }

    #[test]
    fn holding() {
        let mut t = Tree::default();
        t.open.insert("/home/me".into());
        t.open.insert("/home/me/src".into());
        t.open.insert("/mnt".into());
        let mut h = t.holding(Path::new("/home/me/src/x"));
        h.sort();
        assert_eq!(h, [PathBuf::from("/home/me"), PathBuf::from("/home/me/src")]);
        assert!(t.holding(Path::new("/home/meow")).is_empty());
    }
}
