// AI-hint: Reads, resizes and writes the launcher and app icons of the Portal apps with the pixels and packing Pillow gives them.
// AI-related: tools/native/mios-gen/src/port/android_themes.rs, tools/native/mios-gen/src/port/ios_themes.rs, usr/share/mios/portal/icon-512.png
use flate2::{read::ZlibDecoder, Crc};
use std::io::Read;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// A PNG's chunks other than IDAT (type and data), and its inflated scanlines; None if damaged.
pub fn parts(bytes: &[u8]) -> Option<(Vec<&[u8]>, Vec<u8>)> {
    let mut rest = bytes.strip_prefix(PNG_SIGNATURE)?;
    let (mut chunks, mut packed) = (Vec::new(), Vec::new());
    while !rest.is_empty() {
        let (length, after) = rest.split_first_chunk::<4>()?;
        let (chunk, after) = after.split_at_checked(u32::from_be_bytes(*length) as usize + 4)?;
        let (sum, after) = after.split_first_chunk::<4>()?;
        let mut crc = Crc::new();
        crc.update(chunk);
        if crc.sum().to_be_bytes() != *sum {
            return None;
        }
        match chunk.strip_prefix(b"IDAT") {
            Some(data) => packed.extend_from_slice(data),
            None => chunks.push(chunk),
        }
        rest = after;
    }
    let mut scanlines = Vec::new();
    ZlibDecoder::new(&packed[..])
        .read_to_end(&mut scanlines)
        .ok()?;
    Some((chunks, scanlines))
}

/// What PNG filter `kind` subtracts from a byte, from its left, upper and upper-left neighbours.
fn predict(kind: u8, left: u8, up: u8, corner: u8) -> u8 {
    let (a, b, c) = (i16::from(left), i16::from(up), i16::from(corner));
    let estimate = a + b - c;
    match kind {
        1 => left,
        2 => up,
        3 => ((a + b) / 2) as u8,
        4 if (estimate - a).abs() <= (estimate - b).abs().min((estimate - c).abs()) => left,
        4 if (estimate - b).abs() <= (estimate - c).abs() => up,
        4 => corner,
        _ => 0,
    }
}

/// The RGBA pixels and width of a non-interlaced PNG of up to 8 bits a channel.
pub fn decode(bytes: &[u8]) -> Option<(Vec<[u8; 4]>, usize)> {
    let (chunks, scanlines) = parts(bytes)?;
    let (width, header) = chunks
        .first()?
        .strip_prefix(b"IHDR")?
        .split_first_chunk::<4>()?;
    let (height, format) = header.split_first_chunk::<4>()?;
    let width = u32::from_be_bytes(*width) as usize;
    let chunk = |kind: &[u8]| chunks.iter().find_map(|c| c.strip_prefix(kind));
    let (depth, channels) = match *format {
        [8, 2, 0, 0, 0] => (8, 3),
        [8, 4, 0, 0, 0] => (8, 2),
        [8, 6, 0, 0, 0] => (8, 4),
        [depth @ (1 | 2 | 4 | 8), 0 | 3, 0, 0, 0] => (usize::from(depth), 1),
        _ => return None,
    };
    let palette = chunk(b"PLTE").map(|p| p.as_chunks::<3>().0);
    let alphas = chunk(b"tRNS");
    let indexed = format[1] == 3;
    let stride = (width * channels * depth).div_ceil(8);
    let complete = scanlines.len() == (stride + 1) * u32::from_be_bytes(*height) as usize;
    if width == 0
        || scanlines.is_empty()
        || !complete
        || indexed != palette.is_some() && channels == 1
        || alphas.is_some() && !indexed
    {
        return None;
    }
    let step = channels * depth / 8;
    let mut above = vec![0; stride];
    let mut pixels = Vec::new();
    for line in scanlines.chunks_exact(stride + 1) {
        if line[0] > 4 {
            return None;
        }
        let mut row = line[1..].to_vec();
        for i in 0..stride {
            let (left, corner) = match i.checked_sub(step.max(1)) {
                Some(at) => (row[at], above[at]),
                None => (0, 0),
            };
            row[i] = row[i].wrapping_add(predict(line[0], left, above[i], corner));
        }
        match channels {
            4 => pixels.extend_from_slice(row.as_chunks().0),
            3 => pixels.extend(row.as_chunks().0.iter().map(|&[r, g, b]| [r, g, b, 255])),
            2 => pixels.extend(row.as_chunks().0.iter().map(|&[l, a]| [l, l, l, a])),
            _ => pixels.extend((0..width).map(|x| {
                let most = (1u16 << depth) - 1;
                let shift = 8 - depth - x * depth % 8;
                let sample = u16::from(row[x * depth / 8]) >> shift & most;
                let Some(palette) = palette else {
                    let l = (sample * 255 / most) as u8;
                    return [l, l, l, 255];
                };
                let entry = usize::from(sample);
                let [r, g, b] = palette.get(entry).copied().unwrap_or_default();
                let alpha = alphas.and_then(|a| a.get(entry)).copied().unwrap_or(255);
                [r, g, b, alpha]
            })),
        }
        above = row;
    }
    Some((pixels, width))
}

