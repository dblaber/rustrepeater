//! The Meshtastic radio settings this project can name a source for, as presets
//! a slot editor can pre-populate from (`GET /api/config/presets`).
//!
//! **A preset carries only the physical radio parameters** — `protocol`,
//! `freq_hz`, `bw_khz`, `sf`, `cr` — and nothing else. `preamble`, `sync_word`
//! and `ldro` are deliberately absent: the daemon derives them per protocol and
//! per SF (Meshtastic's preamble is 16, the sync byte 0x2B → `0x24B4`, LDRO
//! follows the symbol time), and freezing a derived value into a preset has
//! already been a real bug on this bench — a MeshCore slot left on Meshtastic's
//! `0x24B4` is deaf in both directions and looks exactly like a quiet net
//! (AGENTS.md fact 30), and the preamble belongs to the SF, not the preset
//! (fact 17). The channel name/PSK is a separate concept again (the header's
//! channel hash, [`crate::RadioHeader`]) and is never part of a preset.
//!
//! Curated, not enumerated: the SF/BW/CR of every named preset comes from
//! firmware, but a *frequency* needs a slot, and firmware picks the default
//! slot from the primary channel's name hash — so the docs state a factory
//! default centre for exactly three regions (US, EU_868, EU_433) plus the US
//! LongTurbo slot. Entries here are those, plus presets that sit on a
//! bandwidth-determined single-slot band (EU_868 has one 250 kHz slot whatever
//! the preset), plus two US presets whose note says plainly that they are the
//! band's **first** slot and not a default anything promises. Everything else
//! is left out rather than invented — see [`UNLISTED`] — because a wrong
//! frequency is not a loud failure: the demodulator simply hears nothing, which
//! is the same signature a quiet net has (fact 30).
//!
//! Each entry also says whether **this bench has received that air**
//! ([`Preset::verified`]). Exactly one has. A picker that presents a cited
//! number and a measured one identically teaches an operator to trust the wrong
//! one when the first silence arrives.
//!
//! Citations (the vendored references were read for numbers only, nothing is
//! vendored):
//!
//! * `references/firmware/src/mesh/MeshRadio.h:216-301` — `modemPresetToParams()`,
//!   the SF/BW/CR of every named preset; the same table appears as prose at
//!   `references/Meshtastic/docs/about/overview/radio-settings.mdx:82-93`.
//! * `references/firmware/src/mesh/RadioInterface.cpp` — the `regions[]` RDEF
//!   band edges, and `setFrequency`'s
//!   `freq = freqStart + bw/2000 + padding + channel_num * freqSlotWidth`.
//! * `references/Meshtastic/docs/about/overview/radio-settings.mdx:39,47,59` and
//!   `docs/getting-started/joining-your-local-mesh.mdx:34` — the factory-reset
//!   centre frequencies quoted per entry below.
//!
//! The table shape is deliberately identical to [`rr_meshcore::presets`] (the
//! two crates do not depend on each other) so the endpoint can merge both
//! tables into one envelope.

use serde::Serialize;

/// The `protocol` value a slot must carry to speak this air — the key
/// `Slot::sync_word()` and `Slot::preamble()` branch on. A preset copies it into
/// the draft, which is why it is not a display field.
pub const PROTOCOL: &str = "meshtastic";

/// One curated radio preset: the physical parameters, as a source states them.
///
/// Serialised as [`Entry`] rather than as-is, so the bandwidth can be stated in
/// words where the integer field cannot (see [`bw_khz_label`]) and the protocol
/// comes from this crate rather than from each row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    /// Stable kebab-case id (`"longfast-us"`). A client may store it; do not
    /// rename existing ones.
    pub id: &'static str,
    /// Human label for a menu, e.g. `"LongFast — US 915 MHz"`.
    pub label: &'static str,
    /// Hz, not MHz — the same unit `[slot] freq_hz` takes.
    pub freq_hz: u32,
    /// Integer kHz, used as `bw_khz * 1000` Hz (`rr_core::airtime`, the
    /// daemon's `symbol_us`). Meshtastic's general presets are all whole-kHz
    /// bandwidths, so unlike the MeshCore table no rounding is hidden here.
    pub bw_khz: u32,
    /// Spreading factor, 5..=12.
    pub sf: u8,
    /// Coding rate as the denominator alone (5 means 4/5), 5..=8. The presets
    /// differ here — LongTurbo and LongModerate are 4/8 — and a coding-rate
    /// mismatch is deaf, not slow, so it is never assumed.
    pub cr: u8,
    /// The firmware region code this air belongs to (`"US"`, `"EU_868"`,
    /// `"EU_433"`) — the value `lora.region` takes.
    pub region: &'static str,
    /// One sentence an operator needs: what this air is, and any caveat about
    /// the numbers themselves (a slot-1 frequency, a non-default CR).
    pub note: &'static str,
    /// Whether this bench has received this air itself. `false` means the
    /// numbers are cited from firmware or the project's docs, which is a
    /// different kind of claim — see the module docs.
    pub verified: bool,
}

