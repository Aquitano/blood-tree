# bt

`bt` scans a folder or drive and reports which files and folders use its space.
It never deletes or changes the files it reads. Use `--json` when a script needs
structured output.

## Commands

```text
bt [PATH]                     show what uses the space, largest first
bt top [PATH]                 list the largest files
bt tree [PATH] --depth 3      show nested folders
bt find "QUERY" [PATH]        search a scan by name, size or date
bt search "QUERY"             search the live Windows index
bt index [DRIVE ...]          build or show the live Windows index
bt types [PATH]               show space by file type
bt dupes [PATH]               find duplicate files
bt clean [PATH]               suggest files that may be removable
bt export [PATH] -o all.csv   write WizTree CSV, or JSON with --json
bt import all.csv             create a snapshot from a CSV
bt snapshot [PATH]            save a scan
bt diff OLD NEW               show changes between two scans
bt volumes                    list disks and free space
```

`PATH` defaults to the current folder. `bt diff` accepts a snapshot, a WizTree
CSV or a folder for each side. `bt import` and `bt export` use WizTree's CSV
format.

### Common options

These options are global. They apply where the command uses them.

| Option | Meaning |
| --- | --- |
| `--from FILE` | Read a snapshot or CSV instead of scanning. `PATH` then selects a folder inside it. |
| `--exclude FOLDER` | Skip this folder. Repeat the option to skip more folders. |
| `--threads N` | Number of scan threads. `0` chooses a value for the disk. |
| `-n N`, `--limit N` | Maximum entries to print. The default is 20. `0` prints all entries. |
| `--bytes` | Print exact byte counts instead of KB, MB and GB. |
| `--json` | Print the JSON described below. |

`bt snapshot`, `bt import` and `bt export -o` refuse to replace an existing file
unless you add `--force`.

### Command options

- `bt tree --depth N` sets the number of folder levels. The default is 2.
- `bt dupes --by content|name|name-date` chooses content, name and size, or
  name, size and date. The default is `content`.
- `bt dupes --min-size SIZE` skips smaller files. The default is `1m`.
- `bt export --csv` selects CSV output explicitly. `-o FILE` writes to a file.
  `--force` allows an existing output file to be replaced.
- `bt import CSV -o FILE` and `bt snapshot PATH -o FILE` choose the output
  file. `--force` allows replacement.
- `bt search QUERY --sort name|path|size|modified|extension` chooses the sort
  column. Add `--descending` for reverse order.
- `bt index [DRIVE ...]` chooses the drives. `--without FOLDER` skips folders
  by name or path. `--no-admin` reads folders one by one without administrator
  rights. `--status` only shows the state of the index.
Exit codes are 0 for success, 1 for a failed operation, and 2 for wrong usage
or a search mistake. Finding no matches is not a failure.

## Scan once, ask many questions

Save one scan, then use it with commands that accept `--from`.

```text
bt snapshot C:\ -o c.btsnap
bt clean --from c.btsnap --json
bt find "kind:video larger:1g older:1y" --from c.btsnap --json
```

## Search syntax

A space means `and`, `|` means `or`, and `!` means `not`. Searches ignore case.
The letter `u` also matches `ü`.

