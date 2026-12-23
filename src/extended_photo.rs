//! Image formats and embedded previews not handled by the playback runtime.
use jxl_oxide::{AllocTracker, JxlImage, PixelFormat};
use openreadout_jpegxr::SampleType;
use std::{
    borrow::Cow,
    io::{BufWriter, Cursor, Read, Write},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};
use tempfile::NamedTempFile;
use ultrahdr_core::{
    ColorGamut,
    color::{gamut::convert_gamut, transfer::pq_oetf},
};

const INPUT_LIMIT: u64 = 128 * 1024 * 1024;
const OUTPUT_LIMIT: usize = 512 * 1024 * 1024;
static DECODER: Mutex<()> = Mutex::new(());

pub fn decode(path: &Path) -> Result<Option<NamedTempFile>, String> {
    decode_until(path, &AtomicBool::new(false))
}

pub fn local(path: &Path) -> bool {
    format(path).is_some()
}

enum Format {
    Xl,
    Xr,
    Farbfeld,
    Archive(&'static [&'static str]),
}

fn format(path: &Path) -> Option<Format> {
    if !path.is_absolute() {
        return None;
    }
    let ext = path.extension()?.to_str()?;
    match ext.to_ascii_lowercase().as_str() {
        "jxl" => Some(Format::Xl),
        "jxr" | "hdp" | "wdp" => Some(Format::Xr),
        "ff" => Some(Format::Farbfeld),
        "ora" => Some(Format::Archive(&[
            "mergedimage.png",
            "Thumbnails/thumbnail.png",
        ])),
        "kra" => Some(Format::Archive(&["mergedimage.png", "preview.png"])),
        "procreate" => Some(Format::Archive(&["QuickLook/Thumbnail.png"])),
        _ => None,
    }
}

pub fn decode_until(path: &Path, stop: &AtomicBool) -> Result<Option<NamedTempFile>, String> {
    let Some(format) = format(path) else {
        return Ok(None);
    };
    let _slot = DECODER.lock().map_err(|_| "Photo decoder unavailable.")?;
    active(stop)?;
    match format {
        Format::Xl => jpeg_xl(path, stop).map(Some),
        Format::Xr => jpeg_xr(path, stop).map(Some),
        Format::Farbfeld => farbfeld(path).map(Some),
        Format::Archive(names) => archive_preview(path, names, stop).map(Some),
    }
}

fn active(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Relaxed) {
        Err("Photo decode cancelled.".into())
    } else {
        Ok(())
    }
}

fn temporary(suffix: &str) -> std::io::Result<NamedTempFile> {
    tempfile::Builder::new()
        .prefix("coffee-")
        .suffix(suffix)
        .tempfile()
}

fn farbfeld(path: &Path) -> Result<NamedTempFile, String> {
    let input = crate::library::read_bounded(path, INPUT_LIMIT)
        .map_err(|error| format!("Farbfeld: {error}"))?;
    let (header, pixels) = input
        .split_at_checked(16)
        .ok_or("Missing Farbfeld header.")?;
    let width = u32::from_be_bytes(header[8..12].try_into().unwrap());
    let height = u32::from_be_bytes(header[12..16].try_into().unwrap());
    if &header[..8] != b"farbfeld"
        || !crate::hdr_photo::within_limit(width, height)
        || u64::from(width) * u64::from(height) * 8 != pixels.len() as u64
    {
        return Err("Invalid Farbfeld dimensions or pixel data.".into());
    }
    let file = temporary(".png").map_err(|e| format!("Farbfeld preview: {e}"))?;
    let mut png = png::Encoder::new(BufWriter::new(file.as_file()), width, height);
    png.set_depth(png::BitDepth::Sixteen);
    png.set_color(png::ColorType::Rgba);
    png.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    png.write_header()
        .and_then(|mut png| {
            png.write_image_data(pixels)?;
            png.finish()
        })
        .map_err(|e| format!("Farbfeld preview: {e}"))?;
    Ok(file)
}

