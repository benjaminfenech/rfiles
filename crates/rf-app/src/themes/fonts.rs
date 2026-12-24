//! A theme's own font. GPUI keeps added faces for the life of its text system, so faces read from a theme are loaded once, into
//! this process only (never installed for the desktop), and kept out of the personal font picker.
use std::borrow::Cow;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::{App, AppContext};

use super::{Theme, current, dir, match_family};

// Switching away and back can create a new theme with exactly the same name: a late read for the old one must not apply.
fn active_family<'a>(request: &'a Arc<Theme>, active: Option<&Arc<Theme>>) -> Option<&'a str> {
    if !Arc::ptr_eq(request, active?) {
        return None;
    }
    request.font.as_deref()
}

#[derive(Default)]
struct Embedded(Vec<String>);
impl gpui_kit::Global for Embedded {}

/// The installed font families, without those only a theme brought.
pub fn personal_fonts(cx: &App) -> Vec<String> {
    let mut names = cx.text_system().all_font_names();
    if let Some(embedded) = cx.try_global::<Embedded>() {
        names.retain(|name| !embedded.0.contains(name));
    }
    names
}

/// Resolves the theme's font once per loaded theme: an installed family of that name, else the matching faces in the theme's
/// `fonts/`, read in the background. Once they are loaded the interface is drawn again with them.
pub fn prepare_font(cx: &mut App) {
    let Some(theme) = current() else { return };
    let Some(family) = theme.font.clone() else { return };
    if theme.font_started.set(()).is_err() {
        return;
    }
    if let Some(found) = match_family(&family, personal_fonts(cx)) {
        let _ = theme.resolved_font.set(Some(found));
        return;
    }
    let Some(folder) = dir().map(|d| d.join(&theme.name)) else { return };
    let job = cx.background_spawn(async move { read_faces(&folder, &family) });
    cx.spawn(async move |cx| {
        let faces = job.await;
        let _ = cx.update(|cx| {
            let Some(family) = active_family(&theme, current().as_ref()) else { return };
            let found = register(cx, family, faces);
            let available = found.is_some();
            let _ = theme.resolved_font.set(found);
            if available {
                log::info!("theme {}: loaded its font {family:?}", theme.name);
                crate::settings::apply_component_theme(cx);
                cx.refresh_windows();
            } else {
                log::warn!("theme {}: font {family:?} is not installed and not in its fonts folder; the personal font stays", theme.name);
            }
        });
    })
    .detach();
}

fn register(cx: &mut App, family: &str, faces: Vec<Cow<'static, [u8]>>) -> Option<String> {
    if faces.is_empty() {
        return None;
    }
    let before = cx.text_system().all_font_names();
    if let Some(name) = match_family(family, before.clone()) {
        return Some(name);
    }
    if let Err(e) = cx.text_system().add_fonts(faces) {
        log::warn!("theme: cannot load {family:?}: {e:#}");
    }
    let after = cx.text_system().all_font_names();
    let embedded = cx.default_global::<Embedded>();
    embedded.0.extend(after.iter().filter(|n| !before.contains(n)).cloned());
    match_family(family, after)
}

/// A real file or folder, not a link to one somewhere else.
fn local(path: &Path, directory: bool) -> bool {
    let Ok(meta) = path.symlink_metadata() else { return false };
    if directory { meta.is_dir() } else { meta.is_file() }
}

fn matches_family(data: &[u8], family: &str) -> bool {
    use ttf_parser::name_id::{FAMILY, TYPOGRAPHIC_FAMILY};
    let Ok(face) = ttf_parser::Face::parse(data, 0) else { return false };
    face.names()
        .into_iter()
        .any(|name| matches!(name.name_id, FAMILY | TYPOGRAPHIC_FAMILY) && name.to_string().is_some_and(|s| s.eq_ignore_ascii_case(family)))
}

/// The `.ttf` and `.otf` faces of `family` directly in `<theme>/fonts/`. Links, subfolders, collections and unreadable files
/// are skipped; the scan stops after 256 entries, 64 MiB read or 32 matching faces.
fn read_faces(folder: &Path, family: &str) -> Vec<Cow<'static, [u8]>> {
    let fonts = folder.join("fonts");
    let mut faces = Vec::new();
    if !local(folder, true) || !local(&fonts, true) {
        return faces;
    }
    let Ok(entries) = std::fs::read_dir(fonts) else { return faces };
    let mut remaining = 64 * 1024 * 1024u64;
    for entry in entries.take(256).flatten() {
        let path = entry.path();
        let Some(ext) = path.extension() else { continue };
        if !(ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf")) || !local(&path, false) {
            continue;
        }
        let Ok(file) = std::fs::File::open(&path) else { continue };
        if !file.metadata().is_ok_and(|m| m.len() <= remaining) {
            continue;
        }
        let mut data = Vec::new();
        let limit = remaining;
        let result = file.take(limit + 1).read_to_end(&mut data);
        remaining = remaining.saturating_sub(data.len() as u64);
        if result.is_ok() && data.len() as u64 <= limit && !data.starts_with(b"ttcf") && matches_family(&data, family) {
            faces.push(Cow::Owned(data));
        }
        if remaining == 0 || faces.len() == 32 {
            break;
        }
    }
    faces
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_late_read_cannot_apply_after_switching_off_or_reloading() {
        let load = || Arc::new(Theme { name: "Sample".into(), font: Some("Sample Sans".into()), ..Default::default() });
        let request = load();
        assert_eq!(active_family(&request, Some(&request)), Some("Sample Sans"));
        assert_eq!(active_family(&request, None), None);
        assert_eq!(active_family(&request, Some(&load())), None);
    }

    /// A face's family is read from its name table, whatever its file is called. Uses a DejaVu face when the system has one
    /// (most do); the rest of the rules are checked either way.
    #[test]
    fn only_matching_faces_directly_in_fonts_are_loaded() {
        let root = std::env::temp_dir().join(format!("rf-faces-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        assert!(read_faces(&root, "DejaVu Sans").is_empty(), "no fonts folder");
        let fonts = root.join("fonts");
        fs::create_dir_all(fonts.join("nested")).unwrap();
        fs::write(fonts.join("invalid.ttf"), b"broken").unwrap();
        let system = ["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSans.ttf", "/usr/share/fonts/dejavu/DejaVuSans.ttf"]
            .into_iter()
            .map(Path::new)
            .find(|p| p.is_file());
        if let Some(face) = system {
            fs::copy(face, fonts.join("unrelated-name.TTF")).unwrap();
            fs::copy(face, fonts.join("nested/extra.ttf")).unwrap();
            fs::copy(face, fonts.join("ignored.bin")).unwrap();
            std::os::unix::fs::symlink(face, fonts.join("link.ttf")).unwrap();
            assert_eq!(read_faces(&root, "dejavu sans").len(), 1, "only the plain file directly in fonts/");
            assert!(read_faces(&root, "DejaVu Serif").is_empty());
        }
        assert!(read_faces(&root, "../DejaVu Sans").is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
