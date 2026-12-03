//! The MeshCore radio settings this project can name a source for.
//!
//! Same rule as the Meshtastic table in `rr_meshtastic::presets`: an entry is a
//! number something has actually been received on, or one copied from a source
//! that states where it came from. MeshCore's SF is a **user setting**, not a
//! region constant — this bench saw the same net run SF11 in the morning and SF7
//! the same afternoon (AGENTS.md fact 16), which is how a table like this earns
//! its wrong entries — so the two entries this bench has received are marked
//! [`Preset::verified`] and the rest are not.
//!
//! The region list itself is transcribed from the numbers meshmonitor's own
//! picker uses (`corruptedmesh/meshmonitor_reference/src/components/MeshCore/radioPresets.ts`,
//! a project this repo cross-validates against elsewhere), which in turn follows
//! MeshCore's `docs/faq.md`: "USA/Canada (Recommended) preset is 910.525MHz,
//! SF7, BW62.5, CR5". Only the four radio parameters are carried, as that file
//! also does, because a MeshCore community that standardises on something outside
//! them (Philly Mesh's 2-byte path hash) has to be told in a note, not silently
//! mis-set.
//!
//! Two places that transcription has to say out loud rather than pick a side:
//! meshmonitor and MeshCore's own example preset response
//! (`references/meshcore/docs/radio_presets.md`) give Australia (Narrow) the same
//! frequency, SF and bandwidth with **different coding rates**, and that same
//! response marks New Zealand (Narrow) as a **2-byte path-hash** network — a
//! network setting no four-number preset can carry. Both rows state the conflict
//! in their note, because a coding-rate mismatch is deaf, not slow, and an
//! operator with a silent slot needs to know which single field to try.
//!
//! `preamble`, `sync_word` and `ldro` are deliberately absent: MeshCore derives
//! the preamble from the SF ([`preamble_for_sf`]: 32 at SF≤8, else 16), every one
//! of these uses sync byte 0x12 → 0x1424, and LDRO follows the SF — so a preset
//! that carried them could only contradict the derivation, or leave a MeshCore
//! slot on Meshtastic's sync word, which is deaf in both directions and looks
//! exactly like a quiet net (AGENTS.md fact 30, the bug this rule exists for).
//!
//! The `Preset`/`Entry` shape here is deliberately identical to
//! `rr_meshtastic::presets` so `GET /api/config/presets` can merge the two
//! tables into one envelope — and so can [`regions()`], the region menu the
//! picker filters by. It carries no band edges or duty cycle, because MeshCore
//! has no regulatory region table to cite; the Meshtastic menu does, and its
//! numbers come from firmware's `regions[]`.

use serde::Serialize;

/// The `protocol` value a slot must carry to speak this air.
pub const PROTOCOL: &str = "meshcore";

/// One set of LoRa physical-layer settings, as the air actually has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    /// Stable identifier; safe to store in a UI draft, never displayed alone.
    pub id: &'static str,
    /// Human label, shown in a picker.
    pub label: &'static str,
    pub freq_hz: u32,
    /// Integer kHz, matching the config's `bw_khz`. MeshCore's standard 62.5 kHz
    /// is `62` because the config field — and the radio's own bandwidth byte —
    /// are integers; [`Entry`]'s note spells the fraction out.
    pub bw_khz: u32,
    pub sf: u8,
    /// Coding rate as the denominator alone: 5 means 4/5.
    pub cr: u8,
    pub region: &'static str,
    /// Where the number comes from, and what confirmed it.
    pub note: &'static str,
    /// Whether this bench has received this air itself.
    pub verified: bool,
}

