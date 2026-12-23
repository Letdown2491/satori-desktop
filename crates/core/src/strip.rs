//! Removes private metadata from pictures and videos before upload (#150):
//! EXIF (GPS position, time, device), XMP, IPTC, comments, and anything
//! appended after the picture, such as a motion photo's video.
//!
//! Nothing is re-encoded. Each format is a list of blocks, and only the
//! blocks needed to show the picture are copied, so quality, animation and
//! the color profile stay. The orientation is kept, alone, in a new EXIF
//! block: without it a phone's portrait photo lies on its side.
//!
//! A picture that can't be read all the way through is refused, never sent
//! as it was.
//!
//! MP4 and MOV videos are cleaned in place (see [`mp4`]). What they can
//! still carry is a track of their own with positions in it, as action
//! cameras and drones record. Other kinds of video go unchanged.

const UNREADABLE: &str = "Satori couldn't remove this picture's location and other private details, so it wasn't uploaded. Try saving it again as a JPEG or PNG.";

const UNREADABLE_VIDEO: &str = "Satori couldn't remove this video's location and other private details, so it wasn't uploaded. Try saving it again as an MP4.";

/// The file, less its private metadata, or why it can't be sent.
///
/// The format is read from the bytes. `content_type` only tells a video
/// from a picture.
pub fn clean(bytes: Vec<u8>, content_type: &str) -> Result<Vec<u8>, String> {
    let cleaned = if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        jpeg(&bytes)
    } else if bytes.starts_with(PNG_SIGNATURE) {
        png(&bytes)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        gif(&bytes)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        webp(&bytes)
    } else if content_type.starts_with("video/") {
        if !is_mp4(&bytes) {
            return Ok(bytes);
        }
        return mp4(bytes).ok_or_else(|| UNREADABLE_VIDEO.to_string());
    } else {
        None
    };
    cleaned.ok_or_else(|| UNREADABLE.to_string())
}

/// Whether a picture's orientation turns it on its side, so it is shown
/// with its width and height swapped.
pub fn is_turned(bytes: &[u8]) -> bool {
    let orientation = if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg_orientation(bytes)
    } else if bytes.starts_with(PNG_SIGNATURE) {
        png_chunks(bytes).and_then(|c| {
            let exif = c.iter().find(|(kind, _)| kind == b"eXIf")?;
            tiff_orientation(exif.1)
        })
    } else if bytes.starts_with(b"RIFF") {
        bytes.get(12..).and_then(riff_chunks).and_then(|c| {
            let exif = c.iter().find(|(kind, _)| kind == b"EXIF")?;
            tiff_orientation(exif.1.strip_prefix(EXIF_HEADER).unwrap_or(exif.1))
        })
    } else {
        None
    };
    matches!(orientation, Some(5..=8))
}

const EXIF_HEADER: &[u8] = b"Exif\0\0";

/// The orientation (2 to 8) in an EXIF block's TIFF data. None for 1,
/// upright, which needs no block at all.
fn tiff_orientation(tiff: &[u8]) -> Option<u8> {
    let little = match tiff.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let b: [u8; 4] = tiff.get(4..8)?.try_into().ok()?;
    let ifd = if little {
        u32::from_le_bytes(b)
    } else {
        u32::from_be_bytes(b)
    } as usize;
    for n in 0..u16_at(ifd)? as usize {
        let entry = ifd.checked_add(2 + n * 12)?;
        // Tag 0x0112, one SHORT.
        if u16_at(entry)? == 0x0112 {
            let value = u16_at(entry + 8)?;
            return (2..=8).contains(&value).then_some(value as u8);
        }
    }
    None
}

/// TIFF data that says the orientation and nothing else.
fn orientation_tiff(orientation: u8) -> Vec<u8> {
    let mut out = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    out.extend([orientation, 0, 0, 0, 0, 0, 0, 0]);
    out
}

// --- JPEG -------------------------------------------------------------------

