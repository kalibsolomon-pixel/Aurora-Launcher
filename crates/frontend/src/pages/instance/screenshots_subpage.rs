use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    notification::{Notification, NotificationType},
    scroll::ScrollableElement,
    spinner::Spinner,
    tooltip::Tooltip,
    v_flex,
};

use image::{Frame, ImageReader, Limits};

use crate::{
    aurora_ui::{
        components,
        tokens::{CARD_RADIUS, SPACE_1, SPACE_2, SPACE_3, SPACE_4},
    },
    entity::instance::InstanceEntry,
    icon::PandoraIcon,
};

const MAX_SCREENSHOTS: usize = 200;
/// Tiles share the card's width in this many columns.
const GALLERY_COLUMNS: u16 = 4;
const PREVIEW_WIDTH: Rems = rems(47.5);
const PREVIEW_HEIGHT: Rems = rems(30.0);
const THUMBNAIL_PIXELS: u32 = 440;

#[derive(Clone)]
struct ScreenshotEntry {
    path: PathBuf,
    scanned_dir: Arc<Path>,
    file_name: SharedString,
    modified_ms: i64,
    size_bytes: u64,
    thumbnail: Option<Arc<RenderImage>>,
}

pub struct InstanceScreenshotsSubpage {
    screenshots_dir: Arc<Path>,
    entries: Vec<ScreenshotEntry>,
    preview_cache: Entity<crate::png_render_cache::BoundedImageCache>,
    loading: bool,
    _load_task: Task<()>,
}

impl InstanceScreenshotsSubpage {
    pub fn new(instance: &Entity<InstanceEntry>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let screenshots_dir: Arc<Path> = instance.read(cx).dot_minecraft_folder.join("screenshots").into();
        let preview_cache = crate::png_render_cache::BoundedImageCache::new(16, cx);
        let mut this = Self {
            screenshots_dir,
            entries: Vec::new(),
            preview_cache,
            loading: false,
            _load_task: Task::ready(()),
        };
        cx.on_release(|page: &mut Self, cx| {
            for image in page.entries.drain(..).filter_map(|entry| entry.thumbnail) {
                cx.drop_image(image, None);
            }
        })
        .detach();
        this.refresh(window, cx);
        this
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        cx.notify();
        let dir = self.screenshots_dir.clone();
        let cached = self.entries.iter().cloned().map(|entry| (entry.path.clone(), entry)).collect();
        let bg = cx.background_executor().spawn(async move { scan_screenshots(&dir, cached) });
        self._load_task = cx.spawn_in(window, async move |this, cx| {
            let result = bg.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.loading = false;
                match result {
                    Ok(list) => {
                        let thumbnails: std::collections::HashSet<_> =
                            list.iter().filter_map(|entry| entry.thumbnail.as_ref().map(|image| image.id)).collect();
                        for old in this.entries.drain(..).filter_map(|entry| entry.thumbnail) {
                            if !thumbnails.contains(&old.id) {
                                let _ = window.drop_image(old);
                            }
                        }
                        this.entries = list;
                    },
                    Err(error) => screenshot_warning(t::aurora::screenshots_scan_error(&error.to_string()), window, cx),
                }
                cx.notify();
            });
        });
    }

    fn open_preview(&self, entry: ScreenshotEntry, window: &mut Window, cx: &mut Context<Self>) {
        let entity = cx.entity().downgrade();
        let screenshots_dir = self.screenshots_dir.clone();
        let preview_cache = self.preview_cache.clone();
        let confirm_delete = cx.new(|_| false);

        window.open_dialog(cx, move |dialog, window, cx| {
            let confirming = *confirm_delete.read(cx);
            let muted = cx.theme().muted_foreground;
            let path = entry.path.clone();
            let file_name = entry.file_name.clone();
            let subtitle = format!("{} \u{b7} {}", format_timestamp(entry.modified_ms), format_size(entry.size_bytes));
            let open_path = path.clone();
            let copy_path = path.clone();
            let folder_path = screenshots_dir.clone();
            let delete_entry = entry.clone();
            let delete_dir = screenshots_dir.clone();
            let confirm_entity_toggle = confirm_delete.clone();
            let confirm_entity_cancel = confirm_delete.clone();
            let entity_after_delete = entity.clone();

            let mut footer = h_flex()
                .w_full()
                .gap(SPACE_2)
                .items_center()
                .child(
                    Button::new("screenshot_open")
                        .small()
                        .icon(PandoraIcon::ExternalLink)
                        .label(t::aurora::screenshots_open_file())
                        .on_click(move |_, window, cx| {
                            if let Err(error) = open::that_detached(&open_path) {
                                screenshot_warning(t::aurora::screenshots_open_error(&error.to_string()), window, cx);
                            }
                        }),
                )
                .child(
                    Button::new("screenshot_copy")
                        .small()
                        .icon(PandoraIcon::Copy)
                        .label(t::aurora::screenshots_copy_path())
                        .on_click(move |_, window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_path.to_string_lossy().into_owned()));
                            let note: Notification =
                                (NotificationType::Info, SharedString::from(t::aurora::screenshots_copied_path()))
                                    .into();
                            window.push_notification(note.autohide(true), cx);
                        }),
                )
                .child(
                    Button::new("screenshot_folder")
                        .small()
                        .icon(PandoraIcon::FolderOpen)
                        .label(t::aurora::screenshots_open_folder())
                        .on_click(move |_, window, cx| {
                            crate::open_folder(&folder_path, window, cx);
                        }),
                )
                .child(div().flex_1());

            if confirming {
                footer = footer
                    .child(Button::new("screenshot_cancel_delete").small().label(t::common::cancel()).on_click(
                        move |_, _, cx| {
                            confirm_entity_cancel.update(cx, |v, cx| {
                                *v = false;
                                cx.notify();
                            });
                        },
                    ))
                    .child(
                        Button::new("screenshot_confirm_delete")
                            .danger()
                            .small()
                            .label(t::aurora::world_backups_delete())
                            .on_click(move |_, window, cx| {
                                let dir = delete_dir.clone();
                                let entry = delete_entry.clone();
                                let entity = entity_after_delete.clone();
                                let task =
                                    cx.background_executor().spawn(async move { delete_screenshot(&dir, &entry) });
                                window.close_dialog(cx);
                                window
                                    .spawn(cx, async move |cx| {
                                        let result = task.await;
                                        let _ = cx.update(|window, cx| match result {
                                            Ok(()) => {
                                                let _ = entity.update(cx, |page, cx| page.refresh(window, cx));
                                            },
                                            Err(error) => {
                                                screenshot_warning(
                                                    t::aurora::screenshots_delete_error(&error.to_string()),
                                                    window,
                                                    cx,
                                                );
                                            },
                                        });
                                    })
                                    .detach();
                            }),
                    );
            } else {
                footer = footer.child(
                    Button::new("screenshot_delete")
                        .ghost()
                        .danger()
                        .small()
                        .icon(PandoraIcon::Trash2)
                        .tooltip(t::aurora::screenshots_delete())
                        .on_click(move |_, _, cx| {
                            confirm_entity_toggle.update(cx, |v, cx| {
                                *v = true;
                                cx.notify();
                            });
                        }),
                );
            }

            let preview_cache = preview_cache.clone();
            let mut body = v_flex()
                .gap(SPACE_2)
                .image_cache(preview_cache)
                .child(div().text_xs().text_color(muted).child(subtitle))
                .child(
                    components::well(cx)
                        .flex()
                        .items_center()
                        .justify_center()
                        .p(SPACE_2)
                        .child(gpui::img(path).max_w_full().max_h(PREVIEW_HEIGHT).object_fit(ObjectFit::Contain)),
                );
            if confirming {
                body = body.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(t::aurora::screenshots_delete_confirm(&file_name)),
                );
            }

            dialog
                .overlay_closable(true)
                .w(PREVIEW_WIDTH.to_pixels(window.rem_size()))
                .title(file_name)
                .child(body)
                .footer(footer)
        });
    }
}

