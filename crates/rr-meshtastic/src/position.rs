//! Writing `meshtastic.Position` — the payload of a `POSITION_APP` frame.
//!
//! The read half lives in [`crate::ports::decode_position`]; this is the half
//! that has to put something on air. There are two reasons it is one file and
//! not a few lines inside the daemon's scheduler:
//!
//! * **The wire layout is not ours to invent.** Every tag and wire type comes
//!   from the nanopb descriptor the firmware actually compiles against, so each
//!   field below carries its `mesh.pb.h` line. `latitude_i` is `sfixed32` (four
//!   bytes, little endian) while `altitude` is `int32` (a varint) — the same
//!   message, two different encodings, and a hand-rolled writer that guesses one
//!   of them produces something no node can decode.
//! * **Precision is firmware arithmetic, not a rounding choice.** A fixed
//!   position is broadcast coarsely on purpose, at a precision the operator
//!   sets, and firmware truncates with a specific mask-then-centre formula
//!   (`PositionPrecision.cpp:50-63`). A "near enough" shift would put a marker
//!   in the right county but not on the right hill and, worse, would put a
//!   position on air that the operator never chose.
//!
//! What this module deliberately does **not** do: no signing (that is
//! [`crate::identity::signed_position`]), no encryption, no channel choice, and
//! no scheduling. It takes degrees and seconds and gives bytes.

/// `meshtastic_PortNum_POSITION_APP = 3`
/// (`references/firmware/src/mesh/generated/meshtastic/portnums.pb.h:43`).
///
/// Re-exported from [`crate::identity`], where the signing side needs it too, so
/// the encoder and this module cannot drift to two different port numbers.
pub use crate::identity::PORTNUM_POSITION_APP;

/// `meshtastic_Position_LocSource_LOC_MANUAL = 1`
/// (`mesh.pb.h:493-502`): the position came from an operator or an app, not from
/// a receiver on this node. Firmware writes exactly this when
/// `config.position.fixed_position` is set (`PositionModule.cpp:223-226`), which
/// is the only way this daemon ever has coordinates to publish.
pub const LOC_MANUAL: u32 = 1;

/// `meshtastic_Position_AltSource_ALT_MANUAL = 1` (`mesh.pb.h:506-517`).
/// Paired with an altitude typed into a config file rather than measured.
pub const ALT_MANUAL: u32 = 1;

/// One position to put on air.
///
/// `time_s` is both `time` (tag 4) and `timestamp` (tag 7): the position
/// protocol's two clocks are the packet's own send time and the fix's time, and
/// a fixed position has no separate fix clock, so firmware's own fixed-position
/// path fills `time` from the RTC and leaves the rest
/// (`PositionModule.cpp:210-236`). Writing both keeps a peer's "how stale is
/// this" arithmetic meaningful instead of leaving one of them zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    /// `latitude_i`: degrees × 1e7, rounded. See [`lat_from_deg`].
    pub lat_i: i32,
    /// `longitude_i`: degrees × 1e7, rounded.
    pub lon_i: i32,
    /// `altitude` in metres above MSL, when the operator gave one. `None` is not
    /// "sea level" — it is the absent field, and a peer shows no altitude at
    /// all. (``PositionModule.cpp`: `altitude` is only written when the
    /// `PositionFlags::ALTITUDE` bit is set, `:229-236`.)
    pub alt_m: Option<i32>,
    /// `precision_bits`: how many top bits of each coordinate survive. 1–32;
    /// 32 is full precision, and firmware's clamp is `min(p, 32)`
    /// (`PositionPrecision.cpp:74`).
    pub precision_bits: u32,
    /// Seconds since 1970 — the packet's `time`, and the fix time in
    /// `timestamp`.
    pub time_s: u32,
    /// `seq_number` (tag 22): firmware bumps it per position it sends so a
    /// receiver can spot a lost update (`PositionModule.cpp:197`). Zero is
    /// elided, so a caller that has no counter passes 0 and says nothing.
    pub seq: u32,
    /// `next_update` (tag 21): seconds until the next one, which is the
    /// broadcast interval for a fixed position — firmware's own comment says to
    /// use the interval when updates are periodic (`mesh.pb.h:984-988`).
    pub next_update_s: u32,
}