/// The region **standard** preset: what current MeshCore firmware ships with.
///
/// Upstream `docs/faq.md`: "USA/Canada (Recommended) preset is 910.525MHz, SF7,
/// BW62.5, CR5", and `RadioLibWrappers.h` derives the preamble from the SF, so 32
/// on air. Confirmed bidirectionally with a real client: their group text
/// decrypted `mac=ok` at SF7 and their phone then rendered ours (AGENTS.md facts
/// 16, 17).
pub const US_STANDARD_SF7: Preset = Preset {
    id: "us-ca",
    label: "USA/Canada (recommended)",
    freq_hz: 910_525_000,
    bw_khz: 62,
    sf: 7,
    cr: 5,
    region: "US/CA",
    note: "Upstream docs/faq.md's recommended US/Canada preset, confirmed both ways with a \
           real client: their text decrypted and their phone rendered ours (AGENTS.md \
           facts 16, 17).",
    verified: true,
};

/// The same frequency at the older, slower SF — a net this bench decoded.
///
/// Not a different region, a different *user setting*: on 2026-11-24 this exact
/// frequency ran SF11/62.5k LDRO-on in the morning and SF7 the same afternoon. If
/// the standard preset hears nothing, this is the next thing to try; a `phy-err`
/// on one slot while another hears frames is what tells you the SF is the
/// mismatch rather than the air being quiet.
pub const US_LEGACY_SF11: Preset = Preset {
    id: "us-ca-legacy-sf11",
    label: "USA/Canada — SF11 (older nets)",
    freq_hz: 910_525_000,
    bw_khz: 62,
    sf: 11,
    cr: 5,
    region: "US/CA",
    note: "The same net before its owner moved it to SF7: seven group texts decoded here on \
           2026-11-24, LDRO on at 32.8 ms symbols. The SF is a user setting and has changed \
           under this bench once already.",
    verified: true,
};

/// The top of the band, listed because of a specific false alarm.
///
/// This bench spent a while diagnosing a dead MeshCore link while the peer's own
/// node was still sitting on 915 MHz from an earlier test (AGENTS.md fact 21).
/// MeshCore gives a sender no feedback about that, so the way not to lose an
/// afternoon is to have the slot in the plan.
pub const US_915_SF7: Preset = Preset {
    id: "us-ca-915-sf7",
    label: "USA/Canada 915 MHz — top of band",
    freq_hz: 915_000_000,
    bw_khz: 62,
    sf: 7,
    cr: 5,
    region: "US/CA",
    note: "A peer of this bench sat here from an earlier test while everything else was on \
           910.525, which looks exactly like a dead link (AGENTS.md fact 21). Scan it rather \
           than assume it.",
    verified: false,
};

/// The wider bandwidth MeshCore presets also ship with.
///
/// A bandwidth mismatch is as silent as a wrong SF, and unlike the SF it is
/// rarely discussed between two operators, so it is worth one slot of dwell to
/// rule it out.
pub const US_SF7_BW125: Preset = Preset {
    id: "us-ca-sf7-bw125",
    label: "USA/Canada — SF7 / BW125",
    freq_hz: 910_525_000,
    bw_khz: 125,
    sf: 7,
    cr: 5,
    region: "US/CA",
    note: "MeshCore presets also ship at BW125; a bandwidth mismatch is silent in the same \
           way a wrong SF is. `examples/config.mc-scan.toml` probes this as a monitor.",
    verified: false,
};

/// A region that standardises on something the radio parameters do not carry.
///
/// Kept because it is the clearest example of why a preset is four numbers plus a
/// sentence: this net moved to 500 kHz to sit inside FCC 15.247(a)(2), and also
/// standardised on a **2-byte** flood-path hash. A repeater stamps one byte
/// (AGENTS.md fact 20: `path_len` packs a hash size, and shipped builds use 1),
/// so joining this net works and is forwarded — it just cannot be resolved to our
/// node id by a client that matches 2-byte hashes.
pub const US_PHILLY_500: Preset = Preset {
    id: "us-philly-500",
    label: "USA: Philadelphia (MeshCore 500)",
    freq_hz: 902_250_000,
    bw_khz: 500,
    sf: 11,
    cr: 5,
    region: "US/PA",
    note: "Chosen to sit clear of the ISM interference measured every 250 kHz. That net also \
           standardises on a 2-byte path hash; this repeater stamps 1 byte (AGENTS.md fact \
           20), so its forwards are forwarded but not resolvable to its node id there.",
    verified: false,
};

