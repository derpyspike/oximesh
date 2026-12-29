// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Radio traits and shared configuration.
//!
//! This crate deliberately knows nothing about SX126x registers, Meshtastic or
//! MeshCore. It defines the small vocabulary the rest of the firmware uses:
//! a modulation configuration, transmit/receive metadata and an async radio
//! interface.
//!
//! Implementations live in `oximesh-radio-sx126x`, future `oximesh-radio-lr2021`, and
//! later `oximesh-radio-sx128x`. The single-radio-owner rule is described in
//! `docs/adr/0003-radio-ownership.md`.
//!
//! The trait uses `async fn`, which is enough because the firmware only ever
//! uses static dispatch. It is not object-safe and does not need to be.

#![no_std]
#![allow(async_fn_in_trait)]

/// Meshtastic's two-byte SX126x LoRa syncword register value.
pub const MESHTASTIC_LORA_SYNCWORD: u16 = 0x24B4;

/// RadioLib `SX126x::setSyncWord(byte)`: the two-byte register value for a
/// single-byte LoRa sync word (0x2B gives 0x24B4).
pub const fn lora_sync_register(byte: u8) -> u16 {
    (((byte & 0xF0) | 0x04) as u16) << 8 | (((byte & 0x0F) << 4) | 0x04) as u16
}

/// An LR2021 multi-SF side detector (Nexus TIER): frames at another SF,
/// heard alongside the main one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SideDetector {
    /// Spreading factor, above the main one.
    pub spreading_factor: u8,
    /// Single-byte LoRa sync word (0x2B for Meshtastic).
    pub sync_byte: u8,
}

/// Radio hardware settings that are not part of a modulation configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RadioConfig {
    /// Whether the board has a TCXO controlled by the radio's DIO3 pin.
    pub tcxo: bool,
    /// Whether the board wires the radio's DIO2 pin to an RF switch.
    pub dio2_as_rf_switch: bool,
    /// Whether the board uses the radio's DC-DC regulator.
    pub use_dcdc: bool,
    /// Whether to enable the receiver's boost mode.
    pub rx_boost: bool,
    /// External front-end power/enable lines, if the board has them.
    pub frontend: Frontend,
}

impl Default for RadioConfig {
    fn default() -> Self {
        Self {
            tcxo: true,
            dio2_as_rf_switch: false,
            use_dcdc: true,
            rx_boost: true,
            frontend: Frontend::Direct,
        }
    }
}

/// Set while `lora.fem_lna_mode` is DISABLED: a front end with a switchable
/// LNA (Heltec V4.3 KCT8103L) then receives through its bypass (C++
/// `LoRaFEMInterface::setLNAEnable(false)`). The node keeps it in step with
/// the config; the board's front-end driver reads it on every switch to RX.
pub static FEM_LNA_BYPASS: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Board-specific RF front-end control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frontend {
    /// The radio drives the antenna switch directly.
    Direct,
    /// Heltec V4's GC1109/KCT8103L front end, controlled by board GPIOs.
    Gc1109Kct8103l,
}

/// LoRa modulation parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoRaParams {
    /// Spreading factor, normally 5 through 12.
    pub spreading_factor: u8,
    /// Bandwidth in hertz. Fractional values such as 62500 are representable.
    pub bandwidth_hz: u32,
    /// Coding rate denominator, normally 5 through 8.
    pub coding_rate: u8,
}

/// GFSK/FSK modulation parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GfskParams {
    /// Bit rate in bits per second.
    pub bitrate_bps: u32,
    /// Frequency deviation in hertz.
    pub frequency_deviation_hz: u32,
    /// Receiver bandwidth in hertz.
    pub rx_bandwidth_hz: u32,
    /// Gaussian pulse shaping.
    pub pulse_shape: GfskPulseShape,
}

/// GFSK pulse shaping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GfskPulseShape {
    /// No Gaussian filter.
    None,
    /// BT = 0.3.
    Bt0_3,
    /// BT = 0.5.
    Bt0_5,
    /// BT = 1.0.
    Bt1_0,
}

/// FLRC modulation parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlrcParams {
    /// Bit rate in bits per second.
    pub bitrate_bps: u32,
    /// Forward error correction rate.
    pub coding_rate: FlrcCodingRate,
    /// Gaussian filter BT product.
    pub bt: FlrcBt,
}

/// FLRC coding rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlrcCodingRate {
    /// 1/2.
    Half,
    /// 3/4.
    ThreeQuarter,
    /// Uncoded.
    One,
}

