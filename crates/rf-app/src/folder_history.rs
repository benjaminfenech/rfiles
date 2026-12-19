//! The folders the user went to, kept across runs (`folder_history.json` in the local data folder): the sidebar's recent
//! folders are the last of them ([`listed`], Settings → Sidebar → Recent folders).
//!
//! A folder a tab lands on is recorded by [`record`]; the list is written a moment later on a worker, merged with what the
//! file holds by then, so two rfiles processes keep each other's visits.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use rf_core::Location;
use serde::{Deserialize, Serialize};

/// How many folders are kept (the least recently visited go first).
const KEEP: usize = 500;
const FILE: &str = "folder_history.json";
/// A burst of visits is written once, this long after the first of them.
const SAVE_AFTER: Duration = Duration::from_secs(2);
/// A folder left within this time for one inside it was only on the way there: the sidebar does not list it.
const PASSING_MS: i64 = 5000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Visit {
    pub path: PathBuf,
    /// When it was last visited (ms since the Unix epoch).
    pub last_ms: i64,
    /// How many times it was visited.
    pub count: u32,
}

#[derive(Default)]
struct Store {
    /// Most recently visited first.
    visits: Vec<Visit>,
    loaded: bool,
    save_pending: bool,
    /// The sidebar's recent folders, as listed last.
    listed: Vec<PathBuf>,
    /// What [`forget`] took out in this run: a [`key`] ("" for every folder) and when.
    forgotten: Vec<(String, i64)>,
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(Store::default()));

fn file() -> Option<PathBuf> {
    // tests load folders too: they must not read or write the user's own history
    if cfg!(test) {
        return None;
    }
    crate::settings::local_data_dir().map(|d| d.join(FILE))
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn read_file() -> Vec<Visit> {
    file().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The file's list into the one in memory, without what was taken out since.
fn take_in(st: &mut Store, on_disk: Vec<Visit>) {
    st.loaded = true;
    st.visits = merge(std::mem::take(&mut st.visits), on_disk);
    let Store { visits, forgotten, .. } = st;
    visits.retain(|v| !forgotten.iter().any(|(k, at)| v.last_ms <= *at && (k.is_empty() || *k == key(&v.path))));
}

/// The same folder whatever a trailing separator (Linux paths are case-sensitive: "Docs" and "docs" are two folders).
fn key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('/').to_string()
}

/// Notes a visit to `loc` (folders on disk or the network only; a path carrying a password is never kept).
pub fn record(loc: &Location) {
    let Location::Path(p) = loc else { return };
    let s = p.to_string_lossy();
    if s.is_empty() || rf_core::history::redact_credentials(&s) != s {
        return;
    }
    let mut st = STORE.lock();
    // only the list in memory: this runs on the UI thread at every folder load, the first one during the start, so the file is read
    // by the save below on its worker (a visit made before that merges with what the file holds)
    touch(&mut st.visits, p, now_ms());
    if !st.save_pending {
        st.save_pending = true;
        std::thread::spawn(|| {
            std::thread::sleep(SAVE_AFTER);
            save();
        });
    }
}

fn touch(visits: &mut Vec<Visit>, p: &Path, now: i64) {
    let k = key(p);
    match visits.iter().position(|v| key(&v.path) == k) {
        Some(i) => {
            let mut v = visits.remove(i);
            // the folder that is already the latest again (a refresh, a reload) is not another visit
            if i != 0 {
                v.count = v.count.saturating_add(1);
            }
            v.last_ms = now;
            v.path = p.to_path_buf();
            visits.insert(0, v);
        }
        None => {
            visits.insert(0, Visit { path: p.to_path_buf(), last_ms: now, count: 1 });
            visits.truncate(KEEP);
        }
    }
}

/// Both lists in one: a folder in both keeps its latest visit and its larger count; most recent first, at most [`KEEP`].
fn merge(a: Vec<Visit>, b: Vec<Visit>) -> Vec<Visit> {
    let mut out: Vec<Visit> = Vec::with_capacity(a.len().max(b.len()));
    for v in a.into_iter().chain(b) {
        let k = key(&v.path);
        match out.iter_mut().find(|o| key(&o.path) == k) {
            Some(o) => {
                if v.last_ms > o.last_ms {
                    o.last_ms = v.last_ms;
                    o.path = v.path;
                }
                o.count = o.count.max(v.count);
            }
            None => out.push(v),
        }
    }
    out.sort_by(|x, y| y.last_ms.cmp(&x.last_ms));
    out.truncate(KEEP);
    out
}

fn save() {
    let Some(path) = file() else { return };
    // what another process wrote meanwhile is kept; the file is read before the lock is taken, so a visit never waits for the disk
    let on_disk = read_file();
    let mut st = STORE.lock();
    st.save_pending = false;
    take_in(&mut st, on_disk);
    let all = st.visits.clone();
    drop(st);
    let Ok(json) = serde_json::to_vec(&all) else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // written beside and moved over, so a crash mid-write cannot leave half a file
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &path)) {
        log::warn!("folder history save: {e}");
    }
}

/// Reads the file, for [`listed`]. On a worker.
pub fn load() {
    let on_disk = read_file();
    let mut st = STORE.lock();
    if !st.loaded {
        take_in(&mut st, on_disk);
    }
}

/// The sidebar's recent folders: the `n` visited last that are not in `pins`. `None` before the file was read ([`load`]).
pub fn listed(n: usize, pins: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let mut st = STORE.lock();
    if !st.loaded {
        return None;
    }
    st.listed = in_place(&st.listed, latest(&st.visits, n, pins));
    Some(st.listed.clone())
}