/// Australia's wide preset.
pub const AU_WIDE: Preset = Preset {
    id: "au",
    label: "Australia",
    freq_hz: 915_800_000,
    bw_khz: 250,
    sf: 10,
    cr: 5,
    region: "AU",
    note: "meshmonitor's `au` preset. Never received by this bench.",
    verified: false,
};

/// Australia's narrow preset — and the one row the two sources disagree on.
///
/// meshmonitor's picker ships **CR8**; MeshCore's own example preset response
/// (`references/meshcore/docs/radio_presets.md`) states the same frequency, SF and
/// bandwidth with **CR7**. Both are shipped builds' numbers, so this table keeps
/// meshmonitor's (the file the rest of the rows come from) and the note says the
/// other value exists, because a coding-rate mismatch is deaf, not slow: an
/// operator who picks this row and hears nothing has to change one field, and
/// needs to know which one to try.
pub const AU_NARROW: Preset = Preset {
    id: "au-narrow",
    label: "Australia (narrow)",
    freq_hz: 916_575_000,
    bw_khz: 62,
    sf: 7,
    cr: 8,
    region: "AU",
    note: "meshmonitor's `au-narrow` (CR8); MeshCore's own example config gives the same air as CR7 — a coding-rate mismatch is deaf, so try the other value before concluding the air is quiet. Never received by this bench.",
    verified: false,
};

/// Australia's mid-bandwidth preset.
pub const AU_MID: Preset = Preset {
    id: "au-mid",
    label: "Australia (mid)",
    freq_hz: 915_075_000,
    bw_khz: 125,
    sf: 9,
    cr: 5,
    region: "AU",
    note: "meshmonitor's `au-mid` preset. Never received by this bench.",
    verified: false,
};

/// South Australia / Western Australia.
pub const AU_SA_WA: Preset = Preset {
    id: "au-sa-wa",
    label: "Australia: SA, WA",
    freq_hz: 923_125_000,
    bw_khz: 62,
    sf: 8,
    cr: 8,
    region: "AU",
    note: "meshmonitor's `au-sa-wa` preset; QLD shares the frequency at CR5. Never received \
           by this bench.",
    verified: false,
};

/// Queensland.
pub const AU_QLD: Preset = Preset {
    id: "au-qld",
    label: "Australia: QLD",
    freq_hz: 923_125_000,
    bw_khz: 62,
    sf: 8,
    cr: 5,
    region: "AU",
    note: "meshmonitor's `au-qld` preset. Never received by this bench.",
    verified: false,
};

/// EU/UK narrow: the frequency the openhop reference config carries.
///
/// Worth naming, because AGENTS.md fact 9 tells anyone reading this repo not to
/// trust a checked-in 869.618 as a Meshtastic default — it is not stale, it is
/// the wrong *airframe*. That number is MeshCore's EU/UK narrow channel.
///
/// Switzerland (`ch` in meshmonitor's table) is this same entry: same frequency,
/// bandwidth, SF and CR, so it gets no row of its own. Two rows for one air would
/// be a picker whose match badge contradicts its own menu, since a preset is
/// identified by those four numbers and the first row wins.
pub const EU_UK_NARROW: Preset = Preset {
    id: "eu-uk-narrow",
    label: "EU/UK (narrow) · also Switzerland",
    freq_hz: 869_618_000,
    bw_khz: 62,
    sf: 8,
    cr: 8,
    region: "EU/UK",
    note: "The 869.618 the openhop reference config carries: a real MeshCore channel, not a \
           stale Meshtastic one (AGENTS.md fact 9 is about not trusting it as MT LongFast). \
           Never received by this bench.",
    verified: false,
};

