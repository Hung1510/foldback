//! Everything slow happens here. The UI thread sends a job and later gets a `Msg`.

use crate::code::Code;
use eframe::egui;
use foldback_core::{
    compare::Verdict,
    git::{BlameLine, Commit, Deleted, DiffLine, Ref, RepoSummary, Since, Snapshot},
    listing::Entry,
    reclaim::Junk,
    search::Hit,
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{Receiver, Sender, channel},
    },
};

#[derive(Clone, Debug)]
pub struct Row {
    pub entry: Entry,
    /// Set when looking at the past.
    pub since: Option<Since>,
}

pub enum Preview {
    Code(Code),
    Image { image: egui::ColorImage, full: [usize; 2] },
    Note(String),
}

pub enum Msg {
    Listed { tab: u64, ticket: u64, rows: Result<Vec<Row>, String>, repo: Option<PathBuf> },
    Snapshot { root: PathBuf, snap: Option<Snapshot> },
    Timeline { tab: u64, ticket: u64, dir: PathBuf, head: String, commits: Vec<Commit>, refs: Vec<Ref> },
    Preview { ticket: u64, preview: Preview },
    Changes { ticket: u64, lines: Result<Vec<DiffLine>, String> },
    FileHistory { ticket: u64, commits: Vec<Commit> },
    Gone { root: PathBuf, items: Vec<Deleted> },
    Blame { ticket: u64, lines: Result<Vec<BlameLine>, String> },
    FileIndex { root: PathBuf, files: Vec<String> },
    Hits { ticket: u64, hits: Result<Vec<Hit>, String> },
    Repos { ticket: u64, rows: Vec<RepoSummary> },
    Junk { ticket: u64, found: Vec<Junk> },
    OpDone { id: u64, result: Result<Done, Failure> },
    Thumb { key: crate::thumbs::Key, image: Option<egui::ColorImage> },
    Size { path: PathBuf, bytes: u64 },
    Compared { ticket: u64, verdicts: BTreeMap<String, Verdict> },
    DiskChanged(Vec<PathBuf>),
}

pub struct Failure {
    pub text: String,
    /// The operation whose undo would discard edits, so the person can decide.
    pub edited: Option<u64>,
}

pub enum Done {
    /// A journaled operation, by id.
    Op(u64),
    Undid(foldback_core::journal::Op),
    Redid(String),
    Said(String),
    /// Text for the clipboard, and what to say about it.
    Copied {
        text: String,
        note: String,
    },
}

pub struct Worker {
    tx: Sender<Msg>,
    pub rx: Receiver<Msg>,
    ctx: egui::Context,
}

impl Worker {
    pub fn new(ctx: &egui::Context) -> Self {
        let (tx, rx) = channel();
        Self { tx, rx, ctx: ctx.clone() }
    }

    pub fn sender(&self) -> (Sender<Msg>, egui::Context) {
        (self.tx.clone(), self.ctx.clone())
    }

    pub fn spawn(&self, job: impl FnOnce() -> Msg + Send + 'static) {
        let (tx, ctx) = self.sender();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }
}

/// Numbers requests of one kind, so an answer that took too long can be told apart and dropped.
#[derive(Clone, Default)]
pub struct Latest(Arc<AtomicU64>);

impl Latest {
    pub fn next(&self) -> u64 {
        self.0.fetch_add(1, Relaxed) + 1
    }
    pub fn is(&self, ticket: u64) -> bool {
        self.0.load(Relaxed) == ticket
    }
}
