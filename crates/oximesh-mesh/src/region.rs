// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! LoRa regions, modem presets and the frequency the radio is tuned to.
//!
//! Mirrors the region/preset half of `RadioInterface::applyModemConfig()` in
//! Nexus 2.8.301 (Meshtastic 2.8.2 base, `src/mesh/RadioInterface.cpp` and
//! `src/mesh/MeshRadio.h`): the region table with its profiles (preset list,
//! slot spacing and padding), the preset to bandwidth/SF/CR mapping, the
//! boot/apply-time clamp (`checkOrClampConfigLora(clamp = true)`), the
//! frequency slot choice (`resolveFrequencySlot()`) and the centre frequency.
//!
//! [`plan`] is the single entry point: it takes the stored LoRa config and the
//! primary channel's stored name and returns what C++ would hand the radio.
//!
//! Frequencies are computed in `f32` with the same operation order as C++, so
//! [`RadioPlan::frequency_mhz`] is bit-identical to the `float` C++ passes to
//! RadioLib's `setFrequency()`. See [`mhz_to_hz`] for the conversion to the Hz
//! value our SX126x driver takes.
//!
//! Hardware- and owner-dependent parts stay with the caller: the LORA_24
//! "chip cannot do 2.4 GHz, revert to UNSET" check in `initLoRa()`, the PA gain
//! table in `limitPower()`, and the licence check of `checkConfigRegion()`.

use oximesh_proto::meshtastic::Config_::LoRaConfig;
use oximesh_proto::meshtastic::Config_::LoRaConfig_::{ModemPreset, RegionCode};

// ---------------------------------------------------------------------------
// Region profiles (RadioInterface.cpp PRESETS_* and PROFILE_*)
// ---------------------------------------------------------------------------

const PRESETS_STD: &[ModemPreset] = &[
    ModemPreset::LongFast,
    ModemPreset::LongSlow,
    ModemPreset::MediumSlow,
    ModemPreset::MediumFast,
    ModemPreset::ShortSlow,
    ModemPreset::ShortFast,
    ModemPreset::LongModerate,
    ModemPreset::ShortTurbo,
    ModemPreset::LongTurbo,
    ModemPreset::MediumTurbo,
];

/// EU_868 has no Turbo presets: 500 kHz does not fit its 250 kHz band.
const PRESETS_EU_868: &[ModemPreset] = &[
    ModemPreset::LongFast,
    ModemPreset::LongSlow,
    ModemPreset::MediumSlow,
    ModemPreset::MediumFast,
    ModemPreset::ShortSlow,
    ModemPreset::ShortFast,
    ModemPreset::LongModerate,
];

const PRESETS_UNDEF: &[ModemPreset] = &[ModemPreset::LongFast];
const PRESETS_LITE: &[ModemPreset] = &[ModemPreset::LiteFast, ModemPreset::LiteSlow];
const PRESETS_NARROW: &[ModemPreset] = &[ModemPreset::NarrowFast, ModemPreset::NarrowSlow];
const PRESETS_TINY: &[ModemPreset] = &[ModemPreset::TinyFast, ModemPreset::TinySlow];

/// Preset list and channel plan shared by several regions (C++ `RegionProfile`).
///
/// The C++ text/position/telemetry throttles are marked "future expansion"
/// and read nowhere, so they are not carried here.
#[derive(Debug, PartialEq)]
pub struct RegionProfile {
    /// Presets this profile allows, in C++ order.
    pub presets: &'static [ModemPreset],
    /// Gap between slots and before the first slot, in MHz.
    pub spacing_mhz: f32,
    /// Guard band on each side of every slot, in MHz.
    pub padding_mhz: f32,
    /// Whether audio is permitted (EU_868 forbids it by regulation).
    pub audio_permitted: bool,
    /// Ham profiles: only for licensed operators.
    pub licensed_only: bool,
}

/// `PROFILE_STD`.
pub const PROFILE_STD: RegionProfile = profile(PRESETS_STD, 0.0, 0.0, true, false);
/// `PROFILE_EU868`.
pub const PROFILE_EU868: RegionProfile = profile(PRESETS_EU_868, 0.0, 0.0, false, false);
/// `PROFILE_UNDEF`, used only by the UNSET entry.
pub const PROFILE_UNDEF: RegionProfile = profile(PRESETS_UNDEF, 0.0, 0.0, true, false);
/// `PROFILE_LITE`: EU 866 MHz, four 125 kHz channels 600 kHz apart.
pub const PROFILE_LITE: RegionProfile = profile(PRESETS_LITE, 0.4, 0.0375, false, false);
/// `PROFILE_NARROW`: EU 868 MHz narrow, three 62.5 kHz channels.
pub const PROFILE_NARROW: RegionProfile = profile(PRESETS_NARROW, 0.0, 0.0104, true, false);
/// `PROFILE_HAM_20KHZ`: 15.6 kHz LoRa padded to a 20 kHz ham channel.
pub const PROFILE_HAM_20KHZ: RegionProfile = profile(PRESETS_TINY, 0.0, 0.0022, false, true);
/// `PROFILE_HAM_100KHZ`: 62.5 kHz LoRa padded to a 100 kHz ham channel.
pub const PROFILE_HAM_100KHZ: RegionProfile = profile(PRESETS_NARROW, 0.0, 0.01875, false, true);

const fn profile(
    presets: &'static [ModemPreset],
    spacing_mhz: f32,
    padding_mhz: f32,
    audio_permitted: bool,
    licensed_only: bool,
) -> RegionProfile {
    RegionProfile {
        presets,
        spacing_mhz,
        padding_mhz,
        audio_permitted,
        licensed_only,
    }
}

// ---------------------------------------------------------------------------
// Region table (RadioInterface.cpp regions[])
// ---------------------------------------------------------------------------

/// How a region picks its slot when `channel_num` does not pin one
/// (C++ `RegionInfo::overrideSlot` and its magic values in MeshRadio.h).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverrideSlot {
    /// `0`: hash of the primary channel name (every non-ham region).
    ChannelNameHash,
    /// `-1`: hash of the preset name. No region uses it in 2.8.301.
    PresetNameHash,
    /// `> 0`: this 1-based slot, if the band has that many.
    Slot(u16),
}

/// One entry of the C++ region table (`RegionInfo`).
#[derive(Debug, PartialEq)]
pub struct RegionInfo {
    /// Protobuf region code.
    pub code: RegionCode,
    /// C++ name (`#name` in `RDEF`), as shown in logs and errors.
    pub name: &'static str,
    /// Lower band edge in MHz.
    pub freq_start_mhz: f32,
    /// Upper band edge in MHz.
    pub freq_end_mhz: f32,
    /// Duty cycle limit in percent (EU_866 depends on role, see
    /// `getEffectiveDutyCycle()`; this is the table value).
    pub duty_cycle_percent: f32,
    /// Regulatory TX power ceiling in dBm.
    pub power_limit_dbm: u8,
    /// C++ `freqSwitching`; only MY_919 sets it and nothing reads it yet.
    pub freq_switching: bool,
    /// 2.4 GHz band: presets use the SX128x bandwidths.
    pub wide_lora: bool,
    /// Preset list and slot plan.
    pub profile: &'static RegionProfile,
    /// Preset an unsupported one is clamped to.
    pub default_preset: ModemPreset,
    /// Slot rule when `channel_num` is 0.
    pub override_slot: OverrideSlot,
}

impl RegionInfo {
    /// Mirrors `RegionInfo::supportsPreset()`.
    ///
    /// UNSET accepts any preset some real region offers: C++ keeps the
    /// user's preset while the radio is held silent instead of clamping it.
    pub fn supports_preset(&self, preset: ModemPreset) -> bool {
        if self.profile.presets.contains(&preset) {
            return true;
        }
        self.code == RegionCode::Unset && is_known_modem_preset(preset)
    }

    /// `freqEnd - freqStart`, in MHz.
    fn span_mhz(&self) -> f32 {
        self.freq_end_mhz - self.freq_start_mhz
    }