/// zlib-ng's level 9 with the Z_FILTERED strategy and memory level 9, which is what Pillow asks of
/// it for a PNG. The committed icon was packed so, and another compressor's bytes would be drift.
/// Follows deflate_slow, longest_match_slow and trees.c of zlib-ng (zlib licence), over the whole
/// input instead of a sliding window.
struct Deflate<'a> {
    data: &'a [u8],
    /// The last position of each hash of three bytes, 0 for none.
    head: Vec<usize>,
    /// The position before each one with the same hash.
    prev: Vec<usize>,
    /// Distance and length - 3 of a match, or 0 and a literal.
    symbols: Vec<(usize, u8)>,
    start: usize,
    /// Where the 64 KiB window of zlib-ng would begin: it reaches nothing at or before it.
    base: usize,
    out: Vec<u8>,
    bits: u64,
    held: usize,
}

const WINDOW: usize = 1 << 15;
/// zlib-ng wants this many bytes ahead, or the last of the input, before it looks for a match.
const LOOKAHEAD: usize = 262;
const MAX_DISTANCE: usize = WINDOW - LOOKAHEAD;
const MAX_MATCH: usize = 258;
const BLOCK_SYMBOLS: usize = (1 << 15) - 1;
const END_OF_BLOCK: usize = 256;
/// The order in which the lengths of the code-length codes are sent.
const LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Code, extra bits and their count for a match length - 3.
fn length_code(length: u8) -> (usize, usize, usize) {
    match usize::from(length) {
        255 => (28, 0, 0),
        v => bucket(v, 4),
    }
}

/// Code, extra bits and their count for `v`, with `per` codes to each extra bit.
fn bucket(v: usize, per: usize) -> (usize, usize, usize) {
    let extra = (v / per).checked_ilog2().unwrap_or(0) as usize;
    (extra * per + (v >> extra), v & ((1 << extra) - 1), extra)
}

/// Huffman code lengths of at most `limit` bits, with zlib's choice among equal trees.
fn code_lengths(counts: &[u32], limit: usize) -> Vec<usize> {
    fn sift(heap: &mut [usize], mut at: usize, nodes: &[(u32, u32, usize)]) {
        let key = |node: usize| (nodes[node].0, nodes[node].1);
        let moved = heap[at];
        while 2 * at < heap.len() {
            let mut child = 2 * at;
            if child + 1 < heap.len() && key(heap[child + 1]) <= key(heap[child]) {
                child += 1;
            }
            if key(moved) <= key(heap[child]) {
                break;
            }
            heap[at] = heap[child];
            at = child;
        }
        heap[at] = moved;
    }

    // Count, depth and parent of each node; the leaves come first. The heap starts at 1.
    let mut nodes: Vec<(u32, u32, usize)> = counts.iter().map(|n| (*n, 0, 0)).collect();
    let mut heap = vec![0];
    heap.extend((0..counts.len()).filter(|n| counts[*n] > 0));
    while heap.len() < 3 {
        // A tree needs two codes, used or not.
        let last = heap[1..].last().copied();
        let node = last.map_or(0, |last| if last < 2 { last + 1 } else { 0 });
        nodes[node].0 = 1;
        heap.push(node);
    }
    for at in (1..=(heap.len() - 1) / 2).rev() {
        sift(&mut heap, at, &nodes);
    }
    let mut order = Vec::new();
    while heap.len() > 2 {
        let least = heap.swap_remove(1);
        sift(&mut heap, 1, &nodes);
        let next = heap[1];
        order.extend([least, next]);
        let parent = nodes.len();
        nodes.push((
            nodes[least].0 + nodes[next].0,
            nodes[least].1.max(nodes[next].1) + 1,
            0,
        ));
        nodes[least].2 = parent;
        nodes[next].2 = parent;
        heap[1] = parent;
        sift(&mut heap, 1, &nodes);
    }

    let mut lengths = vec![0; nodes.len()];
    let mut per_length = vec![0usize; limit + 1];
    let mut overflow = 0;
    for &node in order.iter().rev() {
        let length = lengths[nodes[node].2] + 1;
        overflow += usize::from(length > limit);
        lengths[node] = length.min(limit);
        if node < counts.len() {
            per_length[lengths[node]] += 1;
        }
    }
    lengths.truncate(counts.len());
    if overflow > 0 {
        while overflow > 0 {
            let shorter = (1..limit).rev().find(|l| per_length[*l] > 0).unwrap_or(1);
            per_length[shorter] -= 1;
            per_length[shorter + 1] += 2;
            per_length[limit] -= 1;
            overflow = overflow.saturating_sub(2);
        }
        let mut leaves = order.iter().filter(|node| **node < counts.len());
        for length in (1..=limit).rev() {
            for &leaf in leaves.by_ref().take(per_length[length]) {
                lengths[leaf] = length;
            }
        }
    }
    lengths
}

