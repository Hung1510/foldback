//! Things that float over the file list: the palette and the dialogs.

use crate::{
    app::Cmd,
    pane::{ago, clipped, name_of, right_aligned},
    theme::{Theme, body, bold, mono},
    work::Latest,
};
use eframe::egui::{self, Align2, Id, Key, Modifiers, RichText, ScrollArea, Sense, TextEdit, Ui, vec2};
use foldback_core::{
    git::{Deleted, system_time},
    rename::{Case, Pattern, Plan, preview},
    search::{self, Hit},
};
use std::path::{Path, PathBuf};

/// Repository and commit to copy from, or None for the disk.
pub type Past = Option<(PathBuf, String)>;

pub enum Overlay {
    Palette(Palette),
    Name(NameBox),
    Bulk(Bulk),
    Clash { paths: Vec<PathBuf>, dest: PathBuf, moving: bool, past: Past, taken: Vec<String> },
    Edited { id: u64, text: String },
    Reclaim { bytes: u64, count: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Files,
    Text,
    Commands,
    Deleted,
}

pub struct Palette {
    pub mode: Mode,
    pub root: PathBuf,
    pub query: String,
    pub files: Option<Vec<String>>,
    /// What `files` stands for when looking for deleted ones, in the same order.
    pub gone: Vec<Deleted>,
    pub hits: Result<Vec<Hit>, String>,
    pub latest: Latest,
    pub ticket: u64,
    asked: String,
    /// Results for `matched_for`, so matching runs once per keystroke, not per frame.
    matched: Vec<String>,
    matched_for: Option<(String, usize)>,
    at: usize,
}

impl Palette {
    pub fn new(mode: Mode, root: PathBuf) -> Self {
        Self {
            mode,
            root,
            query: String::new(),
            files: None,
            gone: vec![],
            hits: Ok(vec![]),
            latest: Latest::default(),
            ticket: 0,
            asked: String::new(),
            matched: vec![],
            matched_for: None,
            at: 0,
        }
    }

    /// The text to search for, once, when it changed.
    pub fn new_search(&mut self) -> Option<String> {
        if self.mode != Mode::Text || self.query == self.asked {
            return None;
        }
        self.asked = self.query.clone();
        self.ticket = self.latest.next();
        if self.query.trim().len() < 2 {
            self.hits = Ok(vec![]);
            return None;
        }
        Some(self.query.clone())
    }

