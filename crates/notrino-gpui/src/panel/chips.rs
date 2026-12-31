//! The chips under the editor, as the Slint app draws them (`compose.slint`). The screenshot's: the thumbnail in a
//! hairline at the left, ↻ (Retake) and × (Remove screenshot) at the right; the card is `CHIP_H` taller while it shows.
//! Under it, one row per attached picture: its glyph, its name and × (Remove picture), `PICTURE_H` each.
use std::io::Cursor;
use std::sync::Arc;

use base64::Engine;
use gpui::{div, img, prelude::*, px, svg, Context, ElementId, ObjectFit, RenderImage, Role, SharedString, Stateful};
use gpui::{Div, ImageSource};
use image::codecs::png::PngDecoder;
use image::{ColorType, ImageDecoder};
use notrino_app::capture::fit_thumb;
use notrino_app::pixels::{Pixels, VecPixels};
use notrino_app::service::ShotDto;
use notrino_app::theme::tokens::Tokens;

use super::footer::{tip_view, PICTURE};
use super::view::PanelView;
use crate::theme::{color, ThemeGlobal, RADIUS_PX};
use crate::Named;

/// The chip's height (the Slint app's `chip-h`).
pub const CHIP_H: i32 = 70;

/// A picture chip's height (the Slint app's `picture-chip-h`).
pub const PICTURE_H: i32 = 24;

/// A screenshot's thumbnail (its PNG data URL) as the image GPUI draws: decoded once, RGBA to GPUI's BGRA in place.
/// None when it isn't a PNG data URL.
pub fn thumb(shot: &ShotDto) -> Option<Arc<RenderImage>> {
    let b64 = shot.thumb.strip_prefix("data:image/png;base64,")?;
    let png = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let pixels = rgba(&png)?;
    let (w, h) = (pixels.width(), pixels.height());
    let mut bytes = pixels.into_vec();
    // GPUI's own decoder swaps them the same way, and premultiplies nothing.
    for p in bytes.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    let frame = image::Frame::new(image::RgbaImage::from_raw(w, h, bytes)?);
    Some(Arc::new(RenderImage::new([frame])))
}

/// The PNG's pixels: straight into the buffer when it holds 8-bit RGBA, as every thumbnail does
/// (`notrino_core::image`); else converted.
fn rgba(png: &[u8]) -> Option<VecPixels> {
    let dec = PngDecoder::new(Cursor::new(png)).ok()?;
    let (w, h) = dec.dimensions();
    if dec.color_type() != ColorType::Rgba8 {
        let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.into_rgba8();
        return Some(VecPixels::clone_from_slice(img.as_raw(), w, h));
    }
    let mut pixels = VecPixels::new(w, h);
    dec.read_image(pixels.make_mut_bytes()).ok()?;
    Some(pixels)
}

/// The chip, while compose holds a screenshot: its thumbnail fitted in the Slint app's 160 x 64 box (`fit_thumb`), and
/// its buttons, each in the middle of the chip's height. ↻ takes another (`ComposeCtl::retake`); × takes it off, as 📷
/// does (`ComposeCtl::toggle_shot`).
pub fn shot_chip(view: &PanelView, cx: &mut Context<PanelView>) -> impl IntoElement {
    let theme = cx.global::<ThemeGlobal>();
    let k = theme.tokens.see_through(theme.card_alpha);
    let picture = view.thumb_image().map(|image| {
        let size = image.size(0);
        let (w, h) = fit_thumb(size.width.0.max(0) as u32, size.height.0.max(0) as u32);
        div()
            .id("shot")
            .role(Role::Image)
            .named("Screenshot")
            .flex_none()
            .w(px(w + 2.))
            .h(px(h + 2.))
            .rounded(px(4.))
            .border_1()
            .border_color(color(k.hairline))
            .overflow_hidden()
            // Rounded itself: GPUI clips to a rectangle, and its corners would show past the hairline's.
            .child(img(ImageSource::Render(image)).w(px(w)).h(px(h)).rounded(px(3.)).object_fit(ObjectFit::Fill))
    });
    let buttons = div()
        .flex_none()
        .h_full()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(
            chip_button("retake", "Retake", "↻", &k)
                .named("Retake")
                .on_click(cx.listener(|v, _, _, _| v.ctl().retake())),
        )
        .child(
            chip_button("remove-shot", "Remove screenshot", "×", &k)
                .named("Remove screenshot")
                .on_click(cx.listener(|v, _, _, _| v.ctl().toggle_shot())),
        );
    div()
        .flex_none()
        .h(px(CHIP_H as f32))
        .pt(px(4.))
        .px(px(4.))
        .flex()
        .gap(px(6.))
        .children(picture)
        .child(div().flex_1())
        .child(buttons)
}

