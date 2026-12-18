use std::{cell::RefCell, collections::VecDeque, num::NonZeroUsize, ops::Range, rc::Rc, sync::Arc};

use ftree::FenwickTree;
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::{Scrollbar, ScrollbarHandle},
    v_flex,
};
use lru::LruCache;
use rustc_hash::FxBuildHasher;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

use bridge::{game_output::GameOutputLogLevel, message::GameOutputMsg};

use crate::aurora_ui::tokens::{FIELD_SM, SCROLLBAR_GUTTER, SPACE_2, SPACE_3};

use crate::{CloseWindow, icon::PandoraIcon, interface_config::InterfaceConfig};

struct CachedShapedLogLevels {
    fatal: Arc<ShapedLine>,
    error: Arc<ShapedLine>,
    warn: Arc<ShapedLine>,
    info: Arc<ShapedLine>,
    debug: Arc<ShapedLine>,
    trace: Arc<ShapedLine>,
    other: Arc<ShapedLine>,
}

struct CachedShapedLines {
    last_time: Option<Arc<ShapedLine>>,
    last_time_millis: i64,

    item_lines: LruCache<usize, WrappedLines, FxBuildHasher>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogSeverityFilter {
    #[default]
    All,
    Info,
    Warn,
    Error,
}

impl LogSeverityFilter {
    fn matches(self, level: GameOutputLogLevel) -> bool {
        match self {
            Self::All => true,
            Self::Info => matches!(
                level,
                GameOutputLogLevel::Info | GameOutputLogLevel::Warn | GameOutputLogLevel::Error | GameOutputLogLevel::Fatal
            ),
            Self::Warn => matches!(
                level,
                GameOutputLogLevel::Warn | GameOutputLogLevel::Error | GameOutputLogLevel::Fatal
            ),
            Self::Error => matches!(level, GameOutputLogLevel::Error | GameOutputLogLevel::Fatal),
        }
    }
}

pub struct GameOutputItemState {
    items: Vec<GameOutputItem>,
    last_scrolled_item: usize,
    item_sizes: FenwickTree<usize>,
    total_line_count: usize,
    cached_shaped_lines: CachedShapedLines,
    search_query: SharedString,
    severity_filter: LogSeverityFilter,
}

impl GameOutputItemState {
    fn apply_filters(&mut self, query: SharedString, severity: LogSeverityFilter) {
        let mut lengths = Vec::with_capacity(self.items.len());
        self.total_line_count = 0;
        for item in &mut self.items {
            let original_lines = if item.skip { item.backup_total_lines_while_skipped } else { item.total_lines };
            let (skip, highlight) = log_match(severity, item.raw_level, &query, &item.text);
            item.total_lines = if skip { 0 } else { original_lines };
            item.backup_total_lines_while_skipped = original_lines;
            item.highlighted_text = highlight;
            item.skip = skip;
            self.total_line_count += item.total_lines;
            lengths.push(item.total_lines);
        }
        self.item_sizes = FenwickTree::from_iter(lengths);
        self.cached_shaped_lines.item_lines.clear();
        self.search_query = query;
        self.severity_filter = severity;
    }
}

fn log_match(
    severity: LogSeverityFilter,
    level: GameOutputLogLevel,
    query: &str,
    lines: &[Arc<str>],
) -> (bool, Option<(usize, Range<usize>)>) {
    if !severity.matches(level) {
        return (true, None);
    }
    if query.is_empty() {
        return (false, None);
    }
    let highlight = lines.iter().enumerate().find_map(|(index, line)| {
        line.find(query).map(|start| (index, start..start + query.len()))
    });
    (highlight.is_none(), highlight)
}

pub struct GameOutput {
    font: Font,
    scroll_state: Rc<RefCell<GameOutputScrollState>>,
    pending: VecDeque<GameOutputMsg>,
    dropped_pending: usize,
    item_state: Option<GameOutputItemState>,
    time_column_width: Pixels,
    level_column_width: Pixels,
    shaped_log_levels: Option<CachedShapedLogLevels>,
    _receive_lines_task: Task<()>,
}

const MAX_LOG_ITEMS: usize = 20_000;
const TRIM_LOG_BATCH: usize = 4_000;
const MAX_PENDING_DRAIN_PER_TICK: usize = 4_096;
const LOG_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);

fn log_refresh_delay(last: Option<std::time::Instant>, now: std::time::Instant, quiet: bool) -> std::time::Duration {
    let interval = if quiet { std::time::Duration::from_millis(200) } else { LOG_REFRESH_INTERVAL };
    last.map_or(std::time::Duration::ZERO, |start| {
        interval.saturating_sub(now.duration_since(start))
    })
}

/// Pushes a log message into `pending`, evicting the oldest entry if at capacity.
/// Returns `true` when an older entry was dropped.
fn push_bounded_pending(pending: &mut VecDeque<GameOutputMsg>, msg: GameOutputMsg, max_items: usize) -> bool {
    let dropped = if pending.len() >= max_items {
        pending.pop_front().is_some()
    } else {
        false
    };
    pending.push_back(msg);
    dropped
}

fn skipped_logs(count: u64) -> GameOutputMsg {
    GameOutputMsg {
        time: chrono::Utc::now().timestamp_millis(),
        level: GameOutputLogLevel::Warn,
        text: Arc::new([Arc::from(format!(
            "... skipped {count} messages while live output was busy ..."
        ))]),
    }
}

// Painting drains pending. Until then a single invalidation covers every incoming batch,
// including messages collected while the live output tab is hidden.
fn queue_log_batch(
    pending: &mut VecDeque<GameOutputMsg>,
    dropped: &mut usize,
    first: GameOutputMsg,
    receiver: &mut tokio::sync::broadcast::Receiver<GameOutputMsg>,
) -> bool {
    let needs_paint = pending.is_empty();
    let rest = std::iter::from_fn(|| match receiver.try_recv() {
        Ok(msg) => Some(msg),
        Err(TryRecvError::Lagged(count)) => Some(skipped_logs(count)),
        Err(TryRecvError::Empty | TryRecvError::Closed) => None,
    });
    for msg in std::iter::once(first).chain(rest).take(MAX_PENDING_DRAIN_PER_TICK) {
        if push_bounded_pending(pending, msg, MAX_LOG_ITEMS) {
            *dropped = dropped.saturating_add(1);
        }
    }
    needs_paint
}

