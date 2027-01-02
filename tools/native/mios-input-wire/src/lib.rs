// AI-hint: Input teleport wire format v1 (std only, no unsafe, no dependencies): byte layout and strict canonical encode/decode of the pad descriptor, full-state frame, force-feedback and lease-control messages that mios-inputd, the per-user input relays and the Portal bridge exchange; the decoder never panics and allocates only within the stated limits.
// AI-related: tools/native/mios-input-wire/Cargo.toml, tools/native/mios-inputd/src/linux.rs, tools/native/Cargo.toml
//! # mios-input-wire: the MiOS input teleport wire format, version 1
//!
//! Teleport lets a controller held at one MiOS machine drive a session on another. The origin's
//! mios-inputd keeps capturing and normalizing the pad and hands its full state to the per-user
//! input relay over a local socket; the relays carry these messages between machines; the target's
//! relay recreates the pad and the target's mios-inputd routes it by lease. Rumble flows back.
//! This crate is the one definition of the bytes they exchange. It does no I/O and opens nothing.
//!
//! ## Transport
//!
//! - **Control stream** (reliable, ordered, one per lease): [`Control`] messages. The
//!   [`Descriptor`] is sent once per lease, before any frame; force feedback flows in both
//!   directions; lease control and hotplug follow.
//! - **Datagrams**: [`Frame`]s. Each one is the complete pad state, so a lost or reordered
//!   datagram never leaves a key stuck: a receiver keeps the newest `seq` of the current
//!   `generation` and drops the rest. Every frame fits in [`MAX_FRAME_LEN`] (1200) bytes.
//!
//! ## Conventions
//!
//! - Integers are little-endian; `i*` are two's complement.
//! - `str8` is a `u8` byte length followed by that many UTF-8 bytes. No string may contain a
//!   control character (Unicode category Cc).
//! - `bool` is a `u8`, 0 or 1.
//! - Encoding is canonical: every value has exactly one encoding, and the decoder refuses every
//!   byte string that is not the encoding of a valid value (wrong length, trailing bytes, unsorted
//!   lists, nonzero unused bits, out-of-range fields). Re-encoding a decoded message reproduces
//!   its bytes exactly.
//! - The decoder never panics, and it allocates only after a count or length has passed its limit,
//!   so hostile input costs at most [`MAX_MESSAGE_LEN`] bytes of buffer.
//!
//! ## Header (every message, 7 bytes)
//!
//! | offset | size | field    | rule |
//! |--------|------|----------|------|
//! | 0      | 3    | magic    | `"MIW"` = `4d 49 57`, else [`Error::BadMagic`] |
//! | 3      | 1    | version  | `0x01` ([`VERSION`]), else [`Error::BadVersion`] |
//! | 4      | 1    | kind     | a code from the table below, else [`Error::BadKind`] |
//! | 5      | 2    | body_len | `u16`, the bytes after the header; at most the kind's limit ([`Kind::max_body_len`]) |
//!
//! A message is exactly `7 + body_len` bytes: fewer is [`Error::Truncated`], more is
//! [`Error::Trailing`]. A control-stream reader takes 7 bytes, checks them with [`Header::parse`]
//! and then reads `body_len` more.
//!
//! | kind   | message          | stream   | body bytes |
//! |--------|------------------|----------|------------|
//! | `0x01` | Descriptor       | control  | 17..=3152 |
//! | `0x02` | Frame            | datagram | 39..=391 |
//! | `0x10` | FfUpload         | control  | 18, 24 or 32 |
//! | `0x11` | FfErase          | control  | 2 |
//! | `0x12` | FfPlay           | control  | 6 |
//! | `0x13` | FfStop           | control  | 2 |
//! | `0x14` | FfGain           | control  | 2 |
//! | `0x15` | FfUploadResult   | control  | 6 |
//! | `0x20` | LeaseOpen        | control  | 31..=218 |
//! | `0x21` | LeaseRenew       | control  | 20 |
//! | `0x22` | LeaseClose       | control  | 21..=149 |
//! | `0x23` | Hotplug          | control  | 1 |
//!
//! ## Descriptor body (kind `0x01`)
//!
//! What the target needs to recreate the pad. [`Descriptor::validate`] enforces every structural
//! rule here; which keys and axes a target accepts (its gamepad allow-list) is receiver policy,
//! written against [`Descriptor::keys`] and [`Descriptor::axes`].
//!
//! | size          | field          | rule |
//! |---------------|----------------|------|
//! | `str8`        | controller_id  | 1..=64 bytes ([`MAX_CONTROLLER_ID_LEN`]), e.g. `ctl-0123456789abcdef` |
//! | `str8`        | name           | 0..=128 bytes ([`MAX_NAME_LEN`]) |
//! | 2             | bus            | `u16`, `input_id.bustype` (BUS_USB = 0x03, BUS_BLUETOOTH = 0x05) |
//! | 2             | vendor         | `u16`, `input_id.vendor` |
//! | 2             | product        | `u16`, `input_id.product` |
//! | 2             | version        | `u16`, `input_id.version` |
//! | 1             | tier           | `u8`: 1 = generic uinput clone, 2 = uhid replay ([`Tier`]); others [`Error::Unsupported`] |
//! | 2             | ff_effects_max | `u16`, `uinput_setup.ff_effects_max`, at most FF_MAX_EFFECTS (0x60); 0 = no force feedback |
//! | 2             | nkeys          | `u16`, at most 0x300 (KEY_CNT, [`MAX_KEYS`]) |
//! | 2 x nkeys     | keys           | `u16` EV_KEY codes, strictly ascending, each at most KEY_MAX (0x2ff) |
//! | 1             | naxes          | `u8`, at most 0x40 (ABS_CNT, [`MAX_AXES`]) |
//! | 22 x naxes    | axes           | per axis, below; codes strictly ascending, each at most ABS_MAX (0x3f) |
//!
//! Each axis (`struct input_absinfo` without its current value, which travels in frames):
//!
//! | size | field      | rule |
//! |------|------------|------|
//! | 2    | code       | `u16` EV_ABS code |
//! | 4    | min        | `i32`, `minimum`; `min <= max` |
//! | 4    | max        | `i32`, `maximum` |
//! | 4    | fuzz       | `i32` |
//! | 4    | flat       | `i32` |
//! | 4    | resolution | `i32` |
//!
//! ## Frame body (kind `0x02`)
//!
//! The full pad state, decoded against the lease's descriptor ([`Frame::decode`]).
//!
//! | size                | field          | rule |
//! |---------------------|----------------|------|
//! | 16                  | lease_id       | the lease this frame belongs to |
//! | 4                   | generation     | `u32`, the lease generation ([`Control::LeaseOpen`]) |
//! | 8                   | seq            | `u64`, increases by at least 1 per frame within a generation |
//! | 8                   | origin_mono_ns | `i64`, the origin's CLOCK_MONOTONIC at capture (latency only; never compared across machines) |
//! | 2                   | nkeys          | `u16`, must equal the descriptor's key count, else [`Error::Mismatch`] |
//! | 1                   | naxes          | `u8`, must equal the descriptor's axis count, else [`Error::Mismatch`] |
//! | ceil(nkeys / 8)     | key bitmap     | bit `i` (byte `i / 8`, bit `i % 8`, least significant first) = descriptor key `i` held; unused high bits zero |
//! | 4 x naxes           | axis values    | `i32` per descriptor axis, in descriptor order; not clamped to min..max |
//!
//! The largest frame (0x300 keys, 0x40 axes) is 7 + 39 + 96 + 256 = 398 bytes.
//!
//! ## Force feedback (kinds `0x10`..=`0x15`, control stream, both directions)
//!
//! Field meanings are those of `struct ff_effect` in `linux/input.h`, in its field order, so a
//! uinput service maps them 1:1 (`UI_BEGIN_FF_UPLOAD` / `UI_END_FF_UPLOAD`, `EV_FF` writes).
//! Effect ids are 0..FF_MAX_EFFECTS (0x60); -1 asks the receiver to allocate, as `EVIOCSFF` does.
//!
//! FfUpload body:
//!
//! | size | field            | rule |
//! |------|------------------|------|
//! | 2    | effect_type      | `u16` `ff_effect.type`: FF_RUMBLE 0x50, FF_PERIODIC 0x51, FF_CONSTANT 0x52; others [`Error::UnsupportedEffect`] |
//! | 2    | effect_id        | `i16` `ff_effect.id`: -1 (allocate) or 0..=0x5f |
//! | 2    | direction        | `u16` `ff_effect.direction` (0x0000 down, 0x4000 left, 0x8000 up, 0xc000 right) |
//! | 2    | trigger_button   | `u16` `ff_trigger.button` |
//! | 2    | trigger_interval | `u16` `ff_trigger.interval` (ms) |
//! | 2    | replay_length_ms | `u16` `ff_replay.length` (ms) |
//! | 2    | replay_delay_ms  | `u16` `ff_replay.delay` (ms) |
//! | 4, 10 or 18 | effect    | by effect_type, below |
//!
//! | effect_type | fields |
//! |-------------|--------|
//! | FF_RUMBLE   | strong `u16` (`strong_magnitude`), weak `u16` (`weak_magnitude`) |
//! | FF_CONSTANT | level `i16`, envelope |
//! | FF_PERIODIC | waveform `u16` (FF_SQUARE 0x58, FF_TRIANGLE 0x59, FF_SINE 0x5a, FF_SAW_UP 0x5b, FF_SAW_DOWN 0x5c; FF_CUSTOM 0x5d and others [`Error::Unsupported`]), period `u16` (ms), magnitude `i16`, offset `i16`, phase `u16`, envelope |
//!
//! envelope (`struct ff_envelope`): attack_length `u16` (ms), attack_level `u16`, fade_length
//! `u16` (ms), fade_level `u16`.
//!
//! | kind   | body |
//! |--------|------|
//! | FfErase `0x11`        | effect_id `i16` (0..=0x5f) |
//! | FfPlay `0x12`         | effect_id `i16` (0..=0x5f), count `i32` (at least 1; the `EV_FF` value) |
//! | FfStop `0x13`         | effect_id `i16` (0..=0x5f) (the `EV_FF` value 0) |
//! | FfGain `0x14`         | gain `u16` (the `FF_GAIN` value, 0..=0xffff) |
//! | FfUploadResult `0x15` | effect_id `i16`, errno `i32`: errno 0 = stored, effect_id 0..=0x5f is the slot; errno > 0 = refused (EINVAL 22, ENOSPC 28, ...), effect_id is the request's (may be -1); negative errno refused |
//!
//! ## Lease control (kinds `0x20`..=`0x23`, control stream)
//!
//! | kind   | body |
//! |--------|------|
//! | LeaseOpen `0x20`  | lease_id 16, generation `u32`, controller_id `str8` (1..=64), landing `str8` (1..=128, [`Landing`]), lease_s `u32` (seconds, at least 1) |
//! | LeaseRenew `0x21` | lease_id 16, generation `u32` |
//! | LeaseClose `0x22` | lease_id 16, generation `u32`, reason `str8` (0..=128) |
//! | Hotplug `0x23`    | present `bool` (the origin pad was unplugged: 0, is back: 1) |
//!
//! A landing is one of `seat`, `nested:<seat>`, `tmux:<socket>:<session>[:<pane>]` or
//! `portal:<session>`; each component is non-empty and holds no `:`.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The Linux input UAPI constants this format relies on, by their `linux/input-event-codes.h`
/// and `linux/input.h` names.
pub mod evdev {
    /// Highest EV_KEY code; key codes on the wire are at most this.
    pub const KEY_MAX: u16 = 0x2ff;
    /// Number of EV_KEY codes (KEY_MAX + 1); the descriptor key-count limit.
    pub const KEY_CNT: usize = 0x300;
    /// Highest EV_ABS code; axis codes on the wire are at most this.
    pub const ABS_MAX: u16 = 0x3f;
    /// Number of EV_ABS codes (ABS_MAX + 1); the descriptor axis-count limit.
    pub const ABS_CNT: usize = 0x40;
    /// `input_id.bustype` of a USB device.
    pub const BUS_USB: u16 = 0x03;
    /// `input_id.bustype` of a Bluetooth device.
    pub const BUS_BLUETOOTH: u16 = 0x05;
    /// Rumble effect (`ff_rumble_effect`); carried.
    pub const FF_RUMBLE: u16 = 0x50;
    /// Periodic effect (`ff_periodic_effect`); carried, except the FF_CUSTOM waveform.
    pub const FF_PERIODIC: u16 = 0x51;
    /// Constant-force effect (`ff_constant_effect`); carried.
    pub const FF_CONSTANT: u16 = 0x52;
    /// Spring condition effect; refused.
    pub const FF_SPRING: u16 = 0x53;
    /// Friction condition effect; refused.
    pub const FF_FRICTION: u16 = 0x54;
    /// Damper condition effect; refused.
    pub const FF_DAMPER: u16 = 0x55;
    /// Inertia condition effect; refused.
    pub const FF_INERTIA: u16 = 0x56;
    /// Ramp effect; refused.
    pub const FF_RAMP: u16 = 0x57;
    /// Square periodic waveform.
    pub const FF_SQUARE: u16 = 0x58;
    /// Triangle periodic waveform.
    pub const FF_TRIANGLE: u16 = 0x59;
    /// Sine periodic waveform.
    pub const FF_SINE: u16 = 0x5a;
    /// Rising sawtooth periodic waveform.
    pub const FF_SAW_UP: u16 = 0x5b;
    /// Falling sawtooth periodic waveform.
    pub const FF_SAW_DOWN: u16 = 0x5c;
    /// Custom periodic waveform; refused (its samples are a user-space pointer).
    pub const FF_CUSTOM: u16 = 0x5d;
    /// The device gain pseudo-effect (`EV_FF` code); its value is the gain.
    pub const FF_GAIN: u16 = 0x60;
    /// The most effects a device may hold (equal to FF_GAIN: a larger id would collide with it).
    pub const FF_MAX_EFFECTS: u16 = FF_GAIN;
}

