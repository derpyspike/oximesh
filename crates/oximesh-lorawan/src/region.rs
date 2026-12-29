// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The regions whose channels the network hands out (RP002). US915, AU915
//! and CN470 work with fixed channel blocks and are not here; AS923 and
//! KR920 want to listen before they talk.

/// The LoRa parameters of one transmission; always coding rate 4/5.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    /// Carrier in hertz.
    pub frequency_hz: u32,
    /// Spreading factor.
    pub spreading_factor: u8,
    /// Bandwidth in hertz.
    pub bandwidth_hz: u32,
}

/// A LoRaWAN region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    /// Europe, 863 to 870 MHz.
    Eu868,
    /// Europe, 433 MHz.
    Eu433,
    /// India, 865 to 867 MHz.
    In865,
    /// Spain, 915 to 919.4 MHz: our own plan, no standard. The limits are
    /// those of the CNAF, see `docs/esp915.md`. Not for other countries.
    Esp915,
}

impl Region {
    /// The channels every device knows; it joins on the first three.
    pub const fn channels(self) -> &'static [u32] {
        match self {
            Self::Eu868 => &[868_100_000, 868_300_000, 868_500_000],
            Self::Eu433 => &[433_175_000, 433_375_000, 433_575_000],
            Self::In865 => &[865_062_500, 865_402_500, 865_985_000],
            Self::Esp915 => &[
                916_600_000,
                916_800_000,
                917_000_000,
                917_400_000,
                917_600_000,
                918_600_000,
                918_800_000,
            ],
        }
    }

    /// Frequency and data rate of the second receive window.
    pub const fn rx2(self) -> (u32, u8) {
        match self {
            Self::Eu868 => (869_525_000, 0),
            Self::Eu433 => (434_665_000, 0),
            Self::In865 => (866_550_000, 2),
            Self::Esp915 => (918_800_000, 0),
        }
    }

    /// True when a channel may be there.
    pub const fn contains(self, frequency_hz: u32) -> bool {
        let (low, high) = match self {
            Self::Eu868 => (863_000_000, 870_000_000),
            Self::Eu433 => (433_050_000, 434_790_000),
            Self::In865 => (865_000_000, 867_000_000),
            // 125 kHz stay inside with their whole width.
            Self::Esp915 => (915_062_500, 919_337_500),
        };
        frequency_hz >= low && frequency_hz <= high
    }

    /// True where a device whose power the network controls may send with
    /// more power and longer: 917.3 to 917.7 and 918.5 to 918.9 MHz.
    pub const fn is_strong(self, frequency_hz: u32) -> bool {
        matches!(self, Self::Esp915)
            && matches!(
                frequency_hz,
                917_362_500..=917_637_500 | 918_562_500..=918_837_500
            )
    }

    /// Full power at the radio, with a 2 dBi antenna in mind.
    pub const fn power_dbm(self, strong: bool) -> i8 {
        match self {
            Self::Esp915 if strong => 27,
            Self::Eu868 | Self::Esp915 => 14,
            Self::Eu433 => 10,
            Self::In865 => 20,
        }
    }

    /// How many steps of 2 dB the network may take the power down. In Spain
    /// it has to come down from 500 mW to 5.
    pub(crate) const fn power_steps(self) -> u8 {
        match self {
            Self::Esp915 => 10,
            _ => 7,
        }
    }

    /// The power step a session starts with: about 25 mW in Spain, until the
    /// network knows how well it hears us.
    pub(crate) const fn first_power_step(self) -> u8 {
        match self {
            Self::Esp915 => 7,
            _ => 0,
        }
    }

    /// The share of the time we may send, as one in so many; 1 is no limit.
    pub const fn duty_cycle(self, strong: bool) -> u32 {
        match self {
            Self::Esp915 if strong => 40,
            Self::Eu868 | Self::Eu433 | Self::Esp915 => 100,
            Self::In865 => 1,
        }
    }

    /// The link of a data rate; `None` for one we cannot send.
    pub const fn link(self, data_rate: u8, frequency_hz: u32) -> Option<Link> {
        let (spreading_factor, bandwidth_hz) = match (self, data_rate) {
            (_, 0..=5) => (12 - data_rate, 125_000),
            (Self::Eu868 | Self::Eu433, 6) => (7, 250_000),
            _ => return None,
        };
        Some(Link {
            frequency_hz,
            spreading_factor,
            bandwidth_hz,
        })
    }

    /// The most bytes of payload and MAC answers together.
    pub const fn max_payload(self, data_rate: u8) -> usize {
        match data_rate {
            0..=2 => 51,
            3 => 115,
            _ => 222,
        }
    }
}
