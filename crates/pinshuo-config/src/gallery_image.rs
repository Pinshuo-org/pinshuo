//! Checking and normalising a picture on its way into the gallery (decision 0067, item 7).
//!
//! The type is decided by the file's content, never by its name. PNG, JPEG, WebP (still) and GIF are accepted.
//! A still picture is decoded and written again as PNG, which drops every piece of metadata (EXIF, GPS, text chunks) and gives the clipboard writer (`frontends/core/src/image_paste.rs`, PNG and GIF only) what it takes;
//! the orientation of a JPEG is applied first. A GIF is kept byte for byte so that it stays animated (it is decoded once to prove it is whole).
//! Limits: [`MAX_BYTES`] per file, [`MAX_PIXELS`] per picture.

#[cfg(feature = "gallery-import")]
use std::io::Cursor;

#[cfg(feature = "gallery-import")]
use image::{codecs::png::PngEncoder, DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits};

/// The largest file that is read, in bytes (8 MiB).
pub const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// The largest picture, in pixels (about 36 megapixels, 6000 x 6000).
pub const MAX_PIXELS: u64 = 36_000_000;
/// The longer side of the thumbnail, in pixels (twice the size it is drawn at, for a high-density screen).
pub const THUMB_SIDE: u32 = 256;

/// The type a picture is stored as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Png,
    Gif,
}

impl Kind {
    pub fn extension(self) -> &'static str {
        match self {
            Kind::Png => "png",
            Kind::Gif => "gif",
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext {
            "png" => Some(Kind::Png),
            "gif" => Some(Kind::Gif),
            _ => None,
        }
    }
}

/// Why a file is not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// More than [`MAX_BYTES`].
    TooLarge { bytes: u64 },
    /// Not PNG, JPEG, WebP or GIF by its content.
    UnsupportedType,
    /// The content starts like a picture but cannot be decoded.
    Damaged,
    /// More than [`MAX_PIXELS`] (or empty).
    TooManyPixels { width: u32, height: u32 },
    /// An animated WebP: only GIF is kept animated.
    AnimatedWebp,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::TooLarge { bytes } => write!(f, "the file is {bytes} bytes; the limit is {MAX_BYTES}"),
            Refusal::UnsupportedType => write!(f, "not a PNG, JPEG, WebP or GIF picture"),
            Refusal::Damaged => write!(f, "the picture cannot be decoded"),
            Refusal::TooManyPixels { width, height } => write!(f, "{width}x{height} pixels is over the limit of {MAX_PIXELS} pixels"),
            Refusal::AnimatedWebp => write!(f, "an animated WebP is not kept; use a GIF for an animation"),
        }
    }
}

/// A picture ready to be stored.
#[cfg(feature = "gallery-import")]
#[derive(Debug)]
pub struct Prepared {
    pub kind: Kind,
    /// The bytes to store (re-encoded PNG, or the GIF as it was).
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The thumbnail, PNG.
    pub thumbnail: Vec<u8>,
}

#[cfg(feature = "gallery-import")]
/// The format named by the first bytes, or `None`.
pub fn sniff(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::WebP)
    } else {
        None
    }
}

#[cfg(feature = "gallery-import")]
fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(512 * 1024 * 1024);
    limits
}

#[cfg(feature = "gallery-import")]
fn encode_png(image: &DynamicImage) -> Result<Vec<u8>, Refusal> {
    // RGBA8 for everything: a picture that was 16-bit or palette-based comes out in the one form the applications take.
    let rgba = image.to_rgba8();
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(rgba.as_raw(), rgba.width(), rgba.height(), image::ExtendedColorType::Rgba8)
        .map_err(|_| Refusal::Damaged)?;
    Ok(out)
}

#[cfg(feature = "gallery-import")]
/// Checks `bytes` and makes what is stored and its thumbnail. Reads nothing but `bytes`.
pub fn prepare(bytes: &[u8]) -> Result<Prepared, Refusal> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Refusal::TooLarge { bytes: bytes.len() as u64 });
    }
    let format = sniff(bytes).ok_or(Refusal::UnsupportedType)?;
    if format == ImageFormat::WebP && is_animated_webp(bytes) {
        return Err(Refusal::AnimatedWebp);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits());
    let mut decoder = reader.into_decoder().map_err(|_| Refusal::Damaged)?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(Refusal::TooManyPixels { width, height });
    }
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| Refusal::Damaged)?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    let (kind, stored) = if format == ImageFormat::Gif { (Kind::Gif, bytes.to_vec()) } else { (Kind::Png, encode_png(&image)?) };
    // `thumbnail` also enlarges, so a small picture is left as it is.
    let small = if image.width().max(image.height()) > THUMB_SIDE { image.thumbnail(THUMB_SIDE, THUMB_SIDE) } else { image.clone() };
    let thumbnail = encode_png(&small)?;
    Ok(Prepared { kind, bytes: stored, width: image.width(), height: image.height(), thumbnail })
}

#[cfg(feature = "gallery-import")]
/// A WebP file is animated when its extended header (`VP8X`) has the animation flag (bit 1 of the flags byte).
fn is_animated_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 21 && &bytes[12..16] == b"VP8X" && bytes[20] & 0b0000_0010 != 0
}

