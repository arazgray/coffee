//! Reconstruct a gain-mapped still and pass it to libmpv as a tagged PQ PNG.
use image::{
    DynamicImage, ImageDecoder, RgbaImage, codecs::jpeg::JpegDecoder, metadata::Orientation,
};
use moxcms::{ColorProfile, Layout};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
};
use tempfile::NamedTempFile;
use ultrahdr_core::{
    ColorGamut, ColorTransfer, GainMap, GainMapMetadata, HdrOutputFormat, Iso21496Format,
    PixelFormat, RawImage, Unstoppable, gainmap::apply::apply_gainmap,
    metadata::iso21496::parse_iso21496,
};

pub const PIXEL_LIMIT: u64 = 64 * 1024 * 1024;
const FILE_LIMIT: u64 = 128 * 1024 * 1024;
const ISO: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";

pub fn maybe_jpeg(path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["jpg", "jpeg", "jpe", "jfif"]
                    .iter()
                    .any(|e| ext.eq_ignore_ascii_case(e))
            })
        && path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= FILE_LIMIT)
        && File::open(path)
            .is_ok_and(|file| jpeg_has_gain_map_header(BufReader::new(file)).unwrap_or(false))
}

fn jpeg_has_gain_map_header(mut file: impl Read + Seek) -> std::io::Result<bool> {
    let mut tag = [0; 2];
    file.read_exact(&mut tag)?;
    if tag != [0xff, 0xd8] {
        return Ok(false);
    }
    for _ in 0..128 {
        file.read_exact(&mut tag)?;
        if tag[0] != 0xff || matches!(tag[1], 0xda | 0xd9) {
            break;
        }
        if tag[1] == 0xff {
            file.seek(SeekFrom::Current(-1))?;
            continue;
        }
        let marker = tag[1];
        file.read_exact(&mut tag)?;
        let size = i64::from(u16::from_be_bytes(tag)) - 2;
        if size < 0 {
            break;
        }
        if marker == 0xe2 && size >= 4 {
            let mut prefix = [0; 4];
            file.read_exact(&mut prefix)?;
            if &prefix == b"MPF\0" || &prefix == &ISO[..4] {
                return Ok(true);
            }
            file.seek(SeekFrom::Current(size - 4))?;
        } else {
            file.seek(SeekFrom::Current(size))?;
        }
    }
    Ok(false)
}

pub fn jpeg(path: &Path) -> Result<Option<NamedTempFile>, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(reason)?
        .take(FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(reason)?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Ok(None);
    }
    let container = ultrahdr_rs::Decoder::new(&bytes).map_err(reason)?;
    let Some(map_bytes) = container.gainmap_jpeg() else {
        return Ok(None);
    };
    let metadata = ultrahdr_rs::container::scan_segments(map_bytes)
        .iter()
        .find_map(|s| s.data.strip_prefix(ISO))
        .and_then(|data| parse_iso21496(data, Iso21496Format::JpegApp2).ok())
        .or_else(|| container.metadata().cloned());
    let Some(metadata) = metadata else {
        // MPF alone means a multi-picture JPEG, not necessarily a gain map.
        return Ok(None);
    };
    if !supported(&metadata) {
        return Ok(None);
    }
    let Some(base) = container.primary_jpeg() else {
        return Ok(None);
    };
    let (base, profile, orientation) = jpeg_pixels(base)?;
    let (map, alternate, _) = jpeg_pixels(map_bytes)?;
    let (w, h) = (base.width(), base.height());
    let (map_w, map_h) = (map.width(), map.height());
    let gray = map.color().channel_count() == 1;
    let map = GainMap {
        width: map_w,
        height: map_h,
        channels: if gray { 1 } else { 3 },
        data: if gray {
            map.into_luma8().into_raw()
        } else {
            map.into_rgb8().into_raw()
        },
    };
    render(
        (w, h),
        base.into_rgb8().into_raw(),
        profile.unwrap_or_else(ColorProfile::new_srgb),
        alternate.map(|p| nearest_gamut(&p)),
        map,
        &metadata,
        orientation,
    )
    .map(Some)
}

