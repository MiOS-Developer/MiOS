// AI-hint: Scores 16 kHz audio for the wake phrase: spectral noise gate, then speech gate, then a four-segment log-mel phrase match.
// AI-related: usr/libexec/mios/audio/wakeword.py, usr/lib/systemd/user/mios-wakeword.service
use crate::support::{self, float_repr, Json, Outcome};
use std::{
    array::from_fn,
    collections::{HashMap, VecDeque},
    f64::consts::PI,
};

pub const TOOLS: &[crate::Tool] = &[("wakeword.py", main)];

const RATE: usize = 16000;
/// 30 ms.
const FRAME: usize = 480;
const FFT: usize = 256;
const BINS: usize = FFT / 2 + 1;
const MELS: usize = 32;
const BANDS: usize = 24;
const HANGOVER: u32 = 4;
const WINDOW: usize = 35;
const THRESHOLD: f64 = 0.60;
const VAD_THRESHOLD: f64 = 0.50;
const PHRASE: &str = "Hey MiOS";

/// Precomputed window, twiddle factors and triangular mel filters (first bin, weights).
struct Tables {
    hann: [f64; FFT],
    twiddles: [(f64, f64); FFT / 2],
    filters: [(usize, Vec<f64>); MELS],
}

impl Tables {
    fn new() -> Self {
        let mel = |hz: f64| 2595.0 * (1.0 + hz / 700.0).log10();
        let (low, high) = (mel(80.0), mel(7600.0));
        let edge = |i: usize| {
            let point = low + i as f64 * (high - low) / (MELS + 1) as f64;
            let hz = 700.0 * (10f64.powf(point / 2595.0) - 1.0);
            ((FFT + 1) as f64 * hz / RATE as f64) as usize
        };
        Tables {
            hann: from_fn(|i| 0.5 * (1.0 - (2.0 * PI * i as f64 / (FFT - 1) as f64).cos())),
            twiddles: from_fn(|k| {
                let (sin, cos) = (-2.0 * PI * k as f64 / FFT as f64).sin_cos();
                (cos, sin)
            }),
            filters: from_fn(|i| {
                let (left, center, right) = (edge(i), edge(i + 1), edge(i + 2));
                let rise = (left..center).map(|j| (j - left) as f64 / (center - left) as f64);
                let fall = (center..right).map(|j| (right - j) as f64 / (right - center) as f64);
                (left, rise.chain(fall).collect())
            }),
        }
    }

    /// Magnitudes of the frame's first FFT samples.
    fn spectrum(&self, frame: &[f64; FRAME]) -> [f64; BINS] {
        let mut z = [(0.0, 0.0); FFT];
        for (i, weight) in self.hann.iter().enumerate() {
            z[usize::from((i as u8).reverse_bits())].0 = frame[i] * weight;
        }
        let mut half = 1;
        while half < FFT {
            for block in z.chunks_exact_mut(2 * half) {
                let (even, odd) = block.split_at_mut(half);
                for (k, (a, b)) in even.iter_mut().zip(odd).enumerate() {
                    let (cos, sin) = self.twiddles[k * (FFT / 2 / half)];
                    let t = (cos * b.0 - sin * b.1, cos * b.1 + sin * b.0);
                    *b = (a.0 - t.0, a.1 - t.1);
                    *a = (a.0 + t.0, a.1 + t.1);
                }
            }
            half *= 2;
        }
        from_fn(|k| (z[k].0 * z[k].0 + z[k].1 * z[k].1).sqrt())
    }

