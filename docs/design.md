# Design notes

## The journal

`journal.jsonl` is append-only, one JSON object per line, synced after each write. One operation looks like this:

```json
{"t":"op","id":41,"at":1798114347,"kind":"trash","title":"Deleted notes.md","by":"cli"}
{"t":"run","id":41,"way":"do","steps":[{"do":"move","from":"/w/notes.md","to":"/data/vault/op-41/1/notes.md"}]}
{"t":"step","id":41,"n":0,"print":null}
{"t":"end","id":41}
```

State is never stored, only derived by replaying the file. Undo appends another `run` with the reversed steps, and redo reverses that. There is one mechanism, not three.

**Crashes.** A `run` without an `end` was interrupted. The logged steps happened. The next one may have happened without being logged, so undo looks at the disk to find out (`ops::landed`). An interrupted undo is finished, not reversed. The tests cut the log at each point and check that the folder comes back exactly.

**Two programs at once.** A file lock is held for the whole operation, so the app and `fb` take turns.

**Refusing.** Before undoing a copy, its size, item count and newest modification time are compared with what was recorded. If they differ, someone worked on it. Undo also refuses when the original name is taken again. There is a small window between that check and the rename in which another program could create the file.

**Undoing a copy moves it to the vault** instead of deleting it. By then the original may be gone, and the copy may be the last one.

## The vault

On the same volume as the file when possible, so deleting is a rename: `<data>/vault` for the main disk and `.foldback-vault-<user>` at the root of others. If that cannot be created, files are copied to the main vault.

The data folder is `%LOCALAPPDATA%\foldback`, `~/Library/Application Support/foldback` or `~/.local/share/foldback`.

Operations that create content (restoring from history, discarding, extracting, compressing) build it in the vault first and then rename it into place. If building fails, nothing in your folder has changed.

## Archives

Entries that would land outside the target folder make the whole extraction fail. Links inside archives are skipped, never created, so a later entry cannot be written through one. Everything lands in one new folder, never loose among your files.

## Comparing

Two commits are compared by object id, without reading content. With a disk on either side, sizes are checked first and then bytes, ignoring CRLF against LF. Below the top level, files that Git ignores do not count, or every folder holding build output would differ.

## Git without `git`

Repositories are read with libgit2 inside the process. Running `git status` in a folder executes whatever its `.git/config` names as `core.fsmonitor` or as a filter. That is fine for your own repositories and not for a zip you just unpacked, and a file manager visits both.

Names inside Git trees are untrusted as well. A crafted repository can hold an entry called `..`, so anything that is not one plain file name is skipped, and restoring symbolic links is refused.

## The timeline

History is limited to the 200 newest commits that changed the folder, found by comparing its tree id with that of each parent. No file contents are read. As in `git log`, a merge counts only if it differs from every parent.

## Reclaim

A folder is a candidate only with the right marker beside or inside it: `target` needs `Cargo.toml` or `pom.xml`, a virtual environment needs `pyvenv.cfg`. It is refused if Git's index has any file under it, if there is a `.git` anywhere inside, or if either check fails. All of that is checked again at the moment of deletion. Links are never followed.
