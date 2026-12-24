//! Full-width tools: work at risk, space to reclaim, and the undo history.

use crate::{
    app::Cmd,
    overlay::button,
    pane::{ago, clipped, name_of, right_aligned},
    theme::{Theme, body, bold},
};
use eframe::egui::{self, Align2, Color32, Rect, RichText, ScrollArea, Sense, Ui, pos2, vec2};
use egui_phosphor::regular as icon;
use foldback_core::{
    git::{RepoSummary, system_time},
    journal::{Kind, Op, State},
    paths::human_size,
    reclaim::Junk,
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Files,
    Repos,
    Reclaim,
    History,
}

#[derive(Default)]
pub struct Tools {
    pub root: PathBuf,
    pub repos: Option<Vec<RepoSummary>>,
    pub junk: Option<Vec<Junk>>,
    pub checked: HashSet<PathBuf>,
    pub vault: Option<u64>,
}

fn heading(ui: &mut Ui, t: Theme, title: &str, text: &str, out: &mut Vec<Cmd>) {
    ui.add_space(18.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).font(bold(20.0)));
        right_aligned(ui, |ui| {
            if ui.add(egui::Button::new(format!("{}  Close", icon::X)).frame(false)).clicked() {
                out.push(Cmd::View(View::Files));
            }
        });
    });
    ui.colored_label(t.dim, text);
    ui.add_space(12.0);
}

fn row(ui: &mut Ui, t: Theme, height: f32) -> (Rect, egui::Response) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 6.0, t.hover);
    }
    ui.painter().hline(r.x_range(), r.bottom(), egui::Stroke::new(1.0, t.line.gamma_multiply(0.6)));
    (r, resp)
}

fn waiting(ui: &mut Ui, t: Theme, text: &str) {
    ui.horizontal(|ui| {
        ui.add(egui::Spinner::new().size(16.0).color(t.now));
        ui.colored_label(t.dim, text);
    });
}

fn under(path: &Path, root: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(p) if !p.as_os_str().is_empty() => p.display().to_string(),
        _ => path.display().to_string(),
    }
}

/// A small coloured label, right-aligned at `x`. Returns where the next one ends.
fn pill(ui: &Ui, t: Theme, x: f32, y: f32, text: &str, color: Color32) -> f32 {
    let g = ui.painter().layout_no_wrap(text.into(), body(12.0), color);
    let r = Rect::from_min_max(pos2(x - g.size().x - 14.0, y - 10.0), pos2(x, y + 10.0));
    ui.painter().rect_filled(r, 10.0, t.tint(color, 0.14));
    ui.painter().galley(pos2(r.left() + 7.0, y - g.size().y / 2.0), g, color);
    r.left() - 6.0
}

pub fn repos(ui: &mut Ui, t: Theme, tools: &Tools, out: &mut Vec<Cmd>) {
    let place = name_of(&tools.root);
    heading(
        ui,
        t,
        "Work only on this machine",
        &format!("Repositories under {place} with commits, stashes or edits that no remote has."),
        out,
    );
    let Some(all) = &tools.repos else { return waiting(ui, t, "Checking repositories\u{2026}") };
    let risky: Vec<_> = all.iter().filter(|r| r.at_risk()).collect();
    if risky.is_empty() {
        let text = if all.is_empty() {
            "No repositories here. Open a folder that holds your projects and try again.".into()
        } else {
            format!("All {} repositories are clean and pushed.", all.len())
        };
        ui.colored_label(t.dim, text);
        return;
    }
    ui.spacing_mut().item_spacing.y = 0.0;
    ScrollArea::vertical().auto_shrink(false).show_rows(ui, 52.0, risky.len(), |ui, range| {
        for r in &risky[range] {
            let (rect, resp) = row(ui, t, 52.0);
            let x = rect.left() + 12.0;
            let mut right = rect.right() - 12.0;
            let y = rect.center().y;
            if r.stashes > 0 {
                right = pill(ui, t, right, y, &format!("{} stashed", r.stashes), t.violet);
            }
            if r.unpushed > 0 {
                let what = match (r.has_remote, r.unpushed) {
                    (true, _) => "unpushed",
                    (false, 1) => "commit, no remote",
                    (false, _) => "commits, no remote",
                };
                right = pill(ui, t, right, y, &format!("{} {what}", r.unpushed), t.red);
            }
            if r.changed > 0 {
                right = pill(ui, t, right, y, &format!("{} uncommitted", r.changed), t.blue);
            }
            clipped(ui, pos2(x, rect.top() + 18.0), right - x - 10.0, &under(&r.path, &tools.root), bold(13.5), t.text);
            let last = r
                .last_commit
                .as_ref()
                .map_or("no commits yet".into(), |c| format!("{}, {}", c.summary, ago(system_time(c.at))));
            let line = format!("{} {}  \u{b7}  {last}", icon::GIT_BRANCH, r.branch);
            clipped(ui, pos2(x, rect.top() + 36.0), right - x - 10.0, &line, body(12.0), t.dim);
            if resp.clicked() {
                out.push(Cmd::GoHere(r.path.clone()));
            }
        }
    });
}

