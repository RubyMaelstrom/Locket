//! Marker parsing, frame setup and scan decoding.

use crate::color::{self, ColorSpace};
use crate::entropy::{self, ZIGZAG};
use crate::huffman::{BitReader, Class, HuffTable, find_marker};
use crate::{Error, Image, Info, exif, idct};

/// Largest image we are willing to decode, in pixels.
const MAX_PIXELS: u64 = 1 << 28;

/// Maximum number of blocks in an interleaved MCU (JPEG B.2.3).
const MAX_BLOCKS_IN_MCU: usize = 10;

/// Allocates a vector without aborting the process if memory is short.
pub(crate) fn alloc<T: Clone>(len: usize, value: T) -> Result<Vec<T>, Error> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| Error::TooLarge)?;
    v.resize(len, value);
    Ok(v)
}

/// One color component of the frame.
pub(crate) struct Component {
    id: u8,
    /// Sampling factors.
    pub(crate) h: usize,
    pub(crate) v: usize,
    /// Quantization table selector.
    tq: usize,
    /// Number of blocks covering the component's samples.
    bw: usize,
    bh: usize,
    /// Size of one block after the (possibly reduced) inverse DCT: 1, 2, 4 or 8.
    pub(crate) bs: usize,
    /// Size of the component's real samples at output scale.
    pub(crate) dw: usize,
    pub(crate) dh: usize,
    /// Decoded samples, `bw * bs` wide and `bh * bs` tall.
    pub(crate) plane: Vec<u8>,
    /// Progressive only: quantized coefficients in natural order, `coef_stride` per
    /// block: 64, or 1 (just DC) when decoding at 1/8 scale.
    coefs: Vec<i16>,
    coef_stride: usize,
    /// The quantization table in effect for this component (natural order).
    qt: Option<[u16; 64]>,
}

impl Component {
    pub(crate) fn stride(&self) -> usize {
        self.bw * self.bs
    }
}

/// Writes one block's inverse DCT into a component plane.
#[inline]
fn put_block(
    plane: &mut [u8],
    stride: usize,
    bs: usize,
    (bx, by): (usize, usize),
    coefs: &[i16; 64],
    qt: &[u16; 64],
    dc_only: bool,
) {
    let out = &mut plane[by * bs * stride + bx * bs..];
    if dc_only || bs == 1 {
        idct::fill(out, stride, bs, idct::dc_value(coefs[0], qt[0]));
        return;
    }
    match bs {
        8 => idct::idct8(coefs, qt, out, stride),
        4 => idct::idct4(coefs, qt, out, stride),
        _ => idct::idct2(coefs, qt, out, stride),
    }
}

pub(crate) struct Frame {
    progressive: bool,
    pub(crate) comps: Vec<Component>,
    pub(crate) hmax: usize,
    pub(crate) vmax: usize,
    mcus_x: usize,
    mcus_y: usize,
    /// Block output size of components with maximal sampling factors (8 / scale).
    pub(crate) min_size: usize,
    pub(crate) out_w: usize,
    pub(crate) out_h: usize,
}

impl Frame {
    /// Builds the frame from a SOF segment, sizing everything for `scale_denom`.
    fn new(marker: u8, seg: &[u8], scale_denom: usize) -> Result<Frame, Error> {
        if seg.len() < 6 {
            return Err(Error::Truncated);
        }
        match seg[0] {
            8 => {}
            12 | 16 => return Err(Error::Unsupported("12-bit samples")),
            _ => return Err(Error::Invalid("bad sample precision")),
        }
        let height = u16::from_be_bytes([seg[1], seg[2]]) as usize;
        let width = u16::from_be_bytes([seg[3], seg[4]]) as usize;
        let nf = seg[5] as usize;
        if height == 0 {
            return Err(Error::Unsupported("height defined by a DNL marker"));
        }
        if width == 0 {
            return Err(Error::Invalid("zero width"));
        }
        if !matches!(nf, 1 | 3 | 4) {
            return Err(Error::Unsupported("component count other than 1, 3 or 4"));
        }
        if seg.len() < 6 + 3 * nf {
            return Err(Error::Truncated);
        }
        if (width as u64) * (height as u64) > MAX_PIXELS {
            return Err(Error::TooLarge);
        }

        let mut params = Vec::with_capacity(nf);
        for c in seg[6..6 + 3 * nf].as_chunks::<3>().0 {
            let (h, v, tq) = ((c[1] >> 4) as usize, (c[1] & 15) as usize, c[2] as usize);
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) || tq > 3 {
                return Err(Error::Invalid("bad component parameters"));
            }
            params.push((c[0], h, v, tq));
        }
        // A single-component image is never interleaved; its sampling factors are moot.
        if nf == 1 {
            params[0].1 = 1;
            params[0].2 = 1;
        }
        let hmax = params.iter().map(|p| p.1).max().unwrap_or(1);
        let vmax = params.iter().map(|p| p.2).max().unwrap_or(1);
        if params.iter().any(|p| hmax % p.1 != 0 || vmax % p.2 != 0) {
            return Err(Error::Unsupported("fractional sampling factors"));
        }

