//! Embedded JPEG previews in camera RAW files.
//!
//! Almost every camera stores a ready-made JPEG inside its RAW file, so a
//! preview needs no sensor decoding: find the JPEG streams the container
//! points at, check each really is a baseline or progressive JPEG (never the
//! lossless-JPEG sensor data some formats also store), and read only the one
//! that best fits the size asked for. Only the bytes needed are read, which
//! matters on remote mounts.
//!
//! Containers:
//! - TIFF-based (CR2, NEF, NRW, ARW, SR2, SRF, DNG, PEF, RW2, RWL, ORF, SRW):
//!   IFD0, the IFD chain and SubIFDs; JPEGInterchangeFormat, single strips
//!   and large UNDEFINED-type tags (RW2's JpgFromRaw) are candidates.
//! - RAF: the JPEG's offset and length sit at fixed places in the header.
//! - CR3 (ISO BMFF): track 1's sample is the full-size JPEG; the PRVW box is
//!   a smaller one; orientation comes from the CMT1 box (a TIFF IFD0).
//! - Anything else, or nothing found: scan the start of the file for JPEG
//!   streams.
//!
//! Every input is untrusted: offsets are bounds-checked, loops and counts
//! are capped, and nothing here panics on any input (see the fuzz target).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;

/// Random access to a file's bytes.
pub trait RangeSource {
    /// The file's length in bytes.
    fn size(&self) -> u64;
    /// Up to `len` bytes at `offset` (fewer at the end of the file).
    fn read_at(
        &mut self,
        offset: u64,
        len: usize,
    ) -> impl Future<Output = io::Result<Vec<u8>>> + Send;
}

/// A byte slice as a source (tests and fuzzing).
pub struct SliceSource<'a>(pub &'a [u8]);

impl RangeSource for SliceSource<'_> {
    fn size(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(
        &mut self,
        offset: u64,
        len: usize,
    ) -> impl Future<Output = io::Result<Vec<u8>>> + Send {
        let start = (offset.min(self.0.len() as u64)) as usize;
        let end = start.saturating_add(len).min(self.0.len());
        let out = self.0[start..end].to_vec();
        async move { Ok(out) }
    }
}

/// An embedded JPEG: where it is and how big it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Embedded {
    pub offset: u64,
    pub len: u64,
    pub width: u32,
    pub height: u32,
}

/// What a RAW file offers.
#[derive(Debug, Default)]
pub struct Found {
    pub previews: Vec<Embedded>,
    /// EXIF orientation (1-8) the container records, if any.
    pub orientation: Option<u16>,
}

/// The preview bytes and the container's orientation.
pub struct Extracted {
    pub jpeg: Vec<u8>,
    pub orientation: Option<u16>,
}

/// The largest JPEG we read out of a RAW file.
pub const MAX_JPEG: u64 = 64 * 1024 * 1024;
/// How much of a file the fallback scan reads.
pub const SCAN_LIMIT: u64 = 64 * 1024 * 1024;
const BLOCK: u64 = 64 * 1024;
const MAX_BLOCKS: usize = 256;
/// Bytes read from a candidate to find its size (APP segments come first).
const PROBE: usize = 256 * 1024;
const MAX_IFDS: usize = 64;
const MAX_ENTRIES: u16 = 512;
const MAX_CANDIDATES: usize = 32;
const MAX_BOXES: usize = 256;
/// JPEG ends the fallback scan looks for (each walk is up to `MAX_JPEG`).
const MAX_SCAN_ENDS: usize = 16;

/// Small reads through a cache of 64 KB blocks; big ones go straight through.
struct Cached<'a, S> {
    inner: &'a mut S,
    blocks: HashMap<u64, Vec<u8>>,
}

impl<S: RangeSource + Send> Cached<'_, S> {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    async fn get(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let size = self.size();
        if offset >= size || len == 0 {
            return Ok(Vec::new());
        }
        let end = offset.saturating_add(len as u64).min(size);
        if len > 4 * BLOCK as usize {
            return self.inner.read_at(offset, (end - offset) as usize).await;
        }
        if self.blocks.len() > MAX_BLOCKS {
            self.blocks.clear();
        }
        let mut out = Vec::with_capacity((end - offset) as usize);
        let mut b = offset / BLOCK;
        while b * BLOCK < end {
            if !self.blocks.contains_key(&b) {
                let data = self.inner.read_at(b * BLOCK, BLOCK as usize).await?;
                self.blocks.insert(b, data);
            }
            let data = &self.blocks[&b];
            let bstart = b * BLOCK;
            let from = offset.max(bstart) - bstart;
            let to = (end.min(bstart + BLOCK) - bstart).min(data.len() as u64);
            if from >= to {
                break; // short read: the file ended early
            }
            out.extend_from_slice(&data[from as usize..to as usize]);
            b += 1;
        }
        Ok(out)
    }
}

#[derive(Clone, Copy)]
enum Order {
    Le,
    Be,
}

