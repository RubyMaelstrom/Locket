//! zlib and DEFLATE (RFC 1950/1951): a table-driven inflater, an LZ77 +
//! dynamic-Huffman compressor, and the CRC-32 / Adler-32 checksums.

use std::sync::OnceLock;

use crate::ImageError;

/// Output cap for the entry points without an explicit limit, so hostile
/// streams cannot exhaust memory.
const DEFAULT_LIMIT: usize = 1 << 30;

// ------------------------------------------------------------------ checksums

static CRC_TABLES: [[u32; 256]; 8] = crc_tables();

/// Slicing-by-8 tables: `t[k][b]` is the CRC of byte `b` followed by `k` zeros.
const fn crc_tables() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut i = 0;
    while i < 256 {
        let mut c = t[0][i];
        let mut s = 1;
        while s < 8 {
            c = t[0][(c & 0xFF) as usize] ^ (c >> 8);
            t[s][i] = c;
            s += 1;
        }
        i += 1;
    }
    t
}

/// CRC-32 (IEEE 802.3), as used by PNG and gzip.
pub fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

/// Continues a CRC-32: `crc32_update(crc32(a), b) == crc32(a ++ b)`.
#[allow(clippy::chunks_exact_to_as_chunks)] // the remainder is consumed after the loop
pub fn crc32_update(crc: u32, data: &[u8]) -> u32 {
    let t = &CRC_TABLES;
    let mut c = !crc;
    let mut chunks = data.chunks_exact(8);
    for ch in &mut chunks {
        let lo = u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]) ^ c;
        let hi = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]);
        c = t[7][(lo & 0xFF) as usize]
            ^ t[6][(lo >> 8 & 0xFF) as usize]
            ^ t[5][(lo >> 16 & 0xFF) as usize]
            ^ t[4][(lo >> 24) as usize]
            ^ t[3][(hi & 0xFF) as usize]
            ^ t[2][(hi >> 8 & 0xFF) as usize]
            ^ t[1][(hi >> 16 & 0xFF) as usize]
            ^ t[0][(hi >> 24) as usize];
    }
    for &b in chunks.remainder() {
        c = t[0][((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// Adler-32, the zlib stream checksum.
pub fn adler32(data: &[u8]) -> u32 {
    adler32_update(1, data)
}

/// Continues an Adler-32: `adler32_update(adler32(a), b) == adler32(a ++ b)`.
#[allow(clippy::chunks_exact_to_as_chunks)] // the remainder is consumed after the loop
pub fn adler32_update(adler: u32, data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    // Largest run that cannot overflow the u32 sums between reductions.
    const NMAX: usize = 5552;
    let (mut a, mut b) = (adler & 0xFFFF, adler >> 16);
    for block in data.chunks(NMAX) {
        let mut eights = block.chunks_exact(8);
        for c in &mut eights {
            for &x in c {
                a += u32::from(x);
                b += a;
            }
        }
        for &x in eights.remainder() {
            a += u32::from(x);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    b << 16 | a
}

// -------------------------------------------------------------------- inflate

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODELEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Every decode table resolves codes of up to this many bits in one lookup
/// into a fixed-size array (so the hot path needs no bounds checks); longer
/// codes go through a subtable.
const ROOT_BITS: u32 = 10;
const ROOT_SIZE: usize = 1 << ROOT_BITS;

// Decode-table entries pack everything a symbol needs into a u32:
//   bits 0..=3   code bits to consume (the full code length for leaves)
//   bits 4..=7   extra bits that follow (length/distance symbols)
//   bits 8..=9   kind: literal, length (or distance), end of block
//   bit 10       link to a subtable: bits 16.. hold its offset in `sub`, bits 0..=3 its index width
//   bit 11       no code maps here (incomplete code or a forbidden symbol)
//   bits 16..    payload: literal byte, base length, base distance, or symbol
const K_LIT: u32 = 0;
const K_LEN: u32 = 1 << 8;
const K_EOB: u32 = 2 << 8;
const KIND_MASK: u32 = 3 << 8;
const F_SUB: u32 = 1 << 10;
const F_BAD: u32 = 1 << 11;

/// A virtual zero byte read past the end is normal lookahead; consuming more
/// than this many means the stream is truncated.
const MAX_OVERRUN: usize = 12;

struct Table {
    root: Box<[u32; ROOT_SIZE]>,
    sub: Vec<u32>,
}

impl Table {
    /// Builds a canonical-Huffman lookup table. `leaf` maps a symbol to its
    /// entry payload (kind, extra bits, value).
    fn build(lengths: &[u8], leaf: impl Fn(usize) -> u32) -> Result<Table, ImageError> {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize & 15] += 1;
        }
        count[0] = 0;
        let mut left: i32 = 1;
        for &c in &count[1..] {
            left = (left << 1) - i32::from(c);
            if left < 0 {
                return Err(ImageError::Invalid("over-subscribed Huffman code"));
            }
        }
        let mut next = [0u32; 16];
        let mut code = 0u32;
        for len in 1..16 {
            code = (code + u32::from(count[len - 1])) << 1;
            next[len] = code;
        }
        let mut root = Box::new([F_BAD; ROOT_SIZE]);
        let mut sub = Vec::new();
        // (reversed code, length, symbol) for every used symbol.
        let mut codes = Vec::with_capacity(lengths.len());
        let mut sub_bits = [0u8; ROOT_SIZE];
        for (sym, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let c = next[len as usize];
            next[len as usize] += 1;
            let rev = (c << (32 - u32::from(len))).reverse_bits() as usize;
            if u32::from(len) > ROOT_BITS {
                let p = rev & (ROOT_SIZE - 1);
                sub_bits[p] = sub_bits[p].max(len - ROOT_BITS as u8);
            }
            codes.push((rev, len, sym));
        }
        for p in 0..ROOT_SIZE {
            if sub_bits[p] > 0 {
                let off = sub.len();
                sub.resize(off + (1 << sub_bits[p]), F_BAD);
                root[p] = F_SUB | (off as u32) << 16 | u32::from(sub_bits[p]);
            }
        }
        for (rev, len, sym) in codes {
            let e = leaf(sym) | u32::from(len);
            let len = u32::from(len);
            if len <= ROOT_BITS {
                let mut i = rev;
                while i < ROOT_SIZE {
                    root[i] = e;
                    i += 1 << len;
                }
            } else {
                let link = root[rev & (ROOT_SIZE - 1)];
                let off = (link >> 16) as usize;
                let width = link & 15;
                let mut i = rev >> ROOT_BITS;
                while i < 1 << width {
                    sub[off + i] = e;
                    i += 1 << (len - ROOT_BITS);
                }
            }
        }
        Ok(Table { root, sub })
    }

    #[inline(always)]
    fn lookup(&self, bits: u64) -> u32 {
        let e = self.root[bits as usize & (ROOT_SIZE - 1)];
        if e & F_SUB == 0 {
            return e;
        }
        self.sub[(e >> 16) as usize + ((bits >> ROOT_BITS) as usize & ((1 << (e & 15)) - 1))]
    }
}

fn litlen_leaf(sym: usize) -> u32 {
    match sym {
        0..=255 => K_LIT | (sym as u32) << 16,
        256 => K_EOB,
        257..=285 => {
            let i = sym - 257;
            K_LEN | u32::from(LEN_EXTRA[i]) << 4 | u32::from(LEN_BASE[i]) << 16
        }
        _ => F_BAD,
    }
}

fn dist_leaf(sym: usize) -> u32 {
    if sym < 30 {
        K_LEN | u32::from(DIST_EXTRA[sym]) << 4 | u32::from(DIST_BASE[sym]) << 16
    } else {
        F_BAD
    }
}

fn fixed_tables() -> &'static (Table, Table) {
    static TABLES: OnceLock<(Table, Table)> = OnceLock::new();
    TABLES.get_or_init(|| {
        let lit = Table::build(&fixed_litlen_lengths(), litlen_leaf);
        let dist = Table::build(&[5; 32], dist_leaf);
        (
            lit.expect("fixed literal code"),
            dist.expect("fixed distance code"),
        )
    })
}

fn fixed_litlen_lengths() -> [u8; 288] {
    let mut l = [8u8; 288];
    l[144..256].fill(9);
    l[256..280].fill(7);
    l
}

/// LSB-first bit reader with a 64-bit buffer. Past the end of the input it
/// feeds zero bytes (counted in `overrun`) so the hot loop never bounds-checks.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    cnt: u32,
    overrun: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            buf: 0,
            cnt: 0,
            overrun: 0,
        }
    }

    /// Ensures at least 49 bits are buffered: enough for a length code, its
    /// extra bits, a distance code and its extra bits.
    #[inline(always)]
    fn refill(&mut self) {
        if let Some(bytes) = self.data.get(self.pos..self.pos + 8) {
            let v = u64::from_le_bytes(bytes.try_into().unwrap());
            // Bits above `cnt` are either zero or exactly these upcoming bits,
            // so OR-ing whole words in is safe.
            self.buf |= v << self.cnt;
            self.pos += (63 - self.cnt as usize) >> 3;
            self.cnt |= 56;
        } else {
            self.refill_slow();
        }
    }

    #[cold]
    fn refill_slow(&mut self) {
        while self.cnt <= 48 {
            let b = match self.data.get(self.pos) {
                Some(&b) => {
                    self.pos += 1;
                    b
                }
                None => {
                    self.overrun += 1;
                    0
                }
            };
            self.buf |= u64::from(b) << self.cnt;
            self.cnt += 8;
        }
    }

    #[inline(always)]
    fn consume(&mut self, n: u32) {
        self.buf >>= n;
        self.cnt -= n;
    }

    #[inline(always)]
    fn bits(&mut self, n: u32) -> u32 {
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.consume(n);
        v
    }

    fn check(&self) -> Result<(), ImageError> {
        if self.overrun > MAX_OVERRUN {
            Err(ImageError::Truncated)
        } else {
            Ok(())
        }
    }

    /// Bits consumed so far, counting virtual bytes past the end.
    fn consumed_bits(&self) -> u64 {
        (self.pos + self.overrun) as u64 * 8 - u64::from(self.cnt)
    }
}

