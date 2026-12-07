Install shows its progress right away, and changing only the letter case of a name now works on SMB shares.

## What's new since 0.14.2

- **Install shows progress at once.** Pressing Install in Settings → About now shows "Downloading… 0%" and a progress bar straight away, instead of seeming to do nothing for a few seconds first.
- **Case-only renames on SMB shares.** Renaming `Foo.txt` to `foo.txt` (or using Change case) on an SMB share or another case-insensitive mount no longer fails with "file already exists", and the folder no longer shows both spellings until you refresh. Each rename is checked against the share's own listing; if the new name didn't take, the file keeps its old name and you get an error.

**Updating:** from 0.8.0 or newer, Settings → About → Install (or the dot on Settings, or the status bar's "rfiles 0.14.3 available"). From 0.7.0 or older, install by hand once as below.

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