    /// Width of one slot in MHz: `spacing + padding * 2 + bw / 1000`, in the
    /// C++ evaluation order (`freqSlotWidth` in `applyModemConfig()`).
    fn slot_width_mhz(&self, bandwidth_khz: f32) -> f32 {
        self.profile.spacing_mhz + (self.profile.padding_mhz * 2.0) + (bandwidth_khz / 1000.0)
    }

    /// `round((freqEnd - freqStart + spacing) / freqSlotWidth)`.
    fn slot_count_for(&self, bandwidth_khz: f32) -> u32 {
        round_f32((self.span_mhz() + self.profile.spacing_mhz) / self.slot_width_mhz(bandwidth_khz))
    }

    /// Centre of the zero-based `slot`, as `applyModemConfig()` computes it:
    /// band edge, half a bandwidth, the padding, then whole slots.
    fn slot_centre_mhz(&self, bandwidth_khz: f32, slot: u32) -> f32 {
        self.freq_start_mhz
            + (bandwidth_khz / 2000.0)
            + self.profile.padding_mhz
            + (slot as f32 * self.slot_width_mhz(bandwidth_khz))
    }
}

#[allow(clippy::too_many_arguments)] // mirrors the C++ RDEF() macro column by column
const fn rdef(
    code: RegionCode,
    name: &'static str,
    freq_start_mhz: f32,
    freq_end_mhz: f32,
    duty_cycle_percent: f32,
    power_limit_dbm: u8,
    freq_switching: bool,
    wide_lora: bool,
    profile: &'static RegionProfile,
    default_preset: ModemPreset,
    override_slot: OverrideSlot,
) -> RegionInfo {
    RegionInfo {
        code,
        name,
        freq_start_mhz,
        freq_end_mhz,
        duty_cycle_percent,
        power_limit_dbm,
        freq_switching,
        wide_lora,
        profile,
        default_preset,
        override_slot,
    }
}

use OverrideSlot::{ChannelNameHash as HASH, Slot};

/// The C++ region table, in C++ order. UNSET must stay last: lookups fall
/// back to it, exactly like `getRegion()`.
///
/// The regulatory sources for each row are cited in RadioInterface.cpp.
/// UA_868, EU_874 and EU_917 exist in the protobuf but not in this table, so
/// they resolve to UNSET like any other unknown code.
#[rustfmt::skip]
pub static REGIONS: [RegionInfo; 35] = [
    rdef(RegionCode::Us,        "US",         902.0,   928.0,   100.0, 30, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Eu433,     "EU_433",     433.0,   434.0,   10.0,  10, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Eu868,     "EU_868",     869.4,   869.65,  10.0,  27, false, false, &PROFILE_EU868,      ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Eu866,     "EU_866",     865.6,   867.6,   2.5,   27, false, false, &PROFILE_LITE,       ModemPreset::LiteFast,   HASH),
    rdef(RegionCode::EuN868,    "EU_N_868",   869.4,   869.65,  10.0,  27, false, false, &PROFILE_NARROW,     ModemPreset::NarrowSlow, Slot(1)),
    rdef(RegionCode::Cn,        "CN",         470.0,   510.0,   100.0, 19, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Jp,        "JP",         920.5,   923.5,   100.0, 13, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Anz,       "ANZ",        915.0,   928.0,   100.0, 30, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Anz433,    "ANZ_433",    433.05,  434.79,  100.0, 14, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Ru,        "RU",         868.7,   869.2,   100.0, 20, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Kr,        "KR",         920.0,   923.0,   100.0, 23, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Tw,        "TW",         920.0,   925.0,   100.0, 27, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::In,        "IN",         865.0,   867.0,   100.0, 30, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Nz865,     "NZ_865",     864.0,   868.0,   100.0, 36, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Th,        "TH",         920.0,   925.0,   10.0,  27, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Ua433,     "UA_433",     433.0,   434.7,   10.0,  10, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::My433,     "MY_433",     433.0,   435.0,   100.0, 20, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::My919,     "MY_919",     919.0,   924.0,   100.0, 27, true,  false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Sg923,     "SG_923",     917.0,   925.0,   100.0, 20, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Ph433,     "PH_433",     433.0,   434.7,   100.0, 10, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Ph868,     "PH_868",     868.0,   869.4,   100.0, 14, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Ph915,     "PH_915",     915.0,   918.0,   100.0, 24, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Kz433,     "KZ_433",     433.075, 434.775, 100.0, 10, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Kz863,     "KZ_863",     863.0,   868.0,   100.0, 30, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Np865,     "NP_865",     865.0,   868.0,   100.0, 30, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Br902,     "BR_902",     902.0,   907.5,   100.0, 30, false, false, &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Itu12M,    "ITU1_2M",    144.0,   146.0,   100.0, 30, false, false, &PROFILE_HAM_20KHZ,  ModemPreset::TinyFast,   Slot(26)),
    rdef(RegionCode::Itu22M,    "ITU2_2M",    144.0,   148.0,   100.0, 30, false, false, &PROFILE_HAM_20KHZ,  ModemPreset::TinyFast,   Slot(51)),
    rdef(RegionCode::Itu32M,    "ITU3_2M",    144.0,   148.0,   100.0, 30, false, false, &PROFILE_HAM_20KHZ,  ModemPreset::TinyFast,   Slot(33)),
    rdef(RegionCode::Itu2125Cm, "ITU2_125CM", 220.0,   225.0,   100.0, 30, false, false, &PROFILE_HAM_100KHZ, ModemPreset::NarrowSlow, Slot(37)),
    rdef(RegionCode::Itu170Cm,  "ITU1_70CM",  430.0,   440.0,   100.0, 30, false, false, &PROFILE_HAM_100KHZ, ModemPreset::NarrowSlow, Slot(37)),
    rdef(RegionCode::Itu270Cm,  "ITU2_70CM",  420.0,   450.0,   100.0, 30, false, false, &PROFILE_HAM_100KHZ, ModemPreset::NarrowSlow, Slot(137)),
    rdef(RegionCode::Itu370Cm,  "ITU3_70CM",  430.0,   450.0,   100.0, 30, false, false, &PROFILE_HAM_100KHZ, ModemPreset::NarrowSlow, Slot(37)),
    rdef(RegionCode::Lora24,    "LORA_24",    2400.0,  2483.5,  100.0, 10, false, true,  &PROFILE_STD,        ModemPreset::LongFast,   HASH),
    rdef(RegionCode::Unset,     "UNSET",      902.0,   928.0,   100.0, 30, false, false, &PROFILE_UNDEF,      ModemPreset::LongFast,   HASH),
];

/// Mirrors `getRegion()`: the table entry for `code`, or UNSET's entry for an
/// unknown code.
pub fn region_info(code: RegionCode) -> &'static RegionInfo {
    REGIONS
        .iter()
        .find(|region| region.code == code)
        .unwrap_or(&REGIONS[REGIONS.len() - 1])
}

/// Mirrors `isKnownModemPreset()`: the preset appears in some region's list.
pub fn is_known_modem_preset(preset: ModemPreset) -> bool {
    REGIONS
        .iter()
        .any(|region| region.profile.presets.contains(&preset))
}

/// The EU 868 MHz trio whose preset lists are mutually exclusive.
const SWAPPABLE_EU_REGIONS: [RegionCode; 3] =
    [RegionCode::Eu868, RegionCode::Eu866, RegionCode::EuN868];

/// Mirrors `RadioInterface::regionSwapForPreset()`.
///
/// From one of EU_868/EU_866/EU_N_868, a preset only a sibling offers means
/// "switch to that sibling" (for example NarrowSlow from EU_868 selects
/// EU_N_868). Returns `None` outside the trio or when no sibling has it.
pub fn region_swap_for_preset(
    current: RegionCode,
    preset: ModemPreset,
) -> Option<&'static RegionInfo> {
    if !SWAPPABLE_EU_REGIONS.contains(&current) {
        return None;
    }
    SWAPPABLE_EU_REGIONS
        .iter()
        .filter(|&&code| code != current)
        .map(|&code| region_info(code))
        .find(|sibling| sibling.supports_preset(preset))
}

