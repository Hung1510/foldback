use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke, TextStyle, Vec2,
};
use foldback_core::git::Status;
use std::sync::Arc;

/// Teal means the present, amber means the past. Nothing else uses either colour.
#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub bg: Color32,
    pub panel: Color32,
    pub raised: Color32,
    pub hover: Color32,
    pub line: Color32,
    pub text: Color32,
    pub dim: Color32,
    pub faint: Color32,
    pub now: Color32,
    pub past: Color32,
    pub red: Color32,
    pub green: Color32,
    pub blue: Color32,
    pub violet: Color32,
}

const fn hex(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub const DARK: Theme = Theme {
    dark: true,
    bg: hex(0x12151a),
    panel: hex(0x171b21),
    raised: hex(0x1f252d),
    hover: hex(0x1c2128),
    line: hex(0x272e38),
    text: hex(0xe4e7ec),
    dim: hex(0x97a1af),
    faint: hex(0x667080),
    now: hex(0x45c4b0),
    past: hex(0xe5ae55),
    red: hex(0xf07b78),
    green: hex(0x86c97a),
    blue: hex(0x7fb2f7),
    violet: hex(0xb79cf2),
};

pub const LIGHT: Theme = Theme {
    dark: false,
    bg: hex(0xffffff),
    panel: hex(0xf3f5f7),
    raised: hex(0xffffff),
    hover: hex(0xf0f3f6),
    line: hex(0xdbe0e6),
    text: hex(0x1b2027),
    dim: hex(0x566273),
    faint: hex(0x7d8897),
    now: hex(0x0b7f70),
    past: hex(0x9a6000),
    red: hex(0xc0362f),
    green: hex(0x2f7d32),
    blue: hex(0x1f63c4),
    violet: hex(0x6a45bd),
};

pub const ROW: f32 = 27.0;

impl Theme {
    pub fn accent(&self, past: bool) -> Color32 {
        if past { self.past } else { self.now }
    }

    /// `amount` of `over` mixed into the background, 0 to 1.
    pub fn tint(&self, over: Color32, amount: f32) -> Color32 {
        self.bg.lerp_to_gamma(over, amount)
    }

    pub fn status(&self, s: Status) -> (Color32, &'static str, &'static str) {
        match s {
            Status::Conflicted => (self.red, "!", "Conflict"),
            Status::Modified => (self.blue, "M", "Modified"),
            Status::Deleted => (self.red, "D", "Contains deletions"),
            Status::Staged => (self.green, "S", "Staged"),
            Status::Untracked => (self.green, "U", "Not tracked yet"),
            Status::Ignored => (self.faint, "", "Ignored by Git"),
        }
    }

    pub fn apply(&self, ctx: &egui::Context) {
        let base = if self.dark { egui::Theme::Dark } else { egui::Theme::Light };
        ctx.set_theme(base);
        ctx.style_mut_of(base, |s| {
            s.text_styles = [
                (TextStyle::Small, body(11.5)),
                (TextStyle::Body, body(13.5)),
                (TextStyle::Button, body(13.5)),
                (TextStyle::Heading, bold(19.0)),
                (TextStyle::Monospace, mono(12.5)),
            ]
            .into();
            s.spacing.item_spacing = Vec2::new(8.0, 6.0);
            s.spacing.button_padding = Vec2::new(10.0, 5.0);
            s.spacing.interact_size.y = 26.0;
            s.spacing.menu_margin = Margin::same(6);
            s.spacing.scroll = egui::style::ScrollStyle::thin();
            s.interaction.selectable_labels = false;
            let v = &mut s.visuals;
            v.override_text_color = Some(self.text);
            v.panel_fill = self.panel;
            v.window_fill = self.raised;
            v.window_stroke = Stroke::new(1.0, self.line);
            v.window_corner_radius = CornerRadius::same(10);
            v.menu_corner_radius = CornerRadius::same(8);
            v.extreme_bg_color = self.bg;
            v.selection.bg_fill = self.now.gamma_multiply(0.35);
            v.selection.stroke = Stroke::new(1.0, self.now);
            v.hyperlink_color = self.now;
            let r = CornerRadius::same(6);
            for (w, fill, stroke) in [
                (&mut v.widgets.noninteractive, self.panel, self.line),
                (&mut v.widgets.inactive, self.raised, self.line.lerp_to_gamma(self.text, 0.18)),
                (&mut v.widgets.hovered, self.hover.lerp_to_gamma(self.text, 0.06), self.faint),
                (&mut v.widgets.active, self.hover.lerp_to_gamma(self.text, 0.12), self.now),
                (&mut v.widgets.open, self.hover, self.faint),
            ] {
                w.bg_fill = fill;
                w.weak_bg_fill = fill;
                w.bg_stroke = Stroke::new(1.0, stroke);
                w.fg_stroke = Stroke::new(1.0, self.text);
                w.corner_radius = r;
                w.expansion = 0.0;
            }
        });
    }
}

pub fn body(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}
pub fn solid(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("solid".into()))
}

pub fn fonts(system: bool) -> FontDefinitions {
    let mut f = FontDefinitions::default();
    let mut add = |name: &str, bytes: &'static [u8]| {
        f.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
    };
    add("inter", include_bytes!("../assets/fonts/Inter-Regular.ttf"));
    add("inter-bold", include_bytes!("../assets/fonts/Inter-SemiBold.ttf"));
    add("jetbrains", include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"));
    egui_phosphor::add_to_fonts(&mut f, egui_phosphor::Variant::Regular);
    f.font_data.insert("solid".into(), Arc::new(egui_phosphor::Variant::Fill.font_data()));
    let mut fallback: Vec<String> = f.families[&FontFamily::Proportional].clone();
    if system {
        for (i, path) in SYSTEM.iter().filter(|p| std::path::Path::new(p).exists()).enumerate() {
            if let Ok(bytes) = std::fs::read(path) {
                f.font_data.insert(format!("system{i}"), Arc::new(FontData::from_owned(bytes)));
                fallback.push(format!("system{i}"));
            }
        }
    }
    let with = |first: &str| std::iter::once(first.to_owned()).chain(fallback.iter().cloned()).collect::<Vec<_>>();
    f.families.insert(FontFamily::Proportional, with("inter"));
    f.families.insert(FontFamily::Name("bold".into()), with("inter-bold"));
    f.families.insert(FontFamily::Monospace, with("jetbrains"));
    f.families.insert(FontFamily::Name("solid".into()), vec!["solid".into()]);
    f
}

/// System fonts big enough that they are only read once a name needs them.
const SYSTEM: &[&str] = &[
    r"C:\Windows\Fonts\seguisym.ttf",
    r"C:\Windows\Fonts\msyh.ttc",
    r"C:\Windows\Fonts\meiryo.ttc",
    r"C:\Windows\Fonts\malgun.ttf",
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/System/Library/Fonts/AppleSDGothicNeo.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
];

pub fn needs_system_font(name: &str) -> bool {
    name.chars()
        .any(|c| c >= '\u{1f000}' || ('\u{2e80}'..='\u{d7ff}').contains(&c) || ('\u{f900}'..='\u{faff}').contains(&c))
}
