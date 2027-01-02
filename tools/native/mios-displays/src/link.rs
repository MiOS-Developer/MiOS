// AI-hint: Pure link model for mios-displays -- reads a display's EDID (timings, TMDS and FRL limits, deep color, HDR static metadata) and answers whether one timing, bit depth and encoding fit one link together. Never infers a combination from separate maxima.
// AI-related: tools/native/mios-displays/src/main.rs (`link`), usr/share/doc/mios/framerate.md
// AI-functions: Sink::from_edid, Link::fits, Link::best_bpc, proven_source, dp_links, options, report

use serde_json::{json, Value};

/// The TMDS character rate HDMI 2.0 defines as its highest. FRL replaces TMDS above it.
const TMDS_SPEC_KHZ: u64 = 600_000;
const DEPTHS: [u8; 4] = [16, 12, 10, 8];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub clock_khz: u64,
    pub width: u32,
    pub height: u32,
    /// Refresh in thousandths of a hertz.
    pub mhz: u64,
}

impl Timing {
    fn new(clock_khz: u64, width: u32, hblank: u32, height: u32, vblank: u32) -> Option<Timing> {
        let total = u64::from(width + hblank) * u64::from(height + vblank);
        (clock_khz > 0 && width > 0 && height > 0).then(|| Timing {
            clock_khz,
            width,
            height,
            mhz: (clock_khz * 1_000_000 + total / 2) / total,
        })
    }
    pub fn hz(&self) -> f64 {
        self.mhz as f64 / 1000.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// RGB or YCbCr 4:4:4: three full samples for each pixel.
    Full,
    /// Two samples for each pixel. HDMI carries it in a fixed 24-bit container up to 12 bits.
    Ycbcr422,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Tmds {
        max_khz: u64,
    },
    /// HDMI 2.1 fixed rate link, 16b/18b coded.
    Frl {
        mbps_per_lane: u64,
        lanes: u64,
    },
    /// DisplayPort, over its own plug or USB-C. 128b/132b coded from 10 Gbit/s a lane, 8b/10b below.
    Dp {
        mbps_per_lane: u64,
        lanes: u64,
    },
}

impl Link {
    /// Kilobits for each second the picture needs, and the kilobits the link carries. Blanking counts on both sides.
    /// Display stream compression is not assumed.
    fn demand(&self, t: &Timing, bpc: u8, enc: Encoding) -> (u64, u64) {
        let b = u64::from(bpc);
        let bits = match enc {
            Encoding::Full => 3 * b,
            Encoding::Ycbcr422 if matches!(self, Link::Dp { .. }) => 2 * b,
            Encoding::Ycbcr422 => 24.max(2 * b),
        };
        let have = match *self {
            Link::Tmds { max_khz } => max_khz * 24,
            Link::Frl {
                mbps_per_lane,
                lanes,
            } => mbps_per_lane * lanes * 1000 * 16 / 18,
            Link::Dp {
                mbps_per_lane,
                lanes,
            } if mbps_per_lane >= 10_000 => mbps_per_lane * lanes * 1000 * 128 / 132,
            Link::Dp {
                mbps_per_lane,
                lanes,
            } => mbps_per_lane * lanes * 800,
        };
        (t.clock_khz * bits, have)
    }
    pub fn fits(&self, t: &Timing, bpc: u8, enc: Encoding) -> bool {
        let (need, have) = self.demand(t, bpc, enc);
        need <= have
    }
    /// The deepest picture this link carries at this timing that the display accepts.
    pub fn best_bpc(&self, t: &Timing, sink: &Sink, enc: Encoding) -> Option<u8> {
        DEPTHS.into_iter().find(|d| {
            let accepted = match enc {
                Encoding::Full => *d <= sink.max_bpc,
                Encoding::Ycbcr422 => sink.ycbcr_422 && *d <= sink.max_bpc.min(12),
            };
            accepted && self.fits(t, *d, enc)
        })
    }
    fn to_json(self) -> Value {
        match self {
            Link::Tmds { max_khz } => json!({"kind":"tmds","max_mhz":max_khz as f64 / 1000.0}),
            Link::Frl {
                mbps_per_lane,
                lanes,
            } => json!({"kind":"frl","gbps":(mbps_per_lane * lanes) as f64 / 1000.0}),
            Link::Dp {
                mbps_per_lane,
                lanes,
            } => {
                json!({"kind":"displayport","gbps":(mbps_per_lane * lanes) as f64 / 1000.0,"lanes":lanes})
            }
        }
    }
}

/// What the display says about itself. A field it leaves out stays at the lowest value HDMI guarantees.
#[derive(Debug, Clone, PartialEq)]
pub struct Sink {
    pub timings: Vec<Timing>,
    /// Timings named by a video code. Only these may also travel as YCbCr 4:2:0, at half the clock.
    pub coded: Vec<Timing>,
    pub max_bpc: u8,
    pub tmds_khz: u64,
    pub frl: Option<Link>,
    pub ycbcr_422: bool,
    pub pq: bool,
    pub bt2020_rgb: bool,
    /// Desired content peak in nits. A mastering hint, not a measured panel peak.
    pub peak_nits: Option<f64>,
}

fn le16(b: &[u8]) -> u32 {
    u32::from(b[0]) | u32::from(b[1]) << 8
}

fn detailed(d: &[u8]) -> Option<Timing> {
    let hi = |v: u8| u32::from(v >> 4) << 8;
    let lo = |v: u8| u32::from(v & 15) << 8;
    Timing::new(
        u64::from(le16(d)) * 10,
        u32::from(d[2]) | hi(d[4]),
        u32::from(d[3]) | lo(d[4]),
        u32::from(d[5]) | hi(d[7]),
        u32::from(d[6]) | lo(d[7]),
    )
}

/// DisplayID type I (10 kHz steps) and type VII (1 kHz steps) share one layout.
fn display_id_timing(d: &[u8], step_khz: u64) -> Option<Timing> {
    let clock = u64::from(le16(d)) | u64::from(d[2]) << 16;
    Timing::new(
        (clock + 1) * step_khz,
        le16(&d[4..]) + 1,
        le16(&d[6..]) + 1,
        le16(&d[12..]) + 1,
        le16(&d[14..]) + 1,
    )
}

/// The CTA-861 timing behind a video code. Interlaced and unusual codes are left out rather than guessed.
fn cta_timing(code: u8) -> Option<Timing> {
    // Bit 7 marks a native mode for the first 64 codes.
    let vic = if (129..=192).contains(&code) {
        code & 127
    } else {
        code
    };
    let (mhz_x100, width, htotal, height, vtotal) = match vic {
        4 => (7425, 1280, 1650, 720, 750),
        19 => (7425, 1280, 1980, 720, 750),
        47 => (14850, 1280, 1650, 720, 750),
        16 | 76 => (14850, 1920, 2200, 1080, 1125),
        31 => (14850, 1920, 2640, 1080, 1125),
        32 => (7425, 1920, 2750, 1080, 1125),
        33 => (7425, 1920, 2640, 1080, 1125),
        34 => (7425, 1920, 2200, 1080, 1125),
        63 => (29700, 1920, 2200, 1080, 1125),
        64 => (29700, 1920, 2640, 1080, 1125),
        93 | 103 => (29700, 3840, 5500, 2160, 2250),
        94 | 104 => (29700, 3840, 5280, 2160, 2250),
        95 | 105 => (29700, 3840, 4400, 2160, 2250),
        96 | 106 => (59400, 3840, 5280, 2160, 2250),
        97 | 107 => (59400, 3840, 4400, 2160, 2250),
        98 => (29700, 4096, 5500, 2160, 2250),
        99 => (29700, 4096, 5280, 2160, 2250),
        100 => (29700, 4096, 4400, 2160, 2250),
        101 => (59400, 4096, 5280, 2160, 2250),
        102 => (59400, 4096, 4400, 2160, 2250),
        117 | 119 => (118800, 3840, 5280, 2160, 2250),
        118 | 120 => (118800, 3840, 4400, 2160, 2250),
        _ => return None,
    };
    Timing::new(
        mhz_x100 * 10,
        width,
        htotal - width,
        height,
        vtotal - height,
    )
}

/// The trained DisplayPort link and the best one the display accepts, from its DPCD registers (0x000, 0x100 and 0x2200
/// blocks). A trained link has passed through the source, the cable and the display, so it is the proof for all three.
pub fn dp_links(caps: &[u8], status: &[u8], extended: &[u8]) -> (Option<Link>, Option<Link>) {
    let rate = |v: u8| match v {
        0x01 => 10_000,
        0x02 => 20_000,
        0x04 => 13_500,
        v => u64::from(v) * 270,
    };
    let link = |v: Option<&u8>, lanes: Option<&u8>| {
        let (r, n) = (rate(*v?), u64::from(lanes? & 31));
        (r > 0 && matches!(n, 1 | 2 | 4)).then_some(Link::Dp {
            mbps_per_lane: r,
            lanes: n,
        })
    };
    let has_extended = caps.get(14).is_some_and(|v| v & 0x80 != 0);
    let max = if has_extended {
        extended.get(1)
    } else {
        caps.get(1)
    };
    (link(status.first(), status.get(1)), link(max, caps.get(2)))
}

impl Sink {
    pub fn from_edid(edid: &[u8]) -> Result<Sink, String> {
        if edid.len() < 128
            || !edid.len().is_multiple_of(128)
            || edid[..8] != [0, 255, 255, 255, 255, 255, 255, 0]
        {
            return Err("not an EDID".into());
        }
        if edid
            .chunks(128)
            .any(|b| b.iter().fold(0u8, |a, v| a.wrapping_add(*v)) != 0)
        {
            return Err("EDID checksum mismatch".into());
        }
        let mut s = Sink {
            timings: [54, 72, 90, 108]
                .iter()
                .filter_map(|i| detailed(&edid[*i..]))
                .collect(),
            coded: Vec::new(),
            max_bpc: 8,
            tmds_khz: 165_000,
            frl: None,
            ycbcr_422: false,
            pq: false,
            bt2020_rgb: false,
            peak_nits: None,
        };
        for block in edid.chunks(128).skip(1) {
            match block[0] {
                0x02 => s.cta(block),
                0x70 => s.display_id(block),
                _ => {}
            }
        }
        let mut seen = Vec::new();
        s.timings.retain(|t| {
            let new = !seen.contains(t);
            seen.push(*t);
            new
        });
        Ok(s)
    }