use evdev::{
    ABS_CNT, ABS_MAX, FF_CONSTANT, FF_CUSTOM, FF_MAX_EFFECTS, FF_PERIODIC, FF_RUMBLE, FF_SAW_DOWN,
    FF_SAW_UP, FF_SINE, FF_SQUARE, FF_TRIANGLE, KEY_CNT, KEY_MAX,
};

/// The three magic bytes every message starts with.
pub const MAGIC: [u8; 3] = *b"MIW";
/// The wire version this crate speaks.
pub const VERSION: u8 = 1;
/// Bytes of the header every message starts with.
pub const HEADER_LEN: usize = 7;
/// Bytes of a lease id.
pub const LEASE_ID_LEN: usize = 16;
/// Longest controller_id, in bytes.
pub const MAX_CONTROLLER_ID_LEN: usize = 64;
/// Longest descriptor name, in bytes.
pub const MAX_NAME_LEN: usize = 128;
/// Longest landing, in bytes.
pub const MAX_LANDING_LEN: usize = 128;
/// Longest lease-close reason, in bytes.
pub const MAX_REASON_LEN: usize = 128;
/// Most keys a descriptor may list.
pub const MAX_KEYS: usize = KEY_CNT;
/// Most axes a descriptor may list.
pub const MAX_AXES: usize = ABS_CNT;
/// Largest frame message, header included: one datagram under any tunnel MTU.
pub const MAX_FRAME_LEN: usize = 1200;
/// Largest message of any kind, header included (the largest descriptor).
pub const MAX_MESSAGE_LEN: usize = HEADER_LEN + DESCRIPTOR_MAX_BODY;

/// A lease id: 16 opaque bytes chosen by the lease's opener.
pub type LeaseId = [u8; LEASE_ID_LEN];

/// Bytes of one descriptor axis entry: code plus five `i32`.
const AXIS_ENTRY_LEN: usize = 2 + 5 * 4;
const DESCRIPTOR_MAX_BODY: usize = (1 + MAX_CONTROLLER_ID_LEN)
    + (1 + MAX_NAME_LEN)
    + 4 * 2
    + 1
    + 2
    + 2
    + 2 * MAX_KEYS
    + 1
    + AXIS_ENTRY_LEN * MAX_AXES;
/// Frame body before the bitmap: lease_id, generation, seq, origin_mono_ns, nkeys, naxes.
const FRAME_FIXED_BODY: usize = LEASE_ID_LEN + 4 + 8 + 8 + 2 + 1;
const FRAME_MAX_BODY: usize = frame_len(MAX_KEYS, MAX_AXES) - HEADER_LEN;
/// FfUpload body before the effect parameters: type, id, direction, trigger (2), replay (2).
const FF_UPLOAD_FIXED: usize = 7 * 2;
const FF_ENVELOPE_LEN: usize = 4 * 2;
const FF_RUMBLE_PARAMS: usize = 2 * 2;
const FF_CONSTANT_PARAMS: usize = 2 + FF_ENVELOPE_LEN;
const FF_PERIODIC_PARAMS: usize = 5 * 2 + FF_ENVELOPE_LEN;

// The largest valid descriptor's frames fit a datagram; a limit change that broke this would not compile.
const _: () = assert!(frame_len(MAX_KEYS, MAX_AXES) <= MAX_FRAME_LEN);
const _: () = assert!(MAX_MESSAGE_LEN <= u16::MAX as usize);

/// Bytes of the key bitmap for `nkeys` keys.
const fn bitmap_len(nkeys: usize) -> usize {
    nkeys.div_ceil(8)
}

/// Bytes of a whole frame message (header included) for a descriptor with `nkeys` keys and
/// `naxes` axes.
pub const fn frame_len(nkeys: usize, naxes: usize) -> usize {
    HEADER_LEN + FRAME_FIXED_BODY + bitmap_len(nkeys) + 4 * naxes
}

/// Everything the format refuses. Decoding and encoding share these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The bytes end before the message does.
    Truncated,
    /// Bytes follow the end of the message (body_len, or a field count, says it ended).
    Trailing,
    /// The message does not start with `MIW`.
    BadMagic,
    /// The version byte is not [`VERSION`].
    BadVersion {
        /// The version byte received.
        got: u8,
    },
    /// The kind byte names no message.
    BadKind {
        /// The kind byte received.
        got: u8,
    },
    /// A count or length is over its limit.
    LimitExceeded {
        /// What was over its limit.
        what: &'static str,
    },
    /// A code list is not strictly ascending (sorted and unique).
    NotSorted {
        /// Which list.
        what: &'static str,
    },
    /// Two things that must agree do not (a frame and its descriptor, a message and its decoder).
    Mismatch {
        /// What disagrees.
        what: &'static str,
    },
    /// A string is not UTF-8.
    BadUtf8 {
        /// Which string.
        what: &'static str,
    },
    /// A field holds a value outside its domain.
    Invalid {
        /// Which field, and its domain.
        what: &'static str,
    },
    /// A value Linux defines that this format does not carry.
    Unsupported {
        /// What is not carried.
        what: &'static str,
    },
    /// A force-feedback effect type other than FF_RUMBLE, FF_PERIODIC and FF_CONSTANT.
    UnsupportedEffect {
        /// The `ff_effect.type` received.
        effect_type: u16,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated => write!(f, "input wire: the message is truncated"),
            Error::Trailing => write!(f, "input wire: bytes follow the end of the message"),
            Error::BadMagic => write!(f, "input wire: not a MiOS input wire message (magic is not \"MIW\")"),
            Error::BadVersion { got } => {
                write!(f, "input wire: version {got} is not supported (this build speaks {VERSION})")
            }
            Error::BadKind { got } => write!(f, "input wire: unknown message kind 0x{got:02x}"),
            Error::LimitExceeded { what } => write!(f, "input wire: {what} exceeds its limit"),
            Error::NotSorted { what } => {
                write!(f, "input wire: {what} are not strictly ascending (sorted, no duplicates)")
            }
            Error::Mismatch { what } => write!(f, "input wire: {what} disagree"),
            Error::BadUtf8 { what } => write!(f, "input wire: {what} is not UTF-8"),
            Error::Invalid { what } => write!(f, "input wire: invalid {what}"),
            Error::Unsupported { what } => write!(f, "input wire: {what} is not carried"),
            Error::UnsupportedEffect { effect_type } => write!(
                f,
                "input wire: force-feedback effect type 0x{effect_type:04x} is not carried (only FF_RUMBLE, FF_PERIODIC, FF_CONSTANT)"
            ),
        }
    }
}

impl std::error::Error for Error {}

/// A message kind: the header's fifth byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// `0x01`, [`Descriptor`].
    Descriptor,
    /// `0x02`, [`Frame`].
    Frame,
    /// `0x10`, [`Control::FfUpload`].
    FfUpload,
    /// `0x11`, [`Control::FfErase`].
    FfErase,
    /// `0x12`, [`Control::FfPlay`].
    FfPlay,
    /// `0x13`, [`Control::FfStop`].
    FfStop,
    /// `0x14`, [`Control::FfGain`].
    FfGain,
    /// `0x15`, [`Control::FfUploadResult`].
    FfUploadResult,
    /// `0x20`, [`Control::LeaseOpen`].
    LeaseOpen,
    /// `0x21`, [`Control::LeaseRenew`].
    LeaseRenew,
    /// `0x22`, [`Control::LeaseClose`].
    LeaseClose,
    /// `0x23`, [`Control::Hotplug`].
    Hotplug,
}

impl Kind {
    /// Every kind, in code order.
    pub const ALL: [Kind; 12] = [
        Kind::Descriptor,
        Kind::Frame,
        Kind::FfUpload,
        Kind::FfErase,
        Kind::FfPlay,
        Kind::FfStop,
        Kind::FfGain,
        Kind::FfUploadResult,
        Kind::LeaseOpen,
        Kind::LeaseRenew,
        Kind::LeaseClose,
        Kind::Hotplug,
    ];

    /// The kind byte.
    pub const fn code(self) -> u8 {
        match self {
            Kind::Descriptor => 0x01,
            Kind::Frame => 0x02,
            Kind::FfUpload => 0x10,
            Kind::FfErase => 0x11,
            Kind::FfPlay => 0x12,
            Kind::FfStop => 0x13,
            Kind::FfGain => 0x14,
            Kind::FfUploadResult => 0x15,
            Kind::LeaseOpen => 0x20,
            Kind::LeaseRenew => 0x21,
            Kind::LeaseClose => 0x22,
            Kind::Hotplug => 0x23,
        }
    }

    /// The kind a byte names, if any.
    pub fn from_code(code: u8) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.code() == code)
    }

    /// The largest body this kind may carry; [`Header::parse`] refuses a larger body_len.
    pub const fn max_body_len(self) -> usize {
        match self {
            Kind::Descriptor => DESCRIPTOR_MAX_BODY,
            Kind::Frame => FRAME_MAX_BODY,
            Kind::FfUpload => FF_UPLOAD_FIXED + FF_PERIODIC_PARAMS,
            Kind::FfErase | Kind::FfStop | Kind::FfGain => 2,
            Kind::FfPlay | Kind::FfUploadResult => 2 + 4,
            Kind::LeaseOpen => {
                LEASE_ID_LEN + 4 + (1 + MAX_CONTROLLER_ID_LEN) + (1 + MAX_LANDING_LEN) + 4
            }
            Kind::LeaseRenew => LEASE_ID_LEN + 4,
            Kind::LeaseClose => LEASE_ID_LEN + 4 + 1 + MAX_REASON_LEN,
            Kind::Hotplug => 1,
        }
    }
}

/// A checked message header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// The message kind.
    pub kind: Kind,
    /// Bytes of body after the header.
    pub body_len: u16,
}

impl Header {
    /// Check the first [`HEADER_LEN`] bytes of a message (magic, version, kind, body length
    /// within the kind's limit). Bytes past the header are not looked at, so a stream reader
    /// calls this on the 7 bytes it has and then reads [`Header::message_len`] in all.
    pub fn parse(bytes: &[u8]) -> Result<Header, Error> {
        let Some(&[m0, m1, m2, version, kind, len0, len1]) = bytes.get(..HEADER_LEN) else {
            return Err(Error::Truncated);
        };
        if [m0, m1, m2] != MAGIC {
            return Err(Error::BadMagic);
        }
        if version != VERSION {
            return Err(Error::BadVersion { got: version });
        }
        let kind = Kind::from_code(kind).ok_or(Error::BadKind { got: kind })?;
        let body_len = u16::from_le_bytes([len0, len1]);
        if usize::from(body_len) > kind.max_body_len() {
            return Err(Error::LimitExceeded {
                what: "message body length",
            });
        }
        Ok(Header { kind, body_len })
    }