/// FLRC Gaussian filter (C++ `SETFLRC` bt 0, 1, 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlrcBt {
    /// Filter disabled.
    Off,
    /// BT = 0.3.
    Bt0_3,
    /// BT = 0.5.
    Bt0_5,
}

/// One of the modems a radio can run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modulation {
    /// LoRa.
    Lora(LoRaParams),
    /// GFSK/FSK.
    Gfsk(GfskParams),
    /// FLRC.
    Flrc(FlrcParams),
    /// ADS-B receive on 1090 MHz (the LR2021's OOK detector): receive only,
    /// frames of 11 data bytes whose parity the chip has checked.
    Adsb,
}

/// The sync word used by the active modem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncWord {
    /// LoRa two-byte register value.
    Lora(u16),
    /// GFSK sync word.
    Gfsk(u32),
    /// FLRC sync word.
    Flrc(u32),
    /// None: the ADS-B receiver's detector looks for the preamble instead.
    None,
}

/// Preamble length. LoRa counts symbols; FSK/FLRC count bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preamble {
    /// LoRa preamble length in symbols.
    LoraSymbols(u16),
    /// FSK/FLRC preamble length in bits.
    Bits(u16),
}

/// Packet framing shared by the modems that use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketConfig {
    /// Explicit length/header mode.
    pub explicit_header: bool,
    /// Hardware CRC enabled.
    pub crc: bool,
    /// Inverted I/Q (LoRa).
    pub invert_iq: bool,
    /// Fixed payload length for FSK/FLRC, when not variable.
    pub fixed_length: Option<u16>,
    /// LoRa low data rate optimisation: `None` lets the driver pick
    /// (Semtech's rule, as RadioLib and Meshtastic), `Some` forces it for a
    /// peer with its own rule (RNode).
    pub ldro: Option<bool>,
    /// LR2021 LoRa sending: the exact coding rate and interleaver, in place
    /// of the link's `coding_rate`. `None`: that one, as the driver sends it.
    pub tx_coding: Option<TxCoding>,
}

/// An LR2021's LoRa coding rates for sending, in `TIER CR` numbers: 5..=8
/// 4/5 to 4/8 with the normal interleaver; 9, 10 and 12 4/5, 4/6 and 4/8
/// with the long one (there is no long 4/7, so no 11); 13 and 14
/// convolutional 4/6 and 4/8, which only LR20xx chips decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TxCoding(u8);

impl TxCoding {
    /// The rate `TIER CR` calls `number`.
    pub const fn new(number: u8) -> Option<Self> {
        match number {
            5..=10 | 12..=14 => Some(Self(number)),
            _ => None,
        }
    }

    /// Its `TIER CR` number.
    pub const fn number(self) -> u8 {
        self.0
    }

    /// The chip's value (LR2021 datasheet Table 9-4).
    pub const fn chip_value(self) -> u8 {
        match self.0 {
            // No long 4/7: the chip's numbers close the gap.
            12..=14 => self.0 - 5,
            number => number - 4,
        }
    }

    /// The plain denominator of the same rate, 5..=8. Its air time is counted
    /// with it too.
    pub const fn denominator(self) -> u8 {
        match self.0 {
            5..=8 => self.0,
            13 => 6,
            14 => 8,
            number => number - 4,
        }
    }
}

impl PacketConfig {
    /// Meshtastic-style explicit-header, CRC-enabled framing.
    pub const fn lora() -> Self {
        Self {
            explicit_header: true,
            crc: true,
            invert_iq: false,
            fixed_length: None,
            ldro: None,
            tx_coding: None,
        }
    }
}

/// Complete link configuration for one operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkConfig {
    /// Carrier frequency in hertz.
    pub frequency_hz: u32,
    /// Active modem and its modulation parameters.
    pub modulation: Modulation,
    /// Sync word for the active modem.
    pub sync_word: SyncWord,
    /// Preamble length.
    pub preamble: Preamble,
    /// Packet framing.
    pub packet: PacketConfig,
}

impl LinkConfig {
    /// Builds a Meshtastic-style LoRa link.
    pub const fn lora(
        frequency_hz: u32,
        params: LoRaParams,
        sync_word: u16,
        preamble_len: u16,
    ) -> Self {
        Self {
            frequency_hz,
            modulation: Modulation::Lora(params),
            sync_word: SyncWord::Lora(sync_word),
            preamble: Preamble::LoraSymbols(preamble_len),
            packet: PacketConfig::lora(),
        }
    }

