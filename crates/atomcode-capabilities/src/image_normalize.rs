//! Downscale + re-encode oversized user images before they enter the conversation.
//!
//! A large pasted/read screenshot is kept in the message history and re-sent on EVERY
//! turn (vision models don't get the VL-caption-and-strip treatment). On a strict or
//! size-limited gateway that manifested as a repeating "网络连接失败" / connection reset
//! that no re-login / restart / compaction could clear — the huge image poisoned the
//! session. Every comparable agent (opencode/codex/oh-my-pi) caps the longest edge and
//! targets a modest byte budget before sending; atomcode was the outlier that shipped
//! the raw bytes.
//!
//! Cap the longest edge at 1568px — Anthropic downscales images to 1568px internally
//! before vision processing, so this loses no detail the model would have used — and
//! target 512 KiB before base64 encoding. Prefer the original
//! quality (PNG, lossless — best for text/screenshots) and only step down to JPEG when
//! the budget demands it. NEVER panics or drops the image: any decode/encode failure
//! returns the input untouched (fail-open — a slightly-large image beats losing it).
//!
//! Note: an oversized *animated* GIF/WebP is flattened to its first frame on re-encode.
//! That's acceptable — a vision model only sees one frame anyway.

use base64::Engine;
use image::codecs::png::CompressionType;
use image::{ImageDecoder, ImageEncoder};

/// Longest-edge cap in pixels. Matches Anthropic's internal vision downscale target;
/// other agents use 1568–2048. Resizing to this is lossless for the model.
const MAX_EDGE: u32 = 1568;

/// Re-encode target for the RAW (pre-base64) bytes. base64 inflates ~33%, so the
/// on-wire payload stays ~0.7 MB. Images already under this are left untouched.
///
/// Was 1.5 MB (~2 MB on the wire). An image a tool read rides every later
/// request, so ten frames read one by one put a request past a gateway's 20 MB
/// body limit (`HTTP 413`). oh-my-pi's resizer aims at 500 KiB; at this size the
/// request budget (`atomcode-harness`'s `image-budget` row) holds three times as
/// many. A 1568-px screenshot of text still fits as PNG or a high-quality JPEG.
const TARGET_BYTES: usize = 512 * 1024;

/// Absolute pixel-count guard against decompression bombs: refuse to process an image
/// whose declared dimensions exceed this (checked from the header BEFORE decoding, so
/// we never allocate the monster in the first place).
const MAX_PIXELS: u64 = 50_000_000; // 50 MP

/// Hard per-edge ceiling handed to the decoder's `Limits` (rejects at the header before
/// pixel allocation) — a second guard alongside `MAX_PIXELS`.
const MAX_EDGE_DECODE: u32 = 20_000;

/// Decode allocation ceiling handed to the decoder's `Limits`. 50 MP × 4 bytes (RGBA) is
/// ~200 MB; leave headroom. A stream that would allocate past this fails as `Err`.
const MAX_DECODE_ALLOC: u64 = 300 * 1024 * 1024;

/// Normalize one base64 image. Returns `(media_type, base64)` — resized/re-encoded when
/// oversized, otherwise the input verbatim.
pub fn normalize_image_base64(media_type: &str, data_b64: &str) -> (String, String) {
    let engine = base64::engine::general_purpose::STANDARD;
    let Ok(raw) = engine.decode(data_b64.as_bytes()) else {
        return (media_type.to_string(), data_b64.to_string());
    };
    match normalize_image_raw(&raw) {
        Some((mt, out)) => (mt, engine.encode(out)),
        None => (media_type.to_string(), data_b64.to_string()),
    }
}

/// An image ready to hand to a model: `(media_type, bytes)` — the type named by the
/// bytes, not by a file extension, and shrunk the way [`normalize_image_raw`] shrinks
/// it — or `Err` with why it cannot be sent.
///
/// Unlike [`normalize_image_raw`] this does NOT fail open. An image that will not
/// decode here is refused by the provider too (`unsupported image`), and a picture
/// in the history is sent on every request after it, so passing it along broke the
/// session for good. The whole image is decoded, under the same limits: a file cut
/// short keeps a valid header, and only the pixels show it is broken.
pub fn sendable_image(raw: &[u8]) -> Result<(String, Vec<u8>), &'static str> {
    // A shrunk image was decoded whole to be shrunk; only one left as it is
    // still has to be decoded to show it is sound.
    if let Some(shrunk) = normalize_image_raw(raw) {
        return Ok(shrunk);
    }
    Ok((check_image(raw)?.0.to_string(), raw.to_vec()))
}

/// The most raw bytes a picture that could not be shrunk may have: what the strictest
/// provider takes for one.
pub const MAX_UNSHRUNK_BYTES: usize = 5 * 1024 * 1024;

/// The most base64 one message's pictures come to. A message is one line of the
/// session's log, and a line too long for it cannot be written.
const MAX_MESSAGE_BASE64: usize = 12 * 1024 * 1024;

/// Leave out the pictures of a message that are too large to be sent or kept, and say
/// so in its words. How many were left out.
pub fn leave_out_oversized(
    text: &mut String,
    images: &mut Vec<atomcode_kernel::message::ImageContent>,
) -> usize {
    let attached = images.len();
    let mut total = 0;
    images.retain(|image| {
        let fits = image.data.len() <= MAX_UNSHRUNK_BYTES.div_ceil(3) * 4
            && total + image.data.len() <= MAX_MESSAGE_BASE64;
        if fits {
            total += image.data.len();
        }
        fits
    });
    let left_out = attached - images.len();
    if left_out > 0 {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!(
            "[{left_out} attached image(s) left out: too large to send]"
        ));
    }
    left_out
}

/// The media type base64 image data really is, if [`sendable_image`] would
/// accept it as it is; `None` when it is not an image a model can be sent.
pub fn base64_image_media_type(data_b64: &str) -> Option<&'static str> {
    base64_image_metadata(data_b64)
        .ok()
        .map(|(media_type, _, _, _)| media_type)
}