    /// Bytes of the whole message, header included.
    pub fn message_len(&self) -> usize {
        HEADER_LEN + usize::from(self.body_len)
    }
}

/// The header-checked kind and exact body of one whole message.
fn split(bytes: &[u8]) -> Result<(Kind, &[u8]), Error> {
    let header = Header::parse(bytes)?;
    let body = bytes.get(HEADER_LEN..).ok_or(Error::Truncated)?;
    match body.len().cmp(&usize::from(header.body_len)) {
        std::cmp::Ordering::Less => Err(Error::Truncated),
        std::cmp::Ordering::Greater => Err(Error::Trailing),
        std::cmp::Ordering::Equal => Ok((header.kind, body)),
    }
}

/// The length and character rules of one string field.
struct TextRule {
    what: &'static str,
    min: usize,
    max: usize,
}

const CONTROLLER_ID: TextRule = TextRule {
    what: "controller_id (1..=64 bytes, no control characters)",
    min: 1,
    max: MAX_CONTROLLER_ID_LEN,
};
const NAME: TextRule = TextRule {
    what: "name (0..=128 bytes, no control characters)",
    min: 0,
    max: MAX_NAME_LEN,
};
const LANDING: TextRule = TextRule {
    what: "landing (1..=128 bytes, no control characters)",
    min: 1,
    max: MAX_LANDING_LEN,
};
const REASON: TextRule = TextRule {
    what: "lease close reason (0..=128 bytes, no control characters)",
    min: 0,
    max: MAX_REASON_LEN,
};

fn check_text(s: &str, rule: &TextRule) -> Result<(), Error> {
    if s.len() > rule.max {
        return Err(Error::LimitExceeded { what: rule.what });
    }
    if s.len() < rule.min || s.chars().any(char::is_control) {
        return Err(Error::Invalid { what: rule.what });
    }
    Ok(())
}

/// Checks a force-feedback effect id: 0..FF_MAX_EFFECTS, or -1 where allocation may be asked.
fn check_effect_id(id: i16, allow_allocate: bool) -> Result<(), Error> {
    let slot = u16::try_from(id).is_ok_and(|slot| slot < FF_MAX_EFFECTS);
    if slot || (allow_allocate && id == -1) {
        Ok(())
    } else {
        Err(Error::Invalid {
            what: "effect_id (0..=0x5f, or -1 where the receiver allocates)",
        })
    }
}

/// Little-endian reader over one message body; every read is bounds-checked.
struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if n > self.rest.len() {
            return Err(Error::Truncated);
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, Error> {
        let [b] = self.array::<1>()?;
        Ok(b)
    }

    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn i16(&mut self) -> Result<i16, Error> {
        Ok(i16::from_le_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn i32(&mut self) -> Result<i32, Error> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64, Error> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    fn bool(&mut self, what: &'static str) -> Result<bool, Error> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Invalid { what }),
        }
    }

    /// A `str8`: the length is checked against the rule before any byte is copied.
    fn text(&mut self, rule: &TextRule) -> Result<String, Error> {
        let n = usize::from(self.u8()?);
        if n > rule.max {
            return Err(Error::LimitExceeded { what: rule.what });
        }
        let raw = self.take(n)?;
        let s = std::str::from_utf8(raw).map_err(|_| Error::BadUtf8 { what: rule.what })?;
        check_text(s, rule)?;
        Ok(s.to_owned())
    }

    fn finish(&self) -> Result<(), Error> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(Error::Trailing)
        }
    }
}

/// Little-endian message writer; the header's body_len is filled in by `finish`.
struct Writer {
    kind: Kind,
    buf: Vec<u8>,
}

impl Writer {
    fn new(kind: Kind) -> Writer {
        let mut buf = Vec::with_capacity(HEADER_LEN + kind.max_body_len());
        buf.extend_from_slice(&MAGIC);
        buf.push(VERSION);
        buf.push(kind.code());
        buf.extend_from_slice(&[0, 0]);
        Writer { kind, buf }
    }

    fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn u16(&mut self, v: u16) {
        self.bytes(&v.to_le_bytes());
    }

    fn i16(&mut self, v: i16) {
        self.bytes(&v.to_le_bytes());
    }

    fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }

    fn i32(&mut self, v: i32) {
        self.bytes(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }

    fn i64(&mut self, v: i64) {
        self.bytes(&v.to_le_bytes());
    }

    fn text(&mut self, s: &str, rule: &TextRule) -> Result<(), Error> {
        check_text(s, rule)?;
        let n = u8::try_from(s.len()).map_err(|_| Error::LimitExceeded { what: rule.what })?;
        self.u8(n);
        self.bytes(s.as_bytes());
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<u8>, Error> {
        let body = self.buf.len().saturating_sub(HEADER_LEN);
        let too_long = Error::LimitExceeded {
            what: "message body length",
        };
        if body > self.kind.max_body_len() {
            return Err(too_long);
        }
        let len = u16::try_from(body).map_err(|_| too_long)?;
        let [lo, hi] = len.to_le_bytes();
        if let Some(slot) = self.buf.get_mut(5..HEADER_LEN) {
            slot.copy_from_slice(&[lo, hi]);
        }
        Ok(self.buf)
    }
}

/// How the target recreates the pad.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tier {
    /// `1`: a generic uinput clone from the descriptor's ids, keys and axes.
    UinputClone,
    /// `2`: uhid replay of the origin's HID device.
    UhidReplay,
}

impl Tier {
    /// The tier byte.
    pub const fn code(self) -> u8 {
        match self {
            Tier::UinputClone => 1,
            Tier::UhidReplay => 2,
        }
    }

    /// The tier a byte names; any other byte is refused.
    pub fn from_code(code: u8) -> Result<Tier, Error> {
        match code {
            1 => Ok(Tier::UinputClone),
            2 => Ok(Tier::UhidReplay),
            _ => Err(Error::Unsupported {
                what: "descriptor tier (1 = uinput clone, 2 = uhid replay)",
            }),
        }
    }
}

/// One absolute axis of a descriptor: `struct input_absinfo` without the current value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AxisInfo {
    /// The EV_ABS code (at most ABS_MAX).
    pub code: u16,
    /// `input_absinfo.minimum`.
    pub min: i32,
    /// `input_absinfo.maximum`; at least `min`.
    pub max: i32,
    /// `input_absinfo.fuzz`.
    pub fuzz: i32,
    /// `input_absinfo.flat`.
    pub flat: i32,
    /// `input_absinfo.resolution`.
    pub resolution: i32,
}

/// The pad a lease carries: sent once per lease on the control stream, before any frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Descriptor {
    /// The origin's stable controller id, e.g. `ctl-0123456789abcdef`.
    pub controller_id: String,
    /// The device name to recreate.
    pub name: String,
    /// `input_id.bustype`.
    pub bus: u16,
    /// `input_id.vendor`.
    pub vendor: u16,
    /// `input_id.product`.
    pub product: u16,
    /// `input_id.version`.
    pub version: u16,
    /// How the target recreates the pad.
    pub tier: Tier,
    /// `uinput_setup.ff_effects_max`; 0 = no force feedback.
    pub ff_effects_max: u16,
    /// EV_KEY codes, strictly ascending. A frame's key bitmap follows this order.
    pub keys: Vec<u16>,
    /// Absolute axes, codes strictly ascending. A frame's axis values follow this order.
    pub axes: Vec<AxisInfo>,
}

impl Descriptor {
    /// Enforce every structural rule of the format (string lengths and characters, the tier, the
    /// effect limit, code ranges, ascending unique codes, `min <= max`, and frames that fit a
    /// datagram). Which keys and axes a target accepts is its own policy, not checked here.
    pub fn validate(&self) -> Result<(), Error> {
        check_text(&self.controller_id, &CONTROLLER_ID)?;
        check_text(&self.name, &NAME)?;
        if self.ff_effects_max > FF_MAX_EFFECTS {
            return Err(Error::LimitExceeded {
                what: "ff_effects_max (FF_MAX_EFFECTS is 0x60)",
            });
        }
        if self.keys.len() > MAX_KEYS {
            return Err(Error::LimitExceeded {
                what: "descriptor keys (0x300)",
            });
        }
        if self.keys.iter().any(|&code| code > KEY_MAX) {
            return Err(Error::Invalid {
                what: "key code (KEY_MAX is 0x2ff)",
            });
        }
        if self.keys.windows(2).any(|w| w[0] >= w[1]) {
            return Err(Error::NotSorted {
                what: "descriptor keys",
            });
        }
        if self.axes.len() > MAX_AXES {
            return Err(Error::LimitExceeded {
                what: "descriptor axes (0x40)",
            });
        }
        if self.axes.iter().any(|a| a.code > ABS_MAX) {
            return Err(Error::Invalid {
                what: "axis code (ABS_MAX is 0x3f)",
            });
        }
        if self.axes.windows(2).any(|w| w[0].code >= w[1].code) {
            return Err(Error::NotSorted {
                what: "descriptor axes",
            });
        }
        if self.axes.iter().any(|a| a.min > a.max) {
            return Err(Error::Invalid {
                what: "axis range (min above max)",
            });
        }
        if self.frame_len() > MAX_FRAME_LEN {
            return Err(Error::LimitExceeded {
                what: "frame length for this descriptor (1200 bytes)",
            });
        }
        Ok(())
    }

    /// Bytes of every frame message for this descriptor, header included.
    pub fn frame_len(&self) -> usize {
        frame_len(self.keys.len(), self.axes.len())
    }

    /// Position of a key code in [`Descriptor::keys`] (and so in a frame's bitmap).
    pub fn key_index(&self, code: u16) -> Option<usize> {
        self.keys.binary_search(&code).ok()
    }

    /// Position of an axis code in [`Descriptor::axes`] (and so in a frame's values).
    pub fn axis_index(&self, code: u16) -> Option<usize> {
        self.axes.binary_search_by_key(&code, |a| a.code).ok()
    }

    /// The axis with this code, if the descriptor lists it.
    pub fn axis(&self, code: u16) -> Option<&AxisInfo> {
        self.axis_index(code).and_then(|i| self.axes.get(i))
    }

    /// The body; the caller ([`Control::encode`]) has validated the descriptor.
    fn write(&self, w: &mut Writer) -> Result<(), Error> {
        w.text(&self.controller_id, &CONTROLLER_ID)?;
        w.text(&self.name, &NAME)?;
        w.u16(self.bus);
        w.u16(self.vendor);
        w.u16(self.product);
        w.u16(self.version);
        w.u8(self.tier.code());
        w.u16(self.ff_effects_max);
        let nkeys = u16::try_from(self.keys.len()).map_err(|_| Error::LimitExceeded {
            what: "descriptor keys (0x300)",
        })?;
        w.u16(nkeys);
        for &code in &self.keys {
            w.u16(code);
        }
        let naxes = u8::try_from(self.axes.len()).map_err(|_| Error::LimitExceeded {
            what: "descriptor axes (0x40)",
        })?;
        w.u8(naxes);
        for a in &self.axes {
            w.u16(a.code);
            w.i32(a.min);
            w.i32(a.max);
            w.i32(a.fuzz);
            w.i32(a.flat);
            w.i32(a.resolution);
        }
        Ok(())
    }

    /// The body, bounds-checked as it is read; the caller ([`Control::decode`]) validates the
    /// result.
    fn read(r: &mut Reader<'_>) -> Result<Descriptor, Error> {
        let controller_id = r.text(&CONTROLLER_ID)?;
        let name = r.text(&NAME)?;
        let bus = r.u16()?;
        let vendor = r.u16()?;
        let product = r.u16()?;
        let version = r.u16()?;
        let tier = Tier::from_code(r.u8()?)?;
        let ff_effects_max = r.u16()?;
        let nkeys = usize::from(r.u16()?);
        if nkeys > MAX_KEYS {
            return Err(Error::LimitExceeded {
                what: "descriptor keys (0x300)",
            });
        }
        let keys = r
            .take(2 * nkeys)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let naxes = usize::from(r.u8()?);
        if naxes > MAX_AXES {
            return Err(Error::LimitExceeded {
                what: "descriptor axes (0x40)",
            });
        }
        // Bounds-check the whole axis table before allocating for it.
        let mut table = Reader {
            rest: r.take(AXIS_ENTRY_LEN * naxes)?,
        };
        let mut axes = Vec::with_capacity(naxes);
        for _ in 0..naxes {
            axes.push(AxisInfo {
                code: table.u16()?,
                min: table.i32()?,
                max: table.i32()?,
                fuzz: table.i32()?,
                flat: table.i32()?,
                resolution: table.i32()?,
            });
        }
        Ok(Descriptor {
            controller_id,
            name,
            bus,
            vendor,
            product,
            version,
            tier,
            ff_effects_max,
            keys,
            axes,
        })
    }
}

