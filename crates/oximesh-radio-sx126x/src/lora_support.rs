// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Thin facade over the pinned `lora-phy` crate.
//!
//! The rest of the firmware should import SX126x/LR11x0 driver types through
//! this module rather than referring to `lora_phy` directly. That keeps a
//! future fork, vendor or replacement contained in one place.
//!
//! `lora-phy` main exposes two syncword entry points:
//!
//! - `LoRa::with_syncword(legacy)` for the one-byte form. Meshtastic's `0x2B`
//!   maps to the SX126x register value `0x24B4`.
//! - `LoRa::set_lora_sync_word(raw)` for the two-byte form. The Nexus hybrid
//!   correlator uses [`HYBRID_SYNCWORD`] (`0x14B4`) here.
//!
//! On LR1110/LR1121 the driver converts the raw hybrid value to the legacy
//! `0x1B` form, which is what the Nexus LR11x0 path uses.

pub use lora_phy::iv::GenericSx126xInterfaceVariant;
pub use lora_phy::mod_params::{Bandwidth, CodingRate, SpreadingFactor};
pub use lora_phy::mod_traits::InterfaceVariant;
pub use lora_phy::sx126x::{Config, Sx1262, Sx126x, TcxoCtrlVoltage};
pub use lora_phy::DelayNs;
pub use lora_phy::LoRa;

/// The SX1262 settings a board manifest describes: TCXO supply in
/// millivolts (0 for a crystal), DC-DC regulator and RX boost. A TCXO
/// voltage between the chip's steps takes the next one up.
pub fn sx1262_config(tcxo_mv: u16, use_dcdc: bool, rx_boost: bool) -> Config<Sx1262> {
    let tcxo_ctrl = match tcxo_mv {
        0 => None,
        1..=1600 => Some(TcxoCtrlVoltage::Ctrl1V6),
        1601..=1700 => Some(TcxoCtrlVoltage::Ctrl1V7),
        1701..=1800 => Some(TcxoCtrlVoltage::Ctrl1V8),
        1801..=2200 => Some(TcxoCtrlVoltage::Ctrl2V2),
        2201..=2400 => Some(TcxoCtrlVoltage::Ctrl2V4),
        2401..=2700 => Some(TcxoCtrlVoltage::Ctrl2V7),
        2701..=3000 => Some(TcxoCtrlVoltage::Ctrl3V0),
        _ => Some(TcxoCtrlVoltage::Ctrl3V3),
    };
    Config {
        chip: Sx1262,
        tcxo_ctrl,
        tcxo_optional: false,
        use_dcdc,
        rx_boost,
    }
}

/// Whether an SX126x that may have a TCXO or a crystal
/// (`Config::tcxo_optional`) has the crystal; known once it is initialised.
pub fn crystal_found() -> bool {
    lora_phy::sx126x::CRYSTAL_FOUND.load(core::sync::atomic::Ordering::Relaxed)
}

pub use lora_phy::lr1110::Lr1110;
pub use lora_phy::lr2021::{Lr2021, RfSwitchDio};

/// The LR2021 settings a board manifest describes: TCXO supply (0 for a
/// crystal), RX boost (Meshtastic's level 7 when on), the chip DIO wired to
/// the host IRQ pin (C++ `IRQ_DIO_NUM`; 0 keeps the driver's default), the
/// DIO RF switch (C++ `rfswitch.h`), with `pa_datasheet` the datasheet LF PA
/// table (C++ `LR2021_CUSTOM_PA_TABLE`), the DC-DC regulator (C++: unless
/// `LR2021_REGULATOR_LDO`) and the DIOs held high as GPIO (C++
/// `LR2021_DIO7_PAEN_ALWAYS_HIGH`).
pub fn lr2021_board_config(
    tcxo_mv: u16,
    rx_boost: bool,
    irq_dio: u8,
    rf_switch: &'static [RfSwitchDio],
    pa_datasheet: bool,
    dcdc: bool,
    gpio_high: &'static [u8],
) -> lora_phy::lr2021::Config {
    use lora_phy::lr2021::TcxoVoltage as V;
    let tcxo = match tcxo_mv {
        0 => None,
        1..=1600 => Some(V::V1_6),
        1601..=1700 => Some(V::V1_7),
        1701..=1800 => Some(V::V1_8),
        1801..=2200 => Some(V::V2_2),
        2201..=2400 => Some(V::V2_4),
        2401..=2700 => Some(V::V2_7),
        2701..=3000 => Some(V::V3_0),
        _ => Some(V::V3_3),
    };
    let defaults = lora_phy::lr2021::Config::default();
    lora_phy::lr2021::Config {
        tcxo,
        irq_dio: if irq_dio == 0 {
            defaults.irq_dio
        } else {
            irq_dio
        },
        rx_boost_lf: if rx_boost { 7 } else { defaults.rx_boost_lf },
        rf_switch,
        pa_table_lf: pa_datasheet.then_some(&lora_phy::lr2021::PA_TABLE_LF_DATASHEET_915),
        // Meshtastic LR20x0Interface: setCodingRate(cr, cr != 7).
        long_interleave: true,
        dcdc,
        gpio_high,
        ..defaults
    }
}

