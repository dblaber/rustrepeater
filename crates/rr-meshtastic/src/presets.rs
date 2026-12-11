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
//! # Where each frequency comes from
//!
//! The SF/BW/CR of every named preset is copied from firmware. The *frequency*
//! is the part firmware does not store, so it is **derived** here from
//! firmware's own arithmetic, which this crate reproduces and its tests
//! re-derive for every row ([`tests::the_model_reproduces_the_documented_defaults`]
//! pins it to the four numbers the project's docs state in prose):
//!
//! * the band's slot width is `spacing + 2*padding + bandwidth`, and the band
//!   holds `round((end - start + spacing) / width)` of them
//!   (`RadioInterface.cpp:1399-1400`),
//! * an unmodified node's slot is `hash(primary channel name) % slots`, and the
//!   factory channel name **is the preset's display name** — channel 0 is
//!   unnamed in a factory config, and `Channels::getName` substitutes
//!   `getModemPresetDisplayName()` for an empty name
//!   (`Channels.cpp:433-449`), so the preset's name picks the slot
//!   (`RadioInterface.cpp:1404-1435`). `hash()` is djb2 (`RadioInterface.cpp:985-1000`),
//! * the centre is `start + bandwidth/2 + padding + slot * width`
//!   (`RadioInterface.cpp:1441`).
//!
//! That reproduces `LongFast` US slot 20 = 906.875 MHz, `LongTurbo` US slot 14 =
//! 908.750 MHz (`joining-your-local-mesh.mdx:34`), `LongFast` EU_433 slot 4 =
//! 433.875 MHz and EU_868 slot 1 = 869.525 MHz (`radio-settings.mdx:39,47`), and
//! the EU_866 channels and EU_N_868 centre that firmware's own `regions[]`
//! comment names (`RadioInterface.cpp:144-150`). Six published numbers, one model.
//!
//! Two consequences an operator has to be told, because both are silence rather
//! than an error:
//!
//! * **The slot is only the factory default while the primary channel keeps its
//!   factory name.** Renaming channel 0 moves every node in the mesh to
//!   `hash(new name) % slots` — the docs call renaming the primary channel "the
//!   most common way a node ends up unreachable while looking correctly
//!   configured" (`joining-your-local-mesh.mdx:110`).
//! * **A preset is only legal in the regions whose profile lists it.** EU_868's
//!   list has no `*Turbo`: the band is 250 kHz wide and firmware refuses a
//!   500 kHz channel there (`RadioInterface.cpp:1213-1233`), so those three rows
//!   exist for US and EU_433 only.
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
//!   the SF/BW/CR of every named preset; the same numbers as prose at
//!   `references/Meshtastic/docs/about/overview/radio-settings.mdx:82-93`.
//! * `references/firmware/src/DisplayFormatters.cpp:4-57` — the display name of
//!   every preset, which is the string the slot hash eats. Note `LongMod`, not
//!   `LongModerate`: hashing the name a human would guess gives a slot nobody
//!   transmits on.
//! * `references/firmware/src/mesh/RadioInterface.cpp` — `regions[]` (band
//!   edges, per-region profile, `override_slot`), the profiles at :89-97
//!   (spacing/padding), the slot arithmetic at :1208-1211, :1399-1441, and
//!   `hash()` at :990.
//! * `references/Meshtastic/docs/about/overview/radio-settings.mdx:39,47,59` and
//!   `docs/getting-started/joining-your-local-mesh.mdx:34,110` — the factory
//!   slots quoted in prose, which are the six checks on the model.
//!
//! # The region menu
//!
//! [`regions()`] answers the same table grouped by region: the code, the band,
//! the duty cycle and power limit firmware states for it, how many rows it has,
//! and which row is that region's factory preset. It is *derived* from [`ALL`]
//! and [`REGIONS`] instead of written out a third time, because a menu that
//! lists a region with no rows — or a band the frequencies were not derived
//! from — misleads the way a wrong frequency does, quietly. The region dropdown
//! is the first control in the official clients, so the daemon's picker has to
//! have one; what it filters is the table below.

//! The table shape is deliberately identical to [`rr_meshcore::presets`] (the
//! two crates do not depend on each other) so the endpoint can merge both
//! tables into one envelope.

use serde::Serialize;

/// The `protocol` value a slot must carry to speak this air — the key
/// `Slot::sync_word()` and `Slot::preamble()` branch on. A preset copies it into
/// the draft, which is why it is not a display field.
pub const PROTOCOL: &str = "meshtastic";

/// One region of firmware's `regions[]` table, for the five regions [`ALL`]
/// covers. `RadioInterface.cpp:101-117` is the `RDEF` macro that defines the
/// fields; the rows are at :120 (US), :151 (EU_868), :128 (EU_433), :152
/// (EU_866) and :153 (EU_N_868).
///
/// This is production data, not test scaffolding, because two consumers need the
/// same numbers: the tests derive every row's frequency from it (so a band edge
/// that moves fails loudly instead of going silent on someone's air), and
/// `GET /api/config/presets` answers it as the **region menu** — the band edges,
/// duty cycle and power limit are what the official clients show beside a region
/// name, and a picker that invented its own would be a second, uncited story
/// about what the operator is allowed to transmit.
#[derive(Debug, Clone, Copy)]
pub struct RegionInfo {
    /// The code [`Preset::region`] carries and firmware's `lora.region` takes —
    /// `RDEF`'s `#name` string.
    pub code: &'static str,
    /// The region in words, for a menu. Ours: firmware ships the code and lets
    /// each client name it, so there is no upstream string to cite.
    pub name: &'static str,
    pub start_mhz: f64,
    pub end_mhz: f64,
    /// The region's `PROFILE_*` spacing and padding (`RadioInterface.cpp:89-97`),
    /// which is what makes a band's slot count — and therefore every factory
    /// slot — what it is.
    pub spacing_mhz: f64,
    pub padding_mhz: f64,
    /// `RDEF`'s last field, firmware's `int16_t overrideSlot`
    /// (`fw:src/mesh/MeshRadio.h:66`) — three arms, not two
    /// (`fw:src/mesh/RadioInterface.cpp:1425-1431`):
    /// `0` = `hash(primary channel name) % slots`
    /// (`OVERRIDE_SLOT_DEFAULT_CHANNEL_HASH`),
    /// `-1` = `hash(preset display name) % slots`
    /// (`OVERRIDE_SLOT_PRESET_HASH`, `MeshRadio.h:19-20`),
    /// `>0` = a fixed 1-based slot.
    ///
    /// A signed type because the middle arm is negative; a `u32` here could not
    /// hold `-1`, so a row transcribed from a future firmware `RDEF` would have
    /// silently become a huge slot number rather than the preset hash. No row
    /// in this checkout uses it — pinned by `no_shipped_region_needs_preset_hash`
    /// — which is why this is fidelity of the model and not a live bug.
    pub override_slot: i16,
    /// Duty cycle, percent (`RDEF`'s fourth field; 100 = unrestricted). The
    /// reason an EU net moves up the SFs instead of to another channel.
    pub duty_percent: f64,
    /// TX power limit in dBm (`RDEF`'s fifth field).
    pub power_dbm: u8,
    /// The preset firmware gives a factory node in this region (`RDEF`'s
    /// `default_preset`), as its display name — the same kind of value as
    /// [`Preset::firmware_name`], and the string the slot hash eats.
    pub default_preset: &'static str,
}