// ---------------------------------------------------------------------------
// Presets and bandwidth codes (MeshRadio.h)
// ---------------------------------------------------------------------------

/// LoRa modulation of a preset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModemParams {
    /// Bandwidth in kHz, the exact C++ `float`.
    pub bandwidth_khz: f32,
    /// Spreading factor 5..=12.
    pub spreading_factor: u8,
    /// Coding rate denominator: 5 means 4/5.
    pub coding_rate: u8,
}

/// Mirrors `modemPresetToParams()`.
///
/// `wide_lora` (the 2.4 GHz region) swaps in the SX128x bandwidths for the
/// standard presets. Unknown presets, VeryLongSlow included, get LongFast's
/// parameters like the C++ `default:` branch.
pub fn modem_preset_params(preset: ModemPreset, wide_lora: bool) -> ModemParams {
    let wide = |normal: f32, wide: f32| if wide_lora { wide } else { normal };
    let (bandwidth_khz, coding_rate, spreading_factor) = match preset {
        ModemPreset::ShortTurbo => (wide(500.0, 1625.0), 5, 7),
        ModemPreset::ShortFast => (wide(250.0, 812.5), 5, 7),
        ModemPreset::ShortSlow => (wide(250.0, 812.5), 5, 8),
        ModemPreset::MediumFast => (wide(250.0, 812.5), 5, 9),
        ModemPreset::MediumSlow => (wide(250.0, 812.5), 5, 10),
        ModemPreset::MediumTurbo => (wide(500.0, 1625.0), 5, 9),
        ModemPreset::LongTurbo => (wide(500.0, 1625.0), 8, 11),
        ModemPreset::LongModerate => (wide(125.0, 406.25), 8, 11),
        ModemPreset::LongSlow => (wide(125.0, 406.25), 8, 12),
        ModemPreset::LiteFast => (125.0, 5, 9),
        ModemPreset::LiteSlow => (125.0, 5, 10),
        ModemPreset::NarrowFast => (62.5, 6, 7),
        ModemPreset::NarrowSlow => (62.5, 6, 8),
        ModemPreset::TinyFast => (15.6, 5, 7),
        ModemPreset::TinySlow => (15.6, 6, 8),
        _ => (wide(250.0, 812.5), 5, 11),
    };
    ModemParams {
        bandwidth_khz,
        spreading_factor,
        coding_rate,
    }
}

/// Mirrors `DisplayFormatters::getModemPresetDisplayName(preset, false,
/// use_preset)`: the long name, which is also the default channel's name and
/// therefore what its frequency slot is hashed from.
pub fn modem_preset_name(preset: ModemPreset, use_preset: bool) -> &'static str {
    if !use_preset {
        return "Custom";
    }
    match preset {
        ModemPreset::ShortTurbo => "ShortTurbo",
        ModemPreset::ShortSlow => "ShortSlow",
        ModemPreset::ShortFast => "ShortFast",
        ModemPreset::MediumSlow => "MediumSlow",
        ModemPreset::MediumFast => "MediumFast",
        ModemPreset::MediumTurbo => "MediumTurbo",
        ModemPreset::LongSlow => "LongSlow",
        ModemPreset::LongFast => "LongFast",
        ModemPreset::LongTurbo => "LongTurbo",
        ModemPreset::LongModerate => "LongMod",
        ModemPreset::LiteFast => "LiteFast",
        ModemPreset::LiteSlow => "LiteSlow",
        ModemPreset::NarrowFast => "NarrowFast",
        ModemPreset::NarrowSlow => "NarrowSlow",
        ModemPreset::TinyFast => "TinyFast",
        ModemPreset::TinySlow => "TinySlow",
        _ => "Invalid",
    }
}

/// Mirrors `Channels::getName()` for the primary channel: an empty stored name
/// is the default channel, named after the preset (or "Custom").
pub fn primary_channel_name<'a>(stored_name: &'a str, lora: &LoRaConfig) -> &'a str {
    if stored_name.is_empty() {
        modem_preset_name(lora.modem_preset, lora.use_preset)
    } else {
        stored_name
    }
}

/// Mirrors `bwCodeToKHz()`: the config's `bandwidth` field to kHz. The
/// non-integer LoRa bandwidths have short codes (31 means 31.25 kHz); any
/// other code is taken as kHz.
pub fn bw_code_to_khz(code: u16) -> f32 {
    match code {
        8 => 7.8,
        10 => 10.4,
        16 => 15.6,
        21 => 20.8,
        31 => 31.25,
        42 => 41.7,
        62 => 62.5,
        200 => 203.125,
        400 => 406.25,
        800 => 812.5,
        1600 => 1625.0,
        other => other as f32,
    }
}

/// Mirrors `bwKHzToCode()`, the inverse of [`bw_code_to_khz`].
pub fn bw_khz_to_code(khz: f32) -> u16 {
    const CODES: [(f32, f32, u16); 11] = [
        (7.7, 7.9, 8),
        (10.3, 10.5, 10),
        (15.5, 15.7, 16),
        (20.7, 20.9, 21),
        (31.24, 31.26, 31),
        (41.6, 41.8, 42),
        (62.49, 62.51, 62),
        (203.12, 203.13, 200),
        (406.24, 406.26, 400),
        (812.49, 812.51, 800),
        (1624.99, 1625.01, 1600),
    ];
    for (low, high, code) in CODES {
        if khz > low && khz < high {
            return code;
        }
    }
    (khz + 0.5) as u16
}

/// C++ `LORA_BW_DEFAULT_KHZ` (LongFast).
const LORA_BW_DEFAULT_KHZ: f32 = 250.0;
/// C++ `LORA_SF_DEFAULT` (LongFast).
const LORA_SF_DEFAULT: u8 = 11;
/// C++ `LORA_CR_DEFAULT` (LongFast).
const LORA_CR_DEFAULT: u8 = 5;

/// Mirrors `clampBandwidthKHz()`: a non-positive bandwidth means LongFast's.
pub fn clamp_bandwidth_khz(khz: f32) -> f32 {
    if khz <= 0.0 {
        LORA_BW_DEFAULT_KHZ
    } else {
        khz
    }
}

/// Mirrors `clampBandwidthCode()`. Admin-time only (`AdminModule` set_config
/// for custom settings); [`plan`] does not call it, as `applyModemConfig()`
/// does not.
pub fn clamp_bandwidth_code(code: u16) -> u16 {
    if code == 0 {
        bw_khz_to_code(LORA_BW_DEFAULT_KHZ)
    } else {
        code
    }
}

/// Mirrors `clampSpreadFactor()` without its RF95 branch (OxiMesh has no
/// SX127x support). Admin-time only, like [`clamp_bandwidth_code`].
pub fn clamp_spread_factor(sf: u32) -> u8 {
    if (5..=12).contains(&sf) {
        sf as u8
    } else {
        LORA_SF_DEFAULT
    }
}

/// Mirrors `clampCodingRate()`. Admin-time only, like [`clamp_bandwidth_code`].
pub fn clamp_coding_rate(cr: u8) -> u8 {
    if (4..=8).contains(&cr) {
        cr
    } else {
        LORA_CR_DEFAULT
    }
}

// ---------------------------------------------------------------------------
// Clamp and frequency slot (checkOrClampConfigLora, frequencySlotCount,
// resolveFrequencySlot)
// ---------------------------------------------------------------------------