impl GameOutput {
    pub fn new(mut receiver: tokio::sync::broadcast::Receiver<GameOutputMsg>, cx: &mut Context<Self>) -> Self {
        let task = cx.spawn(async move |output, cx| {
            let mut last_batch = None;
            loop {
                let msg = match receiver.recv().await {
                    Ok(msg) => msg,
                    Err(RecvError::Lagged(count)) => skipped_logs(count),
                    Err(RecvError::Closed) => return,
                };
                // Wait only after receiving a message. Quiet sessions have no periodic wakeups.
                let quiet = cx.read_global::<crate::entity::GameplayActivity, _>(|activity, _| activity.quiet_launcher);
                let delay = log_refresh_delay(last_batch, std::time::Instant::now(), quiet);
                if !delay.is_zero() {
                    cx.background_executor().timer(delay).await;
                }
                last_batch = Some(std::time::Instant::now());
                _ = output.update(cx, |output, cx| {
                    if queue_log_batch(&mut output.pending, &mut output.dropped_pending, msg, &mut receiver) {
                        cx.notify();
                    }
                });
            }
        });

        Self {
            font: Font {
                family: SharedString::new_static("Roboto Mono"),
                features: FontFeatures::default(),
                fallbacks: None,
                weight: FontWeight::NORMAL,
                style: FontStyle::Normal,
            },
            scroll_state: Default::default(),
            pending: Default::default(),
            dropped_pending: 0,
            item_state: Some(GameOutputItemState {
                items: Vec::new(),
                last_scrolled_item: 0,
                item_sizes: FenwickTree::new(),
                total_line_count: 0,
                cached_shaped_lines: CachedShapedLines {
                    last_time: None,
                    last_time_millis: 0,
                    item_lines: LruCache::with_hasher(NonZeroUsize::new(256).unwrap(), FxBuildHasher),
                },
                search_query: SharedString::new_static(""),
                severity_filter: InterfaceConfig::get(cx).log_severity_filter,
            }),
            time_column_width: Default::default(),
            level_column_width: Default::default(),
            shaped_log_levels: None,
            _receive_lines_task: task,
        }
    }

    fn shape_log_level(
        &self,
        level: &'static str,
        color: Hsla,
        text_system: &Arc<WindowTextSystem>,
        text_style: &TextStyle,
        font_size: Pixels,
    ) -> Arc<ShapedLine> {
        let level_run = TextRun {
            len: level.len(),
            font: self.font.clone(),
            color,
            background_color: text_style.background_color,
            underline: text_style.underline,
            strikethrough: text_style.strikethrough,
        };
        Arc::new(text_system.shape_line(SharedString::new_static(level), font_size, &[level_run], None))
    }

    pub fn apply_pending(&mut self, window: &mut Window, _cx: &mut App) {
        if self.shaped_log_levels.is_none() {
            let text_style = window.text_style();
            let font_size = text_style.font_size.to_pixels(window.rem_size());
            let text_system = window.text_system();

            let levels = CachedShapedLogLevels {
                fatal: self.shape_log_level("FATAL", hsla(0.0, 0.737, 0.418, 1.0), text_system, &text_style, font_size), // red-700
                error: self.shape_log_level("ERROR", hsla(0.0, 0.842, 0.602, 1.0), text_system, &text_style, font_size), // red-500
                warn: self.shape_log_level("WARN", hsla(24.6/360.0, 0.95, 0.531, 1.0), text_system, &text_style, font_size), // orange-500
                info: self.shape_log_level("INFO", hsla(83.7/360.0, 0.805, 0.443, 1.0), text_system, &text_style, font_size), // lime-500
                debug: self.shape_log_level("DEBUG", hsla(258.3/360.0, 0.895, 0.663, 1.0), text_system, &text_style, font_size), // violet-500
                trace: self.shape_log_level("TRACE", hsla(198.6/360.0, 0.887, 0.484, 1.0), text_system, &text_style, font_size), // sky-500
                other: self.shape_log_level("OTHER", hsla(0.0, 0.5, 0.5, 1.0), text_system, &text_style, font_size),
            };

            self.level_column_width = levels.fatal.width.max(levels.error.width).max(levels.warn.width)
                .max(levels.info.width).max(levels.debug.width).max(levels.trace.width).max(levels.other.width) + font_size/2.0;
            self.shaped_log_levels = Some(levels);
        }
        let Some(item_state) = &mut self.item_state else {
            return;
        };
        if self.dropped_pending > 0 {
            let dropped = std::mem::take(&mut self.dropped_pending);
            let time = self
                .pending
                .front()
                .map(|msg| msg.time)
                .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
            self.pending.push_front(GameOutputMsg {
                time,
                level: GameOutputLogLevel::Warn,
                text: Arc::new([Arc::from(format!(
                    "... {dropped} log lines were dropped while the output view was hidden ..."
                ))]),
            });
        }
        for msg in self.pending.drain(..) {
            let shaped_level = match msg.level {
                GameOutputLogLevel::Fatal => self.shaped_log_levels.as_ref().unwrap().fatal.clone(),
                GameOutputLogLevel::Error => self.shaped_log_levels.as_ref().unwrap().error.clone(),
                GameOutputLogLevel::Warn => self.shaped_log_levels.as_ref().unwrap().warn.clone(),
                GameOutputLogLevel::Info => self.shaped_log_levels.as_ref().unwrap().info.clone(),
                GameOutputLogLevel::Debug => self.shaped_log_levels.as_ref().unwrap().debug.clone(),
                GameOutputLogLevel::Trace => self.shaped_log_levels.as_ref().unwrap().trace.clone(),
                GameOutputLogLevel::Other => self.shaped_log_levels.as_ref().unwrap().other.clone(),
            };

            let (skip, highlighted_text) = log_match(
                item_state.severity_filter, msg.level, &item_state.search_query, &msg.text,
            );
            let original_lines = msg.text.len();
            let total_lines = if skip { 0 } else { original_lines };
            item_state.item_sizes.push(total_lines);
            item_state.total_line_count += total_lines;
            item_state.items.push(GameOutputItem {
                time: TimeShapedLine::Timestamp(msg.time),
                raw_level: msg.level,
                level: shaped_level,
                text: msg.text,
                index: item_state.items.len(),
                backup_total_lines_while_skipped: original_lines,
                total_lines,
                highlighted_text,
                skip,
            });
        }

        // Bound live log buffer so long modded Minecraft sessions never leak unbounded RAM.
        if item_state.items.len() > MAX_LOG_ITEMS {
            let drop_count = (item_state.items.len() - MAX_LOG_ITEMS) + TRIM_LOG_BATCH;
            let drop_count = drop_count.min(item_state.items.len());
            item_state.items.drain(..drop_count);
            item_state.total_line_count = 0;
            let mut lengths = Vec::with_capacity(item_state.items.len());
            for (idx, item) in item_state.items.iter_mut().enumerate() {
                item.index = idx;
                item_state.total_line_count += item.total_lines;
                lengths.push(item.total_lines);
            }
            item_state.item_sizes = FenwickTree::from_iter(lengths);
            item_state.last_scrolled_item = item_state.last_scrolled_item.saturating_sub(drop_count);
            item_state.cached_shaped_lines.item_lines.clear();
        }
    }
}

