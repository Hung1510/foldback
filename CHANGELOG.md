## 0.1.0

The first release.

- **A timeline for every folder.** Drag it to see the folder as it was at any commit, and press Ctrl+R to bring a file back. Nothing is checked out.
- **Undo that survives restarts and crashes**, shared between the app and the `fb` command line.
- **Reclaim space** from `node_modules`, `target`, `.venv` and other build folders. Folders with files tracked by Git, or a repository inside, are kept.
- **Only on this machine** lists repositories with uncommitted, unpushed or stashed work.
- Tabs, two panes, drag and drop, fuzzy find, search in files, bulk rename, previews, dark and light themes.

This is an early version. Try it on files you can afford to lose first. The macOS build has not been tried by hand yet.

Builds are not signed, so Windows SmartScreen will warn you. Choose *More info*, then *Run anyway*. Each archive comes with a SHA-256 checksum.