/// The curated Meshtastic presets, in the order a picker should show them.
pub const ALL: &[Preset] = &[
    Preset {
        // MeshRadio.h:295-299 — LONG_FAST is the `default:` branch: 250 kHz,
        // SF11, CR 5 (same numbers as LORA_SF_DEFAULT/LORA_CR_DEFAULT/
        // LORA_BW_DEFAULT_KHZ at :112-120). Frequency: RDEF(US, 902.0, 928.0) on the
        // 250 kHz slot grid, slot 20 — the factory-reset default stated at
        // radio-settings.mdx:59 ("Slot 20 (centered at 906.875 MHz)"), and the
        // air this bench has repeated on since 2026-11-22: a peer bot answered
        // our `ping` and quoted the SNR it measured, so shipped firmware parsed
        // our header and payload rather than merely receiving bits (AGENTS.md
        // facts 9 and 22). The 869.618 MHz in the old openhop config is *not*
        // this preset: that is a MeshCore EU/UK narrow channel, which is why
        // fact 9 says not to trust it as a Meshtastic default.
        id: "longfast-us",
        label: "LongFast — US 915 MHz",
        freq_hz: 906_875_000,
        bw_khz: 250,
        sf: 11,
        cr: 5,
        region: "US",
        note: "The US factory-reset default (slot 20 of 104) and the air this bench repeats on: a peer bot decoded our frame and quoted the SNR (facts 9, 22).",
        verified: true,
    },
    Preset {
        // MeshRadio.h:250-254 — LONG_TURBO: 500 kHz, SF11, CR 8. Frequency:
        // joining-your-local-mesh.mdx:34, "Long Turbo listens on slot 14 at
        // 908.750 MHz" (US grid: 902.0 + 500/2000 + 13*0.5). Listed because the
        // preset name picks the slot (same sentence in the docs), so a US net
        // that chose LongTurbo sits 1.875 MHz and one coding rate away from
        // every LongFast node — and a coding-rate mismatch is deaf, not slow.
        id: "longturbo-us",
        label: "LongTurbo — US 915 MHz",
        freq_hz: 908_750_000,
        bw_khz: 500,
        sf: 11,
        cr: 8,
        region: "US",
        note: "CR 8 at 500 kHz, 1.875 MHz from LongFast: the preset name chooses the slot, so a net that moved here is inaudible to a LongFast-only plan.",
        verified: false,
    },
    Preset {
        // MeshRadio.h LONG_FAST. Frequency: RDEF(EU_868, 869.4, 869.65) holds
        // exactly one 250 kHz slot, centred at 869.4 + 250/2000 = 869.525 —
        // stated at radio-settings.mdx:47, "one frequency slot defined with the
        // standard radio preset LongFast … slot 1 with a center frequency of
        // 869.525 MHz".
        id: "longfast-eu868",
        label: "LongFast — EU 868",
        freq_hz: 869_525_000,
        bw_khz: 250,
        sf: 11,
        cr: 5,
        region: "EU_868",
        note: "The only 250 kHz slot the 869.4–869.65 band holds, so every European LongFast node shares this one channel.",
        verified: false,
    },
    Preset {
        // MeshRadio.h LONG_FAST. Frequency: radio-settings.mdx:39 — four slots
        // at LongFast, factory reset picks slot 4, "a center frequency of
        // 433.875 MHz" (RDEF(EU_433, 433.0, 434.0): 433.0 + 0.125 + 3*0.25).
        id: "longfast-eu433",
        label: "LongFast — EU 433",
        freq_hz: 433_875_000,
        bw_khz: 250,
        sf: 11,
        cr: 5,
        region: "EU_433",
        note: "The factory-reset default (slot 4 of four). Only four slots exist, so a 433 net is one of these or nothing.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:255-259 — LONG_MODERATE: 125 kHz, SF11, CR 8. No source
        // fixes a default LongModerate centre (the default slot is a
        // channel-name hash), so this is the band's FIRST slot by firmware's
        // own formula: 902.0 + 125/2000 = 902.0625. The note says so, because a
        // slot-1 guess that is wrong reads as a quiet net (fact 30).
        id: "longmoderate-us",
        label: "LongModerate — US 915 (slot 1)",
        freq_hz: 902_062_500,
        bw_khz: 125,
        sf: 11,
        cr: 8,
        region: "US",
        note: "Slot 1 of the band (902.0 + BW/2) — no source fixes a default LongModerate slot, so confirm the slot your net actually runs before trusting silence.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:225-228 — SHORT_FAST: 250 kHz, SF7, CR 5 (docs table row
        // "Short Range / Fast"). First US slot: 902.0 + 250/2000 = 902.125,
        // same formula and same caveat as longmoderate-us above.
        id: "shortfast-us",
        label: "ShortFast — US 915 (slot 1)",
        freq_hz: 902_125_000,
        bw_khz: 250,
        sf: 7,
        cr: 5,
        region: "US",
        note: "Slot 1 of the band (902.0 + BW/2): congestion-driven nets move to ShortFast but pick their slot by channel name, so confirm it.",
        verified: false,
    },
    Preset {
        // MeshRadio.h SHORT_FAST. EU_868's single 250 kHz slot is determined by
        // the bandwidth, not the preset, so ShortFast lands on the same
        // 869.525 as longfast-eu868 and only the SF separates the two nets.
        id: "shortfast-eu868",
        label: "ShortFast — EU 868",
        freq_hz: 869_525_000,
        bw_khz: 250,
        sf: 7,
        cr: 5,
        region: "EU_868",
        note: "Same channel as LongFast EU_868 — 869.525 is the only 250 kHz slot the band holds — so only the SF separates the two nets.",
        verified: false,
    },
];