/// Media type, encoded byte length and intrinsic dimensions of a verified image.
pub fn base64_image_metadata(
    data_b64: &str,
) -> Result<(&'static str, usize, u32, u32), &'static str> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(data_b64.as_bytes())
        .map_err(|_| "invalid image base64")?;
    let (media_type, width, height) = check_image(&raw)?;
    Ok((media_type, raw.len(), width, height))
}

fn check_image(raw: &[u8]) -> Result<(&'static str, u32, u32), &'static str> {
    let format = image::guess_format(raw).map_err(|_| "not a recognised image encoding")?;
    let media_type = match format {
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::Gif => "image/gif",
        image::ImageFormat::WebP => "image/webp",
        _ => return Err("an image format models do not accept (use PNG, JPEG, GIF or WebP)"),
    };
    let (w, h) = image::ImageReader::with_format(std::io::Cursor::new(raw), format)
        .into_dimensions()
        .map_err(|_| "the image header is invalid")?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err("the image dimensions are empty or too large");
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(raw), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_EDGE_DECODE);
    limits.max_image_height = Some(MAX_EDGE_DECODE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|_| "the image data is corrupt or incomplete")?;
    Ok((media_type, w, h))
}

/// The longest edge a **clipboard** picture may have.
///
/// A screenshot of a scrolling window is taller than it is wide, and a tall
/// one goes past the edge the *send* path accepts — the picture is shrunk
/// before it is sent, but only if it could be read at all. The strict ceiling
/// of [`MAX_EDGE_DECODE`] is the send path's rule; reading a clipboard
/// picture is a different job with a different bound, and the pixel ceiling
/// still guards the memory.
const MAX_EDGE_CLIPBOARD: u32 = 50_000;

/// Whether the bytes begin like a picture this build can decode.
///
/// The check is on the magic alone, so it costs nothing and cannot be
/// tricked into allocating for a picture that is not there.
///
/// Only the formats compiled into this build count. `image`'s magic table
/// knows every format there is, but the decoders are behind features, and
/// this crate enables `png`, `jpeg`, `bmp`, `gif` and `webp` only. A format
/// this build cannot decode would answer "yes" here and "no" at the decode,
/// and the difference is visible: the hint would offer a picture that can
/// never be pasted.
pub fn looks_like_image(raw: &[u8]) -> bool {
    use image::ImageFormat;
    match image::guess_format(raw) {
        Ok(ImageFormat::Png)
        | Ok(ImageFormat::Jpeg)
        | Ok(ImageFormat::Gif)
        | Ok(ImageFormat::WebP) => true,
        // A BMP is told by two bytes, and two bytes are not a picture: the
        // header itself is 14 bytes and the info header 40 more. Without
        // this, a text that happens to start with "BM" would read as a
        // picture — and the hint would offer something that cannot be
        // pasted.
        Ok(ImageFormat::Bmp) => raw.len() >= 14 + 40,
        _ => false,
    }
}

/// Decode image bytes into `(width, height, RGBA8)` by what the bytes **are**,
/// not by the name they were handed over with.
///
/// The name on a clipboard is a claim, not a fact. Qt-based screenshot tools
/// (WeChat's among them) put a plain 24bpp BMP on the clipboard and advertise
/// it under *every* image MIME at once — `image/png`, `image/jpeg`,
/// `image/bmp`, `application/x-qt-image` — so a reader that believes the name
/// gets bytes its PNG decoder refuses, and the picture reads as "no image".
/// The bytes are the only trustworthy witness, and they carry their own magic.
///
/// So the format is sniffed here, and the picture is decoded as what it
/// really is. A caller that has a name in hand must not pass it in: the whole
/// point is that the name may be wrong.
///
/// A picture too large to decode is refused rather than allocated, so a
/// hostile clipboard cannot make the reader spend an unbounded amount of
/// memory.
pub fn decode_rgba(raw: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let format = image::guess_format(raw).ok()?;
    // The header is read **first**, before anything is allocated for the
    // pixels: a picture that claims more pixels than the ceiling allows is
    // refused on its claim, not after a buffer the size of the claim has
    // already been reserved.
    let (claimed_width, claimed_height) =
        image::ImageReader::with_format(std::io::Cursor::new(raw), format)
            .into_dimensions()
            .ok()?;
    if claimed_width == 0
        || claimed_height == 0
        || u64::from(claimed_width) * u64::from(claimed_height) > MAX_PIXELS
        || claimed_width > MAX_EDGE_CLIPBOARD
        || claimed_height > MAX_EDGE_CLIPBOARD
    {
        return None;
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(raw), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_EDGE_CLIPBOARD);
    limits.max_image_height = Some(MAX_EDGE_CLIPBOARD);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits.clone());
    // The decoder is built by hand so that the EXIF note can be read before
    // the pixels are decoded — the same order `normalize_image_raw` uses.
    // A phone writes the pixels as its sensor lies and notes how to turn
    // them; the re-encoded picture carries no such note, so the turning has
    // to happen here or the picture reaches the model on its side.
    let mut decoder = reader.into_decoder().ok()?;
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    let orientation = decoder.orientation();
    let mut decoded = image::DynamicImage::from_decoder(decoder).ok()?;
    if let Ok(orientation) = orientation {
        decoded.apply_orientation(orientation);
    }
    // Checked again on what was decoded: the header may have claimed less
    // than the pixels hold.
    if decoded.width() == 0
        || decoded.height() == 0
        || u64::from(decoded.width()) * u64::from(decoded.height()) > MAX_PIXELS
    {
        return None;
    }
    let rgba = decoded.into_rgba8();
    Some((rgba.width(), rgba.height(), rgba.into_raw()))
}

