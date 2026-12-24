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
//! MP4 and MOV videos are cleaned in place (see [`mp4`]), tracks of data
//! included, such as the positions action cameras and drones record. Notes a
//! camera writes into the picture data itself stay. WebM and MKV go unchanged, and any other kind of video is refused.

use std::collections::HashMap;

const UNREADABLE: &str = "Satori couldn't remove this picture's location and other private details, so it wasn't uploaded. Try saving it again as a JPEG or PNG.";

const UNREADABLE_VIDEO: &str = "Satori couldn't remove this video's location and other private details, so it wasn't uploaded. Try saving it again as an MP4.";

/// The file, less its private metadata, or why it can't be sent.
///
/// The format is read from the bytes. `content_type` only tells a video
/// from a picture.
pub fn clean(bytes: Vec<u8>, content_type: &str) -> Result<Cleaned, String> {
    let cleaned = if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        jpeg(&bytes)
    } else if bytes.starts_with(PNG_SIGNATURE) {
        png(&bytes)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        gif(&bytes)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        webp(&bytes)
    } else if content_type.starts_with("video/") {
        if bytes.starts_with(EBML) {
            return Ok(Cleaned(bytes));
        }
        return mp4(bytes)
            .map(Cleaned)
            .ok_or_else(|| UNREADABLE_VIDEO.to_string());
    } else {
        None
    };
    cleaned.map(Cleaned).ok_or_else(|| UNREADABLE.to_string())
}

/// A file that went through [`clean`]. Uploads take nothing else, so no
/// path can send one as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleaned(Vec<u8>);

impl Cleaned {
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

impl std::ops::Deref for Cleaned {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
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
        let mut header = [0; 14];
        let kept: Option<&[u8]> = match marker {
            // Without the small copy it can carry, which editors may leave
            // as it was before a crop.
            0xe0 if payload.starts_with(b"JFIF\0") => {
                header[..12].copy_from_slice(payload.get(..12)?);
                Some(&header)
            }
            0xe2 if payload.starts_with(b"ICC_PROFILE\0") => Some(payload),
            // Adobe's color transform: without it some pictures change color.
            0xee if payload.starts_with(b"Adobe") => Some(payload.get(..12)?),
            // Tables, sizes, restarts and scans.
            0xc0..=0xcf | 0xda..=0xdf => Some(payload),
            _ => None,
        };
        if marker != 0xe0
            && let Some(seg) = exif.take()
        {
            out.extend(seg);
        }
        if let Some(kept) = kept {
            out.extend([0xff, marker]);
            out.extend((kept.len() as u16 + 2).to_be_bytes());
            out.extend(kept);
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
        // The picture, then color, transparency, size and animation.
        let keep = matches!(
            kind,
            b"IHDR"
                | b"PLTE"
                | b"IDAT"
                | b"tRNS"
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
        } else if kind == b"IEND" {
            push(kind, &[]);
        } else if kind[0].is_ascii_uppercase() {
            // A capital first letter marks a chunk the picture can't be
            // shown without, and this one isn't known.
            return None;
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
                let mut data = data.get(..10)?.to_vec();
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

/// How WebM and MKV files begin.
const EBML: &[u8] = b"\x1a\x45\xdf\xa3";

/// Far more chunks than any real video has. A made-up index could otherwise
/// fill the memory.
const MAX_PLACES: usize = 1_000_000;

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

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    let four = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(four.try_into().ok()?) as usize)
}

fn u64_at(b: &[u8], at: usize) -> Option<usize> {
    let eight = b.get(at..at.checked_add(8)?)?;
    usize::try_from(u64::from_be_bytes(eight.try_into().ok()?)).ok()
}

/// The boxes directly inside `parent`, less a few closing bytes.
fn children(b: &[u8], (_, mut at, end): Atom) -> Option<Vec<Atom>> {
    let mut out = Vec::new();
    while end.checked_sub(at)? >= 8 {
        let atom = atom_at(b, at, end)?;
        at = atom.2;
        out.push(atom);
    }
    Some(out)
}

/// The first `name` box directly inside `parent`.
fn child(b: &[u8], (_, mut at, end): Atom, name: &[u8; 4]) -> Option<Atom> {
    while end.checked_sub(at)? >= 8 {
        let atom = atom_at(b, at, end)?;
        if &atom.0 == name {
            return Some(atom);
        }
        at = atom.2;
    }
    None
}

/// Clean a video without moving a byte of it: its index holds file
/// positions, so nothing may shift. A box that isn't needed to play the
/// video is renamed `free`, which players skip, and its contents zeroed.
/// MP4 and MOV are the same format: boxes inside boxes.
fn mp4(mut b: Vec<u8>) -> Option<Vec<u8>> {
    let (mut index, mut data) = (false, false);
    // Where the tracks' contents are, and the tracks that aren't sound or
    // picture.
    let (mut media, mut private) = (Vec::new(), DataTracks::default());
    let mut in_fragments = Vec::new();
    // How long each track's samples are when a fragment doesn't say.
    let mut defaults = HashMap::new();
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
                // An index without tracks may be a compressed one, which
                // can't be cleaned.
                child(&b, atom, b"trak")?;
                index = true;
                if let Some(mvex) = child(&b, atom, b"mvex") {
                    for trex in children(&b, mvex)?.iter().filter(|a| &a.0 == b"trex") {
                        defaults.insert(u32_at(&b, trex.1 + 4)?, u32_at(&b, trex.1 + 16)?);
                    }
                }
                clean_index(&mut b, atom, &mut private)?;
            }
            b"mdat" => {
                data = true;
                media.push(atom.1..atom.2);
            }
            b"moof" => {
                in_fragments.extend(read_fragment(&b, at, atom, &defaults, &mut private.kept)?);
                clean_atoms(&mut b, atom)?;
            }
            b"ftyp" | b"styp" | b"mfra" | b"sidx" | b"ssix" => {}
            _ => blank(&mut b, at, atom),
        }
        at = atom.2;
    }
    forget_strays(&mut b, &media, &private)?;
    // A data track that goes on in fragments isn't followed there.
    if !index || in_fragments.iter().any(|id| private.ids.contains(id)) {
        return None;
    }
    // More than the file holds means the index points at the same bytes over
    // and over, which would take forever to go through.
    let mut total = 0usize;
    for part in &private.places {
        total = total.checked_add(part.len())?;
    }
    if total > b.len() {
        return None;
    }
    for part in private.places {
        // Only ever inside the contents, whatever the index says.
        let inside = |m: &std::ops::Range<usize>| m.start <= part.start && part.end <= m.end;
        if !part.is_empty() && !media.iter().any(inside) {
            return None;
        }
        b[part].fill(0);
    }
    Some(b)
}