pub fn reclaim(ui: &mut Ui, t: Theme, tools: &mut Tools, out: &mut Vec<Cmd>) {
    let place = name_of(&tools.root);
    heading(
        ui,
        t,
        "Space you can rebuild",
        &format!("Build output and caches under {place}. Folders with tracked files or a repository inside are kept."),
        out,
    );
    let Some(all) = &tools.junk else { return waiting(ui, t, "Measuring build folders\u{2026}") };
    if all.is_empty() {
        ui.colored_label(t.dim, "No build output found here.");
        return;
    }
    let ok: Vec<&Junk> = all.iter().filter(|j| j.blocked.is_none()).collect();
    let chosen: Vec<&&Junk> = ok.iter().filter(|j| tools.checked.contains(&j.path)).collect();
    let bytes: u64 = chosen.iter().map(|j| j.bytes).sum();
    let mut set: Option<HashSet<PathBuf>> = None;
    ui.horizontal(|ui| {
        ui.label(RichText::new(human_size(bytes)).font(bold(26.0)));
        ui.colored_label(t.dim, format!("of {} selected", human_size(ok.iter().map(|j| j.bytes).sum())));
        right_aligned(ui, |ui| {
            let go = ui.add_enabled_ui(bytes > 0, |ui| button(ui, t, "Delete selected", true)).inner;
            if go {
                out.push(Cmd::AskReclaim(bytes, chosen.len()));
            }
            for (label, days) in [("Idle 30 days", 30), ("All", 0)] {
                if button(ui, t, label, false) {
                    set = Some(ok.iter().filter(|j| j.idle_days >= days).map(|j| j.path.clone()).collect());
                }
            }
        });
    });
    ui.add_space(8.0);
    let most = all.first().map_or(1, |j| j.bytes.max(1));
    ui.spacing_mut().item_spacing.y = 0.0;
    ScrollArea::vertical().auto_shrink(false).show_rows(ui, 46.0, all.len(), |ui, range| {
        for j in &all[range] {
            let (rect, resp) = row(ui, t, 46.0);
            let on = tools.checked.contains(&j.path);
            let mid = rect.center().y;
            let share = rect.width() * (j.bytes as f32 / most as f32);
            let color = if j.blocked.is_some() { t.faint } else { t.now };
            let bar = Rect::from_min_size(pos2(rect.left(), rect.bottom() - 2.0), vec2(share, 2.0));
            ui.painter().rect_filled(bar, 0.0, color.gamma_multiply(if on { 0.9 } else { 0.35 }));
            let (g, c) = match (&j.blocked, on) {
                (Some(_), _) => (icon::SHIELD_CHECK, t.dim),
                (_, true) => (icon::CHECK_SQUARE, t.now),
                _ => (icon::SQUARE, t.dim),
            };
            ui.painter().text(pos2(rect.left() + 18.0, mid), Align2::CENTER_CENTER, g, body(18.0), c);
            ui.painter().text(
                pos2(rect.left() + 104.0, mid),
                Align2::RIGHT_CENTER,
                human_size(j.bytes),
                bold(13.0),
                if j.blocked.is_some() { t.dim } else { t.text },
            );
            let x = rect.left() + 122.0;
            let w = rect.width() - 300.0;
            clipped(ui, pos2(x, rect.top() + 15.0), w, &under(&j.path, &tools.root), body(13.5), t.text);
            let note = match &j.blocked {
                Some(why) => format!("Kept: {why}"),
                None => format!("{}. Comes back with {}", j.what, j.rebuild),
            };
            clipped(
                ui,
                pos2(x, rect.top() + 32.0),
                w,
                &note,
                body(12.0),
                if j.blocked.is_some() { t.past } else { t.dim },
            );
            let idle = if j.idle_days == 0 { "used today".into() } else { format!("idle {} days", j.idle_days) };
            ui.painter().text(pos2(rect.right() - 12.0, mid), Align2::RIGHT_CENTER, idle, body(12.5), t.dim);
            if resp.clicked() && j.blocked.is_none() {
                let mut now = tools.checked.clone();
                if !now.remove(&j.path) {
                    now.insert(j.path.clone());
                }
                set = Some(now);
            }
        }
    });
    if let Some(s) = set {
        tools.checked = s;
    }
}