/// The folders visited last, most recent first, at most `n` (Quick jump's recent folders; the sidebar's list is [`listed`]).
pub fn recent(n: usize) -> Vec<PathBuf> {
    STORE.lock().visits.iter().take(n).map(|v| v.path.clone()).collect()
}

pub fn is_listed(p: &Path) -> bool {
    STORE.lock().listed.iter().any(|l| l == p)
}

/// Takes a folder out of the history, or all of them.
pub fn forget(folder: Option<&Path>) {
    let k = folder.map(key).unwrap_or_default();
    let mut st = STORE.lock();
    st.visits.retain(|v| !k.is_empty() && key(&v.path) != k);
    st.forgotten.push((k, now_ms()));
    drop(st);
    std::thread::spawn(save);
}

/// The `n` folders visited last: no drive, none of `pins`, and none that was only on the way to one inside it.
fn latest(visits: &[Visit], n: usize, pins: &[PathBuf]) -> Vec<PathBuf> {
    let pins: Vec<String> = pins.iter().map(|p| key(p)).collect();
    let mut after: Option<(String, i64)> = None;
    visits
        .iter()
        .filter(|v| {
            let k = key(&v.path);
            let passed = after.as_ref().is_some_and(|(next, ms)| ms - v.last_ms < PASSING_MS && *next != k && Path::new(next).starts_with(&k));
            // ("" is the root: it is under Drives)
            let keep = !passed && !k.is_empty() && !pins.contains(&k);
            after = Some((k, v.last_ms));
            keep
        })
        .take(n)
        .map(|v| v.path.clone())
        .collect()
}

/// `latest` as the sidebar shows it: a folder that is listed already keeps its row, so that rows do not move under the pointer.
/// One visited since goes first; an older one that gets the place of a removed one goes last.
fn in_place(shown: &[PathBuf], mut latest: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut rest = latest.split_off(latest.iter().position(|p| shown.contains(p)).unwrap_or(latest.len()));
    rest.sort_by_key(|p| shown.iter().position(|s| s == p).unwrap_or(usize::MAX));
    latest.append(&mut rest);
    latest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visit(p: &str, last_ms: i64, count: u32) -> Visit {
        Visit { path: PathBuf::from(p), last_ms, count }
    }

    #[test]
    fn a_visit_goes_to_the_front_once_and_a_reload_is_not_counted() {
        let mut v = Vec::new();
        touch(&mut v, Path::new("/a"), 1);
        touch(&mut v, Path::new("/b"), 2);
        touch(&mut v, Path::new("/a/"), 3);
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].path.as_path(), v[0].count), (Path::new("/a/"), 2));
        touch(&mut v, Path::new("/a"), 4);
        assert_eq!(v[0].count, 2, "the latest folder again is a reload");
        assert_eq!(v[0].last_ms, 4);
        touch(&mut v, Path::new("/A"), 5);
        assert_eq!(v.len(), 3, "another case is another folder");
    }

    #[test]
    fn the_sidebar_lists_the_last_folders_without_those_on_the_way() {
        let v = [
            visit("/work/app/src", 60_000, 1),
            visit("/work/app", 59_000, 1),
            visit("/work", 58_000, 3),
            visit("/", 57_000, 9),
            visit("/media/music", 50_000, 1),
            visit("/work/notes", 40_000, 1),
            visit("/work/plans", 30_000, 1),
            visit("/media/old", 1, 1),
        ];
        let of = |n, pins: &[PathBuf]| latest(&v, n, pins).iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(of(3, &[]), ["/work/app/src", "/media/music", "/work/notes"]);
        assert_eq!(of(9, &[PathBuf::from("/media/music/")]), ["/work/app/src", "/work/notes", "/work/plans", "/media/old"]);
        // stayed in before going on to the one inside
        let v = [visit("/work/app", 60_000, 1), visit("/work", 50_000, 1)];
        assert_eq!(latest(&v, 5, &[]).len(), 2);
    }

    #[test]
    fn a_listed_folder_keeps_its_row() {
        let p = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(in_place(&[], p(&["a", "b"])), p(&["a", "b"]));
        assert_eq!(in_place(&p(&["a", "b", "c"]), p(&["c", "a", "b"])), p(&["a", "b", "c"]), "opened from the list");
        assert_eq!(in_place(&p(&["a", "b", "c"]), p(&["new", "c", "a"])), p(&["new", "a", "c"]));
        assert_eq!(in_place(&p(&["a", "b", "c"]), p(&["c", "a", "older"])), p(&["a", "c", "older"]), "b was removed");
    }

    #[test]
    fn a_forgotten_folder_does_not_come_back_from_the_file() {
        let disk = || vec![visit("/a", 5, 1), visit("/b", 4, 1)];
        let mut st = Store { forgotten: vec![(key(Path::new("/a/")), 10)], ..Default::default() };
        take_in(&mut st, disk());
        assert_eq!(st.visits, [visit("/b", 4, 1)]);
        // visited again since: it is back
        st.visits.insert(0, visit("/a", 11, 1));
        take_in(&mut st, disk());
        assert_eq!(st.visits.len(), 2);
        let mut st = Store { forgotten: vec![(String::new(), 10)], ..Default::default() };
        take_in(&mut st, disk());
        assert!(st.visits.is_empty(), "all of them");
    }

    #[test]
    fn merging_keeps_the_latest_visit_and_the_larger_count() {
        let got = merge(vec![visit("/a", 5, 1), visit("/c", 3, 1)], vec![visit("/a/", 2, 4), visit("/b", 9, 7)]);
        assert_eq!(got, [visit("/b", 9, 7), visit("/a", 5, 4), visit("/c", 3, 1)]);
    }
}