    /// The link with the coding rate `TIER CR` calls `number`: 5 to 8 are the
    /// plain ones, the others only an LR2021 sends ([`TxCoding`]).
    pub const fn with_coding_number(mut self, number: u8) -> Self {
        if let (Modulation::Lora(params), Some(coding)) =
            (&mut self.modulation, TxCoding::new(number))
        {
            params.coding_rate = coding.denominator();
            self.packet.tx_coding = if number > 8 { Some(coding) } else { None };
        }
        self
    }

    /// Its coding rate as [`Self::with_coding_number`] takes it.
    pub const fn coding_number(&self) -> Option<u8> {
        match self.packet.tx_coding {
            Some(coding) => Some(coding.number()),
            None => self.coding_rate(),
        }
    }

    /// LoRa parameters, when this link uses LoRa.
    pub const fn lora_params(&self) -> Option<LoRaParams> {
        match self.modulation {
            Modulation::Lora(params) => Some(params),
            _ => None,
        }
    }

    /// LoRa spreading factor, when this link uses LoRa.
    pub const fn spreading_factor(&self) -> Option<u8> {
        match self.lora_params() {
            Some(params) => Some(params.spreading_factor),
            None => None,
        }
    }

    /// LoRa bandwidth in hertz, when this link uses LoRa.
    pub const fn bandwidth_hz(&self) -> Option<u32> {
        match self.lora_params() {
            Some(params) => Some(params.bandwidth_hz),
            None => None,
        }
    }

    /// LoRa coding-rate denominator, when this link uses LoRa.
    pub const fn coding_rate(&self) -> Option<u8> {
        match self.lora_params() {
            Some(params) => Some(params.coding_rate),
            None => None,
        }
    }

    /// LoRa sync word, when this link uses LoRa.
    pub const fn lora_sync_word(&self) -> Option<u16> {
        match self.sync_word {
            SyncWord::Lora(word) => Some(word),
            _ => None,
        }
    }
}

/// Largest frame the radio path carries: 511 bytes, an LR2021's FLRC packet
/// (FIFO streaming), in builds that can have an LR2021 (`long-frames`); 255
/// otherwise, every other modem's limit. Only frames over 255 bytes use it:
/// IP frames on FLRC (Jenny, 2026-12-19).
pub const MAX_FRAME: usize = if cfg!(feature = "long-frames") {
    511
} else {
    255
};

/// A transmit request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TxRequest {
    /// Link parameters for this transmission.
    pub link: LinkConfig,
    /// Transmit power in dBm.
    pub power_dbm: i8,
}

/// Metadata returned with a received frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RxInfo {
    /// Number of bytes written into the caller's buffer.
    pub len: usize,
    /// RSSI in dBm.
    pub rssi_dbm: i16,
    /// SNR in quarter-decibels, when the modem reports it.
    pub snr_q4: Option<i16>,
    /// Carrier frequency error in hertz, when the chip exposes it.
    pub frequency_error_hz: Option<i32>,
    /// RX coding rate or denominator, when the chip exposes it.
    pub coding_rate: Option<u8>,
    /// Received bit rate for FSK/FLRC, when known.
    pub bitrate_bps: Option<u32>,
    /// Raw syncword value the packet was received with.
    pub sync_word: SyncWord,
    /// Carrier frequency in hertz.
    pub frequency_hz: u32,
    /// Spreading factor, when the modem is LoRa.
    pub spreading_factor: Option<u8>,
    /// The detector that caught it: 0 the main one, 1..=3 an LR2021 side
    /// detector (then `spreading_factor` and `sync_word` are the side's).
    pub detector: u8,
    /// The LoRa header said that the payload has no CRC, so nothing checked
    /// it. False when the chip does not tell.
    pub no_crc: bool,
}

/// Modems a driver supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RadioCaps {
    /// LoRa support.
    pub lora: bool,
    /// GFSK/FSK support.
    pub gfsk: bool,
    /// FLRC support.
    pub flrc: bool,
    /// ADS-B receive support.
    pub adsb: bool,
    /// LR20xx convolutional coding rates for sending.
    pub convolutional: bool,
    /// Frequency-error reporting.
    pub frequency_error: bool,
    /// Received coding-rate reporting.
    pub rx_coding_rate: bool,
}

impl RadioCaps {
    /// Caps for a basic LoRa-only driver.
    pub const LORA_ONLY: Self = Self {
        lora: true,
        gfsk: false,
        flrc: false,
        adsb: false,
        convolutional: false,
        frequency_error: false,
        rx_coding_rate: false,
    };
}

