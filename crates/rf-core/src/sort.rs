use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use serde::{Deserialize, Serialize};

use crate::entry::Entry;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SortKey {
    #[default]
    Name,
    Modified,
    Created,
    Size,
    Type,
    /// By owner and group id (Linux; the names come from the user database).
    Owner,
    Group,
    /// By the permission bits.
    Permissions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SortDir {
    #[default]
    Asc,
    Desc,
}

impl SortDir {
    pub fn flip(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SortSpec {
    pub key: SortKey,
    pub dir: SortDir,
    pub dirs_first: bool,
    /// Files before folders (Files' "sort files first"); both false = mixed.
    pub files_first: bool,
}

impl Default for SortSpec {
    fn default() -> Self {
        Self { key: SortKey::Name, dir: SortDir::Asc, dirs_first: true, files_first: false }
    }
}

impl SortSpec {
    /// Clicking a column header: same key flips direction, new key starts ascending
    /// (except dates/size which feel more natural newest/biggest first).
    pub fn toggled(self, key: SortKey) -> Self {
        if self.key == key {
            Self { dir: self.dir.flip(), ..self }
        } else {
            let dir = match key {
                SortKey::Modified | SortKey::Created | SortKey::Size => SortDir::Desc,
                _ => SortDir::Asc,
            };
            Self { key, dir, ..self }
        }
    }

    /// Folders before files (or the reverse), when the spec asks; `None` = decided by the key.
    fn folder_order(&self, a: &Entry, b: &Entry) -> Option<Ordering> {
        if self.dirs_first && a.is_dir() != b.is_dir() {
            return Some(if a.is_dir() { Ordering::Less } else { Ordering::Greater });
        }
        if self.files_first && a.is_dir() != b.is_dir() {
            return Some(if a.is_dir() { Ordering::Greater } else { Ordering::Less });
        }
        None
    }

    fn directed(&self, ord: Ordering) -> Ordering {
        match self.dir {
            SortDir::Asc => ord,
            SortDir::Desc => ord.reverse(),
        }
    }

    fn key_order(&self, a: &Entry, b: &Entry) -> Ordering {
        match self.key {
            SortKey::Name => Ordering::Equal,
            SortKey::Modified => a.modified_ms.cmp(&b.modified_ms),
            SortKey::Created => a.created_ms.cmp(&b.created_ms),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Type => a.ext.cmp(&b.ext),
            SortKey::Owner => a.uid.cmp(&b.uid),
            SortKey::Group => a.gid.cmp(&b.gid),
            SortKey::Permissions => a.mode.cmp(&b.mode),
        }
    }

    pub fn compare(&self, a: &Entry, b: &Entry) -> Ordering {
        if let Some(o) = self.folder_order(a, b) {
            return o;
        }
        self.directed(self.key_order(a, b).then_with(|| natural_cmp(a.shown(), b.shown())))
    }

    /// [`compare`](Self::compare) by the key alone, without breaking ties by name (except for the
    /// name key itself): entries the key cannot tell apart compare equal, so a further key can
    /// order them.
    pub fn compare_key(&self, a: &Entry, b: &Entry) -> Ordering {
        if let Some(o) = self.folder_order(a, b) {
            return o;
        }
        let primary = match self.key {
            SortKey::Name => natural_cmp(a.shown(), b.shown()),
            _ => self.key_order(a, b),
        };
        self.directed(primary)
    }

    /// Sorts indices into `entries` (we sort indices, not entries, so re-sorting is cheap).
    pub fn sort_indices(&self, entries: &[Entry], idx: &mut [u32]) {
        idx.sort_unstable_by(|&x, &y| self.compare(&entries[x as usize], &entries[y as usize]));
    }
}

/// How many keys come after the first one in a sort by several columns (so four columns at most).
pub const MAX_THEN: usize = 3;

/// The keys that break a tie of the [`SortSpec`]'s own key, in order (Shift+click on more column
/// headers in Details). A separate small value rather than a field of `SortSpec`, which is built
/// by field in many places. Each key appears once and never repeats the spec's own key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct SortThen {
    keys: [Option<(SortKey, SortDir)>; MAX_THEN],
}

impl SortThen {
    pub const NONE: SortThen = SortThen { keys: [None; MAX_THEN] };

    /// Builds from a list (a saved layout): repeats, the spec's own key (`first`) and the keys
    /// past the limit are dropped.
    pub fn from_list(first: SortKey, list: &[(SortKey, SortDir)]) -> SortThen {
        Self::build(Some(first), list)
    }

    /// [`from_list`](Self::from_list) when the first key is not known yet (reading a stored
    /// field): only repeats and keys past the limit are dropped.
    pub fn from_list_any(list: &[(SortKey, SortDir)]) -> SortThen {
        Self::build(None, list)
    }

    fn build(first: Option<SortKey>, list: &[(SortKey, SortDir)]) -> SortThen {
        let mut out = SortThen::NONE;
        let mut n = 0;
        for &(k, d) in list {
            if Some(k) == first || out.position(k).is_some() || n == MAX_THEN {
                continue;
            }
            out.keys[n] = Some((k, d));
            n += 1;
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.keys[0].is_none()
    }

    pub fn len(&self) -> usize {
        self.keys.iter().flatten().count()
    }

    pub fn to_list(&self) -> Vec<(SortKey, SortDir)> {
        self.keys.iter().flatten().copied().collect()
    }

    fn position(&self, key: SortKey) -> Option<usize> {
        self.keys.iter().position(|k| k.is_some_and(|(x, _)| x == key))
    }
}

impl SortSpec {
    /// Where `key` stands in the sort: `Some((0, dir))` for the spec's own key, `Some((1, dir))` for
    /// the first of `then`, and so on; `None` when it does not sort. The header draws its arrow
    /// and its number from this.
    pub fn place_of(&self, then: &SortThen, key: SortKey) -> Option<(usize, SortDir)> {
        if self.key == key {
            return Some((0, self.dir));
        }
        then.position(key).map(|i| (i + 1, then.keys[i].map_or(SortDir::Asc, |(_, d)| d)))
    }

    /// Shift+click on a header: a key already sorting flips its direction (the first key too), a new
    /// one becomes the next key, starting the way a plain click would start it. With the list full
    /// the last extra key is replaced.
    pub fn shift_toggled(self, then: SortThen, key: SortKey) -> (SortSpec, SortThen) {
        if key == self.key {
            return (Self { dir: self.dir.flip(), ..self }, then);
        }
        let mut then = then;
        if let Some(i) = then.position(key) {
            then.keys[i] = then.keys[i].map(|(k, d)| (k, d.flip()));
            return (self, then);
        }
        let dir = self.toggled(key).dir;
        let slot = then.keys.iter().position(|k| k.is_none()).unwrap_or(MAX_THEN - 1);
        then.keys[slot] = Some((key, dir));
        (self, then)
    }

    /// [`compare`](Self::compare) with the keys of `then` breaking ties of the spec's own key, in
    /// order. Folders-first (or files-first) stays above every key. Entries equal in all keys are
    /// ordered by name, ascending, so the order is the same on every sort. With `then` empty this
    /// is `compare`.
    pub fn compare_then(&self, then: &SortThen, a: &Entry, b: &Entry) -> Ordering {
        if then.is_empty() {
            return self.compare(a, b);
        }
        let mut o = self.compare_key(a, b);
        for (key, dir) in then.keys.iter().flatten() {
            if o != Ordering::Equal {
                return o;
            }
            // (no folder preference here: it was applied by the first comparison)
            let next = SortSpec { key: *key, dir: *dir, dirs_first: false, files_first: false };
            o = next.compare_key(a, b);
        }
        o.then_with(|| natural_cmp(a.shown(), b.shown()))
    }

    /// [`sort_indices`](Self::sort_indices) with `then`.
    pub fn sort_indices_then(&self, then: &SortThen, entries: &[Entry], idx: &mut [u32]) {
        if then.is_empty() {
            return self.sort_indices(entries, idx);
        }
        idx.sort_unstable_by(|&x, &y| self.compare_then(then, &entries[x as usize], &entries[y as usize]));
    }
}

/// Explorer-like "logical" comparison: case-insensitive, digit runs compared numerically
/// ("file2" < "file10"). Allocation-free (it runs ~n·log n times when sorting big folders).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        return natural_ascii(a.as_bytes(), b.as_bytes()).then_with(|| a.cmp(b));
    }
    let mut ai = a.char_indices().peekable();
    let mut bi = b.char_indices().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b), // stable tiebreak on exact bytes
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some((ia, ca)), Some((ib, cb))) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let ea = digit_end(a.as_bytes(), ia);
                    let eb = digit_end(b.as_bytes(), ib);
                    let o = cmp_digits(&a.as_bytes()[ia..ea], &b.as_bytes()[ib..eb]);
                    if o != Ordering::Equal {
                        return o;
                    }
                    while ai.peek().is_some_and(|(i, _)| *i < ea) {
                        ai.next();
                    }
                    while bi.peek().is_some_and(|(i, _)| *i < eb) {
                        bi.next();
                    }
                } else {
                    let (la, lb) = (rank(ca), rank(cb));
                    if la != lb {
                        return la.cmp(&lb);
                    }
                    ai.next();
                    bi.next();
                }
            }
        }
    }
}

