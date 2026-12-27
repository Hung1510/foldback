//! The right-hand panel: what the selected file says, what changed in it, and who changed it.

use crate::{
    app::Cmd,
    code,
    pane::{Tab, ago, clipped, right_aligned},
    theme::{Theme, body, bold, mono},
    work::{Latest, Msg, Preview, Row, Worker},
};
use eframe::egui::{self, Align2, Id, ScrollArea, Sense, Ui, Vec2, vec2};
use egui_phosphor::regular as icon;
use foldback_core::{
    compare::Side,
    git::{self, BlameLine, Commit, DiffLine, system_time},
    listing::{Kind, extension},
    paths::human_size,
};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Preview,
    Changes,
    History,
    Blame,
}

/// Everything that decides what the panel shows. A new key means new work.
#[derive(Clone, PartialEq)]
struct Key {
    path: PathBuf,
    past: Option<String>,
    page: Page,
    stamp: Option<std::time::SystemTime>,
    dark: bool,
    versus: Option<Versus>,
    round: u64,
}

/// The same name in the left and right pane, while comparing.
#[derive(Clone, PartialEq)]
pub struct Versus(pub Side, pub Side);

pub struct Inspector {
    pub page: Page,
    key: Option<Key>,
    /// Goes up when either side of a comparison may have changed on disk.
    pub round: u64,
    pub latest: Latest,
    ticket: u64,
    preview: Option<Preview>,
    texture: Option<egui::TextureHandle>,
    changes: Option<Result<Vec<DiffLine>, String>>,
    commits: Option<Vec<Commit>>,
    blame: Option<Result<Vec<BlameLine>, String>>,
}

const MAX_READ: u64 = 32 << 20;

impl Inspector {
    pub fn new() -> Self {
        Self {
            page: Page::Preview,
            key: None,
            round: 0,
            latest: Latest::default(),
            ticket: 0,
            preview: None,
            texture: None,
            changes: None,
            commits: None,
            blame: None,
        }
    }

    pub fn accept(&mut self, ctx: &egui::Context, msg: Msg) {
        match msg {
            Msg::Preview { ticket, preview } if ticket == self.ticket => {
                self.texture = None;
                if let Preview::Image { image, .. } = &preview {
                    self.texture = Some(ctx.load_texture("preview", image.clone(), egui::TextureOptions::LINEAR));
                }
                self.preview = Some(preview);
            }
            Msg::Changes { ticket, lines } if ticket == self.ticket => self.changes = Some(lines),
            Msg::Blame { ticket, lines } if ticket == self.ticket => self.blame = Some(lines),
            Msg::FileHistory { ticket, commits } if ticket == self.ticket => self.commits = Some(commits),
            _ => {}
        }
    }