pub struct GameOutputList {
    interactivity: Interactivity,
    game_output: Entity<GameOutput>,
}

enum TimeShapedLine {
    Timestamp(i64),
    Shaped(Arc<ShapedLine>),
}

struct GameOutputItem {
    time: TimeShapedLine,
    raw_level: GameOutputLogLevel,
    level: Arc<ShapedLine>,

    text: Arc<[Arc<str>]>,
    index: usize,
    backup_total_lines_while_skipped: usize,
    total_lines: usize,
    highlighted_text: Option<(usize, Range<usize>)>,
    skip: bool,
}

impl GameOutputItem {
    pub fn compute_wrapped_text<'a>(
        &mut self,
        wrap_width: Pixels,
        text_system: &Arc<WindowTextSystem>,
        font: &Font,
        font_size: Pixels,
        text_style: &TextStyle,
        line_wrapper: &mut LineWrapperHandle,
        cache: &'a mut CachedShapedLines,
    ) -> &'a [ShapedLine] {
        let mut recompute = true;

        if let Some(last_wrapped) = cache.item_lines.get(&self.index)
            && (last_wrapped.wrap_width == wrap_width || (last_wrapped.lines.len() == 1 && last_wrapped.lines.first().unwrap().width < wrap_width)) {
                recompute = false;
            }

        if recompute {
            let mut wrapped = Vec::new();
            for (original_line_index, line) in self.text.iter().enumerate() {
                let fragments = [LineFragment::Text { text: line }];
                let boundaries = line_wrapper.wrap_line(&fragments, wrap_width);

                let mut handle_segment = |wrapped_line: SharedString, from, to| {
                    let runs: &[TextRun] = if let Some((highlight_line, highlight_range)) = &self.highlighted_text
                        && *highlight_line == original_line_index
                        && highlight_range.start < to
                        && highlight_range.end > from
                    {
                        let highlight_start = highlight_range.start.max(from);
                        let highlight_end = highlight_range.end.min(to);

                        &[
                            TextRun {
                                len: highlight_start - from,
                                font: font.clone(),
                                color: text_style.color,
                                background_color: text_style.background_color,
                                underline: text_style.underline,
                                strikethrough: text_style.strikethrough,
                            },
                            TextRun {
                                len: highlight_end - highlight_start,
                                font: font.clone(),
                                color: gpui::black(),
                                background_color: Some(gpui::yellow()),
                                underline: text_style.underline,
                                strikethrough: text_style.strikethrough,
                            },
                            TextRun {
                                len: to - highlight_end,
                                font: font.clone(),
                                color: text_style.color,
                                background_color: text_style.background_color,
                                underline: text_style.underline,
                                strikethrough: text_style.strikethrough,
                            },
                        ]
                    } else {
                        &[TextRun {
                            len: wrapped_line.len(),
                            font: font.clone(),
                            color: text_style.color,
                            background_color: text_style.background_color,
                            underline: text_style.underline,
                            strikethrough: text_style.strikethrough,
                        }]
                    };

                    let shaped = text_system.shape_line(wrapped_line, font_size, runs, None);
                    wrapped.push(shaped);
                };

                let mut last_boundary_ix = 0;
                for boundary in boundaries {
                    let wrapped_line = &line[last_boundary_ix..boundary.ix];
                    let wrapped_line = SharedString::new(wrapped_line);
                    (handle_segment)(wrapped_line, last_boundary_ix, boundary.ix);
                    last_boundary_ix = boundary.ix;
                }

                // Push last segment
                let wrapped_line = if last_boundary_ix == 0 {
                    line.into()
                } else {
                    SharedString::new(&line[last_boundary_ix..])
                };
                (handle_segment)(wrapped_line, last_boundary_ix, line.len());
            }

            cache.item_lines.put(
                self.index,
                WrappedLines {
                    wrap_width,
                    lines: wrapped,
                },
            );
        }

        cache.item_lines.get(&self.index).unwrap().lines.as_slice()
    }
}

struct WrappedLines {
    wrap_width: Pixels,
    lines: Vec<ShapedLine>,
}