/// Latitude in degrees → `degrees × 1e7`, or `None` when it is not a
/// coordinate.
///
/// The scale is not a preference: `mesh.proto`'s own comment on `latitude_i`
/// is "multiply by 1e-7 to get degrees in floating point"
/// (`mesh.pb.h:914-915`). Refusing out-of-range and non-finite input here
/// rather than rounding it means a typo cannot become a marker in the wrong
/// ocean — the same rule [`crate::ports`] applies when it reads one back.
pub fn lat_from_deg(deg: f64) -> Option<i32> {
    scale(deg, 90.0)
}

/// Longitude in degrees → `degrees × 1e7`. Same rule as [`lat_from_deg`],
/// with the wider bound a longitude actually has: ±180, not ±90.
pub fn lon_from_deg(deg: f64) -> Option<i32> {
    scale(deg, 180.0)
}

/// The shared half: finite, inside ±`bound`, and inside `i32` once scaled.
///
/// The order is deliberate. `is_finite` also rejects NaN, which no comparison
/// against a bound would catch, and the `i32` check comes after the ranged check
/// but before the cast — `as i32` saturates, so an unguarded cast would turn a
/// value just past `i32::MAX` into the largest possible coordinate.
fn scale(deg: f64, bound: f64) -> Option<i32> {
    if !deg.is_finite() || !(-bound..=bound).contains(&deg) {
        return None;
    }
    let v = (deg * 1e7).round();
    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&v) {
        return None;
    }
    Some(v as i32)
}

/// Firmware's precision truncation, ported line for line
/// (`PositionPrecision.cpp:50-63`).
///
/// Two steps that are easy to get wrong and are why this is a function: the mask
/// keeps the top `precision` bits, and then **half a bucket is added** so the
/// result is the middle of the cell rather than its low edge. Dropping the add
/// biases every reported position south-west by half a cell.
pub fn truncate_coordinate(coord: i32, precision: u32) -> i32 {
    if precision == 0 || precision >= 32 {
        return coord;
    }
    // `uint32_t coordinateBits = static_cast<uint32_t>(coordinate)` — the sign
    // bit is part of the bucket arithmetic, not a sign-magnitude hazard.
    let bits = coord as u32;
    let mut truncated = bits & (u32::MAX << (32 - precision));
    truncated += 1u32 << (31 - precision);
    truncated as i32
}

/// The `mesh.proto.Position` payload — the bytes inside `Data.payload`, **not**
/// the `Data` envelope around them.
///
/// Field order is ascending by number, as nanopb writes it, and each singleton
/// that is zero is absent: proto3 has no presence for these, and firmware's own
/// encoder (`pb_encode_to_bytes` over `meshtastic_Position_msg`) drops them.
/// `location_source`/`altitude_source` are enums whose zero is `UNSET`, so
/// `LOC_MANUAL`/`ALT_MANUAL` are present values and go on the wire.
pub fn encode(spec: &Spec) -> Vec<u8> {
    let mut out = Vec::with_capacity(40);
    // 1: `sfixed32 latitude_i` — wire type 5, four bytes LE (`mesh.pb.h:2285`,
    // FIELDLIST `SFIXED32` at `:2564`).
    out.reserve(5);
    put_tag(&mut out, 1, Wire::Fixed32);
    out.extend_from_slice(&spec.lat_i.to_le_bytes());
    // 2: `sfixed32 longitude_i`.
    put_tag(&mut out, 2, Wire::Fixed32);
    out.extend_from_slice(&spec.lon_i.to_le_bytes());
    // 3: `int32 altitude` — a varint, and a negative one sign-extends to 64
    // bits exactly like `rx_rssi` does in [`crate::envelope`].
    if let Some(alt) = spec.alt_m {
        put_tag(&mut out, 3, Wire::Varint);
        out.extend(varint(alt as i64 as u64));
    }
    // 4: `fixed32 time` — seconds since 1970.
    if spec.time_s != 0 {
        put_tag(&mut out, 4, Wire::Fixed32);
        out.extend_from_slice(&spec.time_s.to_le_bytes());
    }
    // 5: `location_source` — always `LOC_MANUAL` here; a fixed position is one
    // an operator set, which is precisely what firmware says about it.
    put_tag(&mut out, 5, Wire::Varint);
    out.extend(varint(u64::from(LOC_MANUAL)));
    // 6: `altitude_source` — firmware writes it only alongside an altitude
    // (`PositionModule.cpp:229-236`), so it is absent when there is none.
    if spec.alt_m.is_some() {
        put_tag(&mut out, 6, Wire::Varint);
        out.extend(varint(u64::from(ALT_MANUAL)));
    }
    // 7: `fixed32 timestamp` — the same instant here; a fixed position has no
    // separate fix clock.
    if spec.time_s != 0 {
        put_tag(&mut out, 7, Wire::Fixed32);
        out.extend_from_slice(&spec.time_s.to_le_bytes());
    }
    // 21: `uint32 next_update`.
    if spec.next_update_s != 0 {
        put_tag(&mut out, 21, Wire::Varint);
        out.extend(varint(u64::from(spec.next_update_s)));
    }
    // 22: `uint32 seq_number`.
    if spec.seq != 0 {
        put_tag(&mut out, 22, Wire::Varint);
        out.extend(varint(u64::from(spec.seq)));
    }
    // 23: `uint32 precision_bits` — always emitted, even at 32, because
    // firmware records the effective precision it applied
    // (`PositionPrecision.cpp:74-75`).
    put_tag(&mut out, 23, Wire::Varint);
    out.extend(varint(u64::from(spec.precision_bits.clamp(1, 32))));
    out
}

