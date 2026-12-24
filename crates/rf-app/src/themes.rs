//! Theme folders: the user's own colours, file and folder icons, interface font and text size.
//!
//! A theme is a folder in `<settings folder>/themes/` (`~/.config/rfiles/themes/`); Settings > Appearance > Theme folder picks
//! one:
//! * `theme.toml`: optional `font` (a family name) and `text_percent` (75 to 125) at the top level, and colours over the
//!   built-in palette in a `[dark]` and a `[light]` table (one is enough), each key a colour of the palette (`accent`, `text`,
//!   `window_bg` ...: [`COLOR_KEYS`]) and each value `#RRGGBB` or `#RRGGBBAA`;
//! * `fonts/`: optional TrueType or OpenType faces of the theme's `font`, for a family that is not installed;
//! * `icons/`: pictures (`.svg`, `.png` or `.ico`) for folders (`folder`), for file types by extension (`pdf`, `zip` ...) and
//!   for every other file (`file`). A launcher's own icon (a `.desktop` file's) stays unless the theme has a picture for
//!   exactly its extension.
//!
//! Read when the setting changes; a theme that cannot be read is no theme (and says why in the log). `docs/themes.md` has the
//! format and an example.
//!
//! Ported from upstream rustyfiles (issues 93 and 94 there; fonts and text size from d4c09a3f by OhMyCode).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use gpui_kit::Hsla;

use crate::theme::Palette;

mod fonts;
pub use fonts::{personal_fonts, prepare_font};

/// The palette's colours a theme may set, by their names in `theme.toml`.
pub const COLOR_KEYS: &[&str] = &[
    "window_bg", "titlebar_bg", "sidebar_bg", "content_bg", "card_bg", "tile_bg", "tile_hover", "border", "divider", "text",
    "text_secondary", "text_tertiary", "accent", "accent_text", "hover", "pressed", "selection", "selection_border", "tab_active",
    "danger",
];

const ICON_EXTS: &[&str] = &["png", "svg", "ico"];

#[derive(Default, Debug)]
pub struct Theme {
    pub name: String,
    dark: Vec<(String, Hsla)>,
    light: Vec<(String, Hsla)>,
    font: Option<String>,
    text_percent: Option<u16>,
    font_started: std::sync::OnceLock<()>,
    resolved_font: std::sync::OnceLock<Option<String>>,
    /// "folder", "file" or an extension (lower case) -> its picture.
    icons: HashMap<String, PathBuf>,
}

static CURRENT: RwLock<Option<Arc<Theme>>> = RwLock::new(None);
/// Bumped each time the theme in use is read (another theme, or the same one again): pictures drawn from its files before
/// are stale, since a file of the same path may now hold another picture.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// See [`GENERATION`]: the image cache keys theme pictures by it and drops the older ones.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// `<settings folder>/themes`.
pub fn dir() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("themes"))
}

/// The theme folders there, by name.
pub fn list() -> Vec<String> {
    let Some(d) = dir() else { return Vec::new() };
    let mut v: Vec<String> = std::fs::read_dir(d)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    v.sort_by_key(|s| s.to_lowercase());
    v
}

/// A theme name is one folder IN the themes folder: no way out of it (an imported settings file could name anything).
fn one_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', '\0']) && name != "." && name != ".."
}