fn archive_preview(
    path: &Path,
    names: &[&str],
    stop: &AtomicBool,
) -> Result<NamedTempFile, String> {
    let error = |e: &dyn std::fmt::Display| format!("Image preview: {e}");
    let input = crate::library::read_bounded(path, INPUT_LIMIT).map_err(|e| error(&e))?;
    let mut zip = zip::ZipArchive::new(Cursor::new(input)).map_err(|e| error(&e))?;
    // Read a named composite only. Never extract arbitrary archive members or
    // treat project layers, scripts, or external references as content to load.
    const PREVIEW_LIMIT: u64 = 64 * 1024 * 1024;
    for name in names {
        let Ok(member) = zip.by_name(name) else {
            continue;
        };
        if member.size() > PREVIEW_LIMIT || !member.is_file() {
            continue;
        }
        let mut data = Vec::new();
        member
            .take(PREVIEW_LIMIT + 1)
            .read_to_end(&mut data)
            .map_err(|e| error(&e))?;
        active(stop)?;
        if data.len() as u64 > PREVIEW_LIMIT {
            continue;
        }
        let Ok(png) = png::Decoder::new(Cursor::new(&data)).read_info() else {
            continue;
        };
        let info = png.info();
        if !crate::hdr_photo::within_limit(info.width, info.height) {
            continue;
        }
        let mut file = temporary(".png").map_err(|e| error(&e))?;
        file.write_all(&data).map_err(|e| error(&e))?;
        return Ok(file);
    }
    Err("No usable embedded PNG preview in this image project.".into())
}

fn jpeg_xl(path: &Path, stop: &AtomicBool) -> Result<NamedTempFile, String> {
    let io = |error| format!("JPEG XL: {error}");
    let png_error = |error| format!("JPEG XL preview: {error}");
    let input = crate::library::read_bounded(path, INPUT_LIMIT).map_err(io)?;
    let image = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(OUTPUT_LIMIT))
        .read(input.as_slice())
        .map_err(|error| format!("JPEG XL: {error}"))?;
    drop(input);
    let (width, height) = (image.width(), image.height());
    let count = image.num_loaded_keyframes();
    let format = image.pixel_format();
    let animation = image
        .image_header()
        .metadata
        .animation
        .as_ref()
        .filter(|_| count > 1);
    if !image.is_loading_done() || count == 0 || !crate::hdr_photo::within_limit(width, height) {
        return Err("JPEG XL is incomplete or exceeds the decoded size limit.".into());
    }
    let mut info = png::Info::with_size(width, height);
    info.color_type = match format {
        PixelFormat::Gray => png::ColorType::Grayscale,
        PixelFormat::Graya => png::ColorType::GrayscaleAlpha,
        PixelFormat::Rgb => png::ColorType::Rgb,
        PixelFormat::Rgba => png::ColorType::Rgba,
        _ => return Err("JPEG XL: CMYK needs an external decoder.".into()),
    };
    let cicp = image.rendered_cicp();
    let hdr = cicp.is_some_and(|tag| matches!(tag[1], 16 | 18));
    let deep = hdr || image.image_header().metadata.bit_depth.bits_per_sample() > 8;
    if deep {
        info.bit_depth = png::BitDepth::Sixteen;
    }
    if !hdr {
        let profile = image.rendered_icc();
        if !profile.is_empty() && profile.len() <= 4 * 1024 * 1024 {
            info.icc_profile = Some(Cow::Owned(profile));
        }
    }
    let samples = width as usize * height as usize * format.channels();
    if samples
        .checked_mul(if deep { 2 } else { 1 })
        .and_then(|n| n.checked_mul(count))
        .is_none_or(|n| n > OUTPUT_LIMIT)
        || count > 512
    {
        return Err("JPEG XL animation exceeds the decoded size limit.".into());
    }
    let file = temporary(if animation.is_some() { ".apng" } else { ".png" }).map_err(io)?;
    let mut encoder =
        png::Encoder::with_info(BufWriter::new(file.as_file()), info).map_err(png_error)?;
    encoder.set_compression(png::Compression::Fast);
    if let Some(animation) = animation {
        encoder
            .set_animated(count as u32, animation.num_loops)
            .map_err(png_error)?;
    }
    let mut png = encoder.write_header().map_err(png_error)?;
    if let Some([primaries, transfer, _, _]) = cicp.filter(|_| hdr) {
        png.write_chunk(png::chunk::cICP, &[primaries, transfer, 0, 1])
            .map_err(png_error)?;
    }
    let row_samples = width as usize * format.channels();
    let mut frame = Vec::new();
    let mut sixteen = vec![0_u16; if deep { row_samples } else { 0 }];
    for index in 0..count {
        active(stop)?;
        let rendered = image
            .render_frame(index)
            .map_err(|e| format!("JPEG XL frame: {e}"))?;
        if let Some(animation) = animation {
            let delay = jxl_delay(
                rendered.duration(),
                animation.tps_numerator,
                animation.tps_denominator,
            );
            png.set_frame_delay(delay.0, delay.1).map_err(png_error)?;
        }
        let mut pixels = rendered.stream();
        if (pixels.width(), pixels.height(), pixels.channels())
            != (width, height, format.channels() as u32)
        {
            return Err("JPEG XL returned an unexpected frame layout.".into());
        }
        if deep {
            frame.clear();
            frame.reserve(samples * 2);
            for _ in 0..height {
                if pixels.write_to_buffer(&mut sixteen) != row_samples {
                    return Err("JPEG XL returned an incomplete frame.".into());
                }
                for sample in &sixteen {
                    frame.extend_from_slice(&sample.to_be_bytes());
                }
            }
        } else {
            frame.resize(samples, 0);
            if pixels.write_to_buffer(&mut frame) != samples {
                return Err("JPEG XL returned an incomplete frame.".into());
            }
        }
        png.write_image_data(&frame).map_err(png_error)?;
    }
    png.finish().map_err(png_error)?;
    Ok(file)
}