enum Step {
    More,
    EndOfBlock,
    Stopped,
}

struct Inflated {
    data: Vec<u8>,
    /// Input bytes used, up to the end of the final block.
    consumed: usize,
}

struct Inflater<'a> {
    bits: BitReader<'a>,
    out: Vec<u8>,
    op: usize,
    limit: usize,
    stop_at_limit: bool,
}

impl Inflater<'_> {
    /// Makes room for `n` more output bytes. Returns false when the limit
    /// forbids it in stop-at-limit mode (after growing to exactly the limit).
    fn grow(&mut self, n: usize) -> Result<bool, ImageError> {
        let need = self.op + n;
        if need > self.limit {
            if !self.stop_at_limit {
                return Err(ImageError::TooLarge);
            }
            if self.out.len() < self.limit {
                self.out.resize(self.limit, 0);
            }
            return Ok(false);
        }
        let len = need
            .max(self.out.len().saturating_mul(2))
            .max(1 << 12)
            .min(self.limit);
        self.out.resize(len, 0);
        Ok(true)
    }

    /// Decodes one Huffman block. Returns true when output stopped at the limit.
    fn block(&mut self, lit: &Table, dist: &Table) -> Result<bool, ImageError> {
        loop {
            if self.block_fast(lit, dist)? {
                return Ok(false);
            }
            // Near the end of the input or of the output buffer.
            match self.symbol_checked(lit, dist)? {
                Step::More => {}
                Step::EndOfBlock => return Ok(false),
                Step::Stopped => return Ok(true),
            }
        }
    }

    /// The hot loop: runs while at least 8 input bytes and 258 output bytes
    /// remain, with the bit state in locals and up to three literals per
    /// refill. Returns true at the end of the block, false when a margin ran out.
    fn block_fast(&mut self, lit: &Table, dist: &Table) -> Result<bool, ImageError> {
        let data = self.bits.data;
        let (mut buf, mut cnt, mut pos) = (self.bits.buf, self.bits.cnt, self.bits.pos);
        let mut op = self.op;
        let out = &mut self.out[..];
        let end_of_block = loop {
            if pos + 8 > data.len() || out.len() - op < 258 {
                break false;
            }
            buf |= u64::from_le_bytes(data[pos..pos + 8].try_into().unwrap()) << cnt;
            pos += (63 - cnt as usize) >> 3;
            cnt |= 56;
            // 56+ bits cover three literal codes, or one length/distance pair.
            let e = lit.lookup(buf);
            if e & (KIND_MASK | F_BAD) == K_LIT {
                buf >>= e & 15;
                cnt -= e & 15;
                out[op] = (e >> 16) as u8;
                op += 1;
                let e = lit.lookup(buf);
                if e & (KIND_MASK | F_BAD) == K_LIT {
                    buf >>= e & 15;
                    cnt -= e & 15;
                    out[op] = (e >> 16) as u8;
                    op += 1;
                    let e = lit.lookup(buf);
                    if e & (KIND_MASK | F_BAD) == K_LIT {
                        buf >>= e & 15;
                        cnt -= e & 15;
                        out[op] = (e >> 16) as u8;
                        op += 1;
                    }
                }
                continue;
            }
            if e & F_BAD != 0 {
                return Err(ImageError::Invalid("invalid literal/length code"));
            }
            buf >>= e & 15;
            cnt -= e & 15;
            if e & KIND_MASK == K_EOB {
                break true;
            }
            let extra = e >> 4 & 15;
            let len = (e >> 16) as usize + (buf & ((1u64 << extra) - 1)) as usize;
            buf >>= extra;
            cnt -= extra;
            let d = dist.lookup(buf);
            if d & F_BAD != 0 {
                return Err(ImageError::Invalid("invalid distance code"));
            }
            buf >>= d & 15;
            cnt -= d & 15;
            let extra = d >> 4 & 15;
            let distance = (d >> 16) as usize + (buf & ((1u64 << extra) - 1)) as usize;
            buf >>= extra;
            cnt -= extra;
            if distance > op {
                return Err(ImageError::Invalid("distance reaches before the output"));
            }
            copy_match(out, op, distance, len);
            op += len;
        };
        (self.bits.buf, self.bits.cnt, self.bits.pos, self.op) = (buf, cnt, pos, op);
        Ok(end_of_block)
    }

    /// Decodes a single symbol with every check, growing the output as needed.
    fn symbol_checked(&mut self, lit: &Table, dist: &Table) -> Result<Step, ImageError> {
        self.bits.refill();
        self.bits.check()?;
        let e = lit.lookup(self.bits.buf);
        if e & F_BAD != 0 {
            return Err(ImageError::Invalid("invalid literal/length code"));
        }
        self.bits.consume(e & 15);
        match e & KIND_MASK {
            K_LIT => {
                if self.op >= self.out.len() && !self.grow(1)? {
                    return Ok(Step::Stopped);
                }
                self.out[self.op] = (e >> 16) as u8;
                self.op += 1;
                Ok(Step::More)
            }
            K_LEN => {
                let mut len = (e >> 16) as usize + self.bits.bits(e >> 4 & 15) as usize;
                let d = dist.lookup(self.bits.buf);
                if d & F_BAD != 0 {
                    return Err(ImageError::Invalid("invalid distance code"));
                }
                self.bits.consume(d & 15);
                let distance = (d >> 16) as usize + self.bits.bits(d >> 4 & 15) as usize;
                if distance > self.op {
                    return Err(ImageError::Invalid("distance reaches before the output"));
                }
                let mut stopped = false;
                if self.op + len > self.out.len() && !self.grow(len)? {
                    len = self.out.len() - self.op;
                    stopped = true;
                }
                copy_match(&mut self.out, self.op, distance, len);
                self.op += len;
                Ok(if stopped { Step::Stopped } else { Step::More })
            }
            _ => Ok(Step::EndOfBlock),
        }
    }

    /// Copies a stored block. Returns true when output stopped at the limit.
    fn stored(&mut self) -> Result<bool, ImageError> {
        let b = &mut self.bits;
        b.consume(b.cnt % 8);
        let start = (b.pos + b.overrun)
            .checked_sub(b.cnt as usize / 8)
            .ok_or(ImageError::Invalid("bit reader underflow"))?;
        let data = b.data;
        let header = data.get(start..start + 4).ok_or(ImageError::Truncated)?;
        let len = usize::from(u16::from_le_bytes([header[0], header[1]]));
        let nlen = u16::from_le_bytes([header[2], header[3]]);
        if len != usize::from(!nlen) {
            return Err(ImageError::Invalid("stored block length mismatch"));
        }
        let body_start = start + 4;
        let avail = len.min(data.len().saturating_sub(body_start));
        let mut n = avail;
        let mut stopped = false;
        if self.op + n > self.out.len() && !self.grow(n)? {
            n = self.out.len() - self.op;
            stopped = true;
        }
        self.out[self.op..self.op + n].copy_from_slice(&data[body_start..body_start + n]);
        self.op += n;
        if stopped {
            return Ok(true);
        }
        if avail < len {
            return Err(ImageError::Truncated);
        }
        self.bits = BitReader {
            data,
            pos: body_start + len,
            buf: 0,
            cnt: 0,
            overrun: 0,
        };
        Ok(false)
    }

    fn dynamic_tables(&mut self) -> Result<(Table, Table), ImageError> {
        let b = &mut self.bits;
        b.refill();
        let hlit = b.bits(5) as usize + 257;
        let hdist = b.bits(5) as usize + 1;
        let hclen = b.bits(4) as usize + 4;
        if hlit > 286 || hdist > 30 {
            return Err(ImageError::Invalid("too many Huffman codes"));
        }
        let mut cl = [0u8; 19];
        for &i in &CODELEN_ORDER[..hclen] {
            b.refill();
            cl[i] = b.bits(3) as u8;
        }
        let clt = Table::build(&cl, |s| (s as u32) << 16)?;
        let mut lens = [0u8; 286 + 30];
        let total = hlit + hdist;
        let mut i = 0;
        while i < total {
            b.refill();
            b.check()?;
            let e = clt.lookup(b.buf);
            if e & F_BAD != 0 {
                return Err(ImageError::Invalid("invalid code-length code"));
            }
            b.consume(e & 15);
            let (val, rep) = match e >> 16 {
                sym @ 0..=15 => (sym as u8, 1),
                16 => {
                    let prev = *lens[..i]
                        .last()
                        .ok_or(ImageError::Invalid("repeat with no previous length"))?;
                    (prev, 3 + b.bits(2) as usize)
                }
                17 => (0, 3 + b.bits(3) as usize),
                _ => (0, 11 + b.bits(7) as usize),
            };
            if i + rep > total {
                return Err(ImageError::Invalid("code lengths overflow"));
            }
            lens[i..i + rep].fill(val);
            i += rep;
        }
        if lens[256] == 0 {
            return Err(ImageError::Invalid("no end-of-block code"));
        }
        let lit = Table::build(&lens[..hlit], litlen_leaf)?;
        let dist = Table::build(&lens[hlit..total], dist_leaf)?;
        Ok((lit, dist))
    }
}

