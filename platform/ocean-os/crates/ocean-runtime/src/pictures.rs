//! Makes a picture smaller in pixels.

use base64::Engine as _;
use ocean_protocol::pictures::{picture_size, MAX_PICTURE_SIDE};

/// Largest decoded picture worth reading: a photo of 48 megapixels fits.
const MAX_DECODED_BYTES: usize = 192 * 1024 * 1024;

/// The base64 PNG or JPEG `data` scaled down in its own format, so that a chat
/// with many pictures can still send it. `None` when it is small enough already
/// or cannot be read.
pub fn within_picture_side(data: &str) -> Option<String> {
    let base64 = base64::engine::general_purpose::STANDARD;
    let picture = base64.decode(data).ok()?;
    let (width, height) = picture_size(&picture)?;
    if width.max(height) <= MAX_PICTURE_SIDE {
        return None;
    }
    let smaller = if picture.starts_with(&[0xFF, 0xD8]) {
        smaller_jpeg(&picture)
    } else {
        smaller_png(&picture)
    }?;
    Some(base64.encode(smaller))
}

/// The pixels of a PNG, 8 bits for each sample.
pub(crate) fn decode_png(png: &[u8], max_bytes: usize) -> Option<(Vec<u8>, png::OutputInfo)> {
    let mut decoder = png::Decoder::new(png);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    if reader.output_buffer_size() > max_bytes {
        return None;
    }
    let mut pixels = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut pixels).ok()?;
    pixels.truncate(frame.buffer_size());
    Some((pixels, frame))
}

fn smaller_png(png: &[u8]) -> Option<Vec<u8>> {
    let (pixels, frame) = decode_png(png, MAX_DECODED_BYTES)?;
    let samples = frame.color_type.samples();
    let (pixels, [width, height]) = scale_down(&pixels, [frame.width, frame.height], samples);
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(frame.color_type);
    encoder.set_depth(frame.bit_depth);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&pixels).ok()?;
    writer.finish().ok()?;
    Some(out)
}

fn smaller_jpeg(jpeg: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = jpeg_decoder::Decoder::new(jpeg);
    decoder.set_max_decoding_buffer_size(MAX_DECODED_BYTES);
    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    let color = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => jpeg_encoder::ColorType::Luma,
        jpeg_decoder::PixelFormat::RGB24 => jpeg_encoder::ColorType::Rgb,
        _ => return None,
    };
    let samples = info.pixel_format.pixel_bytes();
    let size = [info.width.into(), info.height.into()];
    let (pixels, [width, height]) = scale_down(&pixels, size, samples);
    let mut out = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut out, 85);
    // A phone writes there which side of the photo is up.
    if let Some(exif) = decoder.exif_data() {
        let segment = [b"Exif\0\0", exif].concat();
        encoder.add_app_segment(1, &segment).ok()?;
    }
    let (width, height) = (width.try_into().ok()?, height.try_into().ok()?);
    encoder.encode(&pixels, width, height, color).ok()?;
    Some(out)
}

/// Scales so that the longer side is [`MAX_PICTURE_SIDE`]. Each new pixel is the
/// average of those that it covers.
fn scale_down(pixels: &[u8], size: [u32; 2], samples: usize) -> (Vec<u8>, [u32; 2]) {
    let longest = u64::from(size[0].max(size[1]));
    let new_size = size.map(|side| {
        let side = u64::from(side) * u64::from(MAX_PICTURE_SIDE) / longest;
        side.max(1) as u32
    });
    let [width, height] = size.map(|side| side as usize);
    let [new_width, new_height] = new_size.map(|side| side as usize);
    let covered =
        |at: usize, from: usize, to: usize| at * from / to..((at + 1) * from).div_ceil(to);
    let mut out = Vec::with_capacity(new_width * new_height * samples);
    for y in 0..new_height {
        let rows = covered(y, height, new_height);
        for x in 0..new_width {
            let columns = covered(x, width, new_width);
            let count = rows.len() * columns.len();
            for sample in 0..samples {
                let sum: usize = rows
                    .clone()
                    .flat_map(|row| columns.clone().map(move |column| row * width + column))
                    .map(|pixel| usize::from(pixels[pixel * samples + sample]))
                    .sum();
                out.push((sum / count) as u8);
            }
        }
    }
    (out, new_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u32 = 4_000;
    const HEIGHT: u32 = 40;

    /// Black on the left and white on the right.
    fn pixels(samples: usize) -> Vec<u8> {
        (0..HEIGHT * WIDTH)
            .flat_map(|at| vec![if at % WIDTH < WIDTH / 2 { 0 } else { 255 }; samples])
            .collect()
    }

    fn png(color: png::ColorType, width: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, HEIGHT);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let length = (width * HEIGHT) as usize * color.samples();
        writer
            .write_image_data(&pixels(color.samples())[..length])
            .unwrap();
        writer.finish().unwrap();
        out
    }

    fn smaller(picture: &[u8]) -> Option<Vec<u8>> {
        let base64 = base64::engine::general_purpose::STANDARD;
        let data = within_picture_side(&base64.encode(picture))?;
        Some(base64.decode(data).unwrap())
    }

    fn check_halves(pixels: &[u8], samples: usize) {
        let row = &pixels[..3_000 * samples];
        assert!(row[..1_480 * samples].iter().all(|&value| value < 8));
        assert!(row[1_520 * samples..].iter().all(|&value| value > 247));
    }

    #[test]
    fn a_wide_png_is_scaled_and_keeps_its_colors() {
        for color in [
            png::ColorType::Rgb,
            png::ColorType::Rgba,
            png::ColorType::Grayscale,
        ] {
            let small = smaller(&png(color, WIDTH)).unwrap();
            let (pixels, frame) = decode_png(&small, usize::MAX).unwrap();
            assert_eq!((frame.width, frame.height), (3_000, 30));
            assert_eq!(frame.color_type, color);
            check_halves(&pixels, color.samples());
        }
    }

    #[test]
    fn a_wide_photo_is_scaled_and_keeps_its_way_up() {
        let exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let mut photo = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut photo, 90);
        encoder.add_app_segment(1, exif).unwrap();
        let color = jpeg_encoder::ColorType::Rgb;
        encoder
            .encode(&pixels(3), WIDTH as u16, HEIGHT as u16, color)
            .unwrap();
        let small = smaller(&photo).unwrap();
        assert_eq!(picture_size(&small), Some((3_000, 30)));
        let mut decoder = jpeg_decoder::Decoder::new(&small[..]);
        check_halves(&decoder.decode().unwrap(), 3);
        assert_eq!(decoder.exif_data(), Some(&exif[6..]));
    }

    #[test]
    fn a_small_or_unreadable_picture_stays_as_it_is() {
        assert_eq!(smaller(&png(png::ColorType::Rgb, 3_000)), None);
        let whole = png(png::ColorType::Rgb, WIDTH);
        assert_eq!(smaller(&whole[..whole.len() / 2]), None);
        assert_eq!(smaller(b"GIF89a\xff\xff\xff\xff"), None);
        assert_eq!(within_picture_side("not base64"), None);
    }
}