fn digit_end(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && s[i].is_ascii_digit() {
        i += 1;
    }
    i
}

/// Numeric comparison of two digit runs of any length (no overflow), then shorter run first.
fn cmp_digits(x: &[u8], y: &[u8]) -> Ordering {
    let tx = &x[x.iter().take_while(|&&c| c == b'0').count()..];
    let ty = &y[y.iter().take_while(|&&c| c == b'0').count()..];
    tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty)).then_with(|| x.len().cmp(&y.len()))
}

fn natural_ascii(a: &[u8], b: &[u8]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (ca, cb) = (a[i], b[j]);
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let (ea, eb) = (digit_end(a, i), digit_end(b, j));
            let o = cmp_digits(&a[i..ea], &b[j..eb]);
            if o != Ordering::Equal {
                return o;
            }
            i = ea;
            j = eb;
        } else {
            let (la, lb) = (rank(ca as char), rank(cb as char));
            if la != lb {
                return la.cmp(&lb);
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

static TURKISH: AtomicBool = AtomicBool::new(false);

/// Turkish collation: capital `I` is the capital of dotless `ı` (as Explorer sorts on Turkish
/// Windows). Set once at startup from the user locale.
pub fn set_turkish_collation(on: bool) {
    TURKISH.store(on, AtomicOrdering::Relaxed);
}

pub(crate) fn turkish() -> bool {
    TURKISH.load(AtomicOrdering::Relaxed)
}

/// Uppercase. On a Turkish locale, words that are visibly Turkish (contain ç ğ ı ö ş ü or
/// their capitals, or İ) use Turkish rules (i → İ); other words — English file names such as
/// "windows", "readme" — use standard rules, so they don't turn into "WİNDOWS".
pub fn upper(s: &str) -> String {
    upper_with(s, turkish())
}

/// Lowercase; see `upper` for when Turkish rules (I → ı) apply. İ always becomes plain i.
pub fn lower(s: &str) -> String {
    lower_with(s, turkish())
}

fn is_turkish_word(w: &str) -> bool {
    w.chars().any(|c| matches!(c, 'ç' | 'ğ' | 'ı' | 'ö' | 'ş' | 'ü' | 'Ç' | 'Ğ' | 'İ' | 'Ö' | 'Ş' | 'Ü'))
}

/// Applies `f(word, turkish_rules)` to each alphanumeric run, keeping separators as they are.
fn map_words(s: &str, turkish: bool, f: impl Fn(&str, bool) -> String) -> String {
    let mut out = String::with_capacity(s.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if !word.is_empty() {
            out.push_str(&f(word, turkish && is_turkish_word(word)));
            word.clear();
        }
    };
    for c in s.chars() {
        if c.is_alphanumeric() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

fn upper_char(c: char, tr: bool) -> String {
    match c {
        'i' if tr => "İ".into(), // i18n-ok: Turkish casing
        'ı' => "I".into(),
        _ => c.to_uppercase().collect(),
    }
}

fn lower_char(c: char, tr: bool) -> String {
    match c {
        'I' if tr => "ı".into(), // i18n-ok: Turkish casing
        'İ' => "i".into(),
        _ => c.to_lowercase().collect(),
    }
}

fn upper_with(s: &str, turkish: bool) -> String {
    map_words(s, turkish, |w, tr| w.chars().map(|c| upper_char(c, tr)).collect())
}

fn lower_with(s: &str, turkish: bool) -> String {
    map_words(s, turkish, |w, tr| w.chars().map(|c| lower_char(c, tr)).collect())
}

/// "hELLO wORLD-foo" → "Hello World-Foo", with the same per-word Turkish rule.
pub fn title(s: &str) -> String {
    title_with(s, turkish())
}

fn title_with(s: &str, turkish: bool) -> String {
    map_words(s, turkish, |w, tr| {
        let mut cs = w.chars();
        match cs.next() {
            Some(first) => upper_char(first, tr) + &cs.map(|c| lower_char(c, tr)).collect::<String>(),
            None => String::new(),
        }
    })
}

/// Case-insensitive sort weight of a (non-digit) character.
/// - Punctuation and symbols (ASCII) before letters, as in Explorer.
/// - Latin letters in alphabet order, with the Turkish letters right after their base letter
///   (c ç d … g ğ h ı i … o ö p … s ş t u ü v) instead of after `z` by code point.
/// - Everything else after, by code point.
#[inline]
fn rank(c: char) -> u32 {
    const LETTERS: u32 = 0x1000;
    let r = |b: char| LETTERS + (b as u32 - 'a' as u32) * 4;
    let c = match c {
        'I' if TURKISH.load(AtomicOrdering::Relaxed) => 'ı',
        'İ' => 'i',
        _ => c,
    };
    let l = if c.is_ascii() { c.to_ascii_lowercase() } else { c.to_lowercase().next().unwrap_or(c) };
    match l {
        'a'..='z' => r(l),
        'ç' => r('c') + 2,
        'ğ' => r('g') + 2,
        'ı' => r('i') - 2,
        'ö' => r('o') + 2,
        'ş' => r('s') + 2,
        'ü' => r('u') + 2,
        _ if l.is_ascii() => l as u32,
        _ => 0x10000 + l as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;

    #[test]
    fn owner_group_and_permissions_sort() {
        let e = |n: &str, mode, uid, gid| Entry::new(n, EntryKind::File, 0, 0, 0, 0).with_unix(mode, uid, gid);
        let list = vec![e("a", 0o644, 1000, 100), e("b", 0o755, 0, 0), e("c", 0o600, 1000, 5)];
        let order = |key| {
            let mut idx: Vec<u32> = (0..3).collect();
            SortSpec { key, ..Default::default() }.sort_indices(&list, &mut idx);
            idx.iter().map(|&i| list[i as usize].name.to_string()).collect::<Vec<_>>().join("")
        };
        assert_eq!(order(SortKey::Owner), "bac", "root first, then by name");
        assert_eq!(order(SortKey::Group), "bca");
        assert_eq!(order(SortKey::Permissions), "cab");
        assert_eq!(e("x", 0o100755, 1, 1).mode, 0o755, "only the permission bits are kept");
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["file10", "File2", "file1", "a", "B", "file02"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["a", "B", "file1", "File2", "file02", "file10"]);
        // non-ASCII path agrees with the ASCII fast path
        let mut t = vec!["dosya10", "Çalışma2", "dosya2", "çalışma10", "Dosya1"];
        t.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(t, vec!["Çalışma2", "çalışma10", "Dosya1", "dosya2", "dosya10"]);
        assert_eq!(natural_cmp("x99999999999999999999999", "x100000000000000000000000"), Ordering::Less);
        // Turkish letters next to their base letter, not after z
        let mut tr = vec!["Zebra", "Çanta", "Dosya", "Ceket", "Şeker", "Su", "Tuz", "Ödev", "Ov", "Üzüm", "Uçak", "Vazo", "ılık", "iki", "hava", "ğ", "h"];
        tr.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(tr, vec!["Ceket", "Çanta", "Dosya", "ğ", "h", "hava", "ılık", "iki", "Ov", "Ödev", "Su", "Şeker", "Tuz", "Uçak", "Üzüm", "Vazo", "Zebra"]);
        // Turkish case rules only when enabled
        // (explicit flag: tests must not flip the global while others run in parallel)
        // Turkish words get Turkish rules, English-looking words standard ones
        assert_eq!(upper_with("işlem ılık windows", true), "İŞLEM ILIK WINDOWS");
        assert_eq!(lower_with("İZMİR WINDOWS README", true), "izmir windows readme");
        assert_eq!(upper_with("istanbul", false), "ISTANBUL");
        assert_eq!(title_with("şİMDİ readME", true), "Şimdi Readme");
        // consistent total order between the ASCII fast path and the general path
        let words = ["a", "B", "_x", "ç", "c", "I", "ı", "i", "İ", "z", "10", "9", "~", "é", "e"];
        for x in words {
            for y in words {
                assert_eq!(natural_cmp(x, y), natural_cmp(y, x).reverse(), "{x} {y}");
            }
        }
    }

    fn e(name: &str, kind: EntryKind, size: u64, modified: i64) -> Entry {
        Entry::new(name, kind, size, modified, 0, 0)
    }

    fn order(spec: &SortSpec, then: &SortThen, es: &[Entry]) -> Vec<String> {
        let mut idx: Vec<u32> = (0..es.len() as u32).collect();
        spec.sort_indices_then(then, es, &mut idx);
        idx.iter().map(|&i| es[i as usize].name.to_string()).collect()
    }

    /// The chain after a sort by size (what most of these tests sort by).
    fn then_of(list: &[(SortKey, SortDir)]) -> SortThen {
        SortThen::from_list(SortKey::Size, list)
    }

    #[test]
    fn two_keys_the_second_breaks_a_tie_of_the_first() {
        let es = vec![
            e("c.txt", EntryKind::File, 5, 1),
            e("a.txt", EntryKind::File, 9, 1),
            e("b.txt", EntryKind::File, 5, 1),
            e("d.txt", EntryKind::File, 1, 1),
        ];
        // by size, then by name
        let spec = SortSpec { key: SortKey::Size, ..SortSpec::default() };
        assert_eq!(order(&spec, &then_of(&[(SortKey::Name, SortDir::Asc)]), &es), ["d.txt", "b.txt", "c.txt", "a.txt"]);
        // the second key has its own direction
        assert_eq!(order(&spec, &then_of(&[(SortKey::Name, SortDir::Desc)]), &es), ["d.txt", "c.txt", "b.txt", "a.txt"]);
        // the first key's direction does not touch the second
        let desc = SortSpec { dir: SortDir::Desc, ..spec };
        assert_eq!(order(&desc, &then_of(&[(SortKey::Name, SortDir::Asc)]), &es), ["a.txt", "b.txt", "c.txt", "d.txt"]);
    }

    #[test]
    fn three_keys_go_in_order() {
        // type, then size (biggest first), then modified (oldest first)
        let mut es = vec![
            e("a.png", EntryKind::File, 10, 5),
            e("b.png", EntryKind::File, 10, 2),
            e("c.png", EntryKind::File, 30, 9),
            e("d.doc", EntryKind::File, 1, 1),
        ];
        let spec = SortSpec { key: SortKey::Type, ..SortSpec::default() };
        let then = SortThen::from_list(SortKey::Type, &[(SortKey::Size, SortDir::Desc), (SortKey::Modified, SortDir::Asc)]);
        assert_eq!(then.len(), 2);
        assert_eq!(order(&spec, &then, &es), ["d.doc", "c.png", "b.png", "a.png"]);
        // flip the third key
        let then = SortThen::from_list(SortKey::Type, &[(SortKey::Size, SortDir::Desc), (SortKey::Modified, SortDir::Desc)]);
        assert_eq!(order(&spec, &then, &es), ["d.doc", "c.png", "a.png", "b.png"]);
        es.reverse();
        assert_eq!(order(&spec, &then, &es), ["d.doc", "c.png", "a.png", "b.png"], "the input order does not matter");
    }

    #[test]
    fn entries_equal_in_every_key_are_ordered_by_name_each_time() {
        let es = vec![e("b", EntryKind::File, 1, 1), e("a", EntryKind::File, 1, 1), e("c", EntryKind::File, 1, 1)];
        let spec = SortSpec { key: SortKey::Size, dir: SortDir::Desc, ..SortSpec::default() };
        let then = then_of(&[(SortKey::Modified, SortDir::Desc)]);
        assert_eq!(order(&spec, &then, &es), ["a", "b", "c"]);
        let mut rev = es.clone();
        rev.reverse();
        assert_eq!(order(&spec, &then, &rev), ["a", "b", "c"]);
    }

    #[test]
    fn folders_stay_above_every_key() {
        let es = vec![
            e("big.bin", EntryKind::File, 100, 1),
            e("zdir", EntryKind::Dir, 0, 1),
            e("adir", EntryKind::Dir, 0, 2),
            e("small.bin", EntryKind::File, 100, 1),
        ];
        let spec = SortSpec { key: SortKey::Size, dir: SortDir::Desc, ..SortSpec::default() };
        let then = then_of(&[(SortKey::Modified, SortDir::Desc), (SortKey::Name, SortDir::Desc)]);
        // folders by the keys (equal size, newer first), then the files (equal size and date: name, descending)
        assert_eq!(order(&spec, &then, &es), ["adir", "zdir", "small.bin", "big.bin"]);
        // files first puts them above, the keys still order each group
        let files = SortSpec { dirs_first: false, files_first: true, ..spec };
        assert_eq!(order(&files, &then, &es), ["small.bin", "big.bin", "adir", "zdir"]);
        // mixed: the keys alone (the files are bigger, so they lead)
        let mixed = SortSpec { dirs_first: false, ..spec };
        assert_eq!(order(&mixed, &then, &es), ["small.bin", "big.bin", "adir", "zdir"]);
    }

    #[test]
    fn an_empty_chain_sorts_as_the_single_key_does() {
        let es = vec![e("z", EntryKind::File, 3, 1), e("a", EntryKind::File, 3, 1), e("m", EntryKind::File, 1, 1)];
        let spec = SortSpec { key: SortKey::Size, dir: SortDir::Desc, ..SortSpec::default() };
        let mut one: Vec<u32> = (0..3).collect();
        spec.sort_indices(&es, &mut one);
        let mut chain: Vec<u32> = (0..3).collect();
        spec.sort_indices_then(&SortThen::NONE, &es, &mut chain);
        assert_eq!(one, chain);
    }

    #[test]
    fn shift_click_adds_flips_and_a_plain_click_goes_back_to_one() {
        let spec = SortSpec::default(); // name, ascending
        // a new column becomes the next key, starting as a plain click would (size: biggest first)
        let (s, t) = spec.shift_toggled(SortThen::NONE, SortKey::Size);
        assert_eq!(s, spec);
        assert_eq!(t.to_list(), vec![(SortKey::Size, SortDir::Desc)]);
        assert_eq!(s.place_of(&t, SortKey::Name), Some((0, SortDir::Asc)));
        assert_eq!(s.place_of(&t, SortKey::Size), Some((1, SortDir::Desc)));
        assert_eq!(s.place_of(&t, SortKey::Type), None);
        let (s, t) = s.shift_toggled(t, SortKey::Type);
        assert_eq!(t.to_list(), vec![(SortKey::Size, SortDir::Desc), (SortKey::Type, SortDir::Asc)]);
        assert_eq!(s.place_of(&t, SortKey::Type), Some((2, SortDir::Asc)));
        // a key in the list flips; so does the first one, the others stay
        let (s, t) = s.shift_toggled(t, SortKey::Size);
        assert_eq!(t.to_list(), vec![(SortKey::Size, SortDir::Asc), (SortKey::Type, SortDir::Asc)]);
        let (s, t) = s.shift_toggled(t, SortKey::Name);
        assert_eq!(s.dir, SortDir::Desc);
        assert_eq!(t.len(), 2);
        // the list is full: the last extra key is replaced, never a fourth extra
        let (s, t) = s.shift_toggled(t, SortKey::Modified);
        assert_eq!(t.len(), 3);
        let (s, t) = s.shift_toggled(t, SortKey::Created);
        assert_eq!(t.len(), MAX_THEN);
        assert_eq!(t.to_list().last(), Some(&(SortKey::Created, SortDir::Desc)));
        // a plain click is `toggled` and the caller drops the chain
        assert_eq!(s.toggled(SortKey::Modified).key, SortKey::Modified);
    }

    #[test]
    fn a_saved_chain_is_cleaned_when_read() {
        let list = [
            (SortKey::Name, SortDir::Desc),  // the first key itself
            (SortKey::Size, SortDir::Desc),
            (SortKey::Size, SortDir::Asc),   // a repeat
            (SortKey::Type, SortDir::Asc),
            (SortKey::Modified, SortDir::Asc),
            (SortKey::Created, SortDir::Asc), // past the limit
        ];
        let t = SortThen::from_list(SortKey::Name, &list);
        assert_eq!(t.to_list(), vec![(SortKey::Size, SortDir::Desc), (SortKey::Type, SortDir::Asc), (SortKey::Modified, SortDir::Asc)]);
        // an old file has no chain: it reads as none
        assert!(SortThen::default().is_empty());
    }

    #[test]
    fn dirs_first_and_toggle() {
        let es = vec![
            Entry::new("z.txt", EntryKind::File, 10, 5, 0, 0),
            Entry::new("adir", EntryKind::Dir, 0, 1, 0, 0),
            Entry::new("b.txt", EntryKind::File, 99, 9, 0, 0),
        ];
        let mut idx: Vec<u32> = (0..3).collect();
        SortSpec::default().sort_indices(&es, &mut idx);
        assert_eq!(idx, vec![1, 2, 0]);
        let s = SortSpec::default().toggled(SortKey::Size);
        assert_eq!(s.dir, SortDir::Desc);
        s.sort_indices(&es, &mut idx);
        assert_eq!(idx, vec![1, 2, 0]);
        let s = s.toggled(SortKey::Size);
        assert_eq!(s.dir, SortDir::Asc);
    }
}
