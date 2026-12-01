//! Lossless Huffman optimization of a baseline JPEG, as `jpegtran -optimize` does it: the
//! entropy-coded data is decoded into its symbols, optimal tables are built from their
//! counts with libjpeg's `jpeg_gen_optimal_table`, and the same symbols and extra bits are
//! written again with the new codes. The coefficients, and so the pixels, do not change.
//!
//! jpeg-encoder can optimize its tables itself, but only by writing each colour component
//! in its own scan; zune-jpeg 0.5.15 decodes such a 4:2:0 file into wrong colours. This
//! keeps jpeg-encoder's single interleaved scan, as libjpeg writes it with `optimize=True`.
//!
//! Only what jpeg-encoder writes is handled: 8-bit baseline (SOF0), one scan holding every
//! component, no restart markers. Anything else is an error, and the caller keeps the
//! input, which is a valid JPEG with the standard tables.
use anyhow::{Context, Result, bail, ensure};

/// Huffman tables by class (0 DC, 1 AC) and slot (0–3).
const TABLES: usize = 8;

fn key(class: u8, slot: u8) -> usize {
    class as usize * 4 + slot as usize
}

/// One table as stored in DHT: code counts per length 1–16 and the symbols by code.
#[derive(Clone)]
struct Table {
    counts: [u8; 16],
    symbols: Vec<u8>,
}

impl Table {
    /// Canonical codes (Annex C): (code, length) by symbol.
    fn codes(&self) -> [(u16, u8); 256] {
        let mut codes = [(0, 0); 256];
        let (mut code, mut next) = (0u32, 0);
        for (length, &count) in (1..=16u8).zip(&self.counts) {
            for _ in 0..count {
                codes[self.symbols[next] as usize] = (code as u16, length);
                code += 1;
                next += 1;
            }
            code <<= 1;
        }
        codes
    }
}

/// Bits looked up at once; longer codes take the Annex F.2.2.3 route.
const FAST: u32 = 9;

/// Decoding by a `FAST`-bit lookup, else by the largest code of each length (F.2.2.3).
struct Decoder {
    /// (length << 8) | symbol by the next `FAST` bits; 0 when the code is longer.
    fast: Vec<u16>,
    max_code: [i32; 17],
    offset: [i32; 17],
    symbols: Vec<u8>,
}

impl Decoder {
    fn new(table: &Table) -> Self {
        let (mut max_code, mut offset) = ([-1; 17], [0; 17]);
        let (mut code, mut index) = (0i32, 0i32);
        for length in 1..=16 {
            let count = table.counts[length - 1] as i32;
            offset[length] = index - code;
            code += count;
            index += count;
            max_code[length] = if count > 0 { code - 1 } else { -1 };
            code <<= 1;
        }
        let mut fast = vec![0u16; 1 << FAST];
        for (symbol, &(code, length)) in table.codes().iter().enumerate() {
            let length = length as u32;
            if (1..=FAST).contains(&length) {
                let first = (code as usize) << (FAST - length);
                for entry in &mut fast[first..first + (1 << (FAST - length))] {
                    *entry = ((length as u16) << 8) | symbol as u16;
                }
            }
        }
        Self {
            fast,
            max_code,
            offset,
            symbols: table.symbols.clone(),
        }
    }
    fn decode(&self, bits: &mut Bits) -> Result<u8> {
        let entry = self.fast[bits.peek(FAST) as usize];
        if entry != 0 {
            bits.consume(u32::from(entry >> 8))?;
            return Ok(entry as u8);
        }
        let next = bits.peek(16) as i32;
        for length in FAST as usize + 1..=16 {
            let code = next >> (16 - length);
            if code <= self.max_code[length] {
                bits.consume(length as u32)?;
                let index = (code + self.offset[length]) as usize;
                return self.symbols.get(index).copied().context("Bad Huffman code");
            }
        }
        bail!("Bad Huffman code")
    }
}

/// Reads the entropy-coded data, skipping the 0x00 stuffed after each 0xFF. Past its end
/// it reads 1 bits, which only a damaged scan consumes.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    buffer: u64,
    count: u32,
    /// How many of the newest `count` bits lie past the end.
    padding: u32,
}