/// The header fields of a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Stamp {
    /// The lease the frame belongs to.
    pub lease_id: LeaseId,
    /// The lease generation.
    pub generation: u32,
    /// Increases by at least 1 per frame within a generation.
    pub seq: u64,
    /// The origin's CLOCK_MONOTONIC at capture, in nanoseconds.
    pub origin_mono_ns: i64,
}

/// One datagram: the complete pad state, in the order of the lease's [`Descriptor`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Frame {
    /// Lease, generation, sequence and capture time.
    pub stamp: Stamp,
    /// One entry per descriptor key, in descriptor order: true = held.
    pub keys: Vec<bool>,
    /// One value per descriptor axis, in descriptor order.
    pub axes: Vec<i32>,
}

impl Frame {
    /// Build the frame for a pad state: `held` is every key held now, `values` is the current
    /// value of every descriptor axis. A key or axis the descriptor does not list, or a
    /// descriptor axis without a value, is refused: a frame is the full state, never a delta.
    pub fn from_state(
        desc: &Descriptor,
        stamp: Stamp,
        held: &BTreeSet<u16>,
        values: &BTreeMap<u16, i32>,
    ) -> Result<Frame, Error> {
        desc.validate()?;
        if held.iter().any(|&code| desc.key_index(code).is_none()) {
            return Err(Error::Mismatch {
                what: "held keys and descriptor keys",
            });
        }
        if values.keys().any(|&code| desc.axis_index(code).is_none()) {
            return Err(Error::Mismatch {
                what: "axis values and descriptor axes",
            });
        }
        let mut axes = Vec::with_capacity(desc.axes.len());
        for a in &desc.axes {
            let value = values.get(&a.code).ok_or(Error::Mismatch {
                what: "axis values (one per descriptor axis) and descriptor axes",
            })?;
            axes.push(*value);
        }
        let keys = desc.keys.iter().map(|code| held.contains(code)).collect();
        Ok(Frame { stamp, keys, axes })
    }

    /// The key codes this frame holds.
    pub fn held_keys(&self, desc: &Descriptor) -> Result<BTreeSet<u16>, Error> {
        self.check_shape(desc)?;
        Ok(desc
            .keys
            .iter()
            .zip(&self.keys)
            .filter(|(_, &held)| held)
            .map(|(&code, _)| code)
            .collect())
    }

    /// Every axis code with its value in this frame.
    pub fn axis_values(&self, desc: &Descriptor) -> Result<BTreeMap<u16, i32>, Error> {
        self.check_shape(desc)?;
        Ok(desc
            .axes
            .iter()
            .zip(&self.axes)
            .map(|(a, &value)| (a.code, value))
            .collect())
    }

    fn check_shape(&self, desc: &Descriptor) -> Result<(), Error> {
        if desc.keys.len() > MAX_KEYS || desc.axes.len() > MAX_AXES {
            return Err(Error::LimitExceeded {
                what: "descriptor keys or axes",
            });
        }
        if self.keys.len() != desc.keys.len() {
            return Err(Error::Mismatch {
                what: "frame key count and descriptor key count",
            });
        }
        if self.axes.len() != desc.axes.len() {
            return Err(Error::Mismatch {
                what: "frame axis count and descriptor axis count",
            });
        }
        Ok(())
    }

    /// Encode as a datagram for `desc` (the lease's descriptor, validated when it was sent).
    pub fn encode(&self, desc: &Descriptor) -> Result<Vec<u8>, Error> {
        self.check_shape(desc)?;
        let mut w = Writer::new(Kind::Frame);
        w.bytes(&self.stamp.lease_id);
        w.u32(self.stamp.generation);
        w.u64(self.stamp.seq);
        w.i64(self.stamp.origin_mono_ns);
        let nkeys = u16::try_from(self.keys.len())
            .map_err(|_| Error::LimitExceeded { what: "frame keys" })?;
        let naxes = u8::try_from(self.axes.len())
            .map_err(|_| Error::LimitExceeded { what: "frame axes" })?;
        w.u16(nkeys);
        w.u8(naxes);
        for byte in self.keys.chunks(8) {
            let bits = byte
                .iter()
                .enumerate()
                .fold(0u8, |acc, (bit, &held)| acc | (u8::from(held) << bit));
            w.u8(bits);
        }
        for &value in &self.axes {
            w.i32(value);
        }
        w.finish()
    }

    /// Decode a datagram against the lease's descriptor. Only a frame whose key and axis counts
    /// equal the descriptor's, whose unused bitmap bits are zero and whose length is exact
    /// decodes.
    pub fn decode(bytes: &[u8], desc: &Descriptor) -> Result<Frame, Error> {
        let (kind, body) = split(bytes)?;
        if kind != Kind::Frame {
            return Err(Error::Mismatch {
                what: "message kind and decoder (control messages decode with Control::decode)",
            });
        }
        let mut r = Reader { rest: body };
        let stamp = Stamp {
            lease_id: r.array()?,
            generation: r.u32()?,
            seq: r.u64()?,
            origin_mono_ns: r.i64()?,
        };
        let nkeys = usize::from(r.u16()?);
        let naxes = usize::from(r.u8()?);
        if nkeys > MAX_KEYS || naxes > MAX_AXES {
            return Err(Error::LimitExceeded {
                what: "frame keys or axes",
            });
        }
        if nkeys != desc.keys.len() {
            return Err(Error::Mismatch {
                what: "frame key count and descriptor key count",
            });
        }
        if naxes != desc.axes.len() {
            return Err(Error::Mismatch {
                what: "frame axis count and descriptor axis count",
            });
        }
        let bitmap = r.take(bitmap_len(nkeys))?;
        let unused = (bitmap.len() * 8).saturating_sub(nkeys);
        if unused > 0 && bitmap.last().is_some_and(|&b| b >> (8 - unused) != 0) {
            return Err(Error::Invalid {
                what: "key bitmap (bits past the last key must be zero)",
            });
        }
        let keys = bitmap
            .iter()
            .flat_map(|&b| (0..8).map(move |bit| (b >> bit) & 1 == 1))
            .take(nkeys)
            .collect();
        let mut values = Reader {
            rest: r.take(4 * naxes)?,
        };
        let mut axes = Vec::with_capacity(naxes);
        for _ in 0..naxes {
            axes.push(values.i32()?);
        }
        r.finish()?;
        Ok(Frame { stamp, keys, axes })
    }
}

/// `struct ff_envelope`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Envelope {
    /// Duration of the attack, ms.
    pub attack_length: u16,
    /// Level at the start of the attack.
    pub attack_level: u16,
    /// Duration of the fade, ms.
    pub fade_length: u16,
    /// Level at the end of the fade.
    pub fade_level: u16,
}

impl Envelope {
    fn write(&self, w: &mut Writer) {
        w.u16(self.attack_length);
        w.u16(self.attack_level);
        w.u16(self.fade_length);
        w.u16(self.fade_level);
    }

    fn read(r: &mut Reader<'_>) -> Result<Envelope, Error> {
        Ok(Envelope {
            attack_length: r.u16()?,
            attack_level: r.u16()?,
            fade_length: r.u16()?,
            fade_level: r.u16()?,
        })
    }
}

/// A periodic waveform (`ff_periodic_effect.waveform`); FF_CUSTOM is not carried.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Waveform {
    /// FF_SQUARE.
    Square,
    /// FF_TRIANGLE.
    Triangle,
    /// FF_SINE.
    Sine,
    /// FF_SAW_UP.
    SawUp,
    /// FF_SAW_DOWN.
    SawDown,
}

impl Waveform {
    /// The Linux waveform code.
    pub const fn code(self) -> u16 {
        match self {
            Waveform::Square => FF_SQUARE,
            Waveform::Triangle => FF_TRIANGLE,
            Waveform::Sine => FF_SINE,
            Waveform::SawUp => FF_SAW_UP,
            Waveform::SawDown => FF_SAW_DOWN,
        }
    }

    /// The waveform a Linux code names; FF_CUSTOM and non-waveform codes are refused.
    pub fn from_code(code: u16) -> Result<Waveform, Error> {
        match code {
            FF_SQUARE => Ok(Waveform::Square),
            FF_TRIANGLE => Ok(Waveform::Triangle),
            FF_SINE => Ok(Waveform::Sine),
            FF_SAW_UP => Ok(Waveform::SawUp),
            FF_SAW_DOWN => Ok(Waveform::SawDown),
            FF_CUSTOM => Err(Error::Unsupported {
                what: "FF_CUSTOM periodic waveform (its samples are a user-space pointer)",
            }),
            _ => Err(Error::Unsupported {
                what: "periodic waveform (FF_SQUARE..=FF_SAW_DOWN)",
            }),
        }
    }
}

/// The effect-specific half of an upload (the `ff_effect.u` union members this format carries).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Effect {
    /// FF_RUMBLE, `struct ff_rumble_effect`.
    Rumble {
        /// `strong_magnitude`: the heavy (low-frequency) motor.
        strong: u16,
        /// `weak_magnitude`: the light (high-frequency) motor.
        weak: u16,
    },
    /// FF_CONSTANT, `struct ff_constant_effect`.
    Constant {
        /// `level`: strength, signed.
        level: i16,
        /// `envelope`.
        envelope: Envelope,
    },
    /// FF_PERIODIC, `struct ff_periodic_effect` without the custom waveform data.
    Periodic {
        /// `waveform`.
        waveform: Waveform,
        /// `period`, ms.
        period: u16,
        /// `magnitude`: peak value.
        magnitude: i16,
        /// `offset`: mean value.
        offset: i16,
        /// `phase`: horizontal shift.
        phase: u16,
        /// `envelope`.
        envelope: Envelope,
    },
}

impl Effect {
    /// The `ff_effect.type` code.
    pub const fn linux_type(&self) -> u16 {
        match self {
            Effect::Rumble { .. } => FF_RUMBLE,
            Effect::Constant { .. } => FF_CONSTANT,
            Effect::Periodic { .. } => FF_PERIODIC,
        }
    }
}

/// Whether this format carries a Linux effect type: Ok for FF_RUMBLE, FF_PERIODIC and
/// FF_CONSTANT, [`Error::UnsupportedEffect`] for every other code (a uinput service answers an
/// upload of those with EINVAL).
pub fn effect_type_supported(effect_type: u16) -> Result<(), Error> {
    match effect_type {
        FF_RUMBLE | FF_PERIODIC | FF_CONSTANT => Ok(()),
        _ => Err(Error::UnsupportedEffect { effect_type }),
    }
}

/// An effect upload (`EVIOCSFF` / `UI_BEGIN_FF_UPLOAD`): `struct ff_effect` field by field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FfUpload {
    /// `ff_effect.id`: -1 asks the receiver to allocate; else the slot, 0..=0x5f.
    pub effect_id: i16,
    /// `ff_effect.direction`.
    pub direction: u16,
    /// `ff_trigger.button`.
    pub trigger_button: u16,
    /// `ff_trigger.interval`, ms.
    pub trigger_interval: u16,
    /// `ff_replay.length`, ms.
    pub replay_length_ms: u16,
    /// `ff_replay.delay`, ms.
    pub replay_delay_ms: u16,
    /// The effect type and its parameters.
    pub effect: Effect,
}

impl FfUpload {
    fn write(&self, w: &mut Writer) {
        w.u16(self.effect.linux_type());
        w.i16(self.effect_id);
        w.u16(self.direction);
        w.u16(self.trigger_button);
        w.u16(self.trigger_interval);
        w.u16(self.replay_length_ms);
        w.u16(self.replay_delay_ms);
        match self.effect {
            Effect::Rumble { strong, weak } => {
                w.u16(strong);
                w.u16(weak);
            }
            Effect::Constant { level, envelope } => {
                w.i16(level);
                envelope.write(w);
            }
            Effect::Periodic {
                waveform,
                period,
                magnitude,
                offset,
                phase,
                envelope,
            } => {
                w.u16(waveform.code());
                w.u16(period);
                w.i16(magnitude);
                w.i16(offset);
                w.u16(phase);
                envelope.write(w);
            }
        }
    }

