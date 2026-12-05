# Changelog

## [0.2.1] - 2026-12-05

- Resize the window from any edge or corner. The edges now show a resize cursor, and the
  scrollbar and title bar no longer block the drag.
- In a narrow window, columns that do not fit are cut off instead of pushing the scrollbar
  out of the window.

## [0.2.0] - 2026-12-05

- Tools → Start with System: turn starting in the tray at login on or off. On by default.

## [0.1.0] - 2026-12-05

First release.

- Indexes file and folder names on local ext4, NTFS, FAT, exFAT, Btrfs, XFS and F2FS drives,
  and searches as you type.
- Lives in the system tray; a global shortcut (default Ctrl+Alt+Space) shows and hides the
  window, which reopens empty, at its last position, on the current workspace.
- Configurable global shortcut (Tools → Global Shortcut…).
- Everything-style menus, file icons from the desktop icon theme, System/Light/Dark theme.
- Full text editing in the search box (selection, word jumps, clipboard, undo).
- Double-click a path to open its folder with the item selected.
- Sort by any column (click its header, again to reverse) and resize columns by dragging;
  both are remembered.
- Scrollbar beside the result list.
- Names in legacy encodings (not valid UTF-8) are shown as Latin-1 and can be searched.
- Own title bar with minimize, maximize/restore and close; the window reopens at its last
  position on the current workspace.