/// The theme in use (`""`: none). Called when the settings change; a theme already in use is not read again.
pub fn set(name: &str) {
    let now = CURRENT.read().ok().and_then(|c| c.as_ref().map(|t| t.name.clone())).unwrap_or_default();
    if now == name && !name.is_empty() {
        return;
    }
    let theme = one_name(name).then(|| dir().map(|d| load(&d.join(name), name))).flatten().map(Arc::new);
    if let Ok(mut c) = CURRENT.write() {
        *c = theme;
    }
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Reads the theme in use again (after its files changed): Settings' "Reload" next to the picker.
pub fn reload(name: &str) {
    if let Ok(mut c) = CURRENT.write() {
        *c = None;
    }
    set(name);
}

fn current() -> Option<Arc<Theme>> {
    CURRENT.read().ok()?.clone()
}

/// The theme's font family once it is known to be available (see [`prepare_font`]).
pub fn font() -> Option<String> {
    current()?.resolved_font.get()?.clone()
}

fn match_family(family: &str, names: Vec<String>) -> Option<String> {
    names.into_iter().find(|name| name.eq_ignore_ascii_case(family))
}

/// The theme's text size, percent of the usual.
pub fn text_percent() -> Option<u16> {
    current()?.text_percent
}

/// Reads a theme folder. Colours that cannot be read are left out and logged.
pub fn load(folder: &Path, name: &str) -> Theme {
    let mut t = Theme { name: name.to_string(), ..Default::default() };
    let file = folder.join("theme.toml");
    match std::fs::read(&file) {
        Ok(bytes) => match toml_text(&bytes) {
            Some(text) => match parse(&text) {
                Ok(parsed) => t = Theme { name: t.name, ..parsed },
                Err(e) => log::warn!("theme {name}: theme.toml: {e}"),
            },
            None => log::warn!("theme {name}: theme.toml is not UTF-8 or UTF-16 text; its colours are not used"),
        },
        // (a theme of icons only has no theme.toml)
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("theme {name}: theme.toml: {e}"),
    }
    for e in std::fs::read_dir(folder.join("icons")).into_iter().flatten().flatten() {
        let p = e.path();
        let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
        let Some(stem) = p.file_stem().map(|s| s.to_string_lossy().to_lowercase()) else { continue };
        if ICON_EXTS.contains(&ext.as_str()) {
            // (one picture per name: an .svg is preferred, then a .png)
            let better = |old: &PathBuf| rank(&ext) < rank(&old.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default());
            if t.icons.get(&stem).is_none_or(better) {
                t.icons.insert(stem, p);
            }
        }
    }
    // what was found, so that a theme that "does nothing" says why
    log::info!("theme {name}: {} dark and {} light colours, {} icons", t.dark.len(), t.light.len(), t.icons.len());
    if !t.has_overrides() && t.icons.is_empty() {
        log::warn!("theme {name}: {} has no theme.toml settings and no icons, so it changes nothing", folder.display());
    }
    t
}

/// The text of a theme file: UTF-8, or UTF-16 with its byte order mark. A byte order mark is dropped. Pure.
pub(crate) fn toml_text(bytes: &[u8]) -> Option<String> {
    let units = |be: bool| bytes[2..].chunks_exact(2).map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect::<Vec<u16>>();
    match bytes {
        [0xFF, 0xFE, ..] => String::from_utf16(&units(false)).ok(),
        [0xFE, 0xFF, ..] => String::from_utf16(&units(true)).ok(),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8(rest.to_vec()).ok(),
        _ => String::from_utf8(bytes.to_vec()).ok(),
    }
}

fn rank(ext: &str) -> usize {
    ICON_EXTS.iter().position(|e| *e == ext).map_or(usize::MAX, |i| [1, 0, 2][i])
}

impl Theme {
    pub fn has_overrides(&self) -> bool {
        !self.dark.is_empty() || !self.light.is_empty() || self.font.is_some() || self.text_percent.is_some()
    }
}

/// Reads a `theme.toml`. Invalid settings are independent: a bad one is left out and logged, the rest of the theme is kept.
pub fn parse(text: &str) -> Result<Theme, String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let part = |key: &str| -> Vec<(String, Hsla)> {
        let Some(toml::Value::Table(t)) = table.get(key) else { return Vec::new() };
        t.iter()
            .filter(|(k, _)| {
                let known = COLOR_KEYS.contains(&k.as_str());
                if !known {
                    log::warn!("theme: {key}.{k} is no colour key of the palette (docs/themes.md lists them)");
                }
                known
            })
            .filter_map(|(k, v)| match v.as_str().and_then(parse_hex) {
                Some(c) => Some((k.clone(), c)),
                None => {
                    log::warn!("theme: {key}.{k} is no #RRGGBB colour");
                    None
                }
            })
            .collect()
    };
    let font = table.get("font").and_then(|v| {
        let name = v.as_str().map(str::trim).filter(|s| !s.is_empty() && !s.contains(char::is_control));
        if name.is_none() {
            log::warn!("theme: font must be a non-empty family name");
        }
        name.map(str::to_owned)
    });
    let text_percent = table.get("text_percent").and_then(|v| {
        let size = v.as_integer().filter(|n| (75..=125).contains(n));
        if size.is_none() {
            log::warn!("theme: text_percent must be an integer from 75 to 125");
        }
        size.map(|n| n as u16)
    });
    Ok(Theme { dark: part("dark"), light: part("light"), font, text_percent, ..Default::default() })
}

/// `#RRGGBB` or `#RRGGBBAA`. Pure.
pub fn parse_hex(s: &str) -> Option<Hsla> {
    let h = s.trim().strip_prefix('#')?;
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    match h.len() {
        6 => Some(gpui_kit::rgb(v).into()),
        8 => Some(gpui_kit::rgba(v).into()),
        _ => None,
    }
}

/// Puts the theme's colours over a palette (its dark or light set, as the palette is).
pub fn apply(p: &mut Palette) {
    let Some(t) = current() else { return };
    apply_from(&t, p);
}