/// The canonical code of each length, its bits in sending order.
fn codes(lengths: &[usize]) -> Vec<(u64, usize)> {
    let mut codes = vec![(0, 0); lengths.len()];
    let mut next = 0u16;
    for length in 1..=15 {
        next <<= 1;
        for (code, _) in codes.iter_mut().zip(lengths).filter(|(_, l)| **l == length) {
            *code = (u64::from(next.reverse_bits() >> (16 - length)), length);
            next += 1;
        }
    }
    codes
}

/// Code lengths run-length packed: code, extra bits and their count.
fn runs(lengths: &[usize]) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    for run in lengths.chunk_by(|a, b| a == b) {
        let (length, mut left) = (run[0], run.len());
        if length > 0 {
            out.push((length, 0, 0));
            left -= 1;
        }
        while left >= 3 {
            let (count, code, bits) = match left {
                _ if length > 0 => (left.min(6), 16, 2),
                3..=10 => (left, 17, 3),
                _ => (left.min(138), 18, 7),
            };
            out.push((code, count - if code == 18 { 11 } else { 3 }, bits));
            left -= count;
        }
        out.extend(std::iter::repeat_n((length, 0, 0), left));
    }
    out
}

/// `lengths` without the unused codes at its end, but at least `least` of them.
fn used(lengths: &[usize], least: usize) -> &[usize] {
    let last = lengths.iter().rposition(|l| *l > 0).map_or(0, |i| i + 1);
    &lengths[..last.max(least)]
}

impl<'a> Deflate<'a> {
    fn zlib(data: &'a [u8]) -> Vec<u8> {
        let mut packer = Self {
            data,
            head: vec![0; WINDOW],
            prev: vec![0; WINDOW],
            symbols: Vec::new(),
            start: 0,
            base: 0,
            out: vec![0x78, 0xDA],
            bits: 0,
            held: 0,
        };
        packer.pack();
        let (mut a, mut b) = (1u32, 0u32);
        for byte in data {
            a = (a + u32::from(*byte)) % 65521;
            b = (b + a) % 65521;
        }
        packer.out.extend((b << 16 | a).to_be_bytes());
        packer.out
    }

    fn byte(&self, at: usize) -> usize {
        self.data.get(at).copied().map_or(0, usize::from)
    }

    fn hash(&self, at: usize) -> usize {
        (self.byte(at) << 10 ^ self.byte(at + 1) << 5 ^ self.byte(at + 2)) % WINDOW
    }

    /// Records `at` and returns the position before it with the same hash.
    fn insert(&mut self, at: usize) -> usize {
        let hash = self.hash(at);
        let before = std::mem::replace(&mut self.head[hash], at);
        self.prev[at % WINDOW] = before;
        before
    }

