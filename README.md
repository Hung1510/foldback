<h1 align="center">
  <img src="crates/app/assets/icon.svg" width="72" alt=""><br>
  Foldback
</h1>

<p align="center">
  <b>The file manager that remembers.</b><br>
  Drag any folder back through its Git history. Undo any file operation, even after a restart.
</p>

<p align="center">
  <a href="https://github.com/Hung1510/foldback/actions/workflows/ci.yml"><img src="https://github.com/Hung1510/foldback/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-45c4b0" alt="MIT license"></a>
</p>

![Dragging a folder's timeline back to 2023, finding a deleted file, restoring it, then undoing that](docs/demo.gif)

<p align="center"><sub>Browsing ripgrep's history: a file deleted years ago comes back with Ctrl+R, and Ctrl+Z takes it away again. Nothing was checked out.</sub></p>

## What it does

**Every folder in a repository has a timeline.** Drag it and the list, the preview and the diff all follow. Files that are gone today are red, files that differ are amber. No checkout, no stash, no touching your working tree. Branches, tags and things like `HEAD~3` open the same way.

**Undo that you can rely on.** Copy, move, rename, delete, replace and restore are written to a journal *before* the disk is touched. So undo works after a restart, after a crash half-way through, and for things done from the command line. It never overwrites a newer file, and it stops if a copy was edited since.

**Find files that no longer exist.** Ctrl+Shift+O searches every file the repository ever lost, says which commit removed it, and takes you to the last moment it was there. Ctrl+R brings it back.

**Compare anything with anything.** Put two panes side by side and press Ctrl+Shift+D. Each side can be a folder, a commit or a branch, so you can read `main` against your feature branch, or last month against today, with nothing checked out. F6 copies a file across.

**Discard changes, then change your mind.** `git restore` throws edits away for good. Here they go to the vault first, and Ctrl+Z brings them back.

**Clear build junk without the fear.** Finds `node_modules`, `target`, `.venv`, `bin`/`obj`, Gradle, Unreal and 20 or so others, and shows how long each project has been idle. It refuses any folder that has files tracked by Git or a repository inside.

**See work that exists only on this machine.** One screen lists every repository with uncommitted edits, unpushed commits on *any* branch, or forgotten stashes.

And the things you'd expect: tabs, a thumbnail grid, folder sizes, zip and tar, drag and drop, Git status, blame, copy and paste with Windows Explorer, fuzzy find, search in files, bulk rename with live preview, syntax highlighting, light and dark themes, and *Copy path as* for WSL, Windows, repository-relative and GitHub links.

![Two panes comparing a folder in 2023 with today, with the diff of one file](docs/compare.png)

<table>
  <tr>
    <td><img src="docs/reclaim.png" alt="Build folders sorted by size, with one kept because Git tracks files in it"></td>
    <td><img src="docs/rename.png" alt="Bulk rename with a live preview of every new name"></td>
  </tr>
</table>

## Install

Download the latest version for Windows or Linux from [Releases](https://github.com/Hung1510/foldback/releases), unpack it, and run `foldback`. The `fb` command line is in the same archive.

From 0.3 on, you can check that a download was built by this repository and not swapped by someone else:

```sh
gh attestation verify foldback-v0.3.0-x86_64-pc-windows-msvc.zip -R Hung1510/foldback
```

Builds have no Windows code-signing certificate yet, so Windows SmartScreen will warn you: choose *More info*, then *Run anyway*. The Linux build needs Ubuntu 24.04 or something as recent.

Or build it with [Rust](https://rustup.rs). This is the way to try it on macOS, which is untested so far:

```sh
cargo install --git https://github.com/Hung1510/foldback foldback foldback-cli
```

## `fb`, the same thing in a terminal

```console
$ fb rm src/parser old-notes.md
Deleted 2 items  (fb undo 41)

$ fb undo
Undid #41: Deleted 2 items

$ fb at v1.2 src            # list a folder as it was at a tag
$ fb at HEAD~20 src/lib.rs  # print a file from 20 commits ago
$ fb restore v1.2 src/old   # bring something back, undoable
$ fb deleted parser         # what was that file we removed?
$ fb compare main:src dev:src   # how do two branches differ?
$ fb discard src            # git restore, but undoable
$ fb repos ~/code           # what would I lose if this disk died?
$ fb reclaim ~/code --idle 30 --yes
```

The app and `fb` share one journal, so either can undo the other. Every command takes `--json`.

### Letting an AI agent touch your files

Tell it to use `fb rm`, `fb mv` and `fb cp`, and give it a name:

```sh
export FOLDBACK_BY=agent
```

Its operations then show up in *Undo history* under that name, and you can take back any one of them. This covers what goes through `fb`. It does not see edits made directly to files, so keep committing.

## Keys

| | | | |
|---|---|---|---|
| `Ctrl+P` | Find a file | `Alt+,` `Alt+.` | Older, newer commit |
| `Ctrl+Shift+O` | Find a deleted file | | |
| `Ctrl+Shift+F` | Search in files | `Esc` | Back to now |
| `Ctrl+Shift+P` | All commands | `Ctrl+R` | Restore from the past |
| `Ctrl+Z` `Ctrl+Y` | Undo, redo | `Ctrl+D` | Two panes |
| `Ctrl+Shift+Z` | Undo history | `Space` | Inspector |
| `F2` | Rename, or bulk rename | `Ctrl+Shift+D` | Compare the panes |
| `Ctrl+E` | Open in editor | `F6` | Copy to the other pane |
| `Ctrl+G` | Grid or list | `` Ctrl+` `` | Terminal here |

Type to jump to a file. `/` filters. On macOS, Ctrl is Cmd.

## How undo works

An operation is a list of small steps, each with an exact reverse. Foldback plans them, checks that all of them can work, writes the plan to an append-only log, then runs them and logs each one. If a step fails, the finished ones are taken back.

Deleted and replaced files are *renamed* into a vault on the same disk, so deleting 40 GB is instant. Copies are written under a temporary name first, so a half-written file never looks finished. More in [docs/design.md](docs/design.md).

## Good to know

- **It's early.** This is version 0.3. The file operations have automated tests on Windows and Linux on every push. macOS is untested, and reports from there are very welcome. Try it on something you can afford to lose first.
- **The vault takes space** until you empty it: *Undo history*, or `fb purge --older-than 30`. Deleted files are not in the system recycle bin.
- **Reclaim is permanent.** It's the one thing undo can't take back, which is why it's so strict.
- **Not there yet:** browsing inside archives, network protocols, Git LFS, dragging files *out* to other programs, and sharing copied files with file managers on macOS and Linux (dragging *into* Foldback works everywhere).
- **No network access, no telemetry.**

## Contributing

Bug reports and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) shows how the code is laid out, and adding a kind of build folder is a one-line change.

## Thanks

The idea of a serious file manager in Rust came from [rustyfiles](https://github.com/gelenmedya/rustyfiles), which does far more as a general Explorer replacement. Foldback is written from scratch with a narrower aim. It stands on [egui](https://github.com/emilk/egui), [libgit2](https://libgit2.org), and the search libraries from [ripgrep](https://github.com/BurntSushi/ripgrep) and [Helix](https://github.com/helix-editor/nucleo).

MIT licensed. The bundled Inter and JetBrains Mono fonts are under the SIL Open Font License.