impl InteractiveElement for GameOutputList {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl IntoElement for GameOutputList {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for GameOutputList {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = self.interactivity.request_layout(global_id, inspector_id, window, cx, |mut style, window, cx| {
            style.size.width = relative(1.0).into();
            style.size.height = relative(1.0).into();
            window.request_layout(style, None, cx)
        });
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            bounds.size,
            window,
            cx,
            |_, _, _, _, _| {}
        )
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.interactivity.paint(
                global_id,
                inspector_id,
                bounds,
                None,
                window,
                cx,
                |_, window, cx| {
                    let visible_bounds = bounds;
                    let inset = SPACE_3.to_pixels(window.rem_size());
                    let mut bounds = bounds.inset(inset);
                    bounds.size.width += inset;

                    cx.update_entity(&self.game_output, |game_output, cx| {
                        game_output.apply_pending(window, cx);

                        let text_style = window.text_style();

                        let font_size = text_style.font_size.to_pixels(window.rem_size());
                        let line_height = font_size * 1.25;

                        let text_width = bounds.size.width
                            - game_output.time_column_width
                            - game_output.level_column_width;
                        let wrap_width = text_width.max(font_size * 30);

                        let mut line_wrapper = window.text_system().line_wrapper(game_output.font.clone(), font_size);

                        let scroll_render_info = game_output.update_scrolling(line_height, wrap_width,
                            font_size, &text_style, &mut line_wrapper, window.text_system());

                        if let Some(item_state) = game_output.item_state.as_mut() && item_state.total_line_count > 0 {
                            if scroll_render_info.reverse {
                                paint_lines::<true>(
                                    &mut item_state.items,
                                    scroll_render_info.item,
                                    visible_bounds,
                                    bounds,
                                    scroll_render_info.offset,
                                    &game_output.font,
                                    &text_style,
                                    wrap_width,
                                    font_size,
                                    line_height,
                                    &mut game_output.time_column_width,
                                    game_output.level_column_width,
                                    &mut item_state.item_sizes,
                                    &mut item_state.total_line_count,
                                    &mut line_wrapper,
                                    &mut item_state.cached_shaped_lines,
                                    window,
                                    cx,
                                );
                            } else {
                                paint_lines::<false>(
                                    &mut item_state.items,
                                    scroll_render_info.item,
                                    visible_bounds,
                                    bounds,
                                    scroll_render_info.offset,
                                    &game_output.font,
                                    &text_style,
                                    wrap_width,
                                    font_size,
                                    line_height,
                                    &mut game_output.time_column_width,
                                    game_output.level_column_width,
                                    &mut item_state.item_sizes,
                                    &mut item_state.total_line_count,
                                    &mut line_wrapper,
                                    &mut item_state.cached_shaped_lines,
                                    window,
                                    cx,
                                );
                            }
                        }

                        let mut scroll_state = game_output.scroll_state.borrow_mut();
                        scroll_state.bounds = bounds;
                        scroll_state.line_height = line_height;
                        scroll_state.lines = if let Some(item_state) = &game_output.item_state {
                            item_state.total_line_count
                        } else {
                            scroll_state.lines
                        };
                    });
                });
        });
    }
}

#[derive(Debug)]
struct ScrollRenderInfo {
    item: usize,
    reverse: bool,
    offset: Pixels,
}

