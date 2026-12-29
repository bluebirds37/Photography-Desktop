use super::*;
use crate::core::analysis::decode_preview;
use crate::core::image_pipeline::{develop, ToneTable};
use crate::core::model::Adjustments;
use image::{DynamicImage, Frame, RgbaImage};
use std::collections::HashMap;
use std::ops::Range;

fn render_image(mut pixels: RgbaImage) -> Arc<RenderImage> {
    // GPUI's atlas accepts BGRA. Transfer the pixel buffer without a JPEG round trip.
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([Frame::new(pixels)]))
}

pub(super) struct PreviewJob {
    pub generation: u64,
    pub path: PathBuf,
    pub thumb: Option<PathBuf>,
    pub project: u64,
    pub adj: Adjustments,
}

pub(super) fn preview_worker(jobs: Receiver<PreviewJob>, tx: Sender<Msg>) {
    let table = ToneTable::new();
    let mut source: Option<(u64, PathBuf, DynamicImage)> = None;
    while let Ok(job) = jobs.recv_blocking() {
        if source
            .as_ref()
            .is_none_or(|(project, path, _)| *project != job.project || path != &job.path)
        {
            source = None;
            // Show the cached, graded image while the full preview is decoding.
            if let Some(thumb) = job.thumb.as_ref().and_then(|path| image::open(path).ok()) {
                let pixels = crate::core::image_pipeline::develop_owned(thumb, &job.adj, &table);
                let _ = tx.send_blocking(Msg::Preview(job.generation, Ok(render_image(pixels))));
            }
            if !jobs.is_empty() {
                continue;
            }
            match decode_preview(&job.path, 1400) {
                Ok(img) => source = Some((job.project, job.path, img)),
                Err(error) => {
                    let _ =
                        tx.send_blocking(Msg::Preview(job.generation, Err(format!("{error:#}"))));
                    continue;
                }
            }
        }
        if !jobs.is_empty() {
            continue;
        }
        let img = develop(&source.as_ref().unwrap().2, &job.adj, None, &table);
        if !jobs.is_empty() {
            continue;
        }
        let _ = tx.send_blocking(Msg::Preview(job.generation, Ok(render_image(img))));
    }
}

pub(super) type Thumbnails = Vec<(usize, Option<Arc<RenderImage>>)>;

#[derive(Default)]
pub(super) struct ThumbCache {
    generation: u64,
    loading: bool,
    playing: bool,
    entries: HashMap<usize, Option<Arc<RenderImage>>>,
}

impl ThumbCache {
    pub fn get(&self, index: usize) -> Option<Arc<RenderImage>> {
        self.entries.get(&index).cloned().flatten()
    }

    pub fn clear(&mut self, cx: &mut App) {
        self.generation = self.generation.wrapping_add(1);
        self.loading = false;
        for image in self.entries.drain().filter_map(|(_, image)| image) {
            cx.drop_image(image, None);
        }
    }

    pub fn finish(&mut self, generation: u64, images: Thumbnails) {
        if self.generation == generation {
            self.loading = false;
            self.entries.extend(images);
        }
    }

    pub fn load_visible(
        &mut self,
        seq: &Sequence,
        visible: Range<usize>,
        filtered: &[usize],
        selected: usize,
        playing: bool,
        window: &mut Window,
        cx: &mut Context<TimelapseApp>,
        tx: &Sender<Msg>,
    ) {
        let count = seq.images.len();
        if playing != self.playing {
            self.clear(cx);
            self.playing = playing;
        }
        // GPUI measures row zero separately before requesting the visible rows.
        // The minimum window height leaves space for multiple rows.
        if count == 0
            || filtered.is_empty()
            || self.loading
            || (filtered.len() > 1 && visible == (0..1))
        {
            return;
        }
        // Keep a small margin for scrolling and a separate look-ahead for playback.
        let nearby = visible.start.saturating_sub(4)..(visible.end + 4).min(filtered.len());
        let ahead = if playing { 12 } else { 1 };
        let playback = (0..ahead.min(count)).map(|offset| (selected + offset) % count);
        let mut wanted = vec![selected];
        wanted.extend(
            visible
                .filter_map(|i| filtered.get(i).copied())
                .filter(|&i| i != selected),
        );
        for i in playback.chain(nearby.filter_map(|i| filtered.get(i).copied())) {
            if !wanted.contains(&i) {
                wanted.push(i);
            }
        }
        self.entries.retain(|i, image| {
            let keep = wanted.contains(i);
            if !keep {
                if let Some(image) = image.take() {
                    let _ = window.drop_image(image);
                }
            }
            keep
        });
        let jobs: Vec<_> = wanted
            .into_iter()
            .filter(|i| !self.entries.contains_key(i))
            .take(8)
            .map(|i| (i, seq.images[i].thumb_path(&seq.folder)))
            .collect();
        if jobs.is_empty() {
            return;
        }
        self.loading = true;
        let generation = self.generation;
        let tx = tx.clone();
        cx.background_executor()
            .spawn(async move {
                let images = jobs
                    .into_iter()
                    .map(|(i, path)| {
                        let image = path.and_then(|path| image::open(path).ok()).map(|img| {
                            let image = if playing {
                                img
                            } else {
                                crate::core::image_pipeline::fit(img, 144)
                            };
                            render_image(image.into_rgba8())
                        });
                        (i, image)
                    })
                    .collect();
                let _ = tx.send(Msg::Thumbs(generation, images)).await;
            })
            .detach();
    }
}
