<p align="center">
  <img src="assets/tree.png" alt="A red tree" width="160">
</p>

<h1 align="center">blood-tree</h1>

<p align="center">Find what is using your disk, or search for a file by name.</p>

<p align="center">
  <a href="https://github.com/Aquitano/blood-tree/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Aquitano/blood-tree/ci.yml?style=flat-square&label=CI" alt="CI"></a>
  <a href="https://github.com/Aquitano/blood-tree/releases/latest"><img src="https://img.shields.io/github/v/release/Aquitano/blood-tree?style=flat-square" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/Aquitano/blood-tree?style=flat-square" alt="Apache-2.0 license"></a>
</p>

---

`blood-tree` scans a folder or drive and shows which files and folders use the
space. The window gives you a list and a treemap. `bt` gives the same scan to a
terminal, script or agent. Live search finds any file on your drives by name. On
Windows it follows file changes, and on Linux and macOS it is part of `bt`.

<p align="center">
  <img src="assets/readme-screenshot.png" alt="blood-tree showing a folder list beside a treemap" width="100%">
</p>

## Download

Get the archive for Windows, Linux or macOS from the
[latest release](https://github.com/Aquitano/blood-tree/releases/latest) and
unpack it. It holds the window, `blood-tree`, and the command line tool, `bt`.

## Build it yourself

You need [mise](https://mise.jdx.dev) and Rust. On Windows, install the MSVC
toolchain and LLVM (`clang` and `lld-link`) too.

```sh
mise trust
mise install
mise run app                 # open the window
mise run bt C:\Users         # use the CLI
mise run test
```

The first window build takes a few minutes because it compiles Rune. On Ubuntu,
install the native libraries first.

```sh
sudo apt install git build-essential clang lld
sudo apt install libxkbcommon0 libxkbcommon-x11-0 libwayland-client0 \
  libvulkan1 mesa-vulkan-drivers xdg-desktop-portal
```

The desktop file dialogs also need an `xdg-desktop-portal` backend for your
desktop environment.

## Use the window

Choose a drive or folder. The window shows a file list beside a treemap. Click
or use the keyboard to select items. Double-click a folder to open it. `Delete`
moves the selected items to the Recycle Bin after confirmation. Scanning only
reads the disk.

### Search files as you type on Windows

The search page finds files and folders by name across all built-in drives
except FAT32 ones, because Google Drive looks like one. It uses the same search syntax as [Everything](https://www.voidtools.com/) and
skips the folders excluded in Everything.

blood-tree reads your drives once and then follows every change. You choose how
it does the first read. As administrator it takes seconds. Without those rights
it takes about a minute. After that, blood-tree needs no administrator rights,
and new, renamed and deleted files appear in under a second.

Right-click a result to open Explorer's menu, or drag it to Explorer or another
program. As in Explorer, a drop on the same drive moves the file.

Closing the window keeps blood-tree in the tray, so the index stays up to date.
The `...` menu has `Start with Windows` and `Keys that open the search`. Both
are off at first.

On a PC with 4.5 million files and folders:

| | |
| --- | --- |
| A search | 1 to 10 ms |
| First read without administrator rights | 40 to 60 seconds |
| Memory in the tray | 190 MB, or 240 MB once Explorer's menu has opened |

Good to know:

- If too much changed while blood-tree was not running, it reads the drives again
  in the background. You can keep searching the old index. `F5` starts the same
  read.
- blood-tree looks for new built-in drives at each start and when you press
  `F5`. To add one, it reads all drives again in the background. While a drive
  from the index is not connected, only `F5` does this, because it drops that
  drive. To keep a drive out, list it in `Folders to skip...` in the `...` menu,
  such as `T:\`.
- Windows reports the new size of a file once every program has closed it, so a
  log that is still open can show an older size.
- Drives that are not NTFS, such as a Dev Drive, are read again at each start and
  now and then while the search is open. A file deleted while a program had it
  open can stay in the list until then: about 10 seconds, or longer on a drive
  that takes more than half a second to read.
- The list shows the first 10,000 matches and counts all of them.
- Items from different folders get a shorter Explorer menu. Above 500 items, only
  blood-tree's own entries show.
- FTP and HTTP servers, photo tags and music tags from Everything are missing.

## Use `bt`

`bt` prints readable text by default. Add `--json` for structured output.

```sh
bt top C:\Users --limit 10
bt find "kind:video larger:1g" C:\Users --json
bt snapshot C:\ -o c.btsnap
bt clean --from c.btsnap --json
```

The CLI also supports folder trees, file types, duplicate files, clean-up
suggestions, snapshots, CSV import and export, and drive volumes. See the
[complete `bt` reference](cli/README.md) for commands, search syntax and JSON
fields.

## How it works

- `core/` scans the filesystem in [Blood](https://blood-lang.org).
- `engine/` builds reports for the window and CLI, including search, duplicates,
  snapshots, exports and file actions.
- `app/` is the Rune window.
- `cli/` contains `bt`.

Folders your account cannot open are marked as inaccessible. Junctions and
symlinks are listed without being followed. On Windows, a full NTFS scan can
restart as administrator when that makes the scan faster.

## Releases

CI checks the Blood scanner, Rust tests and a smoke scan on Windows, Ubuntu and
Apple silicon macOS. `mise run lint` and `mise run test` run the same checks
locally. Push a tag such as `v0.1.0` to build archives for all three platforms
and attach them to a GitHub release. Each archive includes a matching `.sha256`
file.

```sh
git tag -a v0.1.0 -m "Release v0.1.0"
git push origin v0.1.0
```

The release workflow is tag-driven and does not publish a package to a registry.

## License

Licensed under [Apache-2.0](LICENSE).