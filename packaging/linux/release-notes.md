More ways to rename: lowercase, kebab-case, snake_case and more from the right-click menu, a safer rename box, and columns that fit their contents with a double click.

## What's new since 0.14.1

- **More letter cases.** Bulk rename → Letter case adds Sentence case, kebab-case, snake_case, camelCase and PascalCase to lowercase, UPPERCASE and Title Case. Right-click → **Change case** applies any of them at once, to one file or many. The extension is kept, and names that would clash are left alone and listed.
- **The rename box keeps its keys.** At either end of the name, the arrows, Backspace and Delete no longer reach the folder. Before, they could select another file, go back a folder, or delete the file being renamed. Ctrl+C, V and Z with nothing selected in the box no longer act on your files either.
- **Double-click a column's divider** in the details view to fit the column to its widest entry or its title.

**Updating:** from 0.8.0 or newer, Settings → About → Install (or the dot on Settings, or the status bar's "rfiles 0.14.2 available"). From 0.7.0 or older, install by hand once as below.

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