    fn pack(&mut self) {
        let end = self.data.len();
        let (mut at, mut found, mut length) = (0, 0, 0);
        // Whether the byte before `at` still waits for a longer match to start here.
        let mut waiting = false;
        loop {
            let loaded = end.min(self.base + 2 * WINDOW);
            if at - self.base >= WINDOW + MAX_DISTANCE && loaded - at < LOOKAHEAD {
                self.base += WINDOW;
            }
            if at == end {
                break;
            }
            let near = if end - at >= 4 { self.insert(at) } else { 0 };
            let (before, held) = (found, length);
            length = 2;
            if near > self.base && at - near <= MAX_DISTANCE && held < MAX_MATCH {
                (length, found) = self.longest_match(at, near, held, found);
                if length <= 5 {
                    length = 2;
                }
            }
            if held >= 3 && length <= held {
                self.symbols.push((at - 1 - before, (held - 3) as u8));
                let next = at - 1 + held;
                for i in at + 1..next.min(end - 2) {
                    self.insert(i);
                }
                (at, length, waiting) = (next, 0, false);
                self.flush_if_full(at);
            } else {
                if waiting {
                    self.symbols.push((0, self.data[at - 1]));
                    self.flush_if_full(at);
                }
                waiting = true;
                at += 1;
            }
        }
        if waiting {
            self.symbols.push((0, self.data[end - 1]));
        }
        self.flush(end, true);
        self.align();
    }

    /// Length and start of the longest earlier match for the bytes at `at`, if longer than `held`,
    /// from the hash chain through `from` or, once it knows a match, the least crowded one that
    /// crosses it.
    fn longest_match(
        &self,
        at: usize,
        from: usize,
        held: usize,
        mut found: usize,
    ) -> (usize, usize) {
        let ahead = self.data.len() - at;
        let floor = at.saturating_sub(MAX_DISTANCE);
        let mut best = if held > 0 { held } else { 2 };
        let mut chain = if best >= 32 { 1024 } else { 4096 };
        // `near` heads the chain of the bytes `offset` after the match.
        let (mut near, mut offset) = (from, 0);
        for i in 1..=best - 2 {
            let head = self.head[self.hash(at + i)];
            if head < near {
                (near, offset) = (head, i);
            }
        }
        if best > 2 && near <= floor + offset {
            return (best.min(ahead), found);
        }
        while near < at {
            let start = near - offset;
            let mut length = 0;
            // Only a match that reaches one byte further than the best is worth measuring.
            if self.data.get(at + best) == self.data.get(start + best) {
                length = self.data[at..]
                    .iter()
                    .zip(&self.data[start..])
                    .take(MAX_MATCH)
                    .take_while(|(a, b)| a == b)
                    .count();
            }
            if length > best {
                found = start;
                best = length;
                if length == ahead || length == MAX_MATCH {
                    break;
                }
                if length > 3 && start + length < at {
                    (near, offset) = (start, 0);
                    for i in 0..=length - 3 {
                        let before = self.prev[(start + i) % WINDOW];
                        if before < near {
                            if before <= floor + i {
                                return (best, found);
                            }
                            (near, offset) = (before, i);
                        }
                    }
                    let head = self.head[self.hash(at + length - 4)];
                    if head < near {
                        (near, offset) = (head, length - 4);
                        if near <= floor + offset {
                            break;
                        }
                    }
                    continue;
                }
            }
            chain -= 1;
            near = self.prev[near % WINDOW];
            if chain == 0 || near <= floor + offset {
                break;
            }
        }
        (best.min(ahead), found)
    }

    fn send(&mut self, value: u64, count: usize) {
        self.bits |= value << self.held;
        self.held += count;
        while self.held >= 8 {
            self.out.push(self.bits as u8);
            self.bits >>= 8;
            self.held -= 8;
        }
    }

    fn align(&mut self) {
        self.send(0, (8 - self.held) % 8);
    }

    fn flush_if_full(&mut self, end: usize) {
        if self.symbols.len() == BLOCK_SYMBOLS {
            self.flush(end, false);
        }
    }

