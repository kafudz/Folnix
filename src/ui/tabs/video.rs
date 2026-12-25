//! Video thumbnails, generated on one background thread so a folder of
//! films never blocks the window.

use super::*;
use std::{
    path::PathBuf,
    sync::{mpsc, OnceLock},
    time::SystemTime,
};

/// File, modification time and size of each queued frame.
pub(crate) type Requested = std::collections::HashSet<(PathBuf, Option<SystemTime>, i32)>;

struct Job {
    path: PathBuf,
    modified: Option<SystemTime>,
    px: i32,
    reply: async_channel::Sender<Done>,
}

pub(crate) struct Done {
    path: PathBuf,
    modified: Option<SystemTime>,
    px: i32,
    png: Option<Vec<u8>>,
}

fn worker() -> &'static mpsc::Sender<Job> {
    static WORKER: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for job in receiver {
                // The page that asked may be gone by now.
                if job.reply.is_closed() {
                    continue;
                }
                let png = crate::thumbs::video_png(&job.path, job.px);
                let _ = job.reply.send_blocking(Done {
                    path: job.path,
                    modified: job.modified,
                    px: job.px,
                    png,
                });
            }
        });
        sender
    })
}

fn decode(png: &[u8]) -> Option<gdk_pixbuf::Pixbuf> {
    let loader = gdk_pixbuf::PixbufLoader::new();
    let written = loader.write(png);
    let closed = loader.close();
    written.ok()?;
    closed.ok()?;
    loader.pixbuf()
}

impl BrowserPage {
    /// The cached frame for a video entry, or `None` after queueing it.
    pub(super) fn video_thumbnail(&self, entry: &FileEntry) -> Option<gdk_pixbuf::Pixbuf> {
        if entry.is_directory || !crate::thumbs::is_video(&entry.path) {
            return None;
        }
        let px = if self.view_mode.get() == ViewMode::Thumbnail {
            self.thumbnail_px()
        } else {
            self.icon_px()
        };
        let cached = self
            .state
            .thumbnail_cache
            .borrow()
            .get(&entry.path)
            .filter(|(modified, size, _)| *modified == entry.modified && *size == px)
            .map(|(_, _, pixbuf)| pixbuf.clone());
        if cached.is_some() {
            return cached;
        }
        let key = (entry.path.clone(), entry.modified, px);
        if self.video_requested.borrow_mut().insert(key) {
            let _ = worker().send(Job {
                path: entry.path.clone(),
                modified: entry.modified,
                px,
                reply: self.video_replies(),
            });
        }
        None
    }

    fn video_replies(&self) -> async_channel::Sender<Done> {
        if let Some(sender) = self.video_sender.borrow().as_ref() {
            return sender.clone();
        }
        let (sender, receiver) = async_channel::unbounded();
        *self.video_sender.borrow_mut() = Some(sender.clone());
        let this = self.clone();
        crate::ui::spawn_forwarder(receiver, move |done: Done| {
            this.apply_video_thumbnail(done);
            true
        });
        sender
    }

    /// Failures stay in `video_requested`, so they are not retried until
    /// the file changes.
    fn apply_video_thumbnail(&self, done: Done) {
        let Some(pixbuf) = done.png.as_deref().and_then(decode) else {
            return;
        };
        {
            let mut cache = self.state.thumbnail_cache.borrow_mut();
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(done.path.clone(), (done.modified, done.px, pixbuf.clone()));
        }
        // Allow a later request if the cache is cleared.
        self.video_requested
            .borrow_mut()
            .remove(&(done.path.clone(), done.modified, done.px));
        let uri = bookmarks::path_to_uri(&done.path);
        let Some(row) = self.icon_store.iter_first() else {
            return;
        };
        loop {
            let value: String = self
                .icon_store
                .value(&row, ICON_PATH_COLUMN)
                .get()
                .unwrap_or_default();
            if value == uri {
                self.icon_store
                    .set_value(&row, ICON_COLUMN as u32, &pixbuf.to_value());
                break;
            }
            if !self.icon_store.iter_next(&row) {
                break;
            }
        }
    }
}