/// What [`clean_index`] found of tracks that hold data.
struct DataTracks {
    ids: Vec<usize>,
    /// Their samples in the file.
    places: Vec<std::ops::Range<usize>>,
    /// The samples of the tracks that stay, or `None` if one of them can't
    /// be read. `true`: they may be longer than the index says.
    kept: Kept,
}

type Kept = Option<Vec<(std::ops::Range<usize>, bool)>>;

impl Default for DataTracks {
    fn default() -> Self {
        DataTracks {
            ids: Vec::new(),
            places: Vec::new(),
            kept: Some(Vec::new()),
        }
    }
}

/// Add where a fragment's samples are to `kept`, and return the tracks it is
/// about. `from`: where the fragment starts.
fn read_fragment(
    b: &[u8],
    from: usize,
    moof: Atom,
    defaults: &HashMap<usize, usize>,
    kept: &mut Kept,
) -> Option<Vec<usize>> {
    let mut tracks = Vec::new();
    let mut end = from;
    for traf in children(b, moof)?.into_iter().filter(|a| &a.0 == b"traf") {
        let head = child(b, traf, b"tfhd")?.1;
        // The flags say which numbers follow, in this order.
        let flags = u32_at(b, head)?;
        let track = u32_at(b, head + 4)?;
        let mut next = head + 8;
        let mut base = if flags & 0x20000 != 0 || tracks.is_empty() {
            from
        } else {
            end
        };
        if flags & 0x1 != 0 {
            base = u64_at(b, next)?;
            next += 8;
        }
        next += 4 * [0x2, 0x8].iter().filter(|f| flags & **f != 0).count();
        let same_size = if flags & 0x10 != 0 {
            Some(u32_at(b, next)?)
        } else {
            defaults.get(&track).copied()
        };
        tracks.push(track);
        end = base;
        for run in children(b, traf)?.into_iter().filter(|a| &a.0 == b"trun") {
            let place = run_place(b, run, base, end, same_size)?;
            end = place.end;
            if let Some(all) = kept {
                if all.len() >= MAX_PLACES {
                    return None;
                }
                all.push((place, false));
            }
        }
    }
    Some(tracks)
}