/// Markers that are two bytes and nothing more.
fn standalone(marker: u8) -> bool {
    matches!(marker, 0x01 | 0xd0..=0xd9)
}

/// The segment at `at`: its marker, its payload, and where the next begins.
/// Markers without a payload give an empty one.
fn jpeg_segment(b: &[u8], mut at: usize) -> Option<(u8, &[u8], usize)> {
    if *b.get(at)? != 0xff {
        return None;
    }
    // Any number of 0xff bytes may pad a marker.
    while *b.get(at)? == 0xff {
        at += 1;
    }
    let marker = b[at];
    at += 1;
    if standalone(marker) {
        return Some((marker, &[], at));
    }
    let len = u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize;
    let payload = b.get(at + 2..at.checked_add(len)?)?;
    Some((marker, payload, at + len))
}

fn jpeg_orientation(b: &[u8]) -> Option<u8> {
    let mut at = 2;
    loop {
        let (marker, payload, next) = jpeg_segment(b, at)?;
        match marker {
            0xe1 if payload.starts_with(EXIF_HEADER) => {
                return tiff_orientation(&payload[EXIF_HEADER.len()..]);
            }
            0xd9 | 0xda => return None,
            _ => at = next,
        }
    }
}

fn jpeg(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(b.len());
    out.extend([0xff, 0xd8]);
    // JFIF, when there is one, has to come first.
    let mut exif = jpeg_orientation(b).map(|o| {
        let tiff = orientation_tiff(o);
        let len = (2 + EXIF_HEADER.len() + tiff.len()) as u16;
        let mut seg = vec![0xff, 0xe1];
        seg.extend(len.to_be_bytes());
        seg.extend(EXIF_HEADER);
        seg.extend(tiff);
        seg
    });
    let mut at = 2;
    let mut scans = 0;
    loop {
        // Some encoders leave off the end marker; decoders don't mind.
        if at == b.len() && scans > 0 {
            break;
        }
        let (marker, payload, next) = jpeg_segment(b, at)?;
        if marker == 0xd9 {
            break;
        }
        let keep = match marker {
            0xe0 => payload.starts_with(b"JFIF\0"),
            0xe2 => payload.starts_with(b"ICC_PROFILE\0"),
            // Adobe's color transform: without it some pictures change color.
            0xee => payload.starts_with(b"Adobe"),
            0xe1..=0xef | 0xfe => false,
            _ => true,
        };
        if marker != 0xe0
            && let Some(seg) = exif.take()
        {
            out.extend(seg);
        }
        if keep {
            out.extend([0xff, marker]);
            if !standalone(marker) {
                out.extend((payload.len() as u16 + 2).to_be_bytes());
                out.extend(payload);
            }
        }
        at = next;
        if marker == 0xda {
            scans += 1;
            // The picture data runs to the next marker. 0xff 0x00 is a data
            // byte, and 0xd0 to 0xd7 are restart points inside the data.
            let start = at;
            while at < b.len() {
                if b[at] == 0xff && !matches!(b.get(at + 1), Some(0x00 | 0xd0..=0xd7 | 0xff) | None)
                {
                    break;
                }
                at += 1;
            }
            out.extend(&b[start..at]);
        }
    }
    if scans == 0 {
        return None;
    }
    // Whatever follows the end marker is dropped: phones put more pictures,
    // videos and their metadata there.
    out.extend([0xff, 0xd9]);
    Some(out)
}

// --- PNG --------------------------------------------------------------------

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// A block of a PNG or WebP file: its four-letter name and its contents.
type Chunk<'a> = ([u8; 4], &'a [u8]);

