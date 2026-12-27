//! Pictures from PNG, JPEG and WebP files, straight to what the painters need.

use std::fmt::Display;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek};
use std::path::Path;

use image_webp::WebPDecoder;
use png::{ColorType, Transformations};
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use greetlock_os::files;

use super::Pixels;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("{width}x{height} pixels need more than {} MiB", most >> 20)]
    TooLarge {
        width: usize,
        height: usize,
        most: usize,
    },
    #[error("{0}")]
    Broken(String),
}

impl From<&str> for Error {
    fn from(text: &str) -> Self {
        Self::Broken(text.into())
    }
}

fn broken(error: &dyn Display) -> Error {
    Error::Broken(error.to_string())
}

impl Pixels {
    /// `most`: of the pixels in bytes. An error if there are more, before there is any memory for them.
    pub fn open(path: &Path, most: usize) -> Result<Self, Error> {
        Self::read(&files::open_file(path).map_err(|e| broken(&e))?, most)
    }

    pub fn read(file: &File, most: usize) -> Result<Self, Error> {
        decode(BufReader::with_capacity(1 << 16, file), most)
    }

    /// As a file that is read back the same.
    pub fn to_png(&self) -> Result<Vec<u8>, Error> {
        let mut data = self.data.clone();
        for pixel in data.as_chunks_mut::<4>().0 {
            let alpha = u16::from(pixel[3]);
            if alpha != 255 && alpha != 0 {
                for channel in &mut pixel[..3] {
                    let full = (u16::from(*channel) * 255 + alpha / 2) / alpha;
                    *channel = full.min(255) as u8;
                }
            }
        }
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, self.width, self.height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(|e| broken(&e))?;
        writer.write_image_data(&data).map_err(|e| broken(&e))?;
        writer.finish().map_err(|e| broken(&e))?;
        Ok(file)
    }
}

/// How much of a file `is_picture` wants to see.
pub const HEAD: usize = 12;

/// Whether a file that starts like this is one that can be opened, or claims to be.
#[must_use]
pub fn is_picture(head: &[u8]) -> bool {
    matches!(
        head,
        [0x89, b'P', b'N', b'G', ..]
            | [0xFF, 0xD8, 0xFF, ..]
            | [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..
            ]
    )
}

fn decode(mut file: impl BufRead + Seek, most: usize) -> Result<Pixels, Error> {
    match file.fill_buf().map_err(|e| broken(&e))? {
        head if !is_picture(head) => Err("not a PNG, JPEG or WebP picture".into()),
        [0x89, b'P', b'N', b'G', ..] => decode_png(file, most),
        [0xFF, 0xD8, 0xFF, ..] => decode_jpeg(file, most),
        _ => decode_webp(file, most),
    }
}

/// Room for all pixels.
fn memory(width: usize, height: usize, most: usize) -> Result<Vec<u8>, Error> {
    let length = width.checked_mul(height).and_then(|p| p.checked_mul(4));
    match length {
        Some(0) => Err("no pixels".into()),
        Some(length) if length <= most => Ok(vec![0; length]),
        _ => Err(Error::TooLarge {
            width,
            height,
            most,
        }),
    }
}

fn decode_png(file: impl BufRead + Seek, most: usize) -> Result<Pixels, Error> {
    let error = |e: png::DecodingError| broken(&e);
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(Transformations::normalize_to_color8() | Transformations::ALPHA);
    decoder.set_ignore_text_chunk(true);
    let mut reader = decoder.read_info().map_err(error)?;
    let (width, height) = reader.info().size();
    let mut data = memory(width as usize, height as usize, most)?;
    if reader.output_buffer_size().is_none_or(|s| s > data.len()) {
        return Err("more bytes than pixels".into());
    }
    let info = reader.next_frame(&mut data).map_err(error)?;
    match info.color_type {
        ColorType::Rgba => {}
        ColorType::GrayscaleAlpha => {
            widen::<2>(&mut data, |[gray, alpha]| [gray, gray, gray, alpha]);
        }
        other => return Err(Error::Broken(format!("unexpected colors: {other:?}"))),
    }
    premultiply(&mut data);
    Ok(Pixels {
        width,
        height,
        data,
    })
}

fn decode_jpeg(file: impl BufRead + Seek, most: usize) -> Result<Pixels, Error> {
    let error = |e: zune_jpeg::errors::DecodeErrors| broken(&e);
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(file, options);
    decoder.decode_headers().map_err(error)?;
    let (width, height) = decoder.dimensions().ok_or("no size")?;
    let mut data = memory(width, height, most)?;
    if decoder.output_buffer_size() != Some(data.len()) {
        return Err("unexpected colors".into());
    }
    decoder.decode_into(&mut data).map_err(error)?;
    Ok(Pixels {
        width: width as u32,
        height: height as u32,
        data,
    })
}

fn decode_webp(file: impl BufRead + Seek, most: usize) -> Result<Pixels, Error> {
    let error = |e: image_webp::DecodingError| broken(&e);
    let mut decoder = WebPDecoder::new(file).map_err(error)?;
    decoder.set_memory_limit(most);
    let (width, height) = decoder.dimensions();
    let mut data = memory(width as usize, height as usize, most)?;
    let used = decoder.output_buffer_size().ok_or("no size")?;
    let buffer = data.get_mut(..used).ok_or("more bytes than pixels")?;
    decoder.read_image(buffer).map_err(error)?;
    if decoder.has_alpha() {
        premultiply(&mut data);
    } else {
        widen::<3>(&mut data, |[red, green, blue]| [red, green, blue, 255]);
    }
    Ok(Pixels {
        width,
        height,
        data,
    })
}