impl Render for InstanceScreenshotsSubpage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let screenshots_dir = self.screenshots_dir.clone();

        let count = self.entries.len();
        let header = h_flex()
            .gap(SPACE_2)
            .items_center()
            .child(
                h_flex()
                    .flex_1()
                    .gap(SPACE_2)
                    .items_baseline()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(t::aurora::screenshots()))
                    .when(count > 0, |row| row.child(div().text_xs().text_color(muted).child(count.to_string()))),
            )
            .child(
                Button::new("screenshots_refresh")
                    .compact()
                    .small()
                    .icon(PandoraIcon::RefreshCcw)
                    .tooltip(t::aurora::screenshots_refresh())
                    .disabled(self.loading)
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
            .child(
                Button::new("screenshots_open_folder")
                    .compact()
                    .small()
                    .icon(PandoraIcon::FolderOpen)
                    .label(t::aurora::screenshots_open_folder())
                    .on_click(move |_, window, cx| crate::open_folder(&screenshots_dir, window, cx)),
            );

        let body: AnyElement = match self.entries.as_slice() {
            [] if self.loading => h_flex()
                .size_full()
                .justify_center()
                .items_center()
                .p(SPACE_4)
                .child(Spinner::new().color(muted))
                .into_any_element(),
            [] => components::well(cx)
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .p(SPACE_4)
                .text_sm()
                .text_color(muted)
                .child(t::aurora::screenshots_empty())
                .into_any_element(),
            list => {
                let cards = list.iter().enumerate().map(|(idx, entry)| {
                    let entry_for_click = entry.clone();
                    let entry_for_keyboard = entry.clone();
                    let focus_color = cx.theme().ring;
                    let thumbnail = entry.thumbnail.clone();
                    // A readable date over the size; the file name (which repeats the date) is in the tooltip.
                    let caption = format_caption(entry.modified_ms);
                    let subtitle = format_size(entry.size_bytes);
                    div()
                        .id(("screenshot-tile", idx))
                        .tab_index(0)
                        .focus_visible(move |style| style.border_1().border_color(focus_color))
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                this.open_preview(entry_for_keyboard.clone(), window, cx);
                                cx.stop_propagation();
                            }
                        }))
                        .tooltip({
                            let name = entry.file_name.clone();
                            move |window, cx| Tooltip::new(name.clone()).build(window, cx)
                        })
                        .relative()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .bg(cx.theme().sidebar)
                        .p(SPACE_2)
                        .gap(SPACE_1)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.92))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_preview(entry_for_click.clone(), window, cx);
                        }))
                        .child(
                            components::well(cx)
                                .flex()
                                .items_center()
                                .justify_center()
                                .w_full()
                                .aspect_ratio(16.0 / 9.0)
                                .overflow_hidden()
                                .when_some(thumbnail, |tile, image| {
                                    tile.child(
                                        gpui::img(image)
                                            .size_full()
                                            .rounded(cx.theme().radius)
                                            .object_fit(ObjectFit::Cover),
                                    )
                                })
                                .when(entry.thumbnail.is_none(), |tile| {
                                    tile.text_xs().text_color(muted).child(t::aurora::screenshots_preview_unavailable())
                                }),
                        )
                        .child(
                            v_flex()
                                .pt(SPACE_1)
                                .px(SPACE_1)
                                .gap(px(2.0))
                                .child(div().text_xs().font_weight(FontWeight::MEDIUM).truncate().child(caption))
                                .child(div().text_xs().text_color(muted.opacity(0.75)).truncate().child(subtitle)),
                        )
                        .rounded(CARD_RADIUS)
                });
                div()
                    .id("screenshots-scroll")
                    .tab_group()
                    .size_full()
                    .overflow_y_scrollbar()
                    .child(div().grid().grid_cols(GALLERY_COLUMNS).w_full().gap(SPACE_3).children(cards))
                    .into_any_element()
            },
        };

        components::card(cx)
            .flex()
            .flex_col()
            .gap(SPACE_3)
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
    }
}