/// [`encode`] with both coordinates truncated to `spec.precision_bits` first.
///
/// Firmware truncates before it builds the packet — `applyPositionPrecision`
/// rewrites `latitude_i`/`longitude_i` in place and then re-encodes
/// (`PositionPrecision.cpp:74-81`) — so a caller that wants firmware's own
/// behaviour calls this, not [`encode`] on raw coordinates.
pub fn encode_truncated(spec: &Spec) -> Vec<u8> {
    let bits = spec.precision_bits.clamp(1, 32);
    let moved = Spec {
        lat_i: truncate_coordinate(spec.lat_i, bits),
        lon_i: truncate_coordinate(spec.lon_i, bits),
        ..*spec
    };
    encode(&moved)
}

/// The exact precision bits firmware applies for a channel, clamped the way
/// `getPositionPrecisionForChannel` clamps it.
///
/// `MAX_POSITION_PRECISION_PUBLIC_KEY` is 15
/// (`references/firmware/src/mesh/PositionPrecision.h:11`): a publicly
/// decryptable channel may not carry a finer position than that, because
/// "anyone can read it" and a precise fix on a public channel is a privacy
/// accident rather than a design. The daemon has one Meshtastic channel and
/// knows whether its key is published, so it can apply the same clamp instead of
/// publishing something the peer network would never publish on that air.
pub fn clamp_for_channel(precision: u32, public_key: bool) -> u32 {
    let p = precision.clamp(1, 32);
    if public_key {
        p.min(MAX_POSITION_PRECISION_PUBLIC_KEY)
    } else {
        p
    }
}

/// `MAX_POSITION_PRECISION_PUBLIC_KEY` —
/// `references/firmware/src/mesh/PositionPrecision.h:11`, the cap
/// [`clamp_for_channel`] applies.
pub const MAX_POSITION_PRECISION_PUBLIC_KEY: u32 = 15;

/// The two protobuf wire types this file writes. Groups (3, 4) are a deprecated
/// encoding nothing in this protocol emits, so they are not representable here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wire {
    Varint = 0,
    Fixed32 = 5,
}

/// Write one field's key, the tag varint: `number << 3 | wire_type`.
///
/// The tag is **not** always one byte — from field 16 up a tag is two bytes —
/// and this message's own tags 21–23 are past that line, so the key goes through
/// the same LEB128 the values do. Special-casing the low tags into one `push`
/// would have produced a stream a decoder reads as a different field entirely.
fn put_tag(out: &mut Vec<u8>, number: u32, wire: Wire) {
    let key = u64::from((number << 3) | wire as u32);
    out.extend(varint(key));
}