    fn request(&mut self, tab: &Tab, row: &Row, versus: Option<Versus>, t: Theme, w: &Worker) {
        let key = Key {
            path: row.entry.path.clone(),
            past: tab.past.as_ref().map(|c| c.id.clone()),
            page: self.page,
            stamp: if tab.past.is_none() { row.entry.modified } else { None },
            dark: t.dark,
            versus: versus.filter(|_| self.page == Page::Changes),
            round: self.round,
        };
        if self.key.as_ref() == Some(&key) {
            return;
        }
        // Keep the old picture while scrubbing one file, so it morphs instead of blinking.
        if self.key.as_ref().is_none_or(|k| k.path != key.path || k.page != key.page) {
            (self.preview, self.changes, self.commits, self.texture, self.blame) = (None, None, None, None, None);
        }
        let ticket = self.latest.next();
        self.ticket = ticket;
        self.key = Some(key.clone());
        let entry = row.entry.clone();
        let repo = tab.repo.clone();
        let rel = repo.as_ref().and_then(|r| key.path.strip_prefix(r).ok()).map(Path::to_path_buf);
        let latest = self.latest.clone();
        match (self.page, repo, rel) {
            (Page::Preview, repo, rel) => w.spawn(move || {
                let preview = match (key.past, repo, rel) {
                    (Some(id), Some(root), Some(rel)) => git::read_at(&root, &id, &rel).map_err(|e| e.to_string()),
                    _ if entry.size > MAX_READ => Err(format!("Too big to preview ({})", human_size(entry.size))),
                    _ => std::fs::read(&entry.path).map_err(|e| e.to_string()),
                };
                Msg::Preview { ticket, preview: preview.map_or_else(Preview::Note, |b| render(&entry.name, &b, &t)) }
            }),
            (Page::Changes, ..) if key.versus.is_some() => w.spawn(move || {
                let Some(Versus(a, b)) = key.versus else { unreachable!() };
                // Missing on one side reads as empty, so the diff shows the whole file.
                let (old, new) = (a.read().unwrap_or_default(), b.read().unwrap_or_default());
                Msg::Changes { ticket, lines: git::diff(&old, &new).map_err(|e| e.to_string()) }
            }),
            (Page::Changes, Some(root), Some(rel)) => w.spawn(move || {
                let lines = git::diff_with_disk(&root, key.past.as_deref(), &rel).map_err(|e| e.to_string());
                Msg::Changes { ticket, lines }
            }),
            (Page::Blame, Some(root), Some(rel)) => w.spawn(move || {
                let lines = git::blame(&root, key.past.as_deref(), &rel).map_err(|e| e.to_string());
                Msg::Blame { ticket, lines }
            }),
            (Page::History, Some(root), Some(rel)) => w.spawn(move || {
                let commits = git::history(&root, &rel, 200, &|| latest.is(ticket)).unwrap_or_default();
                Msg::FileHistory { ticket, commits }
            }),
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        tab: &Tab,
        pane: usize,
        other: Option<(Side, Side)>,
        t: Theme,
        w: &Worker,
        out: &mut Vec<Cmd>,
    ) {
        // A folder has fewer pages. Remember the one that was open for the next file.
        let wanted = self.page;
        let shown = self.pages(ui, tab, pane, other, t, w, out);
        if self.page == shown {
            self.page = wanted;
        }
    }

    /// Returns the page it settled on before any click.
    #[allow(clippy::too_many_arguments)]
    fn pages(
        &mut self,
        ui: &mut Ui,
        tab: &Tab,
        pane: usize,
        other: Option<(Side, Side)>,
        t: Theme,
        w: &Worker,
        out: &mut Vec<Cmd>,
    ) -> Page {
        let picked = tab.picked();
        let row = match picked[..] {
            [one] => one.clone(),
            _ => {
                empty(ui, t, tab, &picked);
                return self.page;
            }
        };
        let e = &row.entry;
        let versus = other.map(|(a, b)| Versus(a.join(&e.name), b.join(&e.name)));
        let has_pages = tab.repo.is_some() || versus.is_some();
        if e.kind == Kind::Dir && matches!(self.page, Page::Changes | Page::Blame)
            || !has_pages
            || matches!(self.page, Page::History | Page::Blame) && tab.repo.is_none()
        {
            self.page = Page::Preview;
        }
        let settled = self.page;
        ui.add_space(12.0);
        let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
        clipped(ui, head.left_center() + vec2(14.0, 0.0), head.width() - 28.0, &e.name, bold(14.0), t.text);
        let mut facts = vec![];
        if e.kind == Kind::File || e.size > 0 {
            facts.push(human_size(e.size));
        }
        facts.push(match &tab.past {
            Some(c) => format!("as of {}, {}", c.short(), ago(system_time(c.at))),
            None => e.modified.map(ago).unwrap_or_default(),
        });
        let (sub, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
        let ink = if tab.past.is_some() { t.past } else { t.dim };
        clipped(
            ui,
            sub.left_center() + vec2(14.0, 0.0),
            sub.width() - 28.0,
            &facts.join("  \u{b7}  "),
            body(12.0),
            ink,
        );

        if has_pages {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.spacing_mut().item_spacing.x = 2.0;
                for (page, label) in [
                    (Page::Preview, "Preview"),
                    (
                        Page::Changes,
                        match (&versus, &tab.past) {
                            (Some(_), _) => "Left to right",
                            (None, Some(_)) => "Since then",
                            (None, None) => "Changes",
                        },
                    ),
                    (Page::History, "History"),
                    (Page::Blame, "Blame"),
                ] {
                    let no_file = e.kind == Kind::Dir && matches!(page, Page::Changes | Page::Blame);
                    if no_file || matches!(page, Page::History | Page::Blame) && tab.repo.is_none() {
                        continue;
                    }
                    let on = self.page == page;
                    let text = egui::RichText::new(label).size(12.5).color(if on { t.text } else { t.dim });
                    if ui
                        .add(
                            egui::Button::new(text)
                                .fill(if on { t.raised } else { t.panel })
                                .stroke(egui::Stroke::NONE),
                        )
                        .clicked()
                    {
                        self.page = page;
                    }
                }
            });
        }
        ui.add_space(4.0);
        ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), egui::Stroke::new(1.0, t.line));
        ui.add_space(6.0);
        if e.kind == Kind::Dir && self.page == Page::Preview {
            pad(ui, |ui| {
                ui.colored_label(
                    t.dim,
                    if tab.past.is_some() {
                        "Press Ctrl+R to bring this folder back."
                    } else {
                        "Press Enter to open this folder."
                    },
                );
            });
            return settled;
        }
        let comparing = versus.is_some();
        self.request(tab, &row, versus, t, w);
        let id = Id::unique(&e.path).value();
        match self.page {
            Page::Preview => match &self.preview {
                Some(Preview::Code(c)) => c.show(ui, &t, id),
                Some(Preview::Image { full, .. }) => {
                    if let Some(tex) = &self.texture {
                        let room = ui.available_size() - Vec2::new(28.0, 50.0);
                        let size = tex.resolution_vec2();
                        let scale = (room.x / size.x).min(room.y / size.y).min(1.0);
                        ui.vertical_centered(|ui| {
                            ui.add_space(8.0);
                            ui.add(egui::Image::new((tex.id(), size * scale)).corner_radius(4));
                            ui.colored_label(t.dim, format!("{} \u{d7} {}", full[0], full[1]));
                        });
                    }
                }
                Some(Preview::Note(n)) => pad(ui, |ui| {
                    ui.colored_label(t.dim, n);
                }),
                None => {}
            },
            Page::Changes => match &self.changes {
                Some(Ok(lines)) if lines.is_empty() => pad(ui, |ui| {
                    ui.colored_label(
                        t.dim,
                        if comparing {
                            "The same on both sides."
                        } else if tab.past.is_some() {
                            "The file is the same today."
                        } else {
                            "No changes since the last commit."
                        },
                    );
                }),
                Some(Ok(lines)) => code::show_diff(ui, &t, lines, id),
                Some(Err(e)) => pad(ui, |ui| {
                    ui.colored_label(t.dim, e);
                }),
                None => {}
            },
            Page::Blame => self.show_blame(ui, pane, t, out),
            Page::History => self.history(ui, tab, pane, t, out),
        }
        settled
    }

    fn show_blame(&self, ui: &mut Ui, pane: usize, t: Theme, out: &mut Vec<Cmd>) {
        let lines = match &self.blame {
            Some(Ok(lines)) => lines,
            Some(Err(e)) => {
                return pad(ui, |ui| {
                    ui.colored_label(t.dim, e);
                });
            }
            None => return,
        };
        const LINE: f32 = 18.0;
        const WHO: f32 = 150.0;
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::vertical().id_salt("blame").auto_shrink(false).show_rows(ui, LINE, lines.len(), |ui, range| {
            for n in range {
                let line = &lines[n];
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), LINE), Sense::click());
                let y = r.center().y;
                let id = line.commit.as_ref().map(|c| &c.id);
                let first = n == 0 || lines[n - 1].commit.as_ref().map(|c| &c.id) != id;
                if resp.hovered() {
                    ui.painter().rect_filled(r, 0.0, t.hover);
                }
                if first {
                    if n > 0 {
                        ui.painter().hline(r.x_range(), r.top(), egui::Stroke::new(1.0, t.line.gamma_multiply(0.6)));
                    }
                    let who = line.commit.as_ref().map_or("not committed".into(), |c| {
                        format!("{} {}", c.author.split(' ').next().unwrap_or_default(), ago(system_time(c.at)))
                    });
                    let ink = if line.commit.is_none() { t.blue } else { t.dim };
                    clipped(ui, egui::pos2(r.left() + 12.0, y), WHO - 18.0, &who, body(11.5), ink);
                }
                let text: String = line.text.chars().take(400).collect::<String>().replace('\t', "    ");
                clipped(ui, egui::pos2(r.left() + WHO, y), r.width() - WHO - 6.0, &text, mono(12.0), t.text);
                if let Some(c) = &line.commit {
                    let tip = format!("{}\n{}, {}\nClick to go to this moment", c.summary, c.author, c.short());
                    if resp.on_hover_text(tip).clicked() {
                        out.push(Cmd::Seek(pane, Some((**c).clone())));
                    }
                }
            }
        });
    }

    fn history(&self, ui: &mut Ui, tab: &Tab, pane: usize, t: Theme, out: &mut Vec<Cmd>) {
        let Some(commits) = &self.commits else { return };
        if commits.is_empty() {
            pad(ui, |ui| {
                ui.colored_label(t.dim, "Not committed yet.");
            });
            return;
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::vertical().auto_shrink(false).show_rows(ui, 46.0, commits.len(), |ui, range| {
            for c in &commits[range] {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
                let on = tab.past.as_ref().is_some_and(|p| p.id == c.id);
                if on || resp.hovered() {
                    let fill = if on { t.tint(t.past, 0.18) } else { t.hover };
                    ui.painter().rect_filled(r.shrink2(vec2(6.0, 1.0)), 5.0, fill);
                }
                let x = r.left() + 16.0;
                clipped(ui, egui::pos2(x, r.top() + 15.0), r.width() - 30.0, &c.summary, body(13.0), t.text);
                let who = format!("{}, {}", c.author, ago(system_time(c.at)));
                clipped(ui, egui::pos2(x, r.top() + 32.0), r.width() - 100.0, &who, body(11.5), t.dim);
                ui.painter().text(
                    egui::pos2(r.right() - 14.0, r.top() + 32.0),
                    Align2::RIGHT_CENTER,
                    c.short(),
                    mono(11.0),
                    t.faint,
                );
                if resp.on_hover_text("Go to this moment").clicked() {
                    out.push(Cmd::Seek(pane, Some(c.clone())));
                }
            }
        });
    }
}