/// Where one run of samples is. `after`: where the last one ended.
fn run_place(
    b: &[u8],
    (_, body, run_end): Atom,
    base: usize,
    after: usize,
    same_size: Option<usize>,
) -> Option<std::ops::Range<usize>> {
    let flags = u32_at(b, body)?;
    let count = u32_at(b, body + 4)?;
    let mut next = body + 8;
    let mut start = after;
    if flags & 0x1 != 0 {
        // Signed: it can point back.
        let offset = u32_at(b, next)? as u32 as i32;
        start = base.checked_add_signed(offset as isize)?;
        next += 4;
    }
    if flags & 0x4 != 0 {
        next += 4;
    }
    let numbers = [0x100, 0x200, 0x400, 0x800];
    let row = 4 * numbers.iter().filter(|f| flags & **f != 0).count();
    if count.checked_mul(row)? > run_end.checked_sub(next)? {
        return None;
    }
    let len = if flags & 0x200 != 0 {
        let first = next + if flags & 0x100 != 0 { 4 } else { 0 };
        let mut len = 0usize;
        for n in 0..count {
            len = len.checked_add(u32_at(b, first + n * row)?)?;
        }
        len
    } else {
        same_size?.checked_mul(count)?
    };
    Some(start..start.checked_add(len)?)
}

/// Zero what is between the samples: some dashcams put positions there,
/// where no track points to them.
fn forget_strays(
    b: &mut [u8],
    media: &[std::ops::Range<usize>],
    tracks: &DataTracks,
) -> Option<()> {
    let kept = tracks.kept.as_ref()?;
    let mut starts: Vec<usize> = kept.iter().map(|(r, _)| r.start).collect();
    starts.extend(tracks.places.iter().map(|r| r.start));
    starts.sort_unstable();
    let mut keep: Vec<std::ops::Range<usize>> = kept
        .iter()
        .map(|(r, longer)| {
            let next = starts.get(starts.partition_point(|s| *s <= r.start));
            let end = next.copied().unwrap_or(usize::MAX);
            r.start..if *longer { r.end.max(end) } else { r.end }
        })
        .collect();
    keep.sort_unstable_by_key(|r| r.start);
    for m in media {
        let mut at = m.start;
        for r in keep.iter().filter(|r| r.start < m.end) {
            if r.start > at {
                b[at..r.start].fill(0);
            }
            at = at.max(r.end);
        }
        if at < m.end {
            b[at..m.end].fill(0);
        }
    }
    Some(())
}

/// Clean the index. Tracks that are neither picture nor sound hold data:
/// positions, sensor readings, the time of day. So do subtitles, where
/// drones write where they and their pilot are. Their boxes are
/// blanked, and `private` gets the places in the file they point to.
fn clean_index(b: &mut [u8], index: Atom, private: &mut DataTracks) -> Option<()> {
    // Fragments may have come first.
    let mut kept = private.kept.take();
    let mut at = index.1;
    while index.2 - at >= 8 {
        let atom = atom_at(b, at, index.2)?;
        if &atom.0 == b"trak" {
            let mdia = child(b, atom, b"mdia")?;
            let hdlr = child(b, mdia, b"hdlr")?;
            let handler: [u8; 4] = b[..hdlr.2].get(hdlr.1 + 8..hdlr.1 + 12)?.try_into().ok()?;
            let samples = child(b, mdia, b"minf").and_then(|minf| child(b, minf, b"stbl"));
            let keeps = matches!(&handler, b"vide" | b"auxv" | b"pict" | b"soun" | b"clcp");
            if keeps {
                let places = samples.and_then(|s| sample_places(b, s));
                // Old QuickTime sound counts each sample as one byte,
                // however long it is.
                let longer = &handler == b"soun"
                    && samples
                        .and_then(|s| child(b, s, b"stsz"))
                        .and_then(|t| u32_at(b, t.1 + 4))
                        .is_some_and(|size| size > 0);
                kept = kept.zip(places).map(|(mut all, places)| {
                    all.extend(places.into_iter().map(|r| (r, longer)));
                    all
                });
            }
            match &handler {
                b"vide" | b"auxv" | b"pict" => {
                    if let Some(stsd) = samples.and_then(|s| child(b, s, b"stsd")) {
                        forget_encoder(b, stsd)?;
                    }
                }
                _ if keeps => {}
                _ => {
                    // The track's number is after its two times.
                    let tkhd = child(b, atom, b"tkhd")?.1;
                    let times = if *b.get(tkhd)? == 1 { 16 } else { 8 };
                    private.ids.push(u32_at(b, tkhd + 4 + times)?);
                    private.places.extend(sample_places(b, samples?)?);
                    blank(b, at, atom);
                }
            }
        }
        at = atom.2;
    }
    private.kept = kept;
    clean_atoms(b, index)
}

