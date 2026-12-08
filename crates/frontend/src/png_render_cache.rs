use std::{
    rc::Rc,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use atomic_time::AtomicInstant;
use futures::FutureExt;
use gpui::{
    App, AppContext, Asset, AssetLogger, Entity, ImageAssetLoader, ImageCache, ImageCacheError,
    ImageCacheItem, RenderImage, Resource, Window, hash as gpui_hash,
};
use image::{imageops::FilterType, Frame};
use intrusive_collections::{LinkedList, LinkedListLink, intrusive_adapter};
use rustc_hash::FxHashMap;
use schema::unique_bytes::UniqueBytes;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub enum ImageTransformation {
    None,
    Resize {
        width: u32,
        height: u32,
    },
    ResizeToWidth {
        width: u32,
    },
    CropAndScale {
        min_x: u32,
        min_y: u32,
        width: u32,
        height: u32,
        scale: u32,
    }
}

struct CacheEntry {
    link: LinkedListLink,
    source: UniqueBytes,
    transform: ImageTransformation,
    expiring: AtomicInstant,
    value: Option<Arc<RenderImage>>,
}

intrusive_adapter!(CacheEntryAdapter = Rc<CacheEntry>: CacheEntry { link: LinkedListLink });

#[derive(Default)]
struct PngRenderCache {
    map: FxHashMap<(UniqueBytes, ImageTransformation), Rc<CacheEntry>>,
    expiring: LinkedList<CacheEntryAdapter>,
}

impl gpui::Global for PngRenderCache {}

const EXPIRY_SECONDS: u64 = 60;
const MAX_CACHE_ENTRIES: usize = 256;

pub fn render(image: UniqueBytes, cx: &mut App) -> gpui::Img {
    render_with_transform(image, ImageTransformation::None, cx)
}

pub fn render_with_transform(image: UniqueBytes, transform: ImageTransformation, cx: &mut App) -> gpui::Img {
    let (result, evicted) = {
        let cache = cx.default_global::<PngRenderCache>();
        let (img, evicted) = cache.get_or_create(image, transform);
        let result = if let Some(result) = img {
            gpui::img(result)
        } else {
            gpui::img(gpui::ImageSource::Resource(gpui::Resource::Embedded("images/missing.png".into())))
        };
        (result, evicted)
    };

    if !evicted.is_empty() {
        // Drop after this frame: an evicted image may already be painted earlier in the frame being built.
        cx.spawn(async move |cx| {
            let _ = cx.update(|cx| {
                for image in evicted {
                    cx.drop_image(image, None);
                }
            });
        })
        .detach();
    }

    result
}

impl PngRenderCache {
    fn get_or_create(&mut self, image: UniqueBytes, transform: ImageTransformation) -> (Option<Arc<RenderImage>>, Vec<Arc<RenderImage>>) {
        let key = (image, transform);
        let now = Instant::now();

        if let Some(result) = self.map.get(&key) {
            // Update expiry and move to MRU back of linked list.
            result.expiring.store(now + Duration::from_secs(EXPIRY_SECONDS), Ordering::Relaxed);
            unsafe {
                self.expiring.cursor_mut_from_ptr(Rc::as_ptr(result)).remove();
            }
            self.expiring.push_back(result.clone());

            return (result.value.clone(), Vec::new());
        }

        let result = image::load_from_memory_with_format(&key.0, image::ImageFormat::Png).map(|mut image| {
            match transform {
                ImageTransformation::None => {},
                ImageTransformation::Resize { width, height } => {
                    let old_width = image.width();
                    let old_height = image.height();
                    if old_width != width || old_height != height {
                        let filter = if old_width > width || old_height > height {
                            FilterType::Triangle
                        } else {
                            FilterType::Nearest
                        };
                        image = image.resize(width, height, filter);
                    }
                },
                ImageTransformation::ResizeToWidth { width } => {
                    let old_width = image.width();
                    let old_height = image.height();
                    let ratio = width as f64 / old_width as f64;
                    let height = ((old_height as f64 * ratio).round() as u32).max(1);
                    if old_width != width || old_height != height {
                        let filter = if old_width > width || old_height > height {
                            FilterType::Triangle
                        } else {
                            FilterType::Nearest
                        };
                        image = image.resize_exact(width, height, filter);
                    }
                },
                ImageTransformation::CropAndScale { min_x, min_y, width, height, scale } => {
                    let cropped = image.crop_imm(min_x, min_y, width, height);
                    image = cropped.resize_exact(width*scale, height*scale, FilterType::Nearest);
                }
            }

            let mut data = image.into_rgba8();

            // Convert from RGBA to BGRA.
            for pixel in data.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }

            RenderImage::new([Frame::new(data)])
        });

        let render_image = match result {
            Ok(render_image) => Some(Arc::new(render_image)),
            Err(error) => {
                log::warn!("Error loading png: {error:?}");
                None
            },
        };

        let entry = Rc::new(CacheEntry {
            link: LinkedListLink::new(),
            source: key.0.clone(),
            transform,
            expiring: AtomicInstant::new(now + Duration::from_secs(EXPIRY_SECONDS)),
            value: render_image.clone(),
        });
        self.map.insert(key, entry.clone());
        self.expiring.push_back(entry);

        // Evict expired entries and enforce bounded LRU cap without spawning per-render tasks.
        let mut evicted = Vec::new();
        let mut cursor = self.expiring.front_mut();
        while let Some(front) = cursor.get() {
            if self.map.len() > MAX_CACHE_ENTRIES || now > front.expiring.load(Ordering::Relaxed) {
                let removed = cursor.remove().expect("present");
                self.map.remove(&(removed.source.clone(), removed.transform)).expect("present");
                if let Some(image) = &removed.value {
                    evicted.push(image.clone());
                }
            } else {
                break;
            }
        }

        (render_image, evicted)
    }
}