/// EU/UK deprecated wide.
pub const EU_UK_DEPRECATED: Preset = Preset {
    id: "eu-uk-deprecated",
    label: "EU/UK (deprecated)",
    freq_hz: 869_525_000,
    bw_khz: 250,
    sf: 11,
    cr: 5,
    region: "EU/UK",
    note: "meshmonitor's `eu-uk-depr` preset: LongFast-shaped air, which is why an operator \
           with a Meshtastic ear finds it. Never received by this bench.",
    verified: false,
};

/// Czech narrow.
pub const CZ_NARROW: Preset = Preset {
    id: "cz-narrow",
    label: "Czech Republic (narrow)",
    freq_hz: 869_432_000,
    bw_khz: 62,
    sf: 7,
    cr: 5,
    region: "CZ",
    note: "meshmonitor's `cz-narrow` preset. Never received by this bench.",
    verified: false,
};

/// EU 433 wide.
pub const EU433_LR: Preset = Preset {
    id: "eu433-long-range",
    label: "EU 433 MHz (long range)",
    freq_hz: 433_650_000,
    bw_khz: 250,
    sf: 11,
    cr: 5,
    region: "EU/433",
    note: "meshmonitor's `eu433-lr` preset. Never received by this bench.",
    verified: false,
};

/// EU 433 narrow.
pub const EU433_NARROW: Preset = Preset {
    id: "eu433-narrow",
    label: "EU 433 MHz (narrow)",
    freq_hz: 433_650_000,
    bw_khz: 62,
    sf: 8,
    cr: 8,
    region: "EU/433",
    note: "meshmonitor's `eu433-narrow` preset. Never received by this bench.",
    verified: false,
};

/// New Zealand wide.
pub const NZ_WIDE: Preset = Preset {
    id: "nz",
    label: "New Zealand",
    freq_hz: 917_375_000,
    bw_khz: 250,
    sf: 11,
    cr: 5,
    region: "NZ",
    note: "meshmonitor's `nz` preset. Never received by this bench.",
    verified: false,
};

/// New Zealand narrow — same air, and the same thing a four-number preset cannot
/// carry: MeshCore's own example preset response gives this entry a
/// `network_settings.path_hash_size` of **2**, so a repeater that stamps one byte
/// (AGENTS.md fact 20) is forwarded here but cannot be resolved to a node id by a
/// client matching 2-byte hashes (fact 29).
pub const NZ_NARROW: Preset = Preset {
    id: "nz-narrow",
    label: "New Zealand (narrow)",
    freq_hz: 917_375_000,
    bw_khz: 62,
    sf: 7,
    cr: 5,
    region: "NZ",
    note: "meshmonitor's `nz-narrow` preset. MeshCore's example config marks this net as a 2-byte path-hash network, so a 1-byte stamp here is forwarded but unattributed. Never received by this bench.",
    verified: false,
};

/// Portugal 433.
pub const PT433: Preset = Preset {
    id: "pt433",
    label: "Portugal 433",
    freq_hz: 433_375_000,
    bw_khz: 62,
    sf: 9,
    cr: 6,
    region: "PT/433",
    note: "meshmonitor's `pt433` preset: CR6, not CR5. Never received by this bench.",
    verified: false,
};

/// Portugal 868.
pub const PT868: Preset = Preset {
    id: "pt868",
    label: "Portugal 868",
    freq_hz: 869_618_000,
    bw_khz: 62,
    sf: 7,
    cr: 6,
    region: "PT/868",
    note: "meshmonitor's `pt868` preset: same channel as EU/UK narrow at a different CR and SF. \
           Never received by this bench.",
    verified: false,
};

/// Vietnam narrow.
pub const VN_NARROW: Preset = Preset {
    id: "vn-narrow",
    label: "Vietnam (narrow)",
    freq_hz: 920_250_000,
    bw_khz: 62,
    sf: 8,
    cr: 5,
    region: "VN",
    note: "meshmonitor's `vn-narrow` preset. Never received by this bench.",
    verified: false,
};

