//! Combined media duration of the currently selected video/audio files, shown in the status bar.
//!
//! Durations come from the files' own headers (`rf_core::media_duration`: MP4/MOV, MKV/WebM, FLAC,
//! WAV), read in the background and kept in a process-wide cache keyed by path, size and mtime, so a
//! selection seen before resolves at once. Reads are debounced, bounded per selection, cancelled on
//! any selection or folder change, and never touch network shares or FUSE mounts (where reading may
//! download); removable drives (camera cards) are read.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize};

use parking_lot::Mutex;

use super::*;

const DEBOUNCE_MS: u64 = 30;
/// Status bar update cadence while headers are read (a smooth counter on a slow disk).
const LIVE_PING_MS: u64 = 120;
/// Uncached files read for one selection at most (cached ones have no cap).
const MAX_PROBE: usize = 2000;
/// Parallel readers on a disk that doesn't spin.
const MAX_WORKERS: usize = 8;
/// Entries the cache keeps before it starts over.
const CACHE_CAP: usize = 50_000;

/// One file's duration as read: `None` for one whose length can't be told from its header.
type CacheKey = (PathBuf, u64, i64);

fn cache() -> &'static Mutex<HashMap<CacheKey, Option<u64>>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, Option<u64>>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Worker count: one sequential reader on a spinning disk (no head thrashing), up to `MAX_WORKERS` elsewhere.
fn worker_count(eligible_len: usize, spinning: bool, available_cores: usize) -> usize {
    if eligible_len <= 2 || spinning { 1 } else { eligible_len.min(MAX_WORKERS).min(available_cores).max(1) }
}

/// Combined media duration of the currently selected video/audio files, shown in the status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionDuration {
    /// Sum of known durations in 100-ns ticks (avoids per-file rounding drift across many clips).
    pub total_100ns: u64,
    /// Number of selected media files that contributed a positive duration so far.
    pub counted: usize,
    /// Total eligible local media files in the selection.
    pub total_media: usize,
    /// True while uncached files are still being read in the background.
    pub loading: bool,
}

