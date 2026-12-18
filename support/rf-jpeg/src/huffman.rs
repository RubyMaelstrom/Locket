//! Huffman tables and the bit reader for entropy-coded segments.

use crate::Error;

/// Codes up to this many bits are decoded with a single table lookup.
pub(crate) const FAST_BITS: u32 = 9;
const FAST_SIZE: usize = 1 << FAST_BITS;

/// Whether a table codes DC differences or AC run/size symbols.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Dc,
    Ac,
}

/// `Fast` entry flag: the symbol is an AC end-of-block.
pub(crate) const FAST_EOB: i32 = 1 << 8;

/// A decoding table built from a DHT segment.
pub(crate) struct HuffTable {
    /// `(code length << 8) | symbol` for codes of at most `FAST_BITS` bits, indexed by
    /// the next `FAST_BITS` bits of input; 0 where the code is longer.
    lookup: [u16; FAST_SIZE],
    /// Whole symbols resolved by one lookup: when a code and its magnitude bits fit in
    /// `FAST_BITS`, `(value << 16) | flags | (run << 4) | total_length`, where `value`
    /// is the sign-extended coefficient (DC: difference) and `flags` may be
    /// `FAST_EOB`; 0 when the input needs the slower path.
    pub(crate) fast: [i32; FAST_SIZE],
    /// Largest code of each length (index = length), -1 if there is none.
    maxcode: [i32; 17],
    /// Added to a code of each length to get the index of its symbol in `values`.
    valoffset: [i32; 17],
    values: [u8; 256],
}

impl HuffTable {
    /// Builds a table from the per-length code counts and the symbols in code order.
    pub(crate) fn new(class: Class, counts: &[u8; 16], symbols: &[u8]) -> Result<Box<Self>, Error> {
        let total: usize = counts.iter().map(|&c| c as usize).sum();
        if total > 256 || symbols.len() < total {
            return Err(Error::Invalid("bad Huffman table"));
        }
        let mut t = Box::new(HuffTable {
            lookup: [0; FAST_SIZE],
            fast: [0; FAST_SIZE],
            maxcode: [-1; 17],
            valoffset: [0; 17],
            values: [0; 256],
        });
        t.values[..total].copy_from_slice(&symbols[..total]);

        // Canonical code assignment (JPEG Annex C): codes of each length are
        // consecutive, and the next length continues from the doubled next code.
        let mut code: u32 = 0;
        let mut k = 0usize;
        for len in 1..=16usize {
            let count = counts[len - 1] as usize;
            t.valoffset[len] = k as i32 - code as i32;
            for _ in 0..count {
                if code >= 1 << len {
                    return Err(Error::Invalid("bad Huffman table"));
                }
                if len <= FAST_BITS as usize {
                    let shift = FAST_BITS as usize - len;
                    let base = (code as usize) << shift;
                    let entry = ((len as u16) << 8) | t.values[k] as u16;
                    t.lookup[base..base + (1 << shift)].fill(entry);
                }
                code += 1;
                k += 1;
            }
            if count > 0 {
                t.maxcode[len] = code as i32 - 1;
            }
            code <<= 1;
        }
        t.build_fast(class);
        Ok(t)
    }

    /// The default tables of JPEG Annex K.3, used when a file omits its DHT segments
    /// (common in Motion-JPEG frames). Even indices get the luminance tables.
    pub(crate) fn standard(ac: bool, index: usize) -> Box<Self> {
        let luma = index.is_multiple_of(2);
        let (counts, symbols): (&[u8; 16], &[u8]) = match (ac, luma) {
            (false, true) => (&STD_DC_LUMA_COUNTS, &STD_DC_SYMBOLS),
            (false, false) => (&STD_DC_CHROMA_COUNTS, &STD_DC_SYMBOLS),
            (true, true) => (&STD_AC_LUMA_COUNTS, &STD_AC_LUMA_SYMBOLS),
            (true, false) => (&STD_AC_CHROMA_COUNTS, &STD_AC_CHROMA_SYMBOLS),
        };
        let class = if ac { Class::Ac } else { Class::Dc };
        HuffTable::new(class, counts, symbols).expect("standard Huffman tables are valid")
    }

    fn build_fast(&mut self, class: Class) {
        for i in 0..FAST_SIZE {
            let e = self.lookup[i];
            if e == 0 {
                continue;
            }
            let len = (e >> 8) as u32;
            let sym = (e & 0xFF) as u32;
            let (run, size) = match class {
                Class::Dc => (0, sym),
                Class::Ac => (sym >> 4, sym & 15),
            };
            if class == Class::Ac && size == 0 {
                self.fast[i] = match run {
                    0 => FAST_EOB | len as i32,
                    // Sixteen zeros: run 15 followed by a zero "coefficient".
                    15 => (15 << 4) | len as i32,
                    _ => 0, // EOB runs only occur in progressive scans
                };
                continue;
            }
            if size > 15 || len + size > FAST_BITS {
                continue;
            }
            let value = if size == 0 {
                0
            } else {
                extend(
                    ((i as u32 >> (FAST_BITS - len - size)) & ((1 << size) - 1)) as i32,
                    size,
                )
            };
            self.fast[i] = (value << 16) | ((run as i32) << 4) | (len + size) as i32;
        }
    }
}