fn jxl_delay(ticks: u32, num: u32, den: u32) -> (u16, u16) {
    let a = u64::from(ticks) * u64::from(den);
    let b = u64::from(num);
    if a == 0 || b == 0 {
        return (1, 100);
    }
    // Keep an exact duration when it fits the APNG rational fields.
    let (mut x, mut y) = (a, b);
    while y != 0 {
        (x, y) = (y, x % y);
    }
    if let (Ok(a), Ok(b)) = (u16::try_from(a / x), u16::try_from(b / x)) {
        return (a, b);
    }
    let seconds = a as f64 / b as f64;
    if seconds < 65.535 {
        ((seconds * 1000.0).round().max(1.0) as u16, 1000)
    } else {
        (seconds.round() as u16, 1)
    }
}

fn jpeg_xr(path: &Path, stop: &AtomicBool) -> Result<NamedTempFile, String> {
    let input =
        crate::library::read_bounded(path, INPUT_LIMIT).map_err(|e| format!("JPEG XR: {e}"))?;
    let picture =
        openreadout_jpegxr::decode(&input, OUTPUT_LIMIT).map_err(|e| format!("JPEG XR: {e}"))?;
    drop(input);
    if !crate::hdr_photo::within_limit(picture.width, picture.height)
        || !matches!(picture.channels, 1 | 3)
    {
        return Err("JPEG XR size or channel layout is unsupported.".into());
    }
    let hdr = matches!(picture.sample, SampleType::F16 | SampleType::F32);
    if !hdr && !matches!(picture.sample, SampleType::U8 | SampleType::U16) {
        return Err("JPEG XR: unsupported fixed-point pixel format.".into());
    }
    let png_error = |error| format!("JPEG XR preview: {error}");
    let file = temporary(".png").map_err(|e| format!("JPEG XR: {e}"))?;
    let mut encoder = png::Encoder::new(
        BufWriter::new(file.as_file()),
        picture.width,
        picture.height,
    );
    encoder.set_color(if picture.channels == 3 || hdr {
        png::ColorType::Rgb
    } else {
        png::ColorType::Grayscale
    });
    encoder.set_depth(if picture.sample == SampleType::U8 {
        png::BitDepth::Eight
    } else {
        png::BitDepth::Sixteen
    });
    if !hdr {
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    }
    encoder.set_compression(png::Compression::Fast);
    let mut png = encoder.write_header().map_err(png_error)?;
    if hdr {
        png.write_chunk(png::chunk::cICP, &[9, 16, 0, 1])
            .map_err(png_error)?;
    }
    let mut png_stream = png.stream_writer().map_err(png_error)?;
    let step = picture.sample.bytes();
    let channels = picture.channels as usize;
    let pitch = picture.width as usize * channels * step;
    if picture.data.len() != pitch * picture.height as usize {
        return Err("JPEG XR returned an invalid pixel buffer.".into());
    }
    let order = if picture.bgr { [2, 1, 0] } else { [0, 1, 2] };
    let mut row = Vec::with_capacity(picture.width as usize * 6);
    for data in picture.data.chunks_exact(pitch) {
        active(stop)?;
        row.clear();
        for pixel in data.chunks_exact(channels * step) {
            let component = |i: usize| &pixel[order[i.min(channels - 1)] * step..][..step];
            if hdr {
                let linear = [0, 1, 2].map(|i| {
                    let value = match picture.sample {
                        SampleType::F16 => half::f16::from_bits(u16::from_le_bytes(
                            component(i).try_into().unwrap(),
                        ))
                        .to_f32(),
                        _ => f32::from_le_bytes(component(i).try_into().unwrap()),
                    };
                    if value.is_finite() { value } else { 0.0 }
                });
                // Floating-point Windows JPEG XR screenshots are linear scRGB
                // (1.0 = 80 nits). Widen the primaries before clipping negatives.
                for value in convert_gamut(linear, ColorGamut::Bt709, ColorGamut::Bt2020) {
                    let pq = pq_oetf((value * (80.0 / 10_000.0)).clamp(0.0, 1.0));
                    row.extend_from_slice(&((pq * 65535.0).round() as u16).to_be_bytes());
                }
            } else {
                for i in 0..channels {
                    row.extend(component(i).iter().rev());
                }
            }
        }
        png_stream
            .write_all(&row)
            .map_err(|e| format!("JPEG XR preview: {e}"))?;
    }
    png_stream.finish().map_err(png_error)?;
    png.finish().map_err(png_error)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    #[test]
    fn jpeg_xl_keeps_animation_timing_and_pixel_changes() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/animated.jxl");
        let preview = decode(&fixture).unwrap().unwrap();
        let mut reader = png::Decoder::new(BufReader::new(preview.reopen().unwrap()))
            .read_info()
            .unwrap();
        let animation = reader.info().animation_control.unwrap();
        assert_eq!((animation.num_frames, animation.num_plays), (3, 0));
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        let mut colors = Vec::new();
        for _ in 0..3 {
            reader.next_frame(&mut buffer).unwrap();
            colors.push(buffer[..3].to_vec());
            let timing = reader.info().frame_control.unwrap();
            assert_eq!(u32::from(timing.delay_num) * 4, u32::from(timing.delay_den));
        }
        assert_eq!(
            colors,
            [vec![220, 50, 45], vec![95, 185, 20], vec![35, 40, 210]]
        );
    }

    #[test]
    fn jpeg_xr_float_frames_keep_highlights_as_tagged_pq() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scrgb.jxr");
        let preview = decode(&fixture).unwrap().unwrap();
        let mut reader = png::Decoder::new(BufReader::new(preview.reopen().unwrap()))
            .read_info()
            .unwrap();
        let coding = reader.info().coding_independent_code_points.unwrap();
        assert_eq!((coding.color_primaries, coding.transfer_function), (9, 16));
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut buffer).unwrap();
        assert_eq!(
            (frame.width, frame.height, frame.bit_depth),
            (32, 24, png::BitDepth::Sixteen)
        );
        let red = |x: usize| u16::from_be_bytes([buffer[x * 6], buffer[x * 6 + 1]]);
        assert!(red(30) > red(1) + 10_000);
    }
}