#[inline(always)]
fn copy_match(out: &mut [u8], op: usize, dist: usize, len: usize) {
    let src = op - dist;
    if dist >= len {
        out.copy_within(src..src + len, op);
    } else if dist == 1 {
        let b = out[src];
        out[op..op + len].fill(b);
    } else {
        // Overlapping: the first `dist` bytes form a repeating pattern, so copy
        // whole multiples of it, doubling each time.
        let mut done = 0;
        while done < len {
            let n = (len - done).min(done + dist);
            out.copy_within(src..src + n, op + done);
            done += n;
        }
    }
}

/// Decodes a raw DEFLATE stream. With `stop_at_limit`, output simply ends at
/// `limit` bytes; otherwise exceeding it is [`ImageError::TooLarge`].
fn inflate_raw(
    data: &[u8],
    size_hint: usize,
    limit: usize,
    stop_at_limit: bool,
) -> Result<Inflated, ImageError> {
    let mut st = Inflater {
        bits: BitReader::new(data),
        out: Vec::new(),
        op: 0,
        limit,
        stop_at_limit,
    };
    st.out.resize(size_hint.min(limit), 0);
    loop {
        st.bits.refill();
        st.bits.check()?;
        let last = st.bits.bits(1) == 1;
        let stopped = match st.bits.bits(2) {
            0 => st.stored()?,
            1 => {
                let (lit, dist) = fixed_tables();
                st.block(lit, dist)?
            }
            2 => {
                let (lit, dist) = st.dynamic_tables()?;
                st.block(&lit, &dist)?
            }
            _ => return Err(ImageError::Invalid("reserved DEFLATE block type")),
        };
        if stopped || last {
            break;
        }
    }
    let used = st.bits.consumed_bits();
    if used > data.len() as u64 * 8 {
        return Err(ImageError::Truncated);
    }
    st.out.truncate(st.op);
    Ok(Inflated {
        data: st.out,
        consumed: used.div_ceil(8) as usize,
    })
}