        let min_size = 8 / scale_denom;
        let mcus_x = width.div_ceil(8 * hmax);
        let mcus_y = height.div_ceil(8 * vmax);
        let progressive = marker == 0xC2;
        let mut comps = Vec::with_capacity(nf);
        for (id, h, v, tq) in params {
            // Like libjpeg-turbo, scale subsampled components up with a larger IDCT
            // rather than by upsampling when decoding at reduced size.
            let mut bs = min_size;
            while bs < 8
                && (hmax * min_size).is_multiple_of(h * bs * 2)
                && (vmax * min_size).is_multiple_of(v * bs * 2)
            {
                bs *= 2;
            }
            let bw = (width * h).div_ceil(hmax).div_ceil(8);
            let bh = (height * v).div_ceil(vmax).div_ceil(8);
            let plane = alloc(bw * bs * bh * bs, 128u8)?;
            let coef_stride = if bs == 1 { 1 } else { 64 };
            let coefs = if progressive {
                alloc(bw * bh * coef_stride, 0i16)?
            } else {
                Vec::new()
            };
            comps.push(Component {
                id,
                h,
                v,
                tq,
                bw,
                bh,
                bs,
                dw: (width * h * bs).div_ceil(hmax * 8),
                dh: (height * v * bs).div_ceil(vmax * 8),
                plane,
                coefs,
                coef_stride,
                qt: None,
            });
        }
        Ok(Frame {
            progressive,
            comps,
            hmax,
            vmax,
            mcus_x,
            mcus_y,
            min_size,
            out_w: (width * min_size).div_ceil(8),
            out_h: (height * min_size).div_ceil(8),
        })
    }

    /// A coarse rendering of the coefficients already received. Use one or
    /// two samples per block, keeping the original planes and entropy state
    /// intact for the subsequent scans. No second entropy pass is necessary.
    fn preview(&self, space: ColorSpace) -> Option<Image> {
        let full = self.out_w * self.out_h * (8 / self.min_size).pow(2);
        let bs = if full > 9_000_000 { 1 } else { 2 };
        if self.min_size < bs || self.comps.iter().any(|c| c.qt.is_none()) {
            return None;
        }
        let mut comps = Vec::with_capacity(self.comps.len());
        for c in &self.comps {
            let qt = c.qt?;
            let stride = c.bw * bs;
            let mut plane = alloc(stride * c.bh * bs, 0u8).ok()?;
            for (index, coeff) in c.coefs.chunks_exact(c.coef_stride).enumerate() {
                if bs == 1 {
                    plane[index] = idct::dc_value(coeff[0], qt[0]);
                } else {
                    let offset = (index / c.bw) * 2 * stride + (index % c.bw) * 2;
                    idct::idct2(coeff.try_into().ok()?, &qt, &mut plane[offset..], stride);
                }
            }
            comps.push(Component {
                plane,
                bs,
                coefs: Vec::new(),
                dw: c.dw.div_ceil(c.bs / bs),
                dh: c.dh.div_ceil(c.bs / bs),
                ..*c
            });
        }
        let small = Frame {
            comps,
            min_size: bs,
            out_w: self.out_w.div_ceil(self.min_size / bs),
            out_h: self.out_h.div_ceil(self.min_size / bs),
            ..*self
        };
        color::assemble(&small, space).ok()
    }

    /// Progressive images: inverse DCT of every block once all scans are in.
    fn transform_all(&mut self) {
        for comp in &mut self.comps {
            let Some(qt) = comp.qt else { continue };
            let stride = comp.stride();
            let mut block = [0i16; 64]; // only the first `coef_stride` entries change
            for (i, c) in comp.coefs.chunks_exact(comp.coef_stride).enumerate() {
                block[..c.len()].copy_from_slice(c);
                let dc_only = c[1..].iter().all(|&v| v == 0);
                put_block(
                    &mut comp.plane,
                    stride,
                    comp.bs,
                    (i % comp.bw, i / comp.bw),
                    &block,
                    &qt,
                    dc_only,
                );
            }
        }
    }
}