fn scan_screenshots(dir: &Path, mut cached: HashMap<PathBuf, ScreenshotEntry>) -> io::Result<Vec<ScreenshotEntry>> {
    let read_dir = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let scanned_dir: Arc<Path> = dir.canonicalize()?.into();
    let mut items = Vec::new();
    for entry in read_dir {
        let entry = entry?;
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || is_link(&meta) {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
        if !matches!(ext.as_deref(), Some("png" | "jpg" | "jpeg" | "webp")) {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()).map(|n| SharedString::from(n.to_owned()))
        else {
            continue;
        };
        let modified_ms = modified_ms(&meta);
        items.push(ScreenshotEntry {
            path,
            scanned_dir: scanned_dir.clone(),
            file_name,
            modified_ms,
            size_bytes: meta.len(),
            thumbnail: None,
        });
    }
    items.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms).then_with(|| b.file_name.cmp(&a.file_name)));
    items.truncate(MAX_SCREENSHOTS);
    for entry in &mut items {
        entry.thumbnail = match cached.remove(&entry.path) {
            Some(old) if old.modified_ms == entry.modified_ms && old.size_bytes == entry.size_bytes => old.thumbnail,
            _ => decode_thumbnail(&entry.path),
        };
    }
    Ok(items)
}

fn modified_ms(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}

/// Deletes one screenshot the gallery listed. The folder may be a sync group's link to the synced store, so it is
/// trusted only when it still resolves to the folder that was scanned.
fn delete_screenshot(dir: &Path, entry: &ScreenshotEntry) -> io::Result<()> {
    let canonical_dir = dir.canonicalize()?;
    if !fs::metadata(&canonical_dir)?.is_dir() || canonical_dir != entry.scanned_dir.as_ref() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, t::aurora::screenshots_invalid_location()));
    }
    let path = canonical_dir.join(entry.path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_file()
        || is_link(&metadata)
        || metadata.len() != entry.size_bytes
        || modified_ms(&metadata) != entry.modified_ms
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, t::aurora::screenshots_changed()));
    }
    fs::remove_file(path)
}

fn decode_thumbnail(path: &Path) -> Option<Arc<RenderImage>> {
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    if !matches!(
        reader.format()?,
        image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP
    ) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut thumbnail = reader.decode().ok()?.thumbnail(THUMBNAIL_PIXELS, THUMBNAIL_PIXELS).into_rgba8();
    for pixel in thumbnail.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([Frame::new(thumbnail)])))
}

fn screenshot_warning(message: String, window: &mut Window, cx: &mut App) {
    let note: Notification = (NotificationType::Warning, SharedString::from(message)).into();
    window.push_notification(note.autohide(true), cx);
}

/// "Nov 10, 2026, 06:07" in local time.
fn format_caption(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%b %-d, %Y, %H:%M").to_string())
        .unwrap_or_else(|| "Unknown".to_owned())
}

fn format_timestamp(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "Unknown".to_owned())
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}