/// The picture chips, one row each in the order attached: the glyph, the name, cut with "…" when it doesn't fit (read
/// as "Picture <name>"), and × ("Remove picture <name>"), which removes picture `i` (`ComposeCtl::remove_picture`).
/// Names repeat, so each is told apart by its place (`Named::named_at`).
pub fn picture_chips(view: &PanelView, cx: &mut Context<PanelView>) -> impl IntoElement {
    let theme = cx.global::<ThemeGlobal>();
    let k = theme.tokens.see_through(theme.card_alpha);
    let names: Vec<String> = view.ctl().compose().pictures.iter().map(|p| p.name()).collect();
    let row = |(i, name): (usize, String)| {
        let label = div()
            .id(("picture", i))
            .role(Role::Label)
            .named_at(format!("Picture {name}"), i)
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(px(12.))
            .text_color(color(k.fg))
            .child(name.clone());
        let remove = chip_button(("remove-picture", i), "Remove picture", "×", &k)
            .named_at(format!("Remove picture {name}"), i)
            .on_click(cx.listener(move |v, _, _, _| v.ctl().remove_picture(i)));
        div()
            .flex_none()
            .h(px(PICTURE_H as f32))
            .px(px(4.))
            .flex()
            .items_center()
            .gap(px(6.))
            .child(svg().data(PICTURE).flex_none().size(px(16.)).text_color(color(k.fg)))
            .child(label)
            .child(remove)
    };
    div().flex_none().flex().flex_col().children(names.into_iter().enumerate().map(row))
}

/// A chip's button as the Slint app's `Btn` with `fsize: 12px; padx: 7px; pady: 1px`, with its tip. Its name is the
/// caller's.
fn chip_button(id: impl Into<ElementId>, tip: &'static str, text: &'static str, k: &Tokens) -> Stateful<Div> {
    let tip = SharedString::from(tip);
    div()
        .id(id)
        .role(Role::Button)
        .px(px(7.))
        .py(px(1.))
        .rounded(px(RADIUS_PX))
        .text_size(px(12.))
        .text_color(color(k.fg))
        .hover(|s| s.bg(color(k.hover)))
        .tooltip(move |_, cx| tip_view(tip.clone(), cx))
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notrino_core::image::{encode_png, Frame};

    #[test]
    fn rgba_becomes_the_image_gpui_draws() {
        let png = encode_png(&Frame { width: 2, height: 1, rgba: vec![255, 0, 0, 255, 0, 0, 255, 255].into() }).unwrap();
        let url = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(&png[..]));
        let image = thumb(&ShotDto { thumb: url, captured: String::new() }).expect("an image");
        assert_eq!(image.as_bytes(0).map(|b| &b[..4]), Some(&[0, 0, 255, 255][..]), "BGRA");
        let size = image.size(0);
        assert_eq!((size.width.0, size.height.0), (2, 1));
        assert!(thumb(&ShotDto { thumb: "data:image/png;base64,???".into(), captured: String::new() }).is_none());
    }
}
