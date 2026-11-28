Small things that make everyday work quicker: Duplicate, Tab to rename the next item, faded cut files, and dropping files on the Trash.

## What's new since 0.12.1

- **Duplicate** (Ctrl+Alt+D, or the right-click menu): a copy of each selected item next to it, named "name (2)". One copy opens ready to rename.
- **Rename one item after another:** Tab in the rename box keeps the name and starts renaming the next item; Shift+Tab goes to the one before.
- **Cut files show faded** until they're pasted, or until anything else is copied in any app.
- **Drop files on the Trash** in the sidebar to move them there.
- **Back selects the folder you came from**, as Up already did (same setting).
- **Enter confirms a permanent delete** (Shift+Delete). Other risky buttons, like discarding git changes, still need a click.
- **Tab moves between the file list and the address bar.** With folder suggestions showing, Tab still takes one.
- The About page no longer asks for a star on GitHub.

Several of these come from rustyfiles 0.8.6–1.0.2.

**Updating:** from 0.8.0 or newer, Settings → About → Install (or the dot on Settings, or the status bar's "rfiles 0.13.0 available"). From 0.7.0 or older, install by hand once as below.

## Install

| System | File | Command |
| --- | --- | --- |
| Debian 12+, Ubuntu 22.04+ | `rfiles_…_amd64.deb` / `_arm64.deb` | `sudo apt install ./rfiles_*.deb` |
| Fedora | `rfiles-….x86_64.rpm` / `.aarch64.rpm` | `sudo dnf install ./rfiles-*.rpm` |
| openSUSE | the same `.rpm` | `sudo zypper install ./rfiles-*.rpm` |
| Arch, CachyOS, Manjaro | `rfiles-git-…-x86_64.pkg.tar.zst` | `sudo pacman -U ./rfiles-git-*.pkg.tar.zst` |
| Any distribution | `rfiles-….x86_64.flatpak` / `.aarch64.flatpak` | `flatpak install --user ./rfiles-*.flatpak` |

Optional extras for previews and drives: poppler (PDFs), libavif / libheif tools (AVIF, HEIC), LibRaw (camera RAW), FFmpeg (older video formats), udisks2 (mounting drives), kio-fuse or gvfs (network locations), git (git status). The [README](https://github.com/benjaminfenech/rfiles#optional-extras) lists the package names for each distribution.

There is no Windows build. For Windows, use [upstream rustyfiles](https://github.com/gelenmedya/rustyfiles/releases).