/// Decompresses a raw DEFLATE stream (output capped at 1 GiB).
pub fn inflate(data: &[u8]) -> Result<Vec<u8>, ImageError> {
    inflate_limited(data, DEFAULT_LIMIT)
}

/// Decompresses a raw DEFLATE stream; more than `max_len` bytes of output is
/// [`ImageError::TooLarge`].
pub fn inflate_limited(data: &[u8], max_len: usize) -> Result<Vec<u8>, ImageError> {
    Ok(inflate_raw(data, data.len().saturating_mul(4), max_len, false)?.data)
}

/// Decompresses a zlib stream and verifies its Adler-32 (output capped at 1 GiB).
pub fn zlib_decompress(data: &[u8]) -> Result<Vec<u8>, ImageError> {
    zlib_decompress_limited(data, DEFAULT_LIMIT)
}

/// Decompresses a zlib stream and verifies its Adler-32; more than `max_len`
/// bytes of output is [`ImageError::TooLarge`].
pub fn zlib_decompress_limited(data: &[u8], max_len: usize) -> Result<Vec<u8>, ImageError> {
    zlib_header(data)?;
    let inf = inflate_raw(&data[2..], data.len().saturating_mul(4), max_len, false)?;
    let trailer = 2 + inf.consumed;
    let sum = crate::be32(data, trailer).ok_or(ImageError::Truncated)?;
    if sum != adler32(&inf.data) {
        return Err(ImageError::Invalid("Adler-32 mismatch"));
    }
    Ok(inf.data)
}

/// Decompresses exactly `len` bytes of a zlib stream, ignoring anything after
/// them and skipping the checksum (PNG image data: speed over pedantry).
pub(crate) fn zlib_decompress_exact(data: &[u8], len: usize) -> Result<Vec<u8>, ImageError> {
    zlib_header(data)?;
    let inf = inflate_raw(&data[2..], len, len, true)?;
    if inf.data.len() < len {
        return Err(ImageError::Truncated);
    }
    Ok(inf.data)
}

fn zlib_header(data: &[u8]) -> Result<(), ImageError> {
    let (Some(&cmf), Some(&flg)) = (data.first(), data.get(1)) else {
        return Err(ImageError::Truncated);
    };
    if cmf & 0x0F != 8 || cmf >> 4 > 7 || (u16::from(cmf) << 8 | u16::from(flg)) % 31 != 0 {
        return Err(ImageError::Invalid("bad zlib header"));
    }
    if flg & 0x20 != 0 {
        return Err(ImageError::Unsupported("zlib preset dictionary"));
    }
    Ok(())
}