/// Makes 4 bytes of each `N` at the start of `data`. From the end, so that nothing is overwritten before it is read.
fn widen<const N: usize>(data: &mut [u8], pixel: impl Fn([u8; N]) -> [u8; 4]) {
    for i in (0..data.len() / 4).rev() {
        let from = data.get(i * N..).and_then(|d| d.first_chunk::<N>());
        let Some(wide) = from.map(|from| pixel(*from)) else {
            continue;
        };
        if let Some(to) = data.get_mut(i * 4..).and_then(|d| d.first_chunk_mut::<4>()) {
            *to = wide;
        }
    }
}

fn premultiply(data: &mut [u8]) {
    for pixel in data.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        if alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn png(colors: ColorType, data: &[u8]) -> Vec<u8> {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, 2, 1);
        encoder.set_color(colors);
        if colors == ColorType::Indexed {
            encoder.set_palette(vec![1, 2, 3, 200, 100, 50]);
            encoder.set_trns(vec![255, 51]);
        }
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        file
    }

    fn webp(colors: image_webp::ColorType, data: &[u8]) -> Vec<u8> {
        let mut file = Vec::new();
        let encoder = image_webp::WebPEncoder::new(&mut file);
        encoder.encode(data, 2, 1, colors).unwrap();
        file
    }

    fn pixels(file: &[u8]) -> Vec<u8> {
        let pixels = decode(Cursor::new(file), 1 << 20).unwrap();
        assert_eq!(
            pixels.data.len(),
            pixels.width as usize * pixels.height as usize * 4
        );
        pixels.data
    }

    #[test]
    fn all_kinds_of_colors() {
        // One opaque pixel, and one with an alpha of 20 % where there is one
        for (colors, data, expected) in [
            (
                ColorType::Rgb,
                &[1, 2, 3, 200, 100, 50][..],
                [200, 100, 50, 255],
            ),
            (
                ColorType::Rgba,
                &[1, 2, 3, 255, 200, 100, 50, 51],
                [40, 20, 10, 51],
            ),
            (ColorType::Indexed, &[0, 1], [40, 20, 10, 51]),
        ] {
            let all = [&[1, 2, 3, 255][..], &expected].concat();
            assert_eq!(pixels(&png(colors, data)), all, "{colors:?}");
        }
        assert_eq!(
            pixels(&png(ColorType::Grayscale, &[7, 200])),
            [7, 7, 7, 255, 200, 200, 200, 255]
        );
        assert_eq!(
            pixels(&png(ColorType::GrayscaleAlpha, &[7, 255, 200, 51])),
            [7, 7, 7, 255, 40, 40, 40, 51]
        );
        assert_eq!(
            pixels(&webp(image_webp::ColorType::Rgb8, &[1, 2, 3, 200, 100, 50])),
            [1, 2, 3, 255, 200, 100, 50, 255]
        );
        assert_eq!(
            pixels(&webp(
                image_webp::ColorType::Rgba8,
                &[1, 2, 3, 255, 200, 100, 50, 51]
            )),
            [1, 2, 3, 255, 40, 20, 10, 51]
        );
    }

    /// Each is 8x8 of one color, made by `ImageMagick`.
    #[test]
    fn all_kinds_of_jpeg() {
        for (file, [r, g, b]) in [
            (&include_bytes!("test/rgb.jpg")[..], [200, 100, 50]),
            (include_bytes!("test/progressive.jpg"), [200, 100, 50]),
            (include_bytes!("test/gray.jpg"), [120, 120, 120]),
            (include_bytes!("test/cmyk.jpg"), [200, 100, 50]),
        ] {
            let data = pixels(file);
            assert_eq!(data.len(), 8 * 8 * 4);
            for pixel in data.as_chunks::<4>().0 {
                for (is, wanted) in pixel.iter().zip([r, g, b, 255]) {
                    assert!(is.abs_diff(wanted) <= 4, "{pixel:?}, not {r} {g} {b}");
                }
            }
        }
    }

    #[test]
    fn broken_files_are_errors() {
        let mut huge = png(ColorType::Rgba, &[0; 8]);
        huge[16..24].copy_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0]);
        let whole = png(ColorType::Rgba, &[9; 8]);
        for file in [&b""[..], b"GIF89a", b"RIFF1234WEBP", &huge, &whole[..60]] {
            assert!(decode(Cursor::new(file), 1 << 20).is_err());
        }
        assert!(memory(1 << 16, 1 << 16, 512 << 20).is_err());
        assert!(memory(0, 5, 512 << 20).is_err());
        assert!(memory(1 << 32, 1 << 32, usize::MAX).is_err());
    }

    #[test]
    fn is_written_and_read_back_the_same() {
        // Every alpha with every color there can be with it
        let data: Vec<u8> = (0..=255)
            .flat_map(|alpha: u8| (0..=alpha).flat_map(move |c| [c, alpha - c, c / 2, alpha]))
            .collect();
        let pixels = Pixels {
            width: 257,
            height: 128,
            data,
        };
        let file = pixels.to_png().unwrap();
        assert!(self::pixels(&file) == pixels.data);
    }

    #[test]
    fn needs_no_more_memory_than_it_may() {
        let two = [
            png(ColorType::Rgb, &[0; 6]),
            webp(image_webp::ColorType::Rgb8, &[0; 6]),
        ];
        for file in &two {
            let error = decode(Cursor::new(file), 2 * 4 - 1).err().unwrap();
            assert!(matches!(error, Error::TooLarge { width: 2, .. }), "{error}");
            assert!(decode(Cursor::new(file), 2 * 4).is_ok());
        }
        let jpeg = include_bytes!("test/rgb.jpg");
        assert!(decode(Cursor::new(jpeg), 8 * 8 * 4 - 1).is_err());
        assert!(decode(Cursor::new(jpeg), 8 * 8 * 4).is_ok());
    }
}