/// Common radio errors.
///
/// Drivers may add detail behind these variants, but the firmware needs a
/// small vocabulary it can log and display consistently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioError {
    /// The radio is busy with another operation.
    Busy,
    /// The requested configuration is not valid for this radio.
    InvalidConfiguration,
    /// The operation timed out.
    Timeout,
    /// The SPI or GPIO transaction failed.
    Bus,
    /// The requested feature is not supported by this driver or chip.
    Unsupported,
    /// The caller's receive buffer is too small.
    BufferTooSmall,
    /// A received frame failed its header or payload CRC.
    Corrupt,
    /// The chip did not finish an operation in time (no interrupt, or BUSY
    /// held): it needs [`Radio::recover`].
    Stuck,
}

/// The chip's operating mode from a status read (C++ `readChipState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipMode {
    /// Standby (RC or crystal).
    Standby,
    /// Frequency synthesiser on, between standby and RX/TX.
    Synth,
    /// Receiving.
    Rx,
    /// Transmitting.
    Tx,
    /// A status the driver could not map.
    Unknown,
}

/// Counters of radio-transport trouble, for the logs.
pub mod health {
    use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

    static BUSY_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
    static DRIVER_ERROR_NAME: AtomicPtr<&'static str> = AtomicPtr::new(core::ptr::null_mut());
    static DRIVER_ERROR_DETAIL: AtomicU32 = AtomicU32::new(0);

    /// The driver's own error behind the last failure (`RadioError` folds
    /// a dozen of them into `Bus`), with its value (a status byte, a size).
    pub fn note_driver_error(name: &'static &'static str, detail: u32) {
        DRIVER_ERROR_DETAIL.store(detail, Ordering::Relaxed);
        DRIVER_ERROR_NAME.store(
            name as *const &'static str as *mut &'static str,
            Ordering::Relaxed,
        );
    }

    /// The last driver error noted, if any.
    pub fn last_driver_error() -> Option<(&'static str, u32)> {
        let name = DRIVER_ERROR_NAME.load(Ordering::Relaxed);
        if name.is_null() {
            return None;
        }
        // SAFETY: only `note_driver_error` stores here, always a `&'static`.
        let name = unsafe { *name };
        Some((name, DRIVER_ERROR_DETAIL.load(Ordering::Relaxed)))
    }

    /// A BUSY wait ran out (the chip held BUSY).
    pub fn note_busy_timeout() {
        BUSY_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
    }

    /// BUSY waits that ran out since boot.
    pub fn busy_timeouts() -> u32 {
        BUSY_TIMEOUTS.load(Ordering::Relaxed)
    }
}

/// Async radio interface, interrupt driven.
///
/// A driver owns its SPI, GPIO and IRQ plumbing. The upper layers only speak
/// this vocabulary, which keeps persona logic free of chip registers.
///
/// **Cancellation:** only [`Radio::wait_irq`] may be raced (`select`) or
/// timed out: it waits on the interrupt pin and nothing else. Every other
/// method talks SPI and must run to completion; dropping one mid-transfer
/// leaves the chip mid-command. Operations bound their own waits and return
/// [`RadioError::Stuck`] when the chip does not answer.
pub trait Radio {
    /// Driver-specific error type.
    type Error;

    /// Returns the modems and metadata this driver can provide.
    fn capabilities(&self) -> RadioCaps;

    /// Applies board-level radio settings.
    async fn configure(&mut self, config: &RadioConfig) -> Result<(), Self::Error>;

    /// Applies the modulation parameters for the next operation.
    async fn set_link(&mut self, link: &LinkConfig) -> Result<(), Self::Error>;

    /// Transmits one frame, waiting at most `timeout_ms` for it to finish.
    async fn transmit(
        &mut self,
        frame: &[u8],
        request: &TxRequest,
        timeout_ms: u32,
    ) -> Result<(), Self::Error>;

    /// Starts a continuous receive on the current link. Each interrupt is
    /// then handled with [`Radio::service_receive`].
    async fn start_receive(&mut self) -> Result<(), Self::Error>;

    /// True while a receive started by [`Radio::start_receive`] is still
    /// armed (any other operation ends it).
    fn receiving(&self) -> bool;

    /// Waits for the radio's interrupt line. The only cancel-safe method.
    async fn wait_irq(&mut self) -> Result<(), Self::Error>;

    /// Handles one interrupt of the armed receive: `Ok(Some(info))` a frame
    /// was read into `buffer`; `Ok(None)` nothing final yet (preamble,
    /// header) and the receive goes on; `Err(Corrupt)` a damaged frame.
    async fn service_receive(&mut self, buffer: &mut [u8]) -> Result<Option<RxInfo>, Self::Error>;