    fn read(r: &mut Reader<'_>) -> Result<FfUpload, Error> {
        let effect_type = r.u16()?;
        effect_type_supported(effect_type)?;
        let effect_id = r.i16()?;
        let direction = r.u16()?;
        let trigger_button = r.u16()?;
        let trigger_interval = r.u16()?;
        let replay_length_ms = r.u16()?;
        let replay_delay_ms = r.u16()?;
        // The parameters are read from exactly the effect type's share of the body.
        let size = match effect_type {
            FF_RUMBLE => FF_RUMBLE_PARAMS,
            FF_CONSTANT => FF_CONSTANT_PARAMS,
            _ => FF_PERIODIC_PARAMS,
        };
        let mut p = Reader {
            rest: r.take(size)?,
        };
        let effect = match effect_type {
            FF_RUMBLE => Effect::Rumble {
                strong: p.u16()?,
                weak: p.u16()?,
            },
            FF_CONSTANT => Effect::Constant {
                level: p.i16()?,
                envelope: Envelope::read(&mut p)?,
            },
            _ => Effect::Periodic {
                waveform: Waveform::from_code(p.u16()?)?,
                period: p.u16()?,
                magnitude: p.i16()?,
                offset: p.i16()?,
                phase: p.u16()?,
                envelope: Envelope::read(&mut p)?,
            },
        };
        Ok(FfUpload {
            effect_id,
            direction,
            trigger_button,
            trigger_interval,
            replay_length_ms,
            replay_delay_ms,
            effect,
        })
    }
}

/// Where a lease lands on the target.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Landing {
    /// `seat`: the target's own seat.
    Seat,
    /// `nested:<seat>`: a nested session on that seat.
    Nested {
        /// The seat.
        seat: String,
    },
    /// `tmux:<socket>:<session>[:<pane>]`: a tmux session, optionally one pane.
    Tmux {
        /// The tmux socket.
        socket: String,
        /// The session.
        session: String,
        /// The pane, if the lease is for one pane.
        pane: Option<String>,
    },
    /// `portal:<session>`: a remote-desktop portal session.
    Portal {
        /// The portal session.
        session: String,
    },
}

const LANDING_GRAMMAR: &str =
    "landing (seat | nested:<seat> | tmux:<socket>:<session>[:<pane>] | portal:<session>; components non-empty, no ':')";

impl Landing {
    /// Parse the wire form; only a string that [`Landing`]'s `Display` reproduces exactly parses.
    pub fn parse(s: &str) -> Result<Landing, Error> {
        check_text(s, &LANDING)?;
        let mut parts = s.split(':');
        let head = parts.next().unwrap_or_default();
        let rest: Vec<&str> = parts.collect();
        let landing = match (head, rest.as_slice()) {
            ("seat", []) => Landing::Seat,
            ("nested", [seat]) => Landing::Nested {
                seat: (*seat).to_owned(),
            },
            ("tmux", [socket, session]) => Landing::Tmux {
                socket: (*socket).to_owned(),
                session: (*session).to_owned(),
                pane: None,
            },
            ("tmux", [socket, session, pane]) => Landing::Tmux {
                socket: (*socket).to_owned(),
                session: (*session).to_owned(),
                pane: Some((*pane).to_owned()),
            },
            ("portal", [session]) => Landing::Portal {
                session: (*session).to_owned(),
            },
            _ => {
                return Err(Error::Invalid {
                    what: LANDING_GRAMMAR,
                })
            }
        };
        landing.validate()?;
        Ok(landing)
    }

    /// Enforce the grammar on a constructed value: non-empty components without `:`, and the
    /// whole wire form within 128 bytes and free of control characters.
    pub fn validate(&self) -> Result<(), Error> {
        let components: Vec<&str> = match self {
            Landing::Seat => Vec::new(),
            Landing::Nested { seat } => vec![seat],
            Landing::Tmux {
                socket,
                session,
                pane,
            } => [
                Some(socket.as_str()),
                Some(session.as_str()),
                pane.as_deref(),
            ]
            .into_iter()
            .flatten()
            .collect(),
            Landing::Portal { session } => vec![session],
        };
        if components.iter().any(|c| c.is_empty() || c.contains(':')) {
            return Err(Error::Invalid {
                what: LANDING_GRAMMAR,
            });
        }
        check_text(&self.to_string(), &LANDING)
    }
}

impl fmt::Display for Landing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Landing::Seat => write!(f, "seat"),
            Landing::Nested { seat } => write!(f, "nested:{seat}"),
            Landing::Tmux {
                socket,
                session,
                pane: None,
            } => write!(f, "tmux:{socket}:{session}"),
            Landing::Tmux {
                socket,
                session,
                pane: Some(pane),
            } => write!(f, "tmux:{socket}:{session}:{pane}"),
            Landing::Portal { session } => write!(f, "portal:{session}"),
        }
    }
}

/// Opens (or re-opens, with a new generation) a lease of the origin pad on the target.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LeaseOpen {
    /// The lease id.
    pub lease_id: LeaseId,
    /// The lease generation; frames of older generations are dropped.
    pub generation: u32,
    /// The origin's controller id (as in the descriptor).
    pub controller_id: String,
    /// Where the pad lands.
    pub landing: Landing,
    /// Lease length in seconds; it ends unless renewed. At least 1.
    pub lease_s: u32,
}

impl LeaseOpen {
    fn validate(&self) -> Result<(), Error> {
        check_text(&self.controller_id, &CONTROLLER_ID)?;
        self.landing.validate()?;
        if self.lease_s == 0 {
            return Err(Error::Invalid {
                what: "lease_s (at least 1 second)",
            });
        }
        Ok(())
    }
}

/// A control-stream message: everything except [`Frame`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Control {
    /// The pad a lease carries.
    Descriptor(Descriptor),
    /// Store an effect.
    FfUpload(FfUpload),
    /// Erase a stored effect.
    FfErase {
        /// The effect slot.
        effect_id: i16,
    },
    /// Play a stored effect `count` times.
    FfPlay {
        /// The effect slot.
        effect_id: i16,
        /// Repetitions, at least 1.
        count: i32,
    },
    /// Stop a playing effect.
    FfStop {
        /// The effect slot.
        effect_id: i16,
    },
    /// Set the device gain.
    FfGain {
        /// The gain, 0..=0xffff.
        gain: u16,
    },
    /// The answer to an [`Control::FfUpload`].
    FfUploadResult {
        /// errno 0: the slot now holding the effect; else the request's effect_id.
        effect_id: i16,
        /// 0 on success, else a positive errno value.
        errno: i32,
    },
    /// Open a lease.
    LeaseOpen(LeaseOpen),
    /// Renew a lease for another lease_s.
    LeaseRenew {
        /// The lease id.
        lease_id: LeaseId,
        /// The generation renewed.
        generation: u32,
    },
    /// Close a lease.
    LeaseClose {
        /// The lease id.
        lease_id: LeaseId,
        /// The generation closed.
        generation: u32,
        /// Why, for logs.
        reason: String,
    },
    /// The origin pad went away (false) or came back (true); the lease stays open.
    Hotplug {
        /// Whether the origin pad is present.
        present: bool,
    },
}

impl Control {
    /// The message kind.
    pub fn kind(&self) -> Kind {
        match self {
            Control::Descriptor(_) => Kind::Descriptor,
            Control::FfUpload(_) => Kind::FfUpload,
            Control::FfErase { .. } => Kind::FfErase,
            Control::FfPlay { .. } => Kind::FfPlay,
            Control::FfStop { .. } => Kind::FfStop,
            Control::FfGain { .. } => Kind::FfGain,
            Control::FfUploadResult { .. } => Kind::FfUploadResult,
            Control::LeaseOpen(_) => Kind::LeaseOpen,
            Control::LeaseRenew { .. } => Kind::LeaseRenew,
            Control::LeaseClose { .. } => Kind::LeaseClose,
            Control::Hotplug { .. } => Kind::Hotplug,
        }
    }

    /// Enforce every rule of the format on this message; encode and decode both apply it.
    pub fn validate(&self) -> Result<(), Error> {
        match self {
            Control::Descriptor(d) => d.validate(),
            Control::FfUpload(u) => check_effect_id(u.effect_id, true),
            Control::FfErase { effect_id } | Control::FfStop { effect_id } => {
                check_effect_id(*effect_id, false)
            }
            Control::FfPlay { effect_id, count } => {
                check_effect_id(*effect_id, false)?;
                if *count < 1 {
                    return Err(Error::Invalid {
                        what: "play count (at least 1; FfStop stops)",
                    });
                }
                Ok(())
            }
            Control::FfGain { .. } | Control::LeaseRenew { .. } | Control::Hotplug { .. } => Ok(()),
            Control::FfUploadResult { effect_id, errno } => {
                if *errno < 0 {
                    return Err(Error::Invalid {
                        what: "errno (0, or a positive errno value)",
                    });
                }
                check_effect_id(*effect_id, *errno != 0)
            }
            Control::LeaseOpen(open) => open.validate(),
            Control::LeaseClose { reason, .. } => check_text(reason, &REASON),
        }
    }