fn jpeg_pixels(data: &[u8]) -> Result<(DynamicImage, Option<ColorProfile>, Orientation), String> {
    let mut decoder = JpegDecoder::new(Cursor::new(data)).map_err(reason)?;
    let (w, h) = decoder.dimensions();
    if !within_limit(w, h) {
        return Err("HDR photo exceeds the decode limit.".into());
    }
    let orientation = decoder.orientation().map_err(reason)?;
    let profile = decoder
        .icc_profile()
        .map_err(reason)?
        .map(|data| ColorProfile::new_from_slice(&data).map_err(reason))
        .transpose()?;
    let image = DynamicImage::from_decoder(decoder).map_err(reason)?;
    Ok((image, profile, orientation))
}

pub fn within_limit(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && u64::from(w) * u64::from(h) <= PIXEL_LIMIT
}

pub fn supported(metadata: &GainMapMetadata) -> bool {
    !metadata.backward_direction
        && metadata.base_hdr_headroom <= 0.01
        && (0.0..=6.0).contains(&metadata.alternate_hdr_headroom)
        && metadata.validate().is_ok()
        && metadata
            .gain_map_min
            .iter()
            .chain(&metadata.gain_map_max)
            .all(|x| x.abs() <= 16.0)
        && metadata
            .base_offset
            .iter()
            .chain(&metadata.alternate_offset)
            .all(|x| x.abs() <= 2.0)
}

pub fn gamut_from_cicp(code: i32) -> Option<ColorGamut> {
    match code {
        1 => Some(ColorGamut::Bt709),
        9 => Some(ColorGamut::Bt2020),
        12 => Some(ColorGamut::DisplayP3),
        _ => None,
    }
}

pub fn profile_for(gamut: ColorGamut, srgb_transfer: bool) -> ColorProfile {
    let mut profile = match gamut {
        ColorGamut::Bt709 => ColorProfile::new_srgb(),
        ColorGamut::DisplayP3 => ColorProfile::new_display_p3(),
        ColorGamut::Bt2020 => ColorProfile::new_bt2020(),
    };
    let curve = if srgb_transfer {
        ColorProfile::new_srgb().red_trc
    } else {
        ColorProfile::new_bt2020().red_trc // BT.709-family SDR transfer
    };
    profile.red_trc = curve.clone();
    profile.green_trc = curve.clone();
    profile.blue_trc = curve;
    profile.cicp = None;
    profile
}

fn nearest_gamut(profile: &ColorProfile) -> ColorGamut {
    let delta = |gamut| {
        let p = profile_for(gamut, true);
        [
            (profile.red_colorant, p.red_colorant),
            (profile.green_colorant, p.green_colorant),
            (profile.blue_colorant, p.blue_colorant),
        ]
        .into_iter()
        .map(|(a, b)| (a.x - b.x).abs() + (a.y - b.y).abs() + (a.z - b.z).abs())
        .sum::<f64>()
    };
    [ColorGamut::Bt709, ColorGamut::DisplayP3, ColorGamut::Bt2020]
        .into_iter()
        .min_by(|&a, &b| delta(a).total_cmp(&delta(b)))
        .unwrap_or_default()
}