#[cfg(all(test, feature = "gallery-import"))]
pub(crate) mod testing {
    use super::*;

    /// A solid-colour picture in the given format, for tests.
    pub fn picture(format: ImageFormat, width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(width, height, image::Rgb(rgb));
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(image).write_to(&mut out, format).unwrap();
        out.into_inner()
    }
}

#[cfg(all(test, feature = "gallery-import"))]
mod tests {
    use super::testing::picture;
    use super::*;

    #[test]
    fn a_png_is_written_again_and_gets_a_thumbnail() {
        let p = prepare(&picture(ImageFormat::Png, 64, 48, [200, 10, 10])).unwrap();
        assert_eq!(p.kind, Kind::Png);
        assert_eq!((p.width, p.height), (64, 48));
        assert_eq!(sniff(&p.bytes), Some(ImageFormat::Png));
        let thumb = image::load_from_memory(&p.thumbnail).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (64, 48), "a small picture is not enlarged");
    }

    #[test]
    fn a_large_picture_gets_a_thumbnail_of_the_set_side() {
        let p = prepare(&picture(ImageFormat::Png, 1024, 512, [1, 2, 3])).unwrap();
        let thumb = image::load_from_memory(&p.thumbnail).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (THUMB_SIDE, THUMB_SIDE / 2));
    }

    #[test]
    fn a_jpeg_becomes_a_png() {
        let p = prepare(&picture(ImageFormat::Jpeg, 40, 30, [10, 200, 10])).unwrap();
        assert_eq!(p.kind, Kind::Png);
        assert_eq!(sniff(&p.bytes), Some(ImageFormat::Png));
        assert_eq!((p.width, p.height), (40, 30));
    }

    #[test]
    fn a_still_webp_becomes_a_png() {
        let p = prepare(&picture(ImageFormat::WebP, 20, 20, [10, 10, 200])).unwrap();
        assert_eq!(p.kind, Kind::Png);
    }

    #[test]
    fn a_gif_is_kept_as_it_was() {
        let gif = picture(ImageFormat::Gif, 16, 16, [90, 90, 90]);
        let p = prepare(&gif).unwrap();
        assert_eq!(p.kind, Kind::Gif);
        assert_eq!(p.bytes, gif);
    }

    #[test]
    fn metadata_does_not_survive() {
        // A PNG with a text chunk: the text is gone after the picture is written again.
        let mut png = picture(ImageFormat::Png, 8, 8, [5, 5, 5]);
        let marker = b"SECRET-LOCATION-9";
        let mut chunk = Vec::new();
        let body = [&b"Comment\0"[..], marker].concat();
        chunk.extend((body.len() as u32).to_be_bytes());
        chunk.extend(b"tEXt");
        chunk.extend(&body);
        let mut crc_input = b"tEXt".to_vec();
        crc_input.extend(&body);
        chunk.extend(crc32(&crc_input).to_be_bytes());
        let at = png.len() - 12; // before IEND
        png.splice(at..at, chunk);
        assert!(png.windows(marker.len()).any(|w| w == marker));
        let p = prepare(&png).unwrap();
        assert!(!p.bytes.windows(marker.len()).any(|w| w == marker));
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    #[test]
    fn the_type_comes_from_the_content() {
        assert_eq!(prepare(b"<html>not a picture</html>").unwrap_err(), Refusal::UnsupportedType);
        assert_eq!(prepare(b"").unwrap_err(), Refusal::UnsupportedType);
        let mut truncated = picture(ImageFormat::Png, 64, 64, [1, 1, 1]);
        truncated.truncate(40);
        assert_eq!(prepare(&truncated).unwrap_err(), Refusal::Damaged);
        // a BMP, even a valid one, is not accepted
        assert_eq!(prepare(b"BM\x1e\0\0\0\0\0\0\0\x1a\0\0\0").unwrap_err(), Refusal::UnsupportedType);
    }

    #[test]
    fn size_and_pixel_limits_hold() {
        let big = vec![0u8; MAX_BYTES as usize + 1];
        assert_eq!(prepare(&big).unwrap_err(), Refusal::TooLarge { bytes: MAX_BYTES + 1 });
        // 7000 x 7000 solid colour compresses to a few kilobytes but is over the pixel limit
        let wide = picture(ImageFormat::Png, 7000, 7000, [0, 0, 0]);
        assert!((wide.len() as u64) < MAX_BYTES);
        assert_eq!(prepare(&wide).unwrap_err(), Refusal::TooManyPixels { width: 7000, height: 7000 });
    }

    #[test]
    fn an_animated_webp_is_refused() {
        // RIFF header + VP8X with the animation flag; nothing else is needed to be recognised as animated.
        let mut webp = Vec::new();
        webp.extend(b"RIFF");
        webp.extend(18u32.to_le_bytes());
        webp.extend(b"WEBPVP8X");
        webp.extend(10u32.to_le_bytes());
        webp.extend([0b0000_0010, 0, 0, 0]);
        webp.extend([7, 0, 0, 7, 0, 0]);
        assert!(is_animated_webp(&webp));
        assert_eq!(prepare(&webp).unwrap_err(), Refusal::AnimatedWebp);
    }
}
