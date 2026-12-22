# Role model and parity tracking

folnix is an independent, safe-Rust implementation that uses
[PCManFM](https://github.com/lxde/pcmanfm) as its **role model**: the
upstream file set of features and its user-visible behaviour are the
reference we track. This is a modelling relationship, not a copy —
no upstream (libfm/GObject) code is carried over; every feature is
reimplemented against documented freedesktop/GIO interfaces in safe
Rust. Where we deliberately diverge, this file says so.

This document is the parity ledger: what upstream has, what we have,
and what we intend to close next. Update it in the same commit as
any feature change that moves a row.

## Parity status

Status key: ✅ implemented · ◐ partial · ❌ missing

| Area | Upstream PCManFM | folnix | Notes |
|---|---|---|---|
| Tabs, history, location bar | ✅ | ✅ | Back/Forward/Up sensitivity tracks history |
| Views: icon, compact, detailed, thumbnail | ✅ | ✅ | Plus per-folder remembered view mode |
| Folder tree in sidebar | ✅ | ❌ | Sidebar is places/volumes/bookmarks only |
| Bookmarks (shared GTK file) | ✅ | ✅ | Reads/writes `~/.config/gtk-3.0/bookmarks` |
| Drag & drop (incl. between tabs) | ✅ | ✅ | Plus XDS direct-save (`XdndDirectSave0`) |
| Volume management | ✅ | ✅ | Mount/unmount/safely-remove, live updates |
| Volume automount preference | ✅ | ❌ | — |
| Trash | ✅ (via GVFS) | ◐ | Local + per-volume `.Trash-$uid`/`.Trash/$uid`; remote GVFS trash not handled |
| Remote filesystems | ✅ seamless `sftp://`, `dav(s)://`, `smb://`, … | ◐ | Connect mounts via GIO, then browses the local FUSE path; no seamless URI browsing |
| `computer://`, `trash://`, `applications://` places | ✅ | ◐ | `computer://` (File System + mounted volumes) and `trash://` built in; `applications://` not implemented |
| Desktop management | ✅ wallpaper + icons, per-workspace/monitor wallpapers | ◐ | Icons (sorted), wallpaper, context menu; no saved icon positions or per-monitor wallpapers |
| Thumbnails | ✅ local pictures, EXIF option | ◐ | Local pictures + HEIF/AVIF/TIFF converters; no thumbnail-cache-spec interop, EXIF handling left to the pixbuf loader |
| Search | ✅ advanced search | ◐ | Recursive name search; no content/date/size/type filters yet |
| File associations / Open With | ✅ | ✅ | Via GIO app info; terminal wrapping for TUI apps |
| Single-click to open | ✅ preference | ✅ | Preference, persisted |
| Custom actions (user context-menu commands) | ✅ | ❌ | — |
| Translations | ✅ gettext, many languages | ◐ | Dependency-free catalogs (id/de) for menus/toolbar; dialogs/preferences still English |
| Single instance | ✅ | ✅ | Unix-socket forwarding, `--new-win` |
| Twin/split pane | ✅ (in some builds) | ✅ | Dual pane via “Open in New Pane” context menus or the Dual Pane main-menu toggle, with “Copy/Move to Other Pane” for cross-pane transfers like drag-and-drop; close it from the second pane’s tab-bar × or the “Close Pane” menu entries; closing the last tab of either pane collapses to the remaining pane (second-pane tabs are promoted into the main pane), and the divider keeps its proportion across window resizes |
| Preferences storage | GSettings | config file | Deliberate divergence: `folnix/<profile>/folnix.conf`, unknown keys preserved |
| Archive compression/extraction | via external tools | ✅ built in | Deliberate extra: zip/7z/tar/rar with traversal, size, and ratio guards. The built-in 7z reader is intentionally narrow: unencrypted archives with single-coder Copy/LZMA/LZMA2 folders only — multi-coder chains and BCJ (x86/ARM), Delta and other filter coders are rejected with an error (safe failure), so some real-world archives (e.g. executables compressed with BCJ) cannot be extracted yet |
| Transfer cancellation | — | ✅ | Deliberate extra: Cancel button on the transfer card |

## Roadmap toward parity (priority order)

1. **Seamless GVFS browsing** — enumerate non-local URIs
   (`sftp://`, `smb://`, `davs://`, …) through GIO in the model
   layer instead of requiring a FUSE mount first. This also unlocks
   remote-trash behaviour. Biggest remaining gap.
2. **Custom actions** — `[custom_commands]` from the profile config
   appearing in context menus, with the usual `%f`/`%F`/`%d`
   expansions. Small surface, signature upstream feature.
3. **Desktop completeness** — saved icon positions and
   per-monitor wallpaper selection.
4. **Translation completeness** — migrate catalogs to gettext `.po`
   files and cover dialogs/preferences; grow beyond id/de via
   translator contributions.
5. **Search filters** — type/size/date filters and optional content
   search in the existing worker.
6. **Virtual places** — `computer://` and `trash://` are built in;
   `applications://` entries in the sidebar via GIO remain.
7. **Thumbnail cache interop** — freedesktop thumbnail cache spec
   (`~/.cache/thumbnails`) so other apps' thumbnails are reused.

Divergences we intend to keep are listed in the table (config-file
preferences, built-in archives, transfer cancellation): they are
visible deltas from the role model, recorded here so they stay
deliberate rather than accidental.
