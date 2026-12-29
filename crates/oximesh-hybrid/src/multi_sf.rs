// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The C++ Nexus multi-SF TIER table (`NexusMultiSF.h`).
//!
//! One main detector plus up to three side detectors on the same carrier,
//! each owned by a protocol (LR2021 only). The table is stored in the Nexus
//! vault exactly as C++ lays it out: [`MultiSfConfig`] is the vault's
//! `multi_sf` field (v70) and [`TierChannels`] its `tier_channels` field
//! (v73, per-channel Meshtastic TX tier overrides).

/// `TierProtocol`.
pub mod protocol {
    /// No protocol.
    pub const NONE: u8 = 0;
    /// Meshtastic.
    pub const MESHTASTIC: u8 = 1;
    /// RNode/Reticulum.
    pub const RNODE: u8 = 2;
    /// MeshCore/JenCore.
    pub const MESHCORE: u8 = 3;
    /// RNode + MeshCore on one detector, told apart by frame content.
    pub const DOUBLESHARED: u8 = 4;
    /// Meshtastic + RNode + MeshCore on one detector.
    pub const TRIPLESHARED: u8 = 5;
}

/// Side detectors at most.
pub const MAX_SIDE: usize = 3;
/// `tx_power` meaning "the radio default".
pub const DEFAULT_POWER: i8 = 0x7F;
/// `meshtastic_tx_slot` meaning "the first Meshtastic side".
pub const NO_TX_SLOT: u8 = 0xFF;
/// `meshtastic_tx_slot` meaning "the main tier" (OxiMesh only, Jenny
/// 2026-12-21: `TIER TX MAIN`). C++ has no such value and switches a vault
/// holding it to TIER off at load.
pub const MAIN_TX_SLOT: u8 = 0xFE;
/// Bytes of [`MultiSfConfig`] in the vault.
pub const CONFIG_LEN: usize = 25;
/// Bytes of [`TierChannels`] in the vault.
pub const CHANNELS_LEN: usize = 36;
/// Per-channel overrides at most.
pub const MAX_CHANNEL_OVERRIDES: usize = 8;

/// Bytes of [`TierSplits`] in the vault.
pub const SPLITS_LEN: usize = 16;

/// How relays of one protocol cross between two tiers.
pub mod split_mode {
    /// They do not: every relay goes out on the protocol's TX tier.
    pub const OFF: u8 = 0;
    /// Heard on one of the two, relayed on the other one only.
    pub const SPLIT: u8 = 1;
    /// Heard on either, relayed on both.
    pub const BRIDGE: u8 = 2;
    /// Heard on one of the two, relayed on that same one.
    pub const KEEP: u8 = 3;
}

/// `TIER SPLIT` / `BRIDGE` / `KEEP` for one protocol. The tiers are kept by SF,
/// so removing a side cannot make it name another tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TierSplit {
    /// A [`split_mode`] value.
    pub mode: u8,
    /// The two SFs, the lower one in the low 4 bits.
    pub sfs: u8,
}

impl TierSplit {
    /// Off.
    pub const NONE: Self = Self { mode: 0, sfs: 0 };

    /// `mode` between the tiers at SF `a` and `b`.
    pub const fn new(mode: u8, a: u8, b: u8) -> Self {
        let (low, high) = if a < b { (a, b) } else { (b, a) };
        Self {
            mode,
            sfs: low | (high << 4),
        }
    }

    /// The two SFs, the lower one first.
    pub const fn pair(&self) -> (u8, u8) {
        (self.sfs & 0x0F, self.sfs >> 4)
    }

    /// The SFs a relay heard at `sf` goes out on: the first in the low 4
    /// bits, a second one in the high 4. 0 when `sf` is neither of the two.
    pub const fn targets(&self, sf: u8) -> u8 {
        let (low, high) = self.pair();
        if sf == 0 || (sf != low && sf != high) {
            return 0;
        }
        match self.mode {
            split_mode::SPLIT if sf == low => high,
            split_mode::SPLIT => low,
            split_mode::BRIDGE => self.sfs,
            split_mode::KEEP => sf,
            _ => 0,
        }
    }
}

/// The vault's `tier_split` field (v78, Jenny 2026-12-23): `[MT mode, MT
/// SFs, MeshCore mode, MeshCore SFs]`, then 12 spare bytes, zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TierSplits {
    /// Meshtastic relays.
    pub meshtastic: TierSplit,
    /// MeshCore relays.
    pub meshcore: TierSplit,
}

impl TierSplits {
    /// Both off.
    pub const NONE: Self = Self {
        meshtastic: TierSplit::NONE,
        meshcore: TierSplit::NONE,
    };

    /// Reads the vault field.
    pub fn decode(bytes: &[u8; SPLITS_LEN]) -> Self {
        Self {
            meshtastic: TierSplit {
                mode: bytes[0],
                sfs: bytes[1],
            },
            meshcore: TierSplit {
                mode: bytes[2],
                sfs: bytes[3],
            },
        }
    }

    /// The vault field.
    pub fn encode(&self) -> [u8; SPLITS_LEN] {
        let mut bytes = [0; SPLITS_LEN];
        bytes[..4].copy_from_slice(&[
            self.meshtastic.mode,
            self.meshtastic.sfs,
            self.meshcore.mode,
            self.meshcore.sfs,
        ]);
        bytes
    }

    /// The split of `wanted` (Meshtastic, else MeshCore).
    pub fn of(&mut self, wanted: u8) -> &mut TierSplit {
        if wanted == protocol::MESHTASTIC {
            &mut self.meshtastic
        } else {
            &mut self.meshcore
        }
    }
}

/// The CR in a tier's CR bits: 5..=10 or 12..=14, `None` for the node's own.
pub fn tier_cr(bits: u8) -> Option<u8> {
    let number = bits & 0x0F;
    matches!(number, 5..=10 | 12..=14).then_some(number)
}