    /// Ends the block at `end` in the shortest of the three forms.
    fn flush(&mut self, end: usize, last: bool) {
        let symbols = std::mem::take(&mut self.symbols);
        let block = std::mem::replace(&mut self.start, end);
        let stored = &self.data[block..end];
        let mut literals = [0; 286];
        let mut distances = [0; 30];
        literals[END_OF_BLOCK] = 1;
        let mut extra = 0;
        for (distance, value) in &symbols {
            if *distance == 0 {
                literals[usize::from(*value)] += 1;
            } else {
                let (length, _, a) = length_code(*value);
                let (distance, _, b) = bucket(distance - 1, 2);
                literals[END_OF_BLOCK + 1 + length] += 1;
                distances[distance] += 1;
                extra += a + b;
            }
        }
        let cost = |counts: &[u32], lengths: &[usize]| -> usize {
            counts
                .iter()
                .zip(lengths)
                .map(|(n, l)| *n as usize * l)
                .sum()
        };

        let mut fixed = [8; 288];
        fixed[144..256].fill(9);
        fixed[256..280].fill(7);
        let fixed_bits = cost(&literals, &fixed) + 5 * cost(&distances, &[1; 30]) + extra;

        let literal_lengths = code_lengths(&literals, 15);
        let distance_lengths = code_lengths(&distances, 15);
        let (literal_used, distance_used) =
            (used(&literal_lengths, 257), used(&distance_lengths, 1));
        let packed = [runs(literal_used), runs(distance_used)].concat();
        let mut run_counts = [0; 19];
        for (code, ..) in &packed {
            run_counts[*code] += 1;
        }
        let run_lengths = code_lengths(&run_counts, 7);
        let sent = LENGTH_ORDER.map(|code| run_lengths[code]);
        let sent = used(&sent, 4);
        let tree_bits = 14
            + 3 * sent.len()
            + cost(&run_counts, &run_lengths)
            + packed.iter().map(|(_, _, bits)| bits).sum::<usize>();
        let own_bits = cost(&literals, &literal_lengths)
            + cost(&distances, &distance_lengths)
            + extra
            + tree_bits;

        let bytes = |bits: usize| (bits + 10) / 8;
        let fixed_wins = symbols.is_empty() || bytes(fixed_bits) <= bytes(own_bits);
        let least = bytes(fixed_bits).min(bytes(own_bits));
        if !symbols.is_empty() && block >= self.base && stored.len() + 4 <= least {
            self.send(u64::from(last), 3);
            self.align();
            let length = stored.len() as u16;
            self.out.extend(length.to_le_bytes());
            self.out.extend((!length).to_le_bytes());
            self.out.extend_from_slice(stored);
            return;
        }
        let (literal_codes, distance_codes) = if fixed_wins {
            self.send(u64::from(last) | 1 << 1, 3);
            (codes(&fixed), codes(&[5; 30]))
        } else {
            self.send(u64::from(last) | 2 << 1, 3);
            self.send(literal_used.len() as u64 - 257, 5);
            self.send(distance_used.len() as u64 - 1, 5);
            self.send(sent.len() as u64 - 4, 4);
            for length in sent {
                self.send(*length as u64, 3);
            }
            let run_codes = codes(&run_lengths);
            for (code, value, bits) in packed {
                let (run, length) = run_codes[code];
                self.send(run, length);
                self.send(value as u64, bits);
            }
            (codes(&literal_lengths), codes(&distance_lengths))
        };
        for (distance, value) in symbols {
            if distance == 0 {
                let (code, bits) = literal_codes[usize::from(value)];
                self.send(code, bits);
                continue;
            }
            let (length, length_value, length_bits) = length_code(value);
            let (far, far_value, far_bits) = bucket(distance - 1, 2);
            let (code, bits) = literal_codes[END_OF_BLOCK + 1 + length];
            self.send(code, bits);
            self.send(length_value as u64, length_bits);
            let (code, bits) = distance_codes[far];
            self.send(code, bits);
            self.send(far_value as u64, far_bits);
        }
        let (code, bits) = literal_codes[END_OF_BLOCK];
        self.send(code, bits);
    }
}