/// Each picture format in a track names what encoded it, which cameras
/// fill with their own name.
fn forget_encoder(b: &mut [u8], (_, body, end): Atom) -> Option<()> {
    let mut at = body.checked_add(8)?;
    while end.saturating_sub(at) >= 8 {
        let entry = atom_at(b, at, end)?;
        if let Some(name) = b[..entry.2].get_mut(entry.1 + 42..entry.1 + 74) {
            name.fill(0);
        }
        at = entry.2;
    }
    Some(())
}

/// Where a track's samples are in the file, one range per chunk.
fn sample_places(b: &[u8], stbl: Atom) -> Option<Vec<std::ops::Range<usize>>> {
    // Each table: 4 bytes of version, how many rows, the rows.
    let (_, sizes, sizes_end) = child(b, stbl, b"stsz")?;
    let (_, runs, runs_end) = child(b, stbl, b"stsc")?;
    let (wide, (_, chunks, chunks_end)) = match child(b, stbl, b"stco") {
        Some(t) => (4, t),
        None => (8, child(b, stbl, b"co64")?),
    };
    let same_size = u32_at(b, sizes + 4)?;
    let count = u32_at(b, chunks + 4)?;
    if count > MAX_PLACES
        || count > (chunks_end - chunks) / wide
        || u32_at(b, runs + 4)? > (runs_end - runs) / 12
    {
        return None;
    }
    // A run says how many samples each chunk has, from its first chunk on.
    let mut out = Vec::with_capacity(count);
    let (mut run, mut sample) = (0, 0usize);
    let run_count = u32_at(b, runs + 4)?;
    for chunk in 0..count {
        while run + 1 < run_count && u32_at(b, runs + 8 + (run + 1) * 12)? <= chunk + 1 {
            run += 1;
        }
        if run_count == 0 {
            return None;
        }
        let samples = u32_at(b, runs + 8 + run * 12 + 4)?;
        let mut len = 0usize;
        if same_size > 0 {
            len = same_size.checked_mul(samples)?;
        } else {
            for n in sample..sample.checked_add(samples)? {
                let at = sizes.checked_add(12)?.checked_add(n.checked_mul(4)?)?;
                if at + 4 > sizes_end {
                    return None;
                }
                len = len.checked_add(u32_at(b, at)?)?;
            }
            sample += samples;
        }
        let row = chunks + 8 + chunk * wide;
        let start = if wide == 4 {
            u32_at(b, row)?
        } else {
            u64_at(b, row)?
        };
        out.push(start..start.checked_add(len)?);
    }
    Some(out)
}

fn blank(b: &mut [u8], at: usize, (_, body, end): Atom) {
    b[at + 4..at + 8].copy_from_slice(b"free");
    b[body..end].fill(0);
}

