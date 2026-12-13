pub mod clipped_element;
pub mod content_list;
pub mod error_alert;
pub mod generic_title_bar;
pub mod horizontal_sections;
pub mod instance_dropdown;
pub mod instance_list;
pub mod main_title_bar;
pub mod menu;
pub mod named_dropdown;
pub mod page_path;
pub mod player_model;
pub mod player_model_widget;
pub mod path_label;
pub mod progress_bar;
pub mod quick_play;
pub mod readonly_text_field;
pub mod reorderable;
pub mod resize_panel;
pub mod responsive_grid;
pub mod search_helper;
mod server_connection;
pub mod shrinking_text;

pub fn create_styled_text(text: &schema::text_component::FlatTextComponent) -> gpui::StyledText {
    gpui::StyledText::new(&text.content)
        .with_highlights(text.runs.iter().map(|run| {
            (
                run.range.clone(),
                gpui::HighlightStyle {
                    // Descriptions sit in the row's secondary text color; Minecraft color codes would make one pack's
                    // line look like a state the others lack. Bold and italic still carry over.
                    color: None,
                    font_weight: run.style.bold.map(|bold| {
                        if bold {
                            gpui::FontWeight::BOLD
                        } else {
                            gpui::FontWeight::NORMAL
                        }
                    }),
                    font_style: run.style.italic.map(|italic| {
                        if italic {
                            gpui::FontStyle::Normal
                        } else {
                            gpui::FontStyle::Italic
                        }
                    }),
                    background_color: None,
                    underline: run.style.underlined.map(|underline| {
                        if underline {
                            gpui::UnderlineStyle::default()
                        } else {
                            gpui::UnderlineStyle { thickness: gpui::px(1.0), ..Default::default() }
                        }
                    }),
                    strikethrough: run.style.strikethrough.map(|strikethrough| {
                        if strikethrough {
                            gpui::StrikethroughStyle::default()
                        } else {
                            gpui::StrikethroughStyle { thickness: gpui::px(1.0), ..Default::default() }
                        }
                    }),
                    fade_out: None,
                }
            )
        }))
}