fn apply_from(t: &Theme, p: &mut Palette) {
    let set = if p.dark { &t.dark } else { &t.light };
    for (k, c) in set {
        if let Some(slot) = field(p, k) {
            *slot = *c;
        }
    }
}

fn field<'a>(p: &'a mut Palette, key: &str) -> Option<&'a mut Hsla> {
    Some(match key {
        "window_bg" => &mut p.window_bg,
        "titlebar_bg" => &mut p.titlebar_bg,
        "sidebar_bg" => &mut p.sidebar_bg,
        "content_bg" => &mut p.content_bg,
        "card_bg" => &mut p.card_bg,
        "tile_bg" => &mut p.tile_bg,
        "tile_hover" => &mut p.tile_hover,
        "border" => &mut p.border,
        "divider" => &mut p.divider,
        "text" => &mut p.text,
        "text_secondary" => &mut p.text_secondary,
        "text_tertiary" => &mut p.text_tertiary,
        "accent" => &mut p.accent,
        "accent_text" => &mut p.accent_text,
        "hover" => &mut p.hover,
        "pressed" => &mut p.pressed,
        "selection" => &mut p.selection,
        "selection_border" => &mut p.selection_border,
        "tab_active" => &mut p.tab_active,
        "danger" => &mut p.danger,
        _ => return None,
    })
}

/// The theme's picture for an item: a folder's, its extension's, or (for a file without a picture of its own, such as a
/// launcher) the theme's picture for every file.
pub fn icon_file(is_dir: bool, ext: &str, own_picture: bool) -> Option<PathBuf> {
    let t = current()?;
    pick_icon(&t.icons, is_dir, ext, own_picture)
}