/// The chunks through IEND; what follows it isn't part of the picture.
fn png_chunks(b: &[u8]) -> Option<Vec<Chunk<'_>>> {
    let mut out = Vec::new();
    let mut at = PNG_SIGNATURE.len();
    loop {
        let len = u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize;
        let kind: [u8; 4] = b.get(at + 4..at + 8)?.try_into().ok()?;
        let end = (at + 8).checked_add(len)?;
        out.push((kind, b.get(at + 8..end)?));
        if &kind == b"IEND" {
            return Some(out);
        }
        // The checksum.
        at = end.checked_add(4)?;
    }
}

fn png(b: &[u8]) -> Option<Vec<u8>> {
    let chunks = png_chunks(b)?;
    let mut out = Vec::with_capacity(b.len());
    out.extend(PNG_SIGNATURE);
    let mut push = |kind: &[u8; 4], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(kind);
        out.extend(data);
        out.extend(crc32(&[kind, data]).to_be_bytes());
    };
    let orientation = chunks
        .iter()
        .find(|(kind, _)| kind == b"eXIf")
        .and_then(|(_, data)| tiff_orientation(data));
    for (kind, data) in &chunks {
        // A capital first letter marks a chunk the picture can't be shown
        // without. The rest are color, transparency, size and animation.
        let keep = kind[0].is_ascii_uppercase()
            || matches!(
                kind,
                b"tRNS"
                    | b"gAMA"
                    | b"cHRM"
                    | b"sRGB"
                    | b"iCCP"
                    | b"cICP"
                    | b"mDCV"
                    | b"cLLI"
                    | b"sBIT"
                    | b"bKGD"
                    | b"hIST"
                    | b"pHYs"
                    | b"sPLT"
                    | b"acTL"
                    | b"fcTL"
                    | b"fdAT"
            );
        if keep {
            push(kind, data);
        }
        if kind == b"IHDR"
            && let Some(o) = orientation
        {
            push(b"eXIf", &orientation_tiff(o));
        }
    }
    Some(out)
}

fn crc32(parts: &[&[u8]]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut n = 0;
        while n < 256 {
            let mut c = n as u32;
            let mut bit = 0;
            while bit < 8 {
                c = if c & 1 == 1 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                bit += 1;
            }
            table[n] = c;
            n += 1;
        }
        table
    };
    !parts.iter().copied().flatten().fold(!0u32, |c, byte| {
        TABLE[((c ^ *byte as u32) & 0xff) as usize] ^ (c >> 8)
    })
}

// --- WebP -------------------------------------------------------------------

fn riff_chunks(mut b: &[u8]) -> Option<Vec<Chunk<'_>>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let kind: [u8; 4] = b.get(..4)?.try_into().ok()?;
        let len = u32::from_le_bytes(b.get(4..8)?.try_into().ok()?) as usize;
        let end = 8usize.checked_add(len)?;
        out.push((kind, b.get(8..end)?));
        // Odd sizes are padded, though some files leave the last pad off.
        b = b.get(end + len % 2..).unwrap_or(&[]);
    }
    Some(out)
}