impl GameOutput {
    fn update_scrolling(
        &mut self,
        line_height: Pixels,
        wrap_width: Pixels,
        font_size: Pixels,
        text_style: &TextStyle,
        line_wrapper: &mut LineWrapperHandle,
        text_system: &Arc<WindowTextSystem>,
    ) -> ScrollRenderInfo {
        let mut scroll_state = self.scroll_state.borrow_mut();

        let Some(item_state) = self.item_state.as_mut() else {
            return ScrollRenderInfo {
                item: 0,
                reverse: false,
                offset: Pixels::ZERO,
            };
        };

        if item_state.total_line_count == 0 {
            item_state.last_scrolled_item = 0;
            return ScrollRenderInfo {
                item: 0,
                reverse: false,
                offset: Pixels::ZERO,
            };
        }

        let max_offset = (item_state.total_line_count * line_height - scroll_state.bounds.size.height).max(px(1.0));

        match &mut scroll_state.scrolling {
            GameOutputScrolling::Bottom => {
                if let Some(active_drag) = &mut scroll_state.active_drag {
                    active_drag.actual_offset = -max_offset;
                }
                item_state.last_scrolled_item = item_state.items.len().saturating_sub(1);
                ScrollRenderInfo {
                    item: item_state.items.len().saturating_sub(1),
                    reverse: true,
                    offset: Pixels::ZERO,
                }
            },
            GameOutputScrolling::Top { offset } => {
                let mut offset = *offset;
                let tail_paused = scroll_state.tail_paused;
                if tail_paused && offset < -max_offset {
                    offset = -max_offset;
                    scroll_state.scrolling = GameOutputScrolling::Top { offset };
                }

                for check_scrolled_items in [true, false] {
                    let mut effective_offset = offset;

                    if !tail_paused && offset <= -max_offset {
                        scroll_state.scrolling = GameOutputScrolling::Bottom;
                        if let Some(active_drag) = &mut scroll_state.active_drag {
                            active_drag.actual_offset = -max_offset;
                        }
                        item_state.last_scrolled_item = item_state.items.len().saturating_sub(1);
                        return ScrollRenderInfo {
                            item: item_state.items.len().saturating_sub(1),
                            reverse: true,
                            offset: Pixels::ZERO,
                        };
                    }

                    if offset < px(-1.0)
                        && let Some(active_drag) = &scroll_state.active_drag
                    {
                        let drag_pivot = active_drag.drag_pivot.min(Pixels::ZERO);
                        let real_pivot = active_drag.real_pivot.min(Pixels::ZERO);
                        let new_max_offset =
                            (item_state.total_line_count * line_height - scroll_state.bounds.size.height).max(px(1.0));
                        let old_max_offset = (active_drag.start_content_height - scroll_state.bounds.size.height).max(px(1.0));

                        if offset < drag_pivot {
                            effective_offset = (offset - drag_pivot) / (-old_max_offset - drag_pivot)
                                * (-new_max_offset - real_pivot)
                                + real_pivot;
                        } else {
                            effective_offset = offset / drag_pivot * real_pivot;
                        }
                    }

                    if let Some(active_drag) = &mut scroll_state.active_drag {
                        active_drag.actual_offset = effective_offset;
                    }

                    let top = (-effective_offset).max(Pixels::ZERO);
                    let top_offset_for_inset = line_height.min(top);
                    let top = top - top_offset_for_inset;

                    let top_line = (top / line_height) as usize;
                    let line_remainder = top_line * line_height - top;

                    let (item_index, remainder_lines) = item_state.item_sizes.index_of_with_remainder(top_line + 1);

                    if check_scrolled_items && item_index < item_state.last_scrolled_item {
                        let mut resized_above = Pixels::ZERO;
                        let mut changed = false;
                        let from = item_index.max(item_state.last_scrolled_item.saturating_sub(32));
                        for item in item_state.items[from..item_state.last_scrolled_item].iter_mut() {
                            if item.skip {
                                continue;
                            }
                            let lines = item.compute_wrapped_text(
                                wrap_width,
                                text_system,
                                &self.font,
                                font_size,
                                text_style,
                                line_wrapper,
                                &mut item_state.cached_shaped_lines,
                            );
                            let line_count = lines.len().max(1);
                            if line_count != item.total_lines {
                                resized_above += line_count * line_height - item.total_lines * line_height;
                                if item.total_lines < line_count {
                                    item_state.item_sizes.add_at(item.index, line_count - item.total_lines);
                                    item_state.total_line_count += line_count - item.total_lines;
                                } else {
                                    item_state.item_sizes.sub_at(item.index, item.total_lines - line_count);
                                    item_state.total_line_count -= item.total_lines - line_count;
                                }
                                item.total_lines = line_count;
                                changed = true;
                            }
                        }
                        if changed {
                            if let Some(active_drag) = &mut scroll_state.active_drag {
                                active_drag.drag_pivot = offset;
                                active_drag.real_pivot = effective_offset - resized_above;
                            } else {
                                offset -= resized_above;
                                if let GameOutputScrolling::Top { offset } = &mut scroll_state.scrolling {
                                    *offset -= resized_above;
                                }
                            }
                            continue;
                        }
                    }

                    let render_offset = -(remainder_lines * line_height) + line_remainder + line_height - top_offset_for_inset;

                    if scroll_state.active_drag.is_some() {
                        let mut remaining_lines = ((scroll_state.bounds.size.height - render_offset) / line_height) as usize + 1;
                        let mut changed = false;
                        let mut index = item_index;
                        while let Some(item) = item_state.items.get_mut(index) {
                            if item.skip {
                                let lines_before = item_state.item_sizes.prefix_sum(index, 0);
                                if lines_before == item_state.total_line_count {
                                    break;
                                }
                                index = item_state.item_sizes.index_of(lines_before + 1);
                                continue;
                            }
                            index += 1;
                            let lines = item.compute_wrapped_text(
                                wrap_width,
                                text_system,
                                &self.font,
                                font_size,
                                text_style,
                                line_wrapper,
                                &mut item_state.cached_shaped_lines,
                            );
                            let line_count = lines.len().max(1);
                            if line_count != item.total_lines {
                                if item.total_lines < line_count {
                                    item_state.item_sizes.add_at(item.index, line_count - item.total_lines);
                                    item_state.total_line_count += line_count - item.total_lines;
                                } else {
                                    item_state.item_sizes.sub_at(item.index, item.total_lines - line_count);
                                    item_state.total_line_count -= item.total_lines - line_count;
                                }
                                item.total_lines = line_count;
                                changed = true;
                            }
                            remaining_lines = remaining_lines.saturating_sub(line_count);
                            if remaining_lines == 0 {
                                break;
                            }
                        }
                        if changed && let Some(active_drag) = &mut scroll_state.active_drag {
                            active_drag.drag_pivot = offset;
                            active_drag.real_pivot = effective_offset;
                        }
                    }

                    item_state.last_scrolled_item = item_index;
                    return ScrollRenderInfo {
                        item: item_index,
                        reverse: false,
                        offset: render_offset,
                    };
                }
                unreachable!();
            },
        }
    }
}