/// Vietnam deprecated wide.
pub const VN_DEPRECATED: Preset = Preset {
    id: "vn-deprecated",
    label: "Vietnam (deprecated)",
    freq_hz: 920_250_000,
    bw_khz: 250,
    sf: 11,
    cr: 5,
    region: "VN",
    note: "meshmonitor's `vn-depr` preset. Never received by this bench.",
    verified: false,
};

/// Every preset this crate offers, in the order a picker should show them: this
/// bench's own air first, then the regions alphabetically by their id prefix.
pub const ALL: &[Preset] = &[
    US_STANDARD_SF7,
    US_LEGACY_SF11,
    US_915_SF7,
    US_SF7_BW125,
    US_PHILLY_500,
    AU_WIDE,
    AU_NARROW,
    AU_MID,
    AU_SA_WA,
    AU_QLD,
    EU_UK_NARROW,
    EU_UK_DEPRECATED,
    CZ_NARROW,
    EU433_LR,
    EU433_NARROW,
    NZ_WIDE,
    NZ_NARROW,
    PT433,
    PT868,
    VN_NARROW,
    VN_DEPRECATED,
];

/// What this table does not cover, and what it cannot.
pub const UNLISTED: &str = "MeshCore's SF, BW and CR are owner settings, not region constants: \
                            this bench saw one net move from SF11 to SF7 in a day (AGENTS.md \
                            fact 16), and the entries outside US/CA are transcribed from \
                            meshmonitor's picker, not heard here. Confirm the numbers with the \
                            net's owner or your own node's settings — a MeshCore slot on a \
                            frequency, bandwidth or sync word that does not match its air reads \
                            as silence, not as an error.";

/// A table entry as `GET /api/config/presets` serves it: the preset, the
/// `protocol` it belongs to, and a note that spells out the bandwidth the air
/// actually has.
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
/// is integer kHz, so the half-kHz values the SX126x offers are stored truncated.
/// Inside the driver `62` is only ever an index into a table; in a picker it would
/// be read as "62 kHz" by someone comparing it against a peer's settings, and a
/// MeshCore net on 62.5 with a node on something else is silent, not wrong.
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

/// A region of this table, as the menu the official MeshCore app leads with: the
/// code a row carries, the place in words, how many rows we have for it, and
/// whether this bench has heard any of it.
///
/// Unlike the Meshtastic menu there is no band, duty cycle or power limit to
/// answer: MeshCore has no regulatory region table — a net's SF, BW and CR are
/// owner settings ([`UNLISTED`]) — and inventing an envelope for a country would
/// be claiming a legal fact this project has no source for. The counts come from
/// [`ALL`], so a region with no rows cannot appear.
#[derive(Debug, Clone, Serialize)]
pub struct Region {
    pub code: &'static str,
    pub label: &'static str,
    pub count: usize,
    pub verified: bool,
}

/// The region menu, in the order [`ALL`] lists its rows — this bench's own air
/// first, exactly as the table's order does, so a picker's first region and first
/// preset are the same measured net.
pub fn regions() -> Vec<Region> {
    let mut out: Vec<Region> = Vec::new();
    for p in ALL {
        match out.iter_mut().find(|r| r.code == p.region) {
            Some(r) => {
                r.count += 1;
                r.verified |= p.verified;
            }
            None => out.push(Region {
                code: p.region,
                label: region_label(p.region),
                count: 1,
                verified: p.verified,
            }),
        }
    }
    out
}