fn push_riff(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend(kind);
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

fn webp(b: &[u8]) -> Option<Vec<u8>> {
    const EXIF_FLAG: u8 = 0x08;
    const XMP_FLAG: u8 = 0x04;
    let size = u32::from_le_bytes(b.get(4..8)?.try_into().ok()?) as usize;
    let chunks = riff_chunks(b.get(12..8usize.checked_add(size)?)?)?;
    let orientation = chunks
        .iter()
        .find(|(kind, _)| kind == b"EXIF")
        .and_then(|(_, d)| tiff_orientation(d.strip_prefix(EXIF_HEADER).unwrap_or(d)));
    let mut body = b"WEBP".to_vec();
    let mut extended = false;
    let mut pictures = 0;
    for (kind, data) in &chunks {
        match kind {
            b"VP8X" => {
                let mut data = data.to_vec();
                let flags = data.first_mut()?;
                *flags &= !(EXIF_FLAG | XMP_FLAG);
                if orientation.is_some() {
                    *flags |= EXIF_FLAG;
                }
                extended = true;
                push_riff(&mut body, kind, &data);
            }
            b"ANMF" => {
                // A frame holds its own chunks after a 16-byte header.
                let mut frame = data.get(..16)?.to_vec();
                for (inner, inner_data) in riff_chunks(&data[16..])? {
                    if matches!(&inner, b"ALPH" | b"VP8 " | b"VP8L") {
                        push_riff(&mut frame, &inner, inner_data);
                    }
                }
                pictures += 1;
                push_riff(&mut body, kind, &frame);
            }
            b"VP8 " | b"VP8L" => {
                pictures += 1;
                push_riff(&mut body, kind, data);
            }
            b"ALPH" | b"ANIM" | b"ICCP" => push_riff(&mut body, kind, data),
            _ => {}
        }
    }
    if pictures == 0 {
        return None;
    }
    // Only the extended form can carry EXIF, and it goes last.
    if extended && let Some(o) = orientation {
        push_riff(&mut body, b"EXIF", &orientation_tiff(o));
    }
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    Some(out)
}

// --- GIF --------------------------------------------------------------------

/// Where a run of sub-blocks starting at `at` ends.
fn gif_sub_blocks(b: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let len = *b.get(at)? as usize;
        at += 1 + len;
        if len == 0 {
            return Some(at);
        }
    }
}

fn gif(b: &[u8]) -> Option<Vec<u8>> {
    let table = |flags: u8| {
        if flags & 0x80 != 0 {
            3usize << ((flags & 7) + 1)
        } else {
            0
        }
    };
    let mut at = 13 + table(*b.get(10)?);
    let mut out = Vec::with_capacity(b.len());
    out.extend(b.get(..at)?);
    let mut pictures = 0;
    loop {
        // A missing end mark is common, and browsers don't mind.
        if at == b.len() && pictures > 0 {
            break;
        }
        let start = at;
        let keep = match *b.get(at)? {
            0x3b => break,
            0x2c => {
                // The frame's place and size, its colors, the code size.
                at = gif_sub_blocks(b, at + 10 + table(*b.get(at + 9)?) + 1)?;
                pictures += 1;
                true
            }
            0x21 => {
                let label = *b.get(at + 1)?;
                let app = b.get(at + 3..at + 14);
                at = gif_sub_blocks(b, at + 2)?;
                match label {
                    // Timing and transparency, or drawn text.
                    0xf9 | 0x01 => true,
                    // Looping and the color profile. XMP is an app block too.
                    0xff => matches!(app, Some(b"NETSCAPE2.0" | b"ANIMEXTS1.0" | b"ICCRGBG1012")),
                    _ => false,
                }
            }
            _ => return None,
        };
        if keep {
            out.extend(b.get(start..at)?);
        }
    }
    if pictures == 0 {
        return None;
    }
    out.push(0x3b);
    Some(out)
}

// --- MP4 and MOV ------------------------------------------------------------

/// MP4 and MOV are the same format: boxes inside boxes.
fn is_mp4(b: &[u8]) -> bool {
    matches!(
        b.get(4..8),
        Some(b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip")
    )
}

/// A box's name, where its contents start and where they end.
type Atom = ([u8; 4], usize, usize);

/// The box at `at`, which has to end by `end`.
fn atom_at(b: &[u8], at: usize, end: usize) -> Option<Atom> {
    let size = u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?);
    let kind = b.get(at + 4..at + 8)?.try_into().ok()?;
    let (body, len) = match size {
        // To the end of the file.
        0 => (at + 8, end - at),
        // The size didn't fit, so it follows the name.
        1 => {
            let long = u64::from_be_bytes(b.get(at + 8..at + 16)?.try_into().ok()?);
            (at + 16, usize::try_from(long).ok()?)
        }
        n => (at + 8, n as usize),
    };
    let next = at.checked_add(len)?;
    (body <= next && next <= end).then_some((kind, body, next))
}