fn paint_lines<const REVERSE: bool>(
    items: &mut [GameOutputItem],
    mut index: usize,
    visible_bounds: Bounds<Pixels>,
    bounds: Bounds<Pixels>,
    offset: Pixels,
    font: &Font,
    text_style: &TextStyle,
    wrap_width: Pixels,
    font_size: Pixels,
    line_height: Pixels,
    time_column_width: &mut Pixels,
    level_column_width: Pixels,
    item_sizes: &mut FenwickTree<usize>,
    total_line_count: &mut usize,
    line_wrapper: &mut LineWrapperHandle,
    cache: &mut CachedShapedLines,
    window: &mut Window,
    cx: &mut App,
) {
    let mut text_origin = bounds.origin;
    if REVERSE {
        text_origin.y += bounds.size.height;
        text_origin.y -= line_height;
    }
    text_origin.y += offset;

    while let Some(item) = items.get_mut(index) {
        if item.skip {
            let lines_before = item_sizes.prefix_sum(index, 0);
            if REVERSE && lines_before == 0 || !REVERSE && lines_before == *total_line_count {
                break;
            }
            index = item_sizes.index_of(if REVERSE { lines_before } else { lines_before + 1 });
            continue;
        }
        let has_highlighted_text = item.highlighted_text.is_some();

        let lines = item.compute_wrapped_text(
            wrap_width,
            window.text_system(),
            font,
            font_size,
            text_style,
            line_wrapper,
            cache,
        );

        let line_count = lines.len().max(1);

        let mut line_origin = text_origin;
        line_origin.x += *time_column_width + level_column_width;
        if REVERSE {
            for shaped in lines.iter().rev() {
                if line_origin.y <= visible_bounds.origin.y + visible_bounds.size.height {
                    if has_highlighted_text {
                        _ = shaped.paint_background(line_origin, line_height, TextAlign::Left, None, window, cx);
                    }
                    _ = shaped.paint(line_origin, line_height, TextAlign::Left, None, window, cx);
                }
                line_origin.y -= line_height;
            }
        } else {
            for shaped in lines.iter() {
                if line_origin.y >= visible_bounds.origin.y - line_height {
                    if has_highlighted_text {
                        _ = shaped.paint_background(line_origin, line_height, TextAlign::Left, None, window, cx);
                    }
                    _ = shaped.paint(line_origin, line_height, TextAlign::Left, None, window, cx);
                }
                line_origin.y += line_height;
            }
        }

        // Shape time text if needed
        if let TimeShapedLine::Timestamp(timestamp) = item.time {
            if let Some(last_shaped_time) = &cache.last_time && cache.last_time_millis == timestamp {
                item.time = TimeShapedLine::Shaped(Arc::clone(last_shaped_time));
            } else {
                let date_time = chrono::DateTime::from_timestamp_millis(timestamp).unwrap_or_default().with_timezone(&chrono::Local);
                let time = format!("{}", date_time.time().format("%H:%M:%S%.3f"));
                let time_run = TextRun {
                    len: time.len(),
                    font: font.clone(),
                    color: text_style.color,
                    background_color: text_style.background_color,
                    underline: text_style.underline,
                    strikethrough: text_style.strikethrough,
                };
                let shaped_time = Arc::new(window.text_system().shape_line(time.into(), font_size, &[time_run], None));

                item.time = TimeShapedLine::Shaped(Arc::clone(&shaped_time));

                *time_column_width = (*time_column_width).max(shaped_time.width + font_size / 2.0);

                cache.last_time = Some(shaped_time);
                cache.last_time_millis = timestamp;
            }
        }

        // Render time text
        let mut time_origin = text_origin;
        if REVERSE {
            time_origin.y -= (line_count - 1) * line_height;
        }
        if let TimeShapedLine::Shaped(shaped_time) = &item.time {
            _ = shaped_time.paint(time_origin, line_height, TextAlign::Left, None, window, cx);
        }

        let mut level_origin = time_origin;
        level_origin.x += *time_column_width + level_column_width - item.level.width - font_size/2.0;
        _ = item.level.paint(level_origin, line_height, TextAlign::Left, None, window, cx);

        if line_count != item.total_lines {
            if item.total_lines < line_count {
                item_sizes.add_at(item.index, line_count - item.total_lines);
                *total_line_count += line_count - item.total_lines;
            } else {
                item_sizes.sub_at(item.index, item.total_lines - line_count);
                *total_line_count -= item.total_lines - line_count;
            }
            item.total_lines = line_count;
        }

        if REVERSE {
            let Some(previous) = index.checked_sub(1) else { break };
            index = previous;
            text_origin.y -= line_count * line_height;
            if text_origin.y < visible_bounds.origin.y - line_height {
                break;
            }
        } else {
            index += 1;
            text_origin.y += line_count * line_height;
            if text_origin.y > visible_bounds.origin.y + visible_bounds.size.height {
                break;
            }
        }
    }
}

pub struct GameOutputRoot {
    scroll_handler: ScrollHandler,
    game_output: Entity<GameOutput>,
    search_state: Entity<InputState>,
    search_query: SharedString,
    severity_filter: LogSeverityFilter,
    _search_task: Task<()>,
    _search_input_subscription: Subscription,
    focus_handle: FocusHandle,
}

