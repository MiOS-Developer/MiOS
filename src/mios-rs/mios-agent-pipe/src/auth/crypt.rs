// AI-hint: Checks a password against a stored crypt(3) hash without the C library: the sha512-crypt MiOS writes and the yescrypt of a login on this machine.
// AI-related: src/mios-rs/mios-agent-pipe/src/auth.rs, usr/lib/mios/mios_credentials.py
use super::same;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256, Sha512};

const ALPHABET: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// crypt(3) refuses a longer password, whatever the hash.
const PASSWORD_MAX_BYTES: usize = 511;

/// Whether the stored hash is the one of this password.
pub(super) fn crypt_accepts(password: &str, stored: &str) -> bool {
    if password.len() > PASSWORD_MAX_BYTES {
        return false; // anybody may send one, and the work grows with the square of its length
    }
    let password = password.as_bytes();
    let made = match stored.get(..3) {
        Some("$6$") => sha512_crypt(password, stored),
        Some("$y$") => yescrypt(password, stored),
        _ => None,
    };
    if made.is_none() && stored.starts_with('$') {
        crate::warning!("sign-in: a stored password hash has a form that cannot be checked");
    }
    made.is_some_and(|hash| same(&hash, stored))
}

/// `crypt(password, setting)` for a `$6$` setting; None for any other or a bad one.
fn sha512_crypt(password: &[u8], setting: &str) -> Option<String> {
    let rest = setting.strip_prefix("$6$")?;
    let (rounds, prefix, rest) = match rest.strip_prefix("rounds=") {
        Some(rest) => {
            let (rounds, rest) = rest.split_once('$')?;
            let number: u32 = rounds.parse().ok()?;
            let plain = number.to_string() == rounds && (1000..=999_999_999).contains(&number);
            (plain.then_some(number)?, format!("rounds={number}$"), rest)
        }
        None => (5000, String::new(), rest),
    };
    let salt = rest.split('$').next()?;
    let salt = salt.get(..16).unwrap_or(salt);
    let sha = |parts: &[&[u8]]| -> [u8; 64] {
        let mut sha = Sha512::new();
        parts.iter().for_each(|part| sha.update(part));
        sha.finalize().into()
    };
    let stretch = |digest: [u8; 64], length| -> Vec<u8> {
        digest.iter().copied().cycle().take(length).collect()
    };
    let second = sha(&[password, salt.as_bytes(), password]);
    let mut first = Sha512::new();
    first.update(password);
    first.update(salt);
    first.update(stretch(second, password.len()));
    let mut bits = password.len();
    while bits > 0 {
        first.update(if bits & 1 == 1 { &second[..] } else { password });
        bits >>= 1;
    }
    let mut digest: [u8; 64] = first.finalize().into();
    let p = stretch(sha(&vec![password; password.len()]), password.len());
    let times = 16 + usize::from(digest[0]);
    let s = stretch(sha(&vec![salt.as_bytes(); times]), salt.len());
    for round in 0..rounds {
        let (odd, three, seven) = (round % 2 == 1, round % 3 != 0, round % 7 != 0);
        digest = sha(&[
            if odd { &p } else { &digest },
            if three { &s } else { &[] },
            if seven { &p } else { &[] },
            if odd { &digest } else { &p },
        ]);
    }
    const LETTERS: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut text = format!("$6${prefix}{salt}$");
    let mut put = |mut bits: u32, letters| {
        for _ in 0..letters {
            text.push(LETTERS[(bits & 63) as usize] as char);
            bits >>= 6;
        }
    };
    for at in 0..21 {
        let mut three = [at, at + 21, at + 42];
        three.rotate_left(at % 3);
        let bits = three
            .iter()
            .fold(0, |bits, at| bits << 8 | u32::from(digest[*at]));
        put(bits, 4);
    }
    put(digest[63].into(), 2);
    Some(text)
}

// ---- yescrypt ----------------------------------------------------------------------------------
//
// Only what libcrypt writes: the default flavour "j", one thread, no extra time, no ROM. Names and order follow the
// reference implementation. Blocks are kept in its shuffled word order.

/// 64 bytes.
type Block = [u32; 16];
/// Entries of one of the three S-boxes, each entry two words.
const SBOX: usize = 512;

