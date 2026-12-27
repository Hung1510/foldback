//! State, commands and the main layout. Views push `Cmd`s; `run` is the only place that acts on them.

use crate::{
    clip,
    config::{Config, Look},
    inspector::{Inspector, Page},
    overlay::{self, Bulk, Mode, NameBox, NameFor, Overlay, Palette, Past},
    pane::{Pane, Shared, Spot, Tab, clipped, glyph, name_of, right_aligned},
    theme::{self, DARK, LIGHT, Theme, body, bold, solid},
    thumbs::Thumbs,
    views::{self, Tools, View},
    work::{Done, Failure, Latest, Msg, Row, Worker},
};
use eframe::egui::{self, Align2, Event, Id, Key, Modifiers, Rect, RichText, Sense, Ui, UiBuilder, pos2, vec2};
use egui_phosphor::regular as icon;
use foldback_core::{
    Error, actions,
    compare::{Side, Verdict, compare},
    git::{self, Commit, Snapshot},
    journal::{Journal, Op},
    listing::{self, Kind, SortKey},
    ops::{self, Clash, Progress},
    paths::{self, CopyAs, human_size},
    reclaim,
    rename::Plan,
    search, size,
};
use notify::Watcher;
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};

/// Commits shown on a timeline. More would be thinner than a pixel.
pub const HISTORY: usize = 200;
const MAX_FILES: usize = 400_000;

#[derive(Clone, Debug)]
pub enum Cmd {
    Focus(usize),
    Go(usize, PathBuf),
    GoHere(PathBuf),
    Address(usize, String),
    EditAddress(usize),
    Open(usize, String),
    OpenTab(PathBuf),
    /// Show a file in its folder, or open it in the editor.
    Reveal(PathBuf, bool),
    Back,
    Forward,
    Up,
    Seek(usize, Option<Commit>),
    SeekRev(usize, String),
    /// Shows a deleted file in its folder, at the last commit that had it.
    Unearth(PathBuf, Commit),
    Hash,
    Older,
    Newer,
    NewTab,
    CloseTab(usize, usize),
    CloseThisTab,
    SelectTab(usize, usize),
    Refresh,
    Rearrange(usize),
    Sort(SortKey),
    ToggleHidden,
    ToggleDual,
    ToggleInspector,
    ToggleGrid,
    ToggleSizes,
    Compare,
    PickDifferences,
    ToOther,
    Extract,
    Compress,
    Discard,
    Look(Look),
    View(View),
    Palette(Mode),
    Cut,
    Copy,
    Paste(String),
    Drop {
        paths: Vec<PathBuf>,
        dest: PathBuf,
        copy: bool,
    },
    Transfer {
        paths: Vec<PathBuf>,
        dest: PathBuf,
        moving: bool,
        past: Past,
        clash: Clash,
    },
    Trash,
    Rename,
    RenameTo(PathBuf, String),
    RenameAll(Vec<Plan>),
    NewItem(bool),
    Create(PathBuf, bool),
    Restore,
    Undo,
    UndoId(u64, bool),
    Redo,
    Purge,
    AskReclaim(u64, usize),
    ReclaimNow,
    Editor,
    Terminal,
    CopyAs(CopyAs),
    Pin(PathBuf),
    Unpin(PathBuf),
}

/// Name, keys, action. The palette and the shortcuts page both read this.
pub fn commands() -> Vec<(&'static str, &'static str, Cmd)> {
    vec![
        ("Find a file by name", "Ctrl+P", Cmd::Palette(Mode::Files)),
        ("Search inside files", "Ctrl+Shift+F", Cmd::Palette(Mode::Text)),
        ("Find a deleted file", "Ctrl+Shift+O", Cmd::Palette(Mode::Deleted)),
        ("Copy SHA-256", "", Cmd::Hash),
        ("Undo last operation", "Ctrl+Z", Cmd::Undo),
        ("Redo", "Ctrl+Y", Cmd::Redo),
        ("Show undo history", "Ctrl+Shift+Z", Cmd::View(View::History)),
        ("Step back one commit", "Alt+,", Cmd::Older),
        ("Step forward one commit", "Alt+.", Cmd::Newer),
        ("Find work only on this machine", "", Cmd::View(View::Repos)),
        ("Reclaim space from build folders", "", Cmd::View(View::Reclaim)),
        ("Open in editor", "Ctrl+E", Cmd::Editor),
        ("Open terminal here", "Ctrl+`", Cmd::Terminal),
        ("Copy full path", "Ctrl+Shift+C", Cmd::CopyAs(CopyAs::Native)),
        ("Copy path from repository root", "", Cmd::CopyAs(CopyAs::Repo)),
        ("Copy link on GitHub or GitLab", "", Cmd::CopyAs(CopyAs::Permalink)),
        ("Copy WSL path", "", Cmd::CopyAs(CopyAs::Wsl)),
        ("New folder", "Ctrl+Shift+N", Cmd::NewItem(true)),
        ("New file", "Ctrl+N", Cmd::NewItem(false)),
        ("Rename selection", "F2", Cmd::Rename),
        ("Delete selection", "Del", Cmd::Trash),
        ("New tab", "Ctrl+T", Cmd::NewTab),
        ("Close tab", "Ctrl+W", Cmd::CloseThisTab),
        ("Two panes", "Ctrl+D", Cmd::ToggleDual),
        ("Compare the two panes", "Ctrl+Shift+D", Cmd::Compare),
        ("Select what differs", "", Cmd::PickDifferences),
        ("Copy selection to the other pane", "F6", Cmd::ToOther),
        ("Discard changes in selection", "", Cmd::Discard),
        ("Extract archive", "", Cmd::Extract),
        ("Compress selection to zip", "", Cmd::Compress),
        ("Grid or list", "Ctrl+G", Cmd::ToggleGrid),
        ("Show or hide folder sizes", "", Cmd::ToggleSizes),
        ("Show or hide the inspector", "Space", Cmd::ToggleInspector),
        ("Show or hide hidden files", "Ctrl+H", Cmd::ToggleHidden),
        ("Sort by name", "", Cmd::Sort(SortKey::Name)),
        ("Sort by size", "", Cmd::Sort(SortKey::Size)),
        ("Sort by modified time", "", Cmd::Sort(SortKey::Modified)),
        ("Sort by type", "", Cmd::Sort(SortKey::Type)),
        ("Dark theme", "", Cmd::Look(Look::Dark)),
        ("Light theme", "", Cmd::Look(Look::Light)),
        ("Match the system theme", "", Cmd::Look(Look::System)),
        ("Refresh", "F5", Cmd::Refresh),
    ]
}

struct Toast {
    text: String,
    bad: bool,
    undo: Option<u64>,
    until: Instant,
}

struct Busy {
    id: u64,
    label: String,
    progress: Arc<Progress>,
    since: Instant,
}