/// A component taking part in a scan, with its Huffman table selectors.
#[derive(Clone, Copy)]
struct ScanComp {
    ci: usize,
    dc: usize,
    ac: usize,
}

/// Positions of the blocks of one MCU: (scan component, x offset, y offset).
fn mcu_layout(comps: &[Component], scan: &[ScanComp]) -> Result<Vec<(usize, usize, usize)>, Error> {
    if scan.len() == 1 {
        return Ok(vec![(0, 0, 0)]);
    }
    let mut layout = Vec::new();
    for (si, sc) in scan.iter().enumerate() {
        let c = &comps[sc.ci];
        for y in 0..c.v {
            for x in 0..c.h {
                layout.push((si, x, y));
            }
        }
    }
    if layout.len() > MAX_BLOCKS_IN_MCU {
        return Err(Error::Invalid("too many blocks in an MCU"));
    }
    Ok(layout)
}

/// MCU grid of a scan: interleaved scans use the frame's MCUs, single-component
/// scans one block per MCU.
fn mcu_grid(frame: &Frame, scan: &[ScanComp]) -> (usize, usize) {
    if scan.len() == 1 {
        let c = &frame.comps[scan[0].ci];
        (c.bw, c.bh)
    } else {
        (frame.mcus_x, frame.mcus_y)
    }
}

/// Block coordinates of block `(x, y)` of MCU `(mx, my)` within a component.
#[inline]
fn block_pos(
    single: bool,
    comp: &Component,
    (mx, my): (usize, usize),
    (x, y): (usize, usize),
) -> (usize, usize) {
    if single {
        (mx, my)
    } else {
        (mx * comp.h + x, my * comp.v + y)
    }
}

/// What `for_each_mcu` asks a scan decoder to do.
enum Step {
    /// A restart marker was passed: reset DC predictions and end-of-band runs.
    Reset,
    /// Decode the MCU at this position.
    Decode((usize, usize)),
    /// The MCU just decoded is intact; store it.
    Commit((usize, usize)),
    /// The MCU just decoded used data that does not exist; discard it.
    Drop,
}

/// Walks the MCUs of a scan, handling restart intervals and damaged data: an MCU that
/// needed bits beyond the available data is dropped, and decoding resumes at the next
/// restart marker if there is one.
fn for_each_mcu(
    rd: &mut BitReader,
    (mcus_x, mcus_y): (usize, usize),
    restart_interval: usize,
    mut step: impl FnMut(&mut BitReader, Step),
) {
    let mut skipping = false;
    for mcu in 0..mcus_x * mcus_y {
        if restart_interval > 0 && mcu > 0 && mcu % restart_interval == 0 {
            if !rd.restart() {
                return;
            }
            step(rd, Step::Reset);
            skipping = false;
        }
        if skipping {
            continue;
        }
        let pos = (mcu % mcus_x, mcu / mcus_x);
        step(rd, Step::Decode(pos));
        if rd.overrun() {
            step(rd, Step::Drop);
            // The rest of this interval's data is lost (or the file ends here).
            if restart_interval > 0 && rd.at_restart_marker() {
                skipping = true;
                continue;
            }
            return;
        }
        step(rd, Step::Commit(pos));
    }
}

type Tables = [Option<Box<HuffTable>>; 4];