/// Containers whose length `rf_core::media_duration` reads from the header. Other formats (MP3, OGG,
/// AVI…) are left out rather than counted as unknown, so a selection of them shows no duration at all.
pub(super) fn is_media_ext(ext: &str) -> bool {
    const EXTS: &[&str] = &["mp4", "m4v", "mov", "m4a", "3gp", "3g2", "mkv", "webm", "mka", "flac", "wav"];
    EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SelectionKey {
    generation: u64,
    entries_gen: u64,
    count: usize,
    xor_hash: u64,
    sum_hash: u64,
    marquee: bool,
}

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn selection_key(generation: u64, entries_gen: u64, selected: &HashSet<u32>, marquee: bool) -> SelectionKey {
    let mut xor_hash = 0u64;
    let mut sum_hash = 0u64;
    for &i in selected {
        let h = mix64(u64::from(i));
        xor_hash ^= h;
        sum_hash = sum_hash.wrapping_add(h);
    }
    SelectionKey { generation, entries_gen, count: selected.len(), xor_hash, sum_hash, marquee }
}

#[derive(Default)]
pub(super) struct SelDurationState {
    key: Option<SelectionKey>,
    result: Option<SelectionDuration>,
    job_gen: u64,
    cancel: Option<Arc<AtomicBool>>,
    _task: Option<Task<()>>,
}

impl Drop for SelDurationState {
    fn drop(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
    }
}

struct MediaCandidate {
    path: PathBuf,
    size: u64,
    modified_ms: i64,
}

/// Whether files in `dir` may be read for their duration: not on a network share or a FUSE mount
/// (reading may download), though removable drives are fine.
fn readable_dir(dir: &Path) -> bool {
    !rf_linux::remote::is_remote(dir) && !(rf_linux::drives::slow_to_read(dir) && !rf_linux::drives::is_removable(dir))
}

/// Reads the durations of `todo` (all uncached) on `workers` threads, adding to the cached base, storing every
/// result in `store`. `on_progress(total, counted)` is called at most every `LIVE_PING_MS` while it runs.
/// Returns the final (total, counted), or `None` when cancelled.
fn gather_durations(
    todo: &[MediaCandidate],
    base_total: u64,
    base_counted: usize,
    workers: usize,
    read: &(dyn Fn(&Path) -> Option<u64> + Sync),
    store: &Mutex<HashMap<CacheKey, Option<u64>>>,
    cancel: &AtomicBool,
    on_progress: &(dyn Fn(u64, usize) + Sync),
) -> Option<(u64, usize)> {
    let start = Instant::now();
    let total = AtomicU64::new(base_total);
    let counted = AtomicUsize::new(base_counted);
    let last_ping = AtomicU64::new(0);
    let next = AtomicUsize::new(0);
    let work = || {
        while !cancel.load(Ordering::Relaxed) {
            let k = next.fetch_add(1, Ordering::Relaxed);
            let Some(c) = todo.get(k) else { break };
            let ticks = read(&c.path).filter(|&t| t > 0);
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            {
                let mut store = store.lock();
                if store.len() >= CACHE_CAP {
                    store.clear();
                }
                store.insert((c.path.clone(), c.size, c.modified_ms), ticks);
            }
            let Some(ticks) = ticks else { continue };
            let t = total.fetch_add(ticks, Ordering::Relaxed).saturating_add(ticks);
            let n = counted.fetch_add(1, Ordering::Relaxed) + 1;
            let elapsed = (start.elapsed().as_millis() as u64).max(1);
            let prev = last_ping.load(Ordering::Relaxed);
            // (the first hit at once, so a long batch shows its counter from the start)
            if (prev == 0 || elapsed.saturating_sub(prev) >= LIVE_PING_MS)
                && last_ping.compare_exchange(prev, elapsed, Ordering::AcqRel, Ordering::Relaxed).is_ok()
            {
                on_progress(t, n);
            }
        }
    };
    if workers <= 1 {
        work();
    } else {
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(&work);
            }
        });
    }
    (!cancel.load(Ordering::Relaxed)).then(|| (total.load(Ordering::Relaxed), counted.load(Ordering::Relaxed)))
}

impl FolderView {
    pub(super) fn sel_duration_reset(&mut self) {
        if let Some(c) = self.sel_dur.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        self.sel_dur._task = None;
        self.sel_dur.key = None;
        self.sel_dur.result = None;
        self.sel_dur.job_gen = self.sel_dur.job_gen.wrapping_add(1);
    }

    pub(crate) fn selection_duration(&self) -> Option<SelectionDuration> {
        self.sel_dur.result.filter(|d| d.total_100ns > 0)
    }