/// Mirrors `RadioInterface::clampConfigLora()` without its logs and client
/// notifications. C++ runs it on every apply whose config fails validation
/// (and at boot via `NodeDB::clampLoadedLoraConfig()`), writing the result
/// back to `config.lora`; every fix below only fires on the failure it
/// repairs, so running it unconditionally is equivalent.
///
/// - a preset the region does not offer swaps region inside the EU 868 trio,
///   otherwise falls back to the region's default preset;
/// - a bandwidth wider than the band becomes the default preset's bandwidth
///   code (this only matters with `use_preset == false`);
/// - a `channel_num` beyond the band's slot count is cleared to 0.
pub fn clamp_config_lora(lora: &mut LoRaConfig) {
    let mut region = region_info(lora.region);
    let check_bw_khz = if lora.use_preset {
        if !region.supports_preset(lora.modem_preset) {
            match region_swap_for_preset(lora.region, lora.modem_preset) {
                Some(sibling) => {
                    lora.region = sibling.code;
                    region = sibling;
                }
                None => lora.modem_preset = region.default_preset,
            }
        }
        modem_preset_params(lora.modem_preset, region.wide_lora).bandwidth_khz
    } else {
        clamp_bandwidth_khz(bw_code_to_khz(lora.bandwidth))
    };

    if region.span_mhz() < region.slot_width_mhz(check_bw_khz) {
        lora.bandwidth = bw_khz_to_code(default_bandwidth_khz(region));
    }

    if lora.override_frequency == 0.0 && u32::from(lora.channel_num) > frequency_slot_count(lora) {
        lora.channel_num = 0;
    }
}

fn default_bandwidth_khz(region: &RegionInfo) -> f32 {
    modem_preset_params(region.default_preset, region.wide_lora).bandwidth_khz
}

/// Mirrors `RadioInterface::frequencySlotCount()`: how many slots the band
/// holds at this config's bandwidth. UNSET (and unknown codes) has none.
pub fn frequency_slot_count(lora: &LoRaConfig) -> u32 {
    let region = region_info(lora.region);
    if region.code == RegionCode::Unset {
        return 0;
    }
    let mut bw_khz = if lora.use_preset {
        modem_preset_params(lora.modem_preset, region.wide_lora).bandwidth_khz
    } else {
        clamp_bandwidth_khz(bw_code_to_khz(lora.bandwidth))
    };
    // A custom bandwidth wider than the band runs at the default preset's,
    // as the clamp rewrites it.
    if !lora.use_preset && region.span_mhz() < region.slot_width_mhz(bw_khz) {
        bw_khz = bw_code_to_khz(bw_khz_to_code(default_bandwidth_khz(region)));
    }
    region.slot_count_for(bw_khz)
}

/// djb2, the string hash C++ (`hash()` in RadioInterface.cpp) uses to spread
/// channel names over the frequency slots.
pub fn slot_name_hash(name: &str) -> u32 {
    name.bytes().fold(5381u32, |hash, byte| {
        (hash << 5).wrapping_add(hash).wrapping_add(u32::from(byte))
    })
}

/// Mirrors `RadioInterface::resolveFrequencySlot()`: the 1-based slot.
///
/// In order: an explicit `channel_num` that fits the band, the region's
/// fixed slot (ham bands, EU_N_868), else the name hash. `channel_name` is
/// the primary channel's name; an empty one means the preset name.
pub fn resolve_frequency_slot(lora: &LoRaConfig, channel_name: &str) -> u32 {
    let region = region_info(lora.region);
    let slots = frequency_slot_count(lora);
    let channel_num = u32::from(lora.channel_num);
    if channel_num > 0 && channel_num <= slots {
        return channel_num;
    }
    if let OverrideSlot::Slot(slot) = region.override_slot {
        if u32::from(slot) <= slots {
            return u32::from(slot);
        }
    }
    // UNSET has no slots, and C++ guards the `% 0` here.
    if slots == 0 {
        return 1;
    }
    let preset_name = modem_preset_name(lora.modem_preset, lora.use_preset);
    let hashed = match region.override_slot {
        OverrideSlot::PresetNameHash => preset_name,
        _ if channel_name.is_empty() => preset_name,
        _ => channel_name,
    };
    slot_name_hash(hashed) % slots + 1
}

/// C++ `LoraSlotSnapshot::fingerprint()`: 12 bits that stand for the LoRa
/// settings in force, stored with each node heard on them. `channel_name` is
/// the primary channel's, or the preset's when that is empty.
pub fn slot_fingerprint(lora: &LoRaConfig, channel_name: &str) -> u16 {
    // Only the modem fields in use: editing a dormant one moves nothing.
    let (preset, bandwidth, sf, cr) = if lora.use_preset {
        (lora.modem_preset.0 as u8, 0, 0, 0)
    } else {
        let bandwidth = lora.bandwidth;
        (0, bandwidth, lora.spread_factor as u8, lora.coding_rate)
    };
    let [bw_low, bw_high] = bandwidth.to_le_bytes();
    let [slot_low, slot_high] = lora.channel_num.to_le_bytes();
    let scalars = [
        lora.region.0 as u8,
        u8::from(lora.use_preset),
        preset,
        cr,
        bw_low,
        bw_high,
        sf,
        slot_low,
        slot_high,
    ];
    let name = channel_name.as_bytes();
    let frequency = lora.override_frequency.to_le_bytes();
    let mut hash = 2_166_136_261u32;
    for part in [&scalars[..], &frequency, &name[..name.len().min(15)]] {
        for &byte in part {
            hash = (hash ^ u32::from(byte)).wrapping_mul(16_777_619);
        }
    }
    ((hash ^ (hash >> 16)) & 0xFFF) as u16
}

// ---------------------------------------------------------------------------
// The radio plan (applyModemConfig)
// ---------------------------------------------------------------------------

/// What C++ `applyModemConfig()` tunes the radio to for a given config.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadioPlan {
    /// Effective region after the clamp (the EU trio may have swapped).
    pub region: &'static RegionInfo,
    /// The configured region code is UNSET. C++ then refuses every send
    /// ("send - lora tx disabled: Region unset", `RadioLibInterface::send()`)
    /// and drops every received packet ("lora rx disabled: Region unset",
    /// `RadioLibInterface::handleReceiveInterrupt()`). The radio is still
    /// configured with the UNSET row (US band).
    ///
    /// C++ compares the raw code, so an unknown code (e.g. UA_868) uses the
    /// UNSET row but is *not* gated; see [`RadioPlan::region_recognized`].
    pub region_unset: bool,
    /// The configured code has its own table row (C++ `checkConfigRegion()`
    /// rejects others at admin time, but a stored one is applied as UNSET's).
    pub region_recognized: bool,
    /// Effective `use_preset`.
    pub use_preset: bool,
    /// Effective preset after the clamp (meaningless when `use_preset` is
    /// false).
    pub modem_preset: ModemPreset,
    /// 1-based slot, `None` when `override_frequency` pins the frequency.
    pub frequency_slot: Option<u32>,
    /// Slots in the band at this bandwidth (0 for UNSET).
    pub frequency_slot_count: u32,
    /// Centre frequency in MHz including `frequency_offset`: bit-identical
    /// to the `float` C++ passes to RadioLib.
    pub frequency_mhz: f32,
    /// [`RadioPlan::frequency_mhz`] in Hz, see [`mhz_to_hz`].
    pub frequency_hz: u32,
    /// Bandwidth in kHz as C++ computes with it (custom codes are used as
    /// is, e.g. 7.0 for code 7).
    pub bandwidth_khz: f32,
    /// Bandwidth for the SX126x driver, see [`sx126x_bandwidth_hz`].
    pub bandwidth_hz: u32,
    /// Spreading factor. With `use_preset == false` this is the stored value
    /// unchecked, like C++ (RadioLib rejects an invalid one).
    pub spreading_factor: u8,
    /// Coding rate denominator (5 = 4/5). Unchecked without a preset, as above.
    pub coding_rate: u8,
    /// Regional TX power ceiling in dBm.
    pub power_limit_dbm: i8,
}

impl RadioPlan {
    /// C++ only transmits and receives with a region chosen.
    pub fn tx_allowed(&self) -> bool {
        !self.region_unset
    }

    /// Mirrors the TX power step of `applyModemConfig()`: 0 or (unlicensed)
    /// above the region limit means the limit; a limit of 0 means 17 dBm.
    /// The board's PA gain table (`limitPower()`) is applied afterwards by
    /// the caller.
    pub fn tx_power_dbm(&self, configured_dbm: i8, is_licensed: bool) -> i8 {
        let mut power = configured_dbm;
        if power == 0 || (power > self.power_limit_dbm && !is_licensed) {
            power = self.power_limit_dbm;
        }
        if power == 0 {
            power = 17;
        }
        power
    }
}

