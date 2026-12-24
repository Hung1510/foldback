# Contributing

```sh
cargo run -p foldback -- ~/code      # the app
cargo run -p foldback-cli -- log     # the command line
cargo test --workspace
```

Set `FOLDBACK_DATA` to a scratch folder while developing, so your real journal and vault stay out of it.

CI runs `cargo fmt --check` and `cargo clippy -- -D warnings` too.

## Layout

| Crate | What lives there |
|---|---|
| `crates/core` | Everything that touches a disk or a repository. No UI, fully tested |
| `crates/cli` | `fb`, a thin layer over core |
| `crates/app` | The desktop app. Views push `Cmd`s, and `App::run` is the only place that acts on them |

Slow work never runs on the UI thread: it goes through `Worker::spawn` and comes back as a `Msg`.

## Easy first changes

- **Another kind of build folder:** add a line to `RULES` in `crates/core/src/reclaim.rs`. It needs a marker file unless the folder name is unmistakable.
- **Another file icon:** `file_icon` in `crates/app/src/pane.rs`.
- **Another command:** add it to `commands()` in `crates/app/src/app.rs`, and the palette picks it up.

## Changing how files are moved

Anything that writes to the user's files goes through `Journal::perform`. A new `Step` needs `run`, `inverse`, `roll_back` and `landed`, and a round-trip test in `crates/core/tests/journal.rs`.