    fn show(&mut self, ui: &mut Ui, t: Theme, out: &mut Vec<Cmd>) -> bool {
        ui.set_width(640.0);
        let hint = match self.mode {
            Mode::Files => format!("Find a file in {}", name_of(&self.root)),
            Mode::Text => format!("Search inside files in {}", name_of(&self.root)),
            Mode::Commands => "Run a command".into(),
            Mode::Deleted => format!("Find a file that was deleted from {}", name_of(&self.root)),
        };
        let edit = TextEdit::singleline(&mut self.query)
            .hint_text(hint)
            .font(body(16.0))
            .frame(egui::Frame::NONE)
            .desired_width(f32::INFINITY);
        ui.add_space(6.0);
        let r = ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(RichText::new(egui_phosphor::regular::MAGNIFYING_GLASS).size(17.0).color(t.dim));
            ui.add(edit)
        });
        let r = r.inner;
        ui.add_space(4.0);
        r.request_focus();
        if r.changed() {
            self.at = 0;
        }
        ui.separator();
        let n = self.fill();
        let (up, down, enter, side) = ui.input(|i| {
            (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown), i.key_pressed(Key::Enter), i.modifiers.command)
        });
        if n > 0 {
            if down {
                self.at = (self.at + 1) % n;
            }
            if up {
                self.at = (self.at + n - 1) % n;
            }
            self.at = self.at.min(n - 1);
        }
        let mut chosen = (enter && n > 0).then_some(self.at);
        ui.spacing_mut().item_spacing.y = 0.0;
        let height = if matches!(self.mode, Mode::Text | Mode::Deleted) { 42.0 } else { 30.0 };
        let tall = (n as f32 * height).min(420.0);
        ScrollArea::vertical().max_height(tall).min_scrolled_height(tall).show(ui, |ui| {
            for i in 0..n {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
                if i == self.at {
                    ui.painter().rect_filled(rect, 6.0, t.now.gamma_multiply(0.18));
                    if up || down {
                        resp.scroll_to_me(None);
                    }
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 6.0, t.hover);
                }
                self.line(ui, &t, rect, i);
                if resp.clicked() {
                    chosen = Some(i);
                }
            }
        });
        if n == 0 {
            let text = match (&self.hits, self.mode) {
                (Err(e), Mode::Text) => e.clone(),
                (_, Mode::Deleted) if self.files.is_none() => "Reading the whole history\u{2026}".into(),
                (_, Mode::Files) if self.files.is_none() => "Reading the folder\u{2026}".into(),
                (_, Mode::Text) if self.query.trim().len() < 2 => {
                    "Type at least two letters. Files ignored by Git are skipped.".into()
                }
                _ => "No matches".into(),
            };
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.colored_label(t.dim, text);
            });
            ui.add_space(6.0);
        }
        let Some(i) = chosen else { return false };
        match self.mode {
            Mode::Commands => out.push(self.commands()[i].2.clone()),
            Mode::Files => out.push(Cmd::Reveal(self.root.join(&self.matched[i]), side)),
            Mode::Deleted => {
                if let Some(d) = self.deleted(i) {
                    out.push(Cmd::Unearth(self.root.join(&d.path), d.last.clone()));
                }
            }
            Mode::Text => {
                if let Ok(h) = &self.hits {
                    out.push(Cmd::Reveal(h[i].path.clone(), side));
                }
            }
        }
        true
    }

    fn deleted(&self, i: usize) -> Option<&Deleted> {
        let at = self.files.as_ref()?.iter().position(|f| *f == self.matched[i])?;
        self.gone.get(at)
    }

    fn fill(&mut self) -> usize {
        match self.mode {
            Mode::Commands => self.commands().len(),
            Mode::Text => self.hits.as_ref().map_or(0, Vec::len).min(200),
            Mode::Files | Mode::Deleted => {
                let Some(files) = &self.files else { return 0 };
                let key = Some((self.query.clone(), files.len()));
                if self.matched_for != key {
                    self.matched = search::fuzzy(files, &self.query, 100).into_iter().cloned().collect();
                    self.matched_for = key;
                }
                self.matched.len()
            }
        }
    }

    fn commands(&self) -> Vec<(&'static str, &'static str, Cmd)> {
        let names: Vec<String> = crate::app::commands().iter().map(|c| c.0.to_owned()).collect();
        let best = search::fuzzy(&names, &self.query, 50);
        best.iter().filter_map(|n| crate::app::commands().into_iter().find(|c| c.0 == n.as_str())).collect()
    }

    fn line(&self, ui: &Ui, t: &Theme, rect: egui::Rect, i: usize) {
        let left = rect.left_center() + vec2(12.0, 0.0);
        match self.mode {
            Mode::Commands => {
                let (name, keys, _) = &self.commands()[i];
                clipped(ui, left, 400.0, name, body(13.5), t.text);
                ui.painter().text(
                    rect.right_center() - vec2(12.0, 0.0),
                    Align2::RIGHT_CENTER,
                    keys,
                    body(12.0),
                    t.faint,
                );
            }
            Mode::Files => {
                let p = Path::new(&self.matched[i]);
                let w = clipped(ui, left, 380.0, &name_of(p), body(13.5), t.text);
                let dir = p.parent().map(|d| d.display().to_string()).unwrap_or_default();
                clipped(ui, left + vec2(w + 10.0, 0.0), rect.width() - w - 34.0, &dir, body(12.0), t.dim);
            }
            Mode::Deleted => {
                let Some(d) = self.deleted(i) else { return };
                let at = egui::pos2(left.x, rect.top() + 13.0);
                let w = clipped(ui, at, 380.0, &name_of(&d.path), body(13.5), t.red);
                let dir = d.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                clipped(ui, at + vec2(w + 10.0, 0.0), rect.width() - w - 34.0, &dir, body(12.0), t.dim);
                let when = format!("Deleted {} in {}", ago(system_time(d.by.at)), d.by.summary);
                clipped(ui, at + vec2(0.0, 17.0), rect.width() - 24.0, &when, body(11.5), t.dim);
            }
            Mode::Text => {
                let Ok(hits) = &self.hits else { return };
                let h = &hits[i];
                let rel = h.path.strip_prefix(&self.root).unwrap_or(&h.path);
                let at = egui::pos2(left.x, rect.top() + 13.0);
                clipped(ui, at, rect.width() - 24.0, &h.text, mono(12.5), t.text);
                let place = format!("{}:{}", rel.display(), h.line);
                clipped(ui, at + vec2(0.0, 17.0), rect.width() - 24.0, &place, body(11.5), t.dim);
            }
        }
    }
}