/// The five regions this table can place, in the order [`ALL`] groups its rows
/// (so a picker's first region holds its first rows). The numbers are firmware's
/// rows; only the order and [`RegionInfo::name`] are ours.
pub const REGIONS: &[RegionInfo] = &[
    RegionInfo {
        code: "US",
        name: "United States",
        start_mhz: 902.0,
        end_mhz: 928.0,
        spacing_mhz: 0.0,
        padding_mhz: 0.0,
        override_slot: 0,
        duty_percent: 100.0,
        power_dbm: 30,
        default_preset: "LongFast",
    },
    RegionInfo {
        code: "EU_868",
        name: "Europe 868",
        start_mhz: 869.4,
        end_mhz: 869.65,
        spacing_mhz: 0.0,
        padding_mhz: 0.0,
        override_slot: 0,
        duty_percent: 10.0,
        power_dbm: 27,
        default_preset: "LongFast",
    },
    RegionInfo {
        code: "EU_433",
        name: "Europe 433",
        start_mhz: 433.0,
        end_mhz: 434.0,
        spacing_mhz: 0.0,
        padding_mhz: 0.0,
        override_slot: 0,
        duty_percent: 10.0,
        power_dbm: 10,
        default_preset: "LongFast",
    },
    RegionInfo {
        code: "EU_866",
        name: "Europe 866",
        start_mhz: 865.6,
        end_mhz: 867.6,
        spacing_mhz: 0.4,
        padding_mhz: 0.0375,
        override_slot: 0,
        duty_percent: 2.5,
        power_dbm: 27,
        default_preset: "LiteFast",
    },
    RegionInfo {
        code: "EU_N_868",
        name: "Europe 868 narrow",
        start_mhz: 869.4,
        end_mhz: 869.65,
        spacing_mhz: 0.0,
        padding_mhz: 0.0104,
        override_slot: 1,
        duty_percent: 10.0,
        power_dbm: 27,
        default_preset: "NarrowSlow",
    },
];

impl RegionInfo {
    /// The band a row's `region` names. `None` means the row cites a region this
    /// table cannot place, which the tests treat as a failure.
    pub fn find(code: &str) -> Option<&'static RegionInfo> {
        REGIONS.iter().find(|r| r.code == code)
    }
}

/// A region as `GET /api/config/presets` serves the menu: the code a row
/// carries, what it is, how many rows this table has for it, and the legal
/// envelope firmware states for it.
///
/// The counts come from [`ALL`], so the menu cannot advertise a region whose
/// rows were deleted, and `default_id` is resolved through the same table — a
/// region whose factory preset has no row answers `None` rather than a guess.
#[derive(Debug, Clone, Serialize)]
pub struct Region {
    pub code: &'static str,
    /// `"Europe 868 (869.4–869.65 MHz)"` — the name plus the band, formatted
    /// from the same numbers as the fields below so the words cannot
    /// contradict them.
    pub label: String,
    pub count: usize,
    /// Whether this bench has received any air in this region.
    pub verified: bool,
    pub band_start_mhz: f64,
    pub band_end_mhz: f64,
    pub duty_percent: f64,
    pub power_dbm: u8,
    /// The region's factory preset, in words and as a row id.
    pub default_preset: &'static str,
    pub default_id: Option<&'static str>,
}

/// The region menu, in [`REGIONS`] order.
pub fn regions() -> Vec<Region> {
    REGIONS
        .iter()
        .map(|r| {
            let rows: Vec<&Preset> = ALL.iter().filter(|p| p.region == r.code).collect();
            Region {
                code: r.code,
                label: format!("{} ({}–{} MHz)", r.name, r.start_mhz, r.end_mhz),
                count: rows.len(),
                verified: rows.iter().any(|p| p.verified),
                band_start_mhz: r.start_mhz,
                band_end_mhz: r.end_mhz,
                duty_percent: r.duty_percent,
                power_dbm: r.power_dbm,
                default_preset: r.default_preset,
                default_id: rows
                    .iter()
                    .find(|p| p.firmware_name == r.default_preset)
                    .map(|p| p.id),
            }
        })
        .collect()
}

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
    /// Human label for a menu, e.g. `"LongFast — US 915 MHz (slot 20/104)"`.
    pub label: &'static str,
    /// Hz, not MHz — the same unit `[slot] freq_hz` takes.
    pub freq_hz: u32,
    /// Integer kHz, used as `bw_khz * 1000` Hz (`rr_core::airtime`, the
    /// daemon's `symbol_us`). Half-kHz bandwidths are stored truncated, like
    /// the config file and the radio's bandwidth byte both are, and the note
    /// states the real number (see [`bw_khz_label`]).
    pub bw_khz: u32,
    /// Spreading factor, 5..=12.
    pub sf: u8,
    /// Coding rate as the denominator alone (5 means 4/5), 5..=8. The presets
    /// differ here — the Turbo and Moderate/Slow ones are 4/8, the narrow
    /// profile is 4/6 — and a coding-rate mismatch is deaf, not slow, so it is
    /// never assumed.
    pub cr: u8,
    /// The firmware region code this air belongs to (`"US"`, `"EU_868"`,
    /// `"EU_N_868"`, …) — the value `lora.region` takes.
    pub region: &'static str,
    /// Firmware's long display name for this preset — the name an unmodified
    /// node gives its primary channel, and therefore the exact string the
    /// factory slot is a hash *of*. Deliberately not served: it is not a radio
    /// parameter, and a preset editor that copied it into a slot name would be
    /// renaming a slot behind the operator's back. The tests derive every row's
    /// frequency from it, which is what keeps the numbers from drifting.
    pub firmware_name: &'static str,
    /// One sentence an operator needs: what this air is, and any caveat about
    /// the numbers themselves (a factory slot that a renamed channel abandons,
    /// a non-default CR, a band too narrow for the preset's bandwidth).
    pub note: &'static str,
    /// Whether this bench has received this air itself. `false` means the
    /// numbers are cited from firmware or the project's docs, which is a
    /// different kind of claim — see the module docs.
    pub verified: bool,
}

