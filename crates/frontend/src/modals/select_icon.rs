//! The instance icon picker: every Google Material Symbol (searchable, by category), a custom PNG, or the default
//! block art. A symbol is stored as `symbol:<name>` (`crate::ui::SYMBOL_ICON_PREFIX`).

use std::sync::Arc;

use bridge::message::EmbeddedOrRaw;
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement,
    v_flex,
};
use parking_lot::RwLock;

use crate::{
    aurora_ui::{components, tokens::*},
    icon::PandoraIcon,
};

/// Called once with the choice: an icon, or `None` for the default block art.
pub type IconSelected = Box<dyn FnOnce(Option<EmbeddedOrRaw>, &mut App)>;

/// Columns of the symbol grid.
const GRID_COLUMNS: u16 = 10;

pub fn open_select_icon(selected: IconSelected, window: &mut Window, cx: &mut App) {
    let picker = cx.new(|cx| IconPicker::new(selected, window, cx));
    let width = px(44.0 * cx.theme().font_size.as_f32());
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(t::instance::select_icon()).width(width).child(picker.clone())
    });
}

struct IconPicker {
    search: Entity<InputState>,
    /// An index into `symbols::CATEGORIES`, or every category.
    category: Option<usize>,
    selected: Arc<RwLock<Option<IconSelected>>>,
    select_file_task: Task<()>,
    _search_subscription: Subscription,
}

impl IconPicker {
    fn new(selected: IconSelected, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t::aurora::search_icons()).clean_on_escape());
        let _search_subscription = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                cx.notify();
            }
        });
        Self {
            search,
            category: None,
            selected: Arc::new(RwLock::new(Some(selected))),
            select_file_task: Task::ready(()),
            _search_subscription,
        }
    }

    /// Hands the choice to the caller once and closes the picker.
    fn choose(
        selected: &Arc<RwLock<Option<IconSelected>>>,
        icon: Option<EmbeddedOrRaw>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(selected) = selected.write().take() {
            (selected)(icon, cx);
        }
        window.close_dialog(cx);
    }

    fn pick_custom_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t::instance::select_png_icon().into()),
        });
        let selected = self.selected.clone();
        self.select_file_task = window.spawn(cx, async move |cx| {
            let Ok(Ok(Some(result))) = receiver.await else {
                return;
            };
            let Some(path) = result.first() else {
                return;
            };
            let Ok(bytes) = std::fs::read(path) else {
                return;
            };
            _ = cx
                .update(move |window, cx| Self::choose(&selected, Some(EmbeddedOrRaw::Raw(bytes.into())), window, cx));
        });
    }
}

impl Render for IconPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, foreground, hover) = (theme.muted_foreground, theme.foreground, theme.secondary_hover);
        let query = self.search.read(cx).value().to_string();
        let results = symbols::search(&query, self.category, symbols::RESULT_LIMIT);

        let summary: SharedString = match (results.len(), query.trim().is_empty()) {
            (0, _) => t::aurora::icons_none().into(),
            (count, true) if count >= symbols::RESULT_LIMIT => t::aurora::icons_suggested().into(),
            (count, false) if count >= symbols::RESULT_LIMIT => t::aurora::icons_first(&count.to_string()).into(),
            (count, _) => t::aurora::icons_count(&count.to_string()).into(),
        };

        let mut categories = h_flex().flex_wrap().gap(SPACE_1);
        let all = components::tab("icon-category-all", t::aurora::all_categories(), self.category.is_none(), cx)
            .on_click(cx.listener(|this, _, _, cx| {
                this.category = None;
                cx.notify();
            }));
        categories = categories.child(all);
        for (index, name) in symbols::CATEGORIES.iter().enumerate() {
            let label: SharedString = name.replace('&', " & ").into();
            categories = categories.child(
                components::tab(("icon-category", index), label, self.category == Some(index), cx).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.category = Some(index);
                        cx.notify();
                    }),
                ),
            );
        }

        let cells = results.into_iter().enumerate().map(|(index, symbol)| {
            let name = symbol.name;
            let selected = self.selected.clone();
            let label: SharedString = symbols::label(name).into();
            div()
                .id(("symbol", index))
                .size(CONTROL_LG)
                .p(SPACE_2)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(label.clone()).build(window, cx))
                .child(symbols::icon(Some(name), foreground))
                .on_click(move |_, window, cx| {
                    let icon = EmbeddedOrRaw::Embedded(format!("{}{name}", crate::ui::SYMBOL_ICON_PREFIX).into());
                    Self::choose(&selected, Some(icon), window, cx);
                })
        });

        let selected = self.selected.clone();
        v_flex()
            .w_full()
            .gap(SPACE_3)
            .child(Input::new(&self.search).prefix(PandoraIcon::Search))
            .child(components::well(cx).p(SPACE_1).child(categories))
            .child(div().text_sm().text_color(muted).child(summary))
            .child(
                div()
                    .id("symbol-grid")
                    .h(rems(22.0))
                    .opacity(crate::aurora_ui::motion::reveal(&self.category, window, cx))
                    .child(div().grid().grid_cols(GRID_COLUMNS).gap(SPACE_1).children(cells))
                    .overflow_y_scrollbar(),
            )
            .child(
                h_flex()
                    .gap(SPACE_2)
                    .child(
                        Button::new("custom_icon")
                            .label(t::common::custom_icon())
                            .icon(PandoraIcon::File)
                            .on_click(cx.listener(|this, _, window, cx| this.pick_custom_image(window, cx))),
                    )
                    .child(
                        Button::new("default_icon")
                            .ghost()
                            .small()
                            .label(t::aurora::default_icon())
                            .on_click(move |_, window, cx| Self::choose(&selected, None, window, cx)),
                    ),
            )
    }
}
