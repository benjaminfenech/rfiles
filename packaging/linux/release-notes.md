Folders that open in place in the details view, and MP4s that always open in your default app.

## What's new since 0.14.0

- **Expandable folders:** in the details view an arrow before each folder opens it in place, under its row, as in Dolphin. Select, open, rename, drag, copy or delete what's inside without going into the folder, and open folders inside it too. Right opens the folder at the cursor, Left closes it or goes to the folder an item is in. Open folders update live. Layout → "Expandable folders" turns it off.
- **Files open in the app you chose.** Some MP4s (those tagged as M4V inside) opened in another player even with a different default set, because `xdg-open` saw them as another type. rfiles now opens files with the default app it shows in Properties.

**Updating:** from 0.8.0 or newer, Settings → About → Install (or the dot on Settings, or the status bar's "rfiles 0.14.1 available"). From 0.7.0 or older, install by hand once as below.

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