/// The curated Meshtastic presets, grouped by region and, inside a region, from
/// the widest bandwidth down — the order a picker shows them, with the one
/// bench-confirmed air first so a default entry is a measured one.
pub const ALL: &[Preset] = &[
    // ------------------------------------------------------------------ US ---
    // 902.0–928.0 MHz, no spacing, no padding (PROFILE_STD, RadioInterface.cpp:89,120):
    // 104 slots at 250 kHz, 208 at 125 kHz, 52 at 500 kHz.
    Preset {
        // MeshRadio.h:295-301 — LONG_FAST is the `default:` branch: 250 kHz,
        // SF11, CR 5 (same numbers as LORA_SF_DEFAULT/LORA_CR_DEFAULT/
        // LORA_BW_DEFAULT_KHZ). Slot: `hash("LongFast") % 104` = 19 → slot 20,
        // 902.0 + 0.125 + 19*0.25 — and the docs state that number as prose
        // ("Slot 20 (centered at 906.875 MHz)", radio-settings.mdx:59; also
        // joining-your-local-mesh.mdx:34). The air this bench has repeated on
        // since 2026-11-22: a peer bot answered our `ping` and quoted the SNR it
        // measured, so shipped firmware parsed our header and payload rather than
        // merely receiving bits (AGENTS.md facts 9 and 22). The 869.618 MHz in
        // the old openhop config is *not* this preset: that is a MeshCore EU/UK
        // narrow channel, which is why fact 9 says not to trust it as a
        // Meshtastic default.
        id: "longfast-us",
        label: "LongFast — US 915 MHz (slot 20/104)",
        freq_hz: 906_875_000,
        bw_khz: 250,
        sf: 11,
        cr: 5,
        region: "US",
        firmware_name: "LongFast",
        note: "The US factory-reset default (slot 20 of 104) and the air this bench repeats on: a peer bot decoded our frame and quoted the SNR (facts 9, 22).",
        verified: true,
    },
    Preset {
        // MeshRadio.h:250-254 — LONG_TURBO: 500 kHz, SF11, CR 8. Slot 14 comes
        // from `hash("LongTurbo") % 52` = 13 → 902.0 + 0.25 + 13*0.5 = 908.750,
        // which joining-your-local-mesh.mdx:34 states as prose ("Long Turbo
        // listens on slot 14 at 908.750 MHz"). Listed because the preset name
        // picks the slot: a US net that chose LongTurbo sits 1.875 MHz and one
        // coding rate away from every LongFast node, and a coding-rate mismatch
        // is deaf, not slow. The same docs (:42) record that the on-screen US
        // setup starts a *new* node on LongTurbo while a client-set US region
        // leaves it on LongFast — two nodes made on the same day can sit nearly
        // 2 MHz apart, which is what this row and the one above are for.
        id: "longturbo-us",
        label: "LongTurbo — US 915 MHz (slot 14/52)",
        freq_hz: 908_750_000,
        bw_khz: 500,
        sf: 11,
        cr: 8,
        region: "US",
        firmware_name: "LongTurbo",
        note: "CR 8 at 500 kHz, 1.875 MHz from LongFast: the preset name chooses the slot, so a net that moved here is inaudible to a LongFast-only plan.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:220-224 — SHORT_TURBO: 500 kHz, SF7, CR 5. Slot
        // `hash("ShortTurbo") % 52` = 49 → 902.0 + 0.25 + 49*0.5, which lands
        // near the top of the band: a factory ShortTurbo node is 18 MHz from a
        // factory LongTurbo node on the same preset family.
        id: "shortturbo-us",
        label: "ShortTurbo — US 915 MHz (slot 50/52)",
        freq_hz: 926_750_000,
        bw_khz: 500,
        sf: 7,
        cr: 5,
        region: "US",
        firmware_name: "ShortTurbo",
        note: "The 500 kHz band's fastest preset, and the factory hash puts it near the top of the band (slot 50 of 52) — same air as MediumTurbo/LongTurbo only by bandwidth, never by slot.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:245-249 — MEDIUM_TURBO: 500 kHz, SF9, CR 5. Slot
        // `hash("MediumTurbo") % 52` = 46.
        id: "mediumturbo-us",
        label: "MediumTurbo — US 915 MHz (slot 47/52)",
        freq_hz: 925_250_000,
        bw_khz: 500,
        sf: 9,
        cr: 5,
        region: "US",
        firmware_name: "MediumTurbo",
        note: "Factory slot 47 of 52. Shares the 500 kHz grid with ShortTurbo and LongTurbo but no frequency with either, so a two-slot plan cannot cover the Turbo family.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:225-229 — SHORT_FAST: 250 kHz, SF7, CR 5 (docs table row
        // "Short Range / Fast"). Slot `hash("ShortFast") % 104` = 67.
        id: "shortfast-us",
        label: "ShortFast — US 915 MHz (slot 68/104)",
        freq_hz: 918_875_000,
        bw_khz: 250,
        sf: 7,
        cr: 5,
        region: "US",
        firmware_name: "ShortFast",
        note: "Congestion-driven nets move to ShortFast. Slot 68 of 104 is where an unmodified node lands; a net whose primary channel was renamed sits on another slot of the same band.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:230-234 — SHORT_SLOW: 250 kHz, SF8, CR 5. (Older firmware
        // listed Short Slow at 31.25 kHz; the pinned tree and the docs table
        // agree on 250 kHz, and this crate cites the pinned tree.) Slot
        // `hash("ShortSlow") % 104` = 74.
        id: "shortslow-us",
        label: "ShortSlow — US 915 MHz (slot 75/104)",
        freq_hz: 920_625_000,
        bw_khz: 250,
        sf: 8,
        cr: 5,
        region: "US",
        firmware_name: "ShortSlow",
        note: "250 kHz like ShortFast, one SF slower — the same slot grid, a different channel, so hearing ShortFast here says nothing about ShortFast traffic elsewhere.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:235-239 — MEDIUM_FAST: 250 kHz, SF9, CR 5. Slot
        // `hash("MediumFast") % 104` = 44.
        id: "mediumfast-us",
        label: "MediumFast — US 915 MHz (slot 45/104)",
        freq_hz: 913_125_000,
        bw_khz: 250,
        sf: 9,
        cr: 5,
        region: "US",
        firmware_name: "MediumFast",
        note: "A common congestion escape from LongFast. SF9 at 250 kHz is ~4x the airtime per bit of LongFast, so a duty-cycled net can carry more of it.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:240-244 — MEDIUM_SLOW: 250 kHz, SF10, CR 5. Slot
        // `hash("MediumSlow") % 104` = 51.
        id: "mediumslow-us",
        label: "MediumSlow — US 915 MHz (slot 52/104)",
        freq_hz: 914_875_000,
        bw_khz: 250,
        sf: 10,
        cr: 5,
        region: "US",
        firmware_name: "MediumSlow",
        note: "SF10 at 250 kHz: longer range than MediumFast for a little over half the airtime of LongFast. Factory slot 52 of 104.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:255-259 — LONG_MODERATE: 125 kHz, SF11, CR 8. Slot
        // `hash("LongMod") % 208` = 5 — the display name is `LongMod`, and
        // hashing "LongModerate" instead lands on slot 61, which nobody here
        // transmits on.
        id: "longmoderate-us",
        label: "LongModerate — US 915 MHz (slot 6/208)",
        freq_hz: 902_687_500,
        bw_khz: 125,
        sf: 11,
        cr: 8,
        region: "US",
        firmware_name: "LongMod",
        note: "Half the bandwidth and one coding rate away from LongFast, so it is inaudible to a LongFast plan in both directions. CR 8, and firmware hashes the name \"LongMod\" to reach this slot.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:260-264 — LONG_SLOW: 125 kHz, SF12, CR 8. Slot
        // `hash("LongSlow") % 208` = 26. Not in the docs' nine "general purpose"
        // presets, but it is in PRESETS_STD (RadioInterface.cpp:42-44), so a
        // node can be configured onto it.
        id: "longslow-us",
        label: "LongSlow — US 915 MHz (slot 27/208)",
        freq_hz: 905_312_500,
        bw_khz: 125,
        sf: 12,
        cr: 8,
        region: "US",
        firmware_name: "LongSlow",
        note: "The slowest preset US allows: a 128 B frame is several seconds of airtime, so a dwell derived from it is long and a multi-slot plan pays for it (see the coverage table).",
        verified: false,
    },
    // --------------------------------------------------------------- EU_868 ---
    // 869.4–869.65 MHz, no spacing, no padding (PROFILE_EU868, :89,151): ONE
    // 250 kHz slot, two 125 kHz. The three *Turbo presets are absent from
    // PRESETS_EU_868 (:46-48) because a 500 kHz channel does not fit a 250 kHz
    // band — firmware refuses it (RadioInterface.cpp:1213-1233), so no row here.
    Preset {
        // MeshRadio.h LONG_FAST. The band holds exactly one 250 kHz slot, so the
        // hash has nothing to choose: slot 1, 869.4 + 0.125 = 869.525, which is
        // what radio-settings.mdx:47 states ("slot 1 with a center frequency of
        // 869.525 MHz").
        id: "longfast-eu868",
        label: "LongFast — EU 868 (slot 1/1)",
        freq_hz: 869_525_000,
        bw_khz: 250,
        sf: 11,
        cr: 5,
        region: "EU_868",
        firmware_name: "LongFast",
        note: "The only 250 kHz slot the 869.4–869.65 band holds, so every European LongFast node shares this one channel.",
        verified: false,
    },
    Preset {
        // MeshRadio.h SHORT_FAST. Same single 250 kHz slot as LongFast EU_868:
        // the bandwidth, not the preset, fixes the frequency here.
        id: "shortfast-eu868",
        label: "ShortFast — EU 868 (slot 1/1)",
        freq_hz: 869_525_000,
        bw_khz: 250,
        sf: 7,
        cr: 5,
        region: "EU_868",
        firmware_name: "ShortFast",
        note: "Same channel as LongFast EU_868 — 869.525 is the only 250 kHz slot the band holds — so only the SF separates the two nets.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:230-234 — SHORT_SLOW, 250 kHz SF8 CR 5, and in
        // PRESETS_EU_868. One 250 kHz slot again.
        id: "shortslow-eu868",
        label: "ShortSlow — EU 868 (slot 1/1)",
        freq_hz: 869_525_000,
        bw_khz: 250,
        sf: 8,
        cr: 5,
        region: "EU_868",
        firmware_name: "ShortSlow",
        note: "One of five EU_868 presets that all sit on 869.525: the band has a single 250 kHz slot, so SF is the only thing separating those nets.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:235-239 — MEDIUM_FAST, 250 kHz SF9 CR 5.
        id: "mediumfast-eu868",
        label: "MediumFast — EU 868 (slot 1/1)",
        freq_hz: 869_525_000,
        bw_khz: 250,
        sf: 9,
        cr: 5,
        region: "EU_868",
        firmware_name: "MediumFast",
        note: "869.525 again, at SF9. Duty cycle in this band is 10 %, which is why a busy EU net moves up the SFs rather than to another frequency.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:240-244 — MEDIUM_SLOW, 250 kHz SF10 CR 5.
        id: "mediumslow-eu868",
        label: "MediumSlow — EU 868 (slot 1/1)",
        freq_hz: 869_525_000,
        bw_khz: 250,
        sf: 10,
        cr: 5,
        region: "EU_868",
        firmware_name: "MediumSlow",
        note: "The EU_868 net that is not LongFast is usually one of these — same frequency, different SF, so a LongFast-only plan sees silence (fact 30's failure signature).",
        verified: false,
    },
    Preset {
        // MeshRadio.h:255-259 — LONG_MODERATE: 125 kHz SF11 CR 8. Two 125 kHz
        // slots fit the band and the hash of "LongMod" picks the second:
        // 869.4 + 0.0625 + 1*0.125 = 869.5875.
        id: "longmoderate-eu868",
        label: "LongModerate — EU 868 (slot 2/2)",
        freq_hz: 869_587_500,
        bw_khz: 125,
        sf: 11,
        cr: 8,
        region: "EU_868",
        firmware_name: "LongMod",
        note: "A 125 kHz preset gets two slots in this band and the factory hash takes the second. 869.525 is not one of them — the wider channel moves the centre.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:260-264 — LONG_SLOW: 125 kHz SF12 CR 8. Slot
        // `hash("LongSlow") % 2` = 0 → 869.4625.
        id: "longslow-eu868",
        label: "LongSlow — EU 868 (slot 1/2)",
        freq_hz: 869_462_500,
        bw_khz: 125,
        sf: 12,
        cr: 8,
        region: "EU_868",
        firmware_name: "LongSlow",
        note: "The other 125 kHz slot of the band, at SF12 — a 128 B frame here costs several seconds of airtime, so read the coverage table before adding it to a plan.",
        verified: false,
    },
    // --------------------------------------------------------------- EU_433 ---
    // 433.0–434.0 MHz, PROFILE_STD (:128): four 250 kHz slots, eight 125 kHz,
    // two 500 kHz. The docs quote the four and the factory LongFast slot 4
    // (radio-settings.mdx:39), which the model reproduces.
    Preset {
        // MeshRadio.h LONG_FAST. radio-settings.mdx:39 — four slots at
        // LongFast, factory reset picks slot 4, "a center frequency of 433.875
        // MHz": `hash("LongFast") % 4` = 3 → 433.0 + 0.125 + 3*0.25.
        id: "longfast-eu433",
        label: "LongFast — EU 433 (slot 4/4)",
        freq_hz: 433_875_000,
        bw_khz: 250,
        sf: 11,
        cr: 5,
        region: "EU_433",
        firmware_name: "LongFast",
        note: "The factory-reset default (slot 4 of four). Only four slots exist, so a 433 net is one of these or nothing.",
        verified: false,
    },
    Preset {
        // SHORT_FAST, 250 kHz SF7: `hash("ShortFast") % 4` = 3 → the same slot
        // as LongFast 433, which the narrow band forces.
        id: "shortfast-eu433",
        label: "ShortFast — EU 433 (slot 4/4)",
        freq_hz: 433_875_000,
        bw_khz: 250,
        sf: 7,
        cr: 5,
        region: "EU_433",
        firmware_name: "ShortFast",
        note: "Slot 4 again: with only four 250 kHz slots, three of the 433 presets collide on 433.875 and only the SF separates them.",
        verified: false,
    },
    Preset {
        // SHORT_SLOW, 250 kHz SF8: `hash("ShortSlow") % 4` = 2.
        id: "shortslow-eu433",
        label: "ShortSlow — EU 433 (slot 3/4)",
        freq_hz: 433_625_000,
        bw_khz: 250,
        sf: 8,
        cr: 5,
        region: "EU_433",
        firmware_name: "ShortSlow",
        note: "Slot 3 of four. 433 gets its range from the band, not the preset, so expect a long dwell at the slower SFs.",
        verified: false,
    },
    Preset {
        // MEDIUM_FAST, 250 kHz SF9: `hash("MediumFast") % 4` = 0.
        id: "mediumfast-eu433",
        label: "MediumFast — EU 433 (slot 1/4)",
        freq_hz: 433_125_000,
        bw_khz: 250,
        sf: 9,
        cr: 5,
        region: "EU_433",
        firmware_name: "MediumFast",
        note: "Slot 1 of four: the band's own edge is 433.0, so this channel's centre is 125 kHz inside it.",
        verified: false,
    },
    Preset {
        // MEDIUM_SLOW, 250 kHz SF10: `hash("MediumSlow") % 4` = 3.
        id: "mediumslow-eu433",
        label: "MediumSlow — EU 433 (slot 4/4)",
        freq_hz: 433_875_000,
        bw_khz: 250,
        sf: 10,
        cr: 5,
        region: "EU_433",
        firmware_name: "MediumSlow",
        note: "Shares 433.875 with LongFast and ShortFast EU_433 — three presets, one channel, three SFs.",
        verified: false,
    },
    Preset {
        // SHORT_TURBO, 500 kHz SF7: two slots in a 1 MHz band, `hash("ShortTurbo") % 2` = 1.
        id: "shortturbo-eu433",
        label: "ShortTurbo — EU 433 (slot 2/2)",
        freq_hz: 433_750_000,
        bw_khz: 500,
        sf: 7,
        cr: 5,
        region: "EU_433",
        firmware_name: "ShortTurbo",
        note: "A 1 MHz band holds two 500 kHz channels; this preset's hash takes the second. 10 % duty cycle applies in this band.",
        verified: false,
    },
    Preset {
        // MEDIUM_TURBO, 500 kHz SF9: `hash("MediumTurbo") % 2` = 0.
        id: "mediumturbo-eu433",
        label: "MediumTurbo — EU 433 (slot 1/2)",
        freq_hz: 433_250_000,
        bw_khz: 500,
        sf: 9,
        cr: 5,
        region: "EU_433",
        firmware_name: "MediumTurbo",
        note: "The first of the band's two 500 kHz channels, at SF9.",
        verified: false,
    },
    Preset {
        // LONG_TURBO, 500 kHz SF11 CR 8: `hash("LongTurbo") % 2` = 1 — the same
        // channel as ShortTurbo 433, separated by SF and coding rate.
        id: "longturbo-eu433",
        label: "LongTurbo — EU 433 (slot 2/2)",
        freq_hz: 433_750_000,
        bw_khz: 500,
        sf: 11,
        cr: 8,
        region: "EU_433",
        firmware_name: "LongTurbo",
        note: "Same channel as ShortTurbo EU_433 and a different world on air: SF11/CR8 versus SF7/CR5, so neither hears the other.",
        verified: false,
    },
    Preset {
        // LONG_MODERATE, 125 kHz SF11 CR 8: eight slots, `hash("LongMod") % 8` = 5.
        id: "longmoderate-eu433",
        label: "LongModerate — EU 433 (slot 6/8)",
        freq_hz: 433_687_500,
        bw_khz: 125,
        sf: 11,
        cr: 8,
        region: "EU_433",
        firmware_name: "LongMod",
        note: "125 kHz doubles the band's slot count to eight, so this preset's factory channel is not one of the 250 kHz four.",
        verified: false,
    },
    Preset {
        // LONG_SLOW, 125 kHz SF12 CR 8: `hash("LongSlow") % 8` = 2.
        id: "longslow-eu433",
        label: "LongSlow — EU 433 (slot 3/8)",
        freq_hz: 433_312_500,
        bw_khz: 125,
        sf: 12,
        cr: 8,
        region: "EU_433",
        firmware_name: "LongSlow",
        note: "The slowest preset this band allows; its dwell is seconds, so it belongs alone or first in a scan plan.",
        verified: false,
    },
    // --------------------------------------------------------------- EU_866 ---
    // 865.6–867.6 MHz with PROFILE_LITE (:92 — 400 kHz spacing, 37.5 kHz
    // padding), whose own comment names the result: "Gives 4 channels at
    // 865.7/866.3/866.9/867.5 MHz" (RadioInterface.cpp:144-146). Only the two
    // LITE presets are legal here (PRESETS_LITE, :52), and the band is 2.5 %
    // duty cycle.
    Preset {
        // MeshRadio.h:265-269 — LITE_SLOW: 125 kHz, SF10, CR 5. The region's own
        // default preset is LITE_FAST, so this row is a choice, not a default;
        // `hash("LiteSlow") % 4` = 0 → the comment's 865.7.
        id: "liteslow-eu866",
        label: "LiteSlow — EU 866 (slot 1/4)",
        freq_hz: 865_700_000,
        bw_khz: 125,
        sf: 10,
        cr: 5,
        region: "EU_866",
        firmware_name: "LiteSlow",
        note: "One of the four channels firmware names for this band (865.7/866.3/866.9/867.5), 2.5 % duty cycle. Selecting a LITE preset on an EU_868 node switches its region to EU_866.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:270-274 — LITE_FAST: 125 kHz, SF9, CR 5, and EU_866's
        // default preset. `hash("LiteFast") % 4` = 1 → the comment's 866.3.
        id: "litefast-eu866",
        label: "LiteFast — EU 866 (slot 2/4)",
        freq_hz: 866_300_000,
        bw_khz: 125,
        sf: 9,
        cr: 5,
        region: "EU_866",
        firmware_name: "LiteFast",
        note: "EU_866's own default preset, on the second of its four channels. The 400 kHz spacing is what puts these centres where they are — the band is not a continuous grid.",
        verified: false,
    },
    // ------------------------------------------------------------- EU_N_868 ---
    // The narrow sibling of EU_868: same 869.4–869.65 band, PROFILE_NARROW with
    // 10.4 kHz padding (:93) and `override_slot = 1` (:153) — the only region in
    // the table whose slot is fixed rather than hashed. Three channels at
    // 869.442/869.525/869.608 per firmware's own comment (:148-150); the
    // override is the first of them.
    Preset {
        // MeshRadio.h:280-284 — NARROW_SLOW: 62.5 kHz, SF8, CR 6, and this
        // region's default preset. CR 6 is the detail that bites: nothing else in
        // this table is 4/6.
        id: "narrowslow-eun868",
        label: "NarrowSlow — EU 868 narrow (slot 1/3)",
        freq_hz: 869_442_000,
        bw_khz: 62,
        sf: 8,
        cr: 6,
        region: "EU_N_868",
        firmware_name: "NarrowSlow",
        note: "The narrow band's fixed channel (869.442, the first of the three centres firmware names) — CR 4/6, which nothing else in this table uses, so a 4/5 slot here hears nothing.",
        verified: false,
    },
    Preset {
        // MeshRadio.h:275-279 — NARROW_FAST: 62.5 kHz, SF7, CR 6. Same fixed
        // slot: the override pins the channel for both narrow presets.
        id: "narrowfast-eun868",
        label: "NarrowFast — EU 868 narrow (slot 1/3)",
        freq_hz: 869_442_000,
        bw_khz: 62,
        sf: 7,
        cr: 6,
        region: "EU_N_868",
        firmware_name: "NarrowFast",
        note: "Same channel as NarrowSlow — the region fixes the slot, so only the SF separates them. Not 869.525: that centre belongs to the 250 kHz EU_868 channel.",
        verified: false,
    },
];

