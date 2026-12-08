use std::sync::Arc;

use gpui::{App, AppContext, AvailableSpace, Bounds, Element, Entity, IntoElement, RenderImage, Size, Style, Task, px, size};
use schema::{minecraft_profile::SkinVariant, unique_bytes::UniqueBytes};

use crate::interface_config::InterfaceConfig;

pub const DEFAULT_YAW: f64 = 22.5;
pub const DEFAULT_PITCH: f64 = 10.5;
pub const DEFAULT_ANIMATION: f64 = 1.0/16.0;

struct RenderedPlayerModel {
    image: Arc<RenderImage>,
    skin: UniqueBytes,
    cape: Option<UniqueBytes>,
    variant: SkinVariant,
    yaw: f64,
    pitch: f64,
    animation: f64,
    zoom: f64,
    width: u32,
    height: u32,
}

pub struct PlayerModelState {
    pub skin: UniqueBytes,
    pub cape: Option<UniqueBytes>,
    pub variant: SkinVariant,
    pub yaw: f64,
    pub pitch: f64,
    pub animation: f64,
    decoded_skin: Option<(UniqueBytes, Arc<image::RgbaImage>)>,
    decoded_cape: Option<(UniqueBytes, Arc<image::RgbaImage>)>,
    rendered: Option<RenderedPlayerModel>,
    render_task: Option<Task<()>>,
}

impl PlayerModelState {
    pub fn new(cx: &mut App, skin: UniqueBytes, variant: SkinVariant) -> Entity<Self> {
        let entity = cx.new(|_| Self {
            skin,
            cape: None,
            variant,
            yaw: DEFAULT_YAW,
            pitch: DEFAULT_PITCH,
            animation: DEFAULT_ANIMATION,
            decoded_skin: None,
            decoded_cape: None,
            rendered: None,
            render_task: None,
        });
        cx.observe_release(&entity, |entity, cx| {
            if let Some(rendered) = entity.rendered.take() {
                cx.drop_image(rendered.image, None);
            }
        }).detach();
        entity
    }

    pub fn needs_rerender(&self, width: u32, height: u32, zoom: f64) -> bool {
        let Some(rendered) = &self.rendered else {
            return true;
        };
        return rendered.width != width || rendered.height != height || rendered.yaw != self.yaw
            || rendered.pitch != self.pitch || rendered.animation != self.animation
            || rendered.variant != self.variant || rendered.skin != self.skin || rendered.cape != self.cape
            || rendered.zoom != zoom;
    }
}

pub struct PlayerModel {
    state: Entity<PlayerModelState>,
}

impl PlayerModel {
    pub fn new(state: &Entity<PlayerModelState>) -> Self {
        Self {
            state: state.clone(),
        }
    }
}