    fn log_mel(&self, spectrum: &[f64; BINS]) -> [f64; MELS] {
        from_fn(|i| {
            let (start, weights) = &self.filters[i];
            ((dot(&spectrum[*start..], weights) * 50.0).max(1e-6) + 1.0).ln()
        })
    }
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn speech_probability(frame: &[f64; FRAME], spectrum: &[f64; BINS]) -> f64 {
    let squares = dot(frame, frame);
    if (squares / FRAME as f64).sqrt() < 0.003 {
        return 0.01;
    }
    let crossings = frame
        .windows(2)
        .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
        .count();
    let total = spectrum.iter().sum::<f64>() + 1e-6;
    // 300 to 3400 Hz.
    let speech_band = spectrum[4..54].iter().sum::<f64>() / total;
    let entropy: f64 = spectrum
        .iter()
        .map(|m| m / total)
        .filter(|p| *p > 1e-6)
        .map(|p| -p * p.log2())
        .sum();
    let concentration = (1.0 - entropy / (BINS as f64).log2()).max(0.0);
    // Pitch periods of 400 down to about 100 Hz.
    let harmonicity = (40..160)
        .step_by(2)
        .map(|lag| dot(&frame[lag..lag + 200], frame) / (squares + 1e-6))
        .fold(0.0, f64::max);
    if harmonicity < 0.22 && concentration < 0.35 {
        return 0.05;
    }
    let score = 4.0 * (harmonicity - 0.25)
        + 3.0 * (speech_band - 0.40)
        + 2.5 * (concentration - 0.20)
        + 1.5 * (1.0 - (crossings as f64 / FRAME as f64 - 0.16).abs() / 0.25);
    1.0 / (1.0 + (-score.clamp(-10.0, 10.0)).exp())
}

/// How well the window's four quarters match, in order, the phrase's vowel, nasal, glide and sibilant.
/// None for sound without the nasal and the sibilant, such as a steady vowel.
fn phrase_confidence(window: &VecDeque<[f64; MELS]>) -> Option<f64> {
    let quarter = window.len() / 4;
    let segment = |index: usize| -> [f64; MELS] {
        let end = if index == 3 {
            window.len()
        } else {
            (index + 1) * quarter
        };
        let rows = index * quarter..end;
        let count = rows.len() as f64;
        from_fn(|bin| window.range(rows.clone()).map(|row| row[bin]).sum::<f64>() / count)
    };
    let sum = |bins: &[f64]| bins.iter().sum::<f64>();
    let share = |part: f64, whole: &[f64]| part / (sum(whole) + 1e-6);
    let [hey, m, y, os] = from_fn(segment);
    let (nasal, sibilance) = (sum(&m[1..6]), sum(&os[22..32]));
    if nasal < sum(&m[8..18]) * 0.75 || sibilance < sum(&os[6..16]) * 0.70 {
        return None;
    }
    let scores = [
        (share(sum(&hey[5..10]) + sum(&hey[15..21]), &hey) - 0.10) / 0.20,
        (share(nasal, &m) - 0.08) / 0.18,
        (share(sum(&y[6..22]), &y) - 0.12) / 0.25,
        (share(sibilance, &os) - 0.08) / 0.18,
    ]
    .map(|score| score.clamp(0.0, 1.0));
    Some(0.65 * sum(&scores) / 4.0 + 0.35 * scores.into_iter().fold(1.0, f64::min))
}

struct Status {
    state: &'static str,
    vad_active: bool,
    detected: bool,
    cpu_pct: f64,
    frames: usize,
    denoise_db: f64,
    vad_probability: f64,
    confidence: f64,
}

impl Status {
    fn json(&self, model: &str, mock: bool) -> Json {
        dict([
            ("state", Json::Str(self.state.into())),
            ("vad_active", Json::Bool(self.vad_active)),
            ("wakeword_detected", Json::Bool(self.detected)),
            ("cpu_usage_pct", rounded(self.cpu_pct, 3)),
            ("processed_frames", Json::Int(self.frames as i64)),
            ("denoise_db", rounded(self.denoise_db, 2)),
            ("vad_probability", rounded(self.vad_probability, 3)),
            ("wakeword_confidence", rounded(self.confidence, 3)),
            ("model", Json::Str(model.into())),
            ("mock", Json::Bool(mock)),
        ])
    }
}

struct Pipeline {
    tables: Tables,
    threshold: f64,
    vad_threshold: f64,
    /// NaN until the first frame sets it.
    noise_floor: [f64; BANDS],
    gains: [f64; BANDS],
    hangover: u32,
    window: VecDeque<[f64; MELS]>,
    cpu_start: f64,
    status: Status,
}

impl Pipeline {
    fn new(threshold: f64, vad_threshold: f64) -> Self {
        Pipeline {
            tables: Tables::new(),
            threshold,
            vad_threshold,
            noise_floor: [f64::NAN; BANDS],
            gains: [1.0; BANDS],
            hangover: 0,
            window: VecDeque::with_capacity(WINDOW + 1),
            cpu_start: cpu_seconds(),
            status: Status {
                state: "idle",
                vad_active: false,
                detected: false,
                cpu_pct: 0.0,
                frames: 0,
                denoise_db: 0.0,
                vad_probability: 0.0,
                confidence: 0.0,
            },
        }
    }

