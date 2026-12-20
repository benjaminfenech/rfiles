A converter in the right-click menu, a Photos view, pane comparison, Total Commander keys, vertical tabs, a duplicate finder and screen reader support.

## What's new since 0.15.0

- **Convert.** Right-click pictures, documents, tables or audio and pick **Convert**: pictures to JPEG, PNG, WebP, AVIF, JPEG XL, TIFF, BMP, GIF, ICO, QOI or PDF; text and documents to TXT, Markdown, HTML, PDF or DOCX (and DOCX, EPUB and ODT to text); PDF pages to PNG or JPEG; tables between CSV, TSV, XLSX, ODS, JSON, HTML and Markdown; audio to MP3, FLAC or WAV. Shift+click a format for its options. Archives convert between zip, 7z and tar.zst, and no file is ever replaced.
- **Photos view** (Ctrl+Shift+6). Pictures and videos sit in rows at their own shapes, none cropped, under a header for each month.
- **Compare.** Shift+F2 compares the two panes of a split tab, subfolders and contents too if you like, and **Select what's different** picks what to copy across. Space with two files selected shows them side by side with the changes marked. The preview pane can compare two files too (a switch in Settings).
- **Disk usage** has a **Duplicates** tab. It ticks the extra copies of each file, keeps the newest, and moves the ticked ones to the Trash after checking that nothing changed since the search.
- **Quick jump** (Ctrl+G) goes to open, pinned and recent folders, or any folder or file in the index as you type.
- **Tabs** can stand in a column at the left, which can be widened or collapsed to icons.
- **Sidebar.** **Folder groups** under names of your own, below the pins.
- **Keyboard.** Total Commander keys in the file list (F5 copy, F6 move, F7 new folder, F8 delete, Insert, Space and * to mark), with an optional question first. Tab can go round the tab bar, the sidebar and the panes.
- **Details view** sorts by up to four columns with Shift+click on the headers.
- **Drag and drop.** Holding files over a folder for a moment opens it (spring-loaded folders).
- **Status bar** can show the total length of the selected videos and audio.
- **Sound.** A copy or move that took longer than 10 seconds can play a sound when it finishes.
- **Screen readers.** Orca can read the file list, tabs, sidebar and toolbar.
- **Columns view.** Clicks and keys work as in the macOS app, every column has a right-click menu, columns can be widened, and they can start at the current folder.

Vertical tabs, folder groups, Total Commander keys, Tab round the window, spring-loaded folders, the media duration, the finish sound and comparing in the preview pane are off by default: turn them on in Settings.

**Updating:** from 0.8.0 or newer, Settings → About → Install (or the dot on Settings, or the status bar's "rfiles 0.16.0 available"). From 0.7.0 or older, install by hand once as below.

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