fn decode_sequential(
    rd: &mut BitReader,
    frame: &mut Frame,
    scan: &[ScanComp],
    (dc, ac): (&Tables, &Tables),
    restart_interval: usize,
) -> Result<(), Error> {
    /// Everything needed to decode and store one block position of the MCU.
    struct Slot<'t> {
        /// Index into the scan's components (and `preds`).
        si: usize,
        dx: usize,
        dy: usize,
        dc: &'t HuffTable,
        ac: &'t HuffTable,
        /// Decoding at 1/8 scale: only the DC coefficient is needed.
        dc_only: bool,
    }
    let layout = mcu_layout(&frame.comps, scan)?;
    let (mcus_x, mcus_y) = mcu_grid(frame, scan);
    let single = scan.len() == 1;
    let slots: Vec<Slot> = layout
        .iter()
        .map(|&(si, dx, dy)| Slot {
            si,
            dx,
            dy,
            dc: dc[scan[si].dc].as_deref().unwrap(),
            ac: ac[scan[si].ac].as_deref().unwrap(),
            dc_only: frame.comps[scan[si].ci].bs == 1,
        })
        .collect();
    let qts: Vec<[u16; 64]> = scan
        .iter()
        .map(|s| frame.comps[s.ci].qt.unwrap_or([1; 64]))
        .collect();

    // Disjoint mutable access to the scan's components, in scan order.
    let mut by_scan: Vec<Option<&mut Component>> = scan.iter().map(|_| None).collect();
    for (i, c) in frame.comps.iter_mut().enumerate() {
        if let Some(pos) = scan.iter().position(|s| s.ci == i) {
            by_scan[pos] = Some(c);
        }
    }
    let mut comps: Vec<&mut Component> = by_scan
        .into_iter()
        .collect::<Option<_>>()
        .ok_or(Error::Invalid("component repeated in a scan"))?;

    let mut preds = [0i32; 4];
    let mut blocks = [[0i16; 64]; MAX_BLOCKS_IN_MCU];
    let mut lasts = [0u8; MAX_BLOCKS_IN_MCU];
    for_each_mcu(
        rd,
        (mcus_x, mcus_y),
        restart_interval,
        |rd, step| match step {
            Step::Reset => preds = [0; 4],
            Step::Decode(_) => {
                for ((slot, blk), last) in slots.iter().zip(&mut blocks).zip(&mut lasts) {
                    let pred = &mut preds[slot.si];
                    if slot.dc_only {
                        blk[0] = entropy::decode_block_dc(rd, slot.dc, slot.ac, pred);
                        *last = 0;
                    } else {
                        *last = entropy::decode_block(rd, slot.dc, slot.ac, pred, blk);
                    }
                }
            }
            Step::Commit(mcu) => {
                for ((slot, blk), &last) in slots.iter().zip(&mut blocks).zip(&lasts) {
                    let comp = &mut *comps[slot.si];
                    let (bx, by) = block_pos(single, comp, mcu, (slot.dx, slot.dy));
                    // Blocks in the padding of partial MCUs are decoded but never shown.
                    if bx < comp.bw && by < comp.bh {
                        let stride = comp.stride();
                        put_block(
                            &mut comp.plane,
                            stride,
                            comp.bs,
                            (bx, by),
                            blk,
                            &qts[slot.si],
                            last == 0,
                        );
                    }
                    clear_block(blk, last);
                }
            }
            Step::Drop => {
                for (blk, &last) in blocks.iter_mut().zip(&lasts) {
                    clear_block(blk, last);
                }
            }
        },
    );
    Ok(())
}

/// Zeroes the coefficients a block decode may have written (up to zigzag index `last`).
#[inline]
fn clear_block(blk: &mut [i16; 64], last: u8) {
    if last < 16 {
        for &z in &ZIGZAG[..=last as usize] {
            blk[z as usize] = 0;
        }
    } else {
        *blk = [0; 64];
    }
}

/// Progressive scan parameters: spectral band and successive approximation bits.
struct Progression {
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
}

