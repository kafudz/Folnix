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
| `computer://`, `trash://`, `applications://` places | ✅ | ✅ | All built in; `applications://` is a flat list (no category folders) |
| Desktop management | ✅ wallpaper + icons, per-workspace/monitor wallpapers | ◐ | Icons (sorted), wallpaper, context menu; no saved icon positions or per-monitor wallpapers |
| Thumbnails | ✅ local pictures, EXIF option | ◐ | Local pictures + HEIF/AVIF/TIFF converters; no thumbnail-cache-spec interop, EXIF handling left to the pixbuf loader |
| Search | ✅ advanced search | ◐ | Recursive name search; no content/date/size/type filters yet |
| File associations / Open With | ✅ | ✅ | Via GIO app info; terminal wrapping for TUI apps |
| Single-click to open | ✅ preference | ✅ | Preference, persisted |
| Custom actions (user context-menu commands) | ✅ | ◐ | DES-EMA `.desktop` subset: MimeTypes, Basenames, SelectionCount; no submenus |
| Translations | ✅ gettext, many languages | ◐ | One dependency-free table (id/de/es/fr/pt/ja) for menus, dialogs, Properties and Preferences; many status messages still English |
| Single instance | ✅ | ✅ | Unix-socket forwarding, `--new-win` |
| Twin/split pane | ✅ (in some builds) | ✅ | Dual pane via “Open in New Pane” context menus or the Dual Pane main-menu toggle, with “Copy/Move to Other Pane” for cross-pane transfers like drag-and-drop; close it from the second pane’s tab-bar × or the “Close Pane” menu entries; closing the last tab of either pane collapses to the remaining pane (second-pane tabs are promoted into the main pane), and the divider keeps its proportion across window resizes |
| Preferences storage | GSettings | config file | Deliberate divergence: `folnix/<profile>/folnix.conf`, unknown keys preserved |
| Archive compression/extraction | via external tools | ✅ built in | Deliberate extra: zip/7z/tar/rar with traversal, size, and ratio guards. The built-in 7z reader handles Copy/LZMA/LZMA2/Deflate/BZip2/PPMd/Zstandard, coder chains with Delta, BCJ (all architectures incl. RISC-V) and BCJ2, and AES-256 (data and headers) for extraction. No encrypted creation; other coders are rejected with an error |
| Transfer cancellation | — | ✅ | Deliberate extra: Cancel button on the transfer card |

## Roadmap toward parity (priority order)

1. **Seamless GVFS browsing** — enumerate non-local URIs
   (`sftp://`, `smb://`, `davs://`, …) through GIO in the model
   layer instead of requiring a FUSE mount first. This also unlocks
   remote-trash behaviour. Biggest remaining gap.
2. **Custom actions** — basic `.desktop` actions are built in; submenus,
   icons and the remaining conditions remain.
3. **Desktop completeness** — saved icon positions and
   per-monitor wallpaper selection.
4. **Translation completeness** — migrate catalogs to gettext `.po`
   files and cover dialogs/preferences; grow beyond id/de via
   translator contributions.
5. **Search filters** — type/size/date filters and optional content
   search in the existing worker.
6. **Virtual places** — `computer://`, `trash://` and `applications://`
   are built in; grouping applications by category remains.
7. **Thumbnail cache interop** — freedesktop thumbnail cache spec
   (`~/.cache/thumbnails`) so other apps' thumbnails are reused.

Divergences we intend to keep are listed in the table (config-file
preferences, built-in archives, transfer cancellation): they are
visible deltas from the role model, recorded here so they stay
deliberate rather than accidental.