/// `TierConfig`: one side detector (6 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TierConfig {
    /// Non-zero when active.
    pub enabled: u8,
    /// 5..=12; above the main SF.
    pub sf: u8,
    /// Syncword byte (0x2B Meshtastic, 0x12 RNode/MeshCore).
    pub syncword: u8,
    /// A [`protocol`] value.
    pub protocol: u8,
    /// dBm, or [`DEFAULT_POWER`].
    pub tx_power: i8,
    /// `TIER CR` in the low 4 bits (see [`tier_cr`]), 0 for the node's own
    /// CR. OxiMesh only (Jenny, 2026-12-23): C++ reserves the byte, keeps it
    /// and does not read it.
    pub flags: u8,
}

impl TierConfig {
    const fn new(sf: u8, syncword: u8, protocol: u8) -> Self {
        Self {
            enabled: 1,
            sf,
            syncword,
            protocol,
            tx_power: DEFAULT_POWER,
            flags: 0,
        }
    }
}

/// `MultiSFConfig` (25 bytes, packed).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MultiSfConfig {
    /// Non-zero when the table is on.
    pub enabled: u8,
    /// Protocol of the main detector.
    pub main_protocol: u8,
    /// Syncword of the main detector.
    pub main_syncword: u8,
    /// dBm, or [`DEFAULT_POWER`] for `lora.tx_power`.
    pub main_tx_power: i8,
    /// Active sides, `side[..side_count]`.
    pub side_count: u8,
    /// Side used for Meshtastic TX, [`MAIN_TX_SLOT`] or [`NO_TX_SLOT`].
    pub meshtastic_tx_slot: u8,
    /// The main tier's `TIER CR` in the low 4 bits, as [`TierConfig::flags`],
    /// and `TIER MCTX` in the high 4: 0 for AUTO, 1 the main tier, 2..=4 side
    /// 1..=3. OxiMesh only, as there.
    pub reserved: u8,
    /// Side detectors.
    pub side: [TierConfig; MAX_SIDE],
}

impl MultiSfConfig {
    /// Reads the vault field.
    #[inline(never)] // nRF flash
    pub fn decode(bytes: &[u8; CONFIG_LEN]) -> Self {
        let mut side = [TierConfig::default(); MAX_SIDE];
        for (index, tier) in side.iter_mut().enumerate() {
            let b = &bytes[7 + index * 6..13 + index * 6];
            *tier = TierConfig {
                enabled: b[0],
                sf: b[1],
                syncword: b[2],
                protocol: b[3],
                tx_power: b[4] as i8,
                flags: b[5],
            };
        }
        Self {
            enabled: bytes[0],
            main_protocol: bytes[1],
            main_syncword: bytes[2],
            main_tx_power: bytes[3] as i8,
            side_count: bytes[4],
            meshtastic_tx_slot: bytes[5],
            reserved: bytes[6],
            side,
        }
    }

    /// The vault field.
    #[inline(never)] // nRF flash
    pub fn encode(&self) -> [u8; CONFIG_LEN] {
        let mut bytes = [0; CONFIG_LEN];
        bytes[..7].copy_from_slice(&[
            self.enabled,
            self.main_protocol,
            self.main_syncword,
            self.main_tx_power as u8,
            self.side_count,
            self.meshtastic_tx_slot,
            self.reserved,
        ]);
        for (index, tier) in self.side.iter().enumerate() {
            bytes[7 + index * 6..13 + index * 6].copy_from_slice(&[
                tier.enabled,
                tier.sf,
                tier.syncword,
                tier.protocol,
                tier.tx_power as u8,
                tier.flags,
            ]);
        }
        bytes
    }

    /// The active sides.
    pub fn sides(&self) -> &[TierConfig] {
        &self.side[..usize::from(self.side_count).min(MAX_SIDE)]
    }

    /// The main tier's `TIER CR`, 0 for none.
    pub fn set_main_cr(&mut self, cr: u8) {
        self.reserved = (self.reserved & 0xF0) | (cr & 0x0F);
    }

    /// `TIER CR` of the tier at `sf` (`main_sf`: the main tier's).
    pub fn cr_at(&self, sf: u8, main_sf: u8) -> Option<u8> {
        if sf == main_sf {
            return tier_cr(self.reserved);
        }
        self.sides()
            .iter()
            .find(|tier| tier.enabled != 0 && tier.sf == sf)
            .and_then(|tier| tier_cr(tier.flags))
    }

    /// `TIER MCTX`: the tier MeshCore goes out on, 0 the main one, 1..=3 a
    /// side. `None` (AUTO) when unset or that tier does not carry MeshCore.
    pub fn meshcore_tx(&self) -> Option<u8> {
        let tier = (self.reserved >> 4).checked_sub(1)?;
        self.tier_carries(tier, protocol::MESHCORE).then_some(tier)
    }

    /// Tier `tier` (0 the main one, 1..=3 a side) exists and carries `wanted`.
    pub fn tier_carries(&self, tier: u8, wanted: u8) -> bool {
        match tier.checked_sub(1) {
            None => carries(self.main_protocol, wanted),
            Some(side) => self
                .sides()
                .get(usize::from(side))
                .is_some_and(|side| side.enabled != 0 && carries(side.protocol, wanted)),
        }
    }

    /// Both tiers of `split` exist and carry `wanted`.
    pub fn split_fits(&self, split: &TierSplit, wanted: u8, main_sf: u8) -> bool {
        let fits = |sf: u8| {
            sf >= 5
                && self
                    .tier_at(i32::from(sf), main_sf)
                    .is_some_and(|tier| self.tier_carries(tier, wanted))
        };
        let (low, high) = split.pair();
        self.enabled != 0 && low != high && fits(low) && fits(high)
    }