/// The TX power limit of a wide channel in dBm, where it is below the
/// region's (OxiMesh; C++ knows only the region's). EU_866's 500 mW are for
/// channels up to 200 kHz; a wider one there, and the 1000 kHz of the Maxi
/// presets anywhere from 863 to 868 MHz, may use 25 mW (Decision (EU)
/// 2025/105; in Spain CNAF 2026, UN-111).
pub fn wide_channel_limit_dbm(region: RegionCode, mhz: f32, bandwidth_khz: f32) -> Option<i8> {
    let wide = (region == RegionCode::Eu866 && bandwidth_khz > 200.0)
        || ((863.0..868.0).contains(&mhz) && bandwidth_khz > 500.0);
    wide.then_some(14)
}

/// The TX power limit of `lora` in dBm: the region's, less on a wide channel
/// ([`wide_channel_limit_dbm`]).
pub fn power_limit_dbm(lora: &LoRaConfig) -> i8 {
    let limit = region_info(lora.region).power_limit_dbm as i8;
    if lora.use_preset {
        return limit;
    }
    let bandwidth_khz = bw_code_to_khz(lora.bandwidth);
    match wide_channel_limit_dbm(lora.region, lora.override_frequency, bandwidth_khz) {
        Some(wide) => limit.min(wide),
        None => limit,
    }
}

/// Mirrors `RadioInterface::applyModemConfig()` for the radio parameters.
///
/// `stored_channel_name` is the primary channel's stored name; empty means
/// the default channel, named after the preset as `Channels::getName()` does.
pub fn plan(lora: &LoRaConfig, stored_channel_name: &str) -> RadioPlan {
    let mut lora = lora.clone();
    clamp_config_lora(&mut lora);
    let region = region_info(lora.region);

    let (bandwidth_khz, spreading_factor, coding_rate) = if lora.use_preset {
        let params = modem_preset_params(lora.modem_preset, region.wide_lora);
        let cr = preset_coding_rate(params.coding_rate, lora.coding_rate);
        (params.bandwidth_khz, params.spreading_factor, cr)
    } else {
        // `sf` is a uint8_t in C++, so the u32 field truncates the same way.
        let bw = clamp_bandwidth_khz(bw_code_to_khz(lora.bandwidth));
        (bw, lora.spread_factor as u8, lora.coding_rate)
    };

    let channel_name = primary_channel_name(stored_channel_name, &lora);
    let (base_mhz, frequency_slot) = if lora.override_frequency != 0.0 {
        (lora.override_frequency, None)
    } else {
        let slot = resolve_frequency_slot(&lora, channel_name);
        (region.slot_centre_mhz(bandwidth_khz, slot - 1), Some(slot))
    };
    let frequency_mhz = base_mhz + lora.frequency_offset;

    RadioPlan {
        region,
        region_unset: lora.region == RegionCode::Unset,
        region_recognized: region.code == lora.region,
        use_preset: lora.use_preset,
        modem_preset: lora.modem_preset,
        frequency_slot,
        frequency_slot_count: frequency_slot_count(&lora),
        frequency_mhz,
        frequency_hz: mhz_to_hz(frequency_mhz),
        bandwidth_khz,
        bandwidth_hz: sx126x_bandwidth_hz(bandwidth_khz)
            .unwrap_or_else(|| mhz_to_hz(bandwidth_khz / 1000.0)),
        spreading_factor,
        coding_rate,
        power_limit_dbm: power_limit_dbm(&lora),
    }
}

/// With a preset, a stored custom coding rate 5..=8 is used only when it is
/// more robust than the preset's (`applyModemConfig()`).
fn preset_coding_rate(preset_cr: u8, configured_cr: u8) -> u8 {
    if (5..=8).contains(&configured_cr) && configured_cr > preset_cr {
        configured_cr
    } else {
        preset_cr
    }
}

// ---------------------------------------------------------------------------
// Hz conversion for the driver
// ---------------------------------------------------------------------------

/// MHz (`f32`, as C++ holds it) to the nearest whole Hz.
///
/// The `f32` is widened to `f64` (exact) and multiplied by 10^6 (exact: 24 +
/// 20 mantissa bits fit in 53), then rounded half up. RadioLib programs
/// `trunc(f * 2^25 / 32)` PLL steps; our SX126x driver rounds `Hz * 2^25 /
/// 32 MHz`. A step is 0.95 Hz, so the register can differ from C++'s by at
/// most one step (sub-Hz) and is identical for the values in the tests.
/// Negative or NaN input gives 0.
pub fn mhz_to_hz(mhz: f32) -> u32 {
    (f64::from(mhz) * 1_000_000.0 + 0.5) as u32
}

/// The bandwidth RadioLib's `SX126x::setBandwidth()` actually programs, in the
/// Hz our driver expects, or `None` where RadioLib returns
/// `RADIOLIB_ERR_INVALID_BANDWIDTH`.
///
/// RadioLib buckets by `uint8_t(bw / 2 + 0.01)`, so C++ also accepts codes
/// such as 7, 15 or 62 and runs them at 7.8, 15.6 or 62.5 kHz.
pub fn sx126x_bandwidth_hz(bandwidth_khz: f32) -> Option<u32> {
    if !(0.0..=510.0).contains(&bandwidth_khz) {
        return None;
    }
    match (bandwidth_khz / 2.0 + 0.01) as u8 {
        3 => Some(7_810),
        5 => Some(10_420),
        7 => Some(15_630),
        10 => Some(20_830),
        15 => Some(31_250),
        20 => Some(41_670),
        31 => Some(62_500),
        62 => Some(125_000),
        125 => Some(250_000),
        250 => Some(500_000),
        _ => None,
    }
}

/// C++ `round()` (half away from zero) on a non-negative `f32`, then the
/// implicit conversion to `uint32_t`. `core` has no `f32::round`.
fn round_f32(value: f32) -> u32 {
    if value.is_nan() || value <= 0.0 {
        return 0;
    }
    let whole = value as u32;
    // Exact for values below 2^24, far above any slot count.
    if value - whole as f32 >= 0.5 {
        whole + 1
    } else {
        whole
    }
}

#[cfg(test)]
mod tests {
    //! Expected values are derived by hand from RadioInterface.cpp and
    //! checked against an independent float32 re-implementation of
    //! `applyModemConfig()` (Python, each operation rounded to binary32).
    //! Famous values are the well-known Meshtastic default frequencies.

    use super::*;

    fn lora(region: RegionCode, preset: ModemPreset) -> LoRaConfig {
        LoRaConfig {
            region,
            modem_preset: preset,
            use_preset: true,
            ..LoRaConfig::default()
        }
    }

    /// Values from C++ `LoraSlotSnapshot::fingerprint()` built on the host.
    #[test]
    fn the_slot_fingerprint_is_cpps() {
        let preset = lora(RegionCode::Eu868, ModemPreset::LongFast);
        assert_eq!(slot_fingerprint(&preset, "LongFast"), 376);
        // A dormant modem field changes nothing.
        let mut dormant = preset.clone();
        dormant.spread_factor = 12;
        assert_eq!(slot_fingerprint(&dormant, "LongFast"), 376);
        let mut own = custom(RegionCode::Eu868, 250, 9, 5);
        own.override_frequency = 869.525;
        own.channel_num = 300;
        assert_eq!(slot_fingerprint(&own, "Custom"), 3966);
    }

    fn custom(region: RegionCode, bandwidth: u16, sf: u32, cr: u8) -> LoRaConfig {
        LoRaConfig {
            region,
            use_preset: false,
            bandwidth,
            spread_factor: sf,
            coding_rate: cr,
            ..LoRaConfig::default()
        }
    }

