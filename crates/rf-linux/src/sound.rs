//! The desktop's event sounds (the freedesktop sound theme, as the user's desktop has it): played by `canberra-gtk-play`, which
//! follows the chosen theme, else by `pw-play` / `paplay` from the theme's files. Nothing when none of them is there: a sound is a
//! nicety, never an error.

use std::path::PathBuf;
use std::process::{Command, Stdio};

/// "complete": an operation finished.
pub fn notify() {
    play("complete");
}

/// "dialog-error": an operation failed.
pub fn error() {
    play("dialog-error");
}

/// Plays the event sound `id` off the interface's thread.
fn play(id: &'static str) {
    std::thread::spawn(move || {
        if run("canberra-gtk-play", &["--id", id]) {
            return;
        }
        let Some(file) = theme_file(id) else { return };
        let file = file.to_string_lossy().into_owned();
        let _ = run("pw-play", &[&file]) || run("paplay", &[&file]);
    });
}

/// Runs `program` with `args`, quietly; whether it ran and succeeded.
fn run(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The sound file of `id` in the freedesktop theme, under the XDG data folders.
fn theme_file(id: &str) -> Option<PathBuf> {
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    let mut roots: Vec<PathBuf> = dirs::data_dir().into_iter().collect();
    roots.extend(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    candidates(&roots, id).into_iter().find(|p| p.is_file())
}

/// Where the theme's file for `id` may be, in the order looked at.
fn candidates(roots: &[PathBuf], id: &str) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for root in roots {
        for ext in ["oga", "ogg", "wav"] {
            v.push(root.join("sounds/freedesktop/stereo").join(format!("{id}.{ext}")));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::candidates;
    use std::path::PathBuf;

    #[test]
    fn the_theme_files_are_looked_for_under_each_data_folder() {
        let c = candidates(&[PathBuf::from("/home/u/.local/share"), PathBuf::from("/usr/share")], "complete");
        assert_eq!(c[0], PathBuf::from("/home/u/.local/share/sounds/freedesktop/stereo/complete.oga"));
        assert!(c.contains(&PathBuf::from("/usr/share/sounds/freedesktop/stereo/complete.wav")));
        assert_eq!(c.len(), 6);
    }
}