impl Order {
    fn u16(self, b: &[u8], i: usize) -> Option<u16> {
        let s: [u8; 2] = b.get(i..i.checked_add(2)?)?.try_into().ok()?;
        Some(match self {
            Order::Le => u16::from_le_bytes(s),
            Order::Be => u16::from_be_bytes(s),
        })
    }
    fn u32(self, b: &[u8], i: usize) -> Option<u32> {
        let s: [u8; 4] = b.get(i..i.checked_add(4)?)?.try_into().ok()?;
        Some(match self {
            Order::Le => u32::from_le_bytes(s),
            Order::Be => u32::from_be_bytes(s),
        })
    }
}

fn be_u32(b: &[u8], i: usize) -> Option<u32> {
    Order::Be.u32(b, i)
}

fn be_u64(b: &[u8], i: usize) -> Option<u64> {
    let s: [u8; 8] = b.get(i..i.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_be_bytes(s))
}

/// Width and height of a JPEG this module may use as a preview: baseline,
/// extended or progressive (SOF0/1/2). Lossless, hierarchical and
/// arithmetic-coded JPEGs (how some cameras store sensor data) give `None`.
pub fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    loop {
        if *b.get(i)? != 0xFF {
            return None;
        }
        while *b.get(i)? == 0xFF {
            i += 1;
        }
        let m = b[i];
        i += 1;
        match m {
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let len = Order::Be.u16(b, i)? as usize;
        if len < 2 {
            return None;
        }
        match m {
            0xC0..=0xC2 => {
                let h = Order::Be.u16(b, i + 3)? as u32;
                let w = Order::Be.u16(b, i + 5)? as u32;
                return (w > 0 && h > 0).then_some((w, h));
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            _ => {}
        }
        i = i.checked_add(len)?;
    }
}

/// Where the JPEG starting at `start` ends (just past its EOI marker).
pub fn jpeg_end(b: &[u8], start: usize) -> Option<usize> {
    if b.get(start..start.checked_add(2)?)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = start + 2;
    loop {
        if *b.get(i)? != 0xFF {
            return None;
        }
        while *b.get(i)? == 0xFF {
            i += 1;
        }
        let m = b[i];
        i += 1;
        match m {
            0xD9 => return Some(i),
            0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        let len = Order::Be.u16(b, i)? as usize;
        if len < 2 {
            return None;
        }
        i = i.checked_add(len)?;
        if m == 0xDA {
            // Entropy-coded data: runs to the next marker that isn't a
            // stuffed byte, a restart marker or fill.
            loop {
                let j = i + memchr_ff(b.get(i..)?)?;
                let k = *b.get(j + 1)?;
                match k {
                    0x00 | 0xD0..=0xD7 => i = j + 2,
                    0xFF => i = j + 1,
                    _ => {
                        i = j;
                        break;
                    }
                }
            }
        }
    }
}

fn memchr_ff(b: &[u8]) -> Option<usize> {
    b.iter().position(|&x| x == 0xFF)
}

/// Pick the preview to use for a picture whose long edge should be about
/// `want_long` pixels: the smallest that is at least that big, else the
/// largest.
pub fn pick(previews: &[Embedded], want_long: u32) -> Option<Embedded> {
    let mut v: Vec<Embedded> = previews.to_vec();
    v.sort_by_key(|e| (e.width as u64 * e.height as u64, e.len));
    v.iter()
        .find(|e| e.width.max(e.height) >= want_long)
        .or(v.last())
        .copied()
}

/// Find the embedded previews of a RAW file.
pub async fn find<S: RangeSource + Send>(src: &mut S) -> io::Result<Found> {
    let mut c = Cached {
        inner: src,
        blocks: HashMap::new(),
    };
    let mut found = Found::default();
    let mut spans: Vec<(u64, u64)> = Vec::new();
    let head = c.get(0, 64).await?;
    if head.starts_with(b"FUJIFILMCCD-RAW") {
        let h = c.get(84, 8).await?;
        if let (Some(off), Some(len)) = (be_u32(&h, 0), be_u32(&h, 4)) {
            spans.push((off as u64, len as u64));
        }
    } else if head.get(4..8) == Some(b"ftyp") {
        bmff(&mut c, &mut spans, &mut found.orientation).await?;
    } else if tiff_order(&head).is_some() {
        tiff(&mut c, 0, &mut spans, &mut found.orientation, true).await?;
    }
    let size = c.size();
    let mut seen = HashSet::new();
    for (off, len) in spans {
        if found.previews.len() >= MAX_CANDIDATES {
            break;
        }
        if !(128..=MAX_JPEG).contains(&len) || off.checked_add(len).is_none_or(|e| e > size) {
            continue;
        }
        if !seen.insert((off, len)) {
            continue;
        }
        let probe = c.get(off, PROBE.min(len as usize)).await?;
        if let Some((width, height)) = jpeg_size(&probe) {
            found.previews.push(Embedded {
                offset: off,
                len,
                width,
                height,
            });
        }
    }
    if found.previews.is_empty() {
        let buf = c.inner.read_at(0, size.min(SCAN_LIMIT) as usize).await?;
        // (CPU-bound on up to 64 MB: off the async workers.)
        found.previews = tokio::task::spawn_blocking(move || scan(&buf))
            .await
            .map_err(io::Error::other)?;
    }
    Ok(found)
}

/// Read the preview that best fits `want_long` pixels, with the container's
/// orientation. `None` when the file has no usable preview.
pub async fn extract<S: RangeSource + Send>(
    src: &mut S,
    want_long: u32,
) -> io::Result<Option<Extracted>> {
    let found = find(src).await?;
    let Some(best) = pick(&found.previews, want_long) else {
        return Ok(None);
    };
    let jpeg = src.read_at(best.offset, best.len as usize).await?;
    if jpeg.len() as u64 != best.len || jpeg_size(&jpeg).is_none() {
        return Ok(None);
    }
    Ok(Some(Extracted {
        jpeg,
        orientation: found.orientation,
    }))
}

/// JPEG streams anywhere in `b` (the fallback for formats not parsed).
/// Bounded work on any input: an end is looked for only after a valid
/// start, within `MAX_JPEG`, and at most `MAX_SCAN_ENDS` times.
pub fn scan(b: &[u8]) -> Vec<Embedded> {
    let mut out = Vec::new();
    let mut ends = 0;
    let mut i = 0;
    while out.len() < MAX_CANDIDATES && ends < MAX_SCAN_ENDS && i + 3 <= b.len() {
        let Some(p) = b[i..].windows(3).position(|w| w == [0xFF, 0xD8, 0xFF]) else {
            break;
        };
        let start = i + p;
        // (A thumbnail inside this JPEG's EXIF is found too: the scan goes
        // on right after each SOI.)
        i = start + 2;
        let probe = &b[start..b.len().min(start + PROBE)];
        let Some((width, height)) = jpeg_size(probe) else {
            continue;
        };
        ends += 1;
        let window = &b[..b.len().min(start.saturating_add(MAX_JPEG as usize))];
        if let Some(end) = jpeg_end(window, start) {
            out.push(Embedded {
                offset: start as u64,
                len: (end - start) as u64,
                width,
                height,
            });
        }
    }
    out
}

fn tiff_order(h: &[u8]) -> Option<Order> {
    let order = match h.get(0..2)? {
        b"II" => Order::Le,
        b"MM" => Order::Be,
        _ => return None,
    };
    // TIFF 42; Olympus ORF "RO"/"RS"; Panasonic RW2 0x55.
    matches!(order.u16(h, 2)?, 42 | 0x4F52 | 0x5352 | 0x55).then_some(order)
}

/// Walk a TIFF structure that starts at `base` (offsets are relative to it).
async fn tiff<S: RangeSource + Send>(
    c: &mut Cached<'_, S>,
    base: u64,
    spans: &mut Vec<(u64, u64)>,
    orientation: &mut Option<u16>,
    want_previews: bool,
) -> io::Result<()> {
    let h = c.get(base, 8).await?;
    let Some(order) = tiff_order(&h) else {
        return Ok(());
    };
    let Some(ifd0) = order.u32(&h, 4) else {
        return Ok(());
    };
    let mut todo = vec![(ifd0 as u64, true)];
    let mut visited = HashSet::new();
    while let Some((off, is_ifd0)) = todo.pop() {
        if off == 0 || visited.len() >= MAX_IFDS || !visited.insert(off) {
            continue;
        }
        let Some(at) = base.checked_add(off) else {
            continue;
        };
        let n = c.get(at, 2).await?;
        let Some(count) = order.u16(&n, 0) else {
            continue;
        };
        if count == 0 || count > MAX_ENTRIES {
            continue;
        }
        let body = c.get(at + 2, count as usize * 12 + 4).await?;
        let (mut strip, mut strip_len, mut jpeg, mut jpeg_len) = (None, None, None, None);
        for e in 0..count as usize {
            let p = e * 12;
            let (Some(tag), Some(typ), Some(cnt)) = (
                order.u16(&body, p),
                order.u16(&body, p + 2),
                order.u32(&body, p + 4),
            ) else {
                break;
            };
            let value = if typ == 3 {
                order.u16(&body, p + 8).map(u64::from)
            } else {
                order.u32(&body, p + 8).map(u64::from)
            };
            let Some(value) = value else { break };
            match tag {
                0x0112 if is_ifd0 && typ == 3 && orientation.is_none() => {
                    *orientation = Some(value as u16).filter(|o| (1..=8).contains(o));
                }
                0x0111 if cnt == 1 => strip = Some(value),
                0x0117 if cnt == 1 => strip_len = Some(value),
                0x0201 => jpeg = Some(value),
                0x0202 => jpeg_len = Some(value),
                0x014A if typ == 4 || typ == 13 => {
                    if cnt == 1 {
                        todo.push((value, false));
                    } else if cnt <= 16 {
                        let arr = c.get(base.saturating_add(value), cnt as usize * 4).await?;
                        for k in 0..cnt as usize {
                            if let Some(v) = order.u32(&arr, k * 4) {
                                todo.push((v as u64, false));
                            }
                        }
                    }
                }
                // JPEG data stored as an opaque tag (RW2 JpgFromRaw), not the
                // maker notes, XMP or ICC profile.
                t if typ == 7 && cnt >= 4096 && !matches!(t, 0x927C | 0x02BC | 0x8773) => {
                    spans.push((base.saturating_add(value), cnt as u64));
                }
                _ => {}
            }
        }
        if want_previews {
            if let (Some(o), Some(l)) = (jpeg, jpeg_len) {
                spans.push((base.saturating_add(o), l));
            }
            if let (Some(o), Some(l)) = (strip, strip_len) {
                spans.push((base.saturating_add(o), l));
            }
        }
        if let Some(next) = order.u32(&body, count as usize * 12) {
            todo.push((next as u64, false));
        }
    }
    Ok(())
}

/// The boxes between `start` and `end`: (type, payload start, box end).
async fn boxes<S: RangeSource + Send>(
    c: &mut Cached<'_, S>,
    start: u64,
    end: u64,
) -> io::Result<Vec<([u8; 4], u64, u64)>> {
    let mut out = Vec::new();
    let mut at = start;
    while at.saturating_add(8) <= end && out.len() < MAX_BOXES {
        let h = c.get(at, 16).await?;
        let (Some(size), Some(kind)) = (be_u32(&h, 0), h.get(4..8)) else {
            break;
        };
        let kind: [u8; 4] = kind.try_into().unwrap_or_default();
        let (header, size) = match size {
            0 => (8, end - at),
            1 => match be_u64(&h, 8) {
                Some(s) => (16, s),
                None => break,
            },
            s => (8, s as u64),
        };
        if size < header {
            break;
        }
        let Some(box_end) = at.checked_add(size).filter(|e| *e <= end) else {
            break;
        };
        out.push((kind, at + header, box_end));
        at = box_end;
    }
    Ok(out)
}

const UUID_CANON: [u8; 16] = [
    0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48,
];
const UUID_PREVIEW: [u8; 16] = [
    0xea, 0xf4, 0x2b, 0x5e, 0x1c, 0x98, 0x4b, 0x88, 0xb9, 0xfb, 0xb7, 0xdc, 0x40, 0x6e, 0x4d, 0x16,
];

/// Canon CR3 (and other ISO BMFF files).
async fn bmff<S: RangeSource + Send>(
    c: &mut Cached<'_, S>,
    spans: &mut Vec<(u64, u64)>,
    orientation: &mut Option<u16>,
) -> io::Result<()> {
    let size = c.size();
    for (kind, body, end) in boxes(c, 0, size).await? {
        match &kind {
            b"moov" => {
                let mut first_trak = true;
                for (k, b, e) in boxes(c, body, end).await? {
                    if &k == b"uuid" && e - b >= 16 && c.get(b, 16).await? == UUID_CANON {
                        for (k2, b2, _) in boxes(c, b + 16, e).await? {
                            if &k2 == b"CMT1" {
                                tiff(c, b2, spans, orientation, false).await?;
                            }
                        }
                    } else if &k == b"trak" && first_trak {
                        first_trak = false;
                        if let Some(span) = first_sample(c, b, e).await? {
                            spans.push(span);
                        }
                    }
                }
            }
            b"uuid" if end - body >= 16 && c.get(body, 16).await? == UUID_PREVIEW => {
                // PRVW: a small header, then the JPEG.
                let payload = c
                    .get(body + 16, (end - body - 16).min(PROBE as u64) as usize)
                    .await?;
                if let Some(p) = payload.windows(3).position(|w| w == [0xFF, 0xD8, 0xFF]) {
                    let start = body + 16 + p as u64;
                    let all = c.get(start, (end - start).min(MAX_JPEG) as usize).await?;
                    if let Some(len) = jpeg_end(&all, 0) {
                        spans.push((start, len as u64));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Offset and size of a track's first sample (CR3 track 1: the JPEG).
async fn first_sample<S: RangeSource + Send>(
    c: &mut Cached<'_, S>,
    trak: u64,
    end: u64,
) -> io::Result<Option<(u64, u64)>> {
    let mut range = (trak, end);
    for want in [b"mdia", b"minf", b"stbl"] {
        let found = boxes(c, range.0, range.1)
            .await?
            .into_iter()
            .find(|(k, _, _)| k == want);
        let Some((_, b, e)) = found else {
            return Ok(None);
        };
        range = (b, e);
    }
    let (mut size, mut offset) = (None, None);
    for (k, b, _) in boxes(c, range.0, range.1).await? {
        let d = c.get(b, 20).await?;
        match &k {
            b"stsz" => {
                // version+flags, sample_size, count, then the sizes
                size = match be_u32(&d, 4) {
                    Some(0) => be_u32(&d, 12).map(u64::from),
                    s => s.map(u64::from),
                };
            }
            b"co64" => offset = be_u64(&d, 8),
            b"stco" => offset = be_u32(&d, 8).map(u64::from),
            _ => {}
        }
    }
    Ok(size.zip(offset).map(|(s, o)| (o, s)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A real (tiny) JPEG of the given size, encoded by the image crate.
    pub fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img =
            image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 7) as u8, (y * 5) as u8, 90]));
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
            .encode_image(&img)
            .unwrap();
        out
    }

    /// A lossless-JPEG-like stream (SOF3), as sensor data is stored.
    fn lossless() -> Vec<u8> {
        let mut v = vec![
            0xFF, 0xD8, 0xFF, 0xC3, 0x00, 0x0B, 8, 0x0F, 0xA0, 0x17, 0x70, 1, 1, 0x11, 0,
        ];
        v.extend(std::iter::repeat_n(0x55, 5000));
        v.extend([0xFF, 0xD9]);
        v
    }

    /// Little-endian TIFF builder: IFDs of (tag, type, count, value).
    pub struct Tiff {
        pub buf: Vec<u8>,
    }

    impl Tiff {
        pub fn new() -> Self {
            let mut buf = b"II*\0".to_vec();
            buf.extend(0u32.to_le_bytes());
            Tiff { buf }
        }
        /// Append data, returning its offset.
        pub fn data(&mut self, d: &[u8]) -> u32 {
            let off = self.buf.len() as u32;
            self.buf.extend_from_slice(d);
            off
        }
        /// Append an IFD, returning its offset. `next` patched later.
        pub fn ifd(&mut self, entries: &[(u16, u16, u32, u32)]) -> u32 {
            let off = self.buf.len() as u32;
            self.buf.extend((entries.len() as u16).to_le_bytes());
            for &(tag, typ, cnt, val) in entries {
                self.buf.extend(tag.to_le_bytes());
                self.buf.extend(typ.to_le_bytes());
                self.buf.extend(cnt.to_le_bytes());
                self.buf.extend(val.to_le_bytes());
            }
            self.buf.extend(0u32.to_le_bytes());
            off
        }
        pub fn set_ifd0(&mut self, off: u32) {
            self.buf[4..8].copy_from_slice(&off.to_le_bytes());
        }
        pub fn link(&mut self, ifd: u32, next: u32) {
            let n =
                u16::from_le_bytes([self.buf[ifd as usize], self.buf[ifd as usize + 1]]) as usize;
            let at = ifd as usize + 2 + n * 12;
            self.buf[at..at + 4].copy_from_slice(&next.to_le_bytes());
        }
    }

    async fn find_in(b: &[u8]) -> Found {
        find(&mut SliceSource(b)).await.unwrap()
    }

    #[test]
    fn jpeg_size_reads_sof_and_rejects_lossless() {
        assert_eq!(jpeg_size(&jpeg(40, 30)), Some((40, 30)));
        assert_eq!(jpeg_size(&lossless()), None);
        assert_eq!(jpeg_size(b"\xFF\xD8"), None);
        assert_eq!(jpeg_size(b"not a jpeg"), None);
        // SOS before any SOF
        assert_eq!(jpeg_size(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2]), None);
        // a segment length below 2
        assert_eq!(jpeg_size(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 1]), None);
        // zero dimensions
        assert_eq!(
            jpeg_size(&[0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8, 0, 0, 0, 0, 1]),
            None
        );
        // restart markers and fill bytes are skipped
        assert_eq!(
            jpeg_size(&[
                0xFF, 0xD8, 0xFF, 0xFF, 0xD0, 0xFF, 0xC2, 0, 11, 8, 0, 3, 0, 4, 1
            ]),
            Some((4, 3))
        );
        // garbage where a marker should be
        assert_eq!(jpeg_size(&[0xFF, 0xD8, 0x12]), None);
    }

    #[test]
    fn jpeg_end_finds_eoi_past_entropy_data() {
        let j = jpeg(64, 48);
        let mut b = vec![1, 2, 3];
        b.extend(&j);
        b.extend([9; 50]);
        assert_eq!(jpeg_end(&b, 3), Some(3 + j.len()));
        assert_eq!(jpeg_end(&b, 0), None);
        // truncated
        assert_eq!(jpeg_end(&j[..j.len() - 2], 0), None);
        // bad segment length
        assert_eq!(jpeg_end(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0], 0), None);
        assert_eq!(jpeg_end(&[0xFF, 0xD8, 0x00], 0), None);
        // stuffed bytes, restart markers and fill inside scan data
        let s = [
            0xFF, 0xD8, 0xFF, 0xDA, 0, 2, 1, 0xFF, 0x00, 2, 0xFF, 0xD3, 0xFF, 0xFF, 0xD9,
        ];
        assert_eq!(jpeg_end(&s, 0), Some(s.len()));
        // a second scan (progressive): marker after entropy data, then EOI
        let p = [
            0xFF, 0xD8, 0xFF, 0xDA, 0, 2, 1, 0xFF, 0xC4, 0, 2, 0xFF, 0xD9,
        ];
        assert_eq!(jpeg_end(&p, 0), Some(p.len()));
    }

    #[test]
    fn pick_prefers_the_smallest_big_enough() {
        let e = |w, h| Embedded {
            offset: 0,
            len: 1,
            width: w,
            height: h,
        };
        let v = [e(160, 120), e(6000, 4000), e(1620, 1080)];
        assert_eq!(pick(&v, 640).unwrap().width, 1620);
        assert_eq!(pick(&v, 2048).unwrap().width, 6000);
        assert_eq!(pick(&v, 9000).unwrap().width, 6000);
        assert_eq!(pick(&[], 10), None);
    }

    #[tokio::test]
    async fn tiff_finds_ifd0_strip_subifd_jpeg_and_orientation() {
        // CR2/NEF-like: IFD0 holds a full-size JPEG as a strip, a SubIFD a
        // JPEGInterchangeFormat preview, IFD1 a tiny thumbnail, and a raw
        // strip of lossless JPEG that must not count.
        let big = jpeg(600, 400);
        let small = jpeg(160, 120);
        let mid = jpeg(320, 240);
        let raw = lossless();
        let mut t = Tiff::new();
        let big_at = t.data(&big);
        let small_at = t.data(&small);
        let mid_at = t.data(&mid);
        let raw_at = t.data(&raw);
        let sub = t.ifd(&[(0x0201, 4, 1, mid_at), (0x0202, 4, 1, mid.len() as u32)]);
        let raw_ifd = t.ifd(&[(0x0111, 4, 1, raw_at), (0x0117, 4, 1, raw.len() as u32)]);
        let ifd1 = t.ifd(&[(0x0201, 4, 1, small_at), (0x0202, 4, 1, small.len() as u32)]);
        let ifd0 = t.ifd(&[
            (0x0111, 4, 1, big_at),
            (0x0112, 3, 1, 6),
            (0x0117, 4, 1, big.len() as u32),
            (0x014A, 4, 1, sub),
        ]);
        t.set_ifd0(ifd0);
        t.link(ifd0, ifd1);
        t.link(ifd1, raw_ifd);
        let f = find_in(&t.buf).await;
        assert_eq!(f.orientation, Some(6));
        let mut sizes: Vec<_> = f.previews.iter().map(|e| (e.width, e.height)).collect();
        sizes.sort();
        assert_eq!(sizes, vec![(160, 120), (320, 240), (600, 400)]);
        let x = extract(&mut SliceSource(&t.buf), 300)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(x.jpeg, mid);
        assert_eq!(x.orientation, Some(6));
    }

    #[tokio::test]
    async fn tiff_subifd_arrays_undefined_tags_and_big_endian() {
        let a = jpeg(100, 80);
        let b = jpeg(200, 150);
        // big-endian file with a SubIFD array of two and an RW2-style tag
        let mut buf = b"MM\0*\0\0\0\0".to_vec();
        let put = |buf: &mut Vec<u8>, d: &[u8]| {
            let o = buf.len() as u32;
            buf.extend_from_slice(d);
            o
        };
        let a_at = put(&mut buf, &a);
        let mut b_padded = b.clone();
        b_padded.resize(b.len().max(4096), 0);
        let b_at = put(&mut buf, &b_padded);
        let ifd = |buf: &mut Vec<u8>, e: &[(u16, u16, u32, u32)]| {
            let o = buf.len() as u32;
            buf.extend((e.len() as u16).to_be_bytes());
            for &(t, ty, c, v) in e {
                buf.extend(t.to_be_bytes());
                buf.extend(ty.to_be_bytes());
                buf.extend(c.to_be_bytes());
                if ty == 3 {
                    buf.extend((v as u16).to_be_bytes());
                    buf.extend([0, 0]);
                } else {
                    buf.extend(v.to_be_bytes());
                }
            }
            buf.extend(0u32.to_be_bytes());
            o
        };
        let s1 = ifd(
            &mut buf,
            &[(0x0201, 4, 1, a_at), (0x0202, 3, 1, a.len() as u32)],
        );
        let s2 = ifd(
            &mut buf,
            &[(0x0201, 4, 1, a_at), (0x0202, 4, 1, a.len() as u32)],
        );
        let arr = put(&mut buf, &[s1.to_be_bytes(), s2.to_be_bytes()].concat());
        let ifd0 = ifd(
            &mut buf,
            &[
                (0x002E, 7, b_padded.len() as u32, b_at),
                (0x0112, 3, 1, 9),
                (0x014A, 13, 2, arr),
            ],
        );
        buf[4..8].copy_from_slice(&ifd0.to_be_bytes());
        let f = find_in(&buf).await;
        assert_eq!(f.orientation, None, "9 is not an orientation");
        let mut sizes: Vec<_> = f.previews.iter().map(|e| e.width).collect();
        sizes.sort();
        assert_eq!(sizes, vec![100, 200], "duplicates collapse");
    }

    #[tokio::test]
    async fn tiff_survives_loops_and_bad_offsets() {
        let mut t = Tiff::new();
        let a = t.ifd(&[(0x0201, 4, 1, 0xFFFF_FFF0), (0x0202, 4, 1, 0xFFFF_FFF0)]);
        let b = t.ifd(&[(0x014A, 4, 1, a), (0x0111, 4, 1, 3), (0x0117, 4, 1, 10)]);
        t.set_ifd0(a);
        t.link(a, b);
        t.link(b, a); // a loop
        let f = find_in(&t.buf).await;
        assert!(f.previews.is_empty());
        // an IFD count past the end, and an absurd count
        let mut t = Tiff::new();
        t.set_ifd0(4000);
        assert!(find_in(&t.buf).await.previews.is_empty());
        let mut t = Tiff::new();
        let o = t.data(&[0xFF, 0xFF]);
        t.set_ifd0(o);
        assert!(find_in(&t.buf).await.previews.is_empty());
        // truncated entries
        let mut t = Tiff::new();
        let o = t.data(&[3, 0, 1, 1]);
        t.set_ifd0(o);
        assert!(find_in(&t.buf).await.previews.is_empty());
        // ORF and RW2 magics are TIFFs; another magic is not
        assert!(tiff_order(b"IIRO\x08\0\0\0").is_some());
        assert!(tiff_order(b"IIU\0\x08\0\0\0").is_some());
        assert!(tiff_order(b"II\x2b\0").is_none());
        assert!(tiff_order(b"XX").is_none());
    }

    #[tokio::test]
    async fn raf_header_points_at_the_jpeg() {
        let j = jpeg(120, 80);
        let mut b = b"FUJIFILMCCD-RAW 0201FF383501".to_vec();
        b.resize(100, 0);
        let off = b.len() as u32;
        b[84..88].copy_from_slice(&off.to_be_bytes());
        b[88..92].copy_from_slice(&(j.len() as u32).to_be_bytes());
        b.extend(&j);
        let x = extract(&mut SliceSource(&b), 640).await.unwrap().unwrap();
        assert_eq!(x.jpeg, j);
        assert_eq!(x.orientation, None);
    }

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend(kind);
        v.extend(body);
        v
    }

    /// A CR3-like file: track 1 holds a 640x480 JPEG, a PRVW uuid box a
    /// 160x120 one, CMT1 the orientation. `co64` picks the offset box type.
    pub fn cr3(co64: bool) -> (Vec<u8>, Vec<u8>) {
        let full = jpeg(640, 480);
        let prvw = jpeg(160, 120);
        let mut cmt1 = Tiff::new();
        let i = cmt1.ifd(&[(0x0112, 3, 1, 8)]);
        cmt1.set_ifd0(i);
        let ftyp = bx(b"ftyp", b"crx \0\0\0\x01crx isom");
        let canon = bx(
            b"uuid",
            &[UUID_CANON.to_vec(), bx(b"CMT1", &cmt1.buf)].concat(),
        );
        let mut preview_body = UUID_PREVIEW.to_vec();
        preview_body.extend([0; 8]);
        preview_body.extend(bx(b"PRVW", &[vec![0; 14], prvw.clone()].concat()));
        let preview = bx(b"uuid", &preview_body);
        // offsets depend on the moov size, which doesn't depend on them
        let build = |off: u64| {
            let stsz = bx(
                b"stsz",
                &[
                    [0u8; 4].to_vec(),
                    0u32.to_be_bytes().to_vec(),
                    1u32.to_be_bytes().to_vec(),
                    (full.len() as u32).to_be_bytes().to_vec(),
                ]
                .concat(),
            );
            let co = if co64 {
                bx(
                    b"co64",
                    &[
                        [0u8; 4].to_vec(),
                        1u32.to_be_bytes().to_vec(),
                        off.to_be_bytes().to_vec(),
                    ]
                    .concat(),
                )
            } else {
                bx(
                    b"stco",
                    &[
                        [0u8; 4].to_vec(),
                        1u32.to_be_bytes().to_vec(),
                        (off as u32).to_be_bytes().to_vec(),
                    ]
                    .concat(),
                )
            };
            let stbl = bx(b"stbl", &[bx(b"stsd", &[0; 8]), stsz, co].concat());
            let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &stbl)));
            let trak2 = bx(b"trak", &bx(b"mdia", &[]));
            bx(b"moov", &[canon.clone(), trak, trak2].concat())
        };
        let moov_len = build(0).len();
        let mdat_at = (ftyp.len() + moov_len + preview.len() + 8) as u64;
        let mut file = [ftyp, build(mdat_at), preview].concat();
        file.extend(bx(b"mdat", &full));
        (file, full)
    }

    #[tokio::test]
    async fn cr3_track_one_prvw_and_cmt1() {
        for co64 in [true, false] {
            let (file, full) = cr3(co64);
            let f = find_in(&file).await;
            assert_eq!(f.orientation, Some(8));
            let mut sizes: Vec<_> = f.previews.iter().map(|e| e.width).collect();
            sizes.sort();
            assert_eq!(sizes, vec![160, 640]);
            let x = extract(&mut SliceSource(&file), 2048)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(x.jpeg, full);
        }
    }

    #[tokio::test]
    async fn bmff_box_edge_cases() {
        // largesize box, a zero-size (to end) box, and a box past the end
        let mut f = bx(b"ftyp", b"crx ");
        let mut large = 1u32.to_be_bytes().to_vec();
        large.extend(b"free");
        large.extend(24u64.to_be_bytes());
        large.extend([0; 8]);
        f.extend(large);
        f.extend(0u32.to_be_bytes());
        f.extend(b"skip");
        f.extend([0; 20]);
        assert!(find_in(&f).await.previews.is_empty());
        let mut g = bx(b"ftyp", b"crx ");
        g.extend(1000u32.to_be_bytes());
        g.extend(b"moov");
        assert!(find_in(&g).await.previews.is_empty());
        let mut h = bx(b"ftyp", b"crx ");
        h.extend(4u32.to_be_bytes()); // smaller than its header
        h.extend(b"moov");
        assert!(find_in(&h).await.previews.is_empty());
        let mut k = bx(b"ftyp", b"crx ");
        k.extend(1u32.to_be_bytes()); // largesize cut off
        k.extend(b"moov");
        assert!(find_in(&k).await.previews.is_empty());
        // a trak without stbl
        let m = [
            bx(b"ftyp", b"crx "),
            bx(b"moov", &bx(b"trak", &bx(b"mdia", &[]))),
        ]
        .concat();
        assert!(find_in(&m).await.previews.is_empty());
    }

    #[test]
    fn the_scan_stays_linear_on_hostile_input() {
        let t = std::time::Instant::now();
        // Many starts with no SOF and no 0xFF after them.
        let mut b = Vec::new();
        for _ in 0..200_000 {
            b.extend([0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02]);
            b.extend([0x11; 10]);
        }
        assert!(scan(&b).is_empty());
        // Many valid starts whose data never ends.
        let mut b = Vec::new();
        let sof = [
            0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0, 0xFF, 0xDA, 0, 2,
        ];
        for _ in 0..20_000 {
            b.extend(sof);
            b.extend([0x22; 40]);
        }
        assert!(scan(&b).is_empty());
        let took = t.elapsed();
        assert!(took < std::time::Duration::from_secs(20), "{took:?}");
    }

    #[tokio::test]
    async fn a_uuid_box_too_short_for_its_uuid() {
        let mut f = bx(b"ftyp", b"crx ");
        f.extend(bx(b"uuid", &[]));
        f.extend(UUID_PREVIEW);
        f.extend(bx(b"moov", &bx(b"uuid", &[])));
        f.extend(UUID_CANON);
        assert!(find_in(&f).await.previews.is_empty());
    }

    #[tokio::test]
    async fn unknown_containers_fall_back_to_a_scan() {
        let a = jpeg(300, 200);
        let mut b = b"OLYMPUS-ish header".to_vec();
        b.extend([0u8; 100]);
        b.extend(&a);
        b.extend([7u8; 64]);
        b.extend(&lossless());
        let x = extract(&mut SliceSource(&b), 2048).await.unwrap().unwrap();
        assert_eq!(x.jpeg, a);
        // nothing at all
        assert!(
            extract(&mut SliceSource(b"plain text"), 100)
                .await
                .unwrap()
                .is_none()
        );
        assert!(extract(&mut SliceSource(b""), 100).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn the_block_cache_reads_across_blocks_and_short_files() {
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut s = SliceSource(&data);
        let mut c = Cached {
            inner: &mut s,
            blocks: HashMap::new(),
        };
        let got = c.get(65_000, 2_000).await.unwrap();
        assert_eq!(got, data[65_000..67_000]);
        assert_eq!(c.get(199_990, 100).await.unwrap(), data[199_990..]);
        assert!(c.get(300_000, 10).await.unwrap().is_empty());
        assert!(c.get(0, 0).await.unwrap().is_empty());
        let big = c.get(0, 300_000).await.unwrap();
        assert_eq!(big.len(), data.len());
        for i in 0..300 {
            c.get(i * BLOCK % 190_000, 10).await.unwrap();
        }
        assert!(c.blocks.len() <= MAX_BLOCKS + 1);
    }
}
