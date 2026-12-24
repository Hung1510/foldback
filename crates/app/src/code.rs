//! Highlighted source text, prepared off the UI thread and drawn one visible line at a time.

use crate::theme::{Theme, mono};
use eframe::egui::{self, Align2, Color32, ScrollArea, Sense, Vec2, text::LayoutJob};
use foldback_core::git::DiffLine;
use std::{path::Path, str::FromStr, sync::LazyLock};
use syntect::{
    easy::HighlightLines,
    highlighting::{Color, ScopeSelectors, StyleModifier, Theme as Syntax, ThemeItem, ThemeSettings},
    parsing::SyntaxSet,
};

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
const MAX_BYTES: usize = 512 << 10;
const MAX_LINE: usize = 600;

pub struct Code {
    lines: Vec<Vec<(Color32, String)>>,
    cut: bool,
}

fn syntax_theme(t: &Theme) -> Syntax {
    let color = |c: Color32| Color { r: c.r(), g: c.g(), b: c.b(), a: 255 };
    let rule = |scopes: &str, c: Color32| ThemeItem {
        scope: ScopeSelectors::from_str(scopes).unwrap_or_default(),
        style: StyleModifier { foreground: Some(color(c)), ..Default::default() },
    };
    Syntax {
        settings: ThemeSettings { foreground: Some(color(t.text)), ..Default::default() },
        scopes: vec![
            rule("comment", t.faint),
            rule("string, constant.character", t.green),
            rule("constant.numeric, constant.language, constant.other", t.violet),
            rule("keyword, storage", t.blue),
            rule("entity.name.function, support.function", t.now),
            rule("entity.name.type, entity.name.class, support.type, entity.name.tag", t.violet),
            rule("entity.other.attribute-name, variable.parameter", t.dim),
            rule("markup.heading", t.blue),
        ],
        ..Default::default()
    }
}

/// None when the bytes are not text.
pub fn highlight(name: &str, bytes: &[u8], t: &Theme) -> Option<Code> {
    if bytes.iter().take(8000).any(|&b| b == 0) {
        return None;
    }
    let cut = bytes.len() > MAX_BYTES;
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_BYTES)]);
    let ext = Path::new(name).extension().unwrap_or_default().to_string_lossy();
    let ext = match &*ext {
        // Close relatives that the bundled grammars do cover.
        "ts" | "tsx" | "jsx" | "mjs" | "cjs" => "js",
        "toml" | "lock" | "ini" | "cfg" => "yaml",
        "kt" | "kts" | "dart" => "java",
        "vue" | "svelte" => "html",
        "scss" | "less" => "css",
        other => other,
    };
    let syntax = SYNTAXES
        .find_syntax_by_extension(ext)
        .or_else(|| SYNTAXES.find_syntax_by_token(name))
        .or_else(|| SYNTAXES.find_syntax_by_first_line(&text))
        .unwrap_or_else(|| SYNTAXES.find_syntax_plain_text());
    let theme = syntax_theme(t);
    let mut h = HighlightLines::new(syntax, &theme);
    let clean = |s: &str| s.trim_end_matches(['\n', '\r']).replace('\t', "    ");
    let lines = text
        .split_inclusive('\n')
        .map(|line| {
            if line.len() > MAX_LINE {
                return vec![(t.text, clean(&line.chars().take(MAX_LINE).collect::<String>()))];
            }
            match h.highlight_line(line, &SYNTAXES) {
                Ok(parts) => parts
                    .into_iter()
                    .map(|(s, p)| (Color32::from_rgb(s.foreground.r, s.foreground.g, s.foreground.b), clean(p)))
                    .collect(),
                Err(_) => vec![(t.text, clean(line))],
            }
        })
        .collect();
    Some(Code { lines, cut })
}

const LINE: f32 = 18.0;

impl Code {
    pub fn show(&self, ui: &mut egui::Ui, t: &Theme, id: u64) {
        let digits = self.lines.len().to_string().len().max(2) as f32;
        let gutter = digits * 7.6 + 18.0;
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::both().id_salt(("code", id)).auto_shrink(false).show_rows(
            ui,
            LINE,
            self.lines.len(),
            |ui, range| {
                for n in range {
                    let mut job = LayoutJob::default();
                    job.wrap.max_width = f32::INFINITY;
                    for (color, text) in &self.lines[n] {
                        job.append(text, 0.0, egui::TextFormat::simple(mono(12.5), *color));
                    }
                    let galley = ui.painter().layout_job(job);
                    let size = Vec2::new((gutter + galley.size().x + 16.0).max(ui.available_width()), LINE);
                    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                    let num = rect.left_center() + Vec2::new(gutter - 10.0, 0.0);
                    ui.painter().text(num, Align2::RIGHT_CENTER, n + 1, mono(11.5), t.faint);
                    let y = rect.center().y - galley.size().y / 2.0;
                    ui.painter().galley(egui::pos2(rect.left() + gutter, y), galley, t.text);
                }
            },
        );
        if self.cut {
            ui.weak("Only the start of this file is shown.");
        }
    }
}

pub fn show_diff(ui: &mut egui::Ui, t: &Theme, lines: &[DiffLine], id: u64) {
    ui.spacing_mut().item_spacing.y = 0.0;
    ScrollArea::both().id_salt(("diff", id)).auto_shrink(false).show_rows(ui, LINE, lines.len(), |ui, range| {
        for line in &lines[range] {
            let (sign, text, color, fill) = match line {
                DiffLine::Hunk(s) => ("", s, t.faint, t.hover),
                DiffLine::Same(s) => ("", s, t.dim, Color32::TRANSPARENT),
                DiffLine::Add(s) => ("+", s, t.text, t.tint(t.green, 0.16)),
                DiffLine::Del(s) => ("\u{2212}", s, t.text, t.tint(t.red, 0.16)),
            };
            let short: String = text.chars().take(MAX_LINE).collect::<String>().replace('\t', "    ");
            let galley = ui.painter().layout_no_wrap(short, mono(12.5), color);
            let size = Vec2::new((galley.size().x + 40.0).max(ui.available_width()), LINE);
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            ui.painter().rect_filled(rect, 0.0, fill);
            ui.painter().text(rect.left_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, sign, mono(12.5), color);
            let y = rect.center().y - galley.size().y / 2.0;
            ui.painter().galley(egui::pos2(rect.left() + 24.0, y), galley, color);
        }
    });
}