/// A picture read off a clipboard, ready to be sent: `(media_type, bytes)`.
///
/// The whole job in one place, because the order of the steps is the point:
///
/// 1. **Sniff the format.** The MIME name is a claim; the bytes are not.
/// 2. **Read it whole**, even when it is taller than the send path's edge
///    ceiling — a long screenshot is exactly the picture that must not be
///    refused for being long.
/// 3. **Shrink it** to the send budget, so a 34-megapixel screenshot does not
///    become a 136-megabyte PNG that is re-sent on every turn.
/// 4. **Re-encode it** into a format a model accepts: BMP is what a Qt
///    screenshot tool hands over, and no model takes BMP.
///
/// The last step is why this lives here rather than at the call site: the
/// picture's format on the clipboard and the picture's format on the wire are
/// two different facts, and only this layer knows both.
pub fn clipboard_image(raw: &[u8]) -> Option<(String, Vec<u8>)> {
    let (width, height, rgba) = decode_rgba(raw)?;
    let (w, h) = (width as usize, height as usize);
    // A buffer that does not describe the pixels it claims is refused: the
    // picture would be decoded from the wrong offsets.
    if w == 0 || h == 0 || rgba.len() != w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }
    let edge = w.max(h);
    // The TUI build enables `clipboard-image` and gets the SIMD resizer; a build
    // without it still shrinks a pasted picture, just on the older path.
    #[cfg(feature = "clipboard-image")]
    {
        if edge <= MAX_EDGE_DECODE as usize {
            return encode_clipboard_rgba(w, h, rgba);
        }
        // Taller than the send path's decoder edge ceiling (but still inside
        // the clipboard ceiling): shrink it here, or it would be sent at a
        // height no provider takes.
        let pixels = image::RgbaImage::from_raw(width, height, rgba)?;
        let shrunk = shrink_for_send(pixels);
        return encode_normalized(
            &image::DynamicImage::ImageRgba8(shrunk),
            CompressionType::Fast,
        );
    }
    #[cfg(not(feature = "clipboard-image"))]
    {
        let pixels = image::RgbaImage::from_raw(width, height, rgba)?;
        let picture = image::DynamicImage::ImageRgba8(pixels);
        let picture = if edge > MAX_EDGE as usize {
            picture.resize(MAX_EDGE, MAX_EDGE, image::imageops::FilterType::Lanczos3)
        } else {
            picture
        };
        encode_normalized(&picture, CompressionType::Default)
    }
}

/// Shrink a picture to the send budget.
///
/// The SIMD resizer first; the plain one second, for the rare picture it
/// refuses. Either way the result is shrunk: a picture that cannot be
/// shrunk is not sent at its full height, because the edge it has is past
/// what any provider takes — and encoding it whole would cost more than the
/// read's own time limit allows.
#[cfg(feature = "clipboard-image")]
fn shrink_for_send(pixels: image::RgbaImage) -> image::RgbaImage {
    let (width, height) = (pixels.width(), pixels.height());
    let edge = width.max(height);
    if edge <= MAX_EDGE {
        return pixels;
    }
    let scale = f64::from(MAX_EDGE) / f64::from(edge);
    let scaled = |n: u32| ((f64::from(n) * scale).round() as u32).max(1);
    let mut small = image::RgbaImage::new(scaled(width), scaled(height));
    if fast_image_resize::Resizer::new()
        .resize(&pixels, &mut small, None)
        .is_ok()
    {
        return small;
    }
    let picture = image::DynamicImage::ImageRgba8(pixels);
    picture
        .resize(MAX_EDGE, MAX_EDGE, image::imageops::FilterType::Lanczos3)
        .into_rgba8()
}

/// Normalize raw image bytes. `Some((media_type, bytes))` when the image was resized /
/// re-encoded (the returned media_type reflects the new encoding — png↔jpeg); `None`
/// when it is already within budget or could not be processed, in which case the caller
/// keeps the original bytes and media_type.
pub fn normalize_image_raw(raw: &[u8]) -> Option<(String, Vec<u8>)> {
    // Cheap header-only dimension probe (no pixel decode). Skips the common
    // small-AND-modest-sized image without decoding, while still catching the
    // compressible-but-huge-dimension case (a small-byte file with a 15000px edge) that
    // a byte-size gate alone would miss — providers reject an edge past ~8000px.
    let format = image::ImageReader::new(std::io::Cursor::new(raw))
        .with_guessed_format()
        .ok()?
        .format();
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(raw))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if raw.len() <= TARGET_BYTES && w.max(h) <= MAX_EDGE {
        return None; // already within both the byte budget and the edge cap
    }
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None; // absurd dimensions — don't spend memory decoding/resizing it
    }
    // Decode with an explicit allocation/dimension ceiling. We deliberately do NOT rely
    // on `catch_unwind`: the release profile is `panic = "abort"`, so it would be a
    // no-op. The header probe + `Limits` bound the work before any large allocation, and
    // a malformed stream returns `Err` → `None` (fail open, keep the original).
    let mut reader = image::ImageReader::new(std::io::Cursor::new(raw));
    if let Some(f) = format {
        reader.set_format(f);
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_EDGE_DECODE);
    limits.max_image_height = Some(MAX_EDGE_DECODE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    // What `ImageReader::decode` does as well, before the pixels are allocated.
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    // A phone writes the pixels as its sensor lies and notes how to turn them. The new
    // encoding carries no such note, so the turning has to happen here.
    let orientation = decoder.orientation();
    let decoded = image::DynamicImage::from_decoder(decoder).ok()?;
    let mut img = if decoded.width().max(decoded.height()) > MAX_EDGE {
        decoded.resize(MAX_EDGE, MAX_EDGE, image::imageops::FilterType::Lanczos3)
    } else {
        decoded
    };
    if let Ok(orientation) = orientation {
        img.apply_orientation(orientation);
    }

    encode_normalized(&img, CompressionType::Fast)
        .filter(|(_, bytes)| bytes.len() <= TARGET_BYTES || bytes.len() < raw.len())
}

