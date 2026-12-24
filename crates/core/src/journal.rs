//! An append-only log written before the disk is touched. It is what makes undo
//! survive a restart, a crash, and being done from another program.

use crate::{
    Error, IoCtx, Result,
    ops::{self, Print, Progress, Step},
    vault,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Copy,
    Move,
    Rename,
    Trash,
    NewFolder,
    NewFile,
    Restore,
    Discard,
    Extract,
    Compress,
    /// Build output that was deleted for good. Logged, never undoable.
    Reclaim,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Way {
    Do,
    Undo,
    Redo,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum Line {
    Op {
        id: u64,
        at: u64,
        kind: Kind,
        title: String,
        by: String,
    },
    Run {
        id: u64,
        way: Way,
        steps: Vec<Step>,
    },
    Step {
        id: u64,
        n: usize,
        print: Option<Print>,
    },
    /// Step `n` was taken back while rolling back a failure.
    Back {
        id: u64,
        n: usize,
    },
    End {
        id: u64,
    },
    /// Vault contents were deleted to free space.
    Purge {
        id: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Applied,
    Undone,
    /// Failed and was put back.
    Failed,
    /// The program died part-way. Undo cleans up.
    Interrupted,
    Purged,
    Permanent,
}

#[derive(Clone, Debug, Serialize)]
pub struct Op {
    pub id: u64,
    /// Seconds since the Unix epoch.
    pub at: u64,
    pub kind: Kind,
    pub title: String,
    pub by: String,
    pub state: State,
    pub steps: Vec<Step>,
    #[serde(skip)]
    prints: Vec<Option<Print>>,
    #[serde(skip)]
    way: Option<Way>,
    /// What was applied before the current run, for when that run fails.
    #[serde(skip)]
    before: Option<Applied>,
    #[serde(skip)]
    vaults: Vec<PathBuf>,
}

type Applied = (Vec<Step>, Vec<Option<Print>>, Option<Way>);

impl Op {
    pub fn can_undo(&self) -> bool {
        matches!(self.state, State::Applied | State::Interrupted)
    }
}

pub struct Journal {
    home: PathBuf,
    by: String,
}

/// Hands out vault places while an operation is being planned.
pub struct Slots<'a> {
    home: &'a Path,
    id: u64,
    next: usize,
    given: Vec<PathBuf>,
}

impl Slots<'_> {
    pub fn take(&mut self, path: &Path) -> Result<PathBuf> {
        loop {
            self.next += 1;
            let slot = vault::slot(self.home, path, &format!("op-{}", self.id), self.next)?;
            if !ops::exists(&slot) {
                self.given.push(slot.clone());
                return Ok(slot);
            }
        }
    }

    /// Clears what a plan that never ran had prepared. Nothing of the user's is in there yet.
    fn abandon(self) {
        for slot in &self.given {
            if let Some(dir) = slot.parent() {
                let _ = ops::remove(dir);
                let _ = dir.parent().map(std::fs::remove_dir);
            }
        }
    }
}

struct Writer {
    file: File,
    // Held for the whole operation, so two programs never interleave.
    _lock: File,
}

impl Writer {
    fn put(&mut self, line: &Line) -> Result<()> {
        let mut text = serde_json::to_vec(line)
            .map_err(|e| Error::Journal(format!("this name cannot be recorded, so nothing was done ({e})")))?;
        text.push(b'\n');
        self.file.write_all(&text).and_then(|()| self.file.sync_data()).map_err(|e| Error::Journal(e.to_string()))
    }
}

impl Journal {
    /// `by` names the program for the log, for example "app" or "cli".
    pub fn open(by: &str) -> Result<Self> {
        Self::open_at(vault::data_dir(), by)
    }

    pub fn open_at(home: PathBuf, by: &str) -> Result<Self> {
        std::fs::create_dir_all(&home).at(&home)?;
        Ok(Self { home, by: by.into() })
    }

    pub fn file(&self) -> PathBuf {
        self.home.join("journal.jsonl")
    }

    fn lock(&self) -> Result<Writer> {
        let path = self.home.join("journal.lock");
        let lock = OpenOptions::new().create(true).write(true).truncate(false).open(&path).at(&path)?;
        lock.lock().at(&path)?;
        let path = self.file();
        let mut file = OpenOptions::new().create(true).append(true).read(true).open(&path).at(&path)?;
        // A crash can leave half a line. Close it off so the next one parses.
        if file.metadata().at(&path)?.len() > 0 {
            let mut last = [0];
            file.seek(SeekFrom::End(-1)).at(&path)?;
            std::io::Read::read_exact(&mut file, &mut last).at(&path)?;
            if last[0] != b'\n' {
                file.write_all(b"\n").at(&path)?;
            }
        }
        Ok(Writer { file, _lock: lock })
    }

    /// Every operation, oldest first.
    pub fn ops(&self) -> Result<Vec<Op>> {
        Ok(self.replay()?.0)
    }

    /// Returns the operations and the ids that redo would bring back, next one last.
    fn replay(&self) -> Result<(Vec<Op>, Vec<u64>)> {
        let path = self.file();
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(e) => return Err(e).at(path),
        };
        let mut ops: Vec<Op> = Vec::new();
        let mut redo: Vec<u64> = Vec::new();
        for line in BufReader::new(file).split(b'\n') {
            let Ok(line) = serde_json::from_slice::<Line>(&line.at(&path)?) else { continue };
            let id = match &line {
                Line::Op { id, .. }
                | Line::Run { id, .. }
                | Line::Step { id, .. }
                | Line::Back { id, .. }
                | Line::End { id }
                | Line::Purge { id } => *id,
            };
            if let Line::Op { id, at, kind, title, by } = line {
                ops.push(Op {
                    id,
                    at,
                    title,
                    by,
                    kind,
                    state: if kind == Kind::Reclaim { State::Permanent } else { State::Interrupted },
                    steps: vec![],
                    prints: vec![],
                    way: None,
                    before: None,
                    vaults: vec![],
                });
                continue;
            }
            let Ok(i) = ops.binary_search_by_key(&id, |o| o.id) else { continue };
            let op = &mut ops[i];
            match line {
                Line::Run { way, steps, .. } => {
                    for s in &steps {
                        if let Step::Move { from, to } | Step::Copy { from, to } = s {
                            op.vaults.extend([from, to].into_iter().filter_map(|p| self.vault_of(id, p)));
                        }
                    }
                    op.vaults.sort();
                    op.vaults.dedup();
                    let old = (std::mem::take(&mut op.steps), std::mem::take(&mut op.prints), op.way);
                    op.before = (way != Way::Do).then_some(old);
                    (op.steps, op.way) = (steps, Some(way));
                    op.state = State::Interrupted;
                }
                Line::Step { print, .. } => op.prints.push(print),
                Line::Back { n, .. } => op.prints.truncate(n),
                Line::End { .. } => {
                    let whole = op.prints.len() == op.steps.len();
                    op.state = match (op.way, whole) {
                        (Some(Way::Undo), true) | (Some(Way::Redo), false) => State::Undone,
                        (Some(Way::Do), false) => State::Failed,
                        _ => State::Applied,
                    };
                    match (op.way, whole) {
                        (Some(Way::Do), true) => redo.clear(),
                        (Some(Way::Undo), true) => redo.push(id),
                        (Some(Way::Redo), true) => redo.retain(|&r| r != id),
                        (_, false) => {
                            if let Some(old) = op.before.take() {
                                (op.steps, op.prints, op.way) = old;
                            }
                        }
                        _ => {}
                    }
                }
                Line::Purge { .. } => {
                    op.state = State::Purged;
                    redo.retain(|&r| r != id);
                }
                Line::Op { .. } => unreachable!(),
            }
        }
        Ok((ops, redo))
    }

    /// The `op-N` folder that holds `path`, if it is inside one of our vaults.
    fn vault_of(&self, id: u64, path: &Path) -> Option<PathBuf> {
        let own = self.home.join("vault");
        path.ancestors()
            .find(|a| {
                a.file_name().is_some_and(|n| *n == *format!("op-{id}"))
                    && a.parent().is_some_and(|p| p == own || vault::is_vault(p))
            })
            .map(Into::into)
    }

    /// Plans and runs an operation. If any step fails, the finished ones are taken back.
    pub fn perform(
        &self,
        kind: Kind,
        title: impl Into<String>,
        progress: &Progress,
        plan: impl FnOnce(&mut Slots) -> Result<Vec<Step>>,
    ) -> Result<u64> {
        let mut w = self.lock()?;
        let id = self.replay()?.0.last().map_or(1, |o| o.id + 1);
        let mut slots = Slots { home: &self.home, id, next: 0, given: vec![] };
        let planned = plan(&mut slots).and_then(|steps| match steps.is_empty() {
            true => Err(Error::Refused("nothing to do".into())),
            false => ops::preflight(&steps).map(|()| steps),
        });
        let steps = match planned {
            Ok(steps) => steps,
            Err(e) => {
                slots.abandon();
                return Err(e);
            }
        };
        w.put(&Line::Op { id, at: now(), kind, title: title.into(), by: self.by.clone() })?;
        self.run(&mut w, id, Way::Do, steps, 0, progress)?;
        Ok(id)
    }

    fn run(&self, w: &mut Writer, id: u64, way: Way, steps: Vec<Step>, skip: usize, progress: &Progress) -> Result<()> {
        use std::sync::atomic::Ordering::Relaxed;
        progress.total.store(ops::copy_cost(&steps), Relaxed);
        if skip == 0 {
            w.put(&Line::Run { id, way, steps: steps.clone() })?;
        }
        for (n, step) in steps.iter().enumerate().skip(skip) {
            let failed = match ops::run(step, progress) {
                Ok(print) => match w.put(&Line::Step { id, n, print }) {
                    Ok(()) => continue,
                    Err(e) => ops::roll_back(step).err().or(Some(e)),
                },
                Err(e) => Some(e),
            };
            for (n, step) in steps.iter().enumerate().take(n).rev() {
                ops::roll_back(step)?;
                w.put(&Line::Back { id, n })?;
            }
            w.put(&Line::End { id })?;
            return Err(failed.expect("only failures reach here"));
        }
        w.put(&Line::End { id })
    }

    /// Undoes `id`, or the latest operation. `force` accepts copies edited since.
    pub fn undo(&self, id: Option<u64>, force: bool) -> Result<Op> {
        let mut w = self.lock()?;
        let ops = self.replay()?.0;
        let op = match id {
            Some(id) => ops.into_iter().find(|o| o.id == id),
            None => ops.into_iter().rev().find(Op::can_undo),
        };
        let none = || id.map_or("nothing to undo".into(), |id| format!("there is no operation #{id}"));
        let mut op = op.ok_or_else(|| Error::Refused(none()))?;
        match op.state {
            State::Applied | State::Interrupted => {}
            State::Undone => return Err(Error::Refused(format!("#{} is already undone", op.id))),
            State::Failed => return Err(Error::Refused(format!("#{} failed and was put back", op.id))),
            State::Purged => return Err(Error::Refused(format!("#{} was purged from the vault", op.id))),
            State::Permanent => return Err(Error::Refused(format!("#{} deleted build output for good", op.id))),
        }
        if op.state == State::Interrupted {
            // The step in flight may have finished without being logged.
            let n = op.prints.len();
            if op.steps.get(n).is_some_and(ops::landed) {
                w.put(&Line::Step { id: op.id, n, print: None })?;
                op.prints.push(None);
            } else {
                // Or a rollback may have taken steps back without logging it.
                while !op.prints.is_empty() && !ops::landed(&op.steps[op.prints.len() - 1]) {
                    op.prints.pop();
                }
            }
            if op.way == Some(Way::Undo) {
                let skip = op.prints.len();
                ops::preflight(&op.steps[skip..])?;
                self.run(&mut w, op.id, Way::Undo, op.steps.clone(), skip, &Progress::default())?;
                op.state = State::Undone;
                return Ok(op);
            }
        }
        let done = &op.steps[..op.prints.len()];
        for (step, print) in done.iter().zip(&op.prints) {
            if let (Step::Copy { to: path, .. } | Step::Touch { path }, Some(print), false) = (step, print, force)
                && ops::exists(path)
                && ops::fingerprint(path)? != *print
            {
                return Err(Error::Changed(path.clone()));
            }
        }
        let steps = self.reverse(op.id, done)?;
        ops::preflight(&steps)?;
        self.run(&mut w, op.id, Way::Undo, steps, 0, &Progress::default())?;
        op.state = State::Undone;
        Ok(op)
    }

    pub fn redo(&self) -> Result<Op> {
        let mut w = self.lock()?;
        let (ops, redo) = self.replay()?;
        let id = redo.last().ok_or_else(|| Error::Refused("nothing to redo".into()))?;
        let mut op = ops.into_iter().find(|o| o.id == *id).expect("redo ids come from the list");
        let steps = self.reverse(op.id, &op.steps)?;
        ops::preflight(&steps)?;
        self.run(&mut w, op.id, Way::Redo, steps, 0, &Progress::default())?;
        op.state = State::Applied;
        Ok(op)
    }

    pub fn can_redo(&self) -> bool {
        self.replay().is_ok_and(|(_, r)| !r.is_empty())
    }

    fn reverse(&self, id: u64, steps: &[Step]) -> Result<Vec<Step>> {
        let mut slots = Slots { home: &self.home, id, next: steps.len(), given: vec![] };
        steps.iter().rev().map(|s| ops::inverse(s, &mut |p| slots.take(p))).collect()
    }

    /// Records something that already happened and cannot be undone.
    pub fn note(&self, kind: Kind, title: impl Into<String>) -> Result<()> {
        let mut w = self.lock()?;
        let id = self.replay()?.0.last().map_or(1, |o| o.id + 1);
        w.put(&Line::Op { id, at: now(), kind, title: title.into(), by: self.by.clone() })
    }

    /// Permanently deletes vault contents of operations older than `age`. Returns bytes freed.
    pub fn purge(&self, age: Duration) -> Result<u64> {
        let mut w = self.lock()?;
        let mut freed = 0;
        for op in self.replay()?.0 {
            if op.state == State::Purged || now().saturating_sub(op.at) < age.as_secs() {
                continue;
            }
            let held: Vec<_> = op.vaults.iter().filter(|v| ops::exists(v)).collect();
            let bytes: u64 = held.iter().filter_map(|v| ops::fingerprint(v).ok()).map(|p| p.bytes).sum();
            if held.iter().all(|v| is_hollow(v)) {
                continue;
            }
            w.put(&Line::Purge { id: op.id })?;
            for v in held {
                ops::remove(v)?;
            }
            freed += bytes;
        }
        Ok(freed)
    }

    /// Bytes waiting in the vault.
    pub fn vault_size(&self) -> u64 {
        let ops = self.ops().unwrap_or_default();
        ops.iter().flat_map(|o| &o.vaults).filter_map(|v| ops::fingerprint(v).ok()).map(|p| p.bytes).sum()
    }
}

/// True when only the numbered slot folders are left, nothing the user owned.
fn is_hollow(op_dir: &Path) -> bool {
    let Ok(slots) = std::fs::read_dir(op_dir) else { return true };
    slots.flatten().all(|s| std::fs::read_dir(s.path()).is_ok_and(|mut d| d.next().is_none()))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