fn decode_progressive(
    rd: &mut BitReader,
    frame: &mut Frame,
    scan: &[ScanComp],
    (dc, ac): (&Tables, &Tables),
    restart_interval: usize,
    p: &Progression,
) -> Result<(), Error> {
    let grid = mcu_grid(frame, scan);
    let single = scan.len() == 1;
    let comps = &mut frame.comps;

    if p.ss == 0 {
        // DC scan, possibly interleaved.
        let layout = mcu_layout(comps, scan)?;
        let tables: Vec<&HuffTable> = scan.iter().map(|s| dc[s.dc].as_deref().unwrap()).collect();
        let mut preds = [0i32; 4];
        let mut dummy = 0i16;
        for_each_mcu(rd, grid, restart_interval, |rd, step| match step {
            Step::Reset => preds = [0; 4],
            Step::Decode(mcu) => {
                for &(si, x, y) in &layout {
                    let comp = &mut comps[scan[si].ci];
                    let (bx, by) = block_pos(single, comp, mcu, (x, y));
                    let coef = if bx < comp.bw && by < comp.bh {
                        &mut comp.coefs[(by * comp.bw + bx) * comp.coef_stride]
                    } else {
                        &mut dummy
                    };
                    if p.ah == 0 {
                        entropy::dc_first(rd, tables[si], &mut preds[si], coef, p.al);
                    } else {
                        entropy::dc_refine(rd, coef, p.al);
                    }
                }
            }
            // Coefficients are refined in place; a damaged MCU just stays less refined.
            Step::Commit(_) | Step::Drop => {}
        });
    } else {
        // AC scans always cover a single component, one block per MCU.
        let table = ac[scan[0].ac].as_deref().unwrap();
        let comp = &mut comps[scan[0].ci];
        let mut eobrun = 0u32;
        for_each_mcu(rd, grid, restart_interval, |rd, step| match step {
            Step::Reset => eobrun = 0,
            Step::Decode((bx, by)) => {
                let at = (by * comp.bw + bx) * 64;
                let coef: &mut [i16; 64] = (&mut comp.coefs[at..at + 64]).try_into().unwrap();
                if p.ah == 0 {
                    entropy::ac_first(rd, table, coef, (p.ss, p.se), p.al, &mut eobrun);
                } else {
                    entropy::ac_refine(rd, table, coef, (p.ss, p.se), p.al, &mut eobrun);
                }
            }
            Step::Commit(_) | Step::Drop => {}
        });
    }
    Ok(())
}

/// Iterates over the header segments of a JPEG, stopping at the first scan.
struct Segments<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Segments<'a> {
    fn new(data: &'a [u8]) -> Result<Self, Error> {
        if data.len() < 2 || data[0] != 0xFF || data[1] != 0xD8 {
            return Err(
                if data.len() < 2 && data.first().is_none_or(|&b| b == 0xFF) {
                    Error::Truncated
                } else {
                    Error::Invalid("not a JPEG file")
                },
            );
        }
        Ok(Segments { data, pos: 2 })
    }

    /// The next marker, skipping fill bytes and any garbage before it.
    fn next_marker(&mut self) -> Option<u8> {
        let (p, m) = find_marker(self.data, self.pos)?;
        self.pos = p + 2;
        Some(m)
    }

    /// The payload of the segment that starts at the current position.
    fn segment(&mut self) -> Result<&'a [u8], Error> {
        let d = self.data;
        if self.pos + 2 > d.len() {
            return Err(Error::Truncated);
        }
        let len = u16::from_be_bytes([d[self.pos], d[self.pos + 1]]) as usize;
        if len < 2 {
            return Err(Error::Invalid("bad segment length"));
        }
        let end = self.pos + len;
        if end > d.len() {
            return Err(Error::Truncated);
        }
        let seg = &d[self.pos + 2..end];
        self.pos = end;
        Ok(seg)
    }
}

/// Markers without a length field.
fn is_standalone(m: u8) -> bool {
    matches!(m, 0x01 | 0xD0..=0xD9)
}

fn is_sof(m: u8) -> bool {
    matches!(m, 0xC0..=0xCF) && !matches!(m, 0xC4 | 0xC8 | 0xCC)
}

/// The TIFF payload of an "Exif\0\0" APP1 segment.
fn exif_payload(seg: &[u8]) -> Option<&[u8]> {
    seg.strip_prefix(b"Exif\0\0")
}