/// Converts `size` raw magnitude bits into a signed coefficient (JPEG F.2.2.1 EXTEND).
#[inline(always)]
pub(crate) fn extend(v: i32, size: u32) -> i32 {
    if v < 1 << (size - 1) {
        v - (1 << size) + 1
    } else {
        v
    }
}

/// Why the reader stopped taking bytes from the input.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    None,
    /// A marker; `pos` points at its 0xFF.
    Marker(u8),
    Eof,
}

/// Reads bits from an entropy-coded segment, undoing 0xFF00 byte stuffing.
///
/// When the segment ends (at a marker or the end of the data) the reader keeps
/// supplying zero bits, like libjpeg, and remembers how many it invented so that
/// decoders can tell when they have consumed data that does not exist.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    /// Pending bits, left-aligned.
    buf: u64,
    nbits: u32,
    /// How many of the pending bits (the lowest ones) are padding, not data.
    pad_bits: u32,
    stop: Stop,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8], pos: usize) -> Self {
        BitReader {
            data,
            pos,
            buf: 0,
            nbits: 0,
            pad_bits: 0,
            stop: Stop::None,
        }
    }

    /// Tops the buffer up to at least 57 bits.
    #[inline(always)]
    fn refill(&mut self) {
        while self.nbits <= 56 {
            if self.stop == Stop::None {
                // Fast path: take as many bytes as fit when the next eight hold no 0xFF.
                if let Some(chunk) = self.data.get(self.pos..self.pos + 8) {
                    let w = u64::from_be_bytes(chunk.try_into().unwrap());
                    let inv = !w;
                    let has_ff =
                        inv.wrapping_sub(0x0101_0101_0101_0101) & w & 0x8080_8080_8080_8080;
                    if has_ff == 0 {
                        let k = (64 - self.nbits) / 8;
                        self.buf |= (w >> (64 - 8 * k)) << (64 - self.nbits - 8 * k);
                        self.nbits += 8 * k;
                        self.pos += k as usize;
                        continue;
                    }
                }
            }
            let b = self.next_byte();
            self.buf |= (b as u64) << (56 - self.nbits);
            self.nbits += 8;
        }
    }

    fn next_byte(&mut self) -> u8 {
        if self.stop != Stop::None {
            self.pad_bits += 8;
            return 0;
        }
        let d = self.data;
        let Some(&b) = d.get(self.pos) else {
            self.stop = Stop::Eof;
            self.pad_bits += 8;
            return 0;
        };
        if b != 0xFF {
            self.pos += 1;
            return b;
        }
        // 0xFF is either stuffing (followed by 0x00) or the start of a marker,
        // possibly after extra 0xFF fill bytes.
        let mut p = self.pos + 1;
        while p < d.len() && d[p] == 0xFF {
            p += 1;
        }
        match d.get(p) {
            Some(0) => {
                self.pos = p + 1;
                0xFF
            }
            Some(&m) => {
                self.pos = p - 1;
                self.stop = Stop::Marker(m);
                self.pad_bits += 8;
                0
            }
            None => {
                self.pos = d.len();
                self.stop = Stop::Eof;
                self.pad_bits += 8;
                0
            }
        }
    }

    /// Makes at least `n` bits available.
    #[inline(always)]
    pub(crate) fn ensure(&mut self, n: u32) {
        if self.nbits < n {
            self.refill();
        }
    }

    /// The next `n` (1..=32) bits, without consuming them. Requires `ensure(n)`.
    #[inline(always)]
    pub(crate) fn peek(&self, n: u32) -> u32 {
        (self.buf >> (64 - n)) as u32
    }

    /// Requires `ensure(n)`.
    #[inline(always)]
    pub(crate) fn consume(&mut self, n: u32) {
        self.buf <<= n;
        self.nbits -= n;
    }

    /// Reads `n` (1..=16) bits.
    #[inline(always)]
    pub(crate) fn bits(&mut self, n: u32) -> u32 {
        self.ensure(n);
        let v = self.peek(n);
        self.consume(n);
        v
    }

    #[inline(always)]
    pub(crate) fn bit(&mut self) -> bool {
        self.ensure(1);
        let b = self.buf >> 63;
        self.consume(1);
        b != 0
    }

    /// Decodes one Huffman symbol. Requires `ensure(16)`.
    #[inline(always)]
    pub(crate) fn decode(&mut self, t: &HuffTable) -> u8 {
        let e = t.lookup[self.peek(FAST_BITS) as usize];
        if e != 0 {
            self.consume((e >> 8) as u32);
            return e as u8;
        }
        self.decode_slow(t)
    }

    #[cold]
    fn decode_slow(&mut self, t: &HuffTable) -> u8 {
        let code = self.peek(16) as i32;
        for len in FAST_BITS + 1..=16 {
            let c = code >> (16 - len);
            if c <= t.maxcode[len as usize] {
                self.consume(len);
                let idx = c + t.valoffset[len as usize];
                return t.values.get(idx as usize).copied().unwrap_or(0);
            }
        }
        // Not a valid code: the data is corrupt. Skip it and return the harmless
        // symbol 0 (zero DC difference / end of block), as libjpeg does.
        self.consume(16);
        0
    }

    /// Reads `size` (1..=16) magnitude bits and sign-extends them. Requires `ensure(size)`.
    #[inline(always)]
    pub(crate) fn receive_extend(&mut self, size: u32) -> i32 {
        let v = self.peek(size) as i32;
        self.consume(size);
        extend(v, size)
    }

    /// True once the decoder has consumed bits beyond the end of the segment's data.
    #[inline(always)]
    pub(crate) fn overrun(&self) -> bool {
        self.nbits < self.pad_bits
    }

    /// True if the segment ended at a restart marker.
    pub(crate) fn at_restart_marker(&self) -> bool {
        matches!(self.stop, Stop::Marker(0xD0..=0xD7))
    }

    /// Handles a restart interval boundary: drops buffered bits, skips anything up to
    /// the next marker and consumes it if it is RSTn. Returns false if the next marker
    /// is not a restart marker (or the data ended), i.e. the scan is over.
    pub(crate) fn restart(&mut self) -> bool {
        self.buf = 0;
        self.nbits = 0;
        self.pad_bits = 0;
        let marker = match self.stop {
            Stop::Eof => return false,
            Stop::Marker(m) => m,
            Stop::None => match find_marker(self.data, self.pos) {
                Some((p, m)) => {
                    self.pos = p;
                    m
                }
                None => {
                    self.pos = self.data.len();
                    self.stop = Stop::Eof;
                    return false;
                }
            },
        };
        if (0xD0..=0xD7).contains(&marker) {
            self.pos += 2;
            self.stop = Stop::None;
            true
        } else {
            self.stop = Stop::Marker(marker);
            false
        }
    }

    /// Where marker parsing should resume after the scan: the next marker, or the end.
    pub(crate) fn finish(&self) -> usize {
        match self.stop {
            Stop::Marker(_) => self.pos,
            Stop::Eof => self.data.len(),
            Stop::None => find_marker(self.data, self.pos).map_or(self.data.len(), |(p, _)| p),
        }
    }
}