    /// `TIER PWR` of the tier at `sf` (`main_sf`: the main tier's); `None`
    /// for the LoRa config's power.
    pub fn power_at(&self, sf: u8, main_sf: u8) -> Option<i8> {
        let power = if sf == main_sf {
            self.main_tx_power
        } else {
            self.sides()
                .iter()
                .find(|tier| tier.enabled != 0 && tier.sf == sf)?
                .tx_power
        };
        (power != DEFAULT_POWER).then_some(power)
    }

    /// Sets `TIER MCTX`: 0 the main tier, 1..=3 a side, `None` AUTO.
    pub fn set_meshcore_tx(&mut self, tier: Option<u8>) {
        let bits = tier.map_or(0, |tier| tier + 1);
        self.reserved = (self.reserved & 0x0F) | (bits << 4);
    }

    /// The tier `TIER CR` and `TIER MCTX` name: 0 or the main SF for the
    /// main one, 1..=3 a side, 5..=12 a side's SF. 0 is main, 1..=3 a side.
    pub fn tier_at(&self, value: i32, main_sf: u8) -> Option<u8> {
        if value == 0 || value == i32::from(main_sf) {
            return Some(0);
        }
        self.sides()
            .iter()
            .zip(1u8..)
            .find(|(tier, slot)| {
                tier.enabled != 0 && (i32::from(*slot) == value || i32::from(tier.sf) == value)
            })
            .map(|(_, slot)| slot)
    }

    /// C++ `TIER TX` / `TXCHANNEL` target: `1..=3` is a side number,
    /// `5..=12` the SF of a Meshtastic side. Returns the side index and SF
    /// when it names an enabled Meshtastic side.
    pub fn meshtastic_side(&self, value: i32) -> Option<(usize, u8)> {
        let slot = if (5..=12).contains(&value) {
            self.sides().iter().position(|tier| {
                tier.enabled != 0
                    && carries(tier.protocol, protocol::MESHTASTIC)
                    && i32::from(tier.sf) == value
            })?
        } else if (1..=3).contains(&value) {
            (value - 1) as usize
        } else {
            return None;
        };
        let tier = self.sides().get(slot)?;
        (tier.enabled != 0 && carries(tier.protocol, protocol::MESHTASTIC))
            .then_some((slot, tier.sf))
    }
}

/// `tierCarriesProtocol`: a shared tier carries several protocols.
pub fn carries(tier_protocol: u8, wanted: u8) -> bool {
    use protocol::*;
    tier_protocol == wanted
        || (tier_protocol == DOUBLESHARED && matches!(wanted, RNODE | MESHCORE))
        || (tier_protocol == TRIPLESHARED && matches!(wanted, MESHTASTIC | RNODE | MESHCORE))
}

/// The hybrid word (0x12's first sync symbol, 0x2B's second): one detector
/// hears both networks. Receive only.
pub const HYBRID_SYNCWORD: u8 = 0x1B;
/// RNode's and MeshCore's sync word.
pub const JENCORE_SYNCWORD: u8 = 0x12;

/// `tierTxSyncword`: the sync word `wanted` is sent with on a tier whose
/// detector listens on `tier_sync`. A 0x12 or 0x2B receiver drops a 0x1B
/// frame, so on the hybrid word each protocol keeps its own:
/// `meshtastic_sync` (0x2B or the operator's override) for Meshtastic, 0x12
/// for RNode and MeshCore. Any other word is sent as configured.
pub fn tx_syncword(tier_sync: u8, wanted: u8, meshtastic_sync: u8) -> u8 {
    if tier_sync != HYBRID_SYNCWORD {
        tier_sync
    } else if wanted == protocol::MESHTASTIC {
        meshtastic_sync
    } else {
        JENCORE_SYNCWORD
    }
}

/// `isSharedTier`: one detector carries several protocols, told apart by
/// frame content.
pub fn is_shared(tier_protocol: u8) -> bool {
    matches!(
        tier_protocol,
        protocol::DOUBLESHARED | protocol::TRIPLESHARED
    )
}

impl MultiSfConfig {
    /// `multiSFProtocolForDetector`: the protocol a frame caught by
    /// `detector` (0 main, 1..=3 a side) carries.
    pub fn protocol_for_detector(&self, detector: u8) -> u8 {
        if self.enabled == 0 {
            return protocol::MESHTASTIC;
        }
        if detector == 0 {
            return self.main_protocol;
        }
        self.sides()
            .get(usize::from(detector - 1))
            .map_or(protocol::NONE, |tier| tier.protocol)
    }

    /// `multiSFTxTier`: the side Meshtastic goes out on, the TX slot first.
    /// `None` with TIER off, with no Meshtastic side, or when the TX slot is
    /// the main tier and it carries Meshtastic: the main link.
    pub fn tx_tier(&self) -> Option<&TierConfig> {
        if self.enabled == 0 || self.main_tx() {
            return None;
        }
        let meshtastic =
            |tier: &&TierConfig| tier.enabled != 0 && carries(tier.protocol, protocol::MESHTASTIC);
        if self.meshtastic_tx_slot != NO_TX_SLOT {
            if let Some(tier) = self
                .sides()
                .get(usize::from(self.meshtastic_tx_slot))
                .filter(meshtastic)
            {
                return Some(tier);
            }
        }
        self.sides().iter().find(meshtastic)
    }

    /// Meshtastic goes out on the main tier (`TIER TX MAIN`).
    pub fn main_tx(&self) -> bool {
        self.meshtastic_tx_slot == MAIN_TX_SLOT && carries(self.main_protocol, protocol::MESHTASTIC)
    }