pub(crate) fn read_info(data: &[u8]) -> Result<Info, Error> {
    let mut s = Segments::new(data)?;
    let mut orientation = 1;
    let mut found = None;
    while let Some(m) = s.next_marker() {
        if matches!(m, 0xD9 | 0xDA) {
            break;
        }
        if is_standalone(m) {
            continue;
        }
        let seg = match s.segment() {
            Ok(seg) => seg,
            Err(e) if found.is_none() => return Err(e),
            Err(_) => break,
        };
        if is_sof(m) && found.is_none() {
            if seg.len() < 6 {
                return Err(Error::Truncated);
            }
            let height = u16::from_be_bytes([seg[1], seg[2]]);
            let width = u16::from_be_bytes([seg[3], seg[4]]);
            if height == 0 {
                return Err(Error::Unsupported("height defined by a DNL marker"));
            }
            if width == 0 {
                return Err(Error::Invalid("zero width"));
            }
            found = Some((
                width,
                height,
                seg[5],
                matches!(m, 0xC2 | 0xC6 | 0xCA | 0xCE),
            ));
        } else if m == 0xE1
            && orientation == 1
            && let Some(o) = exif_payload(seg).and_then(exif::orientation)
        {
            orientation = o;
        }
    }
    let (width, height, components, progressive) = found.ok_or(Error::Truncated)?;
    Ok(Info {
        width: width as u32,
        height: height as u32,
        components,
        progressive,
        orientation,
    })
}

/// The TIFF payload of the first EXIF APP1 segment before the first scan.
pub(crate) fn find_exif(data: &[u8]) -> Option<&[u8]> {
    let mut s = Segments::new(data).ok()?;
    while let Some(m) = s.next_marker() {
        if matches!(m, 0xD9 | 0xDA) {
            return None;
        }
        if is_standalone(m) {
            continue;
        }
        let seg = s.segment().ok()?;
        if m == 0xE1
            && let Some(tiff) = exif_payload(seg)
        {
            return Some(tiff);
        }
    }
    None
}

/// Full decoder state while walking the file.
struct Decoder<'a> {
    seg: Segments<'a>,
    scale_denom: usize,
    qt: [Option<[u16; 64]>; 4],
    dc: Tables,
    ac: Tables,
    restart_interval: usize,
    frame: Option<Frame>,
    jfif: bool,
    adobe_transform: Option<u8>,
    orientation: u8,
    /// Number of scans whose entropy-coded data we started decoding.
    scans: usize,
}

