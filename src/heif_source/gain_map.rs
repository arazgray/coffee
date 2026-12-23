//! Resolve the two images and the small ISO 21496-1 `tmap` payload.
//! Libheif still owns all pixel decoding and container security limits.
use ultrahdr_core::{GainMapMetadata, Iso21496Format, metadata::iso21496::parse_iso21496};

pub(super) struct GainItem {
    pub base: u32,
    pub map: u32,
    pub alternate_primaries: Option<u16>,
    pub metadata: GainMapMetadata,
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (a, b) = input.split_at_checked(n)?;
    *input = b;
    Some(a)
}

fn number(input: &mut &[u8], bytes: usize) -> Option<u64> {
    if bytes > 8 {
        return None;
    }
    Some(
        take(input, bytes)?
            .iter()
            .fold(0, |n, &b| (n << 8) | u64::from(b)),
    )
}

fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let length = number(&mut data, 4)?;
        let kind = take(&mut data, 4)?.try_into().ok()?;
        let size = match length {
            0 => data.len() as u64,
            1 => number(&mut data, 8)?.checked_sub(16)?,
            n => n.checked_sub(8)?,
        };
        Some((kind, take(&mut data, size.try_into().ok()?)?))
    })
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).find(|(k, _)| *k == kind).map(|(_, b)| b)
}

fn full(data: &[u8]) -> Option<(u8, u32, &[u8])> {
    let [version, a, b, c] = *data.first_chunk::<4>()?;
    Some((version, u32::from_be_bytes([0, a, b, c]), &data[4..]))
}

pub(super) fn find(data: &[u8]) -> Option<GainItem> {
    let (0, _, meta) = full(child(data, b"meta")?)? else {
        return None;
    };
    let (p_version, _, mut primary) = full(child(meta, b"pitm")?)?;
    let primary = number(&mut primary, if p_version == 0 { 2 } else { 4 })? as u32;
    let (i_version, _, mut items) = full(child(meta, b"iinf")?)?;
    take(&mut items, if i_version == 0 { 2 } else { 4 })?;
    let (ref_version, _, refs) = full(child(meta, b"iref")?)?;
    let ref_width = match ref_version {
        0 => 2,
        1 => 4,
        _ => return None,
    };
    for (kind, item) in boxes(items) {
        if kind != b"infe" {
            continue;
        }
        let Some((version @ (2 | 3), _, mut item)) = full(item) else {
            continue;
        };
        let id = number(&mut item, if version == 2 { 2 } else { 4 })? as u32;
        if take(&mut item, 2)? != [0, 0] || take(&mut item, 4)? != b"tmap" {
            continue;
        }
        for (_, mut reference) in boxes(refs).filter(|(k, _)| *k == b"dimg") {
            if number(&mut reference, ref_width)? != u64::from(id)
                || number(&mut reference, 2)? != 2
            {
                continue;
            }
            let base = number(&mut reference, ref_width)? as u32;
            let map = number(&mut reference, ref_width)? as u32;
            if (primary != id && primary != base) || map == base {
                continue;
            }
            let payload = item_data(meta, data, id)?;
            let metadata = parse_iso21496(&payload, Iso21496Format::AvifTmap).ok()?;
            return Some(GainItem {
                base,
                map,
                alternate_primaries: primaries(meta, id),
                metadata,
            });
        }
    }
    None
}

fn item_data(meta: &[u8], file: &[u8], id: u32) -> Option<Vec<u8>> {
    let (version @ (0..=2), _, mut entries) = full(child(meta, b"iloc")?)? else {
        return None;
    };
    let sizes = take(&mut entries, 2)?;
    let (offset_len, length_len, base_len, index_len) = (
        (sizes[0] >> 4) as usize,
        (sizes[0] & 15) as usize,
        (sizes[1] >> 4) as usize,
        if version > 0 {
            (sizes[1] & 15) as usize
        } else {
            0
        },
    );
    let id_len = if version < 2 { 2 } else { 4 };
    let count = number(&mut entries, id_len)?;
    for _ in 0..count {
        let item = number(&mut entries, id_len)?;
        let method = if version > 0 {
            number(&mut entries, 2)?
        } else {
            0
        };
        let reference = number(&mut entries, 2)?;
        let base = number(&mut entries, base_len)?;
        let extents = number(&mut entries, 2)?;
        if item != u64::from(id) {
            let skip = (offset_len + length_len + index_len) * extents as usize;
            take(&mut entries, skip)?;
            continue;
        }
        if reference != 0 || !(1..=16).contains(&extents) {
            return None;
        }
        let source = match method {
            0 => file,
            1 => child(meta, b"idat")?,
            _ => return None,
        };
        let mut payload = Vec::new();
        for _ in 0..extents {
            take(&mut entries, index_len)?;
            let offset = base.checked_add(number(&mut entries, offset_len)?)?;
            let length = number(&mut entries, length_len)?;
            if length == 0 || length > 1024 || payload.len() + length as usize > 1024 {
                return None;
            }
            let start: usize = offset.try_into().ok()?;
            let end = start.checked_add(length as usize)?;
            payload.extend_from_slice(source.get(start..end)?);
        }
        return Some(payload);
    }
    None
}

fn primaries(meta: &[u8], id: u32) -> Option<u16> {
    let props = child(meta, b"iprp")?;
    let list = child(props, b"ipco")?;
    let (version, flags, mut entries) = full(child(props, b"ipma")?)?;
    let id_width = if version == 0 { 2 } else { 4 };
    let idx_width = if flags & 1 == 0 { 1 } else { 2 };
    for _ in 0..number(&mut entries, 4)? {
        let item = number(&mut entries, id_width)?;
        let count = number(&mut entries, 1)? as usize;
        let mut indices = take(&mut entries, count * idx_width)?;
        if item != u64::from(id) {
            continue;
        }
        for _ in 0..count {
            let index = number(&mut indices, idx_width)? as usize
                & if idx_width == 1 { 0x7f } else { 0x7fff };
            if index != 0
                && let Some((b"colr", color)) = boxes(list).nth(index - 1)
                && let Some(mut nclx) = color.strip_prefix(b"nclx")
            {
                return Some(number(&mut nclx, 2)? as u16);
            }
        }
    }
    None
}
