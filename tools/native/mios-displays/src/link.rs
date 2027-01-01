// AI-hint: Pure link model for mios-displays -- reads a display's EDID (timings, TMDS and FRL limits, deep color, HDR static metadata) and answers whether one timing, bit depth and encoding fit one link together. Never infers a combination from separate maxima.
// AI-related: tools/native/mios-displays/src/main.rs (`link`), usr/share/doc/mios/framerate.md
// AI-functions: Sink::from_edid, Link::fits, Link::best_bpc, proven_source, report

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
}

impl Link {
    /// Kilobits for each second the picture needs, and the kilobits the link carries. Blanking counts on both sides.
    /// Display stream compression is not assumed.
    fn demand(&self, t: &Timing, bpc: u8, enc: Encoding) -> (u64, u64) {
        let b = u64::from(bpc);
        let bits = match enc {
            Encoding::Full => 3 * b,
            Encoding::Ycbcr422 => 24.max(2 * b),
        };
        let have = match *self {
            Link::Tmds { max_khz } => max_khz * 24,
            Link::Frl {
                mbps_per_lane,
                lanes,
            } => mbps_per_lane * lanes * 1000 * 16 / 18,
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
        }
    }
}

/// What the display says about itself. A field it leaves out stays at the lowest value HDMI guarantees.
#[derive(Debug, Clone, PartialEq)]
pub struct Sink {
    pub timings: Vec<Timing>,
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
                    .chunks_exact(20)
                    .filter_map(|d| display_id_timing(d, step));
                self.timings.extend(found);
            }
            i += 3 + len;
        }
    }
}

/// The link the source is known to drive. The kernel drops every mode its output cannot clock, so a listed mode above
/// the TMDS limit proves the fixed rate link. Without one only TMDS is claimed.
pub fn proven_source(sink: &Sink, listed: impl Fn(&Timing) -> bool) -> Link {
    let tmds = sink.tmds_khz.min(TMDS_SPEC_KHZ);
    sink.frl
        .filter(|_| sink.timings.iter().any(|t| t.clock_khz > tmds && listed(t)))
        .unwrap_or(Link::Tmds { max_khz: tmds })
}

/// Every advertised timing with the depth that fits it, over the proven link and over the best link the display has.
pub fn report(sink: &Sink, listed: impl Fn(&Timing) -> bool) -> Value {
    let source = proven_source(sink, &listed);
    let best = sink.frl.unwrap_or(Link::Tmds {
        max_khz: sink.tmds_khz,
    });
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