/// Decodes a whole JPEG; returns the image (before orientation) and the EXIF orientation.
pub(crate) fn decode(
    data: &[u8],
    scale_denom: usize,
    mut preview: Option<&mut dyn FnMut(Image)>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(Image, u8), Error> {
    let mut d = Decoder {
        seg: Segments::new(data)?,
        scale_denom,
        qt: [None; 4],
        dc: [None, None, None, None],
        ac: [None, None, None, None],
        restart_interval: 0,
        frame: None,
        jfif: false,
        adobe_transform: None,
        orientation: 1,
        scans: 0,
    };
    while let Some(m) = d.seg.next_marker() {
        if m == 0xDA && cancelled() {
            return Err(Error::Cancelled);
        }
        // After the low-frequency luminance scan most photos already have
        // a recognizable quarter-size image. Keep unusual scan orders safe.
        if m == 0xDA
            && d.scans >= 2
            && preview.is_some()
            && let Some(frame) = &d.frame
            && frame.progressive
            && let Some(image) = frame.preview(d.color_space())
            && let Some(send) = preview.take()
        {
            send(crate::orient::apply(image, d.orientation));
        }
        match d.marker(m) {
            Ok(true) => {}
            Ok(false) => break,
            // Damage after some image data was decoded: show what we have.
            Err(_) if d.scans > 0 => break,
            Err(e) => return Err(e),
        }
    }
    if cancelled() {
        return Err(Error::Cancelled);
    }
    let cs = d.color_space();
    let mut frame = d.frame.ok_or(Error::Truncated)?;
    if d.scans == 0 {
        return Err(Error::Truncated);
    }
    if frame.progressive {
        frame.transform_all();
    }
    Ok((color::assemble(&frame, cs)?, d.orientation))
}

impl Decoder<'_> {
    /// Handles one marker; returns false at the end of the image.
    fn marker(&mut self, m: u8) -> Result<bool, Error> {
        match m {
            0xD9 => return Ok(false),
            _ if is_standalone(m) => {}
            0xC0..=0xC2 => {
                let seg = self.seg.segment()?;
                if self.frame.is_some() {
                    return Err(Error::Invalid("more than one frame"));
                }
                self.frame = Some(Frame::new(m, seg, self.scale_denom)?);
            }
            0xC3 | 0xC5..=0xC7 => return Err(Error::Unsupported("lossless or hierarchical JPEG")),
            0xC9..=0xCB | 0xCD..=0xCF => return Err(Error::Unsupported("arithmetic coding")),
            0xC4 => {
                let seg = self.seg.segment()?;
                self.define_huffman_tables(seg)?;
            }
            0xDB => {
                let seg = self.seg.segment()?;
                self.define_quant_tables(seg)?;
            }
            0xDD => {
                let seg = self.seg.segment()?;
                if seg.len() < 2 {
                    return Err(Error::Truncated);
                }
                self.restart_interval = u16::from_be_bytes([seg[0], seg[1]]) as usize;
            }
            0xDA => {
                let seg = self.seg.segment()?;
                self.scan(seg)?;
            }
            0xE0 => {
                let seg = self.seg.segment()?;
                self.jfif |= seg.starts_with(b"JFIF\0");
            }
            0xE1 => {
                let seg = self.seg.segment()?;
                if self.orientation == 1
                    && let Some(o) = exif_payload(seg).and_then(exif::orientation)
                {
                    self.orientation = o;
                }
            }
            0xEE => {
                let seg = self.seg.segment()?;
                if seg.len() >= 12 && seg.starts_with(b"Adobe") {
                    self.adobe_transform = Some(seg[11]);
                }
            }
            // APPn, COM, DAC, DNL, DHP, EXP and reserved markers: skip.
            _ => {
                self.seg.segment()?;
            }
        }
        Ok(true)
    }

    fn define_huffman_tables(&mut self, mut s: &[u8]) -> Result<(), Error> {
        while !s.is_empty() {
            if s.len() < 17 {
                return Err(Error::Truncated);
            }
            let (class, id) = (s[0] >> 4, (s[0] & 15) as usize);
            if class > 1 || id > 3 {
                return Err(Error::Invalid("bad Huffman table id"));
            }
            let counts: [u8; 16] = s[1..17].try_into().unwrap();
            let total: usize = counts.iter().map(|&c| c as usize).sum();
            if s.len() < 17 + total {
                return Err(Error::Truncated);
            }
            let class = if class == 0 { Class::Dc } else { Class::Ac };
            let table = HuffTable::new(class, &counts, &s[17..17 + total])?;
            if class == Class::Dc {
                self.dc[id] = Some(table);
            } else {
                self.ac[id] = Some(table);
            }
            s = &s[17 + total..];
        }
        Ok(())
    }

    fn define_quant_tables(&mut self, mut s: &[u8]) -> Result<(), Error> {
        while !s.is_empty() {
            let (precision, id) = (s[0] >> 4, (s[0] & 15) as usize);
            if precision > 1 || id > 3 {
                return Err(Error::Invalid("bad quantization table"));
            }
            let n = if precision == 0 { 64 } else { 128 };
            if s.len() < 1 + n {
                return Err(Error::Truncated);
            }
            let mut t = [0u16; 64];
            for (k, &z) in ZIGZAG.iter().enumerate() {
                t[z as usize] = if precision == 0 {
                    s[1 + k] as u16
                } else {
                    u16::from_be_bytes([s[1 + 2 * k], s[2 + 2 * k]])
                };
            }
            self.qt[id] = Some(t);
            s = &s[1 + n..];
        }
        Ok(())
    }

    /// Parses a scan header and decodes the scan's entropy-coded data.
    fn scan(&mut self, hdr: &[u8]) -> Result<(), Error> {
        let frame = self
            .frame
            .as_mut()
            .ok_or(Error::Invalid("scan before frame header"))?;
        let ns = *hdr.first().ok_or(Error::Truncated)? as usize;
        if !(1..=4).contains(&ns) || hdr.len() < 4 + 2 * ns {
            return Err(Error::Invalid("bad scan header"));
        }
        let mut scan = Vec::with_capacity(ns);
        for c in hdr[1..1 + 2 * ns].as_chunks::<2>().0 {
            let ci = frame
                .comps
                .iter()
                .position(|comp| comp.id == c[0])
                .ok_or(Error::Invalid("scan of an unknown component"))?;
            scan.push(ScanComp {
                ci,
                dc: (c[1] >> 4) as usize & 3,
                ac: (c[1] & 3) as usize,
            });
        }
        let tail = &hdr[1 + 2 * ns..];
        let p = Progression {
            ss: tail[0] as usize,
            se: tail[1] as usize,
            ah: (tail[2] >> 4) as u32,
            al: (tail[2] & 15) as u32,
        };

        let data = self.seg.data;
        let start = self.seg.pos;
        if frame.progressive {
            let valid = p.se <= 63
                && p.ss <= p.se
                && (p.ss == 0) == (p.se == 0)
                && (p.ss == 0 || ns == 1)
                && p.al <= 13
                && p.ah <= 13;
            if !valid {
                // Skip a scan we cannot interpret but keep the rest of the image.
                self.seg.pos = skip_entropy_data(data, start);
                return Ok(());
            }
        }

        // Missing tables: assume the standard ones (Motion-JPEG frames omit them).
        for s in &scan {
            self.dc[s.dc].get_or_insert_with(|| HuffTable::standard(false, s.dc));
            self.ac[s.ac].get_or_insert_with(|| HuffTable::standard(true, s.ac));
        }
        // Quantization tables are latched when a component's data first arrives.
        for s in &scan {
            let comp = &mut frame.comps[s.ci];
            if !frame.progressive || comp.qt.is_none() {
                comp.qt =
                    Some(self.qt[comp.tq].ok_or(Error::Invalid("missing quantization table"))?);
            }
        }

        self.scans += 1;
        // At 1/8 scale a component only needs its DC coefficients, so its AC scans can
        // be skipped without decoding them, which is most of a progressive file.
        if frame.progressive && p.ss > 0 && frame.comps[scan[0].ci].bs == 1 {
            self.seg.pos = skip_entropy_data(data, start);
            return Ok(());
        }
        let mut rd = BitReader::new(data, start);
        let tables = (&self.dc, &self.ac);
        if frame.progressive {
            decode_progressive(&mut rd, frame, &scan, tables, self.restart_interval, &p)?;
        } else {
            decode_sequential(&mut rd, frame, &scan, tables, self.restart_interval)?;
        }
        self.seg.pos = rd.finish();
        Ok(())
    }

    fn color_space(&self) -> ColorSpace {
        let Some(frame) = &self.frame else {
            return ColorSpace::Gray;
        };
        match frame.comps.len() {
            1 => ColorSpace::Gray,
            3 => {
                if self.jfif {
                    ColorSpace::YCbCr
                } else if let Some(t) = self.adobe_transform {
                    if t == 0 {
                        ColorSpace::Rgb
                    } else {
                        ColorSpace::YCbCr
                    }
                } else {
                    let ids: Vec<u8> = frame.comps.iter().map(|c| c.id).collect();
                    if ids == *b"RGB" {
                        ColorSpace::Rgb
                    } else {
                        ColorSpace::YCbCr
                    }
                }
            }
            _ => match self.adobe_transform {
                Some(0) | None => ColorSpace::Cmyk,
                Some(_) => ColorSpace::Ycck,
            },
        }
    }
}

/// Skips the entropy-coded data of a scan, including its restart markers.
fn skip_entropy_data(data: &[u8], mut pos: usize) -> usize {
    while let Some((p, m)) = find_marker(data, pos) {
        if !(0xD0..=0xD7).contains(&m) {
            return p;
        }
        pos = p + 2;
    }
    data.len()
}