pub fn history(ui: &mut Ui, t: Theme, ops: &[Op], tools: &Tools, out: &mut Vec<Cmd>) {
    heading(
        ui,
        t,
        "Undo history",
        "Everything done in this app or with fb, including before a restart. Undo any line if nothing newer is in its way.",
        out,
    );
    if let Some(v) = tools.vault.filter(|v| *v > 0) {
        ui.horizontal(|ui| {
            ui.colored_label(t.dim, format!("The vault holds {} of deleted and replaced files.", human_size(v)));
            if ui.link("Empty what is older than 30 days").clicked() {
                out.push(Cmd::Purge);
            }
        });
        ui.add_space(8.0);
    }
    if ops.is_empty() {
        ui.colored_label(t.dim, "Nothing yet.");
        return;
    }
    ui.spacing_mut().item_spacing.y = 0.0;
    ScrollArea::vertical().auto_shrink(false).show_rows(ui, 40.0, ops.len(), |ui, range| {
        for i in range {
            let op = &ops[ops.len() - 1 - i];
            let (rect, resp) = row(ui, t, 40.0);
            let mid = rect.center().y;
            let live = op.can_undo();
            let g = match op.kind {
                Kind::Copy => icon::COPY,
                Kind::Move => icon::ARROW_BEND_UP_RIGHT,
                Kind::Rename => icon::TEXT_AA,
                Kind::Trash => icon::TRASH,
                Kind::NewFolder => icon::FOLDER_PLUS,
                Kind::NewFile => icon::FILE_PLUS,
                Kind::Discard => icon::ERASER,
                Kind::Extract | Kind::Compress => icon::FILE_ZIP,
                Kind::Restore => icon::CLOCK_COUNTER_CLOCKWISE,
                Kind::Reclaim => icon::BROOM,
            };
            let ink = if live { t.text } else { t.faint };
            ui.painter().text(
                pos2(rect.left() + 18.0, mid),
                Align2::CENTER_CENTER,
                g,
                body(17.0),
                if live { t.now } else { t.faint },
            );
            let w = clipped(ui, pos2(rect.left() + 40.0, mid), rect.width() - 340.0, &op.title, body(13.5), ink);
            let note = match op.state {
                State::Applied => "",
                State::Undone => "undone",
                State::Failed => "failed, put back",
                State::Interrupted => "interrupted",
                State::Purged => "vault emptied",
                State::Permanent => "permanent",
            };
            let color = if op.state == State::Interrupted { t.red } else { t.faint };
            clipped(ui, pos2(rect.left() + 52.0 + w, mid), 130.0, note, body(12.0), color);
            let when = format!("{}  \u{b7}  {}", ago(system_time(op.at as i64)), op.by);
            ui.painter().text(pos2(rect.right() - 86.0, mid), Align2::RIGHT_CENTER, when, body(12.0), t.dim);
            if live {
                let b = Rect::from_center_size(pos2(rect.right() - 40.0, mid), vec2(62.0, 26.0));
                let r = ui.interact(b, resp.id.with("undo"), Sense::click());
                ui.painter().rect_filled(b, 6.0, if r.hovered() { t.now.gamma_multiply(0.3) } else { t.raised });
                ui.painter().text(b.center(), Align2::CENTER_CENTER, "Undo", body(12.5), t.text);
                if r.clicked() {
                    out.push(Cmd::UndoId(op.id, false));
                }
            }
        }
    });
}