#[derive(Clone)]
pub struct ScrollHandler {
    state: Rc<RefCell<GameOutputScrollState>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ActiveDrag {
    start_content_height: Pixels,
    drag_pivot: Pixels,
    real_pivot: Pixels,
    actual_offset: Pixels,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct GameOutputScrollState {
    lines: usize,
    line_height: Pixels,
    bounds: Bounds<Pixels>,
    scrolling: GameOutputScrolling,
    active_drag: Option<ActiveDrag>,
    tail_paused: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum GameOutputScrolling {
    #[default]
    Bottom,
    Top {
        offset: Pixels,
    },
}

impl GameOutputScrollState {
    pub fn content_height_for_scrollbar(&self) -> Pixels {
        self.active_drag
            .as_ref()
            .map(|v| v.start_content_height)
            .unwrap_or(self.lines * self.line_height)
    }

    pub fn max_scroll_amount(&self) -> Pixels {
        (self.lines * self.line_height - self.bounds.size.height).max(Pixels::ZERO)
    }

    pub fn offset(&self) -> Pixels {
        match self.scrolling {
            GameOutputScrolling::Bottom => {
                let content_height = self.content_height_for_scrollbar();
                -(content_height - self.bounds.size.height).max(Pixels::ZERO)
            },
            GameOutputScrolling::Top { offset } => offset,
        }
    }

    pub fn set_offset(&mut self, new_offset: Pixels) {
        let content_height = self.content_height_for_scrollbar();
        let new_offset = new_offset.min(Pixels::ZERO);
        let total_offset = -(content_height - self.bounds.size.height).max(Pixels::ZERO);

        if !self.tail_paused && new_offset < total_offset + self.line_height / 4.0 {
            self.scrolling = GameOutputScrolling::Bottom;
        } else {
            self.scrolling = GameOutputScrolling::Top { offset: new_offset };
        }
    }
}

impl ScrollbarHandle for ScrollHandler {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        let state = self.state.borrow();
        state.bounds
    }

    fn offset(&self) -> Point<Pixels> {
        let state = self.state.borrow();
        Point::new(Pixels::ZERO, state.offset())
    }

    fn set_offset(&self, new_offset: Point<Pixels>) {
        let mut state = self.state.borrow_mut();
        state.set_offset(new_offset.y);
    }

    fn content_size(&self) -> Size<Pixels> {
        let state = self.state.borrow();
        let content_height = state.content_height_for_scrollbar();
        Size::new(Pixels::ZERO, content_height)
    }

    fn start_drag(&self) {
        let mut state = self.state.borrow_mut();
        state.active_drag = Some(ActiveDrag {
            start_content_height: state.lines * state.line_height,
            drag_pivot: Pixels::ZERO,
            real_pivot: Pixels::ZERO,
            actual_offset: state.offset(),
        });
    }

    fn end_drag(&self) {
        let mut state = self.state.borrow_mut();
        if let Some(drag) = state.active_drag.take() {
            state.set_offset(drag.actual_offset);
        }
    }
}

impl GameOutputRoot {
    pub fn new(
        game_output: Entity<GameOutput>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let scroll_state = Rc::clone(&game_output.read(cx).scroll_state);

        let search_state = cx.new(|cx| InputState::new(window, cx).placeholder(t::common::search()).clean_on_escape());

        let _search_input_subscription = cx.subscribe_in(&search_state, window, Self::on_search_input_event);

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        Self {
            scroll_handler: ScrollHandler { state: scroll_state },
            game_output,
            search_state,
            search_query: SharedString::default(),
            severity_filter: InterfaceConfig::get(cx).log_severity_filter,
            _search_task: Task::ready(()),
            _search_input_subscription,
            focus_handle,
        }
    }

    fn apply_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let item_state = self.game_output.update(cx, |game_output, _| game_output.item_state.take());
        let Some(mut item_state) = item_state else {
            // The in-flight job reads the latest requested filters before publishing.
            return;
        };
        self.search_state.update(cx, |input, cx| input.set_loading(true, window, cx));
        let mut query = self.search_query.clone();
        let mut severity = self.severity_filter;

        self._search_task = cx.spawn_in(window, async move |this, window| {
            loop {
                item_state = window.background_spawn(async move {
                    item_state.apply_filters(query, severity);
                    item_state
                }).await;

                let mut result = Some(item_state);
                let next = this.update_in(window, |this, window, cx| {
                    let filtered = result.as_ref().unwrap();
                    if this.search_query != filtered.search_query || this.severity_filter != filtered.severity_filter {
                        return Some((this.search_query.clone(), this.severity_filter));
                    }
                    this.game_output.update(cx, |game_output, _| {
                        game_output.item_state = result.take();
                    });
                    this.search_state.update(cx, |input, cx| input.set_loading(false, window, cx));
                    cx.notify();
                    None
                });
                let Ok(Some((next_query, next_severity))) = next else { break };
                query = next_query;
                severity = next_severity;
                item_state = result.take().unwrap();
            }
        });
    }

    fn set_severity_filter(&mut self, severity: LogSeverityFilter, window: &mut Window, cx: &mut Context<Self>) {
        if self.severity_filter != severity {
            self.severity_filter = severity;
            InterfaceConfig::get_mut(cx).log_severity_filter = severity;
            self.apply_filters(window, cx);
            cx.notify();
        }
    }

    fn on_search_input_event(
        &mut self,
        state: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let InputEvent::PressEnter { secondary: false, shift: _ } = event else {
            return;
        };
        let query = state.read(cx).value();
        self.search_query = if query.trim().is_empty() { SharedString::default() } else { query };
        self.apply_filters(window, cx);
    }
}

impl Render for GameOutputRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let search = Input::new(&self.search_state).prefix(Icon::new(PandoraIcon::Search).small());
        let following_tail = self.scroll_handler.state.borrow().scrolling == GameOutputScrolling::Bottom;

        let severity_tabs = crate::aurora_ui::components::tab_strip(cx)
            .child(
                crate::aurora_ui::components::tab(
                    "log-sev-all",
                    t::aurora::logs_severity_all(),
                    self.severity_filter == LogSeverityFilter::All,
                    cx,
                )
                .on_click(cx.listener(|root, _, window, cx| root.set_severity_filter(LogSeverityFilter::All, window, cx))),
            )
            .child(
                crate::aurora_ui::components::tab(
                    "log-sev-info",
                    t::aurora::logs_severity_info(),
                    self.severity_filter == LogSeverityFilter::Info,
                    cx,
                )
                .on_click(cx.listener(|root, _, window, cx| root.set_severity_filter(LogSeverityFilter::Info, window, cx))),
            )
            .child(
                crate::aurora_ui::components::tab(
                    "log-sev-warn",
                    t::aurora::logs_severity_warn(),
                    self.severity_filter == LogSeverityFilter::Warn,
                    cx,
                )
                .on_click(cx.listener(|root, _, window, cx| root.set_severity_filter(LogSeverityFilter::Warn, window, cx))),
            )
            .child(
                crate::aurora_ui::components::tab(
                    "log-sev-error",
                    t::aurora::logs_severity_error(),
                    self.severity_filter == LogSeverityFilter::Error,
                    cx,
                )
                .on_click(cx.listener(|root, _, window, cx| root.set_severity_filter(LogSeverityFilter::Error, window, cx))),
            );

        let follow_button = {
            let mut btn = Button::new("follow-tail")
                .small()
                .compact()
                .label(t::aurora::logs_follow_tail())
                .on_click(cx.listener(|root, _, _, cx| {
                    let mut state = root.scroll_handler.state.borrow_mut();
                    if state.scrolling == GameOutputScrolling::Bottom {
                        state.tail_paused = true;
                        let current = state.offset();
                        state.scrolling = GameOutputScrolling::Top { offset: current };
                    } else {
                        state.tail_paused = false;
                        state.scrolling = GameOutputScrolling::Bottom;
                    }
                    cx.notify();
                }));
            if following_tail {
                btn = btn.primary();
            }
            btn
        };

        let bar = h_flex()
            .w_full()
            .rounded(cx.theme().radius)
            .id("controls")
            .flex_1()
            .gap(SPACE_2)
            .flex_wrap()
            .items_center()
            .child(div().flex_1().min_w(FIELD_SM).child(search))
            .child(severity_tabs)
            .child(follow_button)
            .child(Button::new("top").small().compact().label(t::common::nav::top()).on_click(cx.listener(|root, _, _, cx| {
                let mut state = root.scroll_handler.state.borrow_mut();
                state.scrolling = GameOutputScrolling::Top { offset: Pixels::ZERO };
                cx.notify();
            })))
            .child(Button::new("bottom").small().compact().label(t::common::nav::bottom()).on_click(cx.listener(|root, _, _, cx| {
                let mut state = root.scroll_handler.state.borrow_mut();
                state.tail_paused = false;
                state.scrolling = GameOutputScrolling::Bottom;
                cx.notify();
            })));

