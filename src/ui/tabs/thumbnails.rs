//! Image and video thumbnails, generated on background threads so a
//! folder full of photos or films never blocks the window.

use super::*;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    time::SystemTime,
};

/// File, modification time and size of each queued thumbnail.
pub(crate) type Requested = std::collections::HashSet<(PathBuf, Option<SystemTime>, i32)>;

/// Finished thumbnails of the folder on screen, by row URI.
pub(crate) type Shown = std::collections::HashMap<String, gdk_pixbuf::Pixbuf>;

struct Job {
    path: PathBuf,
    modified: Option<SystemTime>,
    px: i32,
    /// The page's folder when the job was queued, and its current one.
    epoch: u64,
    current: Arc<AtomicU64>,
    reply: async_channel::Sender<Done>,
}

/// Decoded pixels: a `Pixbuf` itself cannot cross threads.
struct Pixels {
    bytes: glib::Bytes,
    has_alpha: bool,
    width: i32,
    height: i32,
    stride: i32,
}

pub(crate) struct Done {
    path: PathBuf,
    modified: Option<SystemTime>,
    px: i32,
    epoch: u64,
    pixels: Option<Pixels>,
}

fn worker() -> &'static mpsc::Sender<Job> {
    static WORKER: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        // Leave a core for the window itself.
        let count = std::thread::available_parallelism()
            .map_or(2, |n| n.get().saturating_sub(1))
            .clamp(1, 4);
        for _ in 0..count {
            let receiver = Arc::clone(&receiver);
            std::thread::spawn(move || loop {
                let job = receiver
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv();
                let Ok(job) = job else {
                    break;
                };
                run(job);
            });
        }
        sender
    })
}

fn run(job: Job) {
    // The page may be closed or showing another folder by now.
    if job.reply.is_closed() || job.current.load(Ordering::Relaxed) != job.epoch {
        return;
    }
    // A damaged file must not take the worker down with it.
    let pixels = std::panic::catch_unwind(|| render(&job.path, job.px))
        .ok()
        .flatten();
    let _ = job.reply.send_blocking(Done {
        path: job.path,
        modified: job.modified,
        px: job.px,
        epoch: job.epoch,
        pixels,
    });
}

fn render(path: &std::path::Path, px: i32) -> Option<Pixels> {
    let pixbuf = if crate::thumbs::is_video(path) {
        let loader = gdk_pixbuf::PixbufLoader::new();
        let written = loader.write(&crate::thumbs::video_png(path, px)?);
        let closed = loader.close();
        written.ok()?;
        closed.ok()?;
        loader.pixbuf()?
    } else {
        // Reading a FIFO named like a picture would block forever.
        if !std::fs::metadata(path).ok()?.is_file() {
            return None;
        }
        match gdk_pixbuf::Pixbuf::from_file_at_scale(path, px, px, true) {
            // Photos from phones are often stored sideways.
            Ok(pixbuf) => pixbuf.apply_embedded_orientation().unwrap_or(pixbuf),
            Err(_) => crate::thumbs::convert_thumbnail(path, px)?,
        }
    };
    Some(Pixels {
        bytes: pixbuf.read_pixel_bytes(),
        has_alpha: pixbuf.has_alpha(),
        width: pixbuf.width(),
        height: pixbuf.height(),
        stride: pixbuf.rowstride(),
    })
}

impl BrowserPage {
    /// The cached thumbnail for an entry, or `None` after queueing it (or
    /// if the entry gets no thumbnail in this view).
    pub(super) fn thumbnail(&self, entry: &FileEntry) -> Option<gdk_pixbuf::Pixbuf> {
        let large = self.view_mode.get() == ViewMode::Thumbnail;
        let wanted = !entry.is_directory
            && (crate::thumbs::is_video(&entry.path)
                || (large && crate::thumbs::is_image(&entry.path)));
        if !wanted {
            return None;
        }
        let px = if large {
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
        if self.thumbnail_requested.borrow_mut().insert(key) {
            let _ = worker().send(Job {
                path: entry.path.clone(),
                modified: entry.modified,
                px,
                epoch: self.thumbnail_epoch.load(Ordering::Relaxed),
                current: Arc::clone(&self.thumbnail_epoch),
                reply: self.thumbnail_replies(),
            });
        }
        None
    }

    /// Forget queued thumbnails; the view is being refilled.
    pub(super) fn drop_thumbnail_jobs(&self) {
        self.thumbnail_epoch.fetch_add(1, Ordering::Relaxed);
        self.thumbnail_requested.borrow_mut().clear();
        self.shown_thumbnails.borrow_mut().clear();
    }

    fn thumbnail_replies(&self) -> async_channel::Sender<Done> {
        if let Some(sender) = self.thumbnail_sender.borrow().as_ref() {
            return sender.clone();
        }
        let (sender, receiver) = async_channel::unbounded();
        *self.thumbnail_sender.borrow_mut() = Some(sender.clone());
        let this = self.clone();
        crate::ui::spawn_forwarder(receiver, move |done: Done| {
            this.apply_thumbnail(done);
            true
        });
        sender
    }

    /// Failures stay in `thumbnail_requested`, so they are not retried
    /// until the folder is loaded again.
    fn apply_thumbnail(&self, done: Done) {
        if done.epoch != self.thumbnail_epoch.load(Ordering::Relaxed) {
            return;
        }
        let Some(pixels) = done.pixels else {
            return;
        };
        let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
            &pixels.bytes,
            gdk_pixbuf::Colorspace::Rgb,
            pixels.has_alpha,
            8,
            pixels.width,
            pixels.height,
            pixels.stride,
        );
        {
            let mut cache = self.state.thumbnail_cache.borrow_mut();
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(done.path.clone(), (done.modified, done.px, pixbuf.clone()));
        }
        // Allow a later request if the cache is cleared.
        self.thumbnail_requested
            .borrow_mut()
            .remove(&(done.path.clone(), done.modified, done.px));
        self.shown_thumbnails
            .borrow_mut()
            .insert(bookmarks::path_to_uri(&done.path), pixbuf);
        // Redraws are coalesced by GTK; nothing is measured again.
        self.icon_view.queue_draw();
    }
}