    /// Scale each band by its gain over the tracked noise floor; returns the reduction in dB.
    fn denoise(&mut self, frame: &mut [f64; FRAME]) -> f64 {
        let (bands, _) = frame.as_chunks_mut::<{ FRAME / BANDS }>();
        let (mut before, mut after) = (0.0, 0.0);
        for ((band, floor), gain) in bands
            .iter_mut()
            .zip(&mut self.noise_floor)
            .zip(&mut self.gains)
        {
            let rms = (dot(band, band) / band.len() as f64).sqrt();
            if floor.is_nan() {
                *floor = rms.max(1e-5);
            }
            *floor = if rms < *floor {
                0.85 * *floor + 0.15 * rms
            } else {
                0.98 * *floor + 0.02 * rms.min(*floor * 1.5)
            };
            let snr = (rms / floor.max(1e-5)).max(1e-4);
            *gain = 0.6 * *gain + 0.4 * (1.0 - 1.0 / (snr * snr + 0.5)).max(0.05);
            before += rms * rms;
            after += (rms * *gain).powi(2);
            band.iter_mut().for_each(|sample| *sample *= *gain);
        }
        if before > 1e-8 {
            (-10.0 * (after / before).max(1e-6).log10()).max(0.0)
        } else {
            0.0
        }
    }

    /// Score one frame; returns the confidence when the phrase was heard.
    fn process(&mut self, mut frame: [f64; FRAME]) -> Option<f64> {
        let denoise_db = self.denoise(&mut frame);
        let spectrum = self.tables.spectrum(&frame);
        let vad_probability = speech_probability(&frame, &spectrum);
        let loud = vad_probability >= self.vad_threshold;
        let vad_active = loud || self.hangover > 0;
        self.hangover = if loud {
            HANGOVER
        } else {
            self.hangover.saturating_sub(1)
        };
        let mut confidence = None;
        if vad_active {
            self.window.push_back(self.tables.log_mel(&spectrum));
            if self.window.len() > WINDOW {
                self.window.pop_front();
            }
            if self.window.len() >= 20 {
                confidence = phrase_confidence(&self.window);
            }
        }
        let heard = confidence.filter(|score| *score >= self.threshold);
        let detected = self.status.detected || heard.is_some();
        self.status = Status {
            state: if detected { "triggered" } else { "listening" },
            vad_active,
            detected,
            cpu_pct: 0.0,
            frames: self.status.frames + 1,
            denoise_db,
            vad_probability,
            confidence: confidence.unwrap_or(0.0),
        };
        heard
    }

    /// The last frame's status, with processor time as a share of the audio's length.
    fn finish(mut self) -> Status {
        if self.status.frames > 0 {
            let audio = (self.status.frames * FRAME) as f64 / RATE as f64;
            self.status.cpu_pct = (cpu_seconds() - self.cpu_start) / audio * 100.0;
        }
        self.status
    }
}

fn cpu_seconds() -> f64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a valid timespec for the call to fill.
    unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
    time.tv_sec as f64 + time.tv_nsec as f64 / 1e9
}

/// The channel count and samples of a 16-bit PCM WAV file; None when the file is to be read as raw PCM.
fn wave_data(bytes: &[u8]) -> Result<Option<(usize, &[u8])>, &'static str> {
    const SHORT: &str = "audio file ends too early";
    let chunk = |at: usize, end: usize| {
        let head = bytes.get(at..at + 8).filter(|_| at + 8 <= end)?;
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        Some((&head[..4], size))
    };
    let (id, size) = chunk(0, bytes.len()).ok_or(SHORT)?;
    let end = 8 + size;
    let body = &bytes[..end.min(bytes.len())];
    if id != b"RIFF" || body.get(8..12) != Some(b"WAVE") {
        return Ok(None);
    }
    let word = |at: usize| {
        Some(usize::from(u16::from_le_bytes([
            *body.get(at)?,
            *body.get(at + 1)?,
        ])))
    };
    let (mut at, mut format) = (12, None);
    while let Some((id, size)) = chunk(at, body.len()) {
        let start = at + 8;
        if id == b"fmt " {
            let field = |offset: usize| word(start + offset).filter(|_| offset + 2 <= size);
            let tag = field(0).ok_or(SHORT)?;
            let (channels, bits) = (field(2).ok_or(SHORT)?, field(14).ok_or(SHORT)?);
            const PCM: &[u8] = b"\x01\0\0\0\0\0\x10\0\x80\0\0\xaa\0\x38\x9b\x71";
            let known = match tag {
                1 => true,
                0xfffe => {
                    field(38).ok_or(SHORT)?;
                    &body[start + 24..start + 40] == PCM
                }
                _ => false,
            };
            if !known || channels == 0 || bits == 0 {
                return Ok(None);
            }
            format = Some((channels, bits.div_ceil(8)));
        } else if id == b"data" {
            let Some((channels, 2)) = format else {
                return Ok(None);
            };
            let length = size - size % (channels * 2);
            let data = body.get(start..start + length).ok_or(SHORT)?;
            return Ok(Some((channels, data)));
        }
        at = start + size + size % 2;
        if at > end {
            return Err("a chunk runs past the end of the RIFF data");
        }
    }
    Ok(None)
}