/// What this table does not cover, in the operator's words rather than ours.
///
/// The endpoint's `note` explains the missing *keys*; this explains the missing
/// *rows*, which is the other thing a slot editor gets asked.
pub const UNLISTED: &str = "Only presets this project can cite. Meshtastic's other regional \
                            plans (CN, ANZ, JP, RU, KR, TW, IN, NZ_865, TH, BR_902, …) are not \
                            listed because firmware picks the default frequency slot from the \
                            primary channel's name hash, so no source states a centre frequency \
                            for them — read yours from your own node's region settings. A wrong \
                            frequency reads as silence, not as an error, so guessing is not a \
                            free attempt here.";

/// A table entry as `GET /api/config/presets` serves it: the preset, the
/// `protocol` it belongs to (this crate knows it; an endpoint should not have to
/// guess), and a note that spells out the bandwidth where the field cannot.
#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub protocol: &'static str,
    pub id: &'static str,
    pub label: &'static str,
    pub freq_hz: u32,
    pub bw_khz: u32,
    pub sf: u8,
    pub cr: u8,
    pub region: &'static str,
    pub note: String,
    pub verified: bool,
}

/// Bandwidth as the datasheet states it, because `bw_khz` cannot.
///
/// The config field — and the radio's bandwidth byte, `rr_sx1262`'s `bw_byte` —
/// is integer kHz, so the half-kHz values the SX126x offers are stored
/// truncated. Meshtastic's general presets are all whole-kHz, so this returns
/// `None` for every row here; it exists because the MeshCore table shares this
/// exact shape and needs it, and one rule for both tables is easier to trust
/// than two.
fn bw_khz_label(bw_khz: u32) -> Option<&'static str> {
    Some(match bw_khz {
        7 => "7.8",
        10 => "10.4",
        15 => "15.6",
        20 => "20.8",
        31 => "31.25",
        41 => "41.7",
        62 => "62.5",
        _ => return None,
    })
}