    pub(crate) fn sync_selection_duration(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !enabled || self.loading || self.selected.is_empty() {
            if self.sel_dur.key.is_some() || self.sel_dur.result.is_some() || self.sel_dur.cancel.is_some() || self.sel_dur._task.is_some() {
                self.sel_duration_reset();
            }
            return;
        }

        let key = selection_key(self.generation, self.entries_gen, &self.selected, self.marquee.is_some());
        if self.sel_dur.key == Some(key) {
            return;
        }
        if !matches!(self.location(), Location::Path(_) | Location::Search { .. } | Location::Tag(_)) {
            self.sel_duration_reset();
            self.sel_dur.key = Some(key);
            return;
        }

        let mut candidates: Vec<MediaCandidate> = Vec::new();
        for &ei in &self.selected {
            let Some(e) = self.entries.get(ei as usize) else { continue };
            if e.is_dir() || !is_media_ext(&e.ext) {
                continue;
            }
            let Some(path) = self.path_of(ei) else { continue };
            // a file inside an archive is not on the disk to read
            if crate::archive_view::is_browsable_path(path.parent().unwrap_or(&path)) {
                continue;
            }
            candidates.push(MediaCandidate { path, size: e.size, modified_ms: e.modified_ms });
        }

        let total_media = candidates.len();
        let mut cached_total = 0u64;
        let mut cached_counted = 0usize;
        let mut todo: Vec<MediaCandidate> = Vec::new();
        {
            let guard = cache().lock();
            for c in candidates {
                match guard.get(&(c.path.clone(), c.size, c.modified_ms)) {
                    Some(Some(t)) => {
                        cached_total = cached_total.saturating_add(*t);
                        cached_counted += 1;
                    }
                    Some(None) => {}
                    None => todo.push(c),
                }
            }
        }

        if let Some(c) = self.sel_dur.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        self.sel_dur._task = None;
        self.sel_dur.job_gen = self.sel_dur.job_gen.wrapping_add(1);
        let my_gen = self.sel_dur.job_gen;
        self.sel_dur.key = Some(key);

        // (while a marquee is being dragged the selection changes every frame: what is cached only)
        let reading = !todo.is_empty() && self.marquee.is_none() && todo.len() <= MAX_PROBE;
        self.sel_dur.result = (cached_total > 0).then_some(SelectionDuration {
            total_100ns: cached_total,
            counted: cached_counted,
            total_media,
            loading: reading,
        });
        if !reading {
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.sel_dur.cancel = Some(cancel.clone());
        self.sel_dur._task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(DEBOUNCE_MS)).await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            // (total, counted, media files in the selection, still reading)
            let (tx, mut rx) = mpsc::unbounded::<(u64, usize, usize, bool)>();
            let worker_cancel = cancel.clone();
            let worker = cx.background_executor().spawn(async move {
                // files on a share or a FUSE mount drop out of the count, one mount check a folder
                let mut dirs: HashMap<PathBuf, bool> = HashMap::new();
                let mut todo = todo;
                let before = todo.len();
                todo.retain(|c| {
                    let dir = c.path.parent().map(Path::to_path_buf).unwrap_or_default();
                    *dirs.entry(dir).or_insert_with_key(|d| readable_dir(d))
                });
                let media = total_media - (before - todo.len());
                let spinning = todo.first().is_some_and(|c| rf_linux::drives::seek_penalty(&c.path) == Some(true));
                let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
                let on_progress = |total: u64, counted: usize| {
                    let _ = tx.unbounded_send((total, counted, media, true));
                };
                let done = gather_durations(
                    &todo,
                    cached_total,
                    cached_counted,
                    worker_count(todo.len(), spinning, cores),
                    &rf_core::media_duration::duration_100ns,
                    cache(),
                    &worker_cancel,
                    &on_progress,
                );
                if let Some((total, counted)) = done {
                    let _ = tx.unbounded_send((total, counted, media, false));
                }
            });

            while let Some(mut latest) = rx.next().await {
                while let Ok(next) = rx.try_recv() {
                    latest = next;
                }
                let (total, counted, media, loading) = latest;
                if this
                    .update(cx, |v, cx| {
                        if v.sel_dur.job_gen != my_gen {
                            return;
                        }
                        v.sel_dur.result = (total > 0).then_some(SelectionDuration { total_100ns: total, counted, total_media: media, loading });
                        if !loading {
                            v.sel_dur.cancel = None;
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    cancel.store(true, Ordering::Relaxed);
                    break;
                }
            }
            drop(worker);
        }));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use parking_lot::Mutex;

    // (not `use super::*`: that brings gpui's `test` attribute macro into scope and #[test] then loops)
    use super::{MAX_WORKERS, MediaCandidate, gather_durations, is_media_ext, selection_key, worker_count};

    fn candidates(count: usize) -> Vec<MediaCandidate> {
        (0..count).map(|i| MediaCandidate { path: PathBuf::from(format!("/clips/{i}.mp4")), size: 1000 + i as u64, modified_ms: 7 }).collect()
    }

    fn index_of(p: &Path) -> usize {
        p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap()
    }

    #[test]
    fn media_ext_covers_the_readable_containers_only() {
        for e in ["mp4", "MOV", "mkv", "webm", "m4a", "flac", "wav", "3gp"] {
            assert!(is_media_ext(e), "{e}");
        }
        for e in ["mp3", "ogg", "avi", "prproj", "mid", "jpg", "txt", ""] {
            assert!(!is_media_ext(e), "{e}");
        }
    }