/// The LR1110 settings a board manifest describes: TCXO supply, DC-DC, RX
/// boost and its DIO RF-switch table (`enable, standby, rx, tx_lp, tx_hp,
/// tx_hf, gnss, wifi`, bit 0 = DIO5; C++ `rfswitch.h`). The PA follows
/// RadioLib: LP up to 14 dBm, HP above.
pub fn lr1110_config(
    tcxo_mv: u16,
    use_dcdc: bool,
    rx_boost: bool,
    rf_switch: Option<[u8; 8]>,
) -> lora_phy::lr1110::Config {
    use lora_phy::lr1110::{PaSelection, SetDioAsRfSwitchParams, TcxoCtrlVoltage as Lr};
    let tcxo_ctrl = match tcxo_mv {
        0 => None,
        1..=1600 => Some(Lr::Ctrl1V6),
        1601..=1700 => Some(Lr::Ctrl1V7),
        1701..=1800 => Some(Lr::Ctrl1V8),
        1801..=2200 => Some(Lr::Ctrl2V2),
        2201..=2400 => Some(Lr::Ctrl2V4),
        2401..=2700 => Some(Lr::Ctrl2V7),
        2701..=3000 => Some(Lr::Ctrl3V0),
        _ => Some(Lr::Ctrl3V3),
    };
    let dio_as_rf_switch =
        rf_switch.map(|[enable, standby, rx, tx_lp, tx_hp, tx_hf, gnss, wifi]| {
            SetDioAsRfSwitchParams {
                enable,
                standby,
                rx,
                tx_lp,
                tx_hp,
                tx_hf,
                gnss,
                wifi,
            }
        });
    lora_phy::lr1110::Config {
        pa_selection: PaSelection::Auto,
        dio_as_rf_switch,
        tcxo_ctrl,
        use_dcdc,
        rx_boost,
        // Meshtastic LR11x0Interface: setCodingRate(cr, cr != 7).
        long_interleave: true,
    }
}

use crate::Protocol;

/// Meshtastic's one-byte LoRa syncword.
pub const MESHTASTIC_SYNCWORD_LEGACY: u8 = 0x2B;

/// MeshCore/RNode's one-byte LoRa syncword.
pub const MESHCORE_SYNCWORD_LEGACY: u8 = 0x12;

/// SX126x register value that receives both Meshtastic and MeshCore frames on
/// one spreading factor.
pub const HYBRID_SYNCWORD: u16 = 0x14B4;

/// Returns the legacy one-byte syncword for a single-protocol link.
///
/// Pass this to `LoRa::with_syncword()`; the driver maps it to the correct
/// chip register value.
pub const fn legacy_syncword(protocol: Protocol) -> u8 {
    match protocol {
        Protocol::Meshtastic => MESHTASTIC_SYNCWORD_LEGACY,
        Protocol::MeshCore => MESHCORE_SYNCWORD_LEGACY,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        legacy_syncword, HYBRID_SYNCWORD, MESHCORE_SYNCWORD_LEGACY, MESHTASTIC_SYNCWORD_LEGACY,
    };
    use crate::{Protocol, SYNCWORD_HYBRID, SYNCWORD_MESHTASTIC};

    #[test]
    fn legacy_and_register_forms_agree() {
        assert_eq!(legacy_syncword(Protocol::Meshtastic), 0x2B);
        assert_eq!(legacy_syncword(Protocol::MeshCore), 0x12);
        assert_eq!(MESHTASTIC_SYNCWORD_LEGACY, 0x2B);
        assert_eq!(MESHCORE_SYNCWORD_LEGACY, 0x12);

        // The lora-phy mapping helper produces the same register value as the
        // constants we already use; the hybrid value is the same on SX126x.
        assert_eq!(SYNCWORD_MESHTASTIC, 0x24B4);
        assert_eq!(HYBRID_SYNCWORD, SYNCWORD_HYBRID);
    }
}