    fn cta(&mut self, b: &[u8]) {
        self.ycbcr_422 |= b[3] & 0x10 != 0;
        let end = usize::from(b[2]).min(127);
        let mut i = 4;
        while i < end {
            let (tag, len) = (b[i] >> 5, usize::from(b[i] & 31));
            let Some(p) = b.get(i + 1..i + 1 + len).filter(|_| i + 1 + len <= end) else {
                break;
            };
            match (tag, p) {
                (2, codes) => {
                    self.coded
                        .extend(codes.iter().filter_map(|c| cta_timing(*c)));
                    self.timings.extend_from_slice(&self.coded);
                }
                (3, [0x03, 0x0c, 0x00, _, _, rest @ ..]) => {
                    let deep = rest.first().copied().unwrap_or(0);
                    let depth = [(0x40, 16), (0x20, 12), (0x10, 10)];
                    if let Some((_, d)) = depth.iter().find(|(bit, _)| deep & bit != 0) {
                        self.max_bpc = self.max_bpc.max(*d);
                    }
                    if let Some(v) = rest.get(1).filter(|v| **v > 0) {
                        self.tmds_khz = self.tmds_khz.max(u64::from(*v) * 5000);
                    }
                }
                (3, [0xd8, 0x5d, 0xc4, _, rate, _, rest @ ..]) => {
                    self.tmds_khz = self.tmds_khz.max(u64::from(*rate) * 5000);
                    self.frl = match rest.first().map_or(0, |v| v >> 4) {
                        1 => Some((3000, 3)),
                        2 => Some((6000, 3)),
                        3 => Some((6000, 4)),
                        4 => Some((8000, 4)),
                        5 => Some((10000, 4)),
                        6 => Some((12000, 4)),
                        _ => None,
                    }
                    .map(|(mbps_per_lane, lanes)| Link::Frl {
                        mbps_per_lane,
                        lanes,
                    });
                }
                (7, [0x05, color, ..]) => self.bt2020_rgb = color & 0x80 != 0,
                (7, [0x06, eotf, _, rest @ ..]) => {
                    self.pq = eotf & 4 != 0;
                    self.peak_nits = rest
                        .first()
                        .filter(|v| **v > 0)
                        .map(|v| 50.0 * (f64::from(*v) / 32.0).exp2());
                }
                _ => {}
            }
            i += 1 + len;
        }
        let mut i = usize::from(b[2]);
        while (4..=109).contains(&i) {
            match detailed(&b[i..]) {
                Some(t) => self.timings.push(t),
                None => break,
            }
            i += 18;
        }
    }