    #[test]
    fn selection_key_is_order_independent_and_tracks_marquee() {
        let a: HashSet<u32> = [1, 5, 9].into_iter().collect();
        let b: HashSet<u32> = [9, 1, 5].into_iter().collect();
        let c: HashSet<u32> = [1, 5, 10].into_iter().collect();
        assert_eq!(selection_key(1, 2, &a, false), selection_key(1, 2, &b, false));
        assert_ne!(selection_key(1, 2, &a, false), selection_key(1, 2, &c, false));
        assert_ne!(selection_key(1, 2, &a, false), selection_key(1, 2, &a, true));
        assert_ne!(selection_key(1, 2, &a, false), selection_key(2, 2, &a, false));
        assert_ne!(selection_key(1, 2, &a, false), selection_key(1, 3, &a, false));
    }

    #[test]
    fn one_reader_on_a_spinning_disk_and_several_elsewhere() {
        assert_eq!(worker_count(1122, true, 16), 1);
        assert_eq!(worker_count(1122, false, 16), MAX_WORKERS);
        assert_eq!(worker_count(50, false, 4), 4);
        assert_eq!(worker_count(2, false, 16), 1);
    }

    #[test]
    fn gathers_on_top_of_the_cached_part_and_caches_unknowns_too() {
        for workers in [1, 4] {
            let todo = candidates(50);
            let store = Mutex::new(HashMap::new());
            let cancel = AtomicBool::new(false);
            // every 10th file has no duration to read
            let read = |p: &Path| (index_of(p) % 10 != 0).then_some(10_000_000u64);
            let got = gather_durations(&todo, 5, 2, workers, &read, &store, &cancel, &|_, _| {});
            assert_eq!(got, Some((5 + 45 * 10_000_000, 2 + 45)));
            let store = store.lock();
            assert_eq!(store.len(), 50);
            assert_eq!(store.get(&(PathBuf::from("/clips/10.mp4"), 1010, 7)), Some(&None));
            assert_eq!(store.get(&(PathBuf::from("/clips/11.mp4"), 1011, 7)), Some(&Some(10_000_000)));
        }
    }

    #[test]
    fn cancelling_stops_reading_and_reports_nothing() {
        let todo = candidates(100);
        let store = Mutex::new(HashMap::new());
        let cancel = AtomicBool::new(false);
        let reads = AtomicUsize::new(0);
        let read = |_: &Path| {
            if reads.fetch_add(1, Ordering::Relaxed) == 9 {
                cancel.store(true, Ordering::Relaxed);
            }
            Some(1)
        };
        assert_eq!(gather_durations(&todo, 0, 0, 1, &read, &store, &cancel, &|_, _| {}), None);
        assert_eq!(reads.load(Ordering::Relaxed), 10);
        // (the read that saw the cancel isn't stored: its result may be half-done)
        assert_eq!(store.lock().len(), 9);
    }

    #[test]
    fn reads_real_files_and_reports_progress() {
        let dir = std::env::temp_dir().join(format!("rf-sel-dur-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // a WAV of one second: 8 kHz mono 8-bit, 8000 data bytes
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + 8000).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&[1, 0, 1, 0]);
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&[1, 0, 8, 0]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend(std::iter::repeat_n(0x80u8, 8000));
        let todo: Vec<MediaCandidate> = (0..3)
            .map(|i| {
                let path = dir.join(format!("{i}.wav"));
                std::fs::write(&path, &wav).unwrap();
                MediaCandidate { path, size: wav.len() as u64, modified_ms: 0 }
            })
            .collect();
        let store = Mutex::new(HashMap::new());
        let cancel = AtomicBool::new(false);
        let pings = Mutex::new(Vec::new());
        let got = gather_durations(&todo, 0, 0, 1, &rf_core::media_duration::duration_100ns, &store, &cancel, &|t, c| pings.lock().push((t, c)));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, Some((3 * 10_000_000, 3)));
        assert_eq!(pings.lock().first(), Some(&(10_000_000, 1)));
    }
}
