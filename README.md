<p align="center">
  <img src="assets/tree.png" alt="A red tree" width="160">
</p>

<h1 align="center">blood-tree</h1>

<p align="center">See which files and folders use your disk, or find them by name on Windows.</p>

<p align="center">
  <a href="https://github.com/Aquitano/blood-tree/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Aquitano/blood-tree/ci.yml?style=flat-square&label=CI" alt="CI"></a>
  <a href="https://github.com/Aquitano/blood-tree/releases/latest"><img src="https://img.shields.io/github/v/release/Aquitano/blood-tree?style=flat-square" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/Aquitano/blood-tree?style=flat-square" alt="Apache-2.0 license"></a>
</p>

---

`blood-tree` finds the files and folders using the most space on a drive. The
window is for exploring a scan. `bt` gives agents, scripts and people the same
information from a terminal.

<p align="center">
  <img src="assets/readme-screenshot.png" alt="blood-tree showing a folder list beside a treemap" width="100%">
</p>

## Get started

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

## Two interfaces

### GUI for humans

The window combines a file list with a treemap. Click or use the keyboard to
select items, double-click to open a folder, and press Delete to move selected
items to the recycle bin after confirmation. Scanning itself only reads.

### Search every file as you type (Windows)

The window finds files and folders by name across all built-in NTFS drives, like
voidtools Everything, and understands its search syntax. It skips the folders
you leave out in Everything.

The first index reads drives as administrator in seconds, after Windows asks.
Without those rights, it took 40 to 60 seconds for 4.5 million items on one SSD
PC. Other PCs may take longer. Later it follows Windows' change journal without
administrator rights. If too many changes happened while blood-tree was closed,
it re-reads the drives in the background without asking. The old list stays
searchable. F5 starts that rescan too. New, renamed and deleted files appear in
under a second.

Closing the window keeps blood-tree in the tray. The `...` menu has
`Start with Windows` and `Keys that open the search`, both off at first.

Right-click opens Explorer's menu with blood-tree's items on top. Different
folders get a shorter menu. Above 500 selected items, only blood-tree's items
show. Drag files and folders to Explorer or other programs. Same-drive drops
move them.

On that PC, the tray used about 190 MB, or 240 MB after Explorer-menu extensions
loaded. Searches took 1 to 10 ms. The list shows the first 10,000 matches and
counts all. FTP and HTTP servers, photo tags and music tags are not included.

### CLI for agents and humans

`bt` prints useful text by default and structured JSON with `--json`.

```sh
bt top C:\Users --limit 10
bt find "kind:video larger:1g" C:\Users --json
bt snapshot C:\ -o c.btsnap
bt clean --from c.btsnap --json
```

It also supports folder trees, file types, duplicates, clean-up suggestions,
snapshots, CSV import and export, and drive volumes. The complete command and
JSON reference is in [cli/README.md](cli/README.md).

## How it works

- `core/` scans the filesystem in [Blood](https://blood-lang.org).
- `engine/` builds reports for the app and CLI, including search, duplicates,
  snapshots, exports and file actions.
- `app/` is the Rune window.
- `cli/` contains `bt`.

Folders your account cannot open are marked as inaccessible. Junctions and
symlinks are listed without being followed. On Windows, a full NTFS scan can
restart as administrator when that makes the scan faster.

## Releases

CI checks the Blood scanner, Rust tests and a smoke scan on Windows, Ubuntu and
Apple silicon macOS. `mise run lint` and `mise run test` run the same checks
locally. Push a tag such as `v0.1.0` to build
archives for all three platforms and attach them to a GitHub release.
Each archive includes a matching `.sha256` file.

```sh
git tag -a v0.1.0 -m "Release v0.1.0"
git push origin v0.1.0
```

The release workflow is tag-driven and does not publish a package to a registry.

## License

Licensed under [Apache-2.0](LICENSE).