pub enum NameFor {
    Rename(PathBuf),
    New { dir: PathBuf, folder: bool },
}

pub struct NameBox {
    pub text: String,
    pub what: NameFor,
    pub fresh: bool,
}

pub struct Bulk {
    pub files: Vec<PathBuf>,
    pub pattern: Pattern,
    plans: Result<Vec<Plan>, String>,
    fresh: bool,
}

impl Bulk {
    pub fn new(files: Vec<PathBuf>) -> Self {
        let mut b = Self { files, pattern: Pattern::default(), plans: Ok(vec![]), fresh: true };
        b.replan();
        b
    }
    fn replan(&mut self) {
        self.plans = preview(&self.files, &self.pattern).map_err(|e| e.to_string());
    }
}

/// Draws the overlay. Returns true when it is finished with.
pub fn show(o: &mut Overlay, ctx: &egui::Context, t: Theme, out: &mut Vec<Cmd>) -> bool {
    let is_palette = matches!(o, Overlay::Palette(_));
    let frame = egui::Frame::new()
        .fill(t.raised)
        .stroke(egui::Stroke::new(1.0, t.line))
        .corner_radius(12)
        .inner_margin(if is_palette { 6 } else { 20 })
        .shadow(egui::Shadow { offset: [0, 12], blur: 36, spread: 0, color: egui::Color32::from_black_alpha(90) });
    let backdrop = egui::Color32::from_black_alpha(if t.dark { 110 } else { 50 });
    let mut modal = egui::Modal::new(Id::unique("overlay")).frame(frame).backdrop_color(backdrop);
    if is_palette {
        let area = egui::Area::new(Id::unique("overlay"))
            .kind(egui::UiKind::Modal)
            .anchor(Align2::CENTER_TOP, vec2(0.0, 90.0));
        modal = modal.area(area.order(egui::Order::Foreground));
    }
    let r = modal.show(ctx, |ui| match o {
        Overlay::Palette(p) => p.show(ui, t, out),
        Overlay::Name(n) => name_box(ui, t, n, out),
        Overlay::Bulk(b) => bulk(ui, t, b, out),
        Overlay::Clash { paths, dest, moving, past, taken } => {
            ui.set_width(420.0);
            let what = match &taken[..] {
                [one] => format!("\u{201c}{one}\u{201d} is already in {}", name_of(dest)),
                many => format!("{} names are already taken in {}", many.len(), name_of(dest)),
            };
            title(ui, &what);
            ui.colored_label(t.dim, "Replaced files go to the vault, so undo brings them back.");
            ui.add_space(14.0);
            let mut done = false;
            right_aligned(ui, |ui| {
                use foldback_core::ops::Clash::{KeepBoth, Replace, Skip};
                for (label, clash, main) in
                    [("Keep both", KeepBoth, true), ("Replace", Replace, false), ("Skip", Skip, false)]
                {
                    if button(ui, t, label, main) {
                        out.push(Cmd::Transfer {
                            paths: paths.clone(),
                            dest: dest.clone(),
                            moving: *moving,
                            past: past.clone(),
                            clash,
                        });
                        done = true;
                    }
                }
                done |= button(ui, t, "Cancel", false);
            });
            done
        }
        Overlay::Edited { id, text } => {
            ui.set_width(440.0);
            title(ui, "This copy was edited after it was made");
            ui.colored_label(t.dim, text.as_str());
            ui.colored_label(t.dim, "Undoing removes the edited copy. It stays in the vault, and redo brings it back.");
            ui.add_space(14.0);
            confirm(ui, t, "Undo anyway", Cmd::UndoId(*id, true), out)
        }
        Overlay::Reclaim { bytes, count } => {
            ui.set_width(420.0);
            title(ui, &format!("Delete {} from {count} folders?", foldback_core::paths::human_size(*bytes)));
            ui.colored_label(
                t.dim,
                "This is permanent, unlike everything else here. Your build tools can recreate these folders.",
            );
            ui.add_space(14.0);
            confirm(ui, t, "Delete for good", Cmd::ReclaimNow, out)
        }
    });
    r.should_close() || r.inner
}

fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(bold(15.5)));
    ui.add_space(4.0);
}

pub fn button(ui: &mut Ui, t: Theme, label: &str, main: bool) -> bool {
    let text = RichText::new(label).font(if main { bold(13.0) } else { body(13.0) });
    let b = if main {
        egui::Button::new(text.color(t.bg)).fill(t.now).stroke(egui::Stroke::NONE)
    } else {
        egui::Button::new(text)
    };
    ui.add(b.min_size(vec2(0.0, 30.0))).clicked()
}

fn confirm(ui: &mut Ui, t: Theme, label: &str, cmd: Cmd, out: &mut Vec<Cmd>) -> bool {
    right_aligned(ui, |ui| {
        if button(ui, t, label, true) {
            out.push(cmd);
            return true;
        }
        button(ui, t, "Cancel", false)
    })
}

/// Selects the first `chars` characters of a text box, so typing replaces them.
pub fn select(ctx: &egui::Context, id: Id, chars: usize) {
    use egui::text::{CCursor, CCursorRange};
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(chars))));
    state.store(ctx, id);
}

fn name_box(ui: &mut Ui, t: Theme, n: &mut NameBox, out: &mut Vec<Cmd>) -> bool {
    ui.set_width(400.0);
    let (head, verb) = match &n.what {
        NameFor::Rename(_) => ("Rename", "Rename"),
        NameFor::New { folder: true, .. } => ("New folder", "Create"),
        NameFor::New { .. } => ("New file", "Create"),
    };
    title(ui, head);
    let id = Id::unique("name-box");
    let r = ui.add(
        TextEdit::singleline(&mut n.text).id(id).desired_width(f32::INFINITY).margin(egui::Margin::symmetric(8, 7)),
    );
    r.request_focus();
    if std::mem::take(&mut n.fresh) {
        // Select the name but not the extension, which is what people retype.
        let is_dir = matches!(&n.what, NameFor::Rename(p) if p.is_dir());
        let stem = n
            .text
            .rfind('.')
            .filter(|&i| i > 0 && !is_dir)
            .map_or(n.text.chars().count(), |i| n.text[..i].chars().count());
        select(ui.ctx(), id, stem);
    }
    let problem = foldback_core::rename::name_problem(n.text.trim());
    ui.colored_label(t.red, problem.filter(|_| !n.text.is_empty()).unwrap_or(" "));
    let enter = ui.input(|i| i.key_pressed(Key::Enter));
    let (go, cancel) = right_aligned(ui, |ui| (button(ui, t, verb, true), button(ui, t, "Cancel", false)));
    if (go || enter) && problem.is_none() {
        let name = n.text.trim().to_owned();
        out.push(match &n.what {
            NameFor::Rename(p) => Cmd::RenameTo(p.clone(), name),
            NameFor::New { dir, folder } => Cmd::Create(dir.join(name), *folder),
        });
        return true;
    }
    cancel
}

fn bulk(ui: &mut Ui, t: Theme, b: &mut Bulk, out: &mut Vec<Cmd>) -> bool {
    ui.set_width(720.0);
    title(ui, &format!("Rename {} items", b.files.len()));
    let before =
        (b.pattern.find.clone(), b.pattern.replace.clone(), b.pattern.regex, b.pattern.case, b.pattern.extension);
    ui.horizontal(|ui| {
        let w = 348.0;
        let m = egui::Margin::symmetric(8, 7);
        ui.add(TextEdit::singleline(&mut b.pattern.find).hint_text("Find").desired_width(w).margin(m).font(mono(13.0)));
        let hint = "Replace with, for example photo-{n:3}";
        let r = ui.add(
            TextEdit::singleline(&mut b.pattern.replace).hint_text(hint).desired_width(w).margin(m).font(mono(13.0)),
        );
        if std::mem::take(&mut b.fresh) {
            r.request_focus();
        }
    });
    ui.horizontal(|ui| {
        ui.checkbox(&mut b.pattern.regex, "Regular expression");
        ui.checkbox(&mut b.pattern.extension, "Include extension");
        ui.add_space(12.0);
        for (case, label) in [
            (Case::Keep, "As is"),
            (Case::Lower, "lower"),
            (Case::Upper, "UPPER"),
            (Case::Kebab, "kebab-case"),
            (Case::Snake, "snake_case"),
        ] {
            ui.selectable_value(&mut b.pattern.case, case, label);
        }
    });
    if before
        != (b.pattern.find.clone(), b.pattern.replace.clone(), b.pattern.regex, b.pattern.case, b.pattern.extension)
    {
        b.replan();
    }
    ui.separator();
    let (mut ready, mut problems) = (0, 0);
    match &b.plans {
        Err(e) => {
            ui.colored_label(t.red, e);
        }
        Ok(plans) => {
            ready = plans.iter().filter(|p| p.changes()).count();
            problems = plans.iter().filter(|p| p.changes() && p.problem.is_some()).count();
            ui.spacing_mut().item_spacing.y = 0.0;
            let tall = (plans.len() as f32 * 24.0).min(340.0);
            ScrollArea::vertical().max_height(tall).min_scrolled_height(tall).auto_shrink([false, true]).show_rows(
                ui,
                24.0,
                plans.len(),
                |ui, range| {
                    for p in &plans[range] {
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                        let half = r.width() / 2.0;
                        clipped(ui, r.left_center(), half - 24.0, &name_of(&p.from), mono(12.5), t.dim);
                        let ink = if p.problem.is_some() && p.changes() {
                            t.red
                        } else if p.changes() {
                            t.text
                        } else {
                            t.faint
                        };
                        let at = r.left_center() + vec2(half, 0.0);
                        ui.painter().text(
                            at - vec2(18.0, 0.0),
                            Align2::CENTER_CENTER,
                            egui_phosphor::regular::ARROW_RIGHT,
                            body(12.0),
                            t.faint,
                        );
                        let note = p.problem.filter(|_| p.changes()).unwrap_or("");
                        let w = clipped(ui, at, half - 10.0, &name_of(&p.to), mono(12.5), ink);
                        clipped(ui, at + vec2(w + 10.0, 0.0), half - w - 12.0, note, body(12.0), t.red);
                    }
                },
            );
        }
    }
    ui.add_space(12.0);
    let mut done = false;
    ui.horizontal(|ui| {
        let text = match (ready, problems) {
            (_, 1..) => format!("{problems} of these cannot be used"),
            (0, _) => "Nothing changes yet".into(),
            (n, _) => format!("{n} will be renamed"),
        };
        ui.colored_label(if problems > 0 { t.red } else { t.dim }, text);
        right_aligned(ui, |ui| {
            let ok = ready > 0 && problems == 0;
            let go = ui.add_enabled_ui(ok, |ui| button(ui, t, "Rename", true)).inner;
            let enter = ok && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
            if (go || enter)
                && let Ok(p) = &b.plans
            {
                out.push(Cmd::RenameAll(p.clone()));
                done = true;
            }
            done |= button(ui, t, "Cancel", false);
        });
    });
    done
}