    /// `multiSFTxTierForChannel`: the channel's TXCHANNEL side, else
    /// [`tx_tier`](Self::tx_tier).
    pub fn tx_tier_for_channel(&self, channels: &TierChannels, channel: u8) -> Option<&TierConfig> {
        if self.enabled == 0 {
            return None;
        }
        if let Some(entry) = channels.find(channel) {
            if let Some(tier) = self.sides().iter().find(|tier| {
                tier.enabled != 0
                    && carries(tier.protocol, protocol::MESHTASTIC)
                    && tier.sf == entry.sf
            }) {
                return Some(tier);
            }
        }
        self.tx_tier()
    }

    /// `sendRawFrame`'s tier for an RNode or MeshCore frame: `split` when a
    /// `TIER SPLIT` relay goes there (0 main, 1..=3 a side), else `TIER MCTX`'s
    /// for MeshCore when set, else the main tier when it carries `wanted` (`None` SF: the main SF), else the first
    /// side that does; `None` when no tier carries it.
    pub fn raw_tier(&self, wanted: u8, split: Option<u8>) -> Option<(Option<u8>, u8)> {
        if self.enabled == 0 {
            return None;
        }
        let chosen = split.or_else(|| self.meshcore_tx().filter(|_| wanted == protocol::MESHCORE));
        if let Some(side) = chosen.and_then(|tier| tier.checked_sub(1)) {
            let tier = self.sides().get(usize::from(side))?;
            return Some((Some(tier.sf), tier.syncword));
        }
        if carries(self.main_protocol, wanted) {
            return Some((None, self.main_syncword));
        }
        self.sides()
            .iter()
            .find(|tier| tier.enabled != 0 && carries(tier.protocol, wanted))
            .map(|tier| (Some(tier.sf), tier.syncword))
    }
}

/// C++ `bwCodeToKHz` (`MeshRadio.h`): the stored bandwidth code in kHz.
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
        other => f32::from(other),
    }
}

/// `tierDetectionFactor`.
pub fn detection_factor(sf: u8) -> u32 {
    if !(5..=12).contains(&sf) {
        return 0;
    }
    10 + (u32::from((sf - 5) >> 1) << 1)
}

/// `tierProtocolName`.
pub fn protocol_name(value: u8) -> &'static str {
    match value {
        protocol::MESHTASTIC => "MESHTASTIC",
        protocol::RNODE => "RNODE",
        protocol::MESHCORE => "MESHCORE",
        protocol::DOUBLESHARED => "DOUBLESHARED",
        protocol::TRIPLESHARED => "TRIPLESHARED",
        _ => "NONE",
    }
}

/// `parseTierProtocol`, case-insensitive.
pub fn parse_protocol(text: &str) -> Option<u8> {
    let is = |names: &[&str]| names.iter().any(|name| text.eq_ignore_ascii_case(name));
    if is(&["MESHTASTIC", "MESH", "MT"]) {
        Some(protocol::MESHTASTIC)
    } else if is(&["RNODE", "RETICULUM", "RNS"]) {
        Some(protocol::RNODE)
    } else if is(&["MESHCORE", "JENCORE", "MC"]) {
        Some(protocol::MESHCORE)
    } else if is(&["DOUBLESHARED", "DOUBLE", "DS", "RNSMC"]) {
        Some(protocol::DOUBLESHARED)
    } else if is(&["TRIPLESHARED", "TRIPLE", "TS", "ALL"]) {
        Some(protocol::TRIPLESHARED)
    } else {
        None
    }
}

/// `validateMultiSF` against the main detector's SF and bandwidth. The
/// error is C++'s reason text.
pub fn validate(cfg: &MultiSfConfig, main_sf: u8, bw_khz: f32) -> Result<(), &'static str> {
    use protocol::*;
    if cfg.enabled == 0 {
        return Ok(());
    }
    if !(5..=12).contains(&main_sf) {
        return Err("main SF out of range [5..12]");
    }
    if !(MESHTASTIC..=TRIPLESHARED).contains(&cfg.main_protocol) {
        return Err("main protocol invalid");
    }
    if cfg.main_syncword == 0 {
        return Err("main syncword must be non-zero");
    }
    if usize::from(cfg.side_count) > MAX_SIDE {
        return Err("more than 3 side detectors");
    }
    if cfg.side_count >= 3 && bw_khz > 500.0 {
        return Err("BW > 500 kHz allows only 2 side detectors");
    }
    if cfg.side_count >= 3 && main_sf >= 10 {
        return Err("main SF >= 10 allows only 2 side detectors");
    }
    if cfg.meshtastic_tx_slot == MAIN_TX_SLOT {
        if !carries(cfg.main_protocol, MESHTASTIC) {
            return Err("Meshtastic TX on main, but main is not a Meshtastic tier");
        }
    } else if cfg.meshtastic_tx_slot != NO_TX_SLOT && cfg.meshtastic_tx_slot >= cfg.side_count {
        return Err("Meshtastic TX slot outside the side table");
    }

    let mut used = [false; 13];
    used[usize::from(main_sf)] = true;
    let mut detection_sum = detection_factor(main_sf);
    let mut largest_sf = main_sf;
    for tier in cfg.sides() {
        if tier.enabled == 0 {
            return Err("active side slot is not enabled");
        }
        if !(5..=12).contains(&tier.sf) {
            return Err("side SF out of range [5..12]");
        }
        if tier.sf <= main_sf {
            return Err("side SF must be higher than the main SF");
        }
        if used[usize::from(tier.sf)] {
            return Err("duplicate SF in the tier table");
        }
        if !(MESHTASTIC..=TRIPLESHARED).contains(&tier.protocol) {
            return Err("side protocol invalid");
        }
        if tier.syncword == 0 {
            return Err("side syncword must be non-zero");
        }
        used[usize::from(tier.sf)] = true;
        largest_sf = largest_sf.max(tier.sf);
        detection_sum += detection_factor(tier.sf);
    }

    if largest_sf - main_sf > 4 {
        return Err("SF spread must be <= 4");
    }
    if detection_sum as f32 * bw_khz >= 32000.0 {
        return Err("detection factor sum x BW must be < 32e6");
    }
    // NO_TX_SLOT means "first Meshtastic tier" and is always accepted here;
    // MAIN_TX_SLOT was checked above.
    if cfg.meshtastic_tx_slot < cfg.side_count
        && !carries(
            cfg.side[usize::from(cfg.meshtastic_tx_slot)].protocol,
            MESHTASTIC,
        )
    {
        return Err("Meshtastic TX slot is not a Meshtastic tier");
    }
    Ok(())
}