/// Encode clipboard pixels directly. The TUI waits for these bytes before it can
/// display the attachment, so resize before doing any full-resolution PNG work.
#[cfg(feature = "clipboard-image")]
pub fn encode_clipboard_rgba(
    width: usize,
    height: usize,
    rgba: Vec<u8>,
) -> Option<(String, Vec<u8>)> {
    // Clipboard backends can return a buffer inconsistent with the stated size.
    // ImageBuffer::from_raw alone would accept extra bytes.
    if width == 0 || height == 0 || rgba.len() != width.checked_mul(height)?.checked_mul(4)? {
        return None;
    }
    let (w, h) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    let pixels = image::RgbaImage::from_raw(w, h, rgba)?;
    let edge = w.max(h);
    if edge <= MAX_EDGE {
        // Keep the original clipboard PNG compression for unscaled pictures.
        // A faster, larger PNG can needlessly push a small screenshot into JPEG.
        return encode_normalized(
            &image::DynamicImage::ImageRgba8(pixels),
            CompressionType::Default,
        );
    }
    if edge <= MAX_EDGE_DECODE && u64::from(w) * u64::from(h) <= MAX_PIXELS {
        let scale = f64::from(MAX_EDGE) / f64::from(edge);
        let scaled = |n| ((f64::from(n) * scale).round() as u32).max(1);
        let mut small = image::RgbaImage::new(scaled(w), scaled(h));
        // The default is Lanczos3 with premultiplied alpha, SIMD where available.
        if fast_image_resize::Resizer::new()
            .resize(&pixels, &mut small, None)
            .is_ok()
        {
            return encode_normalized(
                &image::DynamicImage::ImageRgba8(small),
                CompressionType::Fast,
            );
        }
    }
    // As for an encoded attachment, keep the original if resizing fails or
    // exceeds the safety limits. Never run the JPEG ladder at that size.
    let png = encode_png(
        &image::DynamicImage::ImageRgba8(pixels),
        CompressionType::Default,
    )?;
    Some(("image/png".to_owned(), png))
}

fn encode_normalized(
    img: &image::DynamicImage,
    compression: CompressionType,
) -> Option<(String, Vec<u8>)> {
    // Prefer PNG (lossless — keeps small text/lines crisp). If PNG fits, done. Otherwise
    // walk a short JPEG quality ladder and take the first that fits, else the smallest
    // encoding we produced (still far below the raw original).
    let mut best: Option<(String, Vec<u8>)> = None;
    if let Some(png) = encode_png(img, compression) {
        if png.len() <= TARGET_BYTES {
            return Some(("image/png".to_string(), png));
        }
        best = Some(("image/png".to_string(), png));
    }
    for q in [85u8, 70, 55, 40] {
        if let Some(jpg) = encode_jpeg(img, q) {
            if jpg.len() <= TARGET_BYTES {
                return Some(("image/jpeg".to_string(), jpg));
            }
            let smaller = best
                .as_ref()
                .map(|(_, b)| jpg.len() < b.len())
                .unwrap_or(true);
            if smaller {
                best = Some(("image/jpeg".to_string(), jpg));
            }
        }
    }
    best
}

/// Encode an already decoded image into at most `max_bytes` without changing its
/// size in pixels, for a picture whose coordinates the model will act on (a
/// screenshot): lossless first, then JPEG at falling quality. `None` when even
/// the lowest quality is too large.
#[cfg(any(feature = "mcp", test))]
pub(crate) fn encode_same_size(
    img: &image::DynamicImage,
    max_bytes: usize,
) -> Option<(&'static str, Vec<u8>)> {
    if let Some(png) = encode_png(img, CompressionType::Fast).filter(|png| png.len() <= max_bytes) {
        return Some(("image/png", png));
    }
    [90u8, 80, 70, 55, 40].into_iter().find_map(|quality| {
        encode_jpeg(img, quality)
            .filter(|jpeg| jpeg.len() <= max_bytes)
            .map(|jpeg| ("image/jpeg", jpeg))
    })
}

fn encode_png(img: &image::DynamicImage, compression: CompressionType) -> Option<Vec<u8>> {
    let converted;
    let rgba = match img.as_rgba8() {
        Some(pixels) => pixels,
        None => {
            converted = img.to_rgba8();
            &converted
        }
    };
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut out,
        compression,
        image::codecs::png::FilterType::Adaptive,
    )
    .write_image(
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
        image::ExtendedColorType::Rgba8,
    )
    .ok()?;
    Some(out)
}

fn encode_jpeg(img: &image::DynamicImage, quality: u8) -> Option<Vec<u8>> {
    // JPEG has no alpha. Lay the picture on white, as a page would show it: dropping
    // the channel turns what is transparent black, and dark text on it unreadable.
    let rgb = if img.color().has_alpha() {
        let rgba = img.to_rgba8();
        image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
            let [r, g, b, alpha] = rgba.get_pixel(x, y).0;
            let over_white = |channel: u8| {
                let alpha = u32::from(alpha);
                ((u32::from(channel) * alpha + 255 * (255 - alpha)) / 255) as u8
            };
            image::Rgb([over_white(r), over_white(g), over_white(b)])
        })
    } else {
        img.to_rgb8()
    };
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(out)
}

/// Decode a packed Windows `CF_DIB` clipboard payload into `(width, height,
/// RGBA8)`.
///
/// A `CF_DIB` is a `BITMAPINFOHEADER`-family header, optional bitfield masks
/// and palette, then the pixels — a BMP file without its 14-byte file header.
/// It is wrapped in a synthesized one here and decoded through the BMP *file*
/// path, so the explicit pixel offset (`bfOffBits`) is computed from the header
/// rather than guessed. Guessing is the bug this exists for: `arboard`'s
/// header-less decode places the pixels wrongly for V4/V5 headers with
/// `BI_BITFIELDS` compression and rejects the image — and that is exactly what
/// the Windows Snipping Tool (`Win+Shift+S`) and Qt-based screenshot tools put
/// on the clipboard, so a screenshot read as "no image".
///
/// Target-independent on purpose: the decoder is judged on every host, and only
/// the reading of the clipboard is Windows-only (it lives with the screen).
pub fn dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    const FILE_HEADER_SIZE: u64 = 14;
    const INFO_HEADER_SIZE: u64 = 40;
    const BI_BITFIELDS: u32 = 3;

    if dib.len() < INFO_HEADER_SIZE as usize {
        return None;
    }
    let u32_at = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(dib.get(at..at + 4)?.try_into().ok()?))
    };
    let header_size = u64::from(u32_at(0)?);
    if header_size < INFO_HEADER_SIZE || header_size > dib.len() as u64 {
        return None;
    }
    let bit_count = u16::from_le_bytes([*dib.get(14)?, *dib.get(15)?]);
    let compression = u32_at(16)?;
    let colors_used = u64::from(u32_at(32)?);

    // A plain BITMAPINFOHEADER with BI_BITFIELDS is followed by three DWORD
    // masks; the larger (V2..V5) headers carry the masks inside themselves.
    let mask_bytes: u64 = if header_size == INFO_HEADER_SIZE && compression == BI_BITFIELDS {
        12
    } else {
        0
    };
    let palette_entries: u64 = if colors_used != 0 {
        colors_used
    } else if bit_count <= 8 {
        1u64 << bit_count
    } else {
        0
    };
    let pixel_offset =
        u32::try_from(FILE_HEADER_SIZE + header_size + mask_bytes + palette_entries * 4).ok()?;
    let file_size = u32::try_from(FILE_HEADER_SIZE + dib.len() as u64).ok()?;

    let mut bmp = Vec::with_capacity(FILE_HEADER_SIZE as usize + dib.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&pixel_offset.to_le_bytes());
    bmp.extend_from_slice(dib);

    let decoded = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp).ok()?;
    let rgba = decoded.into_rgba8();
    let (w, h) = rgba.dimensions();
    Some((w, h, rgba.into_raw()))
}

