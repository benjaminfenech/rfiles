# Theme folders

A theme folder can change rfiles' colours, the icons of files and folders, the interface font
and the text size. Pick one in Settings › Appearance › Theme folder; "Open the themes folder"
there shows where they live: `~/.config/rfiles/themes/` (or `$RFILES_CONFIG_DIR/themes/`).

```
themes/
  Nord/
    theme.toml
    fonts/
      JadeSans-Regular.ttf
      JadeSans-Bold.ttf
    icons/
      folder.svg
      file.svg
      pdf.png
      zip.svg
```

Every part is optional: a theme can be colours only, icons only, or just a font. After editing a
theme's files, use "Read the theme folder again" in Settings to see the change. A picture that
cannot be drawn (a broken SVG, say) is left out: those items keep rfiles' usual icon.

## Colours

Two tables in `theme.toml`, `[dark]` and `[light]`, for rfiles' dark and light look (one of them
is enough). Each key is one of the palette's colours, each value `#RRGGBB` or `#RRGGBBAA`. A colour
you leave out keeps rfiles' own.

```toml
[dark]
accent = "#88C0D0"
accent_text = "#2E3440"
window_bg = "#2E3440"
content_bg = "#3B4252CC"
sidebar_bg = "#2E3440"
text = "#ECEFF4"
text_secondary = "#D8DEE9"
selection = "#88C0D040"
selection_border = "#88C0D0"

[light]
accent = "#5E81AC"
```

The keys: `window_bg`, `titlebar_bg`, `sidebar_bg`, `content_bg`, `card_bg`, `tile_bg`,
`tile_hover`, `border`, `divider`, `text`, `text_secondary`, `text_tertiary`, `accent`, `accent_text`,
`hover`, `pressed`, `selection`, `selection_border`, `tab_active`, `danger`. An unknown key or a
colour that is not `#RRGGBB` is skipped and logged; the rest of the theme still applies.

The window backgrounds are partly see-through by default. To see a theme's backgrounds exactly as
written, choose Settings › Appearance › Background material › Solid.

A ready example: [`docs/themes/Solarized`](themes/Solarized/theme.toml) holds Solarized Dark and
Light. Copy the `Solarized` folder into the themes folder and pick it.

## Font and text size

Put either or both settings at the top of `theme.toml`, before `[dark]` or `[light]`. They apply
to both looks.

```toml
font = "Jade Sans"
text_percent = 112
```

`font` is the font's family name, not a file name. An installed family is used as it is. For a
family that is not installed, put its `.ttf` or `.otf` files directly in `fonts/` next to
`theme.toml`, with the weights you need (Regular and Bold, say). Only share fonts you are allowed
to redistribute.

rfiles reads those files in the background and loads the matching faces into its own process
only: they are not installed for the desktop and do not appear in the personal font picker. A
loaded family stays until rfiles quits, so restart it after replacing a font's files. Subfolders,
links, font collections (`.ttc`) and unreadable files are skipped; the scan stops after 256 entries,
64 MiB of font data or 32 matching faces.

`text_percent` is a whole number from 75 to 125: 100 is normal, 112 is "Large". It scales the
text of every rfiles window, menus included.

Each setting overrides yours on its own while the theme is chosen. One that is left out or
invalid, or a font that cannot be found, keeps your own setting (Settings › Appearance › Font and
Text size). Choose "None" as the theme folder to use your own settings again.

## Icons: `icons/`

Pictures in `.svg`, `.png` or `.ico`, named for what they stand for:

- `folder`: every folder;
- an extension (`pdf`, `zip`, `mp4` ...): files of that type;
- `file`: every other file.

When a name has more than one picture, `.svg` wins, then `.png`. A launcher's own icon (a
`.desktop` file's) stays, unless the theme has a picture for exactly its extension
(`desktop.svg`). Pictures and videos keep their previews. Icon packs such as Papirus are SVG
files, so you can copy them in and rename them this way.

## Differences from rustyfiles

Theme folders come from upstream rustyfiles, so a rustyfiles theme folder works here. Its Add-ons
store and the ZIP theme bundles it installs (with an `[appearance]` table, a background picture
and a preview) are not part of rfiles. To use such a bundle, unpack its ZIP into a folder of its
own under `themes/`. rfiles ignores the parts it does not read, and logs the colour key
`bar_bg`, which rfiles has no colour for.