pub struct App {
    cfg: Config,
    t: Theme,
    w: Worker,
    journal: Arc<Journal>,
    panes: Vec<Pane>,
    active: usize,
    next_id: u64,
    snaps: HashMap<PathBuf, Arc<Snapshot>>,
    /// Repositories being read now; true means something changed again meanwhile.
    snapping: HashMap<PathBuf, bool>,
    inspector: Inspector,
    overlay: Option<Overlay>,
    view: View,
    tools: Tools,
    tools_run: Latest,
    ops: Vec<Op>,
    toast: Option<Toast>,
    busy: Vec<Busy>,
    clipboard: Option<clip::Files>,
    /// When Ctrl was last down, and whether egui already reported the current Ctrl+V.
    ctrl: (Option<Instant>, bool),
    comparing: bool,
    compare_run: Latest,
    compared: Option<(Side, Side)>,
    verdicts: BTreeMap<String, Verdict>,
    sizes: HashMap<PathBuf, u64>,
    thumbs: RefCell<Thumbs>,
    watcher: Option<notify::RecommendedWatcher>,
    watched: HashSet<PathBuf>,
    dirty: Option<(Instant, HashSet<PathBuf>)>,
    typed: (String, Option<Instant>),
    places: Vec<(&'static str, String, PathBuf)>,
    system_fonts: bool,
    was_focused: bool,
}

impl App {
    pub fn new(ctx: &egui::Context, start: Option<PathBuf>) -> foldback_core::Result<Self> {
        let journal = Arc::new(Journal::open("app")?);
        ctx.set_fonts(theme::fonts(false));
        let w = Worker::new(ctx);
        let (tx, wake) = w.sender();
        let watcher = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
            if let Ok(e) = e
                && !e.kind.is_access()
            {
                let _ = tx.send(Msg::DiskChanged(e.paths));
                wake.request_repaint();
            }
        })
        .ok();
        let cfg = Config::load();
        let places = places();
        let home = places.first().map(|p| p.2.clone()).unwrap_or_else(|| PathBuf::from("/"));
        let dir = start
            .and_then(|p| std::path::absolute(p).ok())
            .or_else(|| cfg.last_dir.clone())
            .filter(|p| p.is_dir())
            .unwrap_or(home);
        let mut app = Self {
            t: DARK,
            w,
            journal,
            panes: vec![Pane::new(Tab::new(1, dir))],
            active: 0,
            next_id: 1,
            snaps: HashMap::new(),
            snapping: HashMap::new(),
            inspector: Inspector::new(),
            overlay: None,
            view: View::Files,
            tools: Tools::default(),
            tools_run: Latest::default(),
            ops: vec![],
            toast: None,
            busy: vec![],
            clipboard: None,
            ctrl: (None, false),
            comparing: false,
            compare_run: Latest::default(),
            compared: None,
            verdicts: BTreeMap::new(),
            sizes: HashMap::new(),
            thumbs: RefCell::default(),
            watcher,
            watched: HashSet::new(),
            dirty: None,
            typed: (String::new(), None),
            places,
            system_fonts: false,
            was_focused: true,
            cfg,
        };
        app.pick_theme(ctx);
        app.read_ops();
        app.load(0);
        Ok(app)
    }

    fn pick_theme(&mut self, ctx: &egui::Context) {
        let dark = match self.cfg.look {
            Look::Dark => true,
            Look::Light => false,
            Look::System => ctx.input(|i| i.raw.system_theme) != Some(egui::Theme::Light),
        };
        self.t = if dark { DARK } else { LIGHT };
        self.t.apply(ctx);
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn tab(&self) -> &Tab {
        self.panes[self.active].tab()
    }
    fn tab_mut(&mut self) -> &mut Tab {
        self.panes[self.active].tab_mut()
    }

    fn read_ops(&mut self) {
        self.ops = self.journal.ops().unwrap_or_default();
    }

    fn say(&mut self, text: impl Into<String>, bad: bool, undo: Option<u64>) {
        let secs = if bad { 9 } else { 6 };
        self.toast = Some(Toast { text: text.into(), bad, undo, until: Instant::now() + Duration::from_secs(secs) });
    }

    // Loading

    fn load(&mut self, pane: usize) {
        let ticket = self.id();
        let tab = self.panes[pane].tab_mut();
        tab.ticket = ticket;
        tab.loading = true;
        let (id, dir) = (tab.id, tab.dir.clone());
        let past = tab.past.clone().zip(tab.repo.clone());
        let snap = tab.repo.as_ref().and_then(|r| self.snaps.get(r).cloned());
        self.w.spawn(move || {
            if let Some((commit, root)) = past {
                let rel = dir.strip_prefix(&root).unwrap_or(Path::new("")).to_path_buf();
                // The folder may not have existed yet, which is an answer, not an error.
                let list = git::list_at(&root, &commit.id, &rel, snap.as_deref()).unwrap_or_default();
                let rows = list.into_iter().map(|p| Row { entry: p.entry, since: Some(p.since) }).collect();
                return Msg::Listed { tab: id, ticket, rows: Ok(rows), repo: Some(root) };
            }
            let rows = listing::list(&dir)
                .map(|v| v.into_iter().map(|entry| Row { entry, since: None }).collect())
                .map_err(|e| e.to_string());
            Msg::Listed { tab: id, ticket, rows, repo: git::root_of(&dir) }
        });
        self.watch();
    }

    /// Puts known folder sizes into the rows, and sorts again if they decide the order.
    fn apply_sizes(&mut self, pane: usize) {
        if !self.cfg.folder_sizes {
            return;
        }
        let tab = self.panes[pane].tab_mut();
        let mut news = false;
        for row in tab.rows.iter_mut().filter(|r| r.since.is_none() && r.entry.kind == Kind::Dir) {
            if let Some(&bytes) = self.sizes.get(&row.entry.path) {
                news |= row.entry.size != bytes;
                row.entry.size = bytes;
            }
        }
        if news && self.cfg.sort == SortKey::Size {
            self.arrange(pane);
        }
    }

    fn measure(&mut self, pane: usize) {
        self.apply_sizes(pane);
        let tab = self.panes[pane].tab();
        if !self.cfg.folder_sizes || tab.past.is_some() {
            return;
        }
        let missing: Vec<PathBuf> = tab
            .rows
            .iter()
            .filter(|r| r.entry.kind == Kind::Dir && !self.sizes.contains_key(&r.entry.path))
            .map(|r| r.entry.path.clone())
            .collect();
        let run = tab.sizing.clone();
        let ticket = run.next();
        let (tx, ctx) = self.w.sender();
        std::thread::spawn(move || {
            for path in missing {
                let bytes = size::of(&path, &|| run.is(ticket));
                if !run.is(ticket) {
                    return;
                }
                let _ = tx.send(Msg::Size { path, bytes });
                ctx.request_repaint();
            }
        });
    }

    /// Starts a comparison whenever what the panes show has changed.
    fn check_compare(&mut self) {
        if self.panes.len() != 2 {
            self.comparing = false;
        }
        if !self.comparing || self.panes.iter().any(|p| p.tab().loading) {
            return;
        }
        let sides = (self.panes[0].tab().side(), self.panes[1].tab().side());
        if self.compared.as_ref() == Some(&sides) {
            return;
        }
        self.compared = Some(sides.clone());
        let run = self.compare_run.clone();
        let ticket = run.next();
        self.w.spawn(move || {
            let verdicts = compare(&sides.0, &sides.1, &|| run.is(ticket)).unwrap_or_default();
            Msg::Compared { ticket, verdicts }
        });
    }

    fn snapshot(&mut self, root: PathBuf) {
        if let Some(again) = self.snapping.get_mut(&root) {
            *again = true;
            return;
        }
        self.snapping.insert(root.clone(), false);
        self.w.spawn(move || Msg::Snapshot { snap: git::snapshot(&root).ok(), root });
    }

    fn timeline(&mut self, pane: usize) {
        let tab = self.panes[pane].tab();
        let Some(root) = tab.repo.clone() else { return };
        let Some(head) = self.snaps.get(&root).map(|s| s.head.clone()) else { return };
        if tab.commits_for.as_ref() == Some(&(tab.dir.clone(), head.clone())) {
            return;
        }
        let (id, dir, walk) = (tab.id, tab.dir.clone(), tab.walk.clone());
        let ticket = walk.next();
        self.w.spawn(move || {
            let rel = dir.strip_prefix(&root).unwrap_or(Path::new("")).to_path_buf();
            let commits = git::history(&root, &rel, HISTORY, &|| walk.is(ticket)).unwrap_or_default();
            Msg::Timeline { tab: id, ticket, dir, head, commits, refs: git::refs(&root).unwrap_or_default() }
        });
    }

    fn find_tab(&mut self, id: u64) -> Option<(usize, &mut Tab)> {
        self.panes.iter_mut().enumerate().find_map(|(i, p)| p.tabs.iter_mut().find(|t| t.id == id).map(|t| (i, t)))
    }

    fn watch(&mut self) {
        let mut want: HashSet<PathBuf> = HashSet::new();
        for p in &self.panes {
            want.insert(p.tab().dir.clone());
            want.extend(p.tab().repo.iter().map(|r| r.join(".git")).filter(|g| g.is_dir()));
        }
        let Some(w) = &mut self.watcher else { return };
        for old in self.watched.difference(&want) {
            let _ = w.unwatch(old);
        }
        for new in want.difference(&self.watched) {
            // Without a watch the folder still refreshes on focus and after each operation.
            let _ = w.watch(new, notify::RecursiveMode::NonRecursive);
        }
        self.watched = want;
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.w.rx.try_recv() {
            match msg {
                Msg::Listed { tab: id, ticket, rows, repo } => {
                    let (hidden, sort, desc) = (self.cfg.hidden, self.cfg.sort, self.cfg.descending);
                    let Some((pane, tab)) = self.find_tab(id) else { continue };
                    if tab.ticket != ticket {
                        continue;
                    }
                    tab.loading = false;
                    match rows {
                        Ok(rows) => (tab.rows, tab.error) = (rows, None),
                        Err(e) => (tab.rows, tab.error) = (vec![], Some(e)),
                    }
                    if tab.repo != repo {
                        tab.commits_for = None;
                    }
                    tab.repo = repo.clone();
                    let next = std::mem::take(&mut tab.select_next);
                    if !next.is_empty() {
                        tab.selected = next.iter().cloned().collect();
                        tab.cursor = next.first().cloned();
                        tab.anchor = tab.cursor.clone();
                        tab.reveal = true;
                    }
                    tab.arrange(hidden, sort, desc);
                    let more = tab.rows.iter().any(|r| theme::needs_system_font(&r.entry.name));
                    if more && !self.system_fonts {
                        self.system_fonts = true;
                        ctx.set_fonts(theme::fonts(true));
                    }
                    if let Some(root) = repo {
                        match self.snaps.contains_key(&root) {
                            true => self.timeline(pane),
                            false => self.snapshot(root),
                        }
                    }
                    self.watch();
                    self.compared = None;
                    self.measure(pane);
                }
                Msg::Thumb { key, image } => self.thumbs.get_mut().accept(ctx, key, image),
                Msg::Size { path, bytes } => {
                    self.sizes.insert(path, bytes);
                    (0..self.panes.len()).for_each(|p| self.apply_sizes(p));
                }
                Msg::Compared { ticket, verdicts } => {
                    if self.compare_run.is(ticket) {
                        self.verdicts = verdicts;
                        self.inspector.round += 1;
                    }
                }
                Msg::Snapshot { root, snap } => {
                    if self.snapping.remove(&root) == Some(true) {
                        self.snapshot(root.clone());
                    }
                    if let Some(s) = snap {
                        self.snaps.insert(root.clone(), Arc::new(s));
                    }
                    for i in 0..self.panes.len() {
                        if self.panes[i].tab().repo.as_ref() == Some(&root) {
                            self.timeline(i);
                        }
                    }
                }
                Msg::Timeline { tab, ticket, dir, head, commits, refs } => {
                    if let Some((_, tab)) = self.find_tab(tab)
                        && tab.dir == dir
                        && tab.walk.is(ticket)
                    {
                        (tab.commits, tab.refs) = (commits, refs);
                        tab.commits_for = Some((dir, head));
                    }
                }
                Msg::FileIndex { root, files } => {
                    if let Some(Overlay::Palette(p)) = &mut self.overlay
                        && p.root == root
                    {
                        p.files = Some(files);
                    }
                }
                Msg::Gone { root, items } => {
                    if let Some(Overlay::Palette(p)) = &mut self.overlay
                        && p.root == root
                        && p.mode == Mode::Deleted
                    {
                        p.files = Some(items.iter().map(|d| d.path.display().to_string()).collect());
                        p.gone = items;
                    }
                }
                Msg::Hits { ticket, hits } => {
                    if let Some(Overlay::Palette(p)) = &mut self.overlay
                        && p.ticket == ticket
                    {
                        p.hits = hits;
                    }
                }
                Msg::Repos { ticket, rows } if self.tools_run.is(ticket) => self.tools.repos = Some(rows),
                Msg::Junk { ticket, found } if self.tools_run.is(ticket) => {
                    self.tools.checked = found
                        .iter()
                        .filter(|j| j.blocked.is_none() && j.idle_days >= 30)
                        .map(|j| j.path.clone())
                        .collect();
                    self.tools.junk = Some(found);
                }
                Msg::OpDone { id, result } => self.op_done(id, result),
                Msg::DiskChanged(paths) => {
                    let set = &mut self.dirty.get_or_insert_with(|| (Instant::now(), HashSet::new())).1;
                    set.extend(paths);
                }
                other => self.inspector.accept(ctx, other),
            }
        }
        if let Some((since, _)) = &self.dirty {
            const SETTLE: Duration = Duration::from_millis(200);
            if since.elapsed() < SETTLE {
                ctx.request_repaint_after(SETTLE);
            } else {
                let (_, paths) = self.dirty.take().unwrap_or((Instant::now(), HashSet::new()));
                self.disk_changed(&paths);
            }
        }
    }

    fn disk_changed(&mut self, paths: &HashSet<PathBuf>) {
        for p in paths.iter().flat_map(|p| p.ancestors()) {
            self.sizes.remove(p);
        }
        for i in 0..self.panes.len() {
            let tab = self.panes[i].tab();
            let (dir, repo) = (tab.dir.clone(), tab.repo.clone());
            let here = paths.iter().any(|p| p.parent() == Some(&dir) || *p == dir);
            if here && tab.past.is_none() {
                self.load(i);
            }
            if let Some(root) = repo
                && paths.iter().any(|p| p.starts_with(&root) && p.extension().is_none_or(|e| e != "lock"))
            {
                self.snapshot(root);
            }
        }
    }

    fn refresh(&mut self) {
        self.sizes.clear();
        for i in 0..self.panes.len() {
            self.load(i);
            if let Some(root) = self.panes[i].tab().repo.clone() {
                self.snapshot(root);
            }
        }
        self.read_ops();
    }

    // Navigation

    fn go(&mut self, pane: usize, to: Spot, remember: bool) {
        self.view = View::Files;
        self.active = pane;
        let tab = self.panes[pane].tab_mut();
        let from: Spot = (tab.dir.clone(), tab.past.clone());
        if from.0 == to.0 && from.1.as_ref().map(|c| &c.id) == to.1.as_ref().map(|c| &c.id) {
            return;
        }
        if remember {
            // Scrubbing is one step of history, however many commits it crosses.
            let scrub = from.0 == to.0 && from.1.is_some() && to.1.is_some();
            if !scrub {
                tab.back.push(from.clone());
            }
            tab.forward.clear();
        }
        if from.0 != to.0 {
            self.thumbs.get_mut().leave();
            (tab.rows, tab.shown) = (vec![], vec![]);
            tab.selected.clear();
            tab.filter.clear();
            tab.commits.clear();
            (tab.cursor, tab.anchor, tab.commits_for, tab.error) = (None, None, None, None);
            // Going up leaves the cursor on the folder you came from.
            if from.0.parent() == Some(&to.0) {
                tab.select_next = vec![name_of(&from.0)];
            }
            if to.1.is_none() {
                tab.repo = None;
            }
        }
        (tab.dir, tab.past) = to;
        self.load(pane);
    }

    fn go_dir(&mut self, pane: usize, dir: PathBuf) {
        let tab = self.panes[pane].tab();
        // The past belongs to one repository; leaving it means coming back to now.
        let inside = tab.repo.as_ref().is_some_and(|r| dir.starts_with(r));
        let past = tab.past.clone().filter(|_| inside);
        self.go(pane, (dir, past), true);
    }

    fn open_row(&mut self, pane: usize, name: &str) {
        let tab = self.panes[pane].tab();
        let Some(row) = tab.row(name) else { return };
        let (path, past) = (row.entry.path.clone(), tab.past.is_some());
        if row.entry.enterable {
            self.go_dir(pane, path);
        } else if past {
            self.cfg.inspector = true;
        } else if let Err(e) = open::that_detached(&path) {
            self.say(format!("Could not open {name}: {e}"), true, None);
        }
    }

    fn step_time(&mut self, older: bool) {
        let tab = self.tab();
        let n = tab.commits.len();
        let to = match (tab.moment(), older) {
            (None, true) if n > 0 => Some(0),
            (Some(i), true) => Some((i + 1).min(n.saturating_sub(1))),
            (Some(i), false) if i > 0 => Some(i - 1),
            _ => None,
        };
        let past = to.and_then(|i| tab.commits.get(i).cloned());
        let dir = tab.dir.clone();
        self.go(self.active, (dir, past), true);
    }

    // Operations

    fn op(
        &mut self,
        label: impl Into<String>,
        job: impl FnOnce(&Journal, &Progress) -> Result<Done, Failure> + Send + 'static,
    ) {
        let id = self.id();
        let progress = Arc::new(Progress::default());
        self.busy.push(Busy { id, label: label.into(), progress: progress.clone(), since: Instant::now() });
        let journal = self.journal.clone();
        self.w.spawn(move || Msg::OpDone { id, result: job(&journal, &progress) });
    }

    fn op_done(&mut self, id: u64, result: Result<Done, Failure>) {
        self.busy.retain(|b| b.id != id);
        if let Ok(Done::Undid(op)) = &result {
            // Show what came back.
            for step in &op.steps {
                if let ops::Step::Move { from, .. } = step {
                    for p in self.panes.iter_mut().filter(|p| from.parent() == Some(&p.tab().dir)) {
                        p.tab_mut().select_next.push(name_of(from));
                    }
                }
            }
        }
        self.refresh();
        match result {
            Ok(Done::Op(id)) => {
                let title = self.ops.iter().find(|o| o.id == id).map(|o| o.title.clone()).unwrap_or_default();
                self.say(title, false, Some(id));
            }
            Ok(Done::Undid(op)) => self.say(format!("Undid: {}", op.title), false, None),
            Ok(Done::Redid(t)) => self.say(format!("Redid: {t}"), false, None),
            Ok(Done::Copied { text, note }) => {
                self.w.sender().1.copy_text(text);
                self.say(note, false, None);
            }
            Ok(Done::Said(t)) => self.say(t, false, None),
            Err(Failure { text, edited: Some(id) }) => self.overlay = Some(Overlay::Edited { id, text }),
            Err(f) => self.say(f.text, true, None),
        }
        if self.view != View::Files {
            self.scan();
        }
    }

    fn transfer(&mut self, paths: Vec<PathBuf>, dest: PathBuf, moving: bool, past: Past, clash: Clash) {
        // Dropping something where it already is means nothing.
        if moving && paths.iter().all(|p| p.parent() == Some(&dest)) {
            return;
        }
        if clash == Clash::Refuse {
            let taken: Vec<String> = paths
                .iter()
                .filter(|p| past.is_some() || p.parent() != Some(&dest))
                .filter_map(|p| p.file_name())
                .filter(|n| ops::exists(&dest.join(n)))
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            if !taken.is_empty() {
                self.overlay = Some(Overlay::Clash { paths, dest, moving, past, taken });
                return;
            }
        }
        self.select_after(&dest, paths.iter().map(|p| name_of(p)).collect());
        let label = if moving { "Moving" } else { "Copying" };
        if let Some((root, id)) = past {
            let rels: Vec<PathBuf> = paths.iter().filter_map(|p| p.strip_prefix(&root).ok()).map(Into::into).collect();
            return self.op(label, move |j, p| {
                actions::copy_from_past(j, &root, &id, &rels, &dest, clash, p).map(Done::Op).map_err(fail)
            });
        }
        self.op(label, move |j, p| {
            let act = if moving { actions::move_to } else { actions::copy };
            act(j, &paths, &dest, clash, p).map(Done::Op).map_err(fail)
        });
    }

    fn select_after(&mut self, dir: &Path, names: Vec<String>) {
        for p in &mut self.panes {
            if p.tab().dir == dir {
                p.tab_mut().select_next = names.clone();
            }
        }
    }

    fn undo(&mut self, id: Option<u64>, force: bool) {
        let id = id.or_else(|| self.journal.ops().ok()?.iter().rev().find(|o| o.can_undo()).map(|o| o.id));
        let Some(id) = id else { return self.say("Nothing to undo", false, None) };
        self.toast = None;
        self.op("Undoing", move |j, _| match j.undo(Some(id), force) {
            Ok(op) => Ok(Done::Undid(op)),
            Err(e @ Error::Changed(_)) => Err(Failure { text: e.to_string(), edited: Some(id) }),
            Err(e) => Err(fail(e)),
        });
    }

    fn scan(&mut self) {
        let ticket = self.tools_run.next();
        let (root, latest) = (self.tools.root.clone(), self.tools_run.clone());
        match self.view {
            View::Repos => self.w.spawn(move || {
                let found = git::find_repos(&root, 6);
                let rows =
                    found.iter().take_while(|_| latest.is(ticket)).filter_map(|r| git::summarize(r).ok()).collect();
                Msg::Repos { ticket, rows }
            }),
            View::Reclaim => {
                self.w.spawn(move || Msg::Junk { ticket, found: reclaim::scan(&root, &|| latest.is(ticket)) })
            }
            View::History => {
                self.read_ops();
                self.tools.vault = Some(self.journal.vault_size());
            }
            View::Files => {}
        }
    }

    fn run(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let here = self.tab().dir.clone();
        let in_past = self.tab().past.is_some();
        if in_past
            && matches!(
                cmd,
                Cmd::Trash
                    | Cmd::Cut
                    | Cmd::Copy
                    | Cmd::Paste(_)
                    | Cmd::Rename
                    | Cmd::NewItem(_)
                    | Cmd::Extract
                    | Cmd::Compress
                    | Cmd::Discard
                    | Cmd::Hash
            )
        {
            return self.say(
                "The past is read-only. Press Ctrl+R to restore the selection, or Esc to come back",
                false,
                None,
            );
        }
        match cmd {
            Cmd::Focus(p) => self.active = p.min(self.panes.len() - 1),
            Cmd::Go(p, dir) => self.go_dir(p, dir),
            Cmd::GoHere(dir) => self.go(self.active, (dir, None), true),
            Cmd::Address(p, text) => self.address(p, &text),
            Cmd::EditAddress(p) => {
                let text = self.panes[p].tab().dir.display().to_string();
                self.active = p;
                let id = Id::unique(("address", p));
                overlay::select(ctx, id, text.chars().count());
                self.panes[p].address = Some(text);
                ctx.memory_mut(|m| m.request_focus(id));
            }
            Cmd::Open(p, name) => self.open_row(p, &name),
            Cmd::OpenTab(dir) => self.new_tab(dir),
            Cmd::Reveal(path, edit) => {
                if edit {
                    return self.edit(&[path]);
                }
                let dir = path.parent().unwrap_or(&here).to_path_buf();
                self.view = View::Files;
                let same = dir == here && !in_past;
                if !same {
                    self.go(self.active, (dir, None), true);
                }
                self.tab_mut().select_next = vec![name_of(&path)];
                self.load(self.active);
            }
            Cmd::Back | Cmd::Forward => {
                let back = matches!(cmd, Cmd::Back);
                let tab = self.tab_mut();
                let now = (tab.dir.clone(), tab.past.clone());
                let (from, to) =
                    if back { (&mut tab.back, &mut tab.forward) } else { (&mut tab.forward, &mut tab.back) };
                if let Some(spot) = from.pop() {
                    to.push(now);
                    self.go(self.active, spot, false);
                }
            }
            Cmd::Up => {
                if let Some(up) = here.parent() {
                    self.go_dir(self.active, up.into());
                }
            }
            Cmd::Seek(p, past) => {
                let dir = self.panes[p].tab().dir.clone();
                self.go(p, (dir, past), true);
            }
            Cmd::SeekRev(p, rev) => {
                let tab = self.panes[p].tab();
                let (dir, Some(root)) = (tab.dir.clone(), tab.repo.clone()) else { return };
                match git::resolve(&root, &rev) {
                    Ok(c) => self.go(p, (dir, Some(c)), true),
                    Err(_) => self.say(format!("No branch, tag or commit called \u{201c}{rev}\u{201d}"), true, None),
                }
            }
            Cmd::Unearth(path, last) => {
                let Some(dir) = path.parent() else { return };
                self.go(self.active, (dir.into(), Some(last)), true);
                self.tab_mut().select_next = vec![name_of(&path)];
                self.cfg.inspector = true;
                self.say("This is the last commit that had it. Ctrl+R brings it back", false, None);
            }
            Cmd::Hash => {
                let paths = self.tab().paths();
                let [file] = &paths[..] else { return self.say("Select one file", false, None) };
                if file.is_dir() {
                    return self.say("Select a file, not a folder", false, None);
                }
                let file = file.clone();
                self.op("Hashing", move |_, p| {
                    let text = size::sha256(&file, p).map_err(fail)?;
                    Ok(Done::Copied { note: format!("Copied SHA-256 {text}"), text })
                });
            }
            Cmd::Older => self.step_time(true),
            Cmd::Newer => self.step_time(false),
            Cmd::NewTab => self.new_tab(here),
            Cmd::CloseThisTab => self.close_tab(self.active, self.panes[self.active].active),
            Cmd::CloseTab(p, i) => self.close_tab(p, i),
            Cmd::SelectTab(p, i) => {
                self.active = p;
                self.panes[p].active = i.min(self.panes[p].tabs.len() - 1);
                self.load(p);
            }
            Cmd::Refresh => self.refresh(),
            Cmd::Rearrange(p) => self.arrange(p),
            Cmd::Sort(key) => {
                // Sizes and dates are most useful biggest and newest first.
                let first = matches!(key, SortKey::Size | SortKey::Modified);
                self.cfg.descending = if self.cfg.sort == key { !self.cfg.descending } else { first };
                self.cfg.sort = key;
                self.arrange_all();
            }
            Cmd::ToggleHidden => {
                self.cfg.hidden = !self.cfg.hidden;
                self.arrange_all();
            }
            Cmd::ToggleDual => {
                if self.panes.len() == 2 {
                    self.panes.remove(1 - self.active);
                    self.active = 0;
                } else {
                    let id = self.id();
                    self.panes.push(Pane::new(Tab::new(id, here)));
                    self.active = 1;
                    self.load(1);
                }
                self.view = View::Files;
            }
            Cmd::ToggleInspector => self.cfg.inspector = !self.cfg.inspector,
            Cmd::Look(l) => {
                self.cfg.look = l;
                self.pick_theme(ctx);
            }
            Cmd::View(v) => {
                self.view = if self.view == v { View::Files } else { v };
                self.tools = Tools { root: here, ..Default::default() };
                self.scan();
            }
            Cmd::Palette(mode) => {
                let root = self.tab().repo.clone().unwrap_or(here);
                if mode == Mode::Deleted {
                    if self.tab().repo.is_none() {
                        return self.say("Open a folder in a Git repository first", false, None);
                    }
                    let root = root.clone();
                    self.w.spawn(move || Msg::Gone {
                        items: git::deleted(&root, MAX_FILES, &|| true).unwrap_or_default(),
                        root,
                    });
                }
                if mode == Mode::Files {
                    let root = root.clone();
                    self.w.spawn(move || Msg::FileIndex { files: search::files(&root, MAX_FILES, &|| true), root });
                }
                self.overlay = Some(Overlay::Palette(Palette::new(mode, root)));
            }
            Cmd::Cut | Cmd::Copy => {
                let paths = self.tab().paths();
                if !paths.is_empty() {
                    let files = (paths, matches!(cmd, Cmd::Cut));
                    #[cfg(windows)]
                    if let Err(e) = clip::put(&files) {
                        self.say(format!("The clipboard is in use by another program: {e}"), true, None);
                    }
                    #[cfg(not(windows))]
                    ctx.copy_text(lines(&files.0));
                    self.clipboard = Some(files);
                }
            }
            Cmd::Paste(text) => {
                if let Some((paths, moving)) = clip::get() {
                    if moving {
                        clip::clear();
                    }
                    self.clipboard = None;
                    return self.transfer(paths, here, moving, None, Clash::Refuse);
                }
                let ours =
                    self.clipboard.clone().filter(|(p, _)| text.is_empty() || lines(p) == text.replace("\r\n", "\n"));
                if let Some((paths, moving)) = ours {
                    if moving {
                        self.clipboard = None;
                    }
                    return self.transfer(paths, here, moving, None, Clash::Refuse);
                }
                // Paths copied from a terminal or editor paste as files too.
                let paths: Vec<PathBuf> = text.lines().map(|l| l.trim().trim_matches('"').into()).collect();
                if !paths.is_empty() && paths.iter().all(|p: &PathBuf| p.is_absolute() && ops::exists(p)) {
                    self.transfer(paths, here, false, None, Clash::Refuse);
                }
            }
            Cmd::Drop { paths, dest, copy } => self.transfer(paths, dest, !copy, None, Clash::Refuse),
            Cmd::Transfer { paths, dest, moving, past, clash } => self.transfer(paths, dest, moving, past, clash),
            Cmd::Trash => {
                let paths = self.tab().paths();
                if !paths.is_empty() {
                    // Leaves the cursor on the neighbour, so deleting a few in a row flows.
                    let tab = self.tab_mut();
                    let names: Vec<&str> = tab.shown.iter().map(|&i| tab.rows[i].entry.name.as_str()).collect();
                    let last = names.iter().rposition(|n| tab.selected.contains(*n)).unwrap_or(0);
                    let next =
                        names[last..].iter().chain(names[..last].iter().rev()).find(|n| !tab.selected.contains(**n));
                    tab.select_next = next.map(|n| n.to_string()).into_iter().collect();
                    self.op("Deleting", move |j, p| actions::trash(j, &paths, p).map(Done::Op).map_err(fail));
                }
            }
            Cmd::Rename => {
                let paths = self.tab().paths();
                self.overlay = match &paths[..] {
                    [] => None,
                    [one] => Some(Overlay::Name(NameBox {
                        text: name_of(one),
                        what: NameFor::Rename(one.clone()),
                        fresh: true,
                    })),
                    _ => Some(Overlay::Bulk(Bulk::new(paths))),
                };
            }
            Cmd::RenameTo(path, name) => {
                if name == name_of(&path) {
                    return;
                }
                self.select_after(&here, vec![name.clone()]);
                self.op("Renaming", move |j, _| actions::rename_one(j, &path, &name).map(Done::Op).map_err(fail));
            }
            Cmd::RenameAll(plans) => {
                self.select_after(&here, plans.iter().map(|p| name_of(&p.to)).collect());
                self.op("Renaming", move |j, _| actions::rename_all(j, &plans).map(Done::Op).map_err(fail));
            }
            Cmd::NewItem(folder) => {
                let text = if folder { "New folder" } else { "untitled.txt" }.into();
                self.overlay =
                    Some(Overlay::Name(NameBox { text, what: NameFor::New { dir: here, folder }, fresh: true }));
            }
            Cmd::Create(path, folder) => {
                self.select_after(&here, vec![name_of(&path)]);
                self.op("Creating", move |j, _| actions::create(j, &path, folder).map(Done::Op).map_err(fail));
            }
            Cmd::Restore => self.restore(),
            Cmd::ToggleGrid => {
                self.cfg.grid = !self.cfg.grid;
                self.tab_mut().reveal = true;
            }
            Cmd::ToggleSizes => {
                self.cfg.folder_sizes = !self.cfg.folder_sizes;
                self.refresh();
            }
            Cmd::Compare => self.toggle_compare(ctx),
            Cmd::PickDifferences => {
                if !self.comparing {
                    return self.say("Compare two panes first, with Ctrl+Shift+D", false, None);
                }
                let differ = |n: &String| self.verdicts.get(n).is_some_and(|v| *v != Verdict::Same);
                let tab = self.panes[self.active].tab_mut();
                tab.selected =
                    tab.shown.iter().map(|&i| tab.rows[i].entry.name.clone()).filter(|n| differ(n)).collect();
            }
            Cmd::ToOther => self.copy_to_other(),
            Cmd::Extract => {
                let paths = self.tab().paths();
                let [file] = &paths[..] else { return self.say("Select one archive to extract", false, None) };
                let file = file.clone();
                self.op("Extracting", move |j, p| actions::extract(j, &file, p).map(Done::Op).map_err(fail));
            }
            Cmd::Compress => {
                let paths = self.tab().paths();
                if !paths.is_empty() {
                    self.op("Compressing", move |j, p| actions::compress(j, &paths, p).map(Done::Op).map_err(fail));
                }
            }
            Cmd::Discard => {
                let paths = self.tab().paths();
                let Some(root) = self.tab().repo.clone() else {
                    return self.say("This folder is not in a Git repository", false, None);
                };
                self.op("Discarding", move |j, p| actions::discard(j, &root, &paths, p).map(Done::Op).map_err(fail));
            }
            Cmd::Undo => self.undo(None, false),
            Cmd::UndoId(id, force) => self.undo(Some(id), force),
            Cmd::Redo => self.op("Redoing", |j, _| j.redo().map(|o| Done::Redid(o.title)).map_err(fail)),
            Cmd::Purge => self.op("Emptying the vault", |j, _| {
                let freed = j.purge(Duration::from_secs(30 * 86_400)).map_err(fail)?;
                Ok(Done::Said(format!("Freed {}", human_size(freed))))
            }),
            Cmd::AskReclaim(bytes, count) => self.overlay = Some(Overlay::Reclaim { bytes, count }),
            Cmd::ReclaimNow => {
                let checked = &self.tools.checked;
                let junk: Vec<_> =
                    self.tools.junk.iter().flatten().filter(|j| checked.contains(&j.path)).cloned().collect();
                self.op("Deleting build folders", move |j, _| {
                    let (freed, refused) = actions::reclaim(j, &junk);
                    let kept = refused.first().map(|e| format!(". Kept {}: {e}", refused.len())).unwrap_or_default();
                    Ok(Done::Said(format!("Freed {}{kept}", human_size(freed))))
                });
            }
            Cmd::Editor => {
                let paths = self.tab().paths();
                let paths = if paths.is_empty() { vec![here] } else { paths };
                self.edit(&paths);
            }
            Cmd::Terminal => {
                if let Err(e) = terminal(&here) {
                    self.say(format!("Could not open a terminal: {e}"), true, None);
                }
            }
            Cmd::CopyAs(how) => {
                let paths = self.tab().paths();
                let paths = if paths.is_empty() { vec![here] } else { paths };
                let text: Option<Vec<String>> = paths.iter().map(|p| paths::spell(p, how)).collect();
                match text {
                    Some(t) => {
                        self.say(format!("Copied {}", t.first().cloned().unwrap_or_default()), false, None);
                        ctx.copy_text(t.join("\n"));
                    }
                    None => self.say("That spelling does not exist for this path", true, None),
                }
            }
            Cmd::Pin(p) => {
                if !self.cfg.pins.contains(&p) {
                    self.cfg.pins.push(p);
                }
            }
            Cmd::Unpin(p) => self.cfg.pins.retain(|x| *x != p),
        }
    }

    fn toggle_compare(&mut self, ctx: &egui::Context) {
        self.comparing = !self.comparing;
        if !self.comparing {
            self.inspector.page = Page::Preview;
            return;
        }
        if self.panes.len() == 1 {
            self.run(ctx, Cmd::ToggleDual);
        }
        self.view = View::Files;
        self.compared = None;
        self.verdicts.clear();
        self.inspector.page = Page::Changes;
        self.say("Comparing. Either pane can show another folder, commit or branch", false, None);
    }

    fn copy_to_other(&mut self) {
        if self.panes.len() != 2 {
            return self.say("Open a second pane first, with Ctrl+D", false, None);
        }
        let (tab, other) = (self.tab(), self.panes[1 - self.active].tab());
        if other.past.is_some() {
            return self.say("The other pane shows the past, which is read-only", false, None);
        }
        let past = tab.past.as_ref().zip(tab.repo.clone()).map(|(c, root)| (root, c.id.clone()));
        let (paths, dest) = (tab.paths(), other.dir.clone());
        if paths.is_empty() {
            return self.say("Select something to copy", false, None);
        }
        self.transfer(paths, dest, false, past, Clash::Refuse);
    }

    fn restore(&mut self) {
        let tab = self.tab();
        let (Some(c), Some(root)) = (tab.past.clone(), tab.repo.clone()) else { return };
        let paths = tab.paths();
        match &paths[..] {
            [] => self.say("Select something to restore", false, None),
            [one] => {
                let Ok(rel) = one.strip_prefix(&root).map(Path::to_path_buf) else { return };
                self.op("Restoring", move |j, p| {
                    actions::restore(j, &root, &c.id, &rel, p).map(Done::Op).map_err(fail)
                });
            }
            _ => self.op("Restoring", move |j, p| {
                let mut last = 0;
                for path in &paths {
                    let rel = path.strip_prefix(&root).unwrap_or(path);
                    last = actions::restore(j, &root, &c.id, rel, p).map_err(fail)?;
                }
                Ok(if last > 0 {
                    Done::Said(format!("Restored {} items from {}", paths.len(), c.short()))
                } else {
                    Done::Op(last)
                })
            }),
        }
    }

    fn address(&mut self, pane: usize, text: &str) {
        let home = || self.places.first().map(|p| p.2.clone()).unwrap_or_default();
        let path = match text.strip_prefix('~') {
            Some(rest) => home().join(rest.trim_start_matches(['/', '\\'])),
            None => self.panes[pane].tab().dir.join(text),
        };
        if path.is_dir() {
            let clean = path.components().collect();
            self.go(pane, (clean, None), true);
        } else if path.is_file() {
            self.active = pane;
            let ctx = self.w.sender().1;
            self.run(&ctx, Cmd::Reveal(path, false));
        } else {
            self.say(format!("There is no {}", path.display()), true, None);
        }
    }

    fn new_tab(&mut self, dir: PathBuf) {
        let id = self.id();
        self.view = View::Files;
        let pane = &mut self.panes[self.active];
        pane.tabs.insert(pane.active + 1, Tab::new(id, dir));
        pane.active += 1;
        self.load(self.active);
    }

    fn close_tab(&mut self, p: usize, i: usize) {
        if self.panes[p].tabs.len() == 1 {
            if self.panes.len() == 2 {
                self.panes.remove(p);
                self.active = 0;
            }
            return;
        }
        let pane = &mut self.panes[p];
        pane.tabs.remove(i);
        if pane.active >= i {
            pane.active = pane.active.saturating_sub(1);
        }
        self.load(p);
    }

    fn arrange(&mut self, p: usize) {
        let (hidden, sort, desc) = (self.cfg.hidden, self.cfg.sort, self.cfg.descending);
        self.panes[p].tab_mut().arrange(hidden, sort, desc);
    }

    fn arrange_all(&mut self) {
        (0..self.panes.len()).for_each(|p| self.arrange(p));
    }

    fn edit(&mut self, paths: &[PathBuf]) {
        let editor = self.cfg.editor.clone();
        if let Err(e) = detach(std::process::Command::new(&editor).args(paths)) {
            self.say(format!("Could not start {editor}: {e}. Set \"editor\" in app.json"), true, None);
        }
    }

    // Keyboard

    fn keys(&mut self, ctx: &egui::Context, out: &mut Vec<Cmd>) {
        const CMD: Modifiers = Modifiers::COMMAND;
        const SHIFT: Modifiers = Modifiers::SHIFT;
        const ALT: Modifiers = Modifiers::ALT;
        let typing = ctx.memory(|m| m.focused().is_some());
        if self.overlay.is_some() || egui::Popup::is_any_open(ctx) {
            return;
        }
        let shortcuts = [
            (CMD | SHIFT, Key::P, Cmd::Palette(Mode::Commands)),
            (CMD | SHIFT, Key::D, Cmd::Compare),
            (CMD, Key::G, Cmd::ToggleGrid),
            (Modifiers::NONE, Key::F6, Cmd::ToOther),
            (CMD | SHIFT, Key::F, Cmd::Palette(Mode::Text)),
            (CMD | SHIFT, Key::O, Cmd::Palette(Mode::Deleted)),
            (CMD | SHIFT, Key::Z, Cmd::View(View::History)),
            (CMD | SHIFT, Key::N, Cmd::NewItem(true)),
            (CMD, Key::P, Cmd::Palette(Mode::Files)),
            (CMD, Key::T, Cmd::NewTab),
            (CMD, Key::W, Cmd::CloseThisTab),
            (CMD, Key::D, Cmd::ToggleDual),
            (CMD, Key::H, Cmd::ToggleHidden),
            (CMD, Key::N, Cmd::NewItem(false)),
            (CMD, Key::E, Cmd::Editor),
            (CMD, Key::R, Cmd::Restore),
            (CMD, Key::Backtick, Cmd::Terminal),
            (CMD, Key::L, Cmd::EditAddress(self.active)),
            (Modifiers::NONE, Key::F5, Cmd::Refresh),
            (Modifiers::NONE, Key::F2, Cmd::Rename),
            (ALT, Key::ArrowLeft, Cmd::Back),
            (ALT, Key::ArrowRight, Cmd::Forward),
            (ALT, Key::ArrowUp, Cmd::Up),
            (ALT, Key::Comma, Cmd::Older),
            (ALT, Key::Period, Cmd::Newer),
        ];
        ctx.input_mut(|i| {
            for (m, k, cmd) in shortcuts {
                if i.consume_key(m, k) {
                    out.push(cmd);
                }
            }
        });
        if typing {
            return;
        }
        // A step up or down is a whole line in the grid.
        let line = self.tab().columns as isize;
        let page = ((ctx.content_rect().height() - 220.0) / theme::ROW).max(1.0) as isize;
        let (active, enter_name) = (self.active, self.tab().cursor.clone());
        if ctx.input(|i| i.modifiers.ctrl) {
            self.ctrl.0 = Some(Instant::now());
        }
        let mut letters = String::new();
        ctx.input_mut(|i| {
            for (k, by) in [
                (Key::ArrowDown, line),
                (Key::ArrowUp, -line),
                (Key::ArrowRight, isize::from(line > 1)),
                (Key::ArrowLeft, -isize::from(line > 1)),
                (Key::PageDown, page),
                (Key::PageUp, -page),
                (Key::Home, isize::MIN / 2),
                (Key::End, isize::MAX / 2),
            ] {
                if by == 0 {
                    continue;
                }
                let tab = self.panes[active].tab_mut();
                for _ in 0..i.count_and_consume_key(SHIFT, k) {
                    tab.step(by, true);
                }
                for _ in 0..i.count_and_consume_key(Modifiers::NONE, k) {
                    tab.step(by, false);
                }
            }
            if i.consume_key(Modifiers::NONE, Key::Enter)
                && let Some(name) = enter_name
            {
                out.push(Cmd::Open(active, name));
            }
            if i.consume_key(CMD, Key::A) {
                let tab = self.panes[active].tab_mut();
                tab.selected = tab.shown.iter().map(|&i| tab.rows[i].entry.name.clone()).collect();
            }
            if i.consume_key(Modifiers::NONE, Key::Tab) && self.panes.len() == 2 {
                out.push(Cmd::Focus(1 - active));
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                if self.view != View::Files {
                    out.push(Cmd::View(self.view));
                } else if self.panes[active].tab().past.is_some() {
                    out.push(Cmd::Seek(active, None));
                } else {
                    self.panes[active].tab_mut().selected.clear();
                }
            }
            for (m, k, cmd) in [
                (Modifiers::NONE, Key::Backspace, Cmd::Up),
                (Modifiers::NONE, Key::Delete, Cmd::Trash),
                (Modifiers::NONE, Key::Space, Cmd::ToggleInspector),
                (CMD | SHIFT, Key::C, Cmd::CopyAs(CopyAs::Native)),
                (CMD, Key::Z, Cmd::Undo),
                (CMD, Key::Y, Cmd::Redo),
            ] {
                if i.consume_key(m, k) {
                    out.push(cmd);
                }
            }
            for e in &i.events {
                match e {
                    Event::Copy => out.push(Cmd::Copy),
                    Event::Cut => out.push(Cmd::Cut),
                    Event::Paste(t) => {
                        self.ctrl.1 = true;
                        out.push(Cmd::Paste(t.clone()));
                    }
                    // Files copied in Explorer have no text, so egui says nothing about that Ctrl+V.
                    Event::Key { key: Key::V, pressed: false, .. } if cfg!(windows) => {
                        let held = self.ctrl.0.is_some_and(|t| t.elapsed() < Duration::from_millis(400));
                        if !std::mem::take(&mut self.ctrl.1) && held {
                            out.push(Cmd::Paste(String::new()));
                        }
                    }
                    Event::Text(t) if !i.modifiers.command && !i.modifiers.alt && t != " " => letters.push_str(t),
                    _ => {}
                }
            }
        });
        if letters == "/" {
            ctx.memory_mut(|m| m.request_focus(Id::unique(("filter", active))));
        } else if !letters.is_empty() {
            let fresh = self.typed.1.is_none_or(|t| t.elapsed() > Duration::from_millis(900));
            if fresh {
                self.typed.0.clear();
            }
            self.typed.0.push_str(&letters);
            self.typed.1 = Some(Instant::now());
            let text = self.typed.0.clone();
            self.tab_mut().jump(&text);
        }
    }

    // Layout

    fn sidebar(&mut self, ui: &mut Ui, out: &mut Vec<Cmd>) {
        let t = self.t;
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.add_space(10.0);
        let here = self.tab().dir.clone();
        let files = self.view == View::Files;
        egui::ScrollArea::vertical().max_height(ui.available_height() - 44.0).auto_shrink(false).show(ui, |ui| {
            for (g, name, path) in &self.places {
                if side(ui, t, g, name, files && here == *path, "").clicked() {
                    out.push(Cmd::GoHere(path.clone()));
                }
            }
            section(ui, t, "Pinned");
            if self.cfg.pins.is_empty() {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
                clipped(
                    ui,
                    r.left_center() + vec2(18.0, 0.0),
                    r.width() - 24.0,
                    "Right-click a folder to pin it",
                    body(12.0),
                    t.faint,
                );
            }
            for path in &self.cfg.pins {
                let r = side(ui, t, icon::PUSH_PIN, &name_of(path), files && here == *path, "");
                if r.clicked() {
                    out.push(Cmd::GoHere(path.clone()));
                }
                r.context_menu(|ui| {
                    if ui.button("Unpin").clicked() {
                        out.push(Cmd::Unpin(path.clone()));
                        ui.close();
                    }
                });
            }
            section(ui, t, "Tools");
            let undoable = self.ops.iter().filter(|o| o.can_undo()).count();
            let count = if undoable > 0 { undoable.to_string() } else { String::new() };
            for (g, name, view, note) in [
                (icon::CLOCK_COUNTER_CLOCKWISE, "Undo history", View::History, count.as_str()),
                (icon::CLOUD_SLASH, "Only on this machine", View::Repos, ""),
                (icon::BROOM, "Reclaim space", View::Reclaim, ""),
            ] {
                if side(ui, t, g, name, self.view == view, note).clicked() {
                    out.push(Cmd::View(view));
                }
            }
        });
        let bar =
            Rect::from_min_size(pos2(ui.max_rect().left() + 10.0, ui.max_rect().bottom() - 38.0), vec2(30.0, 30.0));
        let (g, next) = if t.dark { (icon::SUN, Look::Light) } else { (icon::MOON, Look::Dark) };
        if glyph(ui, &t, bar, g, true, "Switch theme") {
            out.push(Cmd::Look(next));
        }
        if glyph(ui, &t, bar.translate(vec2(34.0, 0.0)), icon::COLUMNS, true, "Two panes  Ctrl+D") {
            out.push(Cmd::ToggleDual);
        }
        if glyph(ui, &t, bar.translate(vec2(68.0, 0.0)), icon::SIDEBAR_SIMPLE, true, "Inspector  Space") {
            out.push(Cmd::ToggleInspector);
        }
        let g = if self.cfg.grid { icon::LIST } else { icon::SQUARES_FOUR };
        if glyph(ui, &t, bar.translate(vec2(136.0, 0.0)), g, true, "Grid or list  Ctrl+G") {
            out.push(Cmd::ToggleGrid);
        }
        if glyph(ui, &t, bar.translate(vec2(102.0, 0.0)), icon::COMMAND, true, "All commands  Ctrl+Shift+P") {
            out.push(Cmd::Palette(Mode::Commands));
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let t = self.t;
        ui.horizontal_centered(|ui| {
            ui.add_space(12.0);
            ui.style_mut().override_font_id = Some(body(12.0));
            let tab = self.tab();
            if let Some(s) = tab.repo.as_ref().and_then(|r| self.snaps.get(r)) {
                ui.colored_label(t.dim, format!("{}  {}", icon::GIT_BRANCH, s.branch));
                if s.has_upstream && (s.ahead > 0 || s.behind > 0) {
                    ui.colored_label(
                        t.dim,
                        format!("{} {}  {} {}", icon::ARROW_UP, s.ahead, icon::ARROW_DOWN, s.behind),
                    );
                }
                if s.changed > 0 {
                    ui.colored_label(t.blue, format!("{} changed", s.changed));
                }
            }
            right_aligned(ui, |ui| {
                ui.add_space(12.0);
                let picked = tab.picked();
                let bytes: u64 = picked.iter().map(|r| r.entry.size).sum();
                let text = match picked.len() {
                    0 => format!("{} items", tab.shown.len()),
                    n => format!(
                        "{n} of {} selected  {}",
                        tab.shown.len(),
                        if bytes > 0 { human_size(bytes) } else { String::new() }
                    ),
                };
                ui.colored_label(t.dim, text.trim());
                if let Some(b) = self.busy.first().filter(|b| b.since.elapsed() > Duration::from_millis(300)) {
                    let (done, total) = (b.progress.done.load(Relaxed), b.progress.total.load(Relaxed));
                    ui.separator();
                    if ui.link("Cancel").clicked() {
                        b.progress.cancel.store(true, Relaxed);
                    }
                    if total > 0 {
                        let share = done as f32 / total as f32;
                        ui.add(egui::ProgressBar::new(share).desired_width(140.0).desired_height(6.0).fill(t.now));
                    }
                    let what = b.progress.current.lock().map(|c| c.clone()).unwrap_or_default();
                    ui.colored_label(t.dim, format!("{} {what}", b.label));
                    ui.ctx().request_repaint_after(Duration::from_millis(80));
                }
            });
        });
        if !self.busy.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(320));
        }
    }

    fn toasts(&mut self, ctx: &egui::Context, out: &mut Vec<Cmd>) {
        let Some(toast) = &self.toast else { return };
        let left = toast.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(left);
        let t = self.t;
        let mut close = false;
        egui::Area::new(Id::unique("toast"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -44.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let edge = if toast.bad { t.red } else { t.line };
                egui::Frame::new()
                    .fill(t.raised)
                    .stroke(egui::Stroke::new(1.0, edge))
                    .corner_radius(9)
                    .inner_margin(egui::Margin::symmetric(14, 9))
                    .shadow(egui::Shadow {
                        offset: [0, 6],
                        blur: 20,
                        spread: 0,
                        color: egui::Color32::from_black_alpha(70),
                    })
                    .show(ui, |ui| {
                        ui.set_max_width(620.0);
                        ui.horizontal(|ui| {
                            ui.label(&toast.text);
                            if let Some(id) = toast.undo
                                && ui
                                    .add(
                                        egui::Button::new(RichText::new("Undo").font(bold(13.0)).color(t.now))
                                            .frame(false),
                                    )
                                    .clicked()
                            {
                                out.push(Cmd::UndoId(id, false));
                                close = true;
                            }
                            close |=
                                ui.add(egui::Button::new(RichText::new(icon::X).color(t.dim)).frame(false)).clicked();
                        });
                    });
            });
        if close {
            self.toast = None;
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let t = self.t;
        self.receive(&ctx);
        self.check_compare();
        if self.cfg.look == Look::System
            && ctx.input(|i| i.raw.system_theme).is_some_and(|s| (s == egui::Theme::Dark) != t.dark)
        {
            self.pick_theme(&ctx);
        }
        let focused = ctx.input(|i| i.focused);
        if focused && !std::mem::replace(&mut self.was_focused, focused) {
            // Files may have changed deeper down than the watcher looks.
            self.refresh();
        }
        self.was_focused = focused;
        let mut out = Vec::new();
        self.keys(&ctx, &mut out);

        let flat = |c| egui::Frame::new().fill(c);
        egui::Panel::bottom("status").exact_size(28.0).frame(flat(t.panel)).show(ui, |ui| self.status_bar(ui));
        let wide = ctx.content_rect().width();
        if wide > 760.0 {
            egui::Panel::left("side")
                .exact_size(212.0)
                .resizable(false)
                .frame(flat(t.panel))
                .show(ui, |ui| self.sidebar(ui, &mut out));
        }
        if self.cfg.inspector && self.view == View::Files && wide > 940.0 {
            egui::Panel::right("inspector")
                .default_size((wide * 0.32).clamp(300.0, 520.0))
                .size_range(260.0..=900.0)
                .frame(flat(t.panel))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let tab = self.panes[self.active].tab();
                    let sides = self.compared.clone().filter(|_| self.comparing);
                    self.inspector.show(ui, tab, self.active, sides, t, &self.w, &mut out);
                });
        }
        egui::CentralPanel::default().frame(flat(t.bg)).show(ui, |ui| match self.view {
            View::Files => {
                let area = ui.max_rect();
                let n = self.panes.len();
                let w = area.width() / n as f32;
                for i in 0..n {
                    let gap = if i > 0 { 1.0 } else { 0.0 };
                    let min = pos2(area.left() + w * i as f32 + gap, area.top());
                    let rect = Rect::from_min_size(min, vec2(w - gap, area.height()));
                    let tab = self.panes[i].tab();
                    let shared = Shared {
                        t,
                        index: i,
                        focused: self.active == i,
                        dual: n == 2,
                        snap: tab.repo.as_ref().and_then(|r| self.snaps.get(r).cloned()),
                        sort: self.cfg.sort,
                        descending: self.cfg.descending,
                        verdicts: self.comparing.then_some(&self.verdicts),
                        grid: self.cfg.grid,
                        thumbs: &self.thumbs,
                        worker: &self.w,
                        cut: self.clipboard.as_ref().filter(|c| c.1).map_or(&[], |c| &c.0),
                    };
                    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(("pane", i)));
                    child.set_clip_rect(rect);
                    self.panes[i].show(&mut child, &shared, &mut out);
                    if i > 0 {
                        ui.painter().vline(rect.left(), rect.y_range(), egui::Stroke::new(1.0, t.line));
                    }
                }
            }
            view => {
                egui::Frame::new().inner_margin(egui::Margin::symmetric(24, 0)).show(ui, |ui| match view {
                    View::Repos => views::repos(ui, t, &self.tools, &mut out),
                    View::Reclaim => views::reclaim(ui, t, &mut self.tools, &mut out),
                    _ => views::history(ui, t, &self.ops, &self.tools, &mut out),
                });
            }
        });

        if let Some(d) = egui::DragAndDrop::payload::<crate::pane::Dragged>(&ctx)
            && let Some(p) = ctx.pointer_interact_pos()
        {
            let layer = egui::LayerId::new(egui::Order::Tooltip, Id::unique("drag"));
            let copy = ctx.input(|i| i.modifiers.command);
            let what = if d.0.len() == 1 { name_of(&d.0[0]) } else { format!("{} items", d.0.len()) };
            let text = format!("{} {what}", if copy { "Copy" } else { "Move" });
            let painter = ctx.layer_painter(layer);
            let g = painter.layout_no_wrap(text, body(12.5), t.text);
            let r = Rect::from_min_size(p + vec2(14.0, 10.0), g.size() + vec2(18.0, 10.0));
            painter.rect_filled(r, 6.0, t.raised);
            painter.rect_stroke(r, 6.0, egui::Stroke::new(1.0, t.line), egui::StrokeKind::Inside);
            painter.galley(r.min + vec2(9.0, 5.0), g, t.text);
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() && self.tab().past.is_none() {
            out.push(Cmd::Drop { paths: dropped, dest: self.tab().dir.clone(), copy: true });
        }

        if let Some(mut o) = self.overlay.take()
            && !overlay::show(&mut o, &ctx, t, &mut out)
        {
            if let Overlay::Palette(p) = &mut o
                && let Some(query) = p.new_search()
            {
                let (root, latest, ticket) = (p.root.clone(), p.latest.clone(), p.ticket);
                self.w.spawn(move || {
                    let hits =
                        search::grep(&root, &query, false, 200, &|| latest.is(ticket)).map_err(|e| e.to_string());
                    Msg::Hits { ticket, hits }
                });
            }
            self.overlay = Some(o);
        }
        self.toasts(&ctx, &mut out);
        for cmd in out {
            self.run(&ctx, cmd);
            ctx.request_repaint();
        }
    }

    fn save(&mut self, _: &mut dyn eframe::Storage) {
        self.keep();
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.keep();
    }
}