impl Bits<'_> {
    fn peek(&mut self, n: u32) -> u32 {
        while self.count < n {
            let byte = match self.data.get(self.at) {
                Some(&byte) => {
                    self.at += 1;
                    if byte == 0xFF && self.data.get(self.at) == Some(&0) {
                        self.at += 1;
                    }
                    byte
                }
                None => {
                    self.padding += 8;
                    0xFF
                }
            };
            self.buffer = (self.buffer << 8) | byte as u64;
            self.count += 8;
        }
        ((self.buffer >> (self.count - n)) & ((1 << n) - 1)) as u32
    }
    fn consume(&mut self, n: u32) -> Result<()> {
        self.count -= n;
        ensure!(self.count >= self.padding, "The scan ended early");
        Ok(())
    }
    fn read(&mut self, n: u32) -> Result<u32> {
        let value = self.peek(n);
        self.consume(n)?;
        Ok(value)
    }
}

/// Writes codes MSB first with byte stuffing; `finish` pads with 1 bits.
struct Writer {
    out: Vec<u8>,
    buffer: u64,
    count: u32,
}

impl Writer {
    fn put(&mut self, value: u32, n: u32) {
        self.buffer = (self.buffer << n) | (value as u64 & ((1 << n) - 1));
        self.count += n;
        while self.count >= 8 {
            self.count -= 8;
            let byte = (self.buffer >> self.count) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0);
            }
        }
        self.buffer &= (1 << self.count) - 1;
    }
    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            let pad = 8 - self.count;
            self.put((1 << pad) - 1, pad);
        }
        self.out
    }
}

/// The scan's components in order: (blocks across, blocks down) per MCU, DC and AC tables.
struct Scan {
    mcus: (usize, usize),
    components: Vec<((usize, usize), usize, usize)>,
}

/// Every symbol of the scan in order, packed as table << 29 | symbol << 21 | the count of
/// its extra bits << 16 | the extra bits.
fn symbols(scan: &Scan, data: &[u8], decoders: &[Option<Decoder>]) -> Result<Vec<u32>> {
    let mut bits = Bits {
        data,
        at: 0,
        buffer: 0,
        count: 0,
        padding: 0,
    };
    // Roughly one symbol per byte of entropy-coded data.
    let mut found = Vec::with_capacity(data.len() + data.len() / 2);
    let table = |index: usize| decoders[index].as_ref().context("Missing Huffman table");
    for _ in 0..scan.mcus.0 * scan.mcus.1 {
        for &((across, down), dc, ac) in &scan.components {
            let (dc, ac) = ((dc, table(dc)?), (ac, table(ac)?));
            for _ in 0..across * down {
                let size = dc.1.decode(&mut bits)?;
                ensure!(size <= 11, "Bad DC size");
                let extra = bits.read(size as u32)?;
                found.push((dc.0 as u32) << 29 | (size as u32) << 21 | (size as u32) << 16 | extra);
                let mut k = 1;
                while k < 64 {
                    let symbol = ac.1.decode(&mut bits)?;
                    let (run, size) = (symbol >> 4, symbol & 15);
                    ensure!(size <= 10, "Bad AC size");
                    let extra = bits.read(size as u32)?;
                    found.push(
                        (ac.0 as u32) << 29 | (symbol as u32) << 21 | (size as u32) << 16 | extra,
                    );
                    if size == 0 {
                        if run != 15 {
                            break; // End of block.
                        }
                        k += 16;
                    } else {
                        k += run as usize + 1;
                    }
                }
                ensure!(k <= 64, "Bad AC run");
            }
        }
    }
    Ok(found)
}