        v_flex()
            .size_full()
            .border_12()
            .gap_4()
            .child(bar)
            .child(
                h_flex()
                    .size_full()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .opacity(crate::aurora_ui::motion::reveal(&self.severity_filter, window, cx))
                    .child(GameOutputList {
                        interactivity: Interactivity::new(),
                        game_output: self.game_output.clone(),
                    })
                    .child(
                        div()
                            .w(SCROLLBAR_GUTTER)
                            .h_full()
                            .border_y_12()
                            .child(Scrollbar::vertical(&self.scroll_handler)),
                    ),
            )
            .on_scroll_wheel(cx.listener(|root, event: &ScrollWheelEvent, _, cx| {
                let state = root.scroll_handler.state.borrow();
                let delta = event.delta.pixel_delta(state.line_height).y;
                let max_scroll_amount = state.max_scroll_amount();
                drop(state);

                let current_offset = root.scroll_handler.offset().y;
                let new_offset = (current_offset + delta).clamp(-max_scroll_amount, Pixels::ZERO);
                if current_offset != new_offset {
                    root.scroll_handler.set_offset(Point::new(Pixels::ZERO, new_offset));
                    cx.notify();
                }
            }))
            .track_focus(&self.focus_handle)
            .on_action(|_: &CloseWindow, window, _| {
                window.remove_window();
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn live_output_only_waits_for_the_remainder_of_a_busy_interval() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        assert_eq!(log_refresh_delay(None, start, false), Duration::ZERO);
        assert_eq!(log_refresh_delay(None, start, true), Duration::ZERO);
        assert_eq!(
            log_refresh_delay(Some(start), start + Duration::from_millis(13), false),
            Duration::from_millis(20)
        );
        assert_eq!(
            log_refresh_delay(Some(start), start + Duration::from_millis(13), true),
            Duration::from_millis(187)
        );
        assert_eq!(log_refresh_delay(Some(start), start + Duration::from_secs(1), true), Duration::ZERO);
    }

    #[::core::prelude::v1::test]
    fn live_output_requests_one_paint_until_drained_and_keeps_the_last_batch() {
        let (sender, mut receiver) = tokio::sync::broadcast::channel(2);
        let mut pending = VecDeque::new();
        let mut dropped = 0;
        let line = |time| GameOutputMsg {
            time,
            level: GameOutputLogLevel::Info,
            text: Arc::new([]),
        };
        assert!(queue_log_batch(&mut pending, &mut dropped, line(0), &mut receiver));
        for time in 2..=4 {
            assert!(sender.send(line(time)).is_ok());
        }
        drop(sender);
        assert!(!queue_log_batch(&mut pending, &mut dropped, line(1), &mut receiver));
        assert_eq!(pending.len(), 5);
        assert!(pending[2].text[0].contains("skipped 1 messages"));
        assert_eq!((pending[3].time, pending[4].time), (3, 4));
        assert_eq!(dropped, 0);
        pending.clear();
        assert!(queue_log_batch(&mut pending, &mut dropped, line(5), &mut receiver));
    }

    #[::core::prelude::v1::test]
    fn live_output_leaves_overflow_for_the_next_refresh() {
        let (sender, mut receiver) = tokio::sync::broadcast::channel(MAX_PENDING_DRAIN_PER_TICK);
        let mut pending = VecDeque::new();
        let mut dropped = 0;
        let msg = skipped_logs(1);
        for _ in 0..MAX_PENDING_DRAIN_PER_TICK {
            assert!(sender.send(msg.clone()).is_ok());
        }
        assert!(queue_log_batch(&mut pending, &mut dropped, msg, &mut receiver));
        assert_eq!(pending.len(), MAX_PENDING_DRAIN_PER_TICK);
        assert_eq!(receiver.len(), 1);
        assert_eq!(dropped, 0);
    }

    #[::core::prelude::v1::test]
    fn paused_tail_stays_paused_at_the_bottom() {
        let mut state = GameOutputScrollState {
            lines: 12,
            line_height: px(20.0),
            bounds: Bounds::new(Point::default(), size(px(400.0), px(200.0))),
            tail_paused: true,
            ..Default::default()
        };
        state.set_offset(px(-40.0));
        assert_eq!(state.scrolling, GameOutputScrolling::Top { offset: px(-40.0) });
        state.tail_paused = false;
        state.set_offset(px(-40.0));
        assert_eq!(state.scrolling, GameOutputScrolling::Bottom);
    }

    #[::core::prelude::v1::test]
    fn log_search_combines_severity_with_multiline_text() {
        let lines = [Arc::from("first line"), Arc::from("a match")];
        assert_eq!(log_match(LogSeverityFilter::Warn, GameOutputLogLevel::Info, "match", &lines), (true, None));
        assert_eq!(
            log_match(LogSeverityFilter::Warn, GameOutputLogLevel::Fatal, "match", &lines),
            (false, Some((1, 2..7))),
        );
    }

    #[::core::prelude::v1::test]
    fn pending_buffer_drops_oldest_entries_at_capacity() {
        let mut pending = VecDeque::new();
        let mut dropped = 0usize;
        for i in 0..5 {
            if push_bounded_pending(
                &mut pending,
                GameOutputMsg {
                    time: i,
                    level: GameOutputLogLevel::Info,
                    text: Arc::new([Arc::from(format!("line {i}"))]),
                },
                3,
            ) {
                dropped += 1;
            }
        }
        let times: Vec<i64> = pending.iter().map(|msg| msg.time).collect();
        assert_eq!(times, vec![2, 3, 4]);
        assert_eq!(dropped, 2);
    }
}