// -------------------------------------------------------------------- deflate

const WINDOW: usize = 1 << 15;
const HASH_BITS: u32 = 15;
const BLOCK_TOKENS: usize = 1 << 15;
/// Token tag for a match; literals are plain byte values.
const MATCH: u32 = 1 << 31;

static LEN_SYM: [u16; 256] = len_sym_table();

const fn len_sym_table() -> [u16; 256] {
    let mut t = [0u16; 256];
    let mut i = 0;
    while i < 29 {
        let base = LEN_BASE[i] as usize;
        let mut k = 0;
        while k < 1 << LEN_EXTRA[i] {
            if base + k <= 258 {
                t[base + k - 3] = 257 + i as u16;
            }
            k += 1;
        }
        i += 1;
    }
    t
}

#[inline]
fn dist_sym(d: usize) -> usize {
    if d <= 4 {
        d - 1
    } else {
        let x = (d - 1) as u32;
        let nb = 31 - x.leading_zeros();
        (2 * nb + (x >> (nb - 1) & 1)) as usize
    }
}

struct Params {
    max_chain: u32,
    /// Stop searching once a match this long is found.
    nice: usize,
    /// Lazy matching: look one byte ahead while the match is shorter than this (0 = greedy).
    lazy: usize,
    /// Search less hard once the current match is at least this long.
    good: usize,
}

impl Params {
    fn for_level(level: u8) -> Params {
        let (max_chain, nice, lazy, good) = match level {
            1 => (4, 16, 0, 4),
            2 => (8, 32, 0, 4),
            3 => (32, 32, 0, 4),
            4 => (16, 16, 4, 4),
            5 => (32, 32, 16, 8),
            6 => (128, 128, 16, 8),
            7 => (256, 128, 32, 8),
            8 => (1024, 258, 128, 32),
            _ => (4096, 258, 258, 32),
        };
        Params {
            max_chain,
            nice,
            lazy,
            good,
        }
    }
}

/// Hash chains over the last 32 KiB. Positions are stored plus one, so zero
/// means "none".
struct Matcher {
    head: Vec<u32>,
    prev: Vec<u32>,
    next_insert: usize,
}

impl Matcher {
    fn new() -> Matcher {
        Matcher {
            head: vec![0; 1 << HASH_BITS],
            prev: vec![0; WINDOW],
            next_insert: 0,
        }
    }

    #[inline]
    fn hash(d: &[u8], i: usize) -> usize {
        let v = u32::from(d[i]) | u32::from(d[i + 1]) << 8 | u32::from(d[i + 2]) << 16;
        (v.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
    }

    /// Adds every position before `end` to the chains.
    fn insert_until(&mut self, d: &[u8], end: usize) {
        let stop = end.min(d.len().saturating_sub(2));
        while self.next_insert < stop {
            let i = self.next_insert;
            let h = Matcher::hash(d, i);
            self.prev[i & (WINDOW - 1)] = self.head[h];
            self.head[h] = i as u32 + 1;
            self.next_insert += 1;
        }
        self.next_insert = self.next_insert.max(end);
    }

    /// Longest match for position `i` that beats `prev_len`, as (length, distance).
    fn find(&self, d: &[u8], i: usize, p: &Params, prev_len: usize) -> (usize, usize) {
        let max_len = (d.len() - i).min(258);
        if max_len < 3 {
            return (0, 0);
        }
        let nice = p.nice.min(max_len);
        let mut best_len = prev_len.max(2);
        if best_len >= max_len {
            return (0, 0);
        }
        let mut best_dist = 0;
        let mut chain = if prev_len >= p.good {
            p.max_chain >> 2
        } else {
            p.max_chain
        };
        let mut cand = self.head[Matcher::hash(d, i)];
        while cand != 0 && chain > 0 {
            let c = cand as usize - 1;
            if i - c > WINDOW {
                break;
            }
            if d[c + best_len] == d[i + best_len] && d[c] == d[i] && d[c + 1] == d[i + 1] {
                let l = match_len(d, c, i, max_len);
                if l > best_len {
                    best_len = l;
                    best_dist = i - c;
                    if l >= nice {
                        break;
                    }
                }
            }
            cand = self.prev[c & (WINDOW - 1)];
            chain -= 1;
        }
        if best_dist == 0 {
            (0, 0)
        } else {
            (best_len, best_dist)
        }
    }
}

#[inline]
fn match_len(d: &[u8], a: usize, b: usize, max: usize) -> usize {
    let mut l = 0;
    while l + 8 <= max {
        let x = u64::from_le_bytes(d[a + l..a + l + 8].try_into().unwrap())
            ^ u64::from_le_bytes(d[b + l..b + l + 8].try_into().unwrap());
        if x != 0 {
            return l + (x.trailing_zeros() / 8) as usize;
        }
        l += 8;
    }
    while l < max && d[a + l] == d[b + l] {
        l += 1;
    }
    l
}

struct BitWriter {
    out: Vec<u8>,
    buf: u64,
    cnt: u32,
}

impl BitWriter {
    fn with_capacity(n: usize) -> BitWriter {
        BitWriter {
            out: Vec::with_capacity(n),
            buf: 0,
            cnt: 0,
        }
    }

    #[inline]
    fn bits(&mut self, v: u32, n: u32) {
        self.buf |= u64::from(v) << self.cnt;
        self.cnt += n;
        if self.cnt >= 32 {
            self.out.extend_from_slice(&(self.buf as u32).to_le_bytes());
            self.buf >>= 32;
            self.cnt -= 32;
        }
    }

    /// Pads with zero bits to a byte boundary and flushes.
    fn align(&mut self) {
        while self.cnt > 0 {
            self.out.push(self.buf as u8);
            self.buf >>= 8;
            self.cnt = self.cnt.saturating_sub(8);
        }
        self.buf = 0;
    }