#[cfg(test)]
mod oversized_tests {
    use super::*;
    use atomcode_kernel::message::ImageContent;

    #[test]
    fn a_message_keeps_the_pictures_that_fit_one_log_line() {
        let image = |mib: usize| ImageContent {
            media_type: "image/png".into(),
            data: "A".repeat(mib * 1024 * 1024),
        };
        let mut text = "look".to_string();
        let mut images = vec![image(1), image(5)];
        assert_eq!(leave_out_oversized(&mut text, &mut images), 0);
        assert_eq!((text.as_str(), images.len()), ("look", 2));

        // One too large by itself, and one there is no room left for.
        let mut images = vec![image(5), image(20), image(5), image(5), image(1)];
        assert_eq!(leave_out_oversized(&mut text, &mut images), 2);
        let kept: Vec<_> = images.iter().map(|image| image.data.len() >> 20).collect();
        assert_eq!(kept, [5, 5, 1]);
        assert_eq!(
            text,
            "look\n\n[2 attached image(s) left out: too large to send]"
        );
    }
}

#[cfg(test)]
mod dib_tests {
    //! The exact DIB shapes screenshot tools put on the Windows clipboard — the
    //! ones `arboard`'s header-less decode rejects.

    use super::dib_to_rgba;

    fn push32(v: u32, out: &mut Vec<u8>) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    fn push16(v: u16, out: &mut Vec<u8>) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    /// 2x2 bottom-up BGRA: memory rows are [red, green] (bottom) then
    /// [blue, white] (top), all opaque.
    const PIXELS_2X2: [u8; 16] = [
        0x00, 0x00, 0xff, 0xff, // red
        0x00, 0xff, 0x00, 0xff, // green
        0xff, 0x00, 0x00, 0xff, // blue
        0xff, 0xff, 0xff, 0xff, // white
    ];

    /// What Qt writes for 32-bit content: a plain `BITMAPINFOHEADER` with
    /// `BI_BITFIELDS` and three trailing DWORD masks.
    fn qt_cf_dib(width: u32, height: u32, pixels_bgra: &[u8], compression: u32) -> Vec<u8> {
        let mut d = Vec::with_capacity(52 + pixels_bgra.len());
        push32(40, &mut d);
        push32(width, &mut d);
        push32(height, &mut d);
        push16(1, &mut d);
        push16(32, &mut d);
        push32(compression, &mut d);
        push32(pixels_bgra.len() as u32, &mut d);
        push32(0, &mut d);
        push32(0, &mut d);
        push32(0, &mut d);
        push32(0, &mut d);
        if compression == 3 {
            push32(0x00ff_0000, &mut d);
            push32(0x0000_ff00, &mut d);
            push32(0x0000_00ff, &mut d);
        }
        d.extend_from_slice(pixels_bgra);
        d
    }

    /// A `CF_DIBV5` as the Snipping Tool and Qt tools leave it: a 124-byte
    /// `BITMAPV5HEADER`, `BI_BITFIELDS`, masks inside the header.
    fn dibv5(width: u32, height: u32, pixels_bgra: &[u8]) -> Vec<u8> {
        let mut d = Vec::with_capacity(124 + pixels_bgra.len());
        push32(124, &mut d);
        push32(width, &mut d);
        push32(height, &mut d);
        push16(1, &mut d);
        push16(32, &mut d);
        push32(3, &mut d);
        push32(0, &mut d);
        push32(0, &mut d);
        push32(0, &mut d);
        push32(0, &mut d);
        push32(0, &mut d);
        push32(0x00ff_0000, &mut d);
        push32(0x0000_ff00, &mut d);
        push32(0x0000_00ff, &mut d);
        push32(0xff00_0000, &mut d);
        push32(0x7352_4742, &mut d); // LCS_sRGB
        d.extend_from_slice(&[0u8; 36]);
        push32(0, &mut d);
        push32(0, &mut d);
        push32(0, &mut d);
        push32(4, &mut d);
        push32(0, &mut d);
        push32(0, &mut d);
        push32(0, &mut d);
        assert_eq!(d.len(), 124);
        d.extend_from_slice(pixels_bgra);
        d
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];

    fn pixels(dib: &[u8]) -> (u32, u32, Vec<[u8; 4]>) {
        let (w, h, rgba) = dib_to_rgba(dib).expect("the DIB decodes");
        let px = rgba
            .chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect();
        (w, h, px)
    }

    #[test]
    fn a_dibv5_from_a_screenshot_tool_decodes() {
        let (w, h, px) = pixels(&dibv5(2, 2, &PIXELS_2X2));
        assert_eq!((w, h), (2, 2));
        // Top row first (the array is bottom-up), BGRA → RGBA.
        assert_eq!(px, vec![BLUE, WHITE, RED, GREEN]);
    }

    #[test]
    fn a_qt_dib_with_trailing_masks_decodes() {
        let (w, h, px) = pixels(&qt_cf_dib(2, 2, &PIXELS_2X2, 3));
        assert_eq!((w, h), (2, 2));
        assert_eq!(px, vec![BLUE, WHITE, RED, GREEN]);
    }