impl App {
    fn keep(&mut self) {
        self.cfg.last_dir = Some(self.tab().dir.clone());
        self.cfg.save();
    }
}

fn side(ui: &mut Ui, t: Theme, g: &str, name: &str, on: bool, note: &str) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 29.0), Sense::click());
    let inner = r.shrink2(vec2(8.0, 1.0));
    if on {
        ui.painter().rect_filled(inner, 6.0, t.now.gamma_multiply(0.16));
    } else if resp.hovered() {
        ui.painter().rect_filled(inner, 6.0, t.raised);
    }
    let font = if on { solid(16.0) } else { body(16.0) };
    ui.painter().text(
        pos2(r.left() + 25.0, r.center().y),
        Align2::CENTER_CENTER,
        g,
        font,
        if on { t.now } else { t.dim },
    );
    clipped(ui, pos2(r.left() + 42.0, r.center().y), r.width() - 76.0, name, body(13.5), t.text);
    ui.painter().text(pos2(r.right() - 18.0, r.center().y), Align2::RIGHT_CENTER, note, body(12.0), t.faint);
    resp
}

fn section(ui: &mut Ui, t: Theme, name: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
    ui.painter().text(pos2(r.left() + 18.0, r.bottom() - 12.0), Align2::LEFT_CENTER, name, bold(12.0), t.dim);
}