| Term | Finds |
| --- | --- |
| `report` | names that contain `report` |
| `*.mp4`, `da*`, `a?c` | whole names with wildcards |
| `*.` | names without an extension |
| `"two words"`, `"=0"` | the quoted text, without treating it as a filter |
| `projects\old`, `C:\Users\*\cache` | paths, because they contain a separator |
| `>=500m`, `=0`, `a>100k` | size, or allocated disk space when `a` comes first |
| `<2026/01/01`, `>=today-7`, `>now-2h` | date modified. A bare number after `now` means minutes |
| `=13:00`, `<=3am` | time of day modified |
| `namelen>100`, `pathlen>250` | name or path length |
| `=file`, `=folder` | files only, or folders only |
| `/^img_\d+` | a regular expression. On Linux and macOS it starts with `\` |

These `key:value` terms do not need shell quoting when they contain no spaces.

| Term | Finds |
| --- | --- |
| `kind:video` | `video`, `images`, `audio`, `archives`, `documents`, `code`, `programs`, `data` or `other` |
| `ext:mp4,mkv` | files with one of these extensions |
| `in:downloads`, `in:C:\Users` | everything below a folder with that exact name or path |
| `larger:1g`, `smaller:10k` | size, including the limit |
| `older:1y`, `newer:7d` | age in `h`, `d`, `w`, `m` or `y`, or a date |
| `type:file`, `type:folder` | files only, or folders only |
| `empty:folder`, `empty:file` | empty folders, or zero-byte files |
| `name:`, `path:`, `regex:` | the same tests written with an explicit field name |

Write paths in a search the way the system `bt` runs on writes them. When you
open a scan from Windows on Linux, search for `in:C:/Users`.

A folder's size includes everything inside it. A regular expression checks the
path when the expression contains a separator, written as `\\`. WizTree uses
the path for any backslash, so `/^a.*\.pl$` finds nothing there and works in
`bt`.

## Live search

Build the live index once with `bt index`.

The default build uses all built-in drives except FAT32 ones. Name drives to use
only those, such as `bt index C: G:`, or folders such as `/home` on Linux and
macOS. `bt index --status` shows the state of the index.

On Windows, the blood-tree window adds new built-in drives to the index. The
drives that you do not name go into its `Folders to skip...`, so it leaves them
out.

On Windows, `--no-admin` reads folders one by one without asking for
administrator rights. It takes a minute or more instead of seconds.

On Windows, `bt search` asks a running blood-tree window first. Without a running
window, it reads the saved index and catches it up once. If no saved index
exists, run `bt index`.

On Linux and macOS the first `bt search` builds the index itself. Nothing runs in
the background. Instead, every search asks all listed folders for their date and
reads the changed ones again, so it finds every file by its current name. Drives
that were connected after the index was built need a new `bt index`.

A file that is written in place does not change the date of its folder. A search
by name or path still shows the size and date the files have now. A search or an
order that depends on sizes, dates or attributes uses those of the last time the
whole disk was read. It reads the disk again when that is over a minute ago, or
longer if the disk is slow to read. The size of a folder can always be that old.

```text
bt search "ext:rs" --sort path --descending
```

Use `--sort name|path|size|modified|extension` to choose the order. Add
`--descending` for reverse order.

The live index supports the scan terms above and these additional terms.

| Term | `bt search` | `bt find` |
| --- | --- | --- |
| `parent:PATH`, `infolder:PATH` | Items directly inside `PATH` | Not supported |
| `child:NAME` | Folders with a direct child named `NAME` | Not supported |
| `childcount:N`, `childfilecount:N`, `childfoldercount:N` | Folders with that many direct children | Not supported |
| `dupe:`, `namedupe:` | Items whose name is shared by another item | Not supported |
| `sizedupe:` | Files whose size is shared by another file | Not supported |
| `a>SIZE`, `a<SIZE`, `a=SIZE` | Not supported. Use `size:` | Compares allocated disk space |
| `*` in a path | Matches within one folder. Use `**` to cross folders | `*` can cross folders |

`bt search --json` returns `query`, `total`, `items` and `drives`. Each item
has `path`, `type`, `size`, `modified` and `flags`. Each drive has `drive` and
`state`. A drive state is `live`, `away` or `outdated`.

`bt index --json` and `bt index --status --json` return `items` and `drives`.
Here `items` is the number of indexed items.

## JSON output

Sizes are bytes. `allocated` is the space used on disk. Times are RFC 3339 in
UTC. New fields may be added. Existing fields keep their meaning.

An item is a file, folder or link.

```json
{"path": "C:\\data\\a.mp4", "type": "file", "size": 200000, "allocated": 200704,
 "modified": "2026-12-24T11:12:33Z", "files": 1, "folders": 0, "flags": ["archive"]}
```

`type` is `file`, `folder` or `link`. `modified` is `null` when it is unknown.
`flags` can contain `hard-link`, `unreadable`, `read-only`, `hidden`, `system`,
`archive`, `compressed`, `encrypted`, `sparse` and `cloud`. A `hard-link` is a
second name for a file that is already counted, so its `allocated` value is not
part of a total.

A scan describes what was read.

```json
{"root": "C:\\", "size": 0, "allocated": 0, "files": 0, "folders": 0, "unreadable": 0}
```

| Command | Fields |
| --- | --- |
| `bt` | `scan`, `children` (items with `share` of the folder from 0 to 1), `children_omitted`, `types` |
| `bt top` | `scan`, `total`, `items` |
| `bt tree` | `scan`, `tree` (an item with `share`, `children` and the number `omitted`) |
| `bt find` | `scan`, `query`, `total`, `allocated`, `items`. `allocated` counts nested matches once |
| `bt types` | `scan`, `total`, `types` (`extension`, `kind`, `allocated`, `files`) |
| `bt dupes` | `scan`, `by`, `min_size`, `total`, `wasted`, `groups` (`size`, `wasted`, `paths`) |
| `bt clean` | `scan`, `suggestions` (`title`, `detail`, `safety`, `allocated`, `total`, `paths`, `keep`) |
| `bt diff` | `before` and `after` (`root`, `saved`, `allocated`), `change`, `total`, `changes` (`path`, `type`, `kind`, `before`, `after`, `change`) |
| `bt volumes` | `volumes` (`root`, `label`, `file_system`, `kind`, `total`, `free`) |
| `bt snapshot`, `bt import` | `scan`, `saved` |
| `bt export` | `root`, `items` (one item per line, always all items) |

`total` counts every match, even when `--limit` cuts the list. In `bt clean`,
`safety` is `safe`, `rebuildable` or `review`. Paths in `keep` must not be
deleted.

## CSV output

`bt export` writes the columns `File Name,Size,Allocated,Modified,Attributes,Files,Folders`
like WizTree. Folders end with a separator. Hard links have a leading `0` in
`Allocated`. Times are local. Names are written exactly as they are, so a name
that starts with `=` can run as a formula when you open the CSV in a spreadsheet.