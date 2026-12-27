//! One file pane: tabs, path, timeline and the list. It draws, and asks for changes by pushing `Cmd`s.

use crate::{
    app::Cmd,
    theme::{ROW, Theme, body, bold, mono, solid},
    thumbs::Thumbs,
    work::{Latest, Row, Worker},
};
use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontId, Id, Key, Layout, Pos2, Rect, ScrollArea, Sense, Stroke,
    StrokeKind, TextEdit, Ui, UiBuilder, Vec2, pos2, text::LayoutJob, vec2,
};
use egui_phosphor::regular as icon;
use foldback_core::{
    archive,
    compare::{Side, Verdict},
    git::{Commit, Ref, RefKind, Since, Snapshot, Status, system_time},
    listing::{self, Kind, SortKey, extension},
    paths::{CopyAs, human_size},
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

pub type Spot = (PathBuf, Option<Commit>);

pub struct Tab {
    pub id: u64,
    pub dir: PathBuf,
    /// The commit being looked at, or None for the disk as it is.
    pub past: Option<Commit>,
    pub back: Vec<Spot>,
    pub forward: Vec<Spot>,
    pub rows: Vec<Row>,
    pub shown: Vec<usize>,
    pub selected: BTreeSet<String>,
    pub cursor: Option<String>,
    pub anchor: Option<String>,
    pub filter: String,
    pub error: Option<String>,
    pub loading: bool,
    pub ticket: u64,
    pub repo: Option<PathBuf>,
    pub commits: Vec<Commit>,
    pub refs: Vec<Ref>,
    /// Folder and HEAD that `commits` belongs to.
    pub commits_for: Option<(PathBuf, String)>,
    /// Stops a long walk through history when the tab moves on.
    pub walk: Latest,
    pub sizing: Latest,
    /// Items per line, 1 in the list view.
    pub columns: usize,
    pub reveal: bool,
    pub select_next: Vec<String>,
}

impl Tab {
    pub fn new(id: u64, dir: PathBuf) -> Self {
        Self {
            id,
            dir,
            past: None,
            back: vec![],
            forward: vec![],
            rows: vec![],
            shown: vec![],
            selected: BTreeSet::new(),
            cursor: None,
            anchor: None,
            filter: String::new(),
            error: None,
            loading: true,
            ticket: 0,
            repo: None,
            commits: vec![],
            refs: vec![],
            commits_for: None,
            walk: Latest::default(),
            sizing: Latest::default(),
            columns: 1,
            reveal: false,
            select_next: vec![],
        }
    }

    pub fn arrange(&mut self, hidden: bool, sort: SortKey, descending: bool) {
        let mut entries: Vec<(listing::Entry, usize)> =
            self.rows.iter().enumerate().map(|(i, r)| (r.entry.clone(), i)).collect();
        let needle = self.filter.to_lowercase();
        entries
            .retain(|(e, _)| (hidden || !e.hidden) && (needle.is_empty() || e.name.to_lowercase().contains(&needle)));
        let mut order: Vec<listing::Entry> = entries.iter().map(|(e, _)| e.clone()).collect();
        listing::sort(&mut order, sort, descending);
        let index: std::collections::HashMap<&str, usize> =
            entries.iter().map(|(e, i)| (e.name.as_str(), *i)).collect();
        self.shown = order.iter().map(|e| index[e.name.as_str()]).collect();
        let visible: BTreeSet<&str> = order.iter().map(|e| e.name.as_str()).collect();
        self.selected.retain(|n| visible.contains(n.as_str()));
        if self.cursor.as_ref().is_some_and(|c| !visible.contains(c.as_str())) {
            self.cursor = None;
        }
    }

    pub fn row(&self, name: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.entry.name == name)
    }

    pub fn picked(&self) -> Vec<&Row> {
        self.shown.iter().map(|&i| &self.rows[i]).filter(|r| self.selected.contains(&r.entry.name)).collect()
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.picked().iter().map(|r| r.entry.path.clone()).collect()
    }

    fn position(&self, name: &Option<String>) -> Option<usize> {
        let name = name.as_ref()?;
        self.shown.iter().position(|&i| self.rows[i].entry.name == *name)
    }

    /// Moves the cursor to a visible row, extending the selection when asked.
    pub fn land(&mut self, at: usize, extend: bool) {
        let Some(&i) = self.shown.get(at) else { return };
        let name = self.rows[i].entry.name.clone();
        if extend {
            let from = self.position(&self.anchor).unwrap_or(at);
            let (a, b) = (from.min(at), from.max(at));
            self.selected = self.shown[a..=b].iter().map(|&i| self.rows[i].entry.name.clone()).collect();
        } else {
            self.selected = [name.clone()].into();
            self.anchor = Some(name.clone());
        }
        self.cursor = Some(name);
        self.reveal = true;
    }

    pub fn step(&mut self, by: isize, extend: bool) {
        if self.shown.is_empty() {
            return;
        }
        let last = self.shown.len() as isize - 1;
        let at = match self.position(&self.cursor) {
            Some(c) => (c as isize + by).clamp(0, last),
            // The first press of an arrow lands on the nearest end.
            None if by == -1 => last,
            None if by == 1 => 0,
            None => by.clamp(0, last),
        };
        self.land(at as usize, extend);
    }

    /// Jumps to the next name that starts with `text`.
    pub fn jump(&mut self, text: &str) {
        let from = self.position(&self.cursor).map_or(0, |c| c + usize::from(text.chars().count() == 1));
        let n = self.shown.len();
        let hit = (0..n)
            .map(|k| (from + k) % n)
            .find(|&k| self.rows[self.shown[k]].entry.name.to_lowercase().starts_with(&text.to_lowercase()));
        if let Some(k) = hit {
            self.land(k, false);
        }
    }

    /// Where the past commit sits on this folder's timeline, 0 being the newest.
    pub fn moment(&self) -> Option<usize> {
        let past = self.past.as_ref()?;
        let same = self.commits.iter().position(|c| c.id == past.id);
        same.or_else(|| self.commits.iter().position(|c| c.at < past.at))
    }

    /// This folder at this moment, for comparing.
    pub fn side(&self) -> Side {
        match (&self.past, &self.repo) {
            (Some(c), Some(root)) => Side::Past {
                root: root.clone(),
                id: c.id.clone(),
                rel: self.dir.strip_prefix(root).unwrap_or(Path::new("")).into(),
            },
            _ => Side::Disk(self.dir.clone()),
        }
    }

    pub fn title(&self) -> String {
        name_of(&self.dir)
    }
}

pub fn name_of(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

pub struct Pane {
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// Text being typed into the address bar.
    pub address: Option<String>,
    pub ref_query: String,
}

impl Pane {
    pub fn new(tab: Tab) -> Self {
        Self { tabs: vec![tab], active: 0, address: None, ref_query: String::new() }
    }
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
}

pub struct Shared<'a> {
    pub t: Theme,
    pub index: usize,
    pub focused: bool,
    pub dual: bool,
    pub snap: Option<Arc<Snapshot>>,
    pub sort: SortKey,
    pub descending: bool,
    pub cut: &'a [PathBuf],
    /// Set while comparing: this pane is the first or second side.
    pub verdicts: Option<&'a BTreeMap<String, Verdict>>,
    pub grid: bool,
    pub thumbs: &'a RefCell<Thumbs>,
    pub worker: &'a Worker,
}

/// Files being dragged between panes and folders.
pub struct Dragged(pub Vec<PathBuf>);

impl Pane {
    pub fn show(&mut self, ui: &mut Ui, s: &Shared, out: &mut Vec<Cmd>) {
        let t = s.t;
        let past = self.tab().past.is_some();
        let area = ui.max_rect();
        let bg = if past { t.tint(t.past, 0.045) } else { t.bg };
        ui.painter().rect_filled(area, 0.0, bg);
        if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| area.contains(p)))
            && !s.focused
        {
            out.push(Cmd::Focus(s.index));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        self.tab_strip(ui, s, out);
        self.path_row(ui, s, out);
        if self.tab().repo.is_some() {
            self.timeline(ui, s, out);
        }
        self.list(ui, s, out);
        if s.dual && s.focused {
            let top = Rect::from_min_size(area.min, vec2(area.width(), 2.0));
            ui.painter().rect_filled(top, 0.0, t.accent(past));
        }
    }

    fn tab_strip(&mut self, ui: &mut Ui, s: &Shared, out: &mut Vec<Cmd>) {
        let t = s.t;
        let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
        ui.painter().rect_filled(strip, 0.0, t.panel);
        let room = strip.width() - 40.0;
        let width = (room / self.tabs.len() as f32).clamp(60.0, 190.0);
        for (i, tab) in self.tabs.iter().enumerate() {
            let min = strip.min + vec2(i as f32 * width, 2.0);
            let rect = Rect::from_min_size(min, vec2(width, strip.height() - 2.0));
            if rect.right() > strip.right() {
                break;
            }
            let resp = ui.interact(rect, Id::unique(("tab", tab.id)), Sense::click());
            let on = i == self.active;
            let bg = if tab.past.is_some() { t.tint(t.past, 0.045) } else { t.bg };
            if on {
                let r = egui::CornerRadius { nw: 7, ne: 7, sw: 0, se: 0 };
                ui.painter().rect_filled(rect.shrink2(vec2(1.0, 0.0)), r, bg);
            }
            let close = Rect::from_center_size(rect.right_center() - vec2(16.0, 0.0), Vec2::splat(18.0));
            let ink = if on { t.text } else { t.dim };
            let mut x = rect.left() + 12.0;
            if tab.past.is_some() {
                ui.painter().text(
                    pos2(x, rect.center().y),
                    Align2::LEFT_CENTER,
                    icon::CLOCK_COUNTER_CLOCKWISE,
                    body(13.0),
                    t.past,
                );
                x += 18.0;
            }
            clipped(ui, pos2(x, rect.center().y), close.left() - x - 2.0, &tab.title(), body(13.0), ink);
            if resp.hovered() || on {
                let c = ui.interact(close, Id::unique(("close", tab.id)), Sense::click());
                if c.hovered() {
                    ui.painter().rect_filled(close, 4.0, t.raised);
                }
                ui.painter().text(close.center(), Align2::CENTER_CENTER, icon::X, body(11.0), t.dim);
                if c.clicked() {
                    out.push(Cmd::CloseTab(s.index, i));
                    continue;
                }
            }
            if resp.middle_clicked() {
                out.push(Cmd::CloseTab(s.index, i));
            } else if resp.clicked() {
                out.push(Cmd::SelectTab(s.index, i));
            }
        }
        let x = (strip.left() + width * self.tabs.len() as f32 + 18.0).min(strip.right() - 18.0);
        let plus = Rect::from_center_size(pos2(x, strip.center().y), Vec2::splat(26.0));
        if glyph(ui, &t, plus, icon::PLUS, true, "New tab  Ctrl+T") {
            out.push(Cmd::Focus(s.index));
            out.push(Cmd::NewTab);
        }
    }

    fn path_row(&mut self, ui: &mut Ui, s: &Shared, out: &mut Vec<Cmd>) {
        let t = s.t;
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::hover());
        let mut x = bar.left() + 20.0;
        let tab = &self.tabs[self.active];
        let up = tab.dir.parent().map(Path::to_path_buf);
        for (glyph_, on, tip, cmd) in [
            (icon::ARROW_LEFT, !tab.back.is_empty(), "Back  Alt+Left", Cmd::Back),
            (icon::ARROW_RIGHT, !tab.forward.is_empty(), "Forward  Alt+Right", Cmd::Forward),
            (icon::ARROW_UP, up.is_some(), "Up  Backspace", Cmd::Up),
        ] {
            let r = Rect::from_center_size(pos2(x, bar.center().y), Vec2::splat(28.0));
            if glyph(ui, &t, r, glyph_, on, tip) {
                out.push(Cmd::Focus(s.index));
                out.push(cmd);
            }
            x += 30.0;
        }
        let filter_w = if bar.width() > 520.0 { 170.0 } else { 110.0 };
        let filter = Rect::from_min_max(
            pos2(bar.right() - filter_w - 10.0, bar.top() + 7.0),
            pos2(bar.right() - 10.0, bar.bottom() - 7.0),
        );
        let crumbs = Rect::from_min_max(pos2(x - 8.0, bar.top() + 7.0), pos2(filter.left() - 8.0, bar.bottom() - 7.0));
        self.crumbs(ui, s, crumbs, out);

        let tab = &mut self.tabs[self.active];
        ui.painter().rect_filled(filter, 6.0, t.panel);
        ui.painter().text(
            filter.left_center() + vec2(9.0, 0.0),
            Align2::LEFT_CENTER,
            icon::FUNNEL_SIMPLE,
            body(13.0),
            t.faint,
        );
        let inner = Rect::from_min_max(filter.min + vec2(26.0, 0.0), filter.max - vec2(6.0, 0.0));
        let edit = TextEdit::singleline(&mut tab.filter)
            .id(Id::unique(("filter", s.index)))
            .hint_text("Filter  /")
            .font(body(13.0))
            .frame(egui::Frame::NONE)
            .align(Align2::LEFT_CENTER);
        let r = ui.put(inner, edit);
        if r.changed() {
            out.push(Cmd::Rearrange(s.index));
        }
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
            tab.filter.clear();
            out.push(Cmd::Rearrange(s.index));
        }
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !tab.shown.is_empty() {
            tab.land(0, false);
        }
    }

    fn crumbs(&mut self, ui: &mut Ui, s: &Shared, area: Rect, out: &mut Vec<Cmd>) {
        let t = s.t;
        if let Some(text) = &mut self.address {
            let id = Id::unique(("address", s.index));
            ui.painter().rect_filled(area, 6.0, t.panel);
            let edit =
                TextEdit::singleline(text).id(id).font(mono(12.5)).frame(egui::Frame::NONE).align(Align2::LEFT_CENTER);
            let r = ui.put(area.shrink2(vec2(8.0, 0.0)), edit);
            if r.lost_focus() {
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    out.push(Cmd::Address(s.index, text.trim().trim_matches('"').to_owned()));
                }
                self.address = None;
            }
            return;
        }
        let bg = ui.interact(area, Id::unique(("crumbs", s.index)), Sense::click());
        if bg.clicked() {
            out.push(Cmd::EditAddress(s.index));
        }
        let tab = &self.tabs[self.active];
        let parts: Vec<PathBuf> = {
            let mut v: Vec<PathBuf> = tab.dir.ancestors().map(Into::into).collect();
            v.reverse();
            v
        };
        let width = |p: &Path| ui.painter().layout_no_wrap(name_of(p), body(13.5), t.text).size().x + 20.0;
        let widths: Vec<f32> = parts.iter().map(|p| width(p).min(220.0)).collect();
        // Drop from the left until it fits; the end of a path matters most.
        let mut first = 0;
        while first + 1 < parts.len() && widths[first..].iter().sum::<f32>() > area.width() - 24.0 {
            first += 1;
        }
        let mut x = area.left();
        if first > 0 {
            ui.painter().text(pos2(x + 6.0, area.center().y), Align2::LEFT_CENTER, "\u{2026}", body(13.5), t.faint);
            x += 20.0;
        }
        for (i, part) in parts.iter().enumerate().skip(first) {
            let last = i + 1 == parts.len();
            let w = widths[i].min(area.right() - x);
            let rect = Rect::from_min_size(pos2(x, area.top()), vec2(w - 10.0, area.height()));
            let r = ui.interact(rect, Id::unique(("crumb", s.index, i)), Sense::click());
            if r.hovered() && !last {
                ui.painter().rect_filled(rect, 5.0, t.raised);
            }
            let is_repo = tab.repo.as_deref() == Some(part);
            let ink = if last || is_repo { t.text } else { t.dim };
            let font = if last { bold(13.5) } else { body(13.5) };
            clipped(ui, pos2(x + 5.0, area.center().y), w - 14.0, &name_of(part), font, ink);
            if !last {
                ui.painter().text(
                    pos2(x + w - 6.0, area.center().y),
                    Align2::CENTER_CENTER,
                    icon::CARET_RIGHT,
                    body(9.5),
                    t.faint,
                );
            }
            if tab.past.is_none()
                && let Some(d) = r.dnd_release_payload::<Dragged>()
            {
                out.push(Cmd::Drop { paths: d.0.clone(), dest: part.clone(), copy: ui.input(|i| i.modifiers.command) });
            }
            if r.clicked() && last {
                out.push(Cmd::EditAddress(s.index));
            } else if r.clicked() {
                out.push(Cmd::Go(s.index, part.clone()));
            }
            x += w;
        }
    }

    /// The strip that scrubs this folder through its commits. Oldest left, now right.
    fn timeline(&mut self, ui: &mut Ui, s: &Shared, out: &mut Vec<Cmd>) {
        let t = s.t;
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::hover());
        let button = Rect::from_min_size(area.min + vec2(10.0, 4.0), vec2(28.0, 28.0));
        self.ref_picker(ui, s, button, out);
        let tab = &self.tabs[self.active];
        let track_y = area.top() + 18.0;
        let left = button.right() + 14.0;
        let now_x = area.right() - 44.0;
        let n = tab.commits.len();
        let room = (now_x - 18.0 - left).max(1.0);
        let step = (room / n.max(1) as f32).min(26.0);
        let x_of = |i: usize| now_x - 18.0 - (i as f32 + 0.5) * step;
        let here = tab.moment();
        let ink = t.accent(tab.past.is_some());
        let p = ui.painter();
        let start = if n == 0 { now_x } else { x_of(n - 1) - 6.0 };
        p.hline(start..=now_x, track_y, Stroke::new(1.0, t.line));
        if let Some(i) = here {
            // What lies between that moment and now.
            p.hline(x_of(i)..=now_x, track_y, Stroke::new(2.0, t.past.gamma_multiply(0.55)));
        }

        let strip = Rect::from_min_max(pos2(left, area.top()), pos2(area.right() - 6.0, area.top() + 34.0));
        let resp = ui.interact(strip, Id::unique(("timeline", s.index)), Sense::click_and_drag());
        let nearest = |x: f32| -> Option<usize> {
            if n == 0 || x > now_x - 12.0 {
                return None;
            }
            Some((((now_x - 18.0 - x) / step - 0.5).round().max(0.0) as usize).min(n - 1))
        };
        let hover = resp.hover_pos().map(|p| nearest(p.x));
        for (i, c) in tab.commits.iter().enumerate() {
            let tag = tab.refs.iter().any(|r| r.kind == RefKind::Tag && r.id == c.id);
            let half = if tag { 8.0 } else { 4.5 };
            let color = match here {
                Some(h) if i <= h => t.past.gamma_multiply(0.8),
                _ if tag => t.dim,
                _ => t.faint,
            };
            let w = if step < 3.0 { 1.0 } else { 1.5 };
            ui.painter().vline(x_of(i), track_y - half..=track_y + half, Stroke::new(w, color));
        }
        if let Some(Some(i)) = hover {
            ui.painter().vline(x_of(i), track_y - 10.0..=track_y + 10.0, Stroke::new(2.0, t.text));
        }
        let now_ink = if tab.past.is_none() { t.now } else { t.faint };
        let label = Rect::from_center_size(pos2(now_x + 14.0, track_y), vec2(40.0, 20.0));
        ui.painter().text(label.center(), Align2::CENTER_CENTER, "Now", bold(11.5), now_ink);
        let knob = pos2(here.map_or(now_x - 12.0, x_of), track_y);
        ui.painter().circle(knob, 6.0, ink, Stroke::new(3.0, t.bg));

        let caption = pos2(left - 4.0, area.top() + 42.0);
        // The commit on screen may not be on this folder's own timeline.
        let detail = hover.flatten().and_then(|i| tab.commits.get(i)).or(tab.past.as_ref());
        match detail {
            Some(c) => {
                let mut job = LayoutJob::default();
                let color = if hover.flatten().is_some() { t.text } else { t.past };
                let mut put = |s: String, f: FontId, c: Color32| job.append(&s, 0.0, egui::TextFormat::simple(f, c));
                put(format!("{}  ", c.short()), mono(11.5), color);
                put(format!("{}  ", c.summary), body(12.0), t.text);
                put(format!("{}, {}", c.author, ago(system_time(c.at))), body(12.0), t.dim);
                let room = area.right() - caption.x - if tab.past.is_some() { 120.0 } else { 10.0 };
                one_line(&mut job, room);
                let g = ui.painter().layout_job(job);
                ui.painter().galley(caption - vec2(0.0, g.size().y / 2.0), g, t.text);
            }
            None => {
                let ready = tab.commits_for.as_ref().is_some_and(|(d, _)| *d == tab.dir);
                let text = match (ready, n) {
                    (false, _) => "Reading history\u{2026}".to_owned(),
                    (true, 0) => "No commits have touched this folder yet".to_owned(),
                    (true, 1) => "1 commit touched this folder. Drag left to go back".to_owned(),
                    (true, n) => format!(
                        "{n}{} commits touched this folder. Drag left to go back",
                        if n == crate::app::HISTORY { "+" } else { "" }
                    ),
                };
                clipped(ui, caption, area.right() - caption.x - 8.0, &text, body(12.0), t.faint);
            }
        }
        if tab.past.is_some() {
            let r = Rect::from_min_size(pos2(area.right() - 108.0, area.top() + 31.0), vec2(98.0, 21.0));
            let b = ui.interact(r, Id::unique(("to-now", s.index)), Sense::click()).on_hover_text("Esc");
            ui.painter().rect_filled(r, 5.0, if b.hovered() { t.past } else { t.past.gamma_multiply(0.22) });
            let ink = if b.hovered() { t.bg } else { t.past };
            ui.painter().text(r.center(), Align2::CENTER_CENTER, "Back to now", bold(11.5), ink);
            if b.clicked() {
                out.push(Cmd::Seek(s.index, None));
            }
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if (resp.dragged() || resp.clicked())
            && let Some(p) = resp.interact_pointer_pos()
        {
            let want = nearest(p.x).map(|i| &tab.commits[i]);
            if want.map(|c| &c.id) != tab.past.as_ref().map(|c| &c.id) {
                out.push(Cmd::Seek(s.index, want.cloned()));
            }
        }
        ui.painter().hline(area.x_range(), area.bottom(), Stroke::new(1.0, t.line));
    }

    fn ref_picker(&mut self, ui: &mut Ui, s: &Shared, rect: Rect, out: &mut Vec<Cmd>) {
        let t = s.t;
        let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
        let tab = &self.tabs[self.active];
        let query = &mut self.ref_query;
        let b = egui::Button::new(egui::RichText::new(icon::GIT_BRANCH).size(16.0).color(t.dim)).frame(false);
        let r = child.add_sized(rect.size(), b).on_hover_text("Open a branch or tag without checking it out");
        egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            ui.set_width(280.0);
            let edit =
                ui.add(TextEdit::singleline(query).hint_text("Branch, tag, or any revision").desired_width(268.0));
            edit.request_focus();
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            let q = query.to_lowercase();
            let hits: Vec<&Ref> = tab.refs.iter().filter(|r| r.name.to_lowercase().contains(&q)).collect();
            let mut chosen = None;
            ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                for r in &hits {
                    let g = match r.kind {
                        RefKind::Branch => icon::GIT_BRANCH,
                        RefKind::Tag => icon::TAG,
                        RefKind::Remote => icon::CLOUD,
                    };
                    let label = egui::Button::new(format!("{g}  {}", r.name)).frame(false).truncate();
                    if ui.add_sized([ui.available_width(), 25.0], label.right_text(ago(system_time(r.at)))).clicked() {
                        chosen = Some(r.name.clone());
                    }
                }
            });
            if enter && !query.trim().is_empty() {
                // Typed text wins over the list when it names something exactly, like HEAD~3.
                chosen = Some(match hits.first() {
                    Some(r) if !query.contains(['~', '^', '@']) => r.name.clone(),
                    _ => query.trim().to_owned(),
                });
            }
            if let Some(rev) = chosen {
                out.push(Cmd::SeekRev(s.index, rev));
                query.clear();
                ui.close();
            }
        });
    }

    fn list(&mut self, ui: &mut Ui, s: &Shared, out: &mut Vec<Cmd>) {
        let t = s.t;
        let tab = &mut self.tabs[self.active];
        let past = tab.past.is_some();
        let accent = t.accent(past);
        let width = ui.available_width();
        let cols = Cols::fit(width, past || s.verdicts.is_some());
        let (head, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
        for (key, title, from, to) in [
            (SortKey::Name, "Name", head.left() + 14.0, head.right() - cols.after_name()),
            (
                SortKey::Size,
                "Size",
                head.right() - cols.modified - cols.size - 10.0,
                head.right() - cols.modified - 10.0,
            ),
            (
                SortKey::Modified,
                if s.verdicts.is_some() {
                    "Compared"
                } else if past {
                    ""
                } else {
                    "Modified"
                },
                head.right() - cols.modified,
                head.right() - 12.0,
            ),
        ] {
            if to - from < 30.0 || title.is_empty() {
                continue;
            }
            let r = Rect::from_x_y_ranges(from..=to, head.y_range());
            let resp = ui.interact(r, Id::unique(("head", s.index, title)), Sense::click());
            let on = s.sort == key;
            let ink = if on || resp.hovered() { t.dim } else { t.faint };
            let caret = match (on, s.descending) {
                (true, true) => icon::CARET_DOWN,
                (true, false) => icon::CARET_UP,
                _ => "",
            };
            let (pos, align) = if key == SortKey::Name {
                (r.left_center(), Align2::LEFT_CENTER)
            } else {
                (r.right_center(), Align2::RIGHT_CENTER)
            };
            ui.painter().text(pos, align, format!("{title} {caret}").trim(), body(11.5), ink);
            if resp.clicked() {
                out.push(Cmd::Sort(key));
            }
        }

        let body_rect = ui.available_rect_before_wrap();
        let back = ui.interact(body_rect, Id::unique(("list", s.index)), Sense::click());
        if back.clicked() {
            tab.selected.clear();
            tab.cursor = None;
        }
        if tab.shown.is_empty() {
            let text = match (&tab.error, tab.loading) {
                (Some(e), _) => e.clone(),
                (None, true) => String::new(),
                _ if !tab.filter.is_empty() => format!("Nothing here matches \u{201c}{}\u{201d}", tab.filter),
                _ if !tab.rows.is_empty() => "Only hidden files here. Press Ctrl+H to show them".into(),
                _ if past => "This folder did not exist yet".into(),
                _ => "Empty folder. Drop files here, or press Ctrl+Shift+N for a new one".into(),
            };
            let at = body_rect.center_top() + vec2(0.0, (body_rect.height() * 0.3).min(160.0));
            let mut job = LayoutJob::simple(text, body(13.5), t.dim, body_rect.width() - 60.0);
            job.halign = Align::Center;
            let g = ui.painter().layout_job(job);
            ui.painter().galley(at, g, t.dim);
        }

        let columns = if s.grid { ((width - 12.0) / CELL.x).floor().max(1.0) as usize } else { 1 };
        let line = if s.grid { CELL.y } else { ROW };
        tab.columns = columns;
        let mut area = ScrollArea::vertical().id_salt(("rows", tab.id, s.grid)).auto_shrink(false);
        if std::mem::take(&mut tab.reveal)
            && let Some(at) = tab.position(&tab.cursor)
        {
            let id = Id::unique(("offset", tab.id));
            let (old, view): (f32, f32) = ui.data(|d| d.get_temp(id)).unwrap_or((0.0, body_rect.height()));
            let (top, bottom) = ((at / columns) as f32 * line, (at / columns + 1) as f32 * line);
            let new = if top < old {
                top
            } else if bottom > old + view {
                bottom - view
            } else {
                old
            };
            if new != old {
                area = area.vertical_scroll_offset(new);
            }
        }
        let shown = tab.shown.clone();
        let scrolled = area.show_rows(ui, line, shown.len().div_ceil(columns), |ui, range| {
            for n in range {
                if !s.grid {
                    self.row(ui, s, &cols, n, shown[n], accent, out);
                    continue;
                }
                let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), line), Sense::hover());
                for (at, &index) in shown.iter().enumerate().skip(n * columns).take(columns) {
                    let min = strip.min + vec2(6.0 + (at % columns) as f32 * CELL.x, 0.0);
                    self.cell(ui, s, Rect::from_min_size(min, CELL), at, index, accent, out);
                }
            }
        });
        let seen = (scrolled.state.clamped_offset().y, scrolled.inner_rect.height());
        ui.data_mut(|d| d.insert_temp(Id::unique(("offset", self.tab().id)), seen));

        let tab = &self.tabs[self.active];
        if !past {
            back.context_menu(|ui| background_menu(ui, out));
            if let Some(d) = back.dnd_release_payload::<Dragged>() {
                out.push(Cmd::Drop {
                    paths: d.0.clone(),
                    dest: tab.dir.clone(),
                    copy: ui.input(|i| i.modifiers.command),
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn row(
        &mut self,
        ui: &mut Ui,
        s: &Shared,
        cols: &Cols,
        at: usize,
        index: usize,
        accent: Color32,
        out: &mut Vec<Cmd>,
    ) {
        let t = s.t;
        let tab = &mut self.tabs[self.active];
        let row = tab.rows[index].clone();
        let e = &row.entry;
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click_and_drag());
        let picked = tab.selected.contains(&e.name);
        let inner = rect.shrink2(vec2(6.0, 1.0));
        let drop = e.enterable
            && tab.past.is_none()
            && resp.dnd_hover_payload::<Dragged>().is_some_and(|d| !d.0.contains(&e.path));
        if picked {
            ui.painter().rect_filled(inner, 5.0, t.tint(accent, if s.focused { 0.24 } else { 0.12 }));
        } else if resp.hovered() {
            ui.painter().rect_filled(inner, 5.0, t.hover);
        }
        if s.focused && tab.cursor.as_ref() == Some(&e.name) || drop {
            ui.painter().rect_stroke(inner, 5.0, Stroke::new(1.0, accent.gamma_multiply(0.7)), StrokeKind::Inside);
        }

        let status = if tab.past.is_none() { s.snap.as_ref().and_then(|g| g.status(&e.path)) } else { None };
        let (mut ink, mut mark, mut tip) = (t.text, "", "");
        if let Some(st) = status {
            (ink, mark, tip) = t.status(st);
            if e.kind == Kind::Dir && st != Status::Ignored {
                ink = t.text;
                mark = "\u{2022}";
            }
        }
        let gone = row.since == Some(Since::Gone);
        if gone {
            ink = t.red;
        }
        if s.cut.contains(&e.path) {
            ink = ink.gamma_multiply(0.5);
        }
        let mid = rect.center().y;
        let (g, g_font, g_ink) = file_icon(&t, e, accent, status == Some(Status::Ignored));
        ui.painter().text(pos2(rect.left() + 24.0, mid), Align2::CENTER_CENTER, g, g_font, g_ink);
        let name_end = rect.right() - cols.after_name();
        clipped(ui, pos2(rect.left() + 40.0, mid), name_end - rect.left() - 46.0, &e.name, body(13.5), ink);
        if !mark.is_empty() {
            let (c, _, _) = t.status(status.unwrap_or(Status::Modified));
            ui.painter().text(pos2(name_end + 10.0, mid), Align2::CENTER_CENTER, mark, mono(12.0), c);
        }
        if cols.size > 0.0 && (e.kind == Kind::File || e.size > 0) {
            let x = rect.right() - cols.modified - 10.0;
            ui.painter().text(pos2(x, mid), Align2::RIGHT_CENTER, human_size(e.size), body(12.5), t.dim);
        }
        if cols.modified > 0.0 {
            let verdict = s.verdicts.and_then(|v| v.get(&e.name));
            let (text, c) = match (row.since, e.modified) {
                _ if s.verdicts.is_some() => match verdict {
                    Some(Verdict::Same) => ("same".into(), t.faint),
                    Some(Verdict::Differs) => ("differs".into(), t.blue),
                    Some(Verdict::Left | Verdict::Right) => ("only here".into(), t.green),
                    None => (String::new(), t.dim),
                },
                (Some(Since::Gone), _) => ("gone now".into(), t.red),
                (Some(Since::Changed), _) => ("changed since".into(), t.past),
                (Some(Since::Same), _) => ("same today".into(), t.faint),
                (None, Some(m)) => (ago(m), t.dim),
                (None, None) => (String::new(), t.dim),
            };
            ui.painter().text(pos2(rect.right() - 14.0, mid), Align2::RIGHT_CENTER, text, body(12.5), c);
        }

        self.react(ui, s, at, &row, &resp, drop, out);
        if !tip.is_empty()
            && ui.rect_contains_pointer(Rect::from_center_size(pos2(name_end + 10.0, mid), vec2(20.0, ROW)))
        {
            resp.show_tooltip_text(tip);
        }
    }

    /// Selection, opening, dragging and the menu, the same for rows and cells.
    #[allow(clippy::too_many_arguments)]
    fn react(
        &mut self,
        ui: &Ui,
        s: &Shared,
        at: usize,
        row: &Row,
        resp: &egui::Response,
        drop: bool,
        out: &mut Vec<Cmd>,
    ) {
        let e = &row.entry;
        let tab = &mut self.tabs[self.active];
        let picked = tab.selected.contains(&e.name);
        let mods = ui.input(|i| i.modifiers);
        if resp.clicked() || (resp.drag_started() || resp.secondary_clicked()) && !picked {
            if mods.command {
                if !tab.selected.remove(&e.name) {
                    tab.selected.insert(e.name.clone());
                }
                tab.cursor = Some(e.name.clone());
                tab.anchor = tab.cursor.clone();
            } else {
                tab.land(at, mods.shift);
            }
        }
        if resp.double_clicked() {
            out.push(Cmd::Open(s.index, e.name.clone()));
        }
        if resp.middle_clicked() && e.enterable {
            out.push(Cmd::OpenTab(e.path.clone()));
        }
        if tab.past.is_none() {
            if resp.drag_started() {
                resp.dnd_set_drag_payload(Dragged(tab.paths()));
            }
            if drop && let Some(d) = resp.dnd_release_payload::<Dragged>() {
                out.push(Cmd::Drop { paths: d.0.clone(), dest: e.path.clone(), copy: mods.command });
            }
        }
        // Only the menu needs this, and it walks every change in the repository.
        let edited = resp.context_menu_opened()
            && s.snap.as_ref().is_some_and(|g| {
                matches!(
                    g.status(&e.path),
                    Some(Status::Modified | Status::Deleted | Status::Staged | Status::Conflicted)
                ) && !g.edited(&e.path).is_empty()
            });
        let in_past = tab.past.is_some();
        let in_repo = tab.repo.is_some();
        resp.context_menu(|ui| row_menu(ui, s, row, in_past, in_repo, edited, out));
    }

    #[allow(clippy::too_many_arguments)]
    fn cell(
        &mut self,
        ui: &mut Ui,
        s: &Shared,
        rect: Rect,
        at: usize,
        index: usize,
        accent: Color32,
        out: &mut Vec<Cmd>,
    ) {
        let t = s.t;
        let tab = &self.tabs[self.active];
        let row = tab.rows[index].clone();
        let e = &row.entry;
        let resp = ui.interact(rect, Id::unique(("cell", tab.id, &e.name)), Sense::click_and_drag());
        let past = tab.past.is_some();
        let drop = e.enterable && !past && resp.dnd_hover_payload::<Dragged>().is_some_and(|d| !d.0.contains(&e.path));
        let inner = rect.shrink(3.0);
        if tab.selected.contains(&e.name) {
            ui.painter().rect_filled(inner, 8.0, t.tint(accent, if s.focused { 0.24 } else { 0.12 }));
        } else if resp.hovered() {
            ui.painter().rect_filled(inner, 8.0, t.hover);
        }
        if s.focused && tab.cursor.as_ref() == Some(&e.name) || drop {
            ui.painter().rect_stroke(inner, 8.0, Stroke::new(1.0, accent.gamma_multiply(0.7)), StrokeKind::Inside);
        }
        let status = if past { None } else { s.snap.as_ref().and_then(|g| g.status(&e.path)) };
        let ignored = status == Some(Status::Ignored);
        let frame = Rect::from_min_size(inner.min + vec2(8.0, 8.0), vec2(inner.width() - 16.0, 84.0));
        match if past { None } else { s.thumbs.borrow_mut().get(e, s.worker) } {
            Some(tex) => {
                let size = tex.resolution_vec2();
                let fit = size * (frame.width() / size.x).min(frame.height() / size.y).min(1.0);
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                ui.painter().image(tex.id(), Rect::from_center_size(frame.center(), fit), uv, Color32::WHITE);
            }
            None => {
                let (g, mut font, ink) = file_icon(&t, e, accent, ignored);
                font.size = if e.enterable { 60.0 } else { 50.0 };
                ui.painter().text(frame.center(), Align2::CENTER_CENTER, g, font, ink);
            }
        }
        let verdict = s.verdicts.and_then(|v| v.get(&e.name));
        let ink = match (row.since, status, verdict) {
            (Some(Since::Gone), ..) => t.red,
            (_, _, Some(Verdict::Differs)) => t.blue,
            (_, _, Some(Verdict::Left | Verdict::Right)) => t.green,
            (_, Some(st), _) if e.kind != Kind::Dir || ignored => t.status(st).0,
            _ => t.text,
        };
        let ink = if s.cut.contains(&e.path) { ink.gamma_multiply(0.5) } else { ink };
        let mut job = LayoutJob::simple(e.name.clone(), body(12.5), ink, inner.width() - 10.0);
        job.halign = Align::Center;
        job.wrap.max_rows = 2;
        job.wrap.break_anywhere = true;
        let g = ui.painter().layout_job(job);
        ui.painter().galley(pos2(inner.center().x, frame.bottom() + 6.0), g, ink);
        self.react(ui, s, at, &row, &resp, drop, out);
        let name = e.name.clone();
        resp.on_hover_text(name);
    }
}

const CELL: Vec2 = vec2(128.0, 138.0);

struct Cols {
    size: f32,
    modified: f32,
}

impl Cols {
    fn fit(width: f32, past: bool) -> Self {
        Self { size: if width > 400.0 { 80.0 } else { 0.0 }, modified: if width > 480.0 || past { 118.0 } else { 0.0 } }
    }
    fn after_name(&self) -> f32 {
        self.size + self.modified + 26.0
    }
}

fn file_icon(t: &Theme, e: &listing::Entry, accent: Color32, ignored: bool) -> (&'static str, FontId, Color32) {
    if e.enterable {
        let c = if ignored { t.faint } else { accent };
        return (if e.kind == Kind::Link { icon::FOLDER_SIMPLE_USER } else { icon::FOLDER }, solid(17.0), c);
    }
    let (g, c) = match extension(&e.name).as_str() {
        "rs" => (icon::FILE_RS, t.red),
        "js" | "mjs" | "cjs" | "jsx" => (icon::FILE_JS, t.past),
        "ts" | "mts" => (icon::FILE_TS, t.blue),
        "tsx" => (icon::FILE_TSX, t.blue),
        "py" => (icon::FILE_PY, t.blue),
        "c" | "h" => (icon::FILE_C, t.blue),
        "cpp" | "cc" | "hpp" => (icon::FILE_CPP, t.blue),
        "cs" => (icon::FILE_C_SHARP, t.violet),
        "css" | "scss" => (icon::FILE_CSS, t.violet),
        "html" | "htm" => (icon::FILE_HTML, t.red),
        "vue" => (icon::FILE_VUE, t.green),
        "sql" => (icon::FILE_SQL, t.violet),
        "go" | "java" | "kt" | "rb" | "php" | "swift" | "sh" | "ps1" | "lua" | "json" | "xml" | "uproject" => {
            (icon::FILE_CODE, t.dim)
        }
        "md" | "mdx" => (icon::FILE_MD, t.dim),
        "toml" | "yaml" | "yml" | "ini" | "env" => (icon::FILE_INI, t.dim),
        "lock" => (icon::FILE_LOCK, t.faint),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "avif" => (icon::FILE_IMAGE, t.green),
        "svg" => (icon::FILE_SVG, t.green),
        "mp4" | "mkv" | "mov" | "webm" | "avi" => (icon::FILE_VIDEO, t.violet),
        "mp3" | "wav" | "flac" | "ogg" => (icon::FILE_AUDIO, t.violet),
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "zst" => (icon::FILE_ZIP, t.dim),
        "pdf" => (icon::FILE_PDF, t.red),
        "csv" | "xlsx" | "xls" => (icon::FILE_XLS, t.green),
        "doc" | "docx" => (icon::FILE_DOC, t.blue),
        "txt" | "log" => (icon::FILE_TEXT, t.dim),
        _ => (icon::FILE, t.faint),
    };
    (g, body(17.0), if ignored { t.faint } else { c })
}

fn row_menu(ui: &mut Ui, s: &Shared, row: &Row, past: bool, in_repo: bool, edited: bool, out: &mut Vec<Cmd>) {
    let (t, pane) = (&s.t, s.index);
    ui.set_min_width(210.0);
    let e = &row.entry;
    let mut item = |ui: &mut Ui, text: &str, keys: &str, cmd: Cmd| {
        if ui
            .add(egui::Button::new(text).frame(false).right_text(egui::RichText::new(keys).weak().size(11.5)))
            .clicked()
        {
            out.push(cmd);
            ui.close();
        }
    };
    if past {
        item(ui, "Restore to now", "Ctrl+R", Cmd::Restore);
        if e.enterable {
            item(ui, "Open", "Enter", Cmd::Open(pane, e.name.clone()));
        }
        if s.dual {
            item(ui, "Copy to other pane", "F6", Cmd::ToOther);
        }
        ui.separator();
        item(ui, "Copy path from repository root", "", Cmd::CopyAs(CopyAs::Repo));
        return;
    }
    item(ui, "Open", "Enter", Cmd::Open(pane, e.name.clone()));
    if e.enterable {
        item(ui, "Open in new tab", "", Cmd::OpenTab(e.path.clone()));
        item(ui, "Pin to sidebar", "", Cmd::Pin(e.path.clone()));
    }
    item(ui, "Open in editor", "Ctrl+E", Cmd::Editor);
    ui.separator();
    item(ui, "Cut", "Ctrl+X", Cmd::Cut);
    item(ui, "Copy", "Ctrl+C", Cmd::Copy);
    if s.dual {
        item(ui, "Copy to other pane", "F6", Cmd::ToOther);
    }
    if !e.enterable {
        item(ui, "Copy SHA-256", "", Cmd::Hash);
    }
    ui.menu_button("Copy path as", |ui| {
        for (how, label) in CopyAs::ALL {
            let fits = match how {
                CopyAs::Wsl => cfg!(windows),
                CopyAs::Windows => !cfg!(windows) && e.path.starts_with("/mnt"),
                CopyAs::Repo | CopyAs::Permalink => in_repo,
                CopyAs::Forward => cfg!(windows),
                _ => true,
            };
            if fits && ui.add(egui::Button::new(label).frame(false)).clicked() {
                out.push(Cmd::CopyAs(how));
                ui.close();
            }
        }
    });
    let mut item = |ui: &mut Ui, text: egui::RichText, keys: &str, cmd: Cmd| {
        if ui
            .add(egui::Button::new(text).frame(false).right_text(egui::RichText::new(keys).weak().size(11.5)))
            .clicked()
        {
            out.push(cmd);
            ui.close();
        }
    };
    ui.separator();
    if archive::stem(&e.name).is_some() && !e.enterable {
        item(ui, "Extract here".into(), "", Cmd::Extract);
    }
    item(ui, "Compress to zip".into(), "", Cmd::Compress);
    if edited {
        item(ui, "Discard changes".into(), "", Cmd::Discard);
    }
    ui.separator();
    item(ui, "Rename".into(), "F2", Cmd::Rename);
    item(ui, egui::RichText::new("Delete").color(t.red), "Del", Cmd::Trash);
}

fn background_menu(ui: &mut Ui, out: &mut Vec<Cmd>) {
    ui.set_min_width(210.0);
    for (text, keys, cmd) in [
        ("New folder", "Ctrl+Shift+N", Cmd::NewItem(true)),
        ("New file", "Ctrl+N", Cmd::NewItem(false)),
        ("Paste", "Ctrl+V", Cmd::Paste(String::new())),
        ("Open terminal here", "Ctrl+`", Cmd::Terminal),
        ("Refresh", "F5", Cmd::Refresh),
    ] {
        if ui
            .add(egui::Button::new(text).frame(false).right_text(egui::RichText::new(keys).weak().size(11.5)))
            .clicked()
        {
            out.push(cmd);
            ui.close();
        }
    }
}

/// A small square icon button.
pub fn glyph(ui: &mut Ui, t: &Theme, rect: Rect, g: &str, enabled: bool, tip: &str) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let r = ui.interact(rect, ui.scope_id().with((g, rect.min.x as i32, rect.min.y as i32)), sense);
    if enabled && r.hovered() {
        ui.painter().rect_filled(rect, 6.0, t.raised.lerp_to_gamma(t.text, 0.06));
    }
    let ink = if !enabled {
        t.faint.gamma_multiply(0.5)
    } else if r.hovered() {
        t.text
    } else {
        t.dim
    };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, g, body(16.0), ink);
    let clicked = r.clicked();
    r.on_hover_text(tip);
    clicked
}

pub fn one_line(job: &mut LayoutJob, width: f32) {
    job.wrap =
        egui::text::TextWrapping { max_width: width.max(8.0), max_rows: 1, break_anywhere: true, ..Default::default() };
}

/// Text centred on `at.y`, cut with an ellipsis at `width`.
pub fn clipped(ui: &Ui, at: Pos2, width: f32, text: &str, font: FontId, ink: Color32) -> f32 {
    let mut job = LayoutJob::simple_singleline(text.into(), font, ink);
    one_line(&mut job, width);
    let g = ui.painter().layout_job(job);
    let w = g.size().x;
    ui.painter().galley(at - vec2(0.0, g.size().y / 2.0), g, ink);
    w
}

pub fn ago(when: SystemTime) -> String {
    let Ok(age) = SystemTime::now().duration_since(when) else { return "just now".into() };
    let s = age.as_secs();
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        86_400..2_592_000 => format!("{} d ago", s / 86_400),
        _ => {
            let when: time::OffsetDateTime = when.into();
            let when = time::UtcOffset::local_offset_at(when).map_or(when, |o| when.to_offset(o));
            when.format(time::macros::format_description!("[day padding:none] [month repr:short] [year]"))
                .unwrap_or_default()
        }
    }
}

pub fn right_aligned<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.with_layout(Layout::right_to_left(Align::Center), add).inner
}