    #[test]
    fn us_longfast_default_channel_is_906_875() {
        // hash("LongFast") = 130429955; 130429955 % 104 = 19 -> slot 20.
        // 902 + 0.125 + 19 * 0.25 = 906.875 MHz.
        let plan = plan(&lora(RegionCode::Us, ModemPreset::LongFast), "");
        assert_eq!(slot_name_hash("LongFast"), 130_429_955);
        assert_eq!(plan.frequency_slot_count, 104);
        assert_eq!(plan.frequency_slot, Some(20));
        assert_eq!(plan.frequency_mhz, 906.875);
        assert_eq!(plan.frequency_hz, 906_875_000);
        assert_eq!(plan.bandwidth_hz, 250_000);
        assert_eq!(plan.spreading_factor, 11);
        assert_eq!(plan.coding_rate, 5);
        assert_eq!(plan.power_limit_dbm, 30);
        assert!(plan.tx_allowed());
    }

    #[test]
    fn eu868_longfast_is_869_525() {
        // One 250 kHz slot in 869.4..869.65: 869.4 + 0.125. 869.4f is
        // 869.4000244 in binary32, so the float is 869.5250244 MHz.
        let plan = plan(&lora(RegionCode::Eu868, ModemPreset::LongFast), "");
        assert_eq!(plan.frequency_slot_count, 1);
        assert_eq!(plan.frequency_slot, Some(1));
        assert_eq!(plan.frequency_mhz, 869.525);
        assert_eq!(plan.frequency_hz, 869_525_024);
        assert_eq!(plan.power_limit_dbm, 27);
    }

    #[test]
    fn custom_settings_stay_as_today() {
        // OxiMesh's current link: override 869.618 MHz, code 62, SF7, 4/5.
        let mut config = custom(RegionCode::Eu868, 62, 7, 5);
        config.override_frequency = 869.618;
        let plan = plan(&config, "");
        assert_eq!(plan.frequency_slot, None);
        assert_eq!(plan.frequency_mhz, 869.618);
        // 869.618f is 869.6179810 MHz. The nearest Hz, 869_617_981, gives
        // the same SX126x register as RadioLib (911_860_544 steps); the old
        // kHz-rounded 869_618_000 was 20 steps (19 Hz) above C++.
        assert_eq!(plan.frequency_hz, 869_617_981);
        assert_eq!(lora_phy_pll_steps(plan.frequency_hz), 911_860_544);
        assert_eq!(radiolib_pll_steps(plan.frequency_mhz), 911_860_544);
        assert_eq!(plan.bandwidth_khz, 62.5);
        assert_eq!(plan.bandwidth_hz, 62_500);
        assert_eq!(plan.spreading_factor, 7);
        assert_eq!(plan.coding_rate, 5);
    }

    /// Default preset and default (empty-named) channel in every region:
    /// (region, slots, slot, Hz).
    #[rustfmt::skip]
    const DEFAULT_CHANNEL: [(RegionCode, u32, u32, u32); 35] = [
        (RegionCode::Us,        104, 20,  906_875_000),
        (RegionCode::Eu433,     4,   4,   433_875_000),
        (RegionCode::Eu868,     1,   1,   869_525_024),
        // 4 x (0.4 + 2 * 0.0375 + 0.125) = 2.4 = span + spacing; hash("LiteFast") % 4 = 1.
        // 865.6 + 0.0625 + 0.0375 + 0.6 = 866.3 (866.2999268 in binary32).
        (RegionCode::Eu866,     4,   2,   866_299_927),
        // round(0.25 / 0.0833) = 3, fixed slot 1: 869.4 + 0.03125 + 0.0104.
        (RegionCode::EuN868,    3,   1,   869_441_650),
        (RegionCode::Cn,        160, 36,  478_875_000),
        (RegionCode::Jp,        12,  12,  923_375_000),
        (RegionCode::Anz,       52,  20,  919_875_000),
        (RegionCode::Anz433,    7,   6,   434_424_988),
        (RegionCode::Ru,        2,   2,   869_075_012),
        (RegionCode::Kr,        12,  12,  922_875_000),
        (RegionCode::Tw,        20,  16,  923_875_000),
        (RegionCode::In,        8,   4,   865_875_000),
        (RegionCode::Nz865,     16,  4,   864_875_000),
        (RegionCode::Th,        20,  16,  923_875_000),
        (RegionCode::Ua433,     7,   6,   434_375_000),
        (RegionCode::My433,     8,   4,   433_875_000),
        (RegionCode::My919,     20,  16,  922_875_000),
        (RegionCode::Sg923,     32,  4,   917_875_000),
        (RegionCode::Ph433,     7,   6,   434_375_000),
        (RegionCode::Ph868,     6,   6,   869_375_000),
        (RegionCode::Ph915,     12,  12,  917_875_000),
        (RegionCode::Kz433,     7,   6,   434_450_012),
        (RegionCode::Kz863,     20,  16,  866_875_000),
        (RegionCode::Np865,     12,  12,  867_875_000),
        (RegionCode::Br902,     22,  8,   903_875_000),
        // Ham bands: the C++ comments name the default slot's frequency.
        (RegionCode::Itu12M,    100, 26,  144_509_995), // "144.510 MHz"
        (RegionCode::Itu22M,    200, 51,  145_009_995), // "145.010 MHz"
        (RegionCode::Itu32M,    200, 33,  144_649_994), // "144.650 MHz"
        (RegionCode::Itu2125Cm, 50,  37,  223_650_009), // "223.650 MHz"
        (RegionCode::Itu170Cm,  100, 37,  433_649_994), // "433.650 MHz"
        (RegionCode::Itu270Cm,  300, 137, 433_649_994), // "433.650 MHz"
        (RegionCode::Itu370Cm,  200, 37,  433_649_994), // "433.650 MHz"
        // Wide LoRa: LongFast is 812.5 kHz, round(83.5 / 0.8125) = 103.
        (RegionCode::Lora24,    103, 26,  2_420_718_750),
        // UNSET has no slots, so slot 1 of the US band: 902 + 0.125.
        (RegionCode::Unset,     0,   1,   902_125_000),
    ];

    #[test]
    fn default_channel_in_every_region() {
        assert_eq!(DEFAULT_CHANNEL.len(), REGIONS.len());
        for (code, slots, slot, hz) in DEFAULT_CHANNEL {
            let region = region_info(code);
            let plan = plan(&lora(code, region.default_preset), "");
            assert_eq!(plan.region.code, code, "{}", region.name);
            assert_eq!(plan.frequency_slot_count, slots, "{}", region.name);
            assert_eq!(plan.frequency_slot, Some(slot), "{}", region.name);
            assert_eq!(plan.frequency_hz, hz, "{}", region.name);
        }
    }

    /// (region, preset, slot, Hz, bandwidth Hz, SF, CR). US values are the
    /// well-known Meshtastic defaults for each preset's default channel.
    #[rustfmt::skip]
    const PRESETS: [(RegionCode, ModemPreset, u32, u32, u32, u8, u8); 15] = [
        (RegionCode::Us,     ModemPreset::MediumFast,   45,  913_125_000,   250_000,   9,  5),
        (RegionCode::Us,     ModemPreset::MediumSlow,   52,  914_875_000,   250_000,   10, 5),
        (RegionCode::Us,     ModemPreset::ShortFast,    68,  918_875_000,   250_000,   7,  5),
        (RegionCode::Us,     ModemPreset::ShortSlow,    75,  920_625_000,   250_000,   8,  5),
        (RegionCode::Us,     ModemPreset::ShortTurbo,   50,  926_750_000,   500_000,   7,  5),
        (RegionCode::Us,     ModemPreset::LongSlow,     27,  905_312_500,   125_000,   12, 8),
        (RegionCode::Us,     ModemPreset::LongModerate, 6,   902_687_500,   125_000,   11, 8),
        (RegionCode::Us,     ModemPreset::LongTurbo,    14,  908_750_000,   500_000,   11, 8),
        (RegionCode::Us,     ModemPreset::MediumTurbo,  47,  925_250_000,   500_000,   9,  5),
        (RegionCode::Eu868,  ModemPreset::LongSlow,     1,   869_462_524,   125_000,   12, 8),
        (RegionCode::Eu868,  ModemPreset::LongModerate, 2,   869_587_524,   125_000,   11, 8),
        (RegionCode::Eu868,  ModemPreset::MediumFast,   1,   869_525_024,   250_000,   9,  5),
        (RegionCode::Eu866,  ModemPreset::LiteSlow,     1,   865_699_951,   125_000,   10, 5),
        (RegionCode::EuN868, ModemPreset::NarrowFast,   1,   869_441_650,   62_500,    7,  6),
        (RegionCode::Itu12M, ModemPreset::TinySlow,     26,  144_509_995,   15_630,    8,  6),
    ];