/// Bounded LRU implementation of GPUI's `ImageCache` for remote image lists
/// (Modrinth / CurseForge browse pages). Unlike GPUI's `RetainAllImageCache`,
/// this evicts the least-recently-used textures from GPU memory once the entry
/// cap is exceeded.
pub struct BoundedImageCache {
    entries: FxHashMap<u64, (u64, ImageCacheItem)>,
    max_entries: usize,
    tick: u64,
}

impl BoundedImageCache {
    pub fn new(max_entries: usize, cx: &mut App) -> Entity<Self> {
        let max_entries = max_entries.max(16);
        let entity = cx.new(|_cx| Self {
            entries: FxHashMap::default(),
            max_entries,
            tick: 0,
        });
        cx.observe_release(&entity, |cache, cx| {
            for (_, (_, mut item)) in std::mem::take(&mut cache.entries) {
                if let Some(Ok(image)) = item.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        entity
    }

    fn evict_if_needed(&mut self, window: &mut Window, cx: &mut App) {
        while self.entries.len() > self.max_entries {
            let oldest_key = self
                .entries
                .iter()
                .min_by_key(|(_, (last_used, _))| *last_used)
                .map(|(&key, _)| key);
            let Some(key) = oldest_key else {
                break;
            };
            if let Some((_, mut item)) = self.entries.remove(&key)
                && let Some(Ok(image)) = item.get()
            {
                cx.drop_image(image, Some(window));
            }
        }
    }
}

impl ImageCache for BoundedImageCache {
    fn load(
        &mut self,
        source: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let hash = gpui_hash(source);

        if let Some((last_used, item)) = self.entries.get_mut(&hash) {
            *last_used = tick;
            return item.get();
        }

        let fut = AssetLogger::<ImageAssetLoader>::load(source.clone(), cx);
        let task = cx.background_executor().spawn(fut).shared();
        self.entries.insert(hash, (tick, ImageCacheItem::Loading(task.clone())));
        self.evict_if_needed(window, cx);

        let entity = window.current_view();
        window
            .spawn(cx, async move |cx| {
                _ = task.await;
                cx.on_next_frame(move |_, cx| {
                    cx.notify(entity);
                });
            })
            .detach();

        None
    }
}
