//! Small pictures for the grid, decoded in the background and kept while they are useful.

use crate::{
    inspector::picture,
    work::{Latest, Msg, Worker},
};
use eframe::egui::{Context, TextureHandle, TextureOptions};
use foldback_core::listing::Entry;
use std::{collections::HashMap, path::PathBuf, time::SystemTime};

pub type Key = (PathBuf, Option<SystemTime>);

enum Thumb {
    Wanted,
    Ready(TextureHandle),
    /// Not a picture we can read, so do not ask again.
    Never,
}

#[derive(Default)]
pub struct Thumbs {
    known: HashMap<Key, Thumb>,
    visit: Latest,
    ticket: u64,
}

/// Enough for several screens. Beyond it, start over rather than grow for ever.
const MOST: usize = 1000;
const MAX_BYTES: u64 = 64 << 20;

pub fn is_picture(ext: &str) -> bool {
    ["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico"].contains(&ext)
}

impl Thumbs {
    pub fn get(&mut self, e: &Entry, w: &Worker) -> Option<TextureHandle> {
        if !is_picture(&foldback_core::listing::extension(&e.name)) || e.size > MAX_BYTES {
            return None;
        }
        let key = (e.path.clone(), e.modified);
        match self.known.get(&key) {
            Some(Thumb::Ready(t)) => return Some(t.clone()),
            Some(_) => return None,
            None => {}
        }
        if self.known.len() >= MOST {
            self.known.clear();
        }
        self.known.insert(key.clone(), Thumb::Wanted);
        let (tx, ctx) = w.sender();
        let (visit, ticket) = (self.visit.clone(), self.ticket);
        // A shared pool, so a folder of photos does not start a thread for each.
        rayon::spawn_fifo(move || {
            if !visit.is(ticket) {
                return;
            }
            let image = std::fs::read(&key.0).ok().and_then(|b| picture(&b, 256).ok()).map(|p| p.0);
            let _ = tx.send(Msg::Thumb { key, image });
            ctx.request_repaint();
        });
        None
    }

    pub fn accept(&mut self, ctx: &Context, key: Key, image: Option<eframe::egui::ColorImage>) {
        let thumb = match image {
            Some(i) => Thumb::Ready(ctx.load_texture("thumb", i, TextureOptions::LINEAR)),
            None => Thumb::Never,
        };
        self.known.insert(key, thumb);
    }

    /// Drops work queued for a folder that is no longer on screen.
    pub fn leave(&mut self) {
        self.ticket = self.visit.next();
        self.known.retain(|_, t| !matches!(t, Thumb::Wanted));
    }
}