/// A square PNG of 3 (RGB) or 4 (RGBA) channels, each scanline under the filter (none, up, sub or Paeth) with the least residue.
pub fn encode(pixels: &[u8], side: usize, channels: usize) -> Vec<u8> {
    let mut scanlines = Vec::new();
    let mut above = vec![0; side * channels];
    for row in pixels.chunks_exact(side * channels) {
        let filtered = |kind: u8| -> (u32, u8, Vec<u8>) {
            let line: Vec<u8> = (0..row.len())
                .map(|i| {
                    let (left, corner) = if i < channels {
                        (0, 0)
                    } else {
                        (row[i - channels], above[i - channels])
                    };
                    row[i].wrapping_sub(predict(kind, left, above[i], corner))
                })
                .collect();
            let residue = line
                .iter()
                .map(|b| u32::from(b.cast_signed().unsigned_abs()));
            (residue.sum(), kind, line)
        };
        let mut best = filtered(0);
        for candidate in [2, 1, 4].map(filtered) {
            if candidate.0 < best.0 {
                best = candidate;
            }
        }
        scanlines.push(best.1);
        scanlines.extend(best.2);
        above.copy_from_slice(row);
    }
    let size = (side as u32).to_be_bytes();
    let header = [
        &size[..],
        &size[..],
        &[8, if channels == 4 { 6 } else { 2 }, 0, 0, 0],
    ]
    .concat();
    let mut out = PNG_SIGNATURE.to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        let mut crc = Crc::new();
        crc.update(kind);
        crc.update(data);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc.sum().to_be_bytes());
    };
    chunk(b"IHDR", &header);
    for part in Deflate::zlib(&scanlines).chunks(1 << 16) {
        chunk(b"IDAT", part);
    }
    chunk(b"IEND", &[]);
    out
}

/// Resamples every row to `size` pixels with a 3-lobed Lanczos window in 22-bit fixed point, and
/// transposes: two calls resize both axes.
fn lanczos(pixels: &[[u8; 4]], width: usize, size: usize) -> Vec<[u8; 4]> {
    let sinc = |x: f64| match x * std::f64::consts::PI {
        0.0 => 1.0,
        x => x.sin() / x,
    };
    let window = |x: f64| {
        if (-3.0..3.0).contains(&x) {
            sinc(x) * sinc(x / 3.0)
        } else {
            0.0
        }
    };
    let step = width as f64 / size as f64;
    let scale = step.max(1.0);
    let mut out = Vec::with_capacity(size * pixels.len() / width);
    for x in 0..size {
        let center = (x as f64 + 0.5) * step;
        let first = (center - 3.0 * scale + 0.5).max(0.0) as usize;
        let last = ((center + 3.0 * scale + 0.5) as usize).min(width);
        let weights: Vec<f64> = (first..last)
            .map(|i| window((i as f64 - center + 0.5) * (1.0 / scale)))
            .collect();
        let total: f64 = weights.iter().sum();
        let fixed: Vec<i32> = weights
            .iter()
            .map(|w| (w / total * f64::from(1 << 22)).round() as i32)
            .collect();
        for row in pixels.chunks_exact(width) {
            out.push(std::array::from_fn(|band| {
                let sum: i32 = row[first..last]
                    .iter()
                    .zip(&fixed)
                    .map(|(pixel, weight)| i32::from(pixel[band]) * weight)
                    .sum();
                ((sum + (1 << 21)) >> 22).clamp(0, 255) as u8
            }));
        }
    }
    out
}

/// `v / 255`, rounded.
pub fn div255(v: u32) -> u32 {
    let v = v + 128;
    ((v >> 8) + v) >> 8
}