/// Finds the next marker at or after `from`, skipping stuffed bytes and fill bytes.
/// Returns the position of its (last) 0xFF and the marker code.
pub(crate) fn find_marker(d: &[u8], from: usize) -> Option<(usize, u8)> {
    let mut p = from;
    while p < d.len() {
        p += d[p..].iter().position(|&b| b == 0xFF)?;
        let mut q = p + 1;
        while q < d.len() && d[q] == 0xFF {
            q += 1;
        }
        match d.get(q) {
            None => return None,
            Some(0) => p = q + 1,
            Some(&m) => return Some((q - 1, m)),
        }
    }
    None
}

const STD_DC_LUMA_COUNTS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const STD_DC_CHROMA_COUNTS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const STD_DC_SYMBOLS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const STD_AC_LUMA_COUNTS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const STD_AC_LUMA_SYMBOLS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

const STD_AC_CHROMA_COUNTS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const STD_AC_CHROMA_SYMBOLS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_tables_decode_known_codes() {
        // In the standard luminance DC table, "00" is category 0 and "010" is category 1.
        let dc = HuffTable::standard(false, 0);
        let data = [0b0001_0000u8, 0x00];
        let mut rd = BitReader::new(&data, 0);
        rd.ensure(16);
        assert_eq!(rd.decode(&dc), 0);
        assert_eq!(rd.decode(&dc), 1);
        // In the standard luminance AC table "1010" is EOB, "11111001" is 0x22 and the
        // 16-bit "1111111110000010" is 0x09 (exercising the slow path).
        let ac = HuffTable::standard(true, 0);
        let data = [0b1010_1111, 0b1001_1111, 0b1111_1000, 0b0010_0000];
        let mut rd = BitReader::new(&data, 0);
        rd.ensure(32);
        assert_eq!(rd.decode(&ac), 0x00);
        assert_eq!(rd.decode(&ac), 0x22);
        assert_eq!(rd.decode(&ac), 0x09);
    }

    #[test]
    fn stuffing_and_markers() {
        // 0xFF00 decodes as 0xFF; the marker stops input and is reported.
        let data = [0xAB, 0xFF, 0x00, 0xCD, 0xFF, 0xD3, 0x12];
        let mut rd = BitReader::new(&data, 0);
        assert_eq!(rd.bits(8), 0xAB);
        assert_eq!(rd.bits(8), 0xFF);
        assert_eq!(rd.bits(8), 0xCD);
        assert!(!rd.overrun());
        assert_eq!(rd.bits(8), 0);
        assert!(rd.overrun());
        assert!(rd.at_restart_marker());
        assert!(rd.restart());
        assert_eq!(rd.bits(8), 0x12);
    }

    #[test]
    fn rejects_oversubscribed_tables() {
        let mut counts = [0u8; 16];
        counts[0] = 3; // three 1-bit codes cannot exist
        assert!(HuffTable::new(Class::Dc, &counts, &[1, 2, 3]).is_err());
    }
}