    fn display_id(&mut self, b: &[u8]) {
        let end = (5 + usize::from(b[2])).min(126);
        let mut i = 5;
        while i + 3 <= end {
            let (tag, len) = (b[i], usize::from(b[i + 2]));
            let Some(p) = b.get(i + 3..i + 3 + len).filter(|_| i + 3 + len <= end) else {
                break;
            };
            if tag == 0 && len == 0 {
                break;
            }
            let step = match tag {
                0x03 => 10,
                0x22 => 1,
                _ => 0,
            };
            if step > 0 {
                let found = p
                    .as_chunks::<20>()
                    .0
                    .iter()
                    .filter_map(|d| display_id_timing(d, step));
                self.timings.extend(found);
            }
            i += 3 + len;
        }
    }
}

/// The link the source is known to drive. The kernel drops every mode its output cannot clock, so a listed mode above
/// the TMDS limit proves the fixed rate link. A coded timing counts only when it is above the limit at 4:2:0 too,
/// because the kernel lists 4K at 120 Hz on a TMDS output that way. Without proof only TMDS is claimed.
pub fn proven_source(sink: &Sink, listed: impl Fn(&Timing) -> bool) -> Link {
    let tmds = sink.tmds_khz.min(TMDS_SPEC_KHZ);
    let lowest_khz = |t: &Timing| {
        let coded = sink
            .coded
            .iter()
            .any(|c| (c.width, c.height) == (t.width, t.height) && c.mhz.abs_diff(t.mhz) < 200);
        if coded {
            t.clock_khz / 2
        } else {
            t.clock_khz
        }
    };
    sink.frl
        .filter(|_| {
            sink.timings
                .iter()
                .any(|t| lowest_khz(t) > tmds && listed(t))
        })
        .unwrap_or(Link::Tmds { max_khz: tmds })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Choice {
    pub timing: Timing,
    pub bpc: u8,
    /// No other choice is at least as good in resolution, refresh and depth together.
    pub best: bool,
}

/// Every mode the system offers that fits the link at full chroma, each with the deepest picture it carries there.
/// Larger pictures come first, then faster ones.
pub fn options(sink: &Sink, source: Link, listed: impl Fn(&Timing) -> bool) -> Vec<Choice> {
    let mut out: Vec<Choice> = Vec::new();
    for t in sink.timings.iter().filter(|t| listed(t)) {
        let Some(bpc) = source.best_bpc(t, sink, Encoding::Full) else {
            continue;
        };
        // Two timings for one mode: the one that leaves room for more depth.
        match out.iter_mut().find(|c| {
            (c.timing.width, c.timing.height) == (t.width, t.height)
                && c.timing.mhz.abs_diff(t.mhz) < 50
        }) {
            Some(c) if c.bpc >= bpc => {}
            Some(c) => (c.timing, c.bpc) = (*t, bpc),
            None => out.push(Choice {
                timing: *t,
                bpc,
                best: false,
            }),
        }
    }
    let rank = |c: &Choice| (pixels(&c.timing), c.timing.mhz, c.bpc);
    let all = out.clone();
    for c in &mut out {
        let (p, m, b) = rank(c);
        c.best = !all
            .iter()
            .map(rank)
            .any(|(q, n, d)| q >= p && n >= m && d >= b && (q, n, d) != (p, m, b));
    }
    out.sort_by_key(|c| std::cmp::Reverse(rank(c)));
    out
}

fn pixels(t: &Timing) -> u64 {
    u64::from(t.width) * u64::from(t.height)
}

fn choices_json(sink: &Sink, choices: &[Choice]) -> Value {
    choices
        .iter()
        .map(|c| {
            json!({"width":c.timing.width,"height":c.timing.height,"refresh_hz":c.timing.hz(),"bpc":c.bpc,
                "chroma":"4:4:4","hdr_pq":sink.pq && c.bpc >= 10,"bt2020":sink.bt2020_rgb && c.bpc >= 10,"best":c.best})
        })
        .collect()
}

/// Every advertised timing with the depth that fits it, over the proven link and over the best link the display has.
/// `trained` is the DisplayPort link in use and the display's best one; without it the connector is HDMI.
pub fn report(
    sink: &Sink,
    trained: Option<(Link, Option<Link>)>,
    between: &[Timing],
    listed: impl Fn(&Timing) -> bool,
) -> Value {
    let source = trained.map_or_else(|| proven_source(sink, &listed), |(now, _)| now);
    let best = trained.map_or_else(
        || {
            sink.frl.unwrap_or(Link::Tmds {
                max_khz: sink.tmds_khz,
            })
        },
        |(now, max)| max.unwrap_or(now),
    );
    let cable = if trained.is_some() {
        json!({"detected":true,"basis":"the link trained through it at the rate shown"})
    } else {
        json!({"detected":false,"basis":"HDMI cables do not report their rating"})
    };
    // Only for the choices: a mode MiOS adds says nothing about what the source was proven to drive.
    let mut offered = sink.clone();
    offered.timings.extend_from_slice(between);
    let choices = options(&offered, source, |t| between.contains(t) || listed(t));
    let timings: Vec<Value> = sink
        .timings
        .iter()
        .map(|t| {
            json!({"width":t.width,"height":t.height,"refresh_hz":t.hz(),"pixel_clock_mhz":t.clock_khz as f64 / 1000.0,
                "listed_by_kernel":listed(t),"full_chroma_bpc":source.best_bpc(t, sink, Encoding::Full),
                "ycbcr_422_bpc":source.best_bpc(t, sink, Encoding::Ycbcr422),
                "display_link_full_chroma_bpc":best.best_bpc(t, sink, Encoding::Full)})
        })
        .collect();
    json!({"version":1,"basis":"edid-and-link-arithmetic","measured_wire_depth":null,"compression_assumed":false,
        "source_link":source.to_json(),"display_link":best.to_json(),"display_max_bpc":sink.max_bpc,
        "cable":cable,"options":choices_json(sink, &choices),
        "pq":sink.pq,"bt2020_rgb":sink.bt2020_rgb,"desired_content_peak_nits":sink.peak_nits,"timings":timings})
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRL48: Link = Link::Frl {
        mbps_per_lane: 12000,
        lanes: 4,
    };

    fn seal(b: &mut [u8]) {
        b[127] = 0u8.wrapping_sub(b[..127].iter().fold(0u8, |a, v| a.wrapping_add(*v)));
    }

    /// A made-up display with the timings of a 1440p 240 Hz panel: HDMI 2.1 at 48 Gbit/s, 12-bit, PQ.
    fn edid() -> Vec<u8> {
        let mut e = vec![0u8; 384];
        e[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
        e[126] = 2;
        let c = &mut e[128..256];
        let blocks: [&[u8]; 4] = [
            &[0x67, 0x03, 0x0c, 0, 0x10, 0, 0xb8, 0x44],
            &[0x67, 0xd8, 0x5d, 0xc4, 1, 0x78, 0x80, 0x63],
            &[0xe3, 0x05, 0xc0, 0],
            &[0xe6, 0x06, 0x05, 1, 0x73, 0x33, 0x0a],
        ];
        let data = blocks.concat();
        c[0] = 2;
        c[1] = 3;
        c[2] = 4 + data.len() as u8;
        c[3] = 0x30;
        c[4..4 + data.len()].copy_from_slice(&data);
        let at = 4 + data.len();
        c[at..at + 18].copy_from_slice(&[
            0xef, 0xe7, 0, 0xa0, 0xa0, 0xa0, 0x4c, 0x50, 0x30, 0x20, 0x35, 0, 0, 0, 0, 0, 0, 0x1a,
        ]);
        let d = &mut e[256..384];
        d[..8].copy_from_slice(&[0x70, 0x13, 23, 0, 0, 0x03, 1, 20]);
        d[8..28].copy_from_slice(&[
            0xca, 0x9c, 1, 0x84, 0xff, 9, 0x9f, 0, 0x2f, 0x80, 0x1f, 0, 0x9f, 5, 0xb2, 0, 2, 0, 4,
            0,
        ]);
        e.chunks_mut(128).for_each(seal);
        e
    }

    #[test]
    fn limits_and_timings_come_from_the_edid() {
        let s = Sink::from_edid(&edid()).unwrap();
        let got: Vec<_> = s.timings.iter().map(|t| (t.clock_khz, t.mhz)).collect();
        assert_eq!(got, [(593_750, 143_991), (1_056_750, 239_970)]);
        assert_eq!((s.max_bpc, s.tmds_khz, s.frl), (12, 600_000, Some(FRL48)));
        assert!(s.pq && s.bt2020_rgb);
        assert!((s.peak_nits.unwrap() - 603.7).abs() < 1.0);
    }

    #[test]
    fn separate_maxima_are_not_a_combination() {
        let s = Sink::from_edid(&edid()).unwrap();
        let (slow, fast) = (s.timings[0], s.timings[1]);
        let tmds = proven_source(&s, |t| *t == slow);
        assert_eq!(tmds, Link::Tmds { max_khz: 600_000 });
        assert_eq!(tmds.best_bpc(&slow, &s, Encoding::Full), Some(8));
        assert_eq!(tmds.best_bpc(&fast, &s, Encoding::Full), None);
        assert_eq!(tmds.best_bpc(&slow, &s, Encoding::Ycbcr422), Some(12));
        assert_eq!(tmds.best_bpc(&fast, &s, Encoding::Ycbcr422), None);
        let plain = Sink {
            ycbcr_422: false,
            ..s.clone()
        };
        assert_eq!(tmds.best_bpc(&slow, &plain, Encoding::Ycbcr422), None);
        let frl = proven_source(&s, |_| true);
        assert_eq!(frl, FRL48);
        assert_eq!(frl.best_bpc(&fast, &s, Encoding::Full), Some(12));
    }

    #[test]
    fn each_option_holds_together_and_trades_size_speed_and_depth() {
        let t = |khz, w, hb, h, vb| Timing::new(khz, w, hb, h, vb).unwrap();
        let uhd = cta_timing(97).unwrap();
        assert_eq!((uhd.width, uhd.mhz), (3840, 60_000));
        let s = Sink {
            timings: vec![
                uhd,
                t(497_750, 2560, 160, 1440, 85),
                t(241_500, 2560, 160, 1440, 41),
                cta_timing(63).unwrap(),
                cta_timing(16).unwrap(),
                t(1_056_750, 2560, 80, 1440, 228),
            ],
            ..Sink::from_edid(&edid()).unwrap()
        };
        let tmds = Link::Tmds { max_khz: 600_000 };
        let got: Vec<_> = options(&s, tmds, |_| true)
            .iter()
            .map(|c| (c.timing.height, c.timing.mhz / 1000, c.bpc, c.best))
            .collect();
        assert_eq!(
            got,
            [
                (2160, 60, 8, true),
                (1440, 119, 8, true),
                (1440, 59, 12, true),
                (1080, 120, 12, true),
                (1080, 60, 12, false)
            ]
        );
        assert!(
            options(&s, tmds, |_| false).is_empty(),
            "only offered modes"
        );
        // the same display over a faster link offers more, from the same rule
        let more = options(&s, FRL48, |_| true);
        assert!(more.iter().any(|c| c.timing.mhz > 230_000 && c.bpc == 12));
        let json = choices_json(&s, &options(&s, tmds, |_| true));
        assert_eq!(
            (&json[0]["hdr_pq"], &json[2]["hdr_pq"]),
            (&json!(false), &json!(true))
        );
    }

    #[test]
    fn video_codes_follow_the_standard_and_unknown_ones_claim_nothing() {
        for (code, h, hz) in [
            (16, 1080, 60),
            (144, 1080, 60),
            (63, 1080, 120),
            (64, 1080, 100),
            (95, 2160, 30),
            (102, 2160, 60),
            (118, 2160, 120),
            (32, 1080, 24),
            (47, 720, 120),
        ] {
            let t = cta_timing(code).unwrap();
            assert_eq!((t.height, t.mhz), (h, hz * 1000), "code {code}");
        }
        assert!([0, 5, 255].iter().all(|c| cta_timing(*c).is_none()));
    }

    #[test]
    fn displayport_uses_the_trained_link_not_the_advertised_one() {
        let s = Sink::from_edid(&edid()).unwrap();
        let mut caps = [0u8; 16];
        (caps[1], caps[2]) = (0x1e, 0xc4);
        // a poor cable: the display takes 8.1 Gbit/s on four lanes, the link came up at 2.7 on two
        let (now, max) = dp_links(&caps, &[0x0a, 0x82], &[]);
        let hbr3 = Link::Dp {
            mbps_per_lane: 8100,
            lanes: 4,
        };
        assert_eq!(
            now,
            Some(Link::Dp {
                mbps_per_lane: 2700,
                lanes: 2
            })
        );
        assert_eq!(max, Some(hbr3));
        assert_eq!(hbr3.best_bpc(&s.timings[0], &s, Encoding::Full), Some(12));
        assert_eq!(hbr3.best_bpc(&s.timings[1], &s, Encoding::Full), Some(8));
        assert!(options(&s, now.unwrap(), |_| true).is_empty());
        // no link, an impossible lane count and missing registers claim nothing
        assert_eq!(dp_links(&caps, &[0, 0], &[]).0, None);
        assert_eq!(dp_links(&caps, &[0x1e, 3], &[]).0, None);
        assert_eq!(dp_links(&[], &[], &[]), (None, None));
    }

    #[test]
    fn a_mode_listed_for_reduced_chroma_does_not_prove_a_faster_link() {
        let mut s = Sink::from_edid(&edid()).unwrap();
        let uhd120 = cta_timing(118).unwrap();
        (s.coded, s.timings) = (vec![uhd120], vec![uhd120, s.timings[0], s.timings[1]]);
        let tmds = Link::Tmds { max_khz: 600_000 };
        // listed because 4:2:0 halves its clock to 594 MHz
        assert_eq!(proven_source(&s, |t| *t == uhd120), tmds);
        assert!(options(&s, tmds, |t| *t == uhd120).is_empty());
        // 1440p at 240 Hz has no video code, so it can only be listed on the fixed rate link
        assert_eq!(proven_source(&s, |t| t.height == 1440), FRL48);
    }

    #[test]
    fn nothing_caps_refresh_or_resolution() {
        let t = Timing::new(4_400_000, 2560, 80, 1440, 226).unwrap();
        assert!(t.hz() > 1000.0);
        assert!(!FRL48.fits(&t, 8, Encoding::Full));
        let wide = Link::Frl {
            mbps_per_lane: 48_000,
            lanes: 4,
        };
        assert!(wide.fits(&t, 12, Encoding::Full));
    }

    #[test]
    fn damaged_input_is_refused_and_silence_claims_nothing() {
        let mut e = edid();
        e[200] ^= 1;
        assert!(Sink::from_edid(&e).is_err());
        assert!(Sink::from_edid(&e[..100]).is_err());
        let mut base = edid()[..128].to_vec();
        base[126] = 0;
        seal(&mut base);
        let s = Sink::from_edid(&base).unwrap();
        assert_eq!((s.max_bpc, s.tmds_khz, s.frl), (8, 165_000, None));
        assert!(!s.pq && s.peak_nits.is_none());
        // Truncated data blocks end the walk instead of reading past the block.
        let mut cut = edid();
        cut[128 + 4] = 0x7f;
        cut[128 + 2] = 127;
        cut[256 + 7] = 250;
        cut.chunks_mut(128).for_each(seal);
        assert!(Sink::from_edid(&cut).is_ok());
    }
}