    /// Encode for the control stream; an invalid message is refused, never sent.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let mut w = Writer::new(self.kind());
        match self {
            Control::Descriptor(d) => d.write(&mut w)?,
            Control::FfUpload(u) => u.write(&mut w),
            Control::FfErase { effect_id } | Control::FfStop { effect_id } => w.i16(*effect_id),
            Control::FfPlay { effect_id, count } => {
                w.i16(*effect_id);
                w.i32(*count);
            }
            Control::FfGain { gain } => w.u16(*gain),
            Control::FfUploadResult { effect_id, errno } => {
                w.i16(*effect_id);
                w.i32(*errno);
            }
            Control::LeaseOpen(open) => {
                w.bytes(&open.lease_id);
                w.u32(open.generation);
                w.text(&open.controller_id, &CONTROLLER_ID)?;
                w.text(&open.landing.to_string(), &LANDING)?;
                w.u32(open.lease_s);
            }
            Control::LeaseRenew {
                lease_id,
                generation,
            } => {
                w.bytes(lease_id);
                w.u32(*generation);
            }
            Control::LeaseClose {
                lease_id,
                generation,
                reason,
            } => {
                w.bytes(lease_id);
                w.u32(*generation);
                w.text(reason, &REASON)?;
            }
            Control::Hotplug { present } => w.u8(u8::from(*present)),
        }
        w.finish()
    }

    /// Decode one whole control-stream message (exactly [`Header::message_len`] bytes).
    pub fn decode(bytes: &[u8]) -> Result<Control, Error> {
        let (kind, body) = split(bytes)?;
        let mut r = Reader { rest: body };
        let msg = match kind {
            Kind::Descriptor => Control::Descriptor(Descriptor::read(&mut r)?),
            Kind::Frame => {
                return Err(Error::Mismatch {
                    what: "message kind and decoder (frames decode with Frame::decode against their descriptor)",
                })
            }
            Kind::FfUpload => Control::FfUpload(FfUpload::read(&mut r)?),
            Kind::FfErase => Control::FfErase {
                effect_id: r.i16()?,
            },
            Kind::FfPlay => Control::FfPlay {
                effect_id: r.i16()?,
                count: r.i32()?,
            },
            Kind::FfStop => Control::FfStop {
                effect_id: r.i16()?,
            },
            Kind::FfGain => Control::FfGain { gain: r.u16()? },
            Kind::FfUploadResult => Control::FfUploadResult {
                effect_id: r.i16()?,
                errno: r.i32()?,
            },
            Kind::LeaseOpen => Control::LeaseOpen(LeaseOpen {
                lease_id: r.array()?,
                generation: r.u32()?,
                controller_id: r.text(&CONTROLLER_ID)?,
                landing: Landing::parse(&r.text(&LANDING)?)?,
                lease_s: r.u32()?,
            }),
            Kind::LeaseRenew => Control::LeaseRenew {
                lease_id: r.array()?,
                generation: r.u32()?,
            },
            Kind::LeaseClose => Control::LeaseClose {
                lease_id: r.array()?,
                generation: r.u32()?,
                reason: r.text(&REASON)?,
            },
            Kind::Hotplug => Control::Hotplug {
                present: r.bool("hotplug present (0 or 1)")?,
            },
        };
        r.finish()?;
        msg.validate()?;
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::evdev::*;
    use super::*;

    // Codes of the golden pad, by their linux/input-event-codes.h names.
    const KEY_RECORD: u16 = 0xa7;
    const BTN_SOUTH: u16 = 0x130;
    const BTN_EAST: u16 = 0x131;
    const BTN_NORTH: u16 = 0x133;
    const BTN_WEST: u16 = 0x134;
    const BTN_TL: u16 = 0x136;
    const BTN_TR: u16 = 0x137;
    const BTN_SELECT: u16 = 0x13a;
    const BTN_START: u16 = 0x13b;
    const BTN_MODE: u16 = 0x13c;
    const BTN_THUMBL: u16 = 0x13d;
    const BTN_THUMBR: u16 = 0x13e;
    const ABS_X: u16 = 0x00;
    const ABS_Y: u16 = 0x01;
    const ABS_Z: u16 = 0x02;
    const ABS_RX: u16 = 0x03;
    const ABS_RY: u16 = 0x04;
    const ABS_RZ: u16 = 0x05;
    const ABS_HAT0X: u16 = 0x10;
    const ABS_HAT0Y: u16 = 0x11;

    fn hex(s: &str) -> Vec<u8> {
        let digits: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        assert_eq!(digits.len() % 2, 0, "odd hex digit count in {s:?}");
        digits
            .chunks(2)
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
            .collect()
    }

    fn stick(code: u16) -> AxisInfo {
        AxisInfo {
            code,
            min: -32768,
            max: 32767,
            fuzz: 16,
            flat: 128,
            resolution: 0,
        }
    }

    fn trigger(code: u16) -> AxisInfo {
        AxisInfo {
            code,
            min: 0,
            max: 1023,
            fuzz: 0,
            flat: 0,
            resolution: 0,
        }
    }

    fn hat(code: u16) -> AxisInfo {
        AxisInfo {
            code,
            min: -1,
            max: 1,
            fuzz: 0,
            flat: 0,
            resolution: 0,
        }
    }

    /// An Xbox Series X|S pad on USB as xpad reports it (no BTN_C, BTN_Z, BTN_TL2, BTN_TR2;
    /// the Share button is KEY_RECORD; triggers 0..1023; 16 memless effects).
    fn xbox() -> Descriptor {
        Descriptor {
            controller_id: "ctl-0123456789abcdef".into(),
            name: "Microsoft Xbox Series S|X Controller".into(),
            bus: BUS_USB,
            vendor: 0x045e,
            product: 0x0b12,
            version: 0x0509,
            tier: Tier::UinputClone,
            ff_effects_max: 16,
            keys: vec![
                KEY_RECORD, BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_SELECT,
                BTN_START, BTN_MODE, BTN_THUMBL, BTN_THUMBR,
            ],
            axes: vec![
                stick(ABS_X),
                stick(ABS_Y),
                trigger(ABS_Z),
                stick(ABS_RX),
                stick(ABS_RY),
                trigger(ABS_RZ),
                hat(ABS_HAT0X),
                hat(ABS_HAT0Y),
            ],
        }
    }

    const XBOX_DESCRIPTOR_HEX: &str = concat!(
        "4d4957 01 01 1001 ", // header: "MIW", v1, Descriptor, body_len 272
        "14 6374 6c2d 3031 3233 3435 3637 3839 6162 6364 6566 ", // controller_id, 20 bytes
        "24 4d69 6372 6f73 6f66 7420 5862 6f78 2053 6572 6965 7320 537c 5820 436f 6e74 726f 6c6c 6572 ", // name, 36 bytes
        "0300 5e04 120b 0905 ", // bus USB, vendor 045e, product 0b12, version 0509
        "01 1000 ",             // tier 1 (uinput clone), ff_effects_max 16
        "0c00 ",                // nkeys 12
        "a700 3001 3101 3301 3401 3601 3701 3a01 3b01 3c01 3d01 3e01 ", // KEY_RECORD, BTN_SOUTH..BTN_THUMBR
        "08 ",                  // naxes 8
        "0000 0080ffff ff7f0000 10000000 80000000 00000000 ", // ABS_X -32768..32767 fuzz 16 flat 128
        "0100 0080ffff ff7f0000 10000000 80000000 00000000 ", // ABS_Y
        "0200 00000000 ff030000 00000000 00000000 00000000 ", // ABS_Z 0..1023
        "0300 0080ffff ff7f0000 10000000 80000000 00000000 ", // ABS_RX
        "0400 0080ffff ff7f0000 10000000 80000000 00000000 ", // ABS_RY
        "0500 00000000 ff030000 00000000 00000000 00000000 ", // ABS_RZ 0..1023
        "1000 ffffffff 01000000 00000000 00000000 00000000 ", // ABS_HAT0X -1..1
        "1100 ffffffff 01000000 00000000 00000000 00000000 ", // ABS_HAT0Y -1..1
    );

    fn lease_id() -> LeaseId {
        [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ]
    }

    fn xbox_frame() -> Frame {
        Frame {
            stamp: Stamp {
                lease_id: lease_id(),
                generation: 7,
                seq: 0x0102_0304_0506_0708,
                origin_mono_ns: 0x1234_5678_9abc,
            },
            // BTN_SOUTH, BTN_TR and BTN_MODE held.
            keys: vec![
                false, true, false, false, false, false, true, false, false, true, false, false,
            ],
            axes: vec![-1200, 32767, 0, 513, -32768, 1023, -1, 1],
        }
    }

    const XBOX_FRAME_HEX: &str = concat!(
        "4d4957 01 02 4900 ",                   // header: Frame, body_len 73
        "00010203 04050607 08090a0b 0c0d0e0f ", // lease_id
        "07000000 ",                            // generation 7
        "0807060504030201 ",                    // seq 0x0102030405060708
        "bc9a785634120000 ",                    // origin_mono_ns 0x123456789abc
        "0c00 08 ",                             // nkeys 12, naxes 8
        "42 02 ",                               // keys 1 (BTN_SOUTH), 6 (BTN_TR), 9 (BTN_MODE)
        "50fbffff ff7f0000 00000000 01020000 0080ffff ff030000 ffffffff 01000000", // -1200 32767 0 513 -32768 1023 -1 1
    );

    fn golden_control() -> Vec<(&'static str, Control, &'static str)> {
        vec![
            (
                "descriptor",
                Control::Descriptor(xbox()),
                XBOX_DESCRIPTOR_HEX,
            ),
            (
                "ff upload rumble",
                Control::FfUpload(FfUpload {
                    effect_id: 0,
                    direction: 0,
                    trigger_button: 0,
                    trigger_interval: 0,
                    replay_length_ms: 500,
                    replay_delay_ms: 0,
                    effect: Effect::Rumble {
                        strong: 0xc000,
                        weak: 0x4000,
                    },
                }),
                concat!(
                    "4d4957 01 10 1200 ", // FfUpload, body 18
                    "5000 0000 0000 ",    // FF_RUMBLE, id 0, direction 0
                    "0000 0000 ",         // trigger button, interval
                    "f401 0000 ",         // replay length 500 ms, delay 0
                    "00c0 0040",          // strong 0xc000, weak 0x4000
                ),
            ),
            (
                "ff upload constant",
                Control::FfUpload(FfUpload {
                    effect_id: -1,
                    direction: 0x4000,
                    trigger_button: BTN_SOUTH,
                    trigger_interval: 100,
                    replay_length_ms: 1000,
                    replay_delay_ms: 50,
                    effect: Effect::Constant {
                        level: -12000,
                        envelope: Envelope {
                            attack_length: 100,
                            attack_level: 0x2000,
                            fade_length: 200,
                            fade_level: 0x1000,
                        },
                    },
                }),
                concat!(
                    "4d4957 01 10 1800 ",  // FfUpload, body 24
                    "5200 ffff 0040 ",     // FF_CONSTANT, id -1 (allocate), direction 0x4000 (left)
                    "3001 6400 ",          // trigger BTN_SOUTH, interval 100 ms
                    "e803 3200 ",          // replay 1000 ms after 50 ms
                    "20d1 ",               // level -12000
                    "6400 0020 c800 0010", // envelope: attack 100 ms to 0x2000, fade 200 ms to 0x1000
                ),
            ),
            (
                "ff upload periodic",
                Control::FfUpload(FfUpload {
                    effect_id: 3,
                    direction: 0x8000,
                    trigger_button: 0,
                    trigger_interval: 0,
                    replay_length_ms: 2000,
                    replay_delay_ms: 0,
                    effect: Effect::Periodic {
                        waveform: Waveform::Sine,
                        period: 50,
                        magnitude: 0x7fff,
                        offset: -256,
                        phase: 0x4000,
                        envelope: Envelope {
                            attack_length: 10,
                            attack_level: 0,
                            fade_length: 20,
                            fade_level: 0x7fff,
                        },
                    },
                }),
                concat!(
                    "4d4957 01 10 2000 ",        // FfUpload, body 32
                    "5100 0300 0080 ",           // FF_PERIODIC, id 3, direction 0x8000 (up)
                    "0000 0000 ",                // no trigger
                    "d007 0000 ",                // replay 2000 ms, no delay
                    "5a00 3200 ff7f 00ff 0040 ", // FF_SINE, period 50, magnitude 0x7fff, offset -256, phase 0x4000
                    "0a00 0000 1400 ff7f",       // envelope
                ),
            ),
            (
                "ff erase",
                Control::FfErase { effect_id: 3 },
                "4d4957 01 11 0200 0300",
            ),
            (
                "ff play",
                Control::FfPlay {
                    effect_id: 3,
                    count: 1,
                },
                "4d4957 01 12 0600 0300 01000000",
            ),
            (
                "ff stop",
                Control::FfStop { effect_id: 3 },
                "4d4957 01 13 0200 0300",
            ),
            (
                "ff gain",
                Control::FfGain { gain: 0xc000 },
                "4d4957 01 14 0200 00c0",
            ),
            (
                "ff upload result ok",
                Control::FfUploadResult {
                    effect_id: 3,
                    errno: 0,
                },
                "4d4957 01 15 0600 0300 00000000",
            ),
            (
                "ff upload result ENOSPC",
                Control::FfUploadResult {
                    effect_id: -1,
                    errno: 28,
                },
                "4d4957 01 15 0600 ffff 1c000000",
            ),
            (
                "lease open",
                Control::LeaseOpen(LeaseOpen {
                    lease_id: lease_id(),
                    generation: 7,
                    controller_id: "ctl-0123456789abcdef".into(),
                    landing: Landing::Tmux {
                        socket: "mios-human".into(),
                        session: "main".into(),
                        pane: Some("%1".into()),
                    },
                    lease_s: 30,
                }),
                concat!(
                    "4d4957 01 20 4500 ",                                    // LeaseOpen, body 69
                    "00010203 04050607 08090a0b 0c0d0e0f ",                  // lease_id
                    "07000000 ",                                             // generation 7
                    "14 6374 6c2d 3031 3233 3435 3637 3839 6162 6364 6566 ", // controller_id
                    "17 746d 7578 3a6d 696f 732d 6875 6d61 6e3a 6d61 696e 3a25 31 ", // "tmux:mios-human:main:%1"
                    "1e000000",                                                      // lease_s 30
                ),
            ),
            (
                "lease renew",
                Control::LeaseRenew {
                    lease_id: lease_id(),
                    generation: 8,
                },
                "4d4957 01 21 1400 00010203 04050607 08090a0b 0c0d0e0f 08000000",
            ),
            (
                "lease close",
                Control::LeaseClose {
                    lease_id: lease_id(),
                    generation: 8,
                    reason: "idle".into(),
                },
                "4d4957 01 22 1900 00010203 04050607 08090a0b 0c0d0e0f 08000000 04 69646c65",
            ),
            (
                "hotplug",
                Control::Hotplug { present: true },
                "4d4957 01 23 0100 01",
            ),
        ]
    }

    #[test]
    fn golden_control_vectors_encode_and_decode() {
        for (name, value, vector) in golden_control() {
            let bytes = hex(vector);
            assert_eq!(value.encode().unwrap(), bytes, "{name}: encode != vector");
            assert_eq!(
                Control::decode(&bytes).unwrap(),
                value,
                "{name}: decode != value"
            );
            let header = Header::parse(&bytes).unwrap();
            assert_eq!(header.kind, value.kind(), "{name}");
            assert_eq!(header.message_len(), bytes.len(), "{name}");
        }
    }

    #[test]
    fn golden_frame_vector_encodes_and_decodes() {
        let desc = xbox();
        let bytes = hex(XBOX_FRAME_HEX);
        assert_eq!(xbox_frame().encode(&desc).unwrap(), bytes);
        assert_eq!(Frame::decode(&bytes, &desc).unwrap(), xbox_frame());
        assert_eq!(bytes.len(), desc.frame_len());
    }

    #[test]
    fn frame_state_helpers_round_trip() {
        let desc = xbox();
        let held: BTreeSet<u16> = [BTN_SOUTH, BTN_TR, BTN_MODE].into();
        let values: BTreeMap<u16, i32> = [
            (ABS_X, -1200),
            (ABS_Y, 32767),
            (ABS_Z, 0),
            (ABS_RX, 513),
            (ABS_RY, -32768),
            (ABS_RZ, 1023),
            (ABS_HAT0X, -1),
            (ABS_HAT0Y, 1),
        ]
        .into();
        let frame = Frame::from_state(&desc, xbox_frame().stamp, &held, &values).unwrap();
        assert_eq!(frame, xbox_frame());
        assert_eq!(frame.held_keys(&desc).unwrap(), held);
        assert_eq!(frame.axis_values(&desc).unwrap(), values);

        let mut stray = held.clone();
        stray.insert(0x132); // BTN_C: this pad has none
        assert!(matches!(
            Frame::from_state(&desc, Stamp::default(), &stray, &values),
            Err(Error::Mismatch { .. })
        ));
        let mut missing = values.clone();
        missing.remove(&ABS_RZ);
        assert!(matches!(
            Frame::from_state(&desc, Stamp::default(), &held, &missing),
            Err(Error::Mismatch { .. })
        ));
        let mut extra = values.clone();
        extra.insert(0x06, 0); // ABS_THROTTLE: not on this pad
        assert!(matches!(
            Frame::from_state(&desc, Stamp::default(), &held, &extra),
            Err(Error::Mismatch { .. })
        ));
    }

    /// Every valid descriptor at its limits: 0x300 keys, 0x40 axes, longest strings.
    fn largest() -> Descriptor {
        Descriptor {
            controller_id: "c".repeat(MAX_CONTROLLER_ID_LEN),
            name: "n".repeat(MAX_NAME_LEN),
            bus: u16::MAX,
            vendor: u16::MAX,
            product: u16::MAX,
            version: u16::MAX,
            tier: Tier::UhidReplay,
            ff_effects_max: FF_MAX_EFFECTS,
            keys: (0..=KEY_MAX).collect(),
            axes: (0..=ABS_MAX)
                .map(|code| AxisInfo {
                    code,
                    min: i32::MIN,
                    max: i32::MAX,
                    fuzz: i32::MIN,
                    flat: i32::MAX,
                    resolution: -1,
                })
                .collect(),
        }
    }

    fn empty() -> Descriptor {
        Descriptor {
            controller_id: "c".into(),
            name: String::new(),
            bus: 0,
            vendor: 0,
            product: 0,
            version: 0,
            tier: Tier::UinputClone,
            ff_effects_max: 0,
            keys: Vec::new(),
            axes: Vec::new(),
        }
    }

    #[test]
    fn largest_valid_descriptor_frame_fits_a_datagram() {
        let desc = largest();
        desc.validate().unwrap();
        let frame = Frame {
            stamp: Stamp {
                lease_id: [0xff; LEASE_ID_LEN],
                generation: u32::MAX,
                seq: u64::MAX,
                origin_mono_ns: i64::MIN,
            },
            keys: vec![true; MAX_KEYS],
            axes: vec![i32::MIN; MAX_AXES],
        };
        let bytes = frame.encode(&desc).unwrap();
        assert_eq!(bytes.len(), 398);
        assert!(bytes.len() <= MAX_FRAME_LEN);
        assert_eq!(bytes.len(), frame_len(MAX_KEYS, MAX_AXES));
        assert_eq!(Frame::decode(&bytes, &desc).unwrap(), frame);

        let control = Control::Descriptor(desc);
        let encoded = control.encode().unwrap();
        assert_eq!(encoded.len(), MAX_MESSAGE_LEN);
        assert_eq!(Control::decode(&encoded).unwrap(), control);
    }

    #[test]
    fn edge_cases_round_trip() {
        let desc = empty();
        let control = Control::Descriptor(desc.clone());
        let bytes = control.encode().unwrap();
        assert_eq!(bytes.len(), HEADER_LEN + 17);
        assert_eq!(Control::decode(&bytes).unwrap(), control);
        let frame = Frame {
            stamp: Stamp::default(),
            keys: Vec::new(),
            axes: Vec::new(),
        };
        let bytes = frame.encode(&desc).unwrap();
        assert_eq!(bytes.len(), HEADER_LEN + FRAME_FIXED_BODY);
        assert_eq!(Frame::decode(&bytes, &desc).unwrap(), frame);

        // A key count that is not a multiple of 8 leaves unused bitmap bits.
        let mut nine = empty();
        nine.keys = (BTN_SOUTH..BTN_SOUTH + 9).collect();
        let frame = Frame {
            stamp: Stamp::default(),
            keys: vec![true; 9],
            axes: Vec::new(),
        };
        let bytes = frame.encode(&nine).unwrap();
        assert_eq!(&bytes[HEADER_LEN + FRAME_FIXED_BODY..], &[0xff, 0x01]);
        assert_eq!(Frame::decode(&bytes, &nine).unwrap(), frame);

        for landing in [
            Landing::Seat,
            Landing::Nested {
                seat: "seat0".into(),
            },
            Landing::Tmux {
                socket: "mios-human".into(),
                session: "main".into(),
                pane: None,
            },
            Landing::Portal {
                session: "/org/freedesktop/portal/desktop/session/1_42/mios".into(),
            },
        ] {
            let msg = Control::LeaseOpen(LeaseOpen {
                lease_id: [0xa5; LEASE_ID_LEN],
                generation: u32::MAX,
                controller_id: "x".repeat(MAX_CONTROLLER_ID_LEN),
                landing: landing.clone(),
                lease_s: u32::MAX,
            });
            assert_eq!(Control::decode(&msg.encode().unwrap()).unwrap(), msg);
            assert_eq!(Landing::parse(&landing.to_string()).unwrap(), landing);
        }
        let close = Control::LeaseClose {
            lease_id: [0; LEASE_ID_LEN],
            generation: 0,
            reason: "r".repeat(MAX_REASON_LEN),
        };
        let bytes = close.encode().unwrap();
        assert_eq!(bytes.len(), HEADER_LEN + Kind::LeaseClose.max_body_len());
        assert_eq!(Control::decode(&bytes).unwrap(), close);
        let empty_reason = Control::LeaseClose {
            lease_id: [0; LEASE_ID_LEN],
            generation: 0,
            reason: String::new(),
        };
        assert_eq!(
            Control::decode(&empty_reason.encode().unwrap()).unwrap(),
            empty_reason
        );
        for msg in [
            Control::FfPlay {
                effect_id: (FF_MAX_EFFECTS - 1) as i16,
                count: i32::MAX,
            },
            Control::FfGain { gain: 0 },
            Control::Hotplug { present: false },
        ] {
            assert_eq!(Control::decode(&msg.encode().unwrap()).unwrap(), msg);
        }
    }

    /// What a golden vector decodes to, on its own stream.
    enum Golden {
        Control(Control),
        Frame(Descriptor, Frame),
    }

    impl Golden {
        /// Decode as the vector's stream does; Ok carries the re-encoding and whether the
        /// decoded value equals the golden one.
        fn decode(&self, bytes: &[u8]) -> Result<(Vec<u8>, bool), Error> {
            match self {
                Golden::Control(golden) => {
                    let msg = Control::decode(bytes)?;
                    Ok((msg.encode().unwrap(), msg == *golden))
                }
                Golden::Frame(desc, golden) => {
                    let frame = Frame::decode(bytes, desc)?;
                    Ok((frame.encode(desc).unwrap(), frame == *golden))
                }
            }
        }
    }

    /// Every golden vector with the value it decodes to.
    fn all_vectors() -> Vec<(&'static str, Vec<u8>, Golden)> {
        let mut out: Vec<_> = golden_control()
            .into_iter()
            .map(|(name, value, vector)| (name, hex(vector), Golden::Control(value)))
            .collect();
        out.push((
            "frame",
            hex(XBOX_FRAME_HEX),
            Golden::Frame(xbox(), xbox_frame()),
        ));
        out
    }

    #[test]
    fn every_truncation_of_every_vector_is_refused() {
        for (name, bytes, golden) in all_vectors() {
            for n in 0..bytes.len() {
                assert_eq!(
                    golden.decode(&bytes[..n]).err(),
                    Some(Error::Truncated),
                    "{name}: prefix of {n} bytes"
                );
            }
            let mut long = bytes.clone();
            long.push(0);
            assert_eq!(
                golden.decode(&long).err(),
                Some(Error::Trailing),
                "{name}: one byte too many"
            );
        }
    }

    #[test]
    fn every_single_byte_change_is_refused_or_a_different_valid_value() {
        let mut changed_and_valid = 0usize;
        for (name, bytes, golden) in all_vectors() {
            for i in 0..bytes.len() {
                for v in (0..=u8::MAX).filter(|v| *v != bytes[i]) {
                    let mut m = bytes.clone();
                    m[i] = v;
                    if let Ok((reencoded, same)) = golden.decode(&m) {
                        assert!(
                            !same,
                            "{name}: byte {i} = {v:#04x} decoded to the original value"
                        );
                        assert_eq!(reencoded, m, "{name}: byte {i} = {v:#04x} is not canonical");
                        changed_and_valid += 1;
                    }
                }
            }
        }
        // Payload bytes (ids, values, bitmap bits) do decode to other valid messages.
        assert!(changed_and_valid > 1000, "{changed_and_valid}");
    }

    #[test]
    fn unknown_version_and_kind_are_refused() {
        let desc = xbox();
        for (name, bytes, golden) in all_vectors() {
            for v in (0..=u8::MAX).filter(|v| *v != VERSION) {
                let mut m = bytes.clone();
                m[3] = v;
                assert_eq!(golden.decode(&m).err(), Some(Error::BadVersion { got: v }));
            }
            for k in (0..=u8::MAX).filter(|k| Kind::from_code(*k).is_none()) {
                let mut m = bytes.clone();
                m[4] = k;
                assert_eq!(
                    Control::decode(&m).err(),
                    Some(Error::BadKind { got: k }),
                    "{name}"
                );
                assert_eq!(
                    Frame::decode(&m, &desc).err(),
                    Some(Error::BadKind { got: k }),
                    "{name}"
                );
            }
            let mut m = bytes.clone();
            m[0] = b'X';
            assert_eq!(Control::decode(&m).err(), Some(Error::BadMagic));
        }
        // A frame is not a control message, nor the reverse.
        assert!(matches!(
            Control::decode(&hex(XBOX_FRAME_HEX)),
            Err(Error::Mismatch { .. })
        ));
        assert!(matches!(
            Frame::decode(&hex(XBOX_DESCRIPTOR_HEX), &desc),
            Err(Error::Mismatch { .. })
        ));
        for kind in Kind::ALL {
            assert_eq!(Kind::from_code(kind.code()), Some(kind));
        }
    }

    #[test]
    fn hostile_lengths_are_refused_before_allocation() {
        // body_len beyond the kind's limit: refused from the 7-byte header alone.
        for kind in Kind::ALL {
            let too_long = u16::try_from(kind.max_body_len() + 1).unwrap();
            let mut head = vec![b'M', b'I', b'W', VERSION, kind.code()];
            head.extend_from_slice(&too_long.to_le_bytes());
            assert!(matches!(
                Header::parse(&head),
                Err(Error::LimitExceeded { .. })
            ));
        }
        let mut head = hex("4d4957 01 01 ffff");
        assert!(matches!(
            Header::parse(&head),
            Err(Error::LimitExceeded { .. })
        ));
        // A descriptor claiming 0xffff keys is refused at the count, not after reading.
        let mut body = hex("01 63 00 0000 0000 0000 0000 01 0000 ffff");
        body.extend(std::iter::repeat_n(0u8, 64));
        head = vec![b'M', b'I', b'W', VERSION, 0x01];
        head.extend_from_slice(&u16::try_from(body.len()).unwrap().to_le_bytes());
        head.extend(body);
        assert!(matches!(
            Control::decode(&head),
            Err(Error::LimitExceeded {
                what: "descriptor keys (0x300)"
            })
        ));
        // ... and 0xff axes at the axis count.
        let mut body = hex("01 63 00 0000 0000 0000 0000 01 0000 0000 ff");
        body.extend(std::iter::repeat_n(0u8, 64));
        let mut msg = vec![b'M', b'I', b'W', VERSION, 0x01];
        msg.extend_from_slice(&u16::try_from(body.len()).unwrap().to_le_bytes());
        msg.extend(body);
        assert!(matches!(
            Control::decode(&msg),
            Err(Error::LimitExceeded {
                what: "descriptor axes (0x40)"
            })
        ));
        // A string length past its field's limit is refused before the bytes are copied.
        let mut msg = hex("4d4957 01 22 9500 00010203 04050607 08090a0b 0c0d0e0f 08000000 81");
        msg.extend(std::iter::repeat_n(b'r', 0x80));
        assert!(matches!(
            Control::decode(&msg),
            Err(Error::LimitExceeded { .. })
        ));
    }

    #[test]
    fn descriptor_structure_is_enforced() {
        let ok = xbox();
        ok.validate().unwrap();
        let refuse = |d: Descriptor| {
            let err = d.validate().unwrap_err();
            assert_eq!(Control::Descriptor(d).encode().unwrap_err(), err);
            err
        };
        let mut d = ok.clone();
        d.keys.swap(1, 2);
        assert!(matches!(refuse(d), Error::NotSorted { .. }));
        let mut d = ok.clone();
        d.keys.insert(1, BTN_SOUTH);
        assert!(matches!(refuse(d), Error::NotSorted { .. }));
        let mut d = ok.clone();
        d.keys.push(KEY_MAX + 1);
        assert!(matches!(refuse(d), Error::Invalid { .. }));
        let mut d = ok.clone();
        d.axes.swap(0, 1);
        assert!(matches!(refuse(d), Error::NotSorted { .. }));
        let mut d = ok.clone();
        d.axes.push(hat(ABS_HAT0Y));
        assert!(matches!(refuse(d), Error::NotSorted { .. }));
        let mut d = ok.clone();
        d.axes.push(hat(ABS_MAX + 1));
        assert!(matches!(refuse(d), Error::Invalid { .. }));
        let mut d = ok.clone();
        d.axes[0].min = 1;
        d.axes[0].max = 0;
        assert!(matches!(refuse(d), Error::Invalid { .. }));
        let mut d = ok.clone();
        d.ff_effects_max = FF_MAX_EFFECTS + 1;
        assert!(matches!(refuse(d), Error::LimitExceeded { .. }));
        let mut d = ok.clone();
        d.controller_id = "c".repeat(MAX_CONTROLLER_ID_LEN + 1);
        assert!(matches!(refuse(d), Error::LimitExceeded { .. }));
        let mut d = ok.clone();
        d.controller_id = String::new();
        assert!(matches!(refuse(d), Error::Invalid { .. }));
        let mut d = ok.clone();
        d.name = "n".repeat(MAX_NAME_LEN + 1);
        assert!(matches!(refuse(d), Error::LimitExceeded { .. }));
        let mut d = ok.clone();
        d.name = "pad\0".into();
        assert!(matches!(refuse(d), Error::Invalid { .. }));
        let mut d = largest();
        d.keys.push(0x300);
        assert!(matches!(refuse(d), Error::LimitExceeded { .. }));

        // Tier is checked on the wire: byte 3 and 0 are refused.
        let mut bytes = hex(XBOX_DESCRIPTOR_HEX);
        let tier_at = HEADER_LEN + 21 + 37 + 8;
        assert_eq!(bytes[tier_at], 1);
        for bad in [0u8, 3, 0xff] {
            bytes[tier_at] = bad;
            assert!(matches!(
                Control::decode(&bytes),
                Err(Error::Unsupported { .. })
            ));
        }
        // Invalid UTF-8 in the name.
        let mut bytes = hex(XBOX_DESCRIPTOR_HEX);
        bytes[HEADER_LEN + 21 + 1] = 0xff;
        assert!(matches!(
            Control::decode(&bytes),
            Err(Error::BadUtf8 { .. })
        ));
    }

    #[test]
    fn frame_shape_is_enforced() {
        let desc = xbox();
        let bytes = hex(XBOX_FRAME_HEX);
        // Against a descriptor with one key fewer, or one axis fewer.
        let mut fewer_keys = desc.clone();
        fewer_keys.keys.pop();
        assert!(matches!(
            Frame::decode(&bytes, &fewer_keys),
            Err(Error::Mismatch { .. })
        ));
        assert!(matches!(
            xbox_frame().encode(&fewer_keys),
            Err(Error::Mismatch { .. })
        ));
        let mut fewer_axes = desc.clone();
        fewer_axes.axes.pop();
        assert!(matches!(
            Frame::decode(&bytes, &fewer_axes),
            Err(Error::Mismatch { .. })
        ));
        assert!(matches!(
            xbox_frame().held_keys(&fewer_keys),
            Err(Error::Mismatch { .. })
        ));
        assert!(matches!(
            xbox_frame().axis_values(&fewer_axes),
            Err(Error::Mismatch { .. })
        ));
        // Each of the 4 unused bits of the 12-key bitmap is refused.
        let last = HEADER_LEN + FRAME_FIXED_BODY + 1;
        for bit in 4..8 {
            let mut m = bytes.clone();
            m[last] |= 1 << bit;
            assert!(matches!(
                Frame::decode(&m, &desc),
                Err(Error::Invalid {
                    what: "key bitmap (bits past the last key must be zero)"
                })
            ));
        }
    }

    #[test]
    fn force_feedback_rules_are_enforced() {
        let upload = |effect_type: u16| {
            let mut m = hex(concat!(
                "4d4957 01 10 1200 ",
                "5000 0000 0000 0000 0000 f401 0000 00c0 0040"
            ));
            m[HEADER_LEN..HEADER_LEN + 2].copy_from_slice(&effect_type.to_le_bytes());
            Control::decode(&m)
        };
        assert!(upload(FF_RUMBLE).is_ok());
        for effect_type in [
            FF_SPRING,
            FF_FRICTION,
            FF_DAMPER,
            FF_INERTIA,
            FF_RAMP,
            0,
            FF_GAIN,
            0xffff,
        ] {
            assert_eq!(
                upload(effect_type).err(),
                Some(Error::UnsupportedEffect { effect_type })
            );
            assert_eq!(
                effect_type_supported(effect_type),
                Err(Error::UnsupportedEffect { effect_type })
            );
        }
        // FF_CUSTOM and non-waveform codes in a periodic upload.
        let periodic = |waveform: u16| {
            let mut m = hex(concat!(
                "4d4957 01 10 2000 5100 0300 0080 0000 0000 d007 0000 ",
                "5a00 3200 ff7f 00ff 0040 0a00 0000 1400 ff7f"
            ));
            m[HEADER_LEN + 14..HEADER_LEN + 16].copy_from_slice(&waveform.to_le_bytes());
            Control::decode(&m)
        };
        for code in [FF_SQUARE, FF_TRIANGLE, FF_SINE, FF_SAW_UP, FF_SAW_DOWN] {
            assert!(periodic(code).is_ok());
            assert_eq!(Waveform::from_code(code).unwrap().code(), code);
        }
        for code in [FF_CUSTOM, FF_RAMP, 0, FF_GAIN] {
            assert!(matches!(periodic(code), Err(Error::Unsupported { .. })));
        }
        // Effect ids: slots 0..0x60, -1 only where the receiver allocates or reports a refusal.
        let id_rule = |msg: Control| msg.encode().err();
        assert!(id_rule(Control::FfErase { effect_id: 0x5f }).is_none());
        for bad in [-1, 0x60, i16::MIN, i16::MAX] {
            assert!(matches!(
                id_rule(Control::FfErase { effect_id: bad }),
                Some(Error::Invalid { .. })
            ));
            assert!(matches!(
                id_rule(Control::FfStop { effect_id: bad }),
                Some(Error::Invalid { .. })
            ));
            assert!(matches!(
                id_rule(Control::FfPlay {
                    effect_id: bad,
                    count: 1
                }),
                Some(Error::Invalid { .. })
            ));
        }
        assert!(matches!(
            id_rule(Control::FfPlay {
                effect_id: 0,
                count: 0
            }),
            Some(Error::Invalid { .. })
        ));
        assert!(matches!(
            id_rule(Control::FfUploadResult {
                effect_id: 0,
                errno: -22
            }),
            Some(Error::Invalid { .. })
        ));
        assert!(matches!(
            id_rule(Control::FfUploadResult {
                effect_id: -1,
                errno: 0
            }),
            Some(Error::Invalid { .. })
        ));
        assert!(id_rule(Control::FfUploadResult {
            effect_id: -1,
            errno: 22
        })
        .is_none());
        let Ok(Control::FfUpload(mut upload_msg)) = upload(FF_RUMBLE) else {
            panic!("the rumble upload vector decodes");
        };
        upload_msg.effect_id = -2;
        assert!(matches!(
            Control::FfUpload(upload_msg).encode(),
            Err(Error::Invalid { .. })
        ));
        // A play count of 0 on the wire is refused (FfStop stops).
        assert!(matches!(
            Control::decode(&hex("4d4957 01 12 0600 0300 00000000")),
            Err(Error::Invalid { .. })
        ));
    }

    #[test]
    fn lease_rules_are_enforced() {
        for bad in [
            "",
            "seat:",
            "seat:x",
            "SEAT",
            "nested",
            "nested:",
            "tmux:s",
            "tmux::main",
            "tmux:s:",
            "tmux:s:main:",
            "tmux:s:main:%1:x",
            "portal:",
            "portal:a:b",
            "usbip:host",
            "nested:seat\t0",
        ] {
            assert!(Landing::parse(bad).is_err(), "{bad:?}");
        }
        assert!(matches!(
            Landing::parse(&format!("nested:{}", "s".repeat(MAX_LANDING_LEN))),
            Err(Error::LimitExceeded { .. })
        ));
        let colon = Landing::Nested { seat: "a:b".into() };
        assert!(colon.validate().is_err());
        let open = |landing: Landing, lease_s: u32, controller_id: &str| {
            Control::LeaseOpen(LeaseOpen {
                lease_id: lease_id(),
                generation: 1,
                controller_id: controller_id.into(),
                landing,
                lease_s,
            })
            .encode()
        };
        assert!(open(Landing::Seat, 1, "c").is_ok());
        assert!(matches!(
            open(Landing::Seat, 0, "c"),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            open(Landing::Seat, 1, ""),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(open(colon, 1, "c"), Err(Error::Invalid { .. })));
        assert!(matches!(
            Control::LeaseClose {
                lease_id: lease_id(),
                generation: 1,
                reason: "r".repeat(MAX_REASON_LEN + 1)
            }
            .encode(),
            Err(Error::LimitExceeded { .. })
        ));
        // Hotplug present is a strict bool.
        for v in 2..=u8::MAX {
            let mut m = hex("4d4957 01 23 0100 01");
            m[HEADER_LEN] = v;
            assert!(matches!(Control::decode(&m), Err(Error::Invalid { .. })));
        }
    }

    #[test]
    fn errors_display_what_failed() {
        let cases = [
            (Error::Truncated, "truncated"),
            (Error::Trailing, "follow"),
            (Error::BadMagic, "MIW"),
            (Error::BadVersion { got: 9 }, "version 9"),
            (Error::BadKind { got: 0x7e }, "0x7e"),
            (Error::LimitExceeded { what: "keys" }, "keys exceeds"),
            (
                Error::NotSorted { what: "axes" },
                "axes are not strictly ascending",
            ),
            (Error::Mismatch { what: "counts" }, "counts disagree"),
            (Error::BadUtf8 { what: "name" }, "name is not UTF-8"),
            (Error::Invalid { what: "tier" }, "invalid tier"),
            (
                Error::Unsupported { what: "FF_CUSTOM" },
                "FF_CUSTOM is not carried",
            ),
            (Error::UnsupportedEffect { effect_type: 0x53 }, "0x0053"),
        ];
        for (err, needle) in cases {
            let text = err.to_string();
            assert!(text.contains(needle), "{text:?} lacks {needle:?}");
            let _: &dyn std::error::Error = &err;
        }
    }
}