/// [`icon_file`] for a given set of pictures. Pure.
fn pick_icon(icons: &HashMap<String, PathBuf>, is_dir: bool, ext: &str, own_picture: bool) -> Option<PathBuf> {
    if is_dir {
        return icons.get("folder").cloned();
    }
    let ext = ext.to_lowercase();
    if let Some(p) = icons.get(&ext).filter(|_| !ext.is_empty()) {
        return Some(p.clone());
    }
    (!own_picture).then(|| icons.get("file").cloned()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Read the theme folder again" must make edited pictures show: every read is a new generation.
    #[test]
    fn reading_the_theme_again_is_a_new_generation() {
        let g = generation();
        reload("");
        assert!(generation() > g);
    }

    #[test]
    fn font_and_size_are_independent_of_the_palette() {
        let t = parse("font = '  DejaVu Sans  '\ntext_percent = 112\n[dark]\ntext = '#FFFFFF'").unwrap();
        assert_eq!(t.font.as_deref(), Some("DejaVu Sans"));
        assert_eq!(t.text_percent, Some(112));
        assert_eq!(t.dark.len(), 1);
        assert!(parse("font = 'Cantarell'").unwrap().has_overrides());
        for size in [75, 100, 125] {
            let t = parse(&format!("text_percent = {size}")).unwrap();
            assert_eq!(t.text_percent, Some(size));
            assert!(t.font.is_none() && t.has_overrides());
        }
    }

    #[test]
    fn invalid_settings_do_not_discard_valid_ones() {
        for size in ["74", "126", "-1", "65536", "100.5", "'112'"] {
            let t = parse(&format!("font = 'Arial'\ntext_percent = {size}")).unwrap();
            assert_eq!(t.font.as_deref(), Some("Arial"));
            assert_eq!(t.text_percent, None);
        }
        for font in ["'  '", "false", "42", r#""a\nb""#] {
            let t = parse(&format!("font = {font}\ntext_percent = 93\n[light]\ntext = '#101010'")).unwrap();
            assert!(t.font.is_none());
            assert_eq!(t.text_percent, Some(93));
            assert_eq!(t.light.len(), 1);
        }
        assert!(!parse("font = ''\ntext_percent = 0").unwrap().has_overrides());
        let plain = parse("[dark]\ntext = '#FFFFFF'").unwrap();
        assert!(plain.font.is_none() && plain.text_percent.is_none());
    }

    #[test]
    fn a_theme_font_is_matched_by_family_name_in_any_case() {
        let names = vec![String::from("DejaVu Sans")];
        assert_eq!(match_family("dejavu sans", names.clone()).as_deref(), Some("DejaVu Sans"));
        assert_eq!(match_family("Missing", names), None);
    }

    #[test]
    fn a_theme_file_in_utf16_or_with_a_byte_order_mark_is_read() {
        let text = "[dark]\naccent = \"#4CC3FF\"\n";
        let mut le = vec![0xFF, 0xFE];
        le.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let mut be = vec![0xFE, 0xFF];
        be.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend(text.as_bytes());
        for bytes in [le, be, bom, text.as_bytes().to_vec()] {
            let read = toml_text(&bytes).expect("read");
            assert_eq!(read, text);
            assert_eq!(parse(&read).unwrap().dark.len(), 1);
        }
        assert!(toml_text(&[0xC3, 0x28]).is_none(), "bytes that are no text are refused, not read as an empty file");
    }

    #[test]
    fn colours_are_read_by_the_palettes_names() {
        let Theme { dark, light, .. } =
            parse("[dark]\naccent = \"#88C0D0\"\nwindow_bg = \"#2E3440CC\"\nnot_a_colour = \"#FFFFFF\"\ntext = \"blue\"\ndanger = \"#+12345\"\n[light]\naccent = \"#5E81AC\"\n").unwrap();
        let keys: Vec<&str> = dark.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["accent", "window_bg"], "unknown keys and colours that are no #RRGGBB are left out");
        assert_eq!(light.len(), 1);
        assert!((dark[1].1.a - 0.8).abs() < 0.01, "#RRGGBBAA keeps its alpha");
        assert!(parse("[dark\n").is_err());
    }

    #[test]
    fn every_colour_key_names_a_palette_colour() {
        let t = Theme { dark: COLOR_KEYS.iter().map(|k| (k.to_string(), gpui_kit::rgb(0x123456).into())).collect(), ..Default::default() };
        let mut p = Palette::dark();
        apply_from(&t, &mut p);
        let want: Hsla = gpui_kit::rgb(0x123456).into();
        for k in COLOR_KEYS {
            assert_eq!(field(&mut p, k).copied(), Some(want), "{k}");
        }
        // the light palette is untouched by a [dark] table
        let mut l = Palette::light();
        let before = l.accent;
        apply_from(&t, &mut l);
        assert_eq!(l.accent, before);
    }

    #[test]
    fn a_launcher_keeps_its_own_icon_unless_its_extension_has_a_picture() {
        let icons: HashMap<String, PathBuf> =
            [("folder", "f.svg"), ("file", "x.svg"), ("pdf", "pdf.png"), ("desktop", "d.svg")].into_iter().map(|(k, v)| (k.to_string(), PathBuf::from(v))).collect();
        assert_eq!(pick_icon(&icons, true, "", true), Some(PathBuf::from("f.svg")));
        assert_eq!(pick_icon(&icons, false, "PDF", false), Some(PathBuf::from("pdf.png")));
        assert_eq!(pick_icon(&icons, false, "txt", false), Some(PathBuf::from("x.svg")), "any other file");
        let mut no_desktop = icons.clone();
        no_desktop.remove("desktop");
        assert_eq!(pick_icon(&no_desktop, false, "desktop", true), None, "a launcher's own icon stays");
        assert_eq!(pick_icon(&icons, false, "desktop", true), Some(PathBuf::from("d.svg")), "unless its extension has a picture");
    }

    /// The example in docs/themes.md sets every colour of both looks, and none is refused.
    #[test]
    fn the_solarized_example_sets_every_colour() {
        let t = parse(include_str!("../../../docs/themes/Solarized/theme.toml")).unwrap();
        assert_eq!(t.dark.len(), COLOR_KEYS.len());
        assert_eq!(t.light.len(), COLOR_KEYS.len());
    }

    #[test]
    fn a_theme_name_never_leaves_the_themes_folder() {
        for bad in ["", ".", "..", "../x", "a/b", "/etc", "a\\b"] {
            assert!(!one_name(bad), "{bad:?}");
        }
        assert!(one_name("Solarized") && one_name("My theme.v2"));
    }

    #[test]
    fn icons_prefer_svg_then_png_then_ico() {
        let root = std::env::temp_dir().join(format!("rf-theme-icons-{}", std::process::id()));
        let icons = root.join("icons");
        std::fs::create_dir_all(&icons).unwrap();
        for f in ["folder.png", "folder.svg", "pdf.ico", "pdf.png", "zip.ico", "notes.txt"] {
            std::fs::write(icons.join(f), b"x").unwrap();
        }
        let t = load(&root, "t");
        assert_eq!(t.icons.get("folder"), Some(&icons.join("folder.svg")));
        assert_eq!(t.icons.get("pdf"), Some(&icons.join("pdf.png")));
        assert_eq!(t.icons.get("zip"), Some(&icons.join("zip.ico")));
        assert!(!t.icons.contains_key("notes"));
        assert!(!t.has_overrides(), "no theme.toml: icons only");
        let _ = std::fs::remove_dir_all(root);
    }
}