/// The pixels of an image `width` wide as a `size` square, resampled as Pillow does.
pub fn resize(mut pixels: Vec<[u8; 4]>, width: usize, size: usize) -> Vec<[u8; 4]> {
    let height = pixels.len() / width;
    if (width, height) == (size, size) {
        return pixels;
    }
    // Resampled with premultiplied alpha.
    for [rgb @ .., alpha] in &mut pixels {
        for c in rgb {
            *c = div255(u32::from(*c) * u32::from(*alpha)) as u8;
        }
    }
    // The axis order shows in the rounding: Pillow takes the height first where that saves work.
    let transpose = |pixels: &[[u8; 4]], width: usize| -> Vec<[u8; 4]> {
        let columns = (0..width).flat_map(|x| pixels.iter().skip(x).step_by(width));
        columns.copied().collect()
    };
    let mut out = if height > size.max((2 * width).saturating_sub(size)) {
        let tall = lanczos(&transpose(&pixels, width), height, size);
        transpose(&lanczos(&tall, width, size), size)
    } else {
        lanczos(&lanczos(&pixels, width, size), height, size)
    };
    for [rgb @ .., alpha] in &mut out {
        if *alpha > 0 {
            for c in rgb {
                *c = (u32::from(*c) * 255 / u32::from(*alpha)).min(255) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use sha2::Digest;

    /// Bytes that no pattern of the packer or the resampler can guess.
    fn noise(count: usize) -> Vec<u8> {
        let mut state = 1u32;
        let mut step = || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345) & 0x7FFF_FFFF;
            (state >> 16) as u8
        };
        (0..count).map(|_| step()).collect()
    }

    /// The digest is of zlib-ng's own output: repeats, a flat run and noise it stores unpacked.
    #[test]
    fn packs_as_zlib_ng_does() {
        let noise = noise(120_000);
        let digits = |bytes: &[u8]| -> Vec<u8> { bytes.iter().map(|b| b % 5).collect() };
        let data = [
            digits(&noise),
            vec![0; 70_000],
            noise[..90_000].to_vec(),
            digits(&noise[50..40_000]),
        ]
        .concat();
        let packed = Deflate::zlib(&data);
        let mut back = Vec::new();
        ZlibDecoder::new(&packed[..])
            .read_to_end(&mut back)
            .unwrap();
        assert!(back == data);
        let digest = sha2::Sha256::digest(&packed);
        assert_eq!(
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            "dd8d77e31f5bb4b61729ddced2b807bc31a1c99fcdc2a02048c943368ae1b786"
        );
    }

    /// The wanted pixels are Pillow's; the first image needs its height resampled first.
    #[test]
    fn resamples_as_pillow_does() {
        for (width, height, want) in [
            (3, 9, "9b3bb9673db695b638da7ec57abe7283bf4b9ca5a977556b7a97164f8d646870ba817b74eb56565b9a869a705cb8cd9b6bc774a26a6f6fa0426f87a920bd9db4"),
            (9, 3, "6de8d0c23daea7cf1d882469dd6031627db0b29679877793986b6e618e8b785dd27082669264737c897075913db1a481ffa29366528baca33e8150c545a88ea6"),
        ] {
            let pixels = noise(width * height * 4).as_chunks().0.to_vec();
            let have = resize(pixels, width, 4).concat();
            let have: String = have.iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(have, want, "{width}x{height}");
        }
        let square = noise(64).as_chunks().0.to_vec();
        assert_eq!(resize(square.clone(), 4, 4), square);
    }

    pub fn png(
        depth: u8,
        kind: u8,
        size: [u8; 2],
        extra: &[(&[u8], &[u8])],
        lines: &[u8],
    ) -> Vec<u8> {
        let header = [0, 0, 0, size[0], 0, 0, 0, size[1], depth, kind, 0, 0, 0];
        let packed = Deflate::zlib(lines);
        let chunks = [&[(&b"IHDR"[..], &header[..])], extra, &[(b"IDAT", &packed)]].concat();
        let mut out = PNG_SIGNATURE.to_vec();
        for (name, data) in chunks {
            let mut crc = Crc::new();
            crc.update(name);
            crc.update(data);
            out.extend((data.len() as u32).to_be_bytes());
            out.extend([name, data, &crc.sum().to_be_bytes()].concat());
        }
        out
    }

    #[test]
    fn reads_grey_and_indexed_icons() {
        let grey = png(8, 0, [2, 2], &[], &[0, 7, 9, 2, 1, 1]);
        let want = [7, 9, 8, 10].map(|l| [l, l, l, 255]).to_vec();
        assert_eq!(decode(&grey), Some((want, 2)));
        let grey_alpha = png(8, 4, [2, 1], &[], &[1, 7, 50, 2, 10]);
        let want = vec![[7, 7, 7, 50], [9, 9, 9, 60]];
        assert_eq!(decode(&grey_alpha), Some((want, 2)));
        let palette: &[(&[u8], &[u8])] = &[(b"PLTE", &[1, 2, 3, 4, 5, 6]), (b"tRNS", &[9])];
        let indexed = png(2, 3, [3, 1], palette, &[0, 0b0100_0100]);
        let want = vec![[4, 5, 6, 255], [1, 2, 3, 9], [4, 5, 6, 255]];
        assert_eq!(decode(&indexed), Some((want, 3)));
        assert_eq!(decode(&png(16, 0, [1, 1], &[], &[0, 1, 2])), None);
        let mut damaged = grey.clone();
        damaged[45] ^= 1;
        assert_eq!(decode(&damaged), None);
    }
}
