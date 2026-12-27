## 0.3.0

- **Find deleted files** with Ctrl+Shift+O. Search every file the repository ever lost, jump to the last commit that had it, and press Ctrl+R to bring it back. On the command line: `fb deleted`.
- **Blame** in the inspector shows who wrote each line and when. Click a line to go to that moment.
- **Copy SHA-256** of any file, or `fb hash`.
- **Signed releases.** Downloads carry a build attestation from GitHub. Check one with `gh attestation verify FILE -R Hung1510/foldback`.

## 0.2.0

- **Compare two panes** with Ctrl+Shift+D. Either side can be a folder, a commit or a branch, so you can see how two branches differ without checking out either one. F6 copies files across.
- **Discard changes you can take back.** Like `git restore`, but the edits go to the vault first.
- **Zip and tar**: extract into one new folder, or compress a selection. Both can be undone.
- **Copy and paste files between Foldback and Windows Explorer**, including cut.
- **Grid view** with thumbnails (Ctrl+G), and optional folder sizes.
- `fb` gained `compare`, `discard`, `extract` and `zip`.
- Restoring a file stored in Git LFS is refused, instead of writing its pointer over the real file.

## 0.1.0

The first release.

- **A timeline for every folder.** Drag it to see the folder as it was at any commit, and press Ctrl+R to bring a file back. Nothing is checked out.
- **Undo that survives restarts and crashes**, shared between the app and the `fb` command line.
- **Reclaim space** from `node_modules`, `target`, `.venv` and other build folders. Folders with files tracked by Git, or a repository inside, are kept.
- **Only on this machine** lists repositories with uncommitted, unpushed or stashed work.
- Tabs, two panes, drag and drop, fuzzy find, search in files, bulk rename, previews, dark and light themes.

This is an early version. Try it on files you can afford to lose first. macOS is untested.

Builds are not signed, so Windows SmartScreen will warn you. Choose *More info*, then *Run anyway*. Each archive comes with a SHA-256 checksum.