/// A C++ preset: the table, plus the main LoRa link it needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preset {
    /// Name in replies.
    pub label: &'static str,
    /// Description in replies.
    pub description: &'static str,
    /// Main SF.
    pub sf: u8,
    /// Main bandwidth in kHz.
    pub bw_khz: f32,
    /// Carrier in MHz.
    pub freq_mhz: f32,
    /// C++ also switches the RNode bridge and JenCore on.
    pub bridges: bool,
    /// The table.
    pub config: MultiSfConfig,
    /// Relays between tiers.
    pub splits: TierSplits,
}

/// `TIER MADTEST1`..`4` (Jenny, 2026-12-23): [`MADRID`] with relays crossing
/// between its SFs. 1: MeshCore SPLIT SF5/SF8; 2: Meshtastic SPLIT SF6/SF7;
/// 3: both; 4: both as BRIDGE. In all of them SF5 carries the three protocols
/// on 0x12 and our own MeshCore frames stay on SF8. Not on the hybrid 0x1B:
/// there an LR2021 at SF5 heard none of another LR2021's 0x12 frames.
pub fn madtest(number: u8) -> Option<Preset> {
    let mut preset = MADRID;
    preset.label = match number {
        1 => "MADTEST1",
        2 => "MADTEST2",
        3 => "MADTEST3",
        4 => "MADTEST4",
        _ => return None,
    };
    preset.description = "MADRID, relaying between SFs; see TIER STATUS";
    let mode = if number == 4 {
        split_mode::BRIDGE
    } else {
        split_mode::SPLIT
    };
    if number != 1 {
        preset.splits.meshtastic = TierSplit::new(mode, 6, 7);
    }
    preset.config.main_protocol = protocol::TRIPLESHARED;
    preset.config.main_syncword = JENCORE_SYNCWORD;
    preset.config.set_meshcore_tx(Some(3));
    if number != 2 {
        preset.splits.meshcore = TierSplit::new(mode, 5, 8);
    }
    Some(preset)
}

const fn preset_config(
    main_protocol: u8,
    main_syncword: u8,
    tx_slot: u8,
    side: [TierConfig; MAX_SIDE],
    side_count: u8,
) -> MultiSfConfig {
    MultiSfConfig {
        enabled: 1,
        main_protocol,
        main_syncword,
        main_tx_power: DEFAULT_POWER,
        side_count,
        meshtastic_tx_slot: tx_slot,
        reserved: 0,
        side,
    }
}

const UNUSED: TierConfig = TierConfig {
    enabled: 0,
    sf: 0,
    syncword: 0,
    protocol: 0,
    tx_power: 0,
    flags: 0,
};

/// `makeMadridPreset`: SF5 RNode main, SF6/7 Meshtastic, SF8 MeshCore.
pub const MADRID: Preset = Preset {
    label: "Madrid",
    description: "SF5 JenRNode main, SF6/7 Meshtastic, SF8 MeshCore; Meshtastic TX SF7",
    sf: 5,
    bw_khz: 62.5,
    freq_mhz: 869.618,
    bridges: true,
    config: preset_config(
        protocol::RNODE,
        0x12,
        1,
        [
            TierConfig::new(6, 0x2B, protocol::MESHTASTIC),
            TierConfig::new(7, 0x2B, protocol::MESHTASTIC),
            // 4/8, as Spain's MeshCore network (Jenny, 2026-12-23); C++
            // sends the node's own CR.
            TierConfig {
                flags: 8,
                ..TierConfig::new(8, 0x12, protocol::MESHCORE)
            },
        ],
        3,
    ),
    splits: TierSplits::NONE,
};

/// `makeCataloniaPreset`: SF5 RNode main, SF6 Meshtastic, SF7 shared on 0x1B.
pub const CATALONIA: Preset = Preset {
    label: "Catalonia",
    description:
        "SF5 JenRNode main, SF6 Meshtastic, SF7 Meshtastic+MeshCore on 0x1B; Meshtastic TX SF7",
    sf: 5,
    bw_khz: 62.5,
    freq_mhz: 869.618,
    bridges: true,
    config: preset_config(
        protocol::RNODE,
        0x12,
        1,
        [
            TierConfig::new(6, 0x2B, protocol::MESHTASTIC),
            TierConfig::new(7, 0x1B, protocol::TRIPLESHARED),
            UNUSED,
        ],
        2,
    ),
    splits: TierSplits::NONE,
};

/// `makeEU868Preset`: SF7 Meshtastic main, SF8/9/11 Meshtastic.
pub const EU868: Preset = Preset {
    label: "EU868",
    description: "SF7 Meshtastic main, SF8/9/11 Meshtastic; Meshtastic TX SF11",
    sf: 7,
    bw_khz: 250.0,
    freq_mhz: 869.525,
    bridges: false,
    config: preset_config(
        protocol::MESHTASTIC,
        0x2B,
        2,
        [
            TierConfig::new(8, 0x2B, protocol::MESHTASTIC),
            TierConfig::new(9, 0x2B, protocol::MESHTASTIC),
            TierConfig::new(11, 0x2B, protocol::MESHTASTIC),
        ],
        3,
    ),
    splits: TierSplits::NONE,
};

