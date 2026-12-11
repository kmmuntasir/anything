# Changelog

## [0.4.2] - 2026-12-12

- Arch Linux: the `anything-bin` package on the AUR (`yay -S anything-bin`). It
  repackages the release `.deb`, and each release updates it.

## [0.4.1] - 2026-12-12

- The .deb now depends on `polkitd | policykit-1`. The polkit package was
  renamed from `policykit-1` to `polkitd`, and on newer Ubuntu and Debian
  releases `policykit-1` no longer exists, so installing failed with
  "Unsatisfied dependencies" even though polkit was already installed.

## [0.4.0] - 2026-12-12

- Live index updates: a small root helper (installed by the .deb, started through polkit
  with one administrator password per login session) watches the file systems with
  fanotify, and the index follows file changes as they happen. The first run asks before
  the helper may start; Tools → Settings… turns it on or off. Without it, the index is
  rebuilt every 10 minutes, when the window opens, and on F5.
- Excluded folders: hide a folder and everything under it from search — from Settings… or
  with Exclude Folder on a row's context menu. Excluded rows disappear at once, without a
  rescan; the next rebuild leaves them out of the index for good.
- Network shares: mounted SMB/CIFS, NFS, 9p and sshfs shares are indexed like local drives.
  Tools → Settings… → Network Folders mounts an `smb://`, `ftp://` or `sftp://` address
  through the desktop — the credential prompt is the desktop's, Anything never sees it —
  and indexes the share; shares mounted by the system are listed automatically.
- Tools → Settings…: Live Updates, Excluded Folders and Network Folders in one dialog.
- A rescan stuck on an unresponsive network mount is abandoned after 15 minutes instead of
  blocking every future rescan.

## [0.3.0] - 2026-12-09

- Everything-style search syntax: quoted phrases (`"foo bar"`), exclusion (`-draft`), whole-name
  wildcards (`*.rs`, `?ook`), an `ext:` filter (`ext:mp3|ogg`) and a `parent:` filter
  (`parent:Documents/ report` finds everything under Documents). A term with `/` still matches
  the full path, so `/home/you/folderA/ notes` works too. In-app help: Help → Search Syntax.
- Fixed case-insensitive path searches losing the mount point at the start of the path, so an
  absolute path like `/home/...` can now be searched without Match Case.
- Right-click a result for a context menu: Open, Open Containing Folder, Copy Name,
  Copy Full Path. For folders, Open opens them in the file manager.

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