pub fn render(
    (width, height): (u32, u32),
    rgb: Vec<u8>,
    base: ColorProfile,
    alternate: Option<ColorGamut>,
    map: GainMap,
    metadata: &GainMapMetadata,
    orientation: Orientation,
) -> Result<NamedTempFile, String> {
    let gamut = if metadata.use_base_color_space {
        nearest_gamut(&base)
    } else {
        alternate.ok_or("HDR gain map has no supported alternate color space.")?
    };
    let transform = base
        .create_transform_8bit(
            Layout::Rgb,
            &profile_for(gamut, true),
            Layout::Rgb,
            Default::default(),
        )
        .map_err(reason)?;
    let mut corrected = vec![0; rgb.len()];
    transform.transform(&rgb, &mut corrected).map_err(reason)?;
    drop(rgb);
    let base = RawImage::from_data(
        width,
        height,
        PixelFormat::Rgb8,
        gamut,
        ColorTransfer::Srgb,
        corrected,
    )
    .map_err(reason)?;
    // Reconstruct to the photo's authored peak; mpv handles display tone mapping.
    let boost = metadata.alternate_hdr_headroom.exp2() as f32;
    let hdr = apply_gainmap(
        &base,
        &map,
        metadata,
        boost,
        HdrOutputFormat::Pq1010102,
        Unstoppable,
    )
    .map_err(reason)?;
    drop(base);
    let packed =
        RgbaImage::from_raw(width, height, hdr.data).ok_or("Invalid HDR decoder output.")?;
    // Treat packed PQ words as opaque groups of four bytes while orienting them.
    let mut packed = DynamicImage::ImageRgba8(packed);
    packed.apply_orientation(orientation);
    let packed = packed.into_rgba8();

    let mut info = png::Info::with_size(packed.width(), packed.height());
    info.color_type = png::ColorType::Rgb;
    info.bit_depth = png::BitDepth::Sixteen;
    let primaries = match gamut {
        ColorGamut::Bt709 => 1,
        ColorGamut::Bt2020 => 9,
        ColorGamut::DisplayP3 => 12,
    };
    let file = tempfile::Builder::new()
        .prefix("coffee-")
        .suffix(".png")
        .tempfile()
        .map_err(reason)?;
    let mut encoder =
        png::Encoder::with_info(BufWriter::new(file.as_file()), info).map_err(reason)?;
    encoder.set_compression(png::Compression::Fast);
    let mut png = encoder.write_header().map_err(reason)?;
    // png 0.18 exposes cICP in Info for reading, but doesn't encode it.
    // ST 2084 transfer, RGB identity matrix, full range.
    png.write_chunk(png::chunk::cICP, &[primaries, 16, 0, 1])
        .map_err(reason)?;
    let mut stream = png.stream_writer().map_err(reason)?;
    let mut line = Vec::with_capacity(packed.width() as usize * 6);
    for row in packed.as_raw().chunks_exact(packed.width() as usize * 4) {
        line.clear();
        for pixel in row.as_chunks::<4>().0 {
            let word = u32::from_le_bytes(*pixel);
            for shift in [0, 10, 20] {
                let ten = (word >> shift) & 1023;
                let sixteen = ((ten * 65535 + 511) / 1023) as u16;
                line.extend_from_slice(&sixteen.to_be_bytes());
            }
        }
        stream.write_all(&line).map_err(reason)?;
    }
    stream.finish().map_err(reason)?;
    png.finish().map_err(reason)?;
    Ok(file)
}

fn reason(error: impl std::fmt::Display) -> String {
    format!("HDR photo: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
    use ultrahdr_core::GainMapEncodingFormat;

    fn jpeg_bytes(w: u32, h: u32, value: u8, color: ExtendedColorType) -> Vec<u8> {
        let mut bytes = Vec::new();
        let bands = usize::from(color == ExtendedColorType::Rgb8) * 2 + 1;
        JpegEncoder::new_with_quality(&mut bytes, 95)
            .encode(&vec![value; w as usize * h as usize * bands], w, h, color)
            .unwrap();
        bytes
    }

    #[test]
    fn jpeg_gain_maps_reconstruct_highlights_and_signal_pq() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("highlights.jpg");
        let base = jpeg_bytes(16, 8, 255, ExtendedColorType::Rgb8);
        std::fs::write(&source, &base).unwrap();
        assert!(!maybe_jpeg(&source));
        let mut metadata = GainMapMetadata::default();
        metadata.alternate_hdr_headroom = 2.0;
        metadata.gain_map_max = [2.0; 3];
        let map = jpeg_bytes(8, 4, 255, ExtendedColorType::L8);
        for format in [GainMapEncodingFormat::Xmp, GainMapEncodingFormat::Iso21496] {
            let bytes = ultrahdr_rs::encode_ultrahdr_with_format(
                &base,
                &map,
                &metadata,
                ColorGamut::Bt709,
                format,
            )
            .unwrap();
            std::fs::write(&source, bytes).unwrap();
            assert!(maybe_jpeg(&source));
            let rendered = jpeg(&source).unwrap().unwrap();
            let mut reader = png::Decoder::new(BufReader::new(rendered.reopen().unwrap()))
                .read_info()
                .unwrap();
            let icp = reader.info().coding_independent_code_points.unwrap();
            assert_eq!(icp.transfer_function, 16);
            assert_eq!(icp.color_primaries, 1);
            let mut data = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut data).unwrap();
            assert_eq!((info.width, info.height), (16, 8));
            assert_eq!(info.bit_depth, png::BitDepth::Sixteen);
            // PQ-encoded SDR white (203 nits) is around 38,000. The gain
            // map pushes these white pixels to roughly 812 nits.
            let sample = u16::from_be_bytes([data[0], data[1]]);
            assert!((46_000..=50_000).contains(&sample), "{sample}");
        }
    }
}