/// The firmware channel name a **published** default key proves for a heard
/// frame's header hash.
///
/// A Meshtastic channel hash is `XOR(name bytes) ^ XOR(PSK bytes)` over the whole
/// name and key ([`crate::crypto::channel_hash`]), and firmware's PSK #1 ships in
/// every build. That is the only key a passive receiver may spend against a hash
/// its own rows do not claim, and with it a header hash **is a factory primary
/// channel name** — `0x08` is `LongFast`. Renaming a channel moves the hash, and
/// this cannot recover that name: it returns `None` rather than guessing, which
/// is what keeps the MQTT fallback (`0x<hh>`) honest for a renamed channel.
///
/// The scan loop uses this for a frame the built-in default key opened: the
/// frame's own header hash names the channel it travelled on, and that name is
/// what a firmware gateway writes as `ServiceEnvelope.channel_id` and its
/// `2/e/<channel>/` topic level — not the local key row's label.
pub fn channel_name_for_hash(hash: u8) -> Option<&'static str> {
    let psk = crate::crypto::default_psk(crate::crypto::DEFAULT_PSK_INDEX)?;
    ALL.iter()
        .find(|p| crate::crypto::channel_hash(p.firmware_name.as_bytes(), &psk) == hash)
        .map(|p| p.firmware_name)
}