/// The report for one file and whether the phrase was heard in it.
fn process_file(path: &str, threshold: f64, mock: bool) -> Outcome<(Json, String)> {
    if !std::path::Path::new(path).exists() {
        return Err(format!("Audio file not found: {path}").into());
    }
    let bytes = std::fs::read(path)?;
    let (channels, data) = wave_data(&bytes)?.unwrap_or((1, &bytes));
    let sample = |bytes: &[u8]| {
        let total: i64 = bytes
            .as_chunks()
            .0
            .iter()
            .map(|pair| i64::from(i16::from_le_bytes(*pair)))
            .sum();
        total as f64 / (channels as f64 * 32768.0)
    };
    let width = channels * 2;
    let mut pipeline = Pipeline::new(threshold, VAD_THRESHOLD);
    let mut detections = Vec::new();
    for (index, frame) in data.chunks_exact(FRAME * width).enumerate() {
        let samples = from_fn(|i| sample(&frame[i * width..(i + 1) * width]));
        if let Some(confidence) = pipeline.process(samples) {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
            detections.push(dict([
                ("event", Json::Str("wakeword_detected".into())),
                ("model", Json::Str(PHRASE.into())),
                ("confidence", Json::Float(confidence)),
                ("timestamp", Json::Float(now.as_secs_f64())),
                ("frame_index", Json::Int(index as i64 + 1)),
            ]));
        }
    }
    let status = pipeline.finish();
    let seconds = round((data.len() / width) as f64 / RATE as f64, 2);
    let line = format!(
        "[mios-wakeword] Processed {path} ({}s): {} (Detections: {})",
        float_repr(seconds),
        if status.detected {
            "DETECTED"
        } else {
            "NOT DETECTED"
        },
        detections.len()
    );
    let report = dict([
        ("file", Json::Str(path.into())),
        ("duration_sec", Json::Float(seconds)),
        ("total_frames", Json::Int(status.frames as i64)),
        ("wakeword_detected", Json::Bool(status.detected)),
        ("detection_count", Json::Int(detections.len() as i64)),
        ("detections", Json::List(detections)),
        ("pipeline_status", status.json(PHRASE, mock)),
    ]);
    Ok((report, line))
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn round(value: f64, places: usize) -> f64 {
    format!("{value:.places$}").parse().unwrap_or(value)
}

fn rounded(value: f64, places: usize) -> Json {
    Json::Float(round(value, places))
}

const USAGE: &str = "\
usage: wakeword.py [-h] [--status] [--json] [--process-pcm PATH]
                   [--audio-file PATH] [--threshold THRESHOLD]
                   [--vad-threshold VAD_THRESHOLD] [--model MODEL] [--mock]
                   [--daemon]
";
const HELP: &str = "
MiOS Three-Stage Acoustic Wake-Word Engine (RNNoise + Silero VAD +
OpenWakeWord)

options:
  -h, --help            show this help message and exit
  --status              Query current acoustic pipeline status
  --json                Format output as structured JSON
  --process-pcm PATH    Process raw 16kHz 16-bit PCM or WAV file
  --audio-file PATH     Alias for --process-pcm
  --threshold THRESHOLD
                        Detection confidence threshold (default: 0.6)
  --vad-threshold VAD_THRESHOLD
                        Silero VAD threshold (default: 0.5)
  --model MODEL         Target wake phrase / model identifier
  --mock                Execute deterministic headless mock mode for testing
  --daemon              Run background daemon listening loop
";
/// Each option and whether it takes a value.
const OPTIONS: &[(&str, bool)] = &[
    ("--help", false),
    ("--status", false),
    ("--json", false),
    ("--process-pcm", true),
    ("--audio-file", true),
    ("--threshold", true),
    ("--vad-threshold", true),
    ("--model", true),
    ("--mock", false),
    ("--daemon", false),
];

/// The options given, by full name; --help ends the parse. A unique prefix names an option.
fn parse(args: &[String]) -> Result<HashMap<&'static str, String>, String> {
    let mut given = HashMap::new();
    let mut unknown: Vec<&str> = Vec::new();
    let is_value = |arg: &str| {
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let Some(number) = arg.strip_prefix('-') else {
            return true;
        };
        // A lone dash and negative numbers such as -1, -1.5 and -.5 are values too.
        number.is_empty()
            || arg.contains(' ')
            || match number.split_once('.') {
                Some((whole, part)) => (whole.is_empty() || digits(whole)) && digits(part),
                None => digits(number),
            }
    };
    let mut rest = args.iter().map(String::as_str).peekable();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            unknown.push(arg);
            unknown.extend(rest);
            break;
        }
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(name, value)| (name, Some(value)));
        let found: Vec<_> = OPTIONS
            .iter()
            .filter(|o| match name {
                "-h" => o.0 == "--help",
                _ => name.starts_with("--") && o.0.starts_with(name),
            })
            .collect();
        let (option, takes_value) = match found[..] {
            [] => {
                unknown.push(arg);
                continue;
            }
            [option] => *option,
            _ => {
                let names: Vec<_> = found.iter().map(|o| o.0).collect();
                return Err(format!(
                    "ambiguous option: {arg} could match {}",
                    names.join(", ")
                ));
            }
        };
        let value = match (takes_value, inline) {
            (false, Some(value)) => {
                let shown = if option == "--help" {
                    "-h/--help"
                } else {
                    option
                };
                return Err(format!(
                    "argument {shown}: ignored explicit argument '{value}'"
                ));
            }
            (false, None) => "",
            (true, Some(value)) => value,
            (true, None) => rest
                .next_if(|next| is_value(next))
                .ok_or_else(|| format!("argument {option}: expected one argument"))?,
        };
        if option.ends_with("threshold") && value.trim().parse::<f64>().is_err() {
            return Err(format!("argument {option}: invalid float value: '{value}'"));
        }
        given.insert(option, value.to_owned());
        if option == "--help" {
            return Ok(given);
        }
    }
    if unknown.is_empty() {
        Ok(given)
    } else {
        Err(format!("unrecognized arguments: {}", unknown.join(" ")))
    }
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let given = match parse(args) {
        Ok(given) => given,
        Err(why) => {
            eprintln!("{USAGE}wakeword.py: error: {why}");
            return 2;
        }
    };
    let on = |name: &str| given.contains_key(name);
    let text = |name: &str| given.get(name).filter(|value| !value.is_empty());
    let number = |name: &str, default: f64| {
        text(name)
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(default)
    };
    let (json, mock, daemon) = (on("--json"), on("--mock"), on("--daemon"));
    let threshold = number("--threshold", THRESHOLD);
    if on("--help") {
        print!("{USAGE}{HELP}");
        return 0;
    }
    if let Some(path) = text("--process-pcm").or_else(|| text("--audio-file")) {
        return match process_file(path, threshold, mock) {
            Ok((report, line)) => {
                let report = json.then(|| report.pretty(2, false, true));
                println!("{}", report.unwrap_or(line));
                0
            }
            Err(why) if json => {
                let error = dict([
                    ("error", Json::Str(why.to_string())),
                    ("file", Json::Str(path.clone())),
                ]);
                println!("{}", error.pretty(2, false, true));
                1
            }
            Err(why) => {
                eprintln!("[mios-wakeword] ERROR processing audio: {why}");
                1
            }
        };
    }
    if !(mock || daemon || on("--status")) {
        print!("{USAGE}{HELP}");
        return 0;
    }
    let mut pipeline = Pipeline::new(threshold, number("--vad-threshold", VAD_THRESHOLD));
    if mock && daemon {
        for _ in 0..10 {
            pipeline.process([0.001; FRAME]);
        }
    }
    let mut status = pipeline.finish();
    if mock && !daemon {
        (status.state, status.cpu_pct) = ("listening", 0.04);
    }
    if json {
        let model = given.get("--model").map_or(PHRASE, String::as_str);
        println!("{}", status.json(model, mock).pretty(2, false, true));
    } else {
        let python = |flag: bool| if flag { "True" } else { "False" };
        println!(
            "[mios-wakeword] State: {}, VAD: {}, WakeWord: {}, CPU: {}%{}",
            status.state,
            python(status.vad_active),
            python(status.detected),
            float_repr(status.cpu_pct),
            if mock && !daemon { " (Mock)" } else { "" }
        );
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, PartialEq)]
    enum Sound {
        /// The phrase's four sounds.
        Phrase,
        /// A steady harmonic voice.
        Voice,
        /// Mains hum, as from a fan.
        Hum,
        /// Nothing but the hiss.
        Hiss,
    }

    /// 16-bit samples of a sound over a hiss of this loudness.
    fn signal(sound: Sound, seconds: f64, loudness: f64) -> Vec<u8> {
        let (mut seed, count) = (1u32, (seconds * RATE as f64) as u32);
        let mut bytes = Vec::new();
        for i in 0..count {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345) & 0x7fff_ffff;
            let noise = f64::from(seed >> 16) / 16383.5 - 1.0;
            let at = i as f64 / f64::from(count);
            let tone = |hz: f64| (2.0 * PI * hz * i as f64 / RATE as f64).sin();
            let swell = |from: f64, length: f64| (PI * (at - from) / length).sin();
            let value = if sound == Sound::Hiss {
                0.0
            } else if sound == Sound::Hum {
                0.04 * tone(120.0) + 0.02 * tone(60.0)
            } else if sound == Sound::Voice {
                let voice = tone(130.0) + 0.7 * tone(260.0) + 0.5 * tone(390.0);
                (voice + 0.8 * tone(800.0) + 0.6 * tone(1200.0)) * 0.25 * swell(0.0, 1.0).powi(2)
            } else if at < 0.25 {
                let vowel = 0.5 * tone(160.0) + 0.8 * tone(550.0) + 0.9 * tone(2000.0);
                vowel * swell(0.0, 0.25) * 0.35
            } else if at < 0.45 {
                (0.6 * tone(150.0) + 0.9 * tone(250.0)) * swell(0.25, 0.2) * 0.3
            } else if at < 0.75 {
                let glide = 0.5 * tone(155.0) + 0.8 * tone(600.0) + 0.9 * tone(1600.0);
                glide * swell(0.45, 0.3) * 0.35
            } else {
                let hiss = 0.4 * tone(600.0) + 0.56 * noise + 0.24 * tone(6000.0);
                hiss * swell(0.75, 0.25) * 0.35
            };
            let sample = ((value + noise * loudness) * 32767.0 + 0.5).floor() as i16;
            bytes.extend(sample.to_le_bytes());
        }
        bytes
    }

    fn wave(channels: u8, bits: u8, data: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((data.len() as u32 + 36).to_le_bytes());
        bytes.extend(b"WAVEfmt \x10\0\0\0\x01\0");
        bytes.extend([channels, 0, 0x80, 0x3e, 0, 0, 0, 0x7d, 0, 0, 2, 0, bits, 0]);
        bytes.extend(b"data");
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        bytes
    }

    fn report(bytes: &[u8], threshold: f64) -> Outcome<Json> {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(bytes)?;
        let path = file.path().to_string_lossy().into_owned();
        Ok(process_file(&path, threshold, false)?.0)
    }

    /// Each detection's frame and confidence.
    fn heard(report: &Json) -> Vec<(i64, f64)> {
        let Some(Json::List(rows)) = report.get("detections") else {
            panic!("no detections list");
        };
        let detection = |row: &Json| match [row.get("frame_index"), row.get("confidence")] {
            [Some(Json::Int(frame)), Some(Json::Float(score))] => (*frame, *score),
            _ => panic!("bad detection"),
        };
        rows.iter().map(detection).collect()
    }

    #[test]
    fn the_phrase_is_found_in_audio_files() {
        let raw = signal(Sound::Phrase, 1.5, 0.02);
        let phrase = report(&raw, THRESHOLD).unwrap();
        let found = heard(&phrase);
        // The scores of the Python version for the same samples.
        let expected = [
            (37, 0.821310662489014),
            (38, 0.8443287581732902),
            (39, 0.865632627154753),
            (40, 0.8889636163620587),
            (41, 0.8926821000265308),
            (42, 0.8796276070462226),
        ];
        assert_eq!(found.len(), expected.len());
        for ((frame, score), (python_frame, python_score)) in found.iter().zip(expected) {
            assert_eq!(*frame, python_frame);
            assert!((score - python_score).abs() < 1e-12, "{frame}: {score}");
        }
        let stereo: Vec<u8> = raw.chunks(2).flat_map(|s| [s, s].concat()).collect();
        let scan = |bytes: &[u8], threshold| report(bytes, threshold).unwrap();
        let voice = scan(&signal(Sound::Voice, 1.5, 0.02), THRESHOLD);
        for (label, result, expected) in [
            ("mono", &scan(&wave(1, 16, &raw), THRESHOLD), &found[..]),
            ("stereo", &scan(&wave(2, 16, &stereo), THRESHOLD), &found),
            ("higher threshold", &scan(&raw, 0.95), &[]),
            ("voice without the phrase", &voice, &[]),
        ] {
            assert_eq!(heard(result), expected, "{label}");
        }
        let status = |result: &Json, key| {
            let status = result.get("pipeline_status").unwrap();
            status.get(key).unwrap().dumps(false, true)
        };
        let shown = ["state", "denoise_db", "vad_probability"].map(|key| status(&phrase, key));
        assert_eq!(shown, [r#""triggered""#, "2.69", "0.05"]);
        let shown = ["vad_active", "denoise_db"].map(|key| status(&voice, key));
        assert_eq!(shown, ["true", "12.49"]);
        let missing = process_file("/no/a.wav", THRESHOLD, false).unwrap_err();
        assert_eq!(missing.to_string(), "Audio file not found: /no/a.wav");

        let whole = wave(1, 16, &[7; 2000]);
        let extensible = |guid: &[u8]| {
            let mut bytes = b"RIFF\x40\0\0\0WAVEfmt \x28\0\0\0\xfe\xff\x01\0".to_vec();
            bytes.extend(b"\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0\x16\0\x10\0\x04\0\0\0");
            bytes.extend(guid);
            bytes.extend(b"data\x04\0\0\0abcd");
            bytes
        };
        let pcm = extensible(b"\x01\0\0\0\0\0\x10\0\x80\0\0\xaa\0\x38\x9b\x71");
        let short = Err("audio file ends too early");
        for (label, bytes, expected) in [
            ("whole", &whole[..], Ok(Some((1, &[7; 2000][..])))),
            ("cut in the data", &whole[..900], short),
            ("cut in the header", &b"RIFF"[..], short),
            ("no data chunk", &whole[..36], Ok(None)),
            ("24-bit", &wave(1, 24, &[7; 2000])[..], Ok(None)),
            ("no header", &[7; 2000][..], Ok(None)),
            ("extensible PCM", &pcm[..], Ok(Some((1, &b"abcd"[..])))),
            ("extensible other", &extensible(&[3; 16])[..], Ok(None)),
        ] {
            assert_eq!(wave_data(bytes), expected, "{label}");
        }
    }

    /// The status after the last frame of these samples.
    fn last(samples: &[u8]) -> Status {
        let mut pipeline = Pipeline::new(THRESHOLD, VAD_THRESHOLD);
        for frame in samples.as_chunks::<{ FRAME * 2 }>().0 {
            pipeline.process(from_fn(|i| {
                f64::from(i16::from_le_bytes([frame[2 * i], frame[2 * i + 1]])) / 32768.0
            }));
        }
        pipeline.finish()
    }

    #[test]
    fn noise_and_other_speech_are_told_from_the_phrase() {
        for step in 0..5 {
            let (seconds, hiss) = (1.3 + 0.05 * step as f64, 0.01 + 0.006 * step as f64);
            let result = report(&signal(Sound::Phrase, seconds, hiss), 0.55).unwrap();
            assert!(!heard(&result).is_empty(), "{seconds} s with hiss {hiss}");
            let Some(Json::List(events)) = result.get("detections") else {
                panic!("no detections list");
            };
            let shown =
                ["event", "model"].map(|key| events[0].get(key).unwrap().dumps(false, true));
            assert_eq!(shown, [r#""wakeword_detected""#, r#""Hey MiOS""#]);
            assert!(matches!(events[0].get("timestamp"), Some(Json::Float(at)) if *at > 1e9));
        }
        for (label, sound, loudness) in [
            ("voice", Sound::Voice, 0.03),
            ("hum", Sound::Hum, 0.03),
            ("near silence", Sound::Hiss, 0.0015),
        ] {
            let result = report(&signal(sound, 1.2, loudness), THRESHOLD).unwrap();
            assert_eq!(heard(&result), [], "{label}");
        }

        let frame = FRAME * 2;
        let quiet = |frames: usize| [3u8, 0].repeat(FRAME * frames);
        let voice = signal(Sound::Voice, 0.5, 0.02);
        let middle = voice.len() / 4 * 2;
        let word = &voice[middle..middle + frame];
        let after = |frames| [word, &quiet(frames)].concat();
        for (label, samples, active, probability) in [
            ("silence", &quiet(1)[..], false, 0.0..0.2),
            ("hum", &signal(Sound::Hum, 0.03, 0.03), false, 0.0..0.5),
            ("rising voice", &voice[..middle], true, 0.5..1.0),
            ("one frame of voice", word, true, 0.5..1.0),
            ("a short gap", &after(1), true, 0.0..0.2),
            ("the longest gap", &after(HANGOVER as usize), true, 0.0..0.2),
            (
                "the voice ended",
                &after(HANGOVER as usize + 1),
                false,
                0.0..0.2,
            ),
        ] {
            let status = last(samples);
            assert_eq!(status.vad_active, active, "{label}");
            let seen = status.vad_probability;
            assert!(probability.contains(&seen), "{label}: {seen}");
        }

        // Noise loses more than 1 dB on average; a voice keeps more than a tenth of its energy.
        let hum = signal(Sound::Hum, 0.3, 0.08);
        let losses = (1..=10).map(|frames| last(&hum[..frames * frame]).denoise_db);
        assert!(losses.sum::<f64>() / 10.0 > 1.0);
        assert!(last(word).denoise_db < 10.0);

        // Frames no microphone gives; the numbers are those of the Python.
        let steady = [1.0; FRAME];
        let clipped = from_fn(|i| if i % 2 == 0 { 10.0 } else { -10.0 });
        let tone = |at: usize| {
            from_fn(|i| 0.5 * (2.0 * PI * 1000.0 * (at * FRAME + i) as f64 / RATE as f64).sin())
        };
        let tones: Vec<_> = (0..RATE / FRAME).map(tone).collect();
        for (label, frames, denoise, speech) in [
            (
                "a steady +1",
                &[steady][..],
                2.69397147794912,
                0.8418908833759882,
            ),
            (
                "clipped at 10",
                &[steady, clipped],
                1.5564946784360691,
                0.08338270424997561,
            ),
            ("1 kHz", &tones, 9.542424264856157, 0.9945654698250832),
        ] {
            let mut pipeline = Pipeline::new(THRESHOLD, VAD_THRESHOLD);
            for frame in frames {
                assert_eq!(pipeline.process(*frame), None, "{label}");
            }
            let status = pipeline.finish();
            assert!(!status.detected && status.vad_active, "{label}");
            assert_eq!(status.frames, frames.len(), "{label}");
            assert!((status.denoise_db - denoise).abs() < 1e-9, "{label}");
            assert!((status.vad_probability - speech).abs() < 1e-9, "{label}");
        }
        let short = report(&[0, 12].repeat(10), THRESHOLD).unwrap();
        assert_eq!(short.get("total_frames"), Some(&Json::Int(0)), "10 samples");
        let ambient = report(&signal(Sound::Hum, 1.5, 0.02), THRESHOLD).unwrap();
        assert_eq!(heard(&ambient), [], "ambient noise");
        let phrase = signal(Sound::Phrase, 1.5, 0.035);
        let noisy = report(&phrase, 0.50).unwrap();
        assert!(!heard(&noisy).is_empty(), "the phrase in loud noise");

        // 30 ms of audio take less than 1.5 ms; the best of five, as other tests run beside this one.
        let cost = (0..5).map(|_| {
            let start = std::time::Instant::now();
            let frames = last(&phrase).frames;
            start.elapsed().as_secs_f64() * 1000.0 / frames as f64
        });
        let cost = cost.fold(f64::MAX, f64::min);
        assert!(cost < 1.5, "{cost} ms for a frame");

        // Nothing carries over to the next run.
        let fresh = last(&[]);
        assert_eq!((fresh.frames, fresh.denoise_db), (0, 0.0));
    }

    #[test]
    fn options_parse_as_argparse_did() {
        let parse = |line: &str| {
            let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            parse(&args)
        };
        let given = parse("--stat --thr=0.5 --vad -1 --model -").unwrap();
        assert_eq!(given["--threshold"], "0.5");
        assert_eq!(given["--vad-threshold"], "-1");
        assert!(given.contains_key("--status"));
        assert_eq!(parse("--thr -.5").unwrap()["--threshold"], "-.5");
        for (line, error) in [
            ("--m", "ambiguous option: --m could match --model, --mock"),
            (
                "--threshold abc",
                "argument --threshold: invalid float value: 'abc'",
            ),
            (
                "--process-pcm --json",
                "argument --process-pcm: expected one argument",
            ),
            ("--json=1", "argument --json: ignored explicit argument '1'"),
            ("-h=1", "argument -h/--help: ignored explicit argument '1'"),
            ("--model -5.", "argument --model: expected one argument"),
            ("--model -1.2.3", "argument --model: expected one argument"),
            ("--aud missing a b", "unrecognized arguments: a b"),
        ] {
            assert_eq!(parse(line).unwrap_err(), error, "{line}");
        }
    }
}
