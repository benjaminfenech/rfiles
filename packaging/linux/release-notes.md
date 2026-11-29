Choose the default app for a file type, group headers in the grid, movable and scrollable columns, an Explorer-style List, and a draggable divider for split tabs.

## What's new since 0.13.0

- **Set the default app for a file type.** Properties → Opens with is a list of the apps for that type; picking one makes it the default everywhere (xdg-open, KDE, GNOME and other apps follow it). rfiles also notices a default changed elsewhere straight away, instead of after a restart.
- **Drag a column header to move the column** in the details view; the rows follow and the order is remembered.
- **Columns that don't fit scroll sideways** instead of disappearing: Name stays put, and Shift+wheel, a sideways touchpad swipe or the thin bar under the columns move the rest.
- **Group headers in the grid view** when grouping is on, with folding and arrow keys that cross the headers.
- **Collapse or expand all groups** with Ctrl+Shift+G (also in the right-click menu).
- **An Explorer-style List:** Layout → List → "Fill the List column by column" fills each column from the top and scrolls sideways.
- **Drag the divider between split panes**; a double click halves them again.
- A list with every group folded no longer says "This folder is empty".

Several of these come from rustyfiles 0.9.4–1.0.2.

**Updating:** from 0.8.0 or newer, Settings → About → Install (or the dot on Settings, or the status bar's "rfiles 0.14.0 available"). From 0.7.0 or older, install by hand once as below.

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