/// The region code in words. Ours, following the labels on the rows it groups
/// ("USA/Canada (recommended)", "Czech Republic (narrow)") — MeshCore ships no
/// region names. An unknown code answers itself rather than panicking in an HTTP
/// handler, and a test asserts no row ever reaches that fallback.
fn region_label(code: &'static str) -> &'static str {
    match code {
        "US/CA" => "USA/Canada",
        "US/PA" => "USA: Philadelphia",
        "AU" => "Australia",
        "EU/UK" => "Europe / UK",
        "CZ" => "Czech Republic",
        "EU/433" => "EU 433 MHz",
        "NZ" => "New Zealand",
        "PT/433" => "Portugal 433",
        "PT/868" => "Portugal 868",
        "VN" => "Vietnam",
        other => other,
    }
}

/// The preamble MeshCore's own firmware programs for an SF, which is also what
/// `Slot::preamble()` derives — kept here so a preset's consequence can be stated
/// rather than derived twice: `RadioLibWrappers.h`
/// `preambleLengthForSF(sf) { return sf <= 8 ? 32 : 16; }`.
pub fn preamble_for_sf(sf: u8) -> u16 {
    if sf <= 8 {
        32
    } else {
        16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every entry has to survive the same checks the daemon's config does: an SF
    /// outside 5..=12 or a bandwidth the radio cannot program is a preset that
    /// would be refused on apply, which is worse than not listing it.
    #[test]
    fn every_preset_is_a_slot_the_config_validator_would_accept() {
        for p in ALL {
            assert!((5..=12).contains(&p.sf), "{}: SF {}", p.id, p.sf);
            assert!(
                matches!(p.bw_khz, 7 | 10 | 15 | 20 | 31 | 41 | 62 | 125 | 250 | 500),
                "{}: BW {}",
                p.id,
                p.bw_khz
            );
            assert!((5..=8).contains(&p.cr), "{}: CR {}", p.id, p.cr);
            assert!(
                (144_000_000..=1_000_000_000).contains(&p.freq_hz),
                "{}: {} Hz",
                p.id,
                p.freq_hz
            );
            assert!(
                !p.label.is_empty() && !p.note.is_empty(),
                "{}: unlabeled",
                p.id
            );
            assert!(
                p.id.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{}: id must be a slug",
                p.id
            );
            // Note, not an assert: every entry here relies on the *derived* sync
            // word (MeshCore's 0x1424), and `Slot::sync_word()` is what applies it
            // — the daemon's own tests grade that pairing, since a preset carrying
            // a sync word of its own is what this table forbids.
            let _ = preamble_for_sf(p.sf);
        }
    }

    #[test]
    fn ids_are_unique() {
        for (i, a) in ALL.iter().enumerate() {
            for b in &ALL[i + 1..] {
                assert_ne!(a.id, b.id, "duplicate preset id");
            }
        }
    }

    /// Two entries on the same frequency must differ in something the radio can
    /// hear, or a picker has two names for one slot and the operator cannot tell
    /// which one they are on.
    #[test]
    fn no_two_entries_are_the_same_air_under_different_names() {
        for (i, a) in ALL.iter().enumerate() {
            for b in &ALL[i + 1..] {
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

    /// The numbers AGENTS.md facts 16/17 were written for, pinned so a
    /// well-meaning "cleanup" cannot move the bench's own air.
    #[test]
    fn the_standard_preset_is_the_live_confirmed_one() {
        assert_eq!(US_STANDARD_SF7.freq_hz, 910_525_000);
        assert_eq!(
            (
                US_STANDARD_SF7.sf,
                US_STANDARD_SF7.bw_khz,
                US_STANDARD_SF7.cr
            ),
            (7, 62, 5)
        );
        // Graded through the table, not the constant: the picker's default is
        // `ALL[0]`, so "the first row is bench-confirmed" is the property that
        // has to hold — and a `verified` flag on a const would be a tautology.
        assert!(ALL[0].verified);
        assert_eq!(ALL[0].id, US_STANDARD_SF7.id);
    }

    /// The two SF groups sit either side of the firmware's `sf <= 8` boundary, so
    /// a preset table that silently changed the preamble rule would show up here.
    #[test]
    fn the_two_sf_groups_derive_the_firmwares_own_preambles() {
        assert_eq!(preamble_for_sf(US_STANDARD_SF7.sf), 32);
        assert_eq!(preamble_for_sf(US_LEGACY_SF11.sf), 16);
        assert_eq!(preamble_for_sf(8), 32);
        assert_eq!(preamble_for_sf(9), 16);
    }

    /// The served form: a `protocol` on every entry, the 62 → 62.5 spelling in the
    /// note (the field cannot carry it), and no derived key on the wire.
    #[test]
    fn entries_name_their_protocol_and_spell_the_bandwidth() {
        let json = serde_json::to_value(presets()).expect("entries serialize");
        let entries = json.as_array().expect("an array");
        assert_eq!(entries.len(), ALL.len());
        let mut narrow = 0;
        for e in entries {
            assert_eq!(e["protocol"], PROTOCOL);
            for banned in ["preamble", "sync_word", "ldro", "dwell_ms"] {
                assert!(e.get(banned).is_none(), "carries derived {banned}");
            }
            let note = e["note"].as_str().expect("a note");
            if e["bw_khz"] == 62 {
                narrow += 1;
                assert!(note.contains("62.5"), "{e} hides the real bandwidth");
            }
        }
        assert!(narrow >= 10, "the narrow presets are most of this table");
    }

    /// The rule the whole table is graded by: `verified` means *this bench heard
    /// it*, and only the standard preset and the same frequency at the older SF
    /// qualify (AGENTS.md fact 16 — one net, both settings, one day). Everything
    /// else is transcribed, and a picker that showed the two identically would
    /// teach an operator to trust a copied number over a measured one.
    #[test]
    fn only_the_air_this_bench_received_claims_to_be_received() {
        let verified: Vec<&str> = ALL.iter().filter(|p| p.verified).map(|p| p.id).collect();
        assert_eq!(
            verified,
            vec![US_STANDARD_SF7.id, US_LEGACY_SF11.id],
            "a preset claims to be air this bench has received"
        );
    }

    /// Two rows carry a caveat that is easy to mistake for filler and delete: the
    /// contested Australian coding rate, and the New Zealand network's 2-byte path
    /// hash. Both decide whether a silent slot has a one-field fix, so they are
    /// pinned here rather than left to the reader's attention.
    #[test]
    fn the_rows_with_a_contested_or_unpresent_number_say_so() {
        assert!(
            AU_NARROW.note.contains("CR7") && AU_NARROW.cr == 8,
            "the disputed coding rate is no longer stated: {}",
            AU_NARROW.note
        );
        assert!(
            NZ_NARROW.note.contains("2-byte"),
            "the 2-byte path hash is no longer stated: {}",
            NZ_NARROW.note
        );
        assert!(
            US_PHILLY_500.note.contains("2-byte"),
            "the other 2-byte net lost its note: {}",
            US_PHILLY_500.note
        );
    }

    /// The menu is the table grouped, so it has to account for every row and
    /// name every region it shows: a region whose label is still its code is a
    /// picker printing "PT/868" where the app prints "Portugal 868", and a row
    /// in no region is a preset no filter will ever reveal.
    #[test]
    fn the_region_menu_counts_every_row_and_names_every_region() {
        let menu = regions();
        assert_eq!(
            menu.iter().map(|r| r.count).sum::<usize>(),
            ALL.len(),
            "a row belongs to no region"
        );
        for r in &menu {
            assert_eq!(
                r.count,
                ALL.iter().filter(|p| p.region == r.code).count(),
                "{}: count drifted from its rows",
                r.code
            );
            assert_ne!(r.label, r.code, "region {} has no name", r.code);
        }
        // Bench air first, and exactly one region can claim it.
        assert_eq!(menu[0].code, ALL[0].region);
        assert!(menu[0].verified);
        assert_eq!(menu.iter().filter(|r| r.verified).count(), 1);
    }
}