/// What this table does not cover, in the operator's words rather than ours.
///
/// The endpoint's `note` explains the missing *keys*; this explains the missing
/// *rows*, which is the other thing a slot editor gets asked.
pub const UNLISTED: &str = "Only presets this project can place. The preset itself is always \
                            firmware's (SF/BW/CR from MeshRadio.h); what needs a source is the \
                            FREQUENCY, so the rows are the presets of the regions this table can \
                            derive a factory slot for — US, EU_868, EU_433, EU_866 and EU_N_868. \
                            Other regions (CN, ANZ, JP, RU, KR, TW, IN, NZ_865, TH, BR_902, …) are \
                            the same arithmetic on their own band edges: firmware's `regions[]` \
                            gives the start, end, spacing and padding, the band holds \
                            `round(span / (spacing + 2*padding + bw))` slots, and an unmodified \
                            node sits on `djb2(preset display name) % slots` — or read the slot \
                            off your own node, which is the honest answer if its primary channel \
                            was renamed, because the hash is of that name. Also absent: the TINY \
                            presets (2 m / 70 cm amateur regions, which need a licensed band and \
                            a radio that covers it) and the wide-LORA variants (812.5/1625 kHz in \
                            MY_919 and LORA_24), which this project's radio bandwidth field does \
                            not reach. A wrong frequency reads as silence, not as an error, so \
                            guessing is not a free attempt here.";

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
/// truncated. Meshtastic's general presets are all whole-kHz except the narrow
/// profile's 62.5, so this returns `None` for everything but that; the MeshCore
/// table shares this exact shape and needs it constantly, and one rule for both
/// tables is easier to trust than two.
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

    /// The band a row's `region` names is firmware's row, in production
    /// ([`REGIONS`]) — the model and the region menu read the same numbers, so
    /// the menu cannot advertise a band the frequencies were not derived from.
    fn band(region: &str) -> &'static RegionInfo {
        RegionInfo::find(region).unwrap_or_else(|| panic!("no band modelled for {region}"))
    }

    /// The hash of firmware's own named public channel resolves back to that
    /// name, and the unnamed default resolves to nothing — the two halves that
    /// let the scan loop name a `LongFast` hearing without inventing a name for
    /// an unnamed channel.
    #[test]
    fn a_public_hash_names_the_preset_channel() {
        assert_eq!(
            channel_name_for_hash(crate::crypto::default_public_channel_hash()),
            Some("LongFast"),
            "PSK #1 + `LongFast` is the 0x08 hash this bench hears"
        );
        assert_eq!(
            channel_name_for_hash(crate::crypto::default_channel_hash()),
            None,
            "the unnamed default is not a preset channel"
        );
    }

    /// `RadioInterface.cpp:985-1000` — djb2, over the primary channel's name,
    /// which for an unmodified node is the preset's display name.
    fn djb2(s: &str) -> u32 {
        let mut h: u32 = 5381;
        for b in s.as_bytes() {
            h = h
                .wrapping_shl(5)
                .wrapping_add(h)
                .wrapping_add(u32::from(*b));
        }
        h
    }
    /// The bandwidth firmware's arithmetic actually uses, undoing the
    /// truncation `bw_khz` stores (the config field and the radio's bandwidth
    /// byte are integer kHz, firmware's `modemPresetToParams` is 62.5). Same
    /// table as the production [`bw_khz_label`], and the test below asserts the
    /// two agree, so the model cannot quietly drift from the caveat it prints.
    fn bw_khz_real(bw_khz: u32) -> f64 {
        match bw_khz_label(bw_khz) {
            Some(label) => label.parse::<f64>().unwrap_or(f64::from(bw_khz)),
            None => f64::from(bw_khz),
        }
    }

    /// `RadioInterface.cpp:1208-1211` (`applyModemConfig`) and :1397-1400
    /// (`resolveFrequencySlot`): the slot count of a bandwidth in a band.
    fn slot_count(b: &RegionInfo, bw_khz: u32) -> u32 {
        let width = b.spacing_mhz + 2.0 * b.padding_mhz + bw_khz_real(bw_khz) / 1000.0;
        (((b.end_mhz - b.start_mhz + b.spacing_mhz) / width) + 0.5).floor() as u32
    }

    /// The factory channel of a preset in a band, in Hz: slot index, then
    /// `RadioInterface.cpp:1441`'s centre. Returned with the slot count so a
    /// label can state "slot N/M" from the same arithmetic.
    ///
    /// `name` is the string the slot hash eats — the preset's display name,
    /// which is what firmware hashes for a factory node (see
    /// [`factory_slot`] for why the two hash arms agree there).
    fn factory_channel(region: &str, bw_khz: u32, name: &str) -> (u32, u32, f64) {
        let b = band(region);
        let n = slot_count(b, bw_khz);
        let width = b.spacing_mhz + 2.0 * b.padding_mhz + bw_khz_real(bw_khz) / 1000.0;
        let slot = factory_slot(b, n, name);
        let mhz =
            b.start_mhz + bw_khz_real(bw_khz) / 2000.0 + b.padding_mhz + f64::from(slot) * width;
        (slot, n, mhz)
    }

    /// `RadioInterface.cpp:1425-1431`, all three arms: an explicit 1-based slot
    /// wins, else the preset-name hash, else the channel-name hash.
    ///
    /// The last two are **the same arithmetic on the same string** for anything
    /// this table can express. Firmware hashes `channels.getName(primary)` for
    /// the `0` arm, and `getName` returns the *preset display name* whenever the
    /// primary channel is unnamed (`fw:src/mesh/Channels.cpp:434-449`) — which is
    /// exactly a factory node, and the only node shape a preset row describes.
    /// The arms part company only for an operator who renamed their primary
    /// channel, and then the frequency depends on a string no preset table has.
    /// So this arm is here so a `-1` row transcribed from a future `RDEF` means
    /// what firmware means, not because it moves a number today;
    /// `the_preset_hash_arm_agrees_with_the_channel_hash_arm` pins that it does
    /// not, which is what keeps the equivalence from being an assumption.
    fn factory_slot(b: &RegionInfo, n: u32, name: &str) -> u32 {
        // The modulo guard is firmware's own (`RadioInterface.cpp:1406-1411`):
        // a degenerate band answers 0 slots, and `% 0` is a crash there.
        if n == 0 {
            return 0;
        }
        if b.override_slot > 0 {
            (b.override_slot - 1) as u32
        } else {
            djb2(name) % n
        }
    }

    /// The model is only worth trusting for the rows it was not written from.
    /// These six numbers are published by other people — four in the Meshtastic
    /// docs, two in firmware's own `regions[]` comment — and this reproduces all
    /// six, which is what makes the *other* rows' slots a derivation rather than
    /// a guess.
    #[test]
    fn the_model_reproduces_the_documented_defaults() {
        // joining-your-local-mesh.mdx:34 — "Long Fast listens on slot 20 at
        // 906.875 MHz while Long Turbo listens on slot 14 at 908.750 MHz".
        let (slot, n, mhz) = factory_channel("US", 250, "LongFast");
        assert_eq!((slot + 1, n), (20, 104));
        assert!((mhz - 906.875).abs() < 1e-6, "{mhz}");
        let (slot, n, mhz) = factory_channel("US", 500, "LongTurbo");
        assert_eq!((slot + 1, n), (14, 52));
        assert!((mhz - 908.750).abs() < 1e-6, "{mhz}");
        // radio-settings.mdx:39 — EU_433 has four LongFast slots and factory
        // reset picks slot 4 at 433.875 MHz.
        let (slot, n, mhz) = factory_channel("EU_433", 250, "LongFast");
        assert_eq!((slot + 1, n), (4, 4));
        assert!((mhz - 433.875).abs() < 1e-6, "{mhz}");
        // radio-settings.mdx:47 — EU_868's one slot, 869.525 MHz.
        let (slot, n, mhz) = factory_channel("EU_868", 250, "LongFast");
        assert_eq!((slot + 1, n), (1, 1));
        assert!((mhz - 869.525).abs() < 1e-6, "{mhz}");
        // RadioInterface.cpp:144-146 — EU_866 "Gives 4 channels at
        // 865.7/866.3/866.9/867.5 MHz": the two LITE presets' hashes land on two
        // of exactly those four.
        let (slot, n, mhz) = factory_channel("EU_866", 125, "LiteSlow");
        assert_eq!((slot + 1, n), (1, 4));
        assert!((mhz - 865.7).abs() < 1e-6, "{mhz}");
        let (slot, n, mhz) = factory_channel("EU_866", 125, "LiteFast");
        assert_eq!((slot + 1, n), (2, 4));
        assert!((mhz - 866.3).abs() < 1e-6, "{mhz}");
        // RadioInterface.cpp:148-150 — EU_N_868's centres are
        // 869.442/869.525/869.608 and RDEF pins it to the first.
        let (slot, n, mhz) = factory_channel("EU_N_868", 62, "NarrowSlow");
        assert_eq!((slot + 1, n), (1, 3));
        assert!((mhz - 869.4417).abs() < 1e-3, "{mhz}");
    }
    /// The `-1` arm must be *representable and inert*, not speculative.
    ///
    /// A row transcribed from a future `RDEF(..., -1)` now parses and derives
    /// the preset-name hash instead of a nonsensical slot number, and for a
    /// factory node that is the same slot the `0` arm already picks — because
    /// firmware's `getName()` hands back the preset display name for an unnamed
    /// primary channel (`fw:src/mesh/Channels.cpp:434-449`). If this ever fails,
    /// the two arms have stopped agreeing and every `-1` row's frequency is a
    /// guess.
    #[test]
    fn the_preset_hash_arm_agrees_with_the_channel_hash_arm() {
        for p in ALL {
            let base = band(p.region);
            let n = slot_count(base, p.bw_khz);

            let mut channel_hash = *base;
            channel_hash.override_slot = 0; // OVERRIDE_SLOT_DEFAULT_CHANNEL_HASH
            let mut preset_hash = *base;
            preset_hash.override_slot = -1; // OVERRIDE_SLOT_PRESET_HASH

            assert_eq!(
                factory_slot(&channel_hash, n, p.firmware_name),
                factory_slot(&preset_hash, n, p.firmware_name),
                "{}: the two hash arms disagree for a factory node",
                p.id
            );
        }
        // And `-1` is genuinely a third arm, not a silent no-op: a band whose
        // slot count actually varies the hash proves the hash ran, and a fixed
        // override still beats both.
        let us = band("US");
        let n = slot_count(us, 250);
        assert_eq!(n, 104, "US/250 has 104 slots, so the hash is not constant");
        assert_ne!(
            factory_slot(us, n, "LongFast"),
            factory_slot(us, n, "ShortFast"),
            "the hash must depend on the name it was given"
        );
        let mut fixed = *us;
        fixed.override_slot = 7;
        assert_eq!(factory_slot(&fixed, n, "whatever"), 6, "1-based to 0-based");
        // Firmware guards `% 0` on a degenerate band (`RadioInterface.cpp:1406`);
        // so must we, or a bad row panics instead of answering.
        assert_eq!(factory_slot(us, 0, "LongFast"), 0);
    }

    /// No region in this firmware checkout uses the preset-hash arm: every
    /// `RDEF` ends in `0` or a positive slot (`RadioInterface.cpp:120-359`,
    /// `EU_N_868` = 1, the 2.4/70cm bands 13–137). Pinned so that if firmware
    /// adds a `-1` row, the diff that transcribes it is a deliberate act and
    /// this test says which row changed — rather than the model quietly moving
    /// a preset's frequency.
    #[test]
    fn no_shipped_region_needs_preset_hash() {
        let preset_hash_rows: Vec<_> = REGIONS
            .iter()
            .filter(|r| r.override_slot == -1)
            .map(|r| r.code)
            .collect();
        assert!(
            preset_hash_rows.is_empty(),
            "regions now using OVERRIDE_SLOT_PRESET_HASH: {preset_hash_rows:?} — \
             verify each against RadioInterface.cpp's regions[] before accepting"
        );
        // The fixed-slot rows firmware does ship, so this test is checking
        // something and not just an empty filter.
        let fixed: Vec<_> = REGIONS
            .iter()
            .filter(|r| r.override_slot > 0)
            .map(|r| (r.code, r.override_slot))
            .collect();
        assert_eq!(fixed, vec![("EU_N_868", 1)]);
        for r in REGIONS {
            assert!(
                r.override_slot >= 0,
                "{}: unexpected negative override_slot {}",
                r.code,
                r.override_slot
            );
        }
    }
    /// Every row's frequency is the model's answer for its own region, bandwidth
    /// and firmware name. This is the test that keeps the table honest as
    /// firmware moves band edges or renames a preset: a row that drifts is a
    /// loud failure here instead of silence on someone's air.
    ///
    /// The tolerance is half a kHz: a row states its centre rounded the way the
    /// docs state theirs (869.442 MHz, not 869.441650), and 500 Hz at 900 MHz is
    /// 0.6 ppm — far inside what a LoRa demodulator tolerates.
    #[test]
    fn every_row_sits_where_the_model_puts_it() {
        for p in ALL {
            let (slot, n, mhz) = factory_channel(p.region, p.bw_khz, p.firmware_name);
            let derived = (mhz * 1e6) as i64;
            assert!(
                (derived - i64::from(p.freq_hz)).abs() <= 500,
                "{}: table says {} Hz, firmware's arithmetic says {derived} (slot {}/{})",
                p.id,
                p.freq_hz,
                slot + 1,
                n
            );
            // And the label's slot matches the same arithmetic, so a picker
            // cannot advertise a channel its own frequency is not on.
            let want = format!("slot {}/{}", slot + 1, n);
            assert!(
                p.label.contains(&want),
                "{}: label {:?} does not say {want}",
                p.id,
                p.label
            );
            // …and the two half-kHz tables — the number the model eats and the
            // words the note prints — are the same number.
            if let Some(label) = bw_khz_label(p.bw_khz) {
                assert_eq!(
                    label.parse::<f64>().unwrap(),
                    bw_khz_real(p.bw_khz),
                    "{}: bandwidth caveat contradicts the model",
                    p.id
                );
            }
        }
    }

    /// A preset is only offered where firmware allows it: EU_868's profile has
    /// no 500 kHz preset because the band is 250 kHz wide, and an operator who
    /// picked one would get a node that refuses the setting.
    #[test]
    fn no_row_sits_on_a_band_too_narrow_for_its_bandwidth() {
        for p in ALL {
            let b = band(p.region);
            let width = b.spacing_mhz + 2.0 * b.padding_mhz + bw_khz_real(p.bw_khz) / 1000.0;
            assert!(
                b.end_mhz - b.start_mhz >= width,
                "{}: {} kHz does not fit {} ({} MHz wide)",
                p.id,
                p.bw_khz,
                p.region,
                b.end_mhz - b.start_mhz
            );
        }
    }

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
            assert!(!p.firmware_name.is_empty());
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
            // Every row names a band the model knows, or the frequency of this
            // row is something nobody checked.
            let _ = band(p.region);
        }
    }

    /// The table is the general-preset family, in the regions the model covers:
    /// the ten presets of `PRESETS_STD`, the seven of `PRESETS_EU_868`, the two
    /// of `PRESETS_LITE` and the two of `PRESETS_NARROW`
    /// (`RadioInterface.cpp:42-57`). A missing one is a picker that cannot name
    /// an air a node can be configured onto — which is how this file used to
    /// look, listing six of ten.
    #[test]
    fn every_region_lists_every_preset_its_profile_allows() {
        let rows: Vec<(&str, &str)> = ALL.iter().map(|p| (p.region, p.firmware_name)).collect();
        let std10 = [
            "LongTurbo",
            "LongFast",
            "LongMod",
            "LongSlow",
            "ShortTurbo",
            "ShortFast",
            "ShortSlow",
            "MediumTurbo",
            "MediumFast",
            "MediumSlow",
        ];
        for region in ["US", "EU_433"] {
            for name in std10 {
                assert!(
                    rows.contains(&(region, name)),
                    "{region} lost its {name} row"
                );
            }
        }
        for name in [
            "LongFast",
            "LongMod",
            "LongSlow",
            "ShortFast",
            "ShortSlow",
            "MediumFast",
            "MediumSlow",
        ] {
            assert!(
                rows.contains(&("EU_868", name)),
                "EU_868 lost its {name} row"
            );
        }
        // The two bands that only carry their own two presets.
        for name in ["LiteFast", "LiteSlow"] {
            assert!(rows.contains(&("EU_866", name)), "EU_866 lost {name}");
        }
        for name in ["NarrowFast", "NarrowSlow"] {
            assert!(rows.contains(&("EU_N_868", name)), "EU_N_868 lost {name}");
        }
        // And the narrow band is the only 4/6 air, so nothing else may claim it.
        for p in ALL {
            if p.cr == 6 {
                assert_eq!(p.region, "EU_N_868", "{} is CR 6", p.id);
            }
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
    /// this one) go red — freezing those was fact 30's bug. `firmware_name` is
    /// on the row for the same reason it stays off the wire: it is how the
    /// frequency was derived, not something a slot carries.
    #[test]
    fn a_preset_serialises_with_no_derived_keys() {
        for p in presets() {
            let v = serde_json::to_value(p).expect("serialises");
            let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
            for banned in ["preamble", "sync_word", "ldro", "dwell_ms", "firmware_name"] {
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
        // And it says what the *rule* is, so a region this table does not print
        // is still derivable rather than a dead end.
        assert!(UNLISTED.contains("regions[]"), "{UNLISTED}");
        assert!(UNLISTED.contains("renamed"), "{UNLISTED}");
    }

    /// The menu and the rows are two views of one table, so they have to agree
    /// in both directions: every row names a region the menu offers (a preset in
    /// an unlisted region is a preset no picker can reach), and every menu entry
    /// counts its own rows and can name its factory preset (a menu entry with no
    /// rows is a region that selects an empty list).
    #[test]
    fn the_region_menu_and_the_rows_agree_both_ways() {
        let menu = regions();
        assert!(!menu.is_empty());
        for p in ALL {
            assert!(
                menu.iter().any(|r| r.code == p.region),
                "{} names region {}, which the menu does not offer",
                p.id,
                p.region
            );
        }
        for r in &menu {
            let rows: Vec<&Preset> = ALL.iter().filter(|p| p.region == r.code).collect();
            assert_eq!(
                r.count,
                rows.len(),
                "{}: count drifted from its rows",
                r.code
            );
            assert!(
                r.default_id.is_some(),
                "{}: firmware's default preset {:?} has no row here",
                r.code,
                r.default_preset
            );
        }
        // Exactly one region holds air this bench has received, and it is the one
        // this project has been repeating on since 2026-11-22.
        assert_eq!(
            menu.iter()
                .filter(|r| r.verified)
                .map(|r| r.code)
                .collect::<Vec<_>>(),
            vec!["US"]
        );
    }

    /// The menu's order is the rows' order, so a picker's first region and first
    /// preset are the same air — the measured one.
    #[test]
    fn the_region_menu_leads_with_the_rows_it_shows_first() {
        let menu = regions();
        assert_eq!(menu[0].code, ALL[0].region);
        assert_eq!(menu[0].default_id, Some("longfast-us"));
        assert_eq!(menu[0].default_preset, "LongFast");
    }
}