fn pad(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 6)).show(ui, add);
}

fn empty(ui: &mut Ui, t: Theme, tab: &Tab, picked: &[&Row]) {
    pad(ui, |ui| {
        ui.add_space(6.0);
        let (title, rows): (String, Vec<&Row>) = if picked.is_empty() {
            (tab.title(), tab.shown.iter().map(|&i| &tab.rows[i]).collect())
        } else {
            (format!("{} selected", picked.len()), picked.to_vec())
        };
        ui.label(egui::RichText::new(title).font(bold(14.0)));
        let dirs = rows.iter().filter(|r| r.entry.enterable).count();
        let bytes: u64 = rows.iter().map(|r| r.entry.size).sum();
        for (g, k, v) in [
            (icon::FOLDER, "Folders", dirs.to_string()),
            (icon::FILE, "Files", (rows.len() - dirs).to_string()),
            (icon::HARD_DRIVE, "Total size", human_size(bytes)),
        ] {
            ui.horizontal(|ui| {
                ui.colored_label(t.dim, format!("{g}  {k}"));
                right_aligned(ui, |ui| ui.label(v));
            });
        }
    });
}

fn render(name: &str, bytes: &[u8], t: &Theme) -> Preview {
    let ext = extension(name);
    if crate::thumbs::is_picture(&ext) {
        return picture(bytes, 1600)
            .map(|(image, full)| Preview::Image { image, full })
            .unwrap_or_else(|e| Preview::Note(format!("This image could not be read: {e}")));
    }
    if ext == "svg"
        && let Ok(image) = egui_extras::image::load_svg_bytes(bytes, &Default::default())
    {
        let full = image.resolution();
        return Preview::Image { image, full };
    }
    match code::highlight(name, bytes, t) {
        Some(_) if bytes.is_empty() => Preview::Note("Empty file".into()),
        Some(code) => Preview::Code(code),
        None => Preview::Note(format!("No preview for this kind of file ({})", human_size(bytes.len() as u64))),
    }
}

/// Decodes an image, shrunk to fit `max`, with its original size.
pub fn picture(bytes: &[u8], max: u32) -> Result<(egui::ColorImage, [usize; 2]), image::ImageError> {
    use image::{ImageDecoder, ImageReader, Limits};
    let mut reader = ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let turn = decoder.orientation()?;
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(turn);
    let full = [img.width() as usize, img.height() as usize];
    let small = if img.width().max(img.height()) > max { img.thumbnail(max, max) } else { img };
    let rgba = small.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok((egui::ColorImage::from_rgba_unmultiplied(size, &rgba), full))
}
