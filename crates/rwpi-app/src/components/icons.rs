//! Share background icon loads across views and display scales.
use std::{future::Future, sync::Arc};

use gpui::{
    div, img, prelude::*, px, rgb, svg, AnyElement, App, Asset, Div, Image, ImageFormat,
    RenderImage, Window,
};
use rwpi_data::collectors::icon::IconSource;

use crate::{assets, theme};

struct IconAsset;

impl Asset for IconAsset {
    type Source = (IconSource, u16);
    type Output = Option<Arc<Image>>;

    fn load(
        (source, pixels): Self::Source,
        _: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        // The background future must not capture the UI's &mut App.
        async fn extract(source: IconSource, pixels: u16) -> Option<Arc<Image>> {
            source
                .bitmap(pixels)
                .map(|bmp| Arc::new(Image::from_bytes(ImageFormat::Bmp, bmp)))
        }
        extract(source, pixels)
    }
}

pub fn icon_pixels(side: f32, scale: f32) -> u16 {
    (side * scale).round().clamp(1., 256.) as u16
}

pub fn load(
    sources: impl IntoIterator<Item = IconSource>,
    side: f32,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    let pixels = icon_pixels(side, window.scale_factor());
    for source in sources {
        // Wait for a definite miss before requesting a fallback. Keep the
        // placeholder until both extraction and GPUI decoding are complete.
        if let Some(image) = window.use_asset::<IconAsset>(&(source, pixels), cx)? {
            return image.use_render_image(window, cx);
        }
    }
    None
}

const FILE_SIDE: f32 = 22.;
const FILE_GAP: f32 = 6.;
pub const FILE_LEADING_WIDTH: f32 = FILE_SIDE + FILE_GAP;

#[derive(IntoElement)]
struct FileIcon(String);

impl RenderOnce for FileIcon {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let image = load(IconSource::for_file(&self.0), FILE_SIDE, window, cx);
        div().size(px(FILE_SIDE)).flex_none().child(match image {
            Some(image) => img(image).size_full().into_any_element(),
            None => svg()
                .path(assets::FILE_ICON)
                .size_full()
                .text_color(rgb(theme::text_muted()))
                .into_any_element(),
        })
    }
}

pub fn file_cell(path: &str, label: AnyElement) -> Div {
    div()
        .size_full()
        .min_w(px(0.))
        .px_2()
        .flex()
        .items_center()
        .gap(px(FILE_GAP))
        .child(FileIcon(path.to_owned()))
        .child(div().min_w(px(0.)).truncate().child(label))
}