/// `crypt(password, setting)` for a `$y$j` setting; None for any other or a bad one.
fn yescrypt(password: &[u8], setting: &str) -> Option<String> {
    let (params, rest) = setting.strip_prefix("$y$j")?.split_once('$')?;
    let salt = rest.split('$').next()?;
    let digit = |c: &u8| ALPHABET.iter().position(|have| have == c);
    let digits: Vec<_> = params.bytes().map(|c| digit(&c)).collect::<Option<_>>()?;
    let [log, r] = digits[..] else { return None };
    let (log, r) = (log + 1, r + 1);
    if !(10..=18).contains(&log) || r > 48 {
        return None; // 18 is the most libcrypt itself writes
    }
    let mut bytes = Vec::new();
    for group in salt.as_bytes().chunks(4) {
        let mut value = 0;
        for (at, c) in group.iter().enumerate() {
            value |= digit(c)? << (6 * at);
        }
        let whole = group.len() * 6 / 8;
        if whole == 0 || value >> (8 * whole) != 0 {
            return None;
        }
        bytes.extend_from_slice(&value.to_le_bytes()[..whole]);
    }
    let n = 1 << log;
    let mut key = password.to_vec();
    if n * r >= 0x20000 {
        key = derive(&key, &bytes, n >> 6, r, true).to_vec();
    }
    let hash = derive(&key, &bytes, n, r, false);
    let mut text = format!("$y$j{params}${salt}$");
    for group in hash.chunks(3) {
        let value = (0..)
            .zip(group)
            .fold(0, |all, (at, byte)| all | usize::from(*byte) << (8 * at));
        text.extend((0..=group.len()).map(|at| ALPHABET[value >> (6 * at) & 63] as char));
    }
    Some(text)
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut short = [0; 64];
    match key.len() {
        ..=64 => short[..key.len()].copy_from_slice(key),
        _ => short[..32].copy_from_slice(&Sha256::digest(key)),
    }
    let mut mac = Hmac::<Sha256>::new(&short.into());
    parts.iter().for_each(|part| mac.update(part));
    mac.finalize().into_bytes().into()
}

/// PBKDF2 with one round.
fn pbkdf2(key: &[u8], salt: &[u8], length: usize) -> Vec<u8> {
    let blocks = (1..=length.div_ceil(32) as u32).map(|at| hmac(key, &[salt, &at.to_be_bytes()]));
    blocks.flatten().take(length).collect()
}

/// `yescrypt_kdf_body`
fn derive(password: &[u8], salt: &[u8], n: usize, r: usize, prehash: bool) -> [u8; 32] {
    let name: &[u8] = if prehash {
        b"yescrypt-prehash"
    } else {
        b"yescrypt"
    };
    let mut bytes = pbkdf2(&hmac(name, &[password]), salt, 128 * r);
    let mut x: Vec<Block> = bytes.as_chunks().0.iter().map(shuffled).collect();

    let mut small = x[..2].to_vec();
    let boxes = fill(&mut small, 96, &mut None);
    x[..2].copy_from_slice(&small);
    let key = hmac(&plain(&x[2 * r - 1..]), &[&bytes[..32]]);
    let words: Vec<[u32; 2]> = {
        let words = boxes.concat().concat();
        words.as_chunks().0.to_vec()
    };
    let mut sboxes = Some(Sboxes {
        words,
        at: [2 * SBOX, SBOX, 0],
        written: 0,
    });
    let mut v = fill(&mut x, n, &mut sboxes);
    for _ in 0..n.div_ceil(3).next_multiple_of(2) {
        let row = &mut v[low(&x) as usize & (n - 1)];
        xor(&mut x, row);
        row.copy_from_slice(&x);
        mix(&mut x, &mut sboxes);
    }

    bytes = plain(&x);
    let made = hmac(&key, &[&bytes, &1u32.to_be_bytes()]);
    match prehash {
        true => made,
        false => Sha256::digest(hmac(&made, &[b"Client Key"])).into(),
    }
}

fn shuffled(bytes: &[u8; 64]) -> Block {
    std::array::from_fn(|i| {
        let at = 4 * (i * 5 % 16);
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    })
}

