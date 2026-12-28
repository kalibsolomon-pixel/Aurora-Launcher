//! Release summaries are independent of update eligibility and manual update settings.
use aurora::news::{ProductNews, ReleaseNote};
use bridge::{handle::BackendHandle, message::MessageToBackend};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    spinner::Spinner,
    v_flex,
};

use crate::{
    aurora_ui::{components, tokens::*},
    entity::DataEntities,
    icon::PandoraIcon,
    pages::page::Page,
};

pub struct WhatsNewPage {
    backend: BackendHandle,
    news: Vec<ProductNews>,
    expanded: Vec<bool>,
    loading: bool,
    task: Task<()>,
}

impl WhatsNewPage {
    pub fn new(data: &DataEntities, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            backend: data.backend_handle.clone(),
            news: Vec::new(),
            expanded: Vec::new(),
            loading: false,
            task: Task::ready(()),
        };
        page.refresh(cx, false);
        page
    }

    fn refresh(&mut self, cx: &mut Context<Self>, refresh: bool) {
        if self.loading {
            return;
        }
        self.loading = true;
        cx.notify();
        let (channel, rx) = tokio::sync::oneshot::channel();
        self.backend.send(MessageToBackend::ReleaseNotes { channel, refresh });
        self.task = cx.spawn(async move |this, cx| {
            let news = rx.await.unwrap_or_default();
            _ = this.update(cx, |page, cx| {
                page.loading = false;
                page.expanded.resize(news.len(), false);
                page.news = news;
                cx.notify();
            });
        });
    }

    fn release(note: &ReleaseNote, cx: &App) -> Div {
        let date = chrono::DateTime::parse_from_rfc3339(&note.published_at)
            .map(|date| date.format("%b %-d, %Y").to_string())
            .unwrap_or_default();
        let url = note.url.clone();
        let mut body = v_flex().gap(SPACE_2).child(
            h_flex()
                .gap(SPACE_2)
                .child(components::chip(format!("v{}", note.version), false, cx))
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(date))
                .child(div().flex_1())
                .child(
                    Button::new(SharedString::from(url.clone()))
                        .ghost()
                        .small()
                        .icon(PandoraIcon::ExternalLink)
                        .tooltip(t::aurora::news_full())
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                ),
        );
        for line in &note.bullets {
            body = body.child(
                h_flex()
                    .items_start()
                    .gap(SPACE_2)
                    .text_sm()
                    .child(div().text_color(cx.theme().muted_foreground).child("•"))
                    .child(div().min_w_0().flex_1().child(line.clone())),
            );
        }
        if note.bullets.is_empty() {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t::aurora::news_no_summary()),
            );
        }
        body
    }
}

impl Page for WhatsNewPage {
    fn controls(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }

    fn scrollable(&self, _: &App) -> bool {
        true
    }
}

impl Render for WhatsNewPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut page = v_flex().w_full().p(SPACE_3).gap(SPACE_3).child(
            h_flex()
                .justify_between()
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(t::aurora::whats_new()))
                .child(
                    Button::new("refresh-notes")
                        .ghost()
                        .small()
                        .icon(PandoraIcon::RefreshCcw)
                        .tooltip(t::aurora::news_refresh())
                        .disabled(self.loading)
                        .on_click(cx.listener(|page, _, _, cx| page.refresh(cx, true))),
                ),
        );
        if self.loading {
            page = page.child(
                h_flex()
                    .gap(SPACE_2)
                    .text_sm()
                    .text_color(muted)
                    .child(Spinner::new().small())
                    .child(t::aurora::news_loading()),
            );
        } else if self.news.is_empty() {
            page = page.child(div().text_sm().text_color(muted).child(t::aurora::news_unavailable()));
        }
        for (i, product) in self.news.iter().enumerate() {
            let mut card = components::card(cx)
                .flex()
                .flex_col()
                .gap(SPACE_3)
                .child(components::card_title(product.name, cx));
            let notes = product.releases.as_deref().unwrap_or_default();
            if let Some((latest, earlier)) = notes.split_first() {
                card = card.child(Self::release(latest, cx));
                if !earlier.is_empty() {
                    let expanded = self.expanded[i];
                    card = card.child(
                        h_flex().child(
                            Button::new(("earlier", i))
                                .ghost()
                                .small()
                                .icon(if expanded {
                                    PandoraIcon::ChevronDown
                                } else {
                                    PandoraIcon::ChevronRight
                                })
                                .label(t::aurora::news_earlier())
                                .on_click(cx.listener(move |page, _, _, cx| {
                                    page.expanded[i] = !expanded;
                                    cx.notify();
                                })),
                        ),
                    );
                    if expanded {
                        for note in earlier {
                            card = card.child(components::groove()).child(Self::release(note, cx));
                        }
                    }
                }
            } else {
                let message = if product.releases.is_none() {
                    t::aurora::news_unavailable()
                } else {
                    t::aurora::news_empty()
                };
                card = card.child(div().text_sm().text_color(muted).child(message));
            }
            page = page.child(card);
        }
        page
    }
}