/// LEB128, little-endian 7-bit groups — protobuf's varint, and the encoding of a
/// negative `int32` is 64-bit sign-extended (`9 bytes of 0xff` then `0x01` for
/// −1).
fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    loop {
        let byte = u8::try_from(value & 0x7f).unwrap_or(0);
        value >>= 7;
        if value == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec {
            lat_i: 377_749_000,
            lon_i: -122_419_400,
            alt_m: Some(100),
            precision_bits: 32,
            time_s: 1_765_000_000,
            seq: 7,
            next_update_s: 21_960,
        }
    }

    /// The whole layout, byte for byte, built by hand here rather than by a
    /// second call to `encode` — a test written against the encoder cannot find
    /// a wrong tag.
    #[test]
    fn the_wire_bytes_are_the_ones_firmware_decodes() {
        let got = encode(&spec());
        let mut want: Vec<u8> = Vec::new();
        // 1 sfixed32 lat
        want.push(0x0D);
        want.extend_from_slice(&377_749_000i32.to_le_bytes());
        // 2 sfixed32 lon
        want.push(0x15);
        want.extend_from_slice(&(-122_419_400i32).to_le_bytes());
        // 3 int32 altitude 100
        want.push(0x18);
        want.push(100);
        // 4 fixed32 time
        want.push(0x25);
        want.extend_from_slice(&1_765_000_000u32.to_le_bytes());
        // 5 location_source = LOC_MANUAL
        want.extend_from_slice(&[0x28, 1]);
        // 6 altitude_source = ALT_MANUAL
        want.extend_from_slice(&[0x30, 1]);
        // 7 fixed32 timestamp
        want.push(0x3D);
        want.extend_from_slice(&1_765_000_000u32.to_le_bytes());
        // 21 next_update 21960 = 0x55C8 → varint 0xC8 0xAB 0x01
        want.extend_from_slice(&[0xa8, 0x01]);
        want.extend_from_slice(&[0xc8, 0xab, 0x01]);
        // 22 seq 7, tag = 176 → 0xB0 0x01
        want.extend_from_slice(&[0xb0, 0x01, 7]);
        // 23 precision_bits 32, tag = 184 → 0xB8 0x01
        want.extend_from_slice(&[0xb8, 0x01, 32]);
        assert_eq!(got, want);
        // And the read half agrees with the write half.
        let p = crate::ports::decode_position(&got).expect("a Position");
        assert_eq!(p.latitude_i, Some(377_749_000));
        assert_eq!(p.longitude_i, Some(-122_419_400));
        assert_eq!(p.altitude_m, Some(100));
        assert_eq!(p.location_source, Some(LOC_MANUAL));
        assert_eq!(p.altitude_source, Some(ALT_MANUAL));
        assert_eq!(p.precision_bits, Some(32));
    }

    /// A negative `int32` is not a one-byte varint: protobuf sign-extends it to
    /// 64 bits. This is the same trap `rx_rssi` documents in `envelope.rs`, and
    /// getting it wrong puts −100 m below the sea floor as a huge positive.
    #[test]
    fn a_negative_altitude_is_sign_extended_to_ten_bytes() {
        let out = encode(&Spec {
            alt_m: Some(-100),
            ..spec()
        });
        assert!(
            out.windows(10)
                .any(|w| w == [0x9c, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]),
            "a negative int32 must be sign-extended: {out:02x?}"
        );
        let p = crate::ports::decode_position(&out).expect("a Position");
        assert_eq!(p.altitude_m, Some(-100));
        // And the altitude came with a source, which is firmware's rule.
        assert_eq!(p.altitude_source, Some(ALT_MANUAL));
    }

    /// No altitude means no tag 3 and no tag 6 — "unset" must not become "0 m at
    /// manual". Reading it back shows both fields absent.
    #[test]
    fn no_altitude_writes_neither_field() {
        let out = encode(&Spec {
            alt_m: None,
            ..spec()
        });
        assert_eq!(out[0], 0x0D);
        assert!(!out.contains(&0x18), "no altitude tag: {out:02x?}");
        assert!(!out.contains(&0x30), "no altitude_source tag: {out:02x?}");
        let p = crate::ports::decode_position(&out).expect("a Position");
        assert_eq!(p.altitude_m, None);
        assert_eq!(p.altitude_source, None);
        assert_eq!(p.latitude_i, Some(377_749_000));
    }

    /// Firmware's mask-then-centre arithmetic, computed here from the formula
    /// rather than from the function under test.
    #[test]
    fn precision_truncation_is_firmwares_mask_then_centre() {
        let case = |coord: i32, precision: u32| {
            let bits = coord as u32;
            let mut truncated = bits & (u32::MAX << (32 - precision));
            truncated += 1u32 << (31 - precision);
            truncated as i32
        };
        // 15 bits of 37.7749° (37_774_900) and 16 bits of a negative longitude,
        // i.e. one non-power-of-two and one where the sign bit is in play.
        for (coord, precision) in [(37_774_900i32, 15u32), (-12_241_940i32, 16)] {
            assert_eq!(
                truncate_coordinate(coord, precision),
                case(coord, precision),
                "coord {coord} at {precision} bits"
            );
            // And the property the formula is for, stated without re-deriving
            // `case`: everything below the cell is masked off, and the one bit
            // the centre add puts back is `1 << (31 - precision)`. Without that
            // add the answer sits on the cell's low edge instead of its middle.
            let got = truncate_coordinate(coord, precision);
            let masked = (coord as u32) & (u32::MAX << (32 - precision));
            let centre = 1u32 << (31 - precision);
            let keep = masked | centre;
            assert_eq!(
                got as u32 - masked,
                centre,
                "coord {coord} at {precision} bits is one centre bit above the masked cell"
            );
            assert_eq!(
                got as u32 & !keep,
                0,
                "nothing above the cell's top bits may survive: {got:#x}, {keep:#x}"
            );
        }
        // 32 bits and 0 bits are both "leave it alone".
        assert_eq!(truncate_coordinate(37_774_900, 32), 37_774_900);
        assert_eq!(truncate_coordinate(37_774_900, 0), 37_774_900);
    }

    /// `encode_truncated` and the raw encoder agree at full precision, and the
    /// precision field says what was applied.
    #[test]
    fn truncating_at_32_bits_matches_the_untruncated_encoder() {
        assert_eq!(encode_truncated(&spec()), encode(&spec()));
    }

    /// The coarser the precision, the coarser the coordinate — and the drift is
    /// bounded by half a cell, which is exactly what the centre add buys.
    #[test]
    fn a_coarse_precision_moves_the_point_but_stays_valid() {
        let moved = encode_truncated(&Spec {
            lat_i: 37_774_900,
            lon_i: -12_241_940,
            precision_bits: 16,
            ..spec()
        });
        let got = crate::ports::decode_position(&moved).expect("a Position");
        // The cell is `1 << (32 - precision)` wide and the value lands in the
        // middle of it, so the deviation from the exact coordinate is at most
        // half a cell — at 16 bits, 32768 units.
        let half_cell = f64::from(1u32 << (31 - 16));
        let drift = (f64::from(got.latitude_i.unwrap()) - 37_774_900.0).abs();
        assert!(
            drift <= half_cell,
            "lat drifted {drift} units (> {half_cell})"
        );
        assert_eq!(got.precision_bits, Some(16));
    }

    /// A latitude is only a coordinate if it is finite and inside ±90°, and a
    /// longitude only inside ±180°. The two bounds differ on purpose and each is
    /// tested separately: a single shared bound would accept a longitude past the
    /// pole and reject a legal eastern one.
    #[test]
    fn a_coordinate_rounds_and_refuses_impossible_degrees() {
        assert_eq!(lat_from_deg(0.0), Some(0));
        assert_eq!(lat_from_deg(37.7749), Some(377_749_000));
        assert_eq!(lat_from_deg(90.5), None);
        assert_eq!(lat_from_deg(-90.0), Some(-900_000_000));
        assert_eq!(lon_from_deg(-122.4194), Some(-1_224_194_000));
        assert_eq!(lon_from_deg(179.9), Some(1_799_000_000));
        assert_eq!(lon_from_deg(180.5), None);
        assert_eq!(lon_from_deg(-180.5), None);
        // A longitude is not a latitude: 120°E is legal east-west and impossible
        // north-south, which is exactly the bug one shared bound would let past.
        assert_eq!(lon_from_deg(120.0), Some(1_200_000_000));
        assert_eq!(lat_from_deg(120.0), None);
        assert_eq!(lat_from_deg(f64::NAN), None);
        assert_eq!(lat_from_deg(f64::INFINITY), None);
    }

    #[test]
    fn a_public_channel_clamps_precision_to_fifteen() {
        assert_eq!(clamp_for_channel(32, true), 15);
        assert_eq!(clamp_for_channel(32, false), 32);
        assert_eq!(clamp_for_channel(0, false), 1);
        assert_eq!(clamp_for_channel(40, false), 32);
    }
}
