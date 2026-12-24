//! The picture the composer is about to send, shown above the field.
//!
//! A marker — `[Image #3]` — says a picture is attached, not which one. The
//! one the caret touches is drawn small, in a panel hanging off the field's top
//! right corner, on a terminal that can draw images: a picture just pasted is
//! shown, typing on past it (a space) puts the panel away, and deleting back to
//! a marker or moving the caret onto one shows that one again. One at a time:
//! the panel is a glance, not a gallery.
//!
//! The thumbnail is made once per picture, not once per frame: decoding a
//! screenshot takes milliseconds and a frame is composed on every keystroke.

use std::sync::Arc;

use atomcode_kernel::message::ImageContent;
use base64::Engine as _;

/// The longest edge of a thumbnail, in pixels. The panel is at most
/// [`MAX_COLS`] cells wide, about 320 pixels on a common terminal; more than
/// that only makes the escape sequence longer. And it is sent more than once:
/// the panel covers the conversation's last rows, and while a reply streams in
/// under it every changed row repaints the picture (an iTerm2 image is erased
/// by the text written over its cells).
const THUMBNAIL_EDGE: u32 = 320;
/// The most cells the picture itself may take.
pub(crate) const MAX_COLS: u16 = 32;
pub(crate) const MAX_ROWS: u16 = 10;

/// A picture made small enough to draw on every repaint.
#[derive(Clone, Debug)]
pub(crate) struct Thumbnail {
    pub png: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
}

/// The `[Image #N]` the caret touches, whose picture is known: the one ending
/// at `caret`, else the one starting there; `None` with the caret anywhere
/// else. The caret never rests inside a marker
/// (`attach::snap_caret_out_of_marker`).
pub(crate) fn marker_at_caret(
    text: &str,
    caret: usize,
    attachments: &crate::attach::Attachments,
) -> Option<(usize, Arc<ImageContent>)> {
    let hits = crate::attach::marker_hits(text);
    let touching = |at: fn(&std::ops::Range<usize>) -> usize| {
        hits.iter()
            .find(|(span, _)| at(span) == caret)
            .and_then(|(_, n)| attachments.image_shared(*n).map(|image| (*n, image)))
    };
    touching(|span| span.end).or_else(|| touching(|span| span.start))
}

/// `image` as a small PNG, or `None` for bytes this build cannot decode.
pub(crate) fn thumbnail(image: &ImageContent) -> Option<Thumbnail> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(image.data.as_bytes())
        .ok()?;
    let decoded = image::load_from_memory(&raw).ok()?;
    let small = if decoded.width() > THUMBNAIL_EDGE || decoded.height() > THUMBNAIL_EDGE {
        decoded.thumbnail(THUMBNAIL_EDGE, THUMBNAIL_EDGE)
    } else {
        decoded
    };
    let mut png = Vec::new();
    small
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(Thumbnail {
        png: png.into(),
        width: small.width(),
        height: small.height(),
    })
}

/// How many columns and rows a `width` × `height` picture takes, at most
/// `max_cols` × `max_rows`, keeping its shape.
///
/// kitty stretches a picture over exactly the cells it is given, so the cells
/// have to have the picture's shape. A cell is about twice as tall as it is
/// wide; that is the assumption, and a terminal with squarer cells shows the
/// picture a little squashed rather than cropped.
pub(crate) fn cells(width: u32, height: u32, max_cols: u16, max_rows: u16) -> Option<(u16, u16)> {
    if width == 0 || height == 0 || max_cols == 0 || max_rows == 0 {
        return None;
    }
    let rows_per_col = f64::from(height) / f64::from(width) / 2.0;
    let mut cols = f64::from(max_cols);
    let mut rows = cols * rows_per_col;
    if rows > f64::from(max_rows) {
        rows = f64::from(max_rows);
        cols = rows / rows_per_col;
    }
    let cols = (cols.round() as u16).clamp(1, max_cols);
    let rows = (rows.round() as u16).clamp(1, max_rows);
    Some((cols, rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> ImageContent {
        let picture = image::RgbImage::from_pixel(width, height, image::Rgb([200, 40, 40]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgb8(picture)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        ImageContent {
            media_type: "image/png".into(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    #[test]
    fn a_large_picture_is_made_small_and_keeps_its_shape() {
        let thumb = thumbnail(&png(1600, 800)).expect("a PNG decodes");
        assert_eq!((thumb.width, thumb.height), (320, 160));
        assert!(thumb.png.starts_with(b"\x89PNG"), "drawn as PNG for kitty");
    }

    #[test]
    fn bytes_that_are_not_a_picture_have_no_thumbnail() {
        let broken = ImageContent {
            media_type: "image/png".into(),
            data: base64::engine::general_purpose::STANDARD.encode(b"not a picture"),
        };
        assert!(thumbnail(&broken).is_none());
    }

    #[test]
    fn the_cells_keep_the_pictures_shape() {
        // A 2:1 landscape on cells twice as tall as wide: as many rows as a
        // quarter of the columns.
        assert_eq!(cells(1600, 800, 32, 10), Some((32, 8)));
        // A tall one runs into the row limit first, and narrows to keep shape.
        assert_eq!(cells(800, 1600, 32, 10), Some((10, 10)));
        // Never nothing, never more than allowed.
        assert_eq!(cells(10_000, 1, 32, 10), Some((32, 1)));
        assert_eq!(cells(0, 10, 32, 10), None);
    }

    #[test]
    fn the_picture_shown_is_the_one_the_caret_touches() {
        let mut attachments = crate::attach::Attachments::new();
        let first = attachments.add(png(4, 4));
        let second = attachments.add(png(8, 8));
        let text = format!("{first} compare with {second}");
        let shown = |caret| marker_at_caret(&text, caret, &attachments).map(|(n, _)| n);
        // Just pasted, at the end: that one.
        assert_eq!(shown(text.len()), Some(2));
        // The caret moved back to just after the first marker, or just before
        // either one.
        assert_eq!(shown(first.len()), Some(1));
        assert_eq!(shown(text.len() - second.len()), Some(2));
        assert_eq!(shown(0), Some(1));
        // Typed on past a marker: nothing.
        assert_eq!(shown(first.len() + 1), None);
        let typed_on = format!("{text} ");
        assert!(marker_at_caret(&typed_on, typed_on.len(), &attachments).is_none());
        assert!(marker_at_caret("no pictures", 0, &attachments).is_none());
    }

    #[test]
    fn between_two_markers_the_one_before_the_caret_wins() {
        let mut attachments = crate::attach::Attachments::new();
        let first = attachments.add(png(4, 4));
        let second = attachments.add(png(8, 8));
        let text = format!("{first}{second}");
        assert_eq!(
            marker_at_caret(&text, first.len(), &attachments).unwrap().0,
            1
        );
    }

    #[test]
    fn a_marker_whose_picture_is_gone_is_not_shown() {
        let attachments = crate::attach::Attachments::new();
        assert!(marker_at_caret("[Image #9]", 10, &attachments).is_none());
    }
}