    #[test]
    fn a_plain_bi_rgb_dib_decodes_opaque() {
        // The fourth byte is unused in BI_RGB; zero it to show it is not read
        // as transparency.
        let mut pixels_bgra = PIXELS_2X2;
        for alpha in pixels_bgra.iter_mut().skip(3).step_by(4) {
            *alpha = 0;
        }
        let (w, h, px) = pixels(&qt_cf_dib(2, 2, &pixels_bgra, 0));
        assert_eq!((w, h), (2, 2));
        assert_eq!(px, vec![BLUE, WHITE, RED, GREEN]);
    }

    #[test]
    fn a_malformed_dib_is_refused_not_panicked_on() {
        assert!(dib_to_rgba(&[0u8; 12]).is_none(), "too short");
        let mut oversized = qt_cf_dib(2, 2, &PIXELS_2X2, 3);
        oversized[0..4].copy_from_slice(&0xffff_ffffu32.to_le_bytes());
        assert!(
            dib_to_rgba(&oversized).is_none(),
            "header beyond the buffer"
        );
    }
}

#[cfg(test)]
mod clipboard_tests {
    //! The shapes a **clipboard** hands over, where the MIME name and the bytes
    //! can disagree. A reader that believes the name gets refused bytes; a
    //! reader that sniffs the magic gets the picture.

    use super::{
        clipboard_image, decode_rgba, looks_like_image, MAX_EDGE, MAX_EDGE_CLIPBOARD,
        MAX_EDGE_DECODE,
    };

    fn push32(v: u32, out: &mut Vec<u8>) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    fn push16(v: u16, out: &mut Vec<u8>) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    /// What Qt puts on the clipboard for a screenshot: a plain 24bpp `BI_RGB`
    /// BMP, bottom-up, rows padded to four bytes — advertised under every
    /// image MIME at once.
    fn qt_bmp(width: u32, height: u32, pixels_bgr: &[u8]) -> Vec<u8> {
        let row = ((width * 24 + 31) / 32) * 4;
        let mut file = Vec::new();
        // The 14-byte file header.
        file.extend_from_slice(b"BM");
        push32(0, &mut file); // size, patched below
        push32(0, &mut file); // reserved
        push32(54, &mut file); // pixel offset
                               // The 40-byte BITMAPINFOHEADER.
        push32(40, &mut file);
        push32(width, &mut file);
        push32(height, &mut file);
        push16(1, &mut file);
        push16(24, &mut file);
        push32(0, &mut file); // BI_RGB
        push32(pixels_bgr.len() as u32, &mut file);
        push32(0, &mut file);
        push32(0, &mut file);
        push32(0, &mut file);
        push32(0, &mut file);
        // The pixels, bottom-up, each row padded to four bytes.
        for y in 0..height as usize {
            let mut row_bytes = pixels_bgr[y * width as usize * 3..][..width as usize * 3].to_vec();
            while row_bytes.len() < row as usize {
                row_bytes.push(0);
            }
            file.extend_from_slice(&row_bytes);
        }
        let size = file.len() as u32;
        file[2..6].copy_from_slice(&size.to_le_bytes());
        file
    }

    /// 2x2 bottom-up BGR: memory rows are [red, green] (bottom) then
    /// [blue, white] (top), all opaque.
    const PIXELS_2X2: [u8; 12] = [
        0x00, 0x00, 0xff, // red
        0x00, 0xff, 0x00, // green
        0xff, 0x00, 0x00, // blue
        0xff, 0xff, 0xff, // white
    ];

    #[test]
    fn a_bmp_offered_as_png_is_decoded_as_the_bmp_it_is() {
        let bmp = qt_bmp(2, 2, &PIXELS_2X2);
        let (w, h, rgba) = decode_rgba(&bmp).expect("the BMP decodes");
        assert_eq!((w, h), (2, 2));
        // Top row first (the array is bottom-up), BGR → RGBA.
        let px: Vec<[u8; 4]> = rgba
            .chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect();
        assert_eq!(
            px,
            vec![
                [0, 0, 255, 255],
                [255, 255, 255, 255],
                [255, 0, 0, 255],
                [0, 255, 0, 255]
            ]
        );
    }