    #[test]
    fn presets_on_their_default_channel() {
        for (code, preset, slot, hz, bw_hz, sf, cr) in PRESETS {
            let plan = plan(&lora(code, preset), "");
            let name = modem_preset_name(preset, true);
            assert_eq!(plan.modem_preset, preset, "{name}");
            assert_eq!(plan.frequency_slot, Some(slot), "{name}");
            assert_eq!(plan.frequency_hz, hz, "{name}");
            assert_eq!(plan.bandwidth_hz, bw_hz, "{name}");
            assert_eq!(plan.spreading_factor, sf, "{name}");
            assert_eq!(plan.coding_rate, cr, "{name}");
        }
    }

    #[test]
    fn wide_lora_uses_sx128x_bandwidths() {
        let turbo = plan(&lora(RegionCode::Lora24, ModemPreset::ShortTurbo), "");
        assert_eq!(turbo.bandwidth_khz, 1625.0);
        assert_eq!(turbo.bandwidth_hz, 1_625_000);
        assert_eq!(turbo.frequency_slot_count, 51);
        assert_eq!(turbo.frequency_hz, 2_447_937_500);
        let slow = plan(&lora(RegionCode::Lora24, ModemPreset::LongSlow), "");
        assert_eq!(slow.bandwidth_khz, 406.25);
        assert_eq!(slow.frequency_slot, Some(107));
        assert_eq!(slow.frequency_hz, 2_443_265_625);
    }

    #[test]
    fn named_channel_hashes_its_own_name() {
        // hash("Test") % 104 = 45 -> 902.125 + 45 * 0.25.
        assert_eq!(
            plan(&lora(RegionCode::Us, ModemPreset::LongFast), "Test").frequency_hz,
            913_375_000
        );
        assert_eq!(
            plan(&lora(RegionCode::Eu433, ModemPreset::LongFast), "Test").frequency_hz,
            433_375_000
        );
    }

    #[test]
    fn channel_num_pins_the_slot_when_it_fits() {
        let mut config = lora(RegionCode::Us, ModemPreset::LongFast);
        config.channel_num = 1;
        assert_eq!(plan(&config, "").frequency_hz, 902_125_000);
        // Beyond the 104 slots: cleared by the clamp, the hash decides.
        config.channel_num = 105;
        assert_eq!(plan(&config, "").frequency_slot, Some(20));
        let mut cleared = config.clone();
        clamp_config_lora(&mut cleared);
        assert_eq!(cleared.channel_num, 0);
    }

    #[test]
    fn channel_num_beats_the_region_fixed_slot() {
        // EU_N_868 slot 3: 869.4 + 0.03125 + 0.0104 + 2 * 0.0833.
        let mut config = lora(RegionCode::EuN868, ModemPreset::NarrowSlow);
        config.channel_num = 3;
        let plan = plan(&config, "");
        assert_eq!(plan.frequency_slot, Some(3));
        assert_eq!(plan.frequency_hz, 869_608_276);
    }

    #[test]
    fn frequency_offset_is_added_last() {
        let mut config = lora(RegionCode::Us, ModemPreset::LongFast);
        config.frequency_offset = 0.01;
        assert_eq!(plan(&config, "").frequency_hz, 906_885_010);

        let mut pinned = custom(RegionCode::Eu868, 62, 7, 5);
        pinned.override_frequency = 869.618;
        pinned.frequency_offset = 0.01;
        assert_eq!(plan(&pinned, "").frequency_hz, 869_627_991);
    }

    #[test]
    fn unsupported_preset_falls_back_to_region_default() {
        let plan = plan(&lora(RegionCode::Eu868, ModemPreset::ShortTurbo), "");
        assert_eq!(plan.region.code, RegionCode::Eu868);
        assert_eq!(plan.modem_preset, ModemPreset::LongFast);
        assert_eq!(plan.frequency_hz, 869_525_024);

        let us = super::plan(&lora(RegionCode::Us, ModemPreset::LiteFast), "");
        assert_eq!(us.modem_preset, ModemPreset::LongFast);
        assert_eq!(us.frequency_hz, 906_875_000);

        // The default channel is named after the clamped preset.
        let ham = super::plan(&lora(RegionCode::Itu170Cm, ModemPreset::LongFast), "");
        assert_eq!(ham.modem_preset, ModemPreset::NarrowSlow);
        assert_eq!(ham.frequency_hz, 433_649_994);
    }

    #[test]
    fn eu_trio_swaps_region_for_a_sibling_preset() {
        let narrow = plan(&lora(RegionCode::Eu868, ModemPreset::NarrowSlow), "");
        assert_eq!(narrow.region.code, RegionCode::EuN868);
        assert_eq!(narrow.modem_preset, ModemPreset::NarrowSlow);
        assert_eq!(narrow.frequency_hz, 869_441_650);

        let back = plan(&lora(RegionCode::Eu866, ModemPreset::LongFast), "");
        assert_eq!(back.region.code, RegionCode::Eu868);
        assert_eq!(back.frequency_hz, 869_525_024);

        assert_eq!(
            region_swap_for_preset(RegionCode::EuN868, ModemPreset::LiteSlow).map(|r| r.code),
            Some(RegionCode::Eu866)
        );
        assert!(region_swap_for_preset(RegionCode::Us, ModemPreset::LiteFast).is_none());
        assert!(region_swap_for_preset(RegionCode::Eu868, ModemPreset::TinyFast).is_none());
    }

    #[test]
    fn unset_keeps_known_presets_and_gates_tx() {
        let plan = plan(&lora(RegionCode::Unset, ModemPreset::MediumFast), "");
        assert!(plan.region_unset);
        assert!(!plan.tx_allowed());
        assert_eq!(plan.modem_preset, ModemPreset::MediumFast);
        assert_eq!(plan.spreading_factor, 9);
        assert_eq!(plan.frequency_hz, 902_125_000);

        // VeryLongSlow is in no region's list: clamped like anywhere else.
        let retired = super::plan(&lora(RegionCode::Unset, ModemPreset::VeryLongSlow), "");
        assert_eq!(retired.modem_preset, ModemPreset::LongFast);
    }

    #[test]
    fn unknown_region_uses_unset_row_without_the_gate() {
        // UA_868 (15) is in the protobuf but not in regions[].
        let plan = plan(&lora(RegionCode::Ua868, ModemPreset::LongFast), "");
        assert_eq!(plan.region.code, RegionCode::Unset);
        assert!(!plan.region_recognized);
        assert!(!plan.region_unset);
        assert_eq!(plan.frequency_hz, 902_125_000);
    }

    #[test]
    fn custom_bandwidth_codes() {
        let bw = |code| plan(&custom(RegionCode::Us, code, 7, 5), "");
        assert_eq!(bw(31).bandwidth_khz, 31.25);
        assert_eq!(bw(31).bandwidth_hz, 31_250);
        // Code 7 runs as 7.0 kHz in the maths, RadioLib buckets it to 7.8.
        assert_eq!(bw(7).bandwidth_khz, 7.0);
        assert_eq!(bw(7).bandwidth_hz, 7_810);
        assert_eq!(bw(8).bandwidth_khz, 7.8);
        assert_eq!(bw(16).bandwidth_hz, 15_630);
        assert_eq!(bw(125).bandwidth_hz, 125_000);
        // 0 is LongFast's 250 kHz (clampBandwidthKHz).
        assert_eq!(bw(0).bandwidth_khz, 250.0);
        // RadioLib has no 100 kHz: the driver will reject it, as RadioLib does.
        assert_eq!(bw(100).bandwidth_hz, 100_000);
        assert_eq!(sx126x_bandwidth_hz(100.0), None);
    }

