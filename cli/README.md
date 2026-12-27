# bt

`bt` shows which files and folders use the space on a disk. It never deletes or changes the files it looks at.

```
bt [PATH]                     what uses the space, largest first
bt top [PATH]                 the largest files
bt tree [PATH] --depth 3      folders inside folders
bt find "QUERY" [PATH]        search
bt search "QUERY"             search the live Windows index
bt index [DRIVE ...]          build or show the live index
bt types [PATH]               space by file type
bt dupes [PATH]               files that exist more than once
bt clean [PATH]               what can probably go
bt export [PATH] -o all.csv   WizTree CSV, or JSON with --json
bt import all.csv             turn a CSV into a snapshot
bt snapshot [PATH]            save a scan
bt diff OLD NEW               what changed; each side is a snapshot, a CSV or a folder
bt volumes                    disks and free space
```

These flags work with every command:

| Flag | Meaning |
| --- | --- |
| `--from FILE` | Use a snapshot or a CSV instead of scanning. `PATH` then picks a folder inside it. |
| `--exclude FOLDER` | Do not look inside this folder. Can be repeated. |
| `--threads N` | Threads to scan with. 0 picks a number that suits the disk. |
| `-n N`, `--limit N` | Entries to print. The default is 20 and 0 means all. |
| `--bytes` | Print exact bytes. |
| `--json` | Print JSON. |

Scan once and ask many questions:

```
bt snapshot C:\ -o c.btsnap
bt clean --from c.btsnap --json
bt find "kind:video larger:1g older:1y" --from c.btsnap --json
```

`bt snapshot`, `bt import` and `bt export -o` refuse to replace a file unless you add `--force`.

Exit codes: 0 means done, 1 means failed, 2 means wrong usage or a mistake in the search. Finding nothing is not a failure.

## Search

A space means "and", `|` means "or", `!` means "not". Upper and lower case are the same, and `u` also finds `ü`.

| Term | Finds |
| --- | --- |
| `report` | names that contain "report" |
| `*.mp4`, `da*`, `a?c` | whole names with wildcards |
| `*.` | names without an extension |
| `"two words"`, `"=0"` | the text in quotes, never read as a filter |
| `projects\old`, `C:\Users\*\cache` | paths, because of the separator |
| `>=500m`, `=0`, `a>100k` | size, or size on disk with `a` in front |
| `<2026/01/01`, `>=today-7`, `>now-2h` | date modified. A bare number after `now` means minutes |
| `=13:00`, `<=3am` | time of day modified |
| `namelen>100`, `pathlen>250` | length of the name or path |
| `=file`, `=folder` | only files, only folders |
| `/^img_\d+` | regular expression. On Linux and macOS it starts with `\` |

Words that need no quoting in a shell:

| Word | Finds |
| --- | --- |
| `kind:video` | `video`, `images`, `audio`, `archives`, `documents`, `code`, `programs`, `data` or `other` |
| `ext:mp4,mkv` | files with one of these extensions |
| `in:downloads`, `in:C:\Users` | everything below a folder with that exact name or path |
| `larger:1g`, `smaller:10k` | size, including the limit |
| `older:1y`, `newer:7d` | age in `h`, `d`, `w`, `m` (months) or `y`, or a date |
| `type:file`, `type:folder` | only files, only folders |
| `empty:folder`, `empty:file` | folders with nothing in them, files of 0 bytes |
| `name:`, `path:`, `regex:` | the same as above, spelled out |

Paths in a search are written the way the system `bt` runs on writes them. In a scan from Windows that you open on Linux, search for `in:C:/Users`.

A folder's size is the size of everything in it. A regular expression looks at the path only when it contains a separator, which is written `\\`. WizTree switches to the path for any backslash, so `/^a.*\.pl$` finds nothing there and works here.

## Live search (Windows)

Build the index once with `bt index`.

This uses all built-in NTFS drives. Add a drive such as `C:` to limit the build. Use `--no-admin` to read folder by folder without asking for administrator rights. `bt index --status` shows the saved index state.

`bt search` asks a running blood-tree window. If none is running, it reads the saved index and catches it up once. If there is no saved index, run `bt index`.

`bt search "ext:rs" --sort path --descending`

Use `--sort name|path|size|modified|extension` to choose the order. Add `--descending` for reverse order.

| Term | `bt search` | `bt find` |
| --- | --- | --- |
| `parent:PATH`, `infolder:PATH` | Items directly inside `PATH` | Not supported |
| `child:NAME` | Folders with a direct child named `NAME` | Not supported |
| `childcount:N`, `childfilecount:N`, `childfoldercount:N` | Folders with that many direct children | Not supported |
| `dupe:`, `namedupe:` | Items whose name is shared by another item | Not supported |
| `sizedupe:` | Files whose size is shared by another file | Not supported |
| `a>SIZE`, `a<SIZE`, `a=SIZE` | Not supported. Use `size:` | Compares allocated disk space |
| `*` in a path | Matches within one folder. Use `**` to cross folders | `*` can cross folders |

`bt search --json` returns `query`, `total`, `items` and `drives`. Each `items` entry has `path`, `type`, `size`, `modified` and `flags`, as below. Each `drives` entry has `drive` and `state`. The state is `live`, `away` or `outdated`.

`bt index --json` and `bt index --status --json` return `items` and `drives`. Here, `items` is the number of indexed items.

## JSON

Sizes are in bytes, `allocated` is the space used on disk, and times are RFC 3339 in UTC. New fields may be added, and existing ones keep their meaning.

An **item** is one file or folder:

```json
{"path": "C:\\data\\a.mp4", "type": "file", "size": 200000, "allocated": 200704,
 "modified": "2026-12-24T11:12:33Z", "files": 1, "folders": 0, "flags": ["archive"]}
```

`type` is `file`, `folder` or `link`. `modified` is `null` when it is unknown. `flags` holds any of `hard-link`, `unreadable`, `read-only`, `hidden`, `system`, `archive`, `compressed`, `encrypted`, `sparse` and `cloud`. A `hard-link` is a second name for a file that is already counted, so its `allocated` is not part of any total.

A **scan** describes what was looked at: `{"root", "size", "allocated", "files", "folders", "unreadable"}`.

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
| `bt export` | `root`, `items` (one item per line, always all of them) |

`total` counts everything found, even when `--limit` cuts the list. In `bt clean`, `safety` is `safe`, `rebuildable` or `review`, and paths in `keep` must not be deleted.

## CSV

`bt export` writes the columns `File Name,Size,Allocated,Modified,Attributes,Files,Folders` like WizTree. Folders end with a separator, hard links have a leading 0 in `Allocated`, and times are local. Names are written exactly as they are, so a name that starts with `=` can run as a formula if you open the file in a spreadsheet.