/// One per-channel Meshtastic TX tier override.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChannelOverride {
    /// Channel index.
    pub channel: u8,
    /// SF of the side to transmit on.
    pub sf: u8,
}

/// `tierChannelOverrides`: up to 8 overrides, in insertion order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TierChannels {
    entries: [ChannelOverride; MAX_CHANNEL_OVERRIDES],
    count: usize,
}

impl TierChannels {
    /// Reads the vault field like C++ `loadVault`: the count is clamped and
    /// entries with a bad channel or SF are skipped. `max_channels` is
    /// `MAX_NUM_CHANNELS`.
    pub fn decode(bytes: &[u8; CHANNELS_LEN], max_channels: u8) -> Self {
        let mut channels = Self::default();
        let count = usize::from(bytes[0]).min(MAX_CHANNEL_OVERRIDES);
        for index in 0..count {
            let channel = bytes[4 + index * 4];
            let sf = bytes[5 + index * 4];
            if channel < max_channels && (5..=12).contains(&sf) {
                channels.set(channel, sf);
            }
        }
        channels
    }

    /// The vault field as C++ `saveVault` writes it.
    pub fn encode(&self) -> [u8; CHANNELS_LEN] {
        let mut bytes = [0; CHANNELS_LEN];
        bytes[0] = self.count as u8;
        for (index, entry) in self.iter().enumerate() {
            bytes[4 + index * 4] = entry.channel;
            bytes[5 + index * 4] = entry.sf;
        }
        bytes
    }

    /// The overrides.
    pub fn iter(&self) -> impl Iterator<Item = &ChannelOverride> {
        self.entries[..self.count].iter()
    }

    /// Number of overrides.
    pub fn len(&self) -> usize {
        self.count
    }

    /// True without overrides.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// `setTierChannelOverride`: updates or appends; false when full.
    pub fn set(&mut self, channel: u8, sf: u8) -> bool {
        if let Some(entry) = self.entries[..self.count]
            .iter_mut()
            .find(|entry| entry.channel == channel)
        {
            entry.sf = sf;
            return true;
        }
        if self.count >= MAX_CHANNEL_OVERRIDES {
            return false;
        }
        self.entries[self.count] = ChannelOverride { channel, sf };
        self.count += 1;
        true
    }

    /// `clearTierChannelOverride`: false when the channel had none.
    pub fn clear(&mut self, channel: u8) -> bool {
        let Some(index) = self.iter().position(|entry| entry.channel == channel) else {
            return false;
        };
        self.entries.copy_within(index + 1..self.count, index);
        self.count -= 1;
        self.entries[self.count] = ChannelOverride::default();
        true
    }