/// Everything is in the file itself, so where it once was, a path on
/// someone's computer, isn't needed.
fn forget_paths(b: &mut [u8], (_, body, end): Atom) -> Option<()> {
    let mut at = body.checked_add(8)?;
    while end.saturating_sub(at) >= 8 {
        let entry = atom_at(b, at, end)?;
        if let Some(path) = b[..entry.2].get_mut(entry.1 + 4..) {
            path.fill(0);
        }
        at = entry.2;
    }
    Some(())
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
            (b"moov", b"trak" | b"mvex")
            | (b"trak", b"mdia")
            | (b"mdia", b"minf")
            | (b"minf", b"stbl" | b"dinf" | b"gmhd")
            | (b"moof", b"traf") => {
                clean_atoms(b, atom)?;
            }
            (b"dinf", b"dref") => forget_paths(b, atom)?,
            // The kind of track stays. Its name can be the camera's.
            (b"mdia" | b"minf", b"hdlr") => {
                let name = (body + 24).min(next);
                b[name..next].fill(0);
            }
            // When it was made and changed: zero means not known.
            (b"moov", b"mvhd") | (b"trak", b"tkhd") | (b"mdia", b"mdhd") => {
                let times = if *b.get(body)? == 1 { 16 } else { 8 };
                b[..next].get_mut(body + 4..body + 4 + times)?.fill(0);
            }
            (b"moov", b"iods" | b"ctab")
            | (b"mvex", b"mehd" | b"trex")
            | (b"trak", b"edts" | b"tref" | b"tapt" | b"load" | b"clip" | b"matt")
            | (b"mdia", b"elng")
            | (b"moof", b"mfhd")
            | (
                b"traf",
                b"tfhd" | b"tfdt" | b"trun" | b"sbgp" | b"sgpd" | b"subs" | b"saiz" | b"saio"
                | b"senc",
            )
            | (b"minf", b"vmhd" | b"smhd" | b"hmhd" | b"nmhd" | b"sthd")
            | (b"gmhd", b"gmin")
            | (
                b"stbl",
                b"stsd" | b"stts" | b"ctts" | b"cslg" | b"stsc" | b"stsz" | b"stz2" | b"stco"
                | b"co64" | b"stss" | b"stps" | b"stsh" | b"sdtp" | b"stdp" | b"padb" | b"sbgp"
                | b"sgpd" | b"subs" | b"saiz" | b"saio",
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
        assert_eq!(clean(out.to_vec(), "image/jpeg").unwrap(), out);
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
        assert_eq!(*clean(b, "image/jpeg").unwrap(), *expected);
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
        assert_eq!(*clean(plain.clone(), "image/png").unwrap(), *plain);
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
        assert_eq!(*clean(plain.clone(), "image/webp").unwrap(), *plain);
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
        let frames = image::codecs::webp::WebPDecoder::new(Cursor::new(&*out))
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
        assert_eq!(*clean(dirty, "image/gif").unwrap(), *plain);
        assert!(plain.windows(11).any(|w| w == b"NETSCAPE2.0"));
        // Without the end mark it is given one.
        assert_eq!(*clean(plain[..end].to_vec(), "").unwrap(), *plain);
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

    fn hdlr(kind: &[u8; 4], secret: bool) -> Vec<u8> {
        let name = if secret { *b"SECRET cam" } else { [0; 10] };
        atom(b"hdlr", &[&[0; 8], kind, &[0; 12], &name])
    }

    fn stsd(secret: bool) -> Vec<u8> {
        let mut encoder = [0u8; 32];
        if secret {
            encoder[..7].copy_from_slice(b"\x06SECRET");
        }
        let entry = atom(b"avc1", &[&[1; 42], &encoder, b"rest"]);
        atom(b"stsd", &[&[0, 0, 0, 0, 0, 0, 0, 1], &entry])
    }

    /// A table: its rows after a version and a count.
    fn table(kind: &[u8; 4], before: &[u32], rows: &[u32]) -> Vec<u8> {
        let numbers = [0].iter().chain(before).chain(rows);
        let body: Vec<u8> = numbers.flat_map(|n| n.to_be_bytes()).collect();
        atom(kind, &[&body])
    }

    /// `secret` true: with a location everywhere one can be. False: what
    /// cleaning it should give.
    fn video(secret: bool) -> Vec<u8> {
        let pictures = b"the pictures";
        let found = video_at(secret, 0);
        let at = found.windows(12).position(|w| w == pictures).unwrap();
        video_at(secret, at as u32)
    }

    fn video_at(secret: bool, at: u32) -> Vec<u8> {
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
                                    &hdlr(b"vide", secret),
                                    &atom(
                                        b"minf",
                                        &[&atom(
                                            b"stbl",
                                            &[
                                                &stsd(secret),
                                                &table(b"stsc", &[1], &[1, 1, 1]),
                                                &table(b"stsz", &[12, 1], &[]),
                                                &table(b"stco", &[1], &[at]),
                                            ],
                                        )],
                                    ),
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
        assert_eq!(*clean(dirty.clone(), "video/mp4").unwrap(), *clean_one);
        assert_eq!(
            *clean(clean_one.clone(), "video/quicktime").unwrap(),
            *clean_one
        );
        // Something added after a whole video is cut off.
        let tail = [dirty.as_slice(), SECRET].concat();
        assert_eq!(*clean(tail, "video/mp4").unwrap(), *clean_one);
        for cut in 0..dirty.len() {
            if let Ok(out) = clean(dirty[..cut].to_vec(), "video/mp4") {
                assert!(cut < 8 || !has_secret(&out), "{cut}");
            }
        }
    }

    /// A video with a second track of `handler`, whose samples are in
    /// three chunks between the picture's bytes.
    fn with_track(handler: &[u8; 4], extra: &[u8], shift: u32) -> Vec<u8> {
        let build = |at: u32| {
            let stbl = atom(
                b"stbl",
                &[
                    // Two samples in the first two chunks, one in the last.
                    &table(b"stsc", &[2], &[1, 2, 1, 3, 1, 1]),
                    &table(b"stsz", &[0, 5], &[3, 3, 2, 4, 6]),
                    &table(b"stco", &[3], &[at + shift, at + 10, at + 20]),
                ],
            );
            let trak = |h: &[u8; 4], stbl: &[u8]| {
                let mdia = atom(b"mdia", &[&hdlr(h, false), &atom(b"minf", &[stbl])]);
                let id: &[u8] = if h == b"vide" {
                    &[0, 0, 0, 1]
                } else {
                    &[0, 0, 0, 2]
                };
                atom(b"trak", &[&atom(b"tkhd", &[&[0; 12], id]), &mdia])
            };
            // The bytes between those chunks.
            let picture = atom(
                b"stbl",
                &[
                    &stsd(false),
                    &table(b"stsc", &[1], &[1, 1, 1]),
                    &table(b"stsz", &[0, 3], &[4, 4, 3]),
                    &table(b"stco", &[3], &[at + 6, at + 16, at + 26]),
                ],
            );
            [
                atom(b"ftyp", &[b"isom"]),
                atom(b"moov", &[&trak(b"vide", &picture), &trak(handler, &stbl)]),
                extra.to_vec(),
                atom(b"mdat", &[b"SECRETpppSSECRETqqq_SECRETrrr"]),
            ]
            .concat()
        };
        let start = build(0).len() - 29;
        build(start as u32)
    }

    #[test]
    fn a_track_of_positions_goes_with_its_data() {
        for data in [b"meta", b"camm", b"tmcd", b"text", b"sbtl"] {
            let dirty = with_track(data, b"", 0);
            let out = clean(dirty.clone(), "video/mp4").unwrap();
            assert_eq!(out.len(), dirty.len());
            let zeros = [0u8; 6];
            let media = [&zeros[..], b"pppS", &zeros, b"qqq_", &zeros, b"rrr"].concat();
            assert!(out.ends_with(&media), "{data:?}");
            assert!(!out.windows(4).any(|w| w == data));
            assert!(out.windows(4).any(|w| w == b"vide"));
            assert_eq!(clean(out.to_vec(), "video/mp4").unwrap(), out);
            // Data the index puts outside the contents, or that goes on in
            // fragments, can't be removed.
            let outside = with_track(data, b"", 0xffff_0000);
            assert!(clean(outside, "video/mp4").is_err());
            for (id, fine) in [(1, true), (2, false)] {
                let tfhd = atom(b"tfhd", &[&[0, 0, 0, 0, 0, 0, 0, id]]);
                let moof = atom(b"moof", &[&atom(b"traf", &[&tfhd])]);
                let out = clean(with_track(data, &moof, 0), "video/mp4");
                assert_eq!(out.is_ok(), fine);
            }
            for cut in 0..dirty.len() {
                let _ = clean(dirty[..cut].to_vec(), "video/mp4");
            }
        }
        // Sound stays.
        let whole = with_track(b"soun", b"", 0);
        assert_eq!(*clean(whole.clone(), "video/mp4").unwrap(), *whole);
    }

    #[test]
    fn what_no_track_points_to_is_zeroed() {
        let stray = atom(b"mdat", &[SECRET]);
        let out = clean(with_track(b"soun", &stray, 0), "video/mp4").unwrap();
        let gone = atom(b"mdat", &[&[0; SECRET.len()]]);
        assert_eq!(*out, *with_track(b"soun", &gone, 0));

        // Sound that may be longer than it says stays up to the next chunk.
        let tracks = |longer| DataTracks {
            kept: Some(vec![(2..3, longer), (6..8, false)]),
            ..DataTracks::default()
        };
        let media = [1..5, 5..10];
        let mut b = *b"0123456789";
        forget_strays(&mut b, &media, &tracks(true)).unwrap();
        assert_eq!(&b, b"0\x00234567\0\0");
        forget_strays(&mut b, &media, &tracks(false)).unwrap();
        assert_eq!(&b, b"0\x002\0\0\x0067\0\0");
        // A track whose samples can't be found: refuse.
        let unknown = DataTracks {
            kept: None,
            ..DataTracks::default()
        };
        assert!(forget_strays(&mut b, &media, &unknown).is_none());
    }

    #[test]
    fn an_index_that_repeats_itself_is_refused() {
        // Three chunks, all at the start of the same thousand bytes.
        let build = |size: u32| {
            let body = [9; 1000];
            let mut b = with_track(b"camm", &atom(b"mdat", &[&body]), 0);
            let place = b.windows(1000).position(|w| w == body).unwrap() as u32;
            let last = |b: &[u8], name: &[u8]| b.windows(4).rposition(|w| w == name).unwrap();
            let (sizes, chunks) = (last(&b, b"stsz") + 8, last(&b, b"stco") + 12);
            b[sizes..sizes + 4].copy_from_slice(&size.to_be_bytes());
            for row in 0..3 {
                b[chunks + row * 4..][..4].copy_from_slice(&place.to_be_bytes());
            }
            b
        };
        assert!(clean(build(100), "video/mp4").is_ok());
        assert!(clean(build(500), "video/mp4").is_err());
    }

    #[test]
    fn fragments_lose_their_extra_boxes() {
        let traf = |kind: &[u8; 4], body: &[u8]| {
            let traf = atom(b"traf", &[&atom(b"tfhd", &[&[0; 8]]), &atom(kind, &[body])]);
            atom(b"moof", &[&atom(b"mfhd", &[&[0; 8]]), &traf])
        };
        let dirty = with_track(b"soun", &traf(b"uuid", SECRET), 0);
        let expected = with_track(b"soun", &traf(b"free", &[0; SECRET.len()]), 0);
        assert_eq!(*clean(dirty, "video/mp4").unwrap(), *expected);
    }

    #[test]
    fn small_copies_and_unknown_blocks_are_left_out() {
        // A JFIF header with a small copy in it, Adobe's with more after
        // it, and a reserved marker.
        let jfif = b"JFIF\0\x01\x01\0\0\x48\0\x48\x02\x01SECRET";
        let mut adobe = b"Adobe\0\x64\0\0\0\0\x01".to_vec();
        let clean_adobe = seg(0xee, &adobe);
        adobe.extend(SECRET);
        let dirty = jpeg_with(
            &[seg(0xe0, jfif), seg(0xee, &adobe), seg(0x02, SECRET)],
            b"",
        );
        let out = clean(dirty, "image/jpeg").unwrap();
        assert!(!has_secret(&out));
        let header = seg(0xe0, b"JFIF\0\x01\x01\0\0\x48\0\x48\0\0");
        assert_eq!(out[2..2 + header.len()], header);
        assert!(out.windows(clean_adobe.len()).any(|w| w == clean_adobe));

        let plain = encoded(ImageFormat::Png);
        let end = plain.len() - 12;
        let ended = [&plain[..end], &png_chunk(b"IEND", SECRET)].concat();
        assert_eq!(*clean(ended, "image/png").unwrap(), *plain);
        let unknown = [&plain[..33], &png_chunk(b"SECr", SECRET), &plain[33..]].concat();
        assert!(clean(unknown, "image/png").is_err());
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
        assert_eq!(*clean(webm.clone(), "video/webm").unwrap(), *webm);
        for other in [
            b"RIFF\0\0\0\0AVI LIST".as_slice(),
            b"\x47\x40\0\x10\0\0\xb0\x0d",
        ] {
            assert!(clean(other.to_vec(), "video/mp4").is_err());
        }
        // A compressed index.
        let index = atom(b"moov", &[&atom(b"cmov", &[b"squeezed"])]);
        assert!(clean([index, atom(b"mdat", &[b"x"])].concat(), "video/quicktime").is_err());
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

    fn numbers(all: &[u32]) -> Vec<u8> {
        all.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    /// A picture track in fragments, as screen recorders make. `in_run`: its
    /// sample sizes are in each run, not in the index.
    fn fragmented(stray: &[u8], in_run: bool) -> Vec<u8> {
        let stbl = atom(
            b"stbl",
            &[
                &stsd(false),
                &table(b"stsc", &[0], &[]),
                &table(b"stsz", &[0, 0], &[]),
                &table(b"stco", &[0], &[]),
            ],
        );
        let mdia = atom(b"mdia", &[&hdlr(b"vide", false), &atom(b"minf", &[&stbl])]);
        let trak = atom(
            b"trak",
            &[&atom(b"tkhd", &[&[0; 12], &[0, 0, 0, 1]]), &mdia],
        );
        let trex = atom(b"trex", &[&numbers(&[0, 1, 1, 0, 4, 0])]);
        let moov = atom(b"moov", &[&trak, &atom(b"mvex", &[&trex])]);
        // Two samples of four bytes, then the next run right after them.
        let run = |at: Option<u32>| {
            let mut flags = if in_run { 0x200 } else { 0 };
            flags |= at.is_some() as u32;
            let mut body = vec![flags, 2];
            body.extend(at);
            if in_run {
                body.extend([4, 4]);
            }
            atom(b"trun", &[&numbers(&body)])
        };
        let moof = |at: u32| {
            let tfhd = atom(b"tfhd", &[&numbers(&[0x20000, 1])]);
            let traf = atom(b"traf", &[&tfhd, &run(Some(at)), &run(None)]);
            atom(b"moof", &[&atom(b"mfhd", &[&[0; 8]]), &traf])
        };
        let at = moof(0).len() + 8 + stray.len();
        [
            atom(b"ftyp", &[b"isom"]),
            moov,
            moof(at as u32),
            atom(b"mdat", &[stray, b"pppppppppppppppp", stray]),
        ]
        .concat()
    }

    #[test]
    fn what_is_between_a_fragments_samples_is_zeroed() {
        for in_run in [true, false] {
            let dirty = fragmented(SECRET, in_run);
            let expected = fragmented(&[0; SECRET.len()], in_run);
            assert_eq!(*clean(dirty.clone(), "video/mp4").unwrap(), *expected);
            for cut in 0..dirty.len() {
                if let Ok(out) = clean(dirty[..cut].to_vec(), "video/mp4") {
                    assert!(!has_secret(&out), "{cut}");
                }
            }
        }
    }

    #[test]
    fn paths_and_unknown_boxes_deep_in_the_index_go() {
        let build = |private: &[u8], unknown: &[u8; 4]| {
            let alias = atom(b"alis", &[&[0, 0, 0, 1], private]);
            let dref = atom(b"dref", &[&numbers(&[0, 1]), &alias]);
            let stbl = atom(
                b"stbl",
                &[
                    &stsd(false),
                    &table(b"stsc", &[1], &[1, 1, 1]),
                    &table(b"stsz", &[3, 1], &[]),
                    &table(b"stco", &[1], &[8]),
                    &atom(unknown, &[private]),
                ],
            );
            let gmhd = atom(
                b"gmhd",
                &[&atom(b"gmin", &[&[1; 16]]), &atom(unknown, &[private])],
            );
            let minf = atom(b"minf", &[&gmhd, &atom(b"dinf", &[&dref]), &stbl]);
            let mdia = atom(b"mdia", &[&hdlr(b"vide", false), &minf]);
            let trak = atom(b"trak", &[&atom(b"tkhd", &[&[0; 16]]), &mdia]);
            let mvex = atom(b"mvex", &[&atom(unknown, &[private])]);
            [atom(b"mdat", &[b"ppp"]), atom(b"moov", &[&trak, &mvex])].concat()
        };
        let out = clean(build(SECRET, b"XMP_"), "video/mp4").unwrap();
        assert_eq!(*out, *build(&[0; SECRET.len()], b"free"));
    }

    #[test]
    fn an_index_made_to_fill_the_memory_is_refused() {
        let build = |chunks: usize| {
            let stbl = atom(
                b"stbl",
                &[
                    &stsd(false),
                    &table(b"stsc", &[1], &[1, 1, 1]),
                    &table(b"stsz", &[1, chunks as u32], &[]),
                    &table(b"stco", &[chunks as u32], &vec![8; chunks]),
                ],
            );
            let mdia = atom(b"mdia", &[&hdlr(b"vide", false), &atom(b"minf", &[&stbl])]);
            let trak = atom(b"trak", &[&atom(b"tkhd", &[&[0; 16]]), &mdia]);
            [atom(b"mdat", &[b"p"]), atom(b"moov", &[&trak])].concat()
        };
        assert!(clean(build(1000), "video/mp4").is_ok());
        assert!(clean(build(MAX_PLACES + 1), "video/mp4").is_err());
    }
}