/// libjpeg's `jpeg_gen_optimal_table` (jchuff.c): Huffman code lengths from the counts,
/// with a reserved symbol 256 so that no code is all ones, limited to 16 bits.
fn optimal(frequencies: &[u64; 256]) -> Table {
    let mut freq = [0u64; 257];
    freq[..256].copy_from_slice(frequencies);
    freq[256] = 1;
    let mut size = [0usize; 257];
    let mut others = [-1i32; 257];
    loop {
        // The smallest nonzero count, the larger symbol on a tie, then the next smallest.
        let smallest = |skip: Option<usize>| {
            let mut found: Option<usize> = None;
            for i in 0..257 {
                if freq[i] > 0 && Some(i) != skip && found.is_none_or(|f| freq[i] <= freq[f]) {
                    found = Some(i);
                }
            }
            found
        };
        let Some(mut c1) = smallest(None) else { break };
        let Some(mut c2) = smallest(Some(c1)) else {
            break;
        };
        freq[c1] += freq[c2];
        freq[c2] = 0;
        size[c1] += 1;
        while others[c1] >= 0 {
            c1 = others[c1] as usize;
            size[c1] += 1;
        }
        others[c1] = c2 as i32;
        size[c2] += 1;
        while others[c2] >= 0 {
            c2 = others[c2] as usize;
            size[c2] += 1;
        }
    }
    let mut bits = [0u32; 33];
    for &s in size.iter().filter(|&&s| s > 0) {
        bits[s.min(32)] += 1;
    }
    for i in (17..=32).rev() {
        while bits[i] > 0 {
            let mut j = i - 2;
            while bits[j] == 0 {
                j -= 1;
            }
            bits[i] -= 2;
            bits[i - 1] += 1;
            bits[j + 1] += 2;
            bits[j] -= 1;
        }
    }
    let mut longest = 16;
    while bits[longest] == 0 {
        longest -= 1;
    }
    bits[longest] -= 1; // The reserved symbol leaves.
    let mut counts = [0u8; 16];
    for (count, &b) in counts.iter_mut().zip(&bits[1..=16]) {
        *count = b as u8;
    }
    let mut symbols = Vec::new();
    for length in 1..=32 {
        symbols.extend((0..256).filter(|&s| size[s] == length).map(|s| s as u8));
    }
    symbols.truncate(counts.iter().map(|&c| c as usize).sum());
    Table { counts, symbols }
}

/// The frame header: size, and each component's ID with its sampling factors (h, v).
struct Frame {
    width: usize,
    height: usize,
    components: Vec<(u8, usize, usize)>,
}

