<img src="assets/icon.svg" width="64" height="64" alt="">

# blood-tree

Shows which files and folders use the space on a disk. There is a window (`blood-tree`) and a command line (`bt`).

| System | State |
| --- | --- |
| Windows | the window and `bt` are tested |
| Linux | tested on Ubuntu 24.04 in a container: `bt`, and the window on X11 and Wayland with software drawing. Not tried on a real desktop or graphics card |
| macOS | the code is written, but has never been run |

- `core/` is the scanner, written in [Blood](https://blood-lang.org).
- `engine/` is a Rust library around it: search, duplicates, clean-up suggestions, WizTree CSV files, snapshots and file actions.
- `app/` is the window, drawn with [Rune](https://github.com/anomalyco/rune).
- `cli/` is `bt`. [cli/README.md](cli/README.md) lists the commands, the search terms and the JSON output.

Scanning only reads. The window can move items to the recycle bin after asking, and `bt` never changes the files it looks at.

## Run it

You need [mise](https://mise.jdx.dev) and Rust. On Windows you also need the MSVC toolchain and LLVM (`clang` and `lld-link`).

```
mise trust
mise install     # fetches the pinned Blood compiler
mise run run     # the first build compiles Rune and takes several minutes
mise run bt C:\Users
mise run test
```

On Ubuntu 24.04, `bt` needs the first line to build. The window needs the second line to run, but not to build:

```
sudo apt install git build-essential clang lld
sudo apt install libxkbcommon0 libxkbcommon-x11-0 libwayland-client0 libvulkan1 mesa-vulkan-drivers xdg-desktop-portal
```

The dialogs for choosing a folder and saving a file come from the desktop through `xdg-desktop-portal`, which also needs the backend for your desktop, for example `xdg-desktop-portal-gnome`.

## Use the window

The lists work like Explorer. The map and the status line show what is selected in the open list, and every action takes the whole selection.

| Input | In a list | In the map |
| --- | --- | --- |
| Click | selects | selects, and shows the item in the list |
| Ctrl+click | adds or removes one | adds or removes one |
| Shift+click, Shift+arrows | selects a range | Shift+click works like Ctrl+click |
| Double-click | opens the file or folder | shows only that folder, and never opens anything |
| Right-click | menu for the selection | menu for the selection |

| Key | What it does |
| --- | --- |
| Enter | opens what is selected |
| Delete | asks, then moves what is selected to the recycle bin |
| Ctrl+C, Ctrl+E, Alt+Enter | copies the paths, shows the items in Explorer or the file manager, shows the properties (not on Linux) |
| Ctrl+A | selects the contents of the current folder, or all listed files |
| Left, Right | closes and opens a folder in the list |
| Letters | jump to a name |
| Backspace or `-` | goes one folder up in the map |
| `+` | shows only the selected folder in the map |
| Alt+Left, Alt+Right, mouse back and forward | go through the folders the map has shown |
| Ctrl+F, Esc | goes to the search, clears it |
| Ctrl+1 to Ctrl+5, F5 | open a tab, scan again |
| F1 | lists the keys in the window |

The menu above the map changes what the colours mean, and can show the free space of a whole drive beside its files.

Only an administrator may read the file table of most NTFS drives, so the window offers to restart as administrator for a fast scan. From such a window, files, folders and terminals open through the desktop and get the user's normal rights. Windows does not let you drop a folder from Explorer onto it.

## Settings

The "..." menu holds the theme and whether to scan drives as administrator. The window also remembers its place, the divider, the colours and the sort order. All of it is in `blood-tree/settings.json` in the system's folder for settings, which is `%APPDATA%` on Windows. Delete the file to start over.

## How the scan works

Rust calls `bt_step` in a loop. Each call works for a short while on Blood's thread pool and returns the running totals, so cancelling means not calling again. When the tree is complete, `bt_view` lends Rust the memory it is in, without a copy.

A folder's children sit next to each other and always after the folder, so folder totals need one pass from back to front. Files with several hard links count once. Junctions and symlinks are listed but not followed.

Windows notes for every folder when it was last read, and writes that to the disk. A scan of a full drive caused gigabytes of such writes, so the scanner turns the note off for each folder it opens. That needs the right to change the folder, so folders of the system still get it.

| System | How folders are read |
| --- | --- |
| Windows, whole NTFS drive that may be read directly (some external drives, others as administrator) | the Master File Table |
| Windows, everything else | one kernel call per block of names, relative to the open parent folder |
| Linux | `getdents64` and `statx` |
| macOS | `getattrlistbulk`, or `fstatat` where the volume does not support it |

`Node`, `Progress` and `View` have the same memory layout in `core/` and in `engine/src/scan.rs`. Change them together.

## Check the window without opening it

```powershell
$env:BLOOD_TREE_SCENE_ROOT = "C:\Program Files"
cargo run --release -p blood-tree -- --snap out.png --scene folders --settle
```

The scenes are `speed`, `declined`, `folders`, `files`, `types`, `duplicates`, `cleanup` and `changes`. The last one compares with the saved scan in `BLOOD_TREE_SCENE_SAVED`. `--script` replays input, and Rune's README lists every flag. With any of these flags the window leaves your settings alone. `BLOOD_TREE_SETTINGS` names another settings file.

To time each frame of a real window, build with `--features profile` and set `RUNE_FRAME_LOG=frames.jsonl`.

## Before a release

Run `cargo test --release -p blood-tree-engine -- --ignored` as administrator. It checks that a program opened from an elevated process starts without administrator rights.

Run `tools/measure-scan.ps1` in PowerShell 7, once in a normal terminal and once as administrator. It times a scan of `C:` and fails when other programs had to wait more than 250 ms for a small write. Tests cannot find that: they scan small folders, and an external drive that nothing writes to hides it.

Then `tools/package.ps1` builds `target\blood-tree-windows-x64.zip`, with everything the programs need.

## Limits

- Folders your account cannot open are marked "no access", and their contents are missing from the totals.
- On macOS, Blood supports Apple silicon only.
- Blood and Rune are both pre-release, so `mise.toml` and `app/Cargo.toml` pin exact versions.