/// Clean a video without moving a byte of it: its index holds file
/// positions, so nothing may shift. A box that isn't needed to play the
/// video is renamed `free`, which players skip, and its contents zeroed.
fn mp4(mut b: Vec<u8>) -> Option<Vec<u8>> {
    let (mut index, mut data) = (false, false);
    let mut at = 0;
    while at < b.len() {
        let Some(atom) = atom_at(&b, at, b.len()) else {
            // The video is whole and something else was added after it.
            if index && data {
                b.truncate(at);
                break;
            }
            return None;
        };
        match &atom.0 {
            b"moov" => {
                index = true;
                clean_atoms(&mut b, atom)?;
            }
            b"mdat" => data = true,
            b"ftyp" | b"styp" | b"moof" | b"mfra" | b"sidx" | b"ssix" => {}
            _ => blank(&mut b, at, atom),
        }
        at = atom.2;
    }
    index.then_some(b)
}

fn blank(b: &mut [u8], at: usize, (_, body, end): Atom) {
    b[at + 4..at + 8].copy_from_slice(b"free");
    b[body..end].fill(0);
}

/// Keep what plays inside an index box, and blank the rest: user data
/// (where phones put the location), metadata, and boxes nobody knows.
fn clean_atoms(b: &mut [u8], (parent, mut at, end): Atom) -> Option<()> {
    while at < end {
        // QuickTime may close a list with a few zeros.
        if end - at < 8 {
            return b[at..end].iter().all(|z| *z == 0).then_some(());
        }
        let atom = atom_at(b, at, end)?;
        let (kind, body, next) = atom;
        match (&parent, &kind) {
            (b"moov", b"trak") | (b"trak", b"mdia") | (b"mdia", b"minf") => {
                clean_atoms(b, atom)?;
            }
            // When it was made and changed: zero means not known.
            (b"moov", b"mvhd") | (b"trak", b"tkhd") | (b"mdia", b"mdhd") => {
                let times = if *b.get(body)? == 1 { 16 } else { 8 };
                b[..next].get_mut(body + 4..body + 4 + times)?.fill(0);
            }
            (b"moov", b"mvex" | b"iods" | b"ctab")
            | (b"trak", b"edts" | b"tref" | b"tapt" | b"load" | b"clip" | b"matt")
            | (b"mdia", b"hdlr" | b"elng")
            | (
                b"minf",
                b"vmhd" | b"smhd" | b"hmhd" | b"nmhd" | b"sthd" | b"gmhd" | b"hdlr" | b"dinf"
                | b"stbl",
            ) => {}
            _ => blank(b, at, atom),
        }
        at = next;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{AnimationDecoder, DynamicImage, ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    const SECRET: &[u8] = b"SECRET-37.7749N";

    fn has_secret(b: &[u8]) -> bool {
        b.windows(6).any(|w| w == b"SECRET")
    }

    fn picture() -> DynamicImage {
        RgbImage::from_fn(40, 24, |x, y| Rgb([(x * 6) as u8, (y * 10) as u8, 90])).into()
    }

    fn encoded(format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        picture().write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    fn pixels(b: &[u8]) -> Vec<u8> {
        image::load_from_memory(b).unwrap().to_rgba8().into_raw()
    }

    /// A big-endian EXIF block with an orientation and a secret after it.
    fn exif(orientation: u8) -> Vec<u8> {
        let mut t = b"MM\0*\0\0\0\x08\0\x02".to_vec();
        t.extend(b"\x01\x0f\0\x02\0\0\0\x0f\0\0\0\x26");
        t.extend([1, 0x12, 0, 3, 0, 0, 0, 1, 0, orientation, 0, 0]);
        t.extend([0; 4]);
        t.extend(SECRET);
        t
    }

    fn seg(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut s = vec![0xff, marker];
        s.extend((payload.len() as u16 + 2).to_be_bytes());
        s.extend(payload);
        s
    }

    fn jpeg_with(extra: &[Vec<u8>], tail: &[u8]) -> Vec<u8> {
        let plain = encoded(ImageFormat::Jpeg);
        let mut b = plain[..2].to_vec();
        extra.iter().for_each(|s| b.extend(s));
        b.extend(&plain[2..]);
        b.extend(tail);
        b
    }

    #[test]
    fn a_jpeg_loses_its_metadata_and_keeps_its_pixels() {
        let icc = seg(0xe2, b"ICC_PROFILE\0\x01\x01colors");
        let dirty = jpeg_with(
            &[
                seg(0xe1, &[EXIF_HEADER, &exif(1)].concat()),
                seg(0xe1, b"http://ns.adobe.com/xap/1.0/\0SECRET"),
                seg(0xed, b"Photoshop 3.0\0SECRET"),
                seg(0xe2, b"MPF\0SECRET"),
                seg(0xfe, SECRET),
                icc.clone(),
            ],
            // A motion photo's video, after the end marker.
            SECRET,
        );
        assert!(has_secret(&dirty));
        let out = clean(dirty.clone(), "image/jpeg").unwrap();
        assert!(!has_secret(&out));
        assert!(!out.windows(4).any(|w| w == b"Exif"));
        assert!(out.windows(icc.len()).any(|w| w == icc));
        assert!(out.ends_with(&[0xff, 0xd9]));
        assert_eq!(pixels(&out), pixels(&dirty));
        // Clean already: nothing changes the second time.
        assert_eq!(clean(out.clone(), "image/jpeg").unwrap(), out);
    }

    #[test]
    fn orientation_is_all_that_stays_of_exif() {
        for o in 2..=8u8 {
            let jpeg = jpeg_with(&[seg(0xe1, &[EXIF_HEADER, &exif(o)].concat())], b"");
            let out = clean(jpeg, "image/jpeg").unwrap();
            assert!(!has_secret(&out));
            assert_eq!(jpeg_orientation(&out), Some(o));
            assert_eq!(is_turned(&out), o >= 5);
        }
        assert!(!is_turned(&encoded(ImageFormat::Jpeg)));
    }

    #[test]
    fn a_jpeg_keeps_every_scan() {
        // Two scans, as progressive files have, with a stuffed byte and a
        // restart point in the data, and a comment between them.
        let mut b = vec![0xff, 0xd8];
        b.extend(seg(0xdb, &[1, 2, 3]));
        b.extend(seg(0xda, &[4, 5]));
        b.extend([10, 0xff, 0x00, 11, 0xff, 0xd0, 12]);
        let first = b.len();
        b.extend(seg(0xfe, SECRET));
        let after = b.len();
        b.extend(seg(0xc4, &[6]));
        // An empty segment keeps its length.
        b.extend(seg(0xdd, &[]));
        b.extend(seg(0xda, &[7]));
        b.extend([13, 14, 0xff, 0xd9]);
        let expected = [&b[..first], &b[after..]].concat();
        assert_eq!(clean(b, "image/jpeg").unwrap(), expected);
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = (data.len() as u32).to_be_bytes().to_vec();
        c.extend(kind);
        c.extend(data);
        c.extend(crc32(&[kind, data]).to_be_bytes());
        c
    }

    #[test]
    fn a_png_loses_its_metadata_and_keeps_its_pixels() {
        let plain = encoded(ImageFormat::Png);
        // The signature and IHDR.
        let mut dirty = plain[..33].to_vec();
        dirty.extend(png_chunk(b"eXIf", &exif(6)));
        dirty.extend(png_chunk(b"tEXt", b"Location\0SECRET"));
        dirty.extend(png_chunk(b"iTXt", b"XML:com.adobe.xmp\0SECRET"));
        dirty.extend(png_chunk(b"gAMA", &45455u32.to_be_bytes()));
        dirty.extend(&plain[33..]);
        dirty.extend(SECRET);
        let out = clean(dirty.clone(), "image/png").unwrap();
        assert!(!has_secret(&out));
        assert!(is_turned(&out));
        assert!(out.windows(4).any(|w| w == b"gAMA"));
        assert_eq!(pixels(&out), pixels(&dirty));
        // The checksums written here match the encoder's own.
        assert_eq!(clean(plain.clone(), "image/png").unwrap(), plain);
    }

    fn webp_file(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        for (kind, data) in chunks {
            push_riff(&mut body, kind, data);
        }
        let mut out = b"RIFF".to_vec();
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        out
    }

    fn webp_picture() -> Vec<u8> {
        let plain = encoded(ImageFormat::WebP);
        riff_chunks(&plain[12..])
            .unwrap()
            .into_iter()
            .find(|(k, _)| k == b"VP8L")
            .unwrap()
            .1
            .to_vec()
    }

    #[test]
    fn a_webp_loses_its_metadata_and_keeps_its_pixels() {
        // EXIF and XMP flags set; 40 by 24, stored less one.
        let mut dirty = webp_file(&[
            (b"VP8X", vec![0x0c, 0, 0, 0, 39, 0, 0, 23, 0, 0]),
            (b"VP8L", webp_picture()),
            (b"EXIF", exif(8)),
            (b"XMP ", SECRET.to_vec()),
            (b"JUNK", SECRET.to_vec()),
        ]);
        dirty.extend(SECRET);
        let out = clean(dirty.clone(), "image/webp").unwrap();
        assert!(!has_secret(&out));
        assert!(is_turned(&out));
        // The flags now promise EXIF (the orientation) and no XMP.
        assert_eq!(out[20], 0x08);
        assert_eq!(pixels(&out), pixels(&dirty));
        // The simple form, which has no room for metadata, stays the same.
        let plain = encoded(ImageFormat::WebP);
        assert_eq!(clean(plain.clone(), "image/webp").unwrap(), plain);
    }

    #[test]
    fn an_animated_webp_keeps_its_frames() {
        let mut frame = vec![0, 0, 0, 0, 0, 0, 39, 0, 0, 23, 0, 0, 100, 0, 0, 0];
        push_riff(&mut frame, b"VP8L", &webp_picture());
        let mut dirty_frame = frame.clone();
        push_riff(&mut dirty_frame, b"JUNK", SECRET);
        let dirty = webp_file(&[
            (b"VP8X", vec![0x06, 0, 0, 0, 39, 0, 0, 23, 0, 0]),
            (b"ANIM", vec![0; 6]),
            (b"ANMF", dirty_frame),
            (b"ANMF", frame),
            (b"XMP ", SECRET.to_vec()),
        ]);
        let out = clean(dirty, "image/webp").unwrap();
        assert!(!has_secret(&out));
        let frames = image::codecs::webp::WebPDecoder::new(Cursor::new(&out))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert_eq!(frames.len(), 2);
    }

    #[test]
    fn a_gif_keeps_its_frames_and_loop() {
        let mut plain = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut plain);
            enc.set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            for _ in 0..3 {
                enc.encode_frame(image::Frame::new(picture().to_rgba8()))
                    .unwrap();
            }
        }
        let end = plain.len() - 1;
        let mut dirty = plain[..end].to_vec();
        dirty.extend([0x21, 0xfe, SECRET.len() as u8]);
        dirty.extend(SECRET);
        dirty.push(0);
        dirty.extend(b"\x21\xff\x0bXMP DataXMP\x06SECRET\0");
        dirty.push(0x3b);
        dirty.extend(SECRET);
        assert_eq!(clean(dirty, "image/gif").unwrap(), plain);
        assert!(plain.windows(11).any(|w| w == b"NETSCAPE2.0"));
        // Without the end mark it is given one.
        assert_eq!(clean(plain[..end].to_vec(), "").unwrap(), plain);
    }

    fn atom(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
        let body = parts.concat();
        let mut out = (body.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(body);
        out
    }

    fn long_atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = vec![0, 0, 0, 1];
        out.extend(kind);
        out.extend((body.len() as u64 + 16).to_be_bytes());
        out.extend(body);
        out
    }

    /// `secret` true: with a location everywhere one can be. False: what
    /// cleaning it should give.
    fn video(secret: bool) -> Vec<u8> {
        let zeros = [0u8; SECRET.len()];
        let private = |kind: &[u8; 4]| {
            if secret {
                atom(kind, &[SECRET])
            } else {
                atom(b"free", &[&zeros])
            }
        };
        let time = if secret { [7u8; 16] } else { [0; 16] };
        let long = if secret {
            long_atom(b"uuid", SECRET)
        } else {
            long_atom(b"free", &zeros)
        };
        [
            atom(b"ftyp", &[b"isom"]),
            long,
            private(b"free"),
            atom(
                b"moov",
                &[
                    &atom(b"mvhd", &[&[0; 4], &time[..8], b"rest"]),
                    &atom(
                        b"trak",
                        &[
                            // Version 1 has longer times.
                            &atom(b"tkhd", &[&[1, 0, 0, 0], &time, b"matrix"]),
                            &private(b"meta"),
                            &atom(
                                b"mdia",
                                &[
                                    &atom(b"mdhd", &[&[0; 4], &time[..8]]),
                                    &atom(b"hdlr", &[b"vide"]),
                                    &atom(b"minf", &[&atom(b"stbl", &[b"where"])]),
                                    &private(b"udta"),
                                ],
                            ),
                        ],
                    ),
                    &private(b"udta"),
                    &private(b"meta"),
                    &[0; 4],
                ],
            ),
            long_atom(b"mdat", b"the pictures"),
            private(b"uuid"),
        ]
        .concat()
    }

    #[test]
    fn a_video_loses_its_metadata_and_nothing_moves() {
        let dirty = video(true);
        assert!(has_secret(&dirty));
        let clean_one = video(false);
        assert_eq!(clean(dirty.clone(), "video/mp4").unwrap(), clean_one);
        assert_eq!(
            clean(clean_one.clone(), "video/quicktime").unwrap(),
            clean_one
        );
        // Something added after a whole video is cut off.
        let tail = [dirty.as_slice(), SECRET].concat();
        assert_eq!(clean(tail, "video/mp4").unwrap(), clean_one);
        for cut in 0..dirty.len() {
            if let Ok(out) = clean(dirty[..cut].to_vec(), "video/mp4") {
                assert!(cut < 8 || !has_secret(&out), "{cut}");
            }
        }
    }

    #[test]
    fn what_cannot_be_cleaned_is_refused() {
        for bad in [
            b"".as_slice(),
            b"not a picture",
            b"\0\0\0\x1cftypavif",
            b"<svg xmlns='http://www.w3.org/2000/svg'/>",
        ] {
            assert!(clean(bad.to_vec(), "image/avif").is_err());
        }
        // Half a video is refused too, and a kind that isn't read goes as
        // it is.
        assert!(clean(b"\0\0\0\x1cftypisom".to_vec(), "video/mp4").is_err());
        let webm = b"\x1a\x45\xdf\xa3webm".to_vec();
        assert_eq!(clean(webm.clone(), "video/webm").unwrap(), webm);
        // Cut anywhere, a picture never panics, and what does come back
        // still has no metadata.
        for whole in [
            jpeg_with(&[seg(0xe1, &[EXIF_HEADER, &exif(6)].concat())], b""),
            encoded(ImageFormat::Png),
            encoded(ImageFormat::WebP),
            encoded(ImageFormat::Gif),
        ] {
            for cut in 0..whole.len() {
                is_turned(&whole[..cut]);
                if let Ok(out) = clean(whole[..cut].to_vec(), "image/x") {
                    assert!(!has_secret(&out));
                }
            }
        }
    }
}