/// This table, as the API serves it.
pub fn presets() -> Vec<Entry> {
    ALL.iter()
        .map(|p| Entry {
            protocol: PROTOCOL,
            id: p.id,
            label: p.label,
            freq_hz: p.freq_hz,
            bw_khz: p.bw_khz,
            sf: p.sf,
            cr: p.cr,
            region: p.region,
            note: match bw_khz_label(p.bw_khz) {
                Some(real) => format!("{} Bandwidth {} kHz.", p.note, real),
                None => p.note.to_string(),
            },
            verified: p.verified,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AGENTS.md facts 9 and 22: the bench decoded live LongFast traffic here,
    /// and a peer bot answered us on it. If this fails, a preset drifted from
    /// the air we have proven.
    #[test]
    fn longfast_us_is_the_live_confirmed_air() {
        let p = presets()
            .into_iter()
            .find(|p| p.id == "longfast-us")
            .expect("longfast-us exists");
        assert_eq!(p.freq_hz, 906_875_000);
        assert_eq!(p.bw_khz, 250);
        assert_eq!(p.sf, 11);
        assert_eq!(p.cr, 5);
        assert_eq!(p.protocol, "meshtastic");
        assert!(p.verified);
        // And it is first: a picker's default entry has to be the air that works
        // here, not one merely cited from a source.
        assert_eq!(ALL[0].id, "longfast-us");
    }

    /// Exactly one entry is bench-confirmed, and the rest say so. A table that
    /// quietly marked everything verified — or dropped the flag — would make a
    /// cited number and a measured one look like the same kind of claim.
    #[test]
    fn only_the_measured_air_claims_to_be_measured() {
        let verified: Vec<&Preset> = ALL.iter().filter(|p| p.verified).collect();
        assert_eq!(
            verified.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec!["longfast-us"],
            "a preset claims to be received air that this bench has not received"
        );
    }

    /// Every entry has to survive the same checks the daemon's config does: an
    /// SF outside 5..=12 or a bandwidth the radio cannot program is a preset
    /// that would be refused on apply, which is worse than not listing it.
    #[test]
    fn every_preset_is_a_slot_the_config_validator_would_accept() {
        assert!(!ALL.is_empty());
        for p in ALL {
            assert!(!p.id.is_empty() && !p.label.is_empty() && !p.note.is_empty());
            assert!(!p.region.is_empty());
            assert!((5..=12).contains(&p.sf), "{}: SF {}", p.id, p.sf);
            // The same set `bw_byte` accepts — a preset outside it cannot be
            // programmed at all.
            assert!(
                matches!(p.bw_khz, 7 | 10 | 15 | 20 | 31 | 41 | 62 | 125 | 250 | 500),
                "{}: BW {}",
                p.id,
                p.bw_khz
            );
            assert!((5..=8).contains(&p.cr), "{}: CR {}", p.id, p.cr);
            // Amateur/ISM bands these presets sit in; anything outside means a
            // typo in a number nobody can verify from this bench.
            assert!(
                (10_000_000..=1_000_000_000).contains(&p.freq_hz),
                "{}: {} Hz",
                p.id,
                p.freq_hz
            );
            assert!(
                p.id.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{}: id must be a slug",
                p.id
            );
        }
    }

    /// IDs are what a UI draft stores; two entries sharing one would make a
    /// picker write the wrong slot. And two rows for identical air would be a
    /// picker whose match badge contradicts its own menu, since a slot is
    /// identified by these four numbers and the first row wins.
    #[test]
    fn ids_are_unique_and_no_two_rows_are_the_same_air() {
        for (i, a) in ALL.iter().enumerate() {
            for b in &ALL[i + 1..] {
                assert_ne!(a.id, b.id, "duplicate preset id");
                assert_ne!(
                    (a.freq_hz, a.bw_khz, a.sf, a.cr),
                    (b.freq_hz, b.bw_khz, b.sf, b.cr),
                    "{} and {} are the same air",
                    a.id,
                    b.id
                );
            }
        }
    }

    /// The design rule, pinned: a preset is physical parameters only. If a
    /// derived key ever appears as a field, the serialised entry grows a
    /// `preamble`/`sync_word`/`ldro` key and the daemon's contract test (and
    /// this one) go red — freezing those was fact 30's bug.
    #[test]
    fn a_preset_serialises_with_no_derived_keys() {
        for p in presets() {
            let v = serde_json::to_value(p).expect("serialises");
            let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
            for banned in ["preamble", "sync_word", "ldro", "dwell_ms"] {
                assert!(!keys.contains(&banned), "carries {banned}");
            }
            for needed in [
                "id", "label", "protocol", "freq_hz", "bw_khz", "sf", "cr", "region", "note",
                "verified",
            ] {
                assert!(v.get(needed).is_some(), "lacks {needed}: {v}");
            }
        }
    }

    /// The caveat has to name the consequence, not just the gap: an operator
    /// choosing between "add a guessed slot" and "read it off my node" needs to
    /// know a wrong frequency is indistinguishable from a quiet net (fact 30).
    #[test]
    fn the_caveat_names_the_consequence() {
        assert!(UNLISTED.contains("silence"), "{UNLISTED}");
        assert!(UNLISTED.contains("hash"), "{UNLISTED}");
    }
}
