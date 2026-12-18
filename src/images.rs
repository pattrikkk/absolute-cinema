// SPDX-License-Identifier: GPL-3.0-only
//! Poster/backdrop loader: download (with a disk cache), decode and resize on
//! worker threads, hand the UI thread a ready-to-upload pixel buffer.
//! The UI thread never decodes or scales an image.

use slint::{Rgb8Pixel, SharedPixelBuffer};
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};

#[derive(Debug, Clone)]
pub struct Job {
    pub key: u64,
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub generation: u64,
}

pub type Pixels = SharedPixelBuffer<Rgb8Pixel>;
type Deliver = dyn Fn(Job, Pixels) + Send + Sync;

struct Queue {
    jobs: Mutex<VecDeque<Job>>,
    ready: Condvar,
}

#[derive(Clone)]
pub struct Loader {
    queue: Arc<Queue>,
}

impl Loader {
    pub fn new(workers: usize, deliver: impl Fn(Job, Pixels) + Send + Sync + 'static) -> Loader {
        let queue = Arc::new(Queue { jobs: Mutex::new(VecDeque::new()), ready: Condvar::new() });
        let deliver: Arc<Deliver> = Arc::new(deliver);
        let cache = cache_dir();
        let _ = std::fs::create_dir_all(&cache);
        for i in 0..workers {
            let (queue, deliver, cache) = (queue.clone(), deliver.clone(), cache.clone());
            std::thread::Builder::new()
                .name(format!("img-{i}"))
                .spawn(move || worker(&queue, &*deliver, &cache))
                .expect("spawn image worker");
        }
        Loader { queue }
    }

    /// Newest requests are served first: what the user is looking at right now
    /// wins over rows they already scrolled past.
    pub fn request(&self, job: Job) {
        self.queue.jobs.lock().unwrap().push_back(job);
        self.queue.ready.notify_one();
    }

    pub fn clear(&self) {
        self.queue.jobs.lock().unwrap().clear();
    }
}

fn worker(queue: &Queue, deliver: &Deliver, cache: &std::path::Path) {
    loop {
        let job = {
            let mut jobs = queue.jobs.lock().unwrap();
            loop {
                if let Some(job) = jobs.pop_back() {
                    break job;
                }
                jobs = queue.ready.wait(jobs).unwrap();
            }
        };
        match load(&job, cache) {
            Ok(pixels) => deliver(job, pixels),
            Err(e) => eprintln!("[img] {}: {e}", job.url),
        }
    }
}

/// `job.url` may list several candidates, one per line: the first that
/// loads wins. A `file:` candidate is a local file (read fresh, not cached).
fn load(job: &Job, cache: &std::path::Path) -> Result<Pixels, String> {
    let mut err = String::from("no URL");
    for url in job.url.lines().filter(|u| !u.is_empty()) {
        let bytes = match url.strip_prefix("file:") {
            Some(path) => std::fs::read(path).map_err(|e| e.to_string()),
            None => fetch_cached(url, cache),
        };
        match bytes.and_then(|b| decode(job, &b)) {
            Ok(px) => return Ok(px),
            Err(e) => err = e,
        }
    }
    Err(err)
}

fn decode(job: &Job, bytes: &[u8]) -> Result<Pixels, String> {
    let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?.into_rgb8();
    let rgb = cover_resize(&img, job.width.max(1), job.height.max(1));
    Ok(SharedPixelBuffer::clone_from_slice(rgb.as_raw(), rgb.width(), rgb.height()))
}

/// Crop to the target aspect ratio, then scale (like CSS `object-fit: cover`).
fn cover_resize(img: &image::RgbImage, w: u32, h: u32) -> image::RgbImage {
    let (sw, sh) = img.dimensions();
    let target = w as f64 / h as f64;
    let (cw, ch) = if sw as f64 / sh as f64 > target {
        ((sh as f64 * target).round() as u32, sh)
    } else {
        (sw, (sw as f64 / target).round() as u32)
    };
    let (cw, ch) = (cw.clamp(1, sw), ch.clamp(1, sh));
    let cropped = image::imageops::crop_imm(img, (sw - cw) / 2, (sh - ch) / 2, cw, ch).to_image();
    if cw <= w && ch <= h {
        return cropped;
    }
    image::imageops::resize(&cropped, w, h, image::imageops::FilterType::Triangle)
}

fn fetch_cached(url: &str, cache: &std::path::Path) -> Result<Vec<u8>, String> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    let path = cache.join(format!("{:016x}", hasher.finish()));
    if let Ok(bytes) = std::fs::read(&path) {
        return Ok(bytes);
    }
    let bytes = crate::addons::agent()
        .get(url)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    let tmp = path.with_extension("part");
    if std::fs::write(&tmp, &bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
    Ok(bytes)
}

fn cache_dir() -> PathBuf {
    cache_root().join("images")
}

pub fn cache_root() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("AbsoluteCinema").join("cache")
}