    /// After [`Radio::service_receive`] said `Ok(None)`: the frame arriving
    /// has shown its header, so it is one we can read and it will end.
    fn header_seen(&self) -> bool {
        false
    }

    /// Runs CAD and, on activity, receives the frame for at most
    /// `timeout_ms`.
    ///
    /// Returns `Ok(None)` when the channel was clear and the caller may
    /// transmit, `Ok(Some(info))` when CAD found a frame and it was read
    /// into `buffer`, `Err(Timeout)` when CAD heard activity but no frame
    /// arrived. Drivers that cannot hand off return `RadioError::Unsupported`.
    async fn receive_after_cad(
        &mut self,
        buffer: &mut [u8],
        timeout_ms: u32,
    ) -> Result<Option<RxInfo>, Self::Error>;

    /// Puts the radio into its lowest-power state.
    async fn sleep(&mut self) -> Result<(), Self::Error>;

    /// Hardware-resets the chip and sets it up again from scratch (C++
    /// `reinitChip`), for a chip that stopped answering.
    async fn recover(&mut self) -> Result<(), Self::Error>;

    /// The instantaneous RSSI in dBm while receiving (C++
    /// `getCurrentRSSI`); `None` when the driver cannot read it.
    async fn instant_rssi(&mut self) -> Result<Option<i16>, Self::Error> {
        Ok(None)
    }

    /// LR20xx only: every LoRa packet from now on goes out with the raw
    /// coding rate 8 (long interleaver + convolutional 4/6) or 9 (4/8); 0
    /// is the link's own again. `Ok(false)`: this radio has none.
    async fn set_convolutional(&mut self, raw: u8) -> Result<bool, Self::Error> {
        Ok(raw == 0)
    }

    /// Sets the LR2021 multi-SF side detectors (at most 3; empty clears),
    /// from the next receive on. `Ok(false)`: this radio has none. A table
    /// the chip cannot take at the current link is an error.
    async fn set_side_detectors(&mut self, _sides: &[SideDetector]) -> Result<bool, Self::Error> {
        Ok(false)
    }

    /// The chip's mode from a status read; `None` when the driver cannot
    /// read it.
    async fn chip_mode(&mut self) -> Result<Option<ChipMode>, Self::Error> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::{LoRaParams, Modulation, RadioCaps, SyncWord, TxCoding};

    #[test]
    fn tx_coding_numbers_map_to_the_chips_values() {
        let of = |number| TxCoding::new(number).map(|cr| (cr.chip_value(), cr.denominator()));
        let expected = [
            (4, None),
            (5, Some((1, 5))),
            (6, Some((2, 6))),
            (7, Some((3, 7))),
            (8, Some((4, 8))),
            (9, Some((5, 5))),
            (10, Some((6, 6))),
            (11, None),
            (12, Some((7, 8))),
            (13, Some((8, 6))),
            (14, Some((9, 8))),
            (15, None),
        ];
        for (number, values) in expected {
            assert_eq!(of(number), values, "CR{number}");
        }
    }

    #[test]
    fn default_radio_config_matches_a_direct_sx1262_board() {
        let config = super::RadioConfig::default();

        assert!(config.tcxo);
        assert!(!config.dio2_as_rf_switch);
        assert!(config.use_dcdc);
        assert!(config.rx_boost);
        assert_eq!(config.frontend, super::Frontend::Direct);
    }

    #[test]
    fn link_config_keeps_the_raw_syncword() {
        let link = super::LinkConfig::lora(
            869_525_000,
            LoRaParams {
                spreading_factor: 7,
                bandwidth_hz: 125_000,
                coding_rate: 5,
            },
            0x24B4,
            16,
        );

        assert_eq!(link.lora_sync_word(), Some(0x24B4));
        assert_eq!(link.sync_word, SyncWord::Lora(0x24B4));
        assert_eq!(link.spreading_factor(), Some(7));
        assert_eq!(link.bandwidth_hz(), Some(125_000));
        assert_eq!(link.coding_rate(), Some(5));
        assert!(matches!(link.modulation, Modulation::Lora(_)));
    }

    #[test]
    fn lora_only_caps_do_not_claim_fsk_or_flrc() {
        let caps = RadioCaps::LORA_ONLY;
        assert!(caps.lora);
        assert!(!caps.gfsk);
        assert!(!caps.flrc);
    }
}
