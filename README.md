<img src="assets/icon.svg" width="64" height="64" alt="">

# blood-tree

Shows which files and folders use the space on a disk. There is a window (`blood-tree`) and a command line (`bt`), and both run on Windows, Linux and macOS.

- `core/` is the scanner, written in [Blood](https://blood-lang.org).
- `engine/` is a Rust library around it: search, duplicates, clean-up suggestions, WizTree CSV files, snapshots and file actions.
- `app/` is the window, drawn with [Rune](https://github.com/anomalyco/rune).
- `cli/` is `bt`. [cli/README.md](cli/README.md) lists the commands, the search terms and the JSON output.

Scanning only reads. The window can move an item to the recycle bin after asking, and `bt` never changes the files it looks at.

## Run it

You need [mise](https://mise.jdx.dev) and Rust. On Windows you also need the MSVC toolchain and LLVM (`clang` and `lld-link`).

```
mise trust
mise install     # fetches the pinned Blood compiler
mise run run     # the first build compiles Rune and takes several minutes
mise run bt C:\Users
mise run test
```

## How the scan works

Rust calls `bt_step` in a loop. Each call works for a short while on Blood's thread pool and returns the running totals, so cancelling means not calling again. When the tree is complete, `bt_view` lends Rust the memory it is in, without a copy.

A folder's children sit next to each other and always after the folder, so folder totals need one pass from back to front. Files with several hard links count once. Junctions and symlinks are listed but not followed.

| System | How folders are read |
| --- | --- |
| Windows, whole NTFS drive as administrator | the Master File Table, directly from the volume |
| Windows, everything else | one kernel call per block of names, relative to the open parent folder |
| Linux | `getdents64` and `statx` |
| macOS | `getattrlistbulk`, or `fstatat` where the volume does not support it |

`Node`, `Progress` and `View` have the same memory layout in `core/` and in `engine/src/scan.rs`. Change them together.

## Check the window without opening it

```powershell
$env:BLOOD_TREE_SCENE_ROOT = "C:\Program Files"
cargo run --release -p blood-tree -- --snap out.png --scene folders --settle
```

The scenes are `folders`, `files`, `types`, `duplicates`, `cleanup` and `changes`. The last one compares with the saved scan in `BLOOD_TREE_SCENE_SAVED`. `--script` replays input, and Rune's README lists every flag.

To time each frame of a real window, build with `--features profile` and set `RUNE_FRAME_LOG=frames.jsonl`.

## Limits

- Folders your account cannot open are marked "no access", and their contents are missing from the totals.
- On macOS, Blood supports Apple silicon only.
- Blood and Rune are both pre-release, so `mise.toml` and `app/Cargo.toml` pin exact versions.