fn plain(blocks: &[Block]) -> Vec<u8> {
    let words =
        |block: &Block| std::array::from_fn::<_, 16, _>(|i| block[i * 13 % 16].to_le_bytes());
    blocks.iter().flat_map(words).flatten().collect()
}

/// The low word of `integerify`; no table here has 2^32 rows.
fn low(x: &[Block]) -> u32 {
    x[x.len() - 1][0]
}

fn xor(x: &mut [Block], with: &[Block]) {
    for (to, from) in x.iter_mut().flatten().zip(with.iter().flatten()) {
        *to ^= from;
    }
}

/// `smix1`: the table of the `n` states `x` goes through. With S-boxes earlier rows go back in.
fn fill(x: &mut Vec<Block>, n: usize, sboxes: &mut Option<Sboxes>) -> Vec<Vec<Block>> {
    let mut v: Vec<Vec<Block>> = Vec::with_capacity(n);
    for i in 0..n {
        v.push(x.clone());
        if sboxes.is_some() && i > 1 {
            let half = 1 << i.ilog2();
            let row = (low(x) as usize & (half - 1)) + i - half;
            xor(x, &v[row]);
        }
        mix(x, sboxes);
    }
    v
}

/// `blockmix_pwxform`, or `blockmix_salsa8` without S-boxes.
fn mix(x: &mut Vec<Block>, sboxes: &mut Option<Sboxes>) {
    let mut last = x[x.len() - 1];
    for block in x.iter_mut() {
        xor(std::slice::from_mut(&mut last), std::slice::from_ref(block));
        match sboxes {
            Some(sboxes) => sboxes.pwxform(&mut last),
            None => salsa20(&mut last, 8),
        }
        *block = last;
    }
    if sboxes.is_some() {
        x.last_mut().into_iter().for_each(|block| salsa20(block, 2));
    } else {
        let odd = x.iter().skip(1).step_by(2);
        *x = x.iter().step_by(2).chain(odd).copied().collect();
    }
}

struct Sboxes {
    words: Vec<[u32; 2]>,
    /// Where S0, S1 and S2 begin.
    at: [usize; 3],
    written: usize,
}

impl Sboxes {
    fn pwxform(&mut self, block: &mut Block) {
        let [s0, s1, s2] = self.at;
        for round in 0..6 {
            for lane in block.as_chunks_mut::<4>().0 {
                let pick = |word: u32| (word & 0xff0) as usize / 8;
                let (p0, p1) = (s0 + pick(lane[0]), s1 + pick(lane[1]));
                for (k, pair) in lane.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let wide = |[low, high]: [u32; 2]| u64::from(high) << 32 | u64::from(low);
                    let product = u64::from(pair[0]) * u64::from(pair[1]);
                    let x =
                        product.wrapping_add(wide(self.words[p0 + k])) ^ wide(self.words[p1 + k]);
                    (pair[0], pair[1]) = (x as u32, (x >> 32) as u32);
                    if (1..5).contains(&round) {
                        self.words[s2 + self.written] = [pair[0], pair[1]];
                        self.written += 1;
                    }
                }
            }
        }
        self.at = [s2, s0, s1];
        self.written %= SBOX;
    }
}

fn salsa20(block: &mut Block, rounds: usize) {
    let mut x: Block = std::array::from_fn(|i| block[i * 13 % 16]);
    let mut quarter = |a: usize, b: usize, c: usize, d: usize| {
        x[b] ^= x[a].wrapping_add(x[d]).rotate_left(7);
        x[c] ^= x[b].wrapping_add(x[a]).rotate_left(9);
        x[d] ^= x[c].wrapping_add(x[b]).rotate_left(13);
        x[a] ^= x[d].wrapping_add(x[c]).rotate_left(18);
    };
    for _ in 0..rounds / 2 {
        for [a, b, c, d] in [[0, 4, 8, 12], [5, 9, 13, 1], [10, 14, 2, 6], [15, 3, 7, 11]] {
            quarter(a, b, c, d);
        }
        for [a, b, c, d] in [[0, 1, 2, 3], [5, 6, 7, 4], [10, 11, 8, 9], [15, 12, 13, 14]] {
            quarter(a, b, c, d);
        }
    }
    for (i, word) in block.iter_mut().enumerate() {
        *word = word.wrapping_add(x[i * 5 % 16]);
    }
}