impl IntoElement for PlayerModel {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for PlayerModel {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _global_id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut gpui::Window,
        _cx: &mut gpui::App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        // Free to shrink, so controls laid out below the model keep their room.
        let mut style = Style::default();
        style.flex_grow = 1.0;
        style.flex_shrink = 1.0;
        style.min_size.height = px(0.0).into();
        let layout_id = window.request_measured_layout(style, move |known, available_space, _window, _cx| {
            let height = if let Some(height) = known.height {
                height
            } else {
                match available_space.height {
                    AvailableSpace::Definite(pixels) => pixels,
                    AvailableSpace::MinContent => px(0.0),
                    AvailableSpace::MaxContent => px(1000.0),
                }
            };

            let width = px(height.as_f32() * crate::skin_renderer::ASPECT_RATIO as f32);

            size(width, height)
        });

        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _global_id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: gpui::Bounds<gpui::Pixels>,
        _element_size: &mut Self::RequestLayoutState,
        _window: &mut gpui::Window,
        _cx: &mut gpui::App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _global_id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<gpui::Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) {
        let element_height = bounds.size.height.as_f32().round();
        let element_width = (element_height as f32 * crate::skin_renderer::ASPECT_RATIO as f32).round();
        let window_scale = window.scale_factor();
        // Cap raster resolution at 512px tall (pixel art looks crisp while cutting CPU & RAM 4-10x on HiDPI).
        let raw_height = (element_height * window_scale).round().max(1.0);
        let image_height = (raw_height.min(512.0)) as u32;
        let image_width = ((image_height as f64 * crate::skin_renderer::ASPECT_RATIO).round().max(1.0)) as u32;
        let zoom = InterfaceConfig::get(cx).player_model_zoom.clamp(50, 400) as f64 / 100.0;
        self.state.update(cx, |state, cx| {
            if state.render_task.is_none() && state.needs_rerender(image_width, image_height, zoom) {
                let skin = state.skin.clone();
                let cape = state.cape.clone();
                let yaw = state.yaw;
                let pitch = state.pitch;
                let animation = state.animation;
                let variant = state.variant;

                let cached_skin = state
                    .decoded_skin
                    .as_ref()
                    .and_then(|(bytes, img)| (*bytes == skin).then(|| Arc::clone(img)));
                let cached_cape = cape.as_ref().and_then(|cape_bytes| {
                    state
                        .decoded_cape
                        .as_ref()
                        .and_then(|(bytes, img)| (*bytes == *cape_bytes).then(|| Arc::clone(img)))
                });

                let (send, recv) = tokio::sync::oneshot::channel();

                cx.background_executor().spawn({
                    let skin = skin.clone();
                    let cape = cape.clone();
                    async move {
                        let decoded_skin = cached_skin.or_else(|| crate::skin_renderer::decode_png_rgba(&skin).map(Arc::new));
                        let decoded_cape = if cape.is_some() {
                            cached_cape.or_else(|| cape.as_deref().and_then(crate::skin_renderer::decode_png_rgba).map(Arc::new))
                        } else {
                            None
                        };
                        let rendered = decoded_skin.as_ref().and_then(|skin_img| {
                            crate::skin_renderer::render_skin_3d_decoded(
                                skin_img,
                                decoded_cape.as_deref(),
                                variant,
                                image_width,
                                image_height,
                                yaw,
                                pitch,
                                animation,
                                0.0,
                                zoom,
                                true,
                            )
                        });
                        let _ = send.send((rendered, decoded_skin, decoded_cape));
                    }
                }).detach();

                state.render_task = Some(cx.spawn(async move |state, cx| {
                    let Ok((Some(data), decoded_skin, decoded_cape)) = recv.await else {
                        _ = state.update(cx, |state, _| {
                            state.render_task = None;
                        });
                        return;
                    };

                    _ = state.update(cx, |state, cx| {
                        if let Some(decoded_skin) = decoded_skin {
                            state.decoded_skin = Some((skin.clone(), decoded_skin));
                        }
                        if let (Some(cape_bytes), Some(decoded_cape)) = (&cape, decoded_cape) {
                            state.decoded_cape = Some((cape_bytes.clone(), decoded_cape));
                        }

                        let render_image = Arc::new(RenderImage::new([image::Frame::new(data)]));

                        if let Some(rendered) = state.rendered.take() {
                            cx.drop_image(rendered.image, None);
                        }
                        state.rendered = Some(RenderedPlayerModel {
                            image: render_image,
                            skin,
                            cape,
                            variant,
                            yaw,
                            pitch,
                            animation,
                            zoom,
                            width: image_width,
                            height: image_height,
                        });
                        state.render_task = None;
                        cx.notify();
                    });
                }));
            }

            if let Some(rendered) = &state.rendered {
                let image_bounds = Bounds {
                    origin: bounds.origin,
                    size: Size::new(px(element_width), px(element_height)),
                };
                _ = window.paint_image(
                    image_bounds,
                    image_bounds,
                    Default::default(),
                    rendered.image.clone(),
                    0,
                    false,
                );
            }
        });
    }
}