fn places() -> Vec<(&'static str, String, PathBuf)> {
    let mut out = Vec::new();
    let mut add = |g, name: &str, p: Option<PathBuf>| {
        if let Some(p) = p.filter(|p| p.is_dir()) {
            out.push((g, name.to_owned(), p));
        }
    };
    add(icon::HOUSE, "Home", dirs::home_dir());
    add(icon::DESKTOP, "Desktop", dirs::desktop_dir());
    add(icon::DOWNLOAD_SIMPLE, "Downloads", dirs::download_dir());
    add(icon::FILE_TEXT, "Documents", dirs::document_dir());
    if cfg!(windows) {
        for d in b'A'..=b'Z' {
            let d = d as char;
            add(icon::HARD_DRIVE, &format!("{d}:"), Some(format!("{d}:\\").into()));
        }
    } else {
        add(icon::HARD_DRIVE, "Computer", Some("/".into()));
    }
    out
}

fn fail(e: Error) -> Failure {
    Failure { text: e.to_string(), edited: None }
}

fn lines(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")
}

fn detach(cmd: &mut std::process::Command) -> std::io::Result<()> {
    use std::process::Stdio;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Batch wrappers like code.cmd would flash a console.
        if cmd.get_program().to_string_lossy().ends_with(".cmd") {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
    }
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    // Reaps it on exit, so closed editors do not pile up as zombies.
    std::thread::spawn(move || child.wait());
    Ok(())
}

fn terminal(dir: &Path) -> std::io::Result<()> {
    use std::process::Command;
    if cfg!(windows) {
        return detach(Command::new("wt.exe").arg("-d").arg(dir))
            .or_else(|_| detach(Command::new("cmd.exe").args(["/C", "start", "cmd.exe"]).current_dir(dir)));
    }
    if cfg!(target_os = "macos") {
        return detach(Command::new("open").args(["-a", "Terminal"]).arg(dir));
    }
    let own = std::env::var("TERMINAL").unwrap_or_default();
    let known = [own.as_str(), "x-terminal-emulator", "gnome-terminal", "konsole", "kitty", "alacritty", "xterm"];
    let mut last = std::io::Error::from(std::io::ErrorKind::NotFound);
    for name in known.into_iter().filter(|n| !n.is_empty()) {
        match detach(Command::new(name).current_dir(dir)) {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}