    #[test]
    fn custom_without_override_hashes_custom() {
        // 62.5 kHz: round(0.25 / 0.0625) = 4 slots; hash("Custom") % 4 = 0.
        let plan = plan(&custom(RegionCode::Eu868, 62, 7, 5), "");
        assert_eq!(plan.frequency_slot_count, 4);
        assert_eq!(plan.frequency_slot, Some(1));
        assert_eq!(plan.frequency_hz, 869_431_274);
    }

    #[test]
    fn custom_bandwidth_wider_than_band_becomes_default() {
        // 500 kHz does not fit EU_868's 250 kHz: code 250 is written back.
        let mut config = custom(RegionCode::Eu868, 500, 7, 5);
        let plan = plan(&config, "");
        assert_eq!(plan.bandwidth_khz, 250.0);
        assert_eq!(plan.frequency_hz, 869_525_024);
        clamp_config_lora(&mut config);
        assert_eq!(config.bandwidth, 250);
    }

    #[test]
    fn custom_sf_and_cr_are_not_checked_at_apply_time() {
        // applyModemConfig() passes them on; RadioLib rejects bad ones.
        let plan = plan(&custom(RegionCode::Us, 125, 0, 0), "");
        assert_eq!(plan.spreading_factor, 0);
        assert_eq!(plan.coding_rate, 0);
        // The admin-time clamps.
        assert_eq!(clamp_spread_factor(0), 11);
        assert_eq!(clamp_spread_factor(13), 11);
        assert_eq!(clamp_spread_factor(5), 5);
        assert_eq!(clamp_coding_rate(3), 5);
        assert_eq!(clamp_coding_rate(4), 4);
        assert_eq!(clamp_coding_rate(9), 5);
        assert_eq!(clamp_bandwidth_code(0), 250);
        assert_eq!(clamp_bandwidth_code(62), 62);
    }

    #[test]
    fn preset_takes_a_more_robust_custom_coding_rate() {
        let mut config = lora(RegionCode::Us, ModemPreset::LongFast);
        config.coding_rate = 8;
        assert_eq!(plan(&config, "").coding_rate, 8);
        config.coding_rate = 4; // outside 5..=8: ignored
        assert_eq!(plan(&config, "").coding_rate, 5);
        let mut slow = lora(RegionCode::Us, ModemPreset::LongSlow);
        slow.coding_rate = 5; // less robust than the preset's 4/8
        assert_eq!(plan(&slow, "").coding_rate, 8);
    }

    #[test]
    fn tx_power_follows_the_region_limit() {
        let us = plan(&lora(RegionCode::Us, ModemPreset::LongFast), "");
        assert_eq!(us.tx_power_dbm(0, false), 30);
        assert_eq!(us.tx_power_dbm(10, false), 10);
        assert_eq!(us.tx_power_dbm(35, false), 30);
        assert_eq!(us.tx_power_dbm(35, true), 35);
        let eu = plan(&lora(RegionCode::Eu868, ModemPreset::LongFast), "");
        assert_eq!(eu.tx_power_dbm(30, false), 27);
    }

    #[test]
    fn bandwidth_codes_round_trip() {
        for code in [
            8, 10, 16, 21, 31, 42, 62, 125, 200, 250, 400, 500, 800, 1600,
        ] {
            assert_eq!(bw_khz_to_code(bw_code_to_khz(code)), code);
        }
        assert_eq!(bw_code_to_khz(31), 31.25);
        assert_eq!(bw_code_to_khz(100), 100.0);
    }

    #[test]
    fn preset_names_match_display_formatters() {
        assert_eq!(modem_preset_name(ModemPreset::LongFast, true), "LongFast");
        assert_eq!(
            modem_preset_name(ModemPreset::LongModerate, true),
            "LongMod"
        );
        assert_eq!(
            modem_preset_name(ModemPreset::MediumTurbo, true),
            "MediumTurbo"
        );
        assert_eq!(
            modem_preset_name(ModemPreset::VeryLongSlow, true),
            "Invalid"
        );
        assert_eq!(modem_preset_name(ModemPreset::LongFast, false), "Custom");
        let config = lora(RegionCode::Us, ModemPreset::ShortFast);
        assert_eq!(primary_channel_name("", &config), "ShortFast");
        assert_eq!(primary_channel_name("Home", &config), "Home");
    }

    #[test]
    fn known_presets() {
        assert!(is_known_modem_preset(ModemPreset::MediumTurbo));
        assert!(is_known_modem_preset(ModemPreset::TinySlow));
        assert!(!is_known_modem_preset(ModemPreset::VeryLongSlow));
        assert!(!is_known_modem_preset(ModemPreset(99)));
    }

    #[test]
    fn every_region_preset_centre_is_inside_its_band() {
        // Only the centre: C++ rounds the slot count, so a last slot may
        // overhang the band edge (see `round_lets_the_last_slot_overhang`).
        for region in REGIONS.iter() {
            for &preset in region.profile.presets {
                let plan = plan(&lora(region.code, preset), "");
                assert!(
                    plan.frequency_mhz > region.freq_start_mhz,
                    "{}",
                    region.name
                );
                assert!(plan.frequency_mhz < region.freq_end_mhz, "{}", region.name);
                // Our Hz lands within one PLL step of RadioLib's register.
                if !region.wide_lora {
                    let ours = lora_phy_pll_steps(plan.frequency_hz);
                    let cpp = radiolib_pll_steps(plan.frequency_mhz);
                    assert!(ours.abs_diff(cpp) <= 1, "{}", region.name);
                }
            }
        }
    }

    #[test]
    fn round_lets_the_last_slot_overhang() {
        // C++ keeps round() here (not floor()), so PH_868 (868.0..869.4) fits
        // round(1.4 / 0.25) = 6 LongFast slots, and the default channel
        // hashes to slot 6: 869.375 MHz, whose upper edge is 869.5 MHz.
        // Ported as is: a node must sit where C++ nodes sit.
        let plan = plan(&lora(RegionCode::Ph868, ModemPreset::LongFast), "");
        assert_eq!(plan.frequency_slot_count, 6);
        assert_eq!(plan.frequency_slot, Some(6));
        assert_eq!(plan.frequency_hz, 869_375_000);
        assert!(plan.frequency_mhz + 0.125 > plan.region.freq_end_mhz);
    }

    /// RadioLib `SX126x::setFrequencyRaw()`: `uint32_t(f * 2^25 / 32.0f)`.
    fn radiolib_pll_steps(mhz: f32) -> u32 {
        (mhz * 33_554_432.0 / 32.0) as u32
    }

    /// lora-phy `convert_freq_in_hz_to_pll_step()` (vendor/lora-phy).
    fn lora_phy_pll_steps(hz: u32) -> u32 {
        const SCALED: u32 = 32_000_000 >> (25 - 14);
        let int = hz / SCALED;
        let frac = hz - int * SCALED;
        (int << 14) + (((frac << 14) + (SCALED >> 1)) / SCALED)
    }

    /// EU_866's 500 mW are for channels up to 200 kHz.
    #[test]
    fn a_wide_channel_has_less_power() {
        let mut lora = lora(RegionCode::Eu866, ModemPreset::LiteFast);
        assert_eq!(power_limit_dbm(&lora), 27);
        lora.use_preset = false;
        lora.override_frequency = 863.5;
        for (code, limit) in [(62, 27), (125, 27), (250, 14), (500, 14), (1000, 14)] {
            lora.bandwidth = code;
            assert_eq!(power_limit_dbm(&lora), limit, "{code} kHz");
            assert_eq!(plan(&lora, "").power_limit_dbm, limit);
        }
        // NAP-5 stays as it is, and so does EU_868's own band.
        lora.bandwidth = 125;
        lora.override_frequency = 871.0;
        assert_eq!(power_limit_dbm(&lora), 27);
        lora.region = RegionCode::Eu868;
        lora.bandwidth = 250;
        lora.override_frequency = 869.525;
        assert_eq!(power_limit_dbm(&lora), 27);
        // 1000 kHz at 863.5 MHz under another region of the band.
        lora.bandwidth = 1000;
        lora.override_frequency = 863.5;
        assert_eq!(power_limit_dbm(&lora), 14);
    }
}
