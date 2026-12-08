use gpui_component::{Icon, IconNamed};
use gpui::*;

gpui_component::icon_named!(PandoraIcon, "../../assets/icons");

impl RenderOnce for PandoraIcon {
    fn render(self, _: &mut Window, _cx: &mut App) -> impl IntoElement {
        Icon::new(self)
    }
}

impl PandoraIcon {
    /// The favorite star: filled in the theme's highlight color when on, an outline in the surrounding text color
    /// when off.
    pub fn favourite(on: bool, cx: &App) -> Icon {
        if on {
            Icon::new(Self::StarFilled).text_color(gpui_component::ActiveTheme::theme(cx).primary)
        } else {
            Icon::new(Self::Star)
        }
    }

    pub fn pause_play(pause: bool) -> Self {
        if pause {
            Self::Pause
        } else {
            Self::Play
        }
    }
}