/// `jpeg` with optimal Huffman tables, written as one DHT segment just before the scan.
pub fn optimize(jpeg: &[u8]) -> Result<Vec<u8>> {
    ensure!(jpeg.starts_with(&[0xFF, 0xD8]), "Not a JPEG");
    let mut tables: [Option<Table>; TABLES] = Default::default();
    let mut frame: Option<Frame> = None;
    // Every segment but DHT is kept as it is.
    let mut kept = vec![0xFF, 0xD8];
    let mut at = 2;
    let (scan, header, data) = loop {
        ensure!(at + 4 <= jpeg.len() && jpeg[at] == 0xFF, "Bad marker");
        let marker = jpeg[at + 1];
        let length = u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]) as usize;
        let segment = jpeg.get(at + 4..at + 2 + length).context("Short segment")?;
        match marker {
            0xC4 => {
                let mut rest = segment;
                while !rest.is_empty() {
                    ensure!(rest.len() >= 17, "Short DHT");
                    let (class, slot) = (rest[0] >> 4, rest[0] & 15);
                    ensure!(class <= 1 && slot <= 3, "Bad DHT");
                    let counts: [u8; 16] = rest[1..17].try_into()?;
                    let n = counts.iter().map(|&c| c as usize).sum::<usize>();
                    let symbols = rest.get(17..17 + n).context("Short DHT")?.to_vec();
                    tables[key(class, slot)] = Some(Table { counts, symbols });
                    rest = &rest[17 + n..];
                }
                at += 2 + length;
                continue;
            }
            0xC0 => {
                ensure!(
                    segment.len() >= 6 && segment[0] == 8,
                    "Not an 8-bit baseline JPEG"
                );
                let height = u16::from_be_bytes([segment[1], segment[2]]) as usize;
                let width = u16::from_be_bytes([segment[3], segment[4]]) as usize;
                let components = segment[6..]
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .take(segment[5] as usize)
                    .map(|c| (c[0], (c[1] >> 4) as usize, (c[1] & 15) as usize))
                    .collect::<Vec<_>>();
                ensure!(components.len() == segment[5] as usize, "Short SOF");
                frame = Some(Frame {
                    width,
                    height,
                    components,
                });
            }
            0xC1..=0xCF if marker != 0xC8 && marker != 0xCC => bail!("Not a baseline JPEG"),
            0xDD => bail!("Restart markers are not handled"),
            0xDA => {
                let Frame {
                    width,
                    height,
                    components,
                } = frame.as_ref().context("Scan before frame")?;
                let count = *segment.first().context("Short SOS")? as usize;
                ensure!(
                    count == components.len(),
                    "The scan does not hold every component"
                );
                ensure!(segment.len() >= 1 + 2 * count + 3, "Short SOS");
                let (h_max, v_max) = components
                    .iter()
                    .fold((1, 1), |(h, v), c| (h.max(c.1), v.max(c.2)));
                let mut scan = Scan {
                    mcus: (width.div_ceil(8 * h_max), height.div_ceil(8 * v_max)),
                    components: Vec::new(),
                };
                for c in segment[1..1 + 2 * count].as_chunks::<2>().0 {
                    let &(_, h, v) = components
                        .iter()
                        .find(|f| f.0 == c[0])
                        .context("Unknown scan component")?;
                    // A single-component scan is never interleaved: one block per MCU.
                    let blocks = if count == 1 { (1, 1) } else { (h, v) };
                    scan.components
                        .push((blocks, key(0, c[1] >> 4), key(1, c[1] & 15)));
                }
                if count == 1 {
                    let (_, h, v) = components[0];
                    let across = (width * h).div_ceil(h_max).div_ceil(8);
                    let down = (height * v).div_ceil(v_max).div_ceil(8);
                    scan.mcus = (across, down);
                }
                let tail = &segment[1 + 2 * count..];
                ensure!(tail == [0, 63, 0], "Not a sequential scan");
                break (scan, &jpeg[at..at + 2 + length], &jpeg[at + 2 + length..]);
            }
            _ => {}
        }
        kept.extend_from_slice(&jpeg[at..at + 2 + length]);
        at += 2 + length;
    };
    // The entropy-coded data runs to the next marker, which must be the end.
    let mut end = 0;
    while end + 1 < data.len() && !(data[end] == 0xFF && data[end + 1] != 0) {
        end += 1;
    }
    ensure!(data[end..].starts_with(&[0xFF, 0xD9]), "More than one scan");
    let data = &data[..end];

    let decoders: Vec<Option<Decoder>> = tables
        .iter()
        .map(|t| t.as_ref().map(Decoder::new))
        .collect();
    let found = symbols(&scan, data, &decoders)?;
    let mut frequencies = [[0u64; 256]; TABLES];
    for &packed in &found {
        frequencies[(packed >> 29) as usize][(packed >> 21 & 0xFF) as usize] += 1;
    }
    let mut used: Vec<usize> = scan.components.iter().flat_map(|c| [c.1, c.2]).collect();
    used.sort_unstable();
    used.dedup();
    let mut codes = vec![[(0u16, 0u8); 256]; TABLES];
    let mut dht = Vec::new();
    for &index in &used {
        let table = optimal(&frequencies[index]);
        codes[index] = table.codes();
        dht.push(((index / 4) as u8) << 4 | (index % 4) as u8);
        dht.extend_from_slice(&table.counts);
        dht.extend_from_slice(&table.symbols);
    }
    let mut writer = Writer {
        out: Vec::with_capacity(data.len()),
        buffer: 0,
        count: 0,
    };
    for &packed in &found {
        let (code, length) = codes[(packed >> 29) as usize][(packed >> 21 & 0xFF) as usize];
        let n = packed >> 16 & 0x1F;
        writer.put((code as u32) << n | (packed & 0xFFFF), length as u32 + n);
    }
    let entropy = writer.finish();

    // The kept segments, the new tables, then the scan.
    let mut out = Vec::with_capacity(kept.len() + dht.len() + entropy.len() + 64);
    out.extend_from_slice(&kept);
    out.extend_from_slice(&[0xFF, 0xC4]);
    out.extend_from_slice(&u16::try_from(dht.len() + 2)?.to_be_bytes());
    out.extend_from_slice(&dht);
    out.extend_from_slice(header);
    out.extend_from_slice(&entropy);
    out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(out)
}