    #[test]
    fn a_png_is_decoded_as_a_png() {
        let mut buf = image::RgbaImage::new(3, 2);
        buf.put_pixel(0, 0, image::Rgba([1, 2, 3, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(buf)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let (w, h, rgba) = decode_rgba(&png).expect("the PNG decodes");
        assert_eq!((w, h), (3, 2));
        assert_eq!(&rgba[..4], &[1, 2, 3, 255]);
    }

    #[test]
    fn bytes_that_are_no_image_are_refused() {
        assert!(decode_rgba(b"not an image at all").is_none());
        assert!(decode_rgba(&[]).is_none());
    }

    #[test]
    fn a_picture_whose_pixels_are_cut_short_is_refused() {
        let bmp = qt_bmp(2, 2, &PIXELS_2X2);
        assert!(decode_rgba(&bmp).is_some());
        // A truncated BMP: a valid 54-byte header, only the pixel tail cut.
        let cut = &bmp[..bmp.len() - 4];
        assert!(
            decode_rgba(cut).is_none(),
            "a picture cut short must not decode"
        );
    }

    /// A 54-byte BMP header claiming `width`×`height` and carrying no pixels:
    /// enough to exercise the header-only ceilings before any allocation.
    fn bmp_header(width: u32, height: u32) -> Vec<u8> {
        let mut file = Vec::new();
        file.extend_from_slice(b"BM");
        push32(54, &mut file);
        push32(0, &mut file);
        push32(54, &mut file);
        push32(40, &mut file);
        push32(width, &mut file);
        push32(height, &mut file);
        push16(1, &mut file);
        push16(24, &mut file);
        push32(0, &mut file); // BI_RGB
        push32(0, &mut file);
        push32(0, &mut file);
        push32(0, &mut file);
        push32(0, &mut file);
        push32(0, &mut file);
        file
    }

    #[test]
    fn a_claimed_size_over_the_ceilings_is_refused_before_decoding() {
        // One edge past the clipboard ceiling.
        assert!(decode_rgba(&bmp_header(MAX_EDGE_CLIPBOARD + 1, 1)).is_none());
        // Within the edge ceiling but past the pixel ceiling (50 MP).
        assert!(decode_rgba(&bmp_header(10_001, 10_001)).is_none());
    }

    #[test]
    fn a_tall_screenshot_over_the_decode_ceiling_still_decodes_and_shrinks() {
        // Taller than the send path's decoder edge ceiling (20000) yet inside
        // the clipboard ceiling: a long screenshot must still be readable.
        let mut buf = image::RgbaImage::new(64, 20_001);
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(buf)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let (w, h, _) = decode_rgba(&png).expect("a tall screenshot decodes");
        assert_eq!((w, h), (64, 20_001));
        assert!(h > MAX_EDGE_DECODE);

        let (media_type, out) = clipboard_image(&png).expect("re-encoded");
        assert!(media_type == "image/png" || media_type == "image/jpeg");
        let (out_w, out_h, _) = decode_rgba(&out).expect("the output is a picture");
        assert!(
            out_w.max(out_h) <= MAX_EDGE,
            "edge {} > {MAX_EDGE}",
            out_w.max(out_h)
        );
    }

    #[test]
    fn a_clipboard_picture_is_always_re_encoded_into_a_sendable_format() {
        // A BMP off the clipboard is re-encoded (no model takes BMP).
        let (media_type, out) =
            clipboard_image(&qt_bmp(2, 2, &PIXELS_2X2)).expect("a clipboard BMP is re-encoded");
        assert!(media_type == "image/png" || media_type == "image/jpeg");
        assert!(looks_like_image(&out));
    }

    /// A format this build cannot decode must not be called a picture.
    ///
    /// `image`'s magic table knows every format there is (22 of them), while
    /// this crate enables the decoders for five. A TIFF is recognised by the
    /// magic and refused by the decoder — so a look that trusted the magic
    /// alone would offer a picture that can never be pasted, again and
    /// again. The name of the type is the thing that matters here: the
    /// picture must be one this build can actually decode.
    #[test]
    fn a_format_this_build_cannot_decode_is_not_a_picture() {
        // TIFF's magic, big-endian then little-endian. The bytes are not a
        // valid TIFF — only the magic is, which is all a magic check reads.
        for magic in [b"MM\x00*".as_slice(), b"II*\x00".as_slice()] {
            assert!(
                !looks_like_image(magic),
                "a format without a decoder must not read as a picture"
            );
        }
        // And the formats that DO have a decoder still read as pictures.
        assert!(looks_like_image(&qt_bmp(2, 2, &PIXELS_2X2)));
    }

    /// The clipboard path turns the picture the way the note says, the same
    /// way the attachment path does.
    ///
    /// A phone writes the pixels as its sensor lies and notes how to turn
    /// them; the re-encoded picture carries no such note, so the turning has
    /// to happen during the decode. Without it a photo pasted from a phone
    /// reaches the model on its side.
    #[test]
    fn a_clipboard_picture_is_turned_the_way_its_note_says() {
        // A JPEG with one EXIF entry: orientation 6, "a quarter clockwise".
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(4, 2))
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let note = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        jpeg.splice(2..2, note.iter().copied());

        let (w, h, _) = decode_rgba(&jpeg).expect("the JPEG decodes");
        // Turned a quarter: the 4×2 picture becomes 2×4.
        assert_eq!((w, h), (2, 4), "the EXIF note was not applied");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a raw PNG of `w`×`h` with noise so it doesn't compress to nothing.
    fn big_png(w: u32, h: u32) -> Vec<u8> {
        let mut buf = image::RgbaImage::new(w, h);
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        for p in buf.pixels_mut() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let b = seed.to_le_bytes();
            *p = image::Rgba([b[0], b[1], b[2], 255]);
        }
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(buf)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[cfg(feature = "clipboard-image")]
    #[test]
    fn clipboard_requires_exactly_one_rgba_pixel_per_point() {
        for (w, h, len) in [
            (0, 1, 0),
            (1, 0, 0),
            (2, 1, 7),
            (2, 1, 9),
            (usize::MAX, 2, 0),
        ] {
            assert!(encode_clipboard_rgba(w, h, vec![0; len]).is_none());
        }
        let pixels = vec![10, 20, 30, 0, 100, 110, 120, 127, 50, 120, 240, 255];
        let (kind, png) = encode_clipboard_rgba(3, 1, pixels.clone()).unwrap();
        assert_eq!(kind, "image/png");
        let image = image::load_from_memory(&png).unwrap();
        assert_eq!((image.width(), image.height()), (3, 1));
        assert_eq!(image.as_bytes(), pixels);
    }

    #[cfg(feature = "clipboard-image")]
    #[test]
    fn clipboard_downscales_before_encoding_and_preserves_aspect_and_alpha() {
        for (w, h, expected) in [(3136, 64, (MAX_EDGE, 32)), (1, 4000, (1, MAX_EDGE))] {
            let pixels = [0, 255, 0, 128].repeat(w * h);
            let (kind, png) = encode_clipboard_rgba(w, h, pixels).unwrap();
            assert_eq!(kind, "image/png");
            assert!(png.len() <= TARGET_BYTES);
            let image = image::load_from_memory(&png).unwrap().into_rgba8();
            assert_eq!(image.dimensions(), expected);
            assert_eq!(image.get_pixel(0, 0).0, [0, 255, 0, 128]);
        }
    }

    #[cfg(feature = "clipboard-image")]
    #[test]
    fn a_noisy_clipboard_picture_still_uses_the_shared_jpeg_budget() {
        let pixels = image::load_from_memory(&big_png(512, 512))
            .unwrap()
            .into_rgba8();
        let (kind, jpg) = encode_clipboard_rgba(512, 512, pixels.into_raw()).unwrap();
        assert_eq!(kind, "image/jpeg");
        assert!(jpg.len() <= TARGET_BYTES);
        assert_eq!(check_image(&jpg).unwrap(), ("image/jpeg", 512, 512));
    }

    /// The reported case: a picture cut short (a half-written download) still has
    /// a valid header, so only decoding it shows it is broken. Sent anyway, the
    /// provider refused it — and every later request, since it stays in history.
    #[test]
    fn a_truncated_image_is_not_sendable() {
        let raw = big_png(64, 64);
        let cut = &raw[..raw.len() / 2];
        assert!(sendable_image(cut).is_err());
        assert!(sendable_image(b"not an image at all").is_err());
    }

    #[test]
    fn a_sendable_image_is_named_by_its_bytes_not_its_extension() {
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(8, 8))
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let (media_type, bytes) = sendable_image(&jpeg).expect("a valid JPEG");
        assert_eq!(media_type, "image/jpeg");
        assert_eq!(bytes, jpeg, "within budget → the original bytes");
    }

    #[test]
    fn an_oversized_sendable_image_is_still_shrunk() {
        let raw = big_png(4000, 3000);
        let (_, out) = sendable_image(&raw).expect("a valid PNG");
        assert!(out.len() < raw.len());
    }

    /// A phone's photo lies on its side with a note how to turn it.
    #[test]
    fn a_shrunk_photo_stands_as_it_was_taken() {
        let wide = image::RgbImage::from_fn(3000, 1000, |x, _| {
            image::Rgb(if x < 1500 { [250, 0, 0] } else { [0, 0, 250] })
        });
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(wide)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        // EXIF, one entry: orientation 6, "turn a quarter clockwise".
        let note = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        jpeg.splice(2..2, note.iter().copied());

        let (_, out) = normalize_image_raw(&jpeg).expect("too large, so shrunk");
        let out = image::load_from_memory(&out).unwrap().to_rgb8();
        assert_eq!((out.width(), out.height()), (523, MAX_EDGE));
        let top = out.get_pixel(260, 100).0;
        let bottom = out.get_pixel(260, 1450).0;
        assert!(top[0] > 200 && top[2] < 60, "{top:?}");
        assert!(bottom[2] > 200 && bottom[0] < 60, "{bottom:?}");
    }

    #[test]
    fn what_is_transparent_becomes_white_in_a_jpeg() {
        let mut picture = image::load_from_memory(&big_png(1000, 1000))
            .unwrap()
            .to_rgba8();
        for pixel in picture.pixels_mut() {
            pixel.0[3] = 0;
        }
        let mut raw = Vec::new();
        image::DynamicImage::ImageRgba8(picture)
            .write_to(&mut std::io::Cursor::new(&mut raw), image::ImageFormat::Png)
            .unwrap();
        let (media_type, out) = normalize_image_raw(&raw).expect("over the budget");
        assert_eq!(media_type, "image/jpeg");
        let pixel = image::load_from_memory(&out)
            .unwrap()
            .to_rgb8()
            .get_pixel(500, 500)
            .0;
        assert!(pixel.iter().all(|channel| *channel > 250), "{pixel:?}");
    }

    #[test]
    fn small_image_is_left_untouched() {
        let raw = big_png(64, 64);
        assert!(raw.len() <= TARGET_BYTES);
        assert!(normalize_image_raw(&raw).is_none(), "under budget → no-op");
    }

    #[test]
    fn encoding_at_the_same_size_prefers_lossless_and_gives_up_when_nothing_fits() {
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(64, 48, |x, y| {
            image::Rgb([(x * 37 + y * 91) as u8, (x * y) as u8, (x ^ y) as u8])
        }));
        let png = encode_png(&img, CompressionType::Fast).unwrap().len();
        assert_eq!(encode_same_size(&img, png).unwrap().0, "image/png");
        let (media_type, jpeg) = encode_same_size(&img, png - 1).unwrap();
        assert_eq!(media_type, "image/jpeg");
        assert!(jpeg.len() < png);
        let sent = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((sent.width(), sent.height()), (64, 48));
        assert!(encode_same_size(&img, 100).is_none());
    }

    #[test]
    fn oversized_dimensions_are_capped_and_shrunk() {
        // 4000×3000 noise PNG → well over 1.5 MB → must resize to <=1568px and shrink.
        let raw = big_png(4000, 3000);
        assert!(
            raw.len() > TARGET_BYTES,
            "fixture must exceed budget: {}",
            raw.len()
        );
        let (mt, out) = normalize_image_raw(&raw).expect("must normalize");
        assert!(
            out.len() < raw.len(),
            "must shrink: {} -> {}",
            raw.len(),
            out.len()
        );
        // Decode the result and check the longest edge is capped.
        let d = image::load_from_memory(&out).unwrap();
        assert!(
            d.width().max(d.height()) <= MAX_EDGE,
            "edge {} > {MAX_EDGE}",
            d.width().max(d.height())
        );
        assert!(mt == "image/png" || mt == "image/jpeg");
    }

    #[test]
    fn compressible_huge_dimension_small_byte_image_is_still_capped() {
        // A 4000×4000 solid-color PNG compresses to well under the byte budget, so a
        // byte-only gate would pass it through at 4000px — far past the edge cap. The
        // header dimension probe must still trigger a resize.
        let mut buf = image::RgbaImage::new(4000, 4000);
        for p in buf.pixels_mut() {
            *p = image::Rgba([10, 20, 30, 255]);
        }
        let mut raw = Vec::new();
        image::DynamicImage::ImageRgba8(buf)
            .write_to(&mut std::io::Cursor::new(&mut raw), image::ImageFormat::Png)
            .unwrap();
        assert!(
            raw.len() <= TARGET_BYTES,
            "fixture must be under byte budget: {}",
            raw.len()
        );
        let (_mt, out) = normalize_image_raw(&raw).expect("huge dimensions must normalize");
        let d = image::load_from_memory(&out).unwrap();
        assert!(
            d.width().max(d.height()) <= MAX_EDGE,
            "edge not capped: {}",
            d.width().max(d.height())
        );
    }

    #[test]
    fn malformed_bytes_fail_open() {
        let junk = vec![0u8; TARGET_BYTES + 1]; // over budget but not a decodable image
        assert!(
            normalize_image_raw(&junk).is_none(),
            "undecodable → keep original"
        );
    }

    #[test]
    fn base64_wrapper_roundtrips_and_shrinks() {
        let raw = big_png(3000, 2400);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        let (mt, out_b64) = normalize_image_base64("image/png", &b64);
        assert!(out_b64.len() < b64.len(), "wire payload must shrink");
        assert!(mt == "image/png" || mt == "image/jpeg");
    }
}