    /// `findTierChannelOverride`.
    pub fn find(&self, channel: u8) -> Option<&ChannelOverride> {
        self.iter().find(|entry| entry.channel == channel)
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn main_tx_slot_sends_meshtastic_on_the_main_tier() {
        let mut cfg = MADRID.config;
        cfg.meshtastic_tx_slot = MAIN_TX_SLOT;
        // RNode-only main: not a Meshtastic tier, so the sides still decide.
        assert!(!cfg.main_tx());
        assert_eq!(cfg.tx_tier().map(|t| t.sf), Some(6));
        assert_eq!(
            validate(&cfg, 5, 62.5),
            Err("Meshtastic TX on main, but main is not a Meshtastic tier")
        );
        cfg.main_protocol = protocol::TRIPLESHARED;
        cfg.main_syncword = HYBRID_SYNCWORD;
        assert!(cfg.main_tx());
        assert_eq!(cfg.tx_tier(), None);
        assert_eq!(cfg.tx_tier_for_channel(&TierChannels::default(), 0), None);
        assert_eq!(validate(&cfg, 5, 62.5), Ok(()));
        // On the hybrid word Meshtastic keeps its own sync word.
        assert_eq!(
            tx_syncword(cfg.main_syncword, protocol::MESHTASTIC, 0x2B),
            0x2B
        );
        // The slot survives the vault round trip.
        assert_eq!(
            MultiSfConfig::decode(&cfg.encode()).meshtastic_tx_slot,
            MAIN_TX_SLOT
        );
    }

    #[test]
    fn madrid_sends_meshtastic_on_sf7_and_raw_frames_on_their_tiers() {
        let madrid = MADRID.config;
        let tier = madrid.tx_tier().expect("a Meshtastic tier");
        assert_eq!((tier.sf, tier.syncword), (7, 0x2B));
        // RNode is the main tier (main SF, 0x12); MeshCore the SF8 side.
        assert_eq!(madrid.raw_tier(protocol::RNODE, None), Some((None, 0x12)));
        assert_eq!(
            madrid.raw_tier(protocol::MESHCORE, None),
            Some((Some(8), 0x12))
        );
        // Detectors: main RNode, SF6/SF7 Meshtastic, SF8 MeshCore.
        assert_eq!(madrid.protocol_for_detector(0), protocol::RNODE);
        assert_eq!(madrid.protocol_for_detector(1), protocol::MESHTASTIC);
        assert_eq!(madrid.protocol_for_detector(3), protocol::MESHCORE);
        assert_eq!(madrid.protocol_for_detector(4), protocol::NONE);
    }

    #[test]
    fn mctx_and_cr_live_in_the_reserved_bytes() {
        let mut cfg = MADRID.config;
        assert_eq!(cfg.cr_at(8, 5), Some(8));
        assert_eq!(cfg.cr_at(7, 5), None);
        assert_eq!(cfg.cr_at(5, 5), None);
        assert_eq!(cfg.meshcore_tx(), None);
        // MeshCore on the main tier and on SF8: AUTO takes main, as C++.
        cfg.main_protocol = protocol::DOUBLESHARED;
        assert_eq!(cfg.raw_tier(protocol::MESHCORE, None), Some((None, 0x12)));
        cfg.set_main_cr(14);
        cfg.set_meshcore_tx(Some(3));
        let cfg = MultiSfConfig::decode(&cfg.encode());
        assert_eq!(cfg.cr_at(5, 5), Some(14));
        assert_eq!(cfg.meshcore_tx(), Some(3));
        assert_eq!(
            cfg.raw_tier(protocol::MESHCORE, None),
            Some((Some(8), 0x12))
        );
        // RNode does not follow it.
        assert_eq!(cfg.raw_tier(protocol::RNODE, None), Some((None, 0x12)));
        // A tier without MeshCore, or bits that mean nothing: AUTO, no CR.
        let mut odd = cfg;
        odd.set_meshcore_tx(Some(1));
        assert_eq!(odd.raw_tier(protocol::MESHCORE, None), Some((None, 0x12)));
        odd.reserved = 0xFB;
        assert_eq!((odd.meshcore_tx(), odd.cr_at(5, 5)), (None, None));
        assert_eq!(validate(&odd, 5, 62.5), Ok(()));
        assert_eq!(cfg.tier_at(0, 5), Some(0));
        assert_eq!(cfg.tier_at(5, 5), Some(0));
        assert_eq!(cfg.tier_at(3, 5), Some(3));
        assert_eq!(cfg.tier_at(8, 5), Some(3));
        assert_eq!(cfg.tier_at(9, 5), None);
    }

    #[test]
    fn a_tx_channel_override_picks_its_meshtastic_side() {
        let madrid = MADRID.config;
        let mut channels = TierChannels::default();
        assert!(channels.set(2, 6));
        assert_eq!(
            madrid.tx_tier_for_channel(&channels, 2).map(|t| t.sf),
            Some(6)
        );
        // Other channels keep the TX slot; an override naming no
        // Meshtastic side (SF8 is MeshCore) falls back to it too.
        assert_eq!(
            madrid.tx_tier_for_channel(&channels, 0).map(|t| t.sf),
            Some(7)
        );
        assert!(channels.set(3, 8));
        assert_eq!(
            madrid.tx_tier_for_channel(&channels, 3).map(|t| t.sf),
            Some(7)
        );
    }

    #[test]
    fn without_tier_nothing_is_chosen_and_every_frame_is_meshtastic() {
        let mut off = MADRID.config;
        off.enabled = 0;
        assert!(off.tx_tier().is_none());
        assert!(off.raw_tier(protocol::RNODE, None).is_none());
        assert_eq!(off.protocol_for_detector(2), protocol::MESHTASTIC);
    }

    #[test]
    fn the_tx_slot_falls_back_to_the_first_meshtastic_side() {
        let mut madrid = MADRID.config;
        madrid.meshtastic_tx_slot = 2; // the MeshCore side
        assert_eq!(madrid.tx_tier().map(|t| t.sf), Some(6));
        madrid.meshtastic_tx_slot = NO_TX_SLOT;
        assert_eq!(madrid.tx_tier().map(|t| t.sf), Some(6));
        assert!(is_shared(protocol::DOUBLESHARED) && !is_shared(protocol::RNODE));
    }

    use super::*;

    #[test]
    fn madrid_bytes_match_the_cpp_struct() {
        let bytes = MADRID.config.encode();
        assert_eq!(
            bytes,
            [
                1, 2, 0x12, 0x7F, 3, 1, 0, //
                1, 6, 0x2B, 1, 0x7F, 0, //
                1, 7, 0x2B, 1, 0x7F, 0, //
                // CR 8 is ours; C++ leaves the byte 0.
                1, 8, 0x12, 3, 0x7F, 8,
            ]
        );
        assert_eq!(MultiSfConfig::decode(&bytes), MADRID.config);
    }

    #[test]
    fn presets_validate_on_their_own_link() {
        for preset in [MADRID, CATALONIA, EU868] {
            assert_eq!(validate(&preset.config, preset.sf, preset.bw_khz), Ok(()));
        }
        // Madrid on a SF6 main: SF6 side is not above the main SF.
        assert_eq!(
            validate(&MADRID.config, 6, 62.5),
            Err("side SF must be higher than the main SF")
        );
        // EU868: 3 sides on SF10 main.
        assert_eq!(
            validate(&EU868.config, 10, 250.0),
            Err("main SF >= 10 allows only 2 side detectors")
        );
    }

    #[test]
    fn validation_reasons() {
        let mut cfg = MADRID.config;
        cfg.side[2].sf = 10;
        assert_eq!(validate(&cfg, 5, 62.5), Err("SF spread must be <= 4"));
        let mut cfg = EU868.config;
        cfg.side[2].sf = 10;
        // 12 + 12 + 14 + 14 = 52; 52 x 500 kHz = 26000 < 32000.
        assert_eq!(validate(&cfg, 7, 500.0), Ok(()));
        let mut cfg = MADRID.config;
        cfg.meshtastic_tx_slot = 2;
        assert_eq!(
            validate(&cfg, 5, 62.5),
            Err("Meshtastic TX slot is not a Meshtastic tier")
        );
        cfg.enabled = 0;
        assert_eq!(validate(&cfg, 5, 62.5), Ok(()));
    }

    #[test]
    fn the_hybrid_word_is_never_sent() {
        // Catalonia's SF7 listens on 0x1B; each protocol goes out on its own.
        let sf7 = CATALONIA.config.side[1].syncword;
        assert_eq!(sf7, HYBRID_SYNCWORD);
        assert_eq!(tx_syncword(sf7, protocol::MESHCORE, 0x2B), 0x12);
        assert_eq!(tx_syncword(sf7, protocol::RNODE, 0x2B), 0x12);
        assert_eq!(tx_syncword(sf7, protocol::MESHTASTIC, 0x2B), 0x2B);
        // SETSYNCWORD: the operator's Meshtastic word.
        assert_eq!(tx_syncword(sf7, protocol::MESHTASTIC, 0x34), 0x34);
        // Any other tier word is sent as configured.
        let madrid = MADRID.config;
        assert_eq!(
            tx_syncword(madrid.main_syncword, protocol::RNODE, 0x2B),
            0x12
        );
        assert_eq!(
            tx_syncword(madrid.side[1].syncword, protocol::MESHTASTIC, 0x34),
            0x2B
        );
        assert_eq!(tx_syncword(0x12, protocol::MESHTASTIC, 0x2B), 0x12);
    }

    #[test]
    fn shared_tiers_and_tx_targets() {
        assert!(carries(protocol::TRIPLESHARED, protocol::MESHTASTIC));
        assert!(!carries(protocol::DOUBLESHARED, protocol::MESHTASTIC));
        assert_eq!(CATALONIA.config.meshtastic_side(7), Some((1, 7)));
        assert_eq!(CATALONIA.config.meshtastic_side(2), Some((1, 7)));
        assert_eq!(MADRID.config.meshtastic_side(3), None); // MeshCore side
        assert_eq!(MADRID.config.meshtastic_side(9), None);
        assert_eq!(parse_protocol("rns"), Some(protocol::RNODE));
        assert_eq!(parse_protocol("x"), None);
        assert_eq!(protocol_name(9), "NONE");
    }

    #[test]
    fn channel_overrides_round_trip_as_cpp_writes_them() {
        let mut channels = TierChannels::default();
        assert!(channels.set(2, 7));
        assert!(channels.set(0, 6));
        assert!(channels.set(2, 8)); // update in place
        assert_eq!(channels.len(), 2);
        let bytes = channels.encode();
        assert_eq!(&bytes[..12], &[2, 0, 0, 0, 2, 8, 0, 0, 0, 6, 0, 0]);
        assert_eq!(TierChannels::decode(&bytes, 8), channels);
        assert!(channels.clear(2));
        assert!(!channels.clear(2));
        assert_eq!(channels.find(0).map(|entry| entry.sf), Some(6));

        // Bad entries and an oversized count are dropped at load.
        let mut raw = [0u8; CHANNELS_LEN];
        raw[0] = 200;
        raw[4..8].copy_from_slice(&[9, 7, 0, 0]); // channel 9 >= 8
        raw[8..12].copy_from_slice(&[1, 13, 0, 0]); // SF13
        raw[12..16].copy_from_slice(&[3, 6, 0xAA, 0xAA]); // reserved dropped
        let loaded = TierChannels::decode(&raw, 8);
        assert_eq!(loaded.len(), 1);
        assert_eq!(&loaded.encode()[..8], &[1, 0, 0, 0, 3, 6, 0, 0]);
        for channel in 10..20 {
            channels.set(channel, 6);
        }
        assert_eq!(channels.len(), MAX_CHANNEL_OVERRIDES);
        assert!(!channels.set(100, 6));
        assert!(channels.set(0, 7)); // an existing one still updates
    }

    #[test]
    fn a_split_crosses_and_a_bridge_repeats_on_both() {
        let split = TierSplit::new(split_mode::SPLIT, 8, 5);
        assert_eq!(split.pair(), (5, 8));
        assert_eq!((split.targets(5), split.targets(8)), (8, 5));
        assert_eq!((split.targets(7), split.targets(0)), (0, 0));
        let bridge = TierSplit::new(split_mode::BRIDGE, 6, 7);
        assert_eq!((bridge.targets(6), bridge.targets(7)), (0x76, 0x76));
        assert_eq!(bridge.targets(5), 0);
        let keep = TierSplit::new(split_mode::KEEP, 7, 6);
        assert_eq!((keep.targets(6), keep.targets(7)), (6, 7));
        assert_eq!((keep.targets(8), keep.targets(0)), (0, 0));
        assert_eq!(TierSplit::NONE.targets(0), 0);
        let splits = TierSplits {
            meshtastic: bridge,
            meshcore: split,
        };
        assert_eq!(&splits.encode()[..5], &[2, 0x76, 1, 0x85, 0]);
        assert_eq!(TierSplits::decode(&splits.encode()), splits);
    }

    #[test]
    fn the_madtest_presets_fit_and_carry_what_they_split() {
        for number in 1..=4 {
            let preset = madtest(number).unwrap();
            assert_eq!(validate(&preset.config, preset.sf, preset.bw_khz), Ok(()));
            let mt = preset.splits.meshtastic;
            let mc = preset.splits.meshcore;
            assert_eq!(mt.mode != 0, number != 1);
            assert_eq!(mc.mode != 0, number != 2);
            if mt.mode != 0 {
                assert!(preset.config.split_fits(&mt, protocol::MESHTASTIC, 5));
            }
            if mc.mode != 0 {
                assert!(preset.config.split_fits(&mc, protocol::MESHCORE, 5));
            }
            assert_eq!(preset.config.meshcore_tx(), Some(3));
            // SF5: every protocol, all sent on 0x12.
            assert_eq!(preset.config.main_protocol, protocol::TRIPLESHARED);
            assert_eq!(preset.config.main_syncword, JENCORE_SYNCWORD);
            assert_eq!(tx_syncword(0x12, protocol::MESHTASTIC, 0x2B), 0x12);
            assert_eq!(preset.config.cr_at(8, 5), Some(8));
        }
        assert!(madtest(0).is_none() && madtest(5).is_none());
        // MADRID's RNode main carries no MeshCore.
        let mc = TierSplit::new(split_mode::SPLIT, 5, 8);
        assert!(!MADRID.config.split_fits(&mc, protocol::MESHCORE, 5));
    }
}
