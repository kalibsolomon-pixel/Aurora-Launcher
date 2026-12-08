//! Aurora Client's gem-facet bevel. The painter lives in Aurora's gpui-component (`gpui_component::bevel`), so
//! library controls and Aurora screens share one implementation.

pub use gpui_component::bevel::{
    Bevel, Glaze, drop_shadow, overlay, overlay_glazed, paint, paint_glaze, raised_face, wrap, wrap_glazed,
};