    fn finish(mut self) -> Vec<u8> {
        self.align();
        self.out
    }
}

/// Compresses `data` as a raw DEFLATE stream. `level` 0 stores, 1 is the
/// fastest, 6 the usual default and 9 searches hardest.
pub fn deflate(data: &[u8], level: u8) -> Vec<u8> {
    let mut w = BitWriter::with_capacity(data.len() / 2 + 64);
    deflate_into(&mut w, data, level);
    w.finish()
}

/// Compresses `data` as a zlib stream (header, DEFLATE data, Adler-32).
pub fn zlib_compress(data: &[u8], level: u8) -> Vec<u8> {
    let flevel: u16 = match level {
        0 | 1 => 0,
        2..=5 => 1,
        6 => 2,
        _ => 3,
    };
    let base = 0x78u16 << 8 | flevel << 6;
    let flg = ((flevel << 6) | ((31 - base % 31) % 31)) as u8;
    let mut w = BitWriter::with_capacity(data.len() / 2 + 64);
    w.out.extend_from_slice(&[0x78, flg]);
    deflate_into(&mut w, data, level);
    let mut out = w.finish();
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn deflate_into(w: &mut BitWriter, data: &[u8], level: u8) {
    if level == 0 {
        write_stored(w, data, true);
        return;
    }
    let p = Params::for_level(level);
    let mut m = Matcher::new();
    let mut tokens: Vec<u32> = Vec::with_capacity(BLOCK_TOKENS.min(data.len() + 1));
    let mut block_start = 0;
    let n = data.len();
    let mut i = 0;
    while i < n {
        let (mut len, mut dist) = m.find(data, i, &p, 0);
        // Lazy evaluation: if the next position has a longer match, emit a
        // literal and take that one instead.
        while p.lazy > 0 && len >= 3 && len < p.lazy && i + 1 < n {
            m.insert_until(data, i + 1);
            let (l2, d2) = m.find(data, i + 1, &p, len);
            if l2 <= len {
                break;
            }
            tokens.push(u32::from(data[i]));
            i += 1;
            (len, dist) = (l2, d2);
        }
        if len >= 3 {
            tokens.push(MATCH | ((len - 3) as u32) << 16 | (dist - 1) as u32);
            i += len;
        } else {
            tokens.push(u32::from(data[i]));
            i += 1;
        }
        m.insert_until(data, i);
        if tokens.len() >= BLOCK_TOKENS {
            write_block(w, &tokens, &data[block_start..i], false);
            tokens.clear();
            block_start = i;
        }
    }
    write_block(w, &tokens, &data[block_start..], true);
}

fn write_stored(w: &mut BitWriter, data: &[u8], last: bool) {
    let mut chunks = data.chunks(65535).peekable();
    if data.is_empty() {
        w.bits(u32::from(last), 3);
        w.align();
        w.out.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
        return;
    }
    while let Some(c) = chunks.next() {
        let fin = last && chunks.peek().is_none();
        w.bits(u32::from(fin), 3);
        w.align();
        let len = c.len() as u16;
        w.out.extend_from_slice(&len.to_le_bytes());
        w.out.extend_from_slice(&(!len).to_le_bytes());
        w.out.extend_from_slice(c);
    }
}

fn write_block(w: &mut BitWriter, tokens: &[u32], raw: &[u8], last: bool) {
    let mut lf = [0u32; 286];
    let mut df = [0u32; 30];
    for &t in tokens {
        if t & MATCH != 0 {
            lf[LEN_SYM[(t >> 16 & 0xFF) as usize] as usize] += 1;
            df[dist_sym((t & 0x7FFF) as usize + 1)] += 1;
        } else {
            lf[t as usize] += 1;
        }
    }
    lf[256] = 1;
    let mut ll = huffman_lengths(&lf, 15);
    let mut dl = huffman_lengths(&df, 15);
    ensure_two_codes(&mut ll);
    ensure_two_codes(&mut dl);
    let hlit = ll
        .iter()
        .rposition(|&l| l > 0)
        .map_or(257, |i| i + 1)
        .max(257);
    let hdist = dl.iter().rposition(|&l| l > 0).map_or(1, |i| i + 1);
    let rle = rle_lengths(&ll[..hlit], &dl[..hdist]);
    let mut cf = [0u32; 19];
    for &(s, _) in &rle {
        cf[s as usize] += 1;
    }
    let mut cl = huffman_lengths(&cf, 7);
    ensure_two_codes(&mut cl);
    let hclen = (4..=19)
        .rev()
        .find(|&n| cl[CODELEN_ORDER[n - 1]] > 0)
        .unwrap_or(4);

    // Bit costs of the three block encodings.
    let fixed_lens = fixed_litlen_lengths();
    let mut dyn_bits = 3 + 14 + 3 * hclen as u64;
    for &(s, _) in &rle {
        dyn_bits += u64::from(cl[s as usize]) + [0, 2, 3, 7][s.saturating_sub(15) as usize];
    }
    let mut fixed_bits = 3u64;
    for s in 0..286 {
        let f = u64::from(lf[s]);
        let extra = if s >= 257 {
            u64::from(LEN_EXTRA[s - 257])
        } else {
            0
        };
        dyn_bits += f * (u64::from(ll[s]) + extra);
        fixed_bits += f * (u64::from(fixed_lens[s]) + extra);
    }
    for s in 0..30 {
        let f = u64::from(df[s]);
        dyn_bits += f * (u64::from(dl[s]) + u64::from(DIST_EXTRA[s]));
        fixed_bits += f * (5 + u64::from(DIST_EXTRA[s]));
    }
    let stored_bits = (raw.len() as u64 + 5 * (raw.len() as u64 / 65535 + 1)) * 8 + 7;

    if stored_bits <= dyn_bits.min(fixed_bits) {
        write_stored(w, raw, last);
    } else if fixed_bits <= dyn_bits {
        w.bits(u32::from(last) | 1 << 1, 3);
        let dist_lens = [5u8; 30];
        write_tokens(
            w,
            tokens,
            &canonical_codes(&fixed_lens),
            &fixed_lens,
            &canonical_codes(&dist_lens),
            &dist_lens,
        );
    } else {
        w.bits(u32::from(last) | 2 << 1, 3);
        w.bits((hlit - 257) as u32, 5);
        w.bits((hdist - 1) as u32, 5);
        w.bits((hclen - 4) as u32, 4);
        for &i in &CODELEN_ORDER[..hclen] {
            w.bits(u32::from(cl[i]), 3);
        }
        let cc = canonical_codes(&cl);
        for &(s, x) in &rle {
            let s = s as usize;
            w.bits(u32::from(cc[s]), u32::from(cl[s]));
            match s {
                16 => w.bits(u32::from(x), 2),
                17 => w.bits(u32::from(x), 3),
                18 => w.bits(u32::from(x), 7),
                _ => {}
            }
        }
        write_tokens(
            w,
            tokens,
            &canonical_codes(&ll),
            &ll,
            &canonical_codes(&dl),
            &dl,
        );
    }
}

fn write_tokens(w: &mut BitWriter, tokens: &[u32], lc: &[u16], ll: &[u8], dc: &[u16], dl: &[u8]) {
    for &t in tokens {
        if t & MATCH == 0 {
            w.bits(u32::from(lc[t as usize]), u32::from(ll[t as usize]));
            continue;
        }
        let len = (t >> 16 & 0xFF) as usize + 3;
        let dist = (t & 0x7FFF) as usize + 1;
        let ls = LEN_SYM[len - 3] as usize;
        let li = ls - 257;
        w.bits(u32::from(lc[ls]), u32::from(ll[ls]));
        if LEN_EXTRA[li] > 0 {
            w.bits(
                (len - LEN_BASE[li] as usize) as u32,
                u32::from(LEN_EXTRA[li]),
            );
        }
        let ds = dist_sym(dist);
        w.bits(u32::from(dc[ds]), u32::from(dl[ds]));
        if DIST_EXTRA[ds] > 0 {
            w.bits(
                (dist - DIST_BASE[ds] as usize) as u32,
                u32::from(DIST_EXTRA[ds]),
            );
        }
    }
    w.bits(u32::from(lc[256]), u32::from(ll[256]));
}

/// Gives a code at least two symbols, so every decoder accepts it.
fn ensure_two_codes(lens: &mut [u8]) {
    let used = lens.iter().filter(|&&l| l > 0).count();
    if used < 2 {
        for l in lens.iter_mut().take(2) {
            *l = 1;
        }
        if used == 1 && lens.iter().filter(|&&l| l > 0).count() > 2 {
            // The used symbol was beyond index 1; keep it and drop one filler.
            lens[1] = 0;
        }
    }
}

/// Bit-reversed canonical Huffman codes for the given lengths.
fn canonical_codes(lens: &[u8]) -> Vec<u16> {
    let mut count = [0u16; 16];
    for &l in lens {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u16; 16];
    let mut code = 0u16;
    for b in 1..16 {
        code = (code + count[b - 1]) << 1;
        next[b] = code;
    }
    lens.iter()
        .map(|&l| {
            if l == 0 {
                return 0;
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            c.reverse_bits() >> (16 - l)
        })
        .collect()
}

/// Optimal code lengths limited to `max_bits` (Moffat–Katajainen, then the
/// usual Kraft-sum repair for over-long codes).
fn huffman_lengths(freqs: &[u32], max_bits: usize) -> Vec<u8> {
    let mut lens = vec![0u8; freqs.len()];
    let mut syms: Vec<(u32, usize)> = freqs
        .iter()
        .enumerate()
        .filter(|&(_, &f)| f > 0)
        .map(|(i, &f)| (f, i))
        .collect();
    match syms.len() {
        0 => return lens,
        1 => {
            lens[syms[0].1] = 1;
            return lens;
        }
        _ => {}
    }
    syms.sort_unstable();
    let mut depth: Vec<u32> = syms.iter().map(|s| s.0).collect();
    minimum_redundancy(&mut depth);
    let mut count = vec![0u32; max_bits + 1];
    for &d in &depth {
        count[(d as usize).min(max_bits)] += 1;
    }
    let mut total: u64 = (1..=max_bits)
        .map(|i| u64::from(count[i]) << (max_bits - i))
        .sum();
    while total != 1 << max_bits {
        count[max_bits] -= 1;
        for i in (1..max_bits).rev() {
            if count[i] != 0 {
                count[i] -= 1;
                count[i + 1] += 2;
                break;
            }
        }
        total -= 1;
    }
    // Least frequent symbols take the longest codes.
    let mut idx = 0;
    for len in (1..=max_bits).rev() {
        for _ in 0..count[len] {
            lens[syms[idx].1] = len as u8;
            idx += 1;
        }
    }
    lens
}

/// In-place minimum-redundancy code lengths (Moffat & Katajainen 1995).
/// `a` holds ascending weights on entry and code lengths on return.
fn minimum_redundancy(a: &mut [u32]) {
    let n = a.len();
    a[0] += a[1];
    let (mut root, mut leaf) = (0usize, 2usize);
    for next in 1..n - 1 {
        if leaf >= n || a[root] < a[leaf] {
            a[next] = a[root];
            a[root] = next as u32;
            root += 1;
        } else {
            a[next] = a[leaf];
            leaf += 1;
        }
        if leaf >= n || (root < next && a[root] < a[leaf]) {
            a[next] += a[root];
            a[root] = next as u32;
            root += 1;
        } else {
            a[next] += a[leaf];
            leaf += 1;
        }
    }
    a[n - 2] = 0;
    for next in (0..n - 2).rev() {
        a[next] = a[a[next] as usize] + 1;
    }
    let (mut avbl, mut used, mut depth) = (1i64, 0i64, 0u32);
    let (mut root, mut next) = (n as isize - 2, n as isize - 1);
    while avbl > 0 {
        while root >= 0 && a[root as usize] == depth {
            used += 1;
            root -= 1;
        }
        while avbl > used {
            a[next as usize] = depth;
            next -= 1;
            avbl -= 1;
        }
        avbl = 2 * used;
        depth += 1;
        used = 0;
    }
}

/// Run-length codes (symbols 0–18 with their extra-bit values) for the
/// combined literal/length and distance code lengths.
fn rle_lengths(lit: &[u8], dist: &[u8]) -> Vec<(u8, u8)> {
    let all: Vec<u8> = lit.iter().chain(dist).copied().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < all.len() {
        let v = all[i];
        let mut run = 1;
        while i + run < all.len() && all[i + run] == v {
            run += 1;
        }
        i += run;
        if v == 0 {
            while run >= 11 {
                let k = run.min(138);
                out.push((18, (k - 11) as u8));
                run -= k;
            }
            if run >= 3 {
                out.push((17, (run - 3) as u8));
                run = 0;
            }
        } else {
            out.push((v, 0));
            run -= 1;
            while run >= 3 {
                let k = run.min(6);
                out.push((16, (k - 3) as u8));
                run -= k;
            }
        }
        out.extend(std::iter::repeat_n((v, 0), run));
    }
    out
}

#[cfg(test)]
#[allow(clippy::chunks_exact_to_as_chunks, clippy::manual_is_multiple_of)]
mod tests {
    use super::*;

    fn lcg(seed: &mut u64) -> u64 {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *seed >> 33
    }

    fn samples() -> Vec<Vec<u8>> {
        let mut seed = 42;
        let random: Vec<u8> = (0..100_000).map(|_| lcg(&mut seed) as u8).collect();
        let text = b"The quick brown fox jumps over the lazy dog. ".repeat(3000);
        let mut mixed = Vec::new();
        for i in 0..200_000u32 {
            let r = lcg(&mut seed);
            mixed.push(if r % 7 == 0 {
                r as u8
            } else {
                (i / 97 % 13) as u8 * 19
            });
        }
        vec![
            Vec::new(),
            vec![7],
            vec![0; 1_000_000],
            random,
            text,
            mixed,
            (0..70_000u32).map(|i| (i % 251) as u8).collect(),
        ]
    }

    #[test]
    fn checksums() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_update(crc32(b"1234"), b"56789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        let big = vec![0xFFu8; 100_000];
        let mut slow = (1u32, 0u32);
        for &x in &big {
            slow.0 = (slow.0 + u32::from(x)) % 65521;
            slow.1 = (slow.1 + slow.0) % 65521;
        }
        assert_eq!(adler32(&big), slow.1 << 16 | slow.0);
    }

    #[test]
    fn round_trips_every_level() {
        for data in samples() {
            for level in [0, 1, 2, 4, 6, 9] {
                let z = zlib_compress(&data, level);
                assert_eq!(
                    zlib_decompress(&z).unwrap(),
                    data,
                    "level {level}, len {}",
                    data.len()
                );
                let raw = deflate(&data, level);
                assert_eq!(inflate(&raw).unwrap(), data);
            }
        }
    }

    #[test]
    fn compresses_well() {
        let text = b"The quick brown fox jumps over the lazy dog. ".repeat(3000);
        assert!(zlib_compress(&text, 6).len() < 2000);
        assert!(zlib_compress(&vec![0; 1_000_000], 6).len() < 2500);
    }

    #[test]
    fn zlib_header_variants() {
        for level in 0..=9 {
            let z = zlib_compress(b"abc", level);
            assert_eq!((u16::from(z[0]) << 8 | u16::from(z[1])) % 31, 0);
        }
    }

    #[test]
    fn limits_and_truncation() {
        let data = vec![1u8; 100_000];
        let z = zlib_compress(&data, 6);
        assert_eq!(zlib_decompress_limited(&z, 1000), Err(ImageError::TooLarge));
        assert_eq!(zlib_decompress_exact(&z, 1000).unwrap().len(), 1000);
        for cut in [0, 1, 2, 3, z.len() / 2, z.len() - 5, z.len() - 1] {
            assert!(zlib_decompress(&z[..cut]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn corrupt_streams_never_panic() {
        let mut seed = 7;
        for data in samples() {
            let z = zlib_compress(&data, 6);
            for _ in 0..200 {
                let mut bad = z.clone();
                if bad.is_empty() {
                    break;
                }
                for _ in 0..1 + lcg(&mut seed) % 4 {
                    let i = lcg(&mut seed) as usize % bad.len();
                    bad[i] ^= 1 << (lcg(&mut seed) % 8);
                }
                let _ = zlib_decompress_limited(&bad, 4 << 20);
                let cut = lcg(&mut seed) as usize % bad.len();
                let _ = zlib_decompress_limited(&bad[..cut], 4 << 20);
            }
        }
        // Pure noise as a raw stream.
        for _ in 0..2000 {
            let noise: Vec<u8> = (0..64).map(|_| lcg(&mut seed) as u8).collect();
            let _ = inflate_limited(&noise, 1 << 20);
        }
    }

    #[test]
    fn known_stream_from_zlib() {
        // Python's zlib.compress(b'hello hello hello hello', 9).
        let z = [
            0x78, 0xDA, 0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0xC8, 0x40, 0x27, 0x01, 0x68, 0x03,
            0x08, 0xB1,
        ];
        assert_eq!(zlib_decompress(&z).unwrap(), b"hello hello hello hello");
    }

    #[test]
    fn huffman_lengths_respect_limit() {
        // Fibonacci weights force very deep optimal trees.
        let mut f = vec![1u32, 1];
        while f.len() < 40 {
            let n = f[f.len() - 1] + f[f.len() - 2];
            f.push(n);
        }
        let lens = huffman_lengths(&f, 15);
        assert!(lens.iter().all(|&l| (1..=15).contains(&l)));
        let kraft: f64 = lens.iter().map(|&l| 0.5f64.powi(l.into())).sum();
        assert!((kraft - 1.0).abs() < 1e-9);
    }
}
