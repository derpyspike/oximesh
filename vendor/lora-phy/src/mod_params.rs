use lora_modulation::BaseBandModulationParams;
pub use lora_modulation::{Bandwidth, CodingRate, SpreadingFactor};

/// Errors types reported during LoRa physical layer processing
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, PartialEq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
#[allow(missing_docs)]
pub enum RadioError {
    SPI,
    Reset,
    RfSwitchRx,
    RfSwitchTx,
    Busy,
    Irq,
    DIO1,
    InvalidConfiguration,
    InvalidRadioMode,
    InvalidSyncWord,
    OpError(u8),
    InvalidBaseAddress(usize, usize),
    PayloadSizeUnexpected(usize),
    PayloadSizeMismatch(usize, usize),
    UnavailableSpreadingFactor,
    UnavailableBandwidth,
    InvalidBandwidthForFrequency,
    InvalidSF6ExplicitHeaderRequest,
    InvalidOutputPowerForFrequency,
    TransmitTimeout,
    ReceiveTimeout,
    /// A frame was received and its payload CRC failed: the bytes in the
    /// buffer are not what was sent.
    CrcError,
    /// A frame's header failed its CRC: nothing was received.
    HeaderError,
    DutyCycleUnsupported,
    TimedSingleRxUnsupported,
    RngUnsupported,
    /// The chip changed its set-up and wants a reset and another init.
    ResetNeeded,
}

/// Received signal strength in units of 0.25 dBm.
///
/// Holds what the chip reports without rounding: 0.5 dB steps on sx126x and lr1110, 1 dB steps
/// on sx127x (0.25 dB below 0 dB SNR, where the SNR term enters the RSSI formula).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct Rssi(i16);

impl Rssi {
    /// Creates a value from units of 0.25 dBm.
    pub const fn from_quarter_dbm(quarter_dbm: i16) -> Self {
        Self(quarter_dbm)
    }

    /// RSSI in units of 0.25 dBm.
    pub const fn quarter_dbm(self) -> i16 {
        self.0
    }

    /// RSSI in whole dBm, rounded down (the value `PacketStatus::rssi` held before).
    pub const fn dbm(self) -> i16 {
        self.0 >> 2
    }
}

/// Signal-to-noise ratio in units of 0.25 dB, as the chips report it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct Snr(i16);

impl Snr {
    /// Creates a value from units of 0.25 dB.
    pub const fn from_quarter_db(quarter_db: i16) -> Self {
        Self(quarter_db)
    }

    /// SNR in units of 0.25 dB.
    pub const fn quarter_db(self) -> i16 {
        self.0
    }

    /// SNR in whole dB, rounded to nearest with halves rounded up, as the Semtech sx126x and
    /// lr11xx drivers do.
    pub const fn db(self) -> i16 {
        (self.0 + 2) >> 2
    }
}

/// One LR2021 multi-SF side detector: frames at another spreading factor,
/// heard alongside the main one (Nexus TIER)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct SideDetector {
    /// Spreading factor, above the main one
    pub spreading_factor: u8,
    /// Single-byte LoRa sync word (0x2B for Meshtastic)
    pub sync_word: u8,
}

/// FLRC coding rate (LR2021)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub enum FlrcCodingRate {
    /// 1/2
    Half,
    /// 3/4
    ThreeQuarters,
    /// Uncoded
    Uncoded,
}

/// FLRC pulse shaping (LR2021)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub enum FlrcShaping {
    /// No filter
    None,
    /// Gaussian, BT = 0.3
    Bt0_3,
    /// Gaussian, BT = 0.5
    Bt0_5,
}

/// FLRC settings: while a chip runs FLRC, its modulation and packet
/// parameter calls program FLRC and the LoRa fields in them are ignored
/// (frequency and payload length still apply)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct FlrcParams {
    /// Bit rate in kbps: 260, 325, 520, 650, 1040, 1300, 2080 or 2600
    pub bitrate_kbps: u16,
    /// Coding rate
    pub coding_rate: FlrcCodingRate,
    /// Pulse shaping
    pub shaping: FlrcShaping,
    /// Preamble in bits: 4..=64, a multiple of 4
    pub preamble_bits: u16,
    /// 32-bit sync word
    pub sync_word: u32,
}

/// GFSK settings (SX126x, LR2021): while a chip runs GFSK, its modulation
/// and packet parameter calls program GFSK and the LoRa fields in them are
/// ignored (frequency and payload length still apply). Everything else is
/// one wire format for every chip, Nexus's: no pulse shaping, no whitening,
/// a length byte, and CRC-16 with [`GFSK_CRC_INIT`] and [`GFSK_CRC_POLY`],
/// inverted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct GfskParams {
    /// Bit rate in bit/s
    pub bitrate_bps: u32,
    /// Frequency deviation in Hz
    pub deviation_hz: u32,
    /// Receive bandwidth in Hz; the chip takes its next wider filter
    pub rx_bandwidth_hz: u32,
    /// Preamble in bits, at least 16
    pub preamble_bits: u16,
    /// 32-bit sync word
    pub sync_word: u32,
}

/// GFSK CRC-16 start value (Nexus `setCRC(2, 0x1D0F, 0x1021, true)`)
pub const GFSK_CRC_INIT: u16 = 0x1D0F;
/// GFSK CRC-16 polynomial
pub const GFSK_CRC_POLY: u16 = 0x1021;
/// Preamble bits a GFSK receiver must see before it looks for the sync word:
/// half of the shortest preamble sent, so it may miss the start.
pub const GFSK_PREAMBLE_DETECT_BITS: u8 = 16;

/// Status for a received packet
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct PacketStatus {
    /// Packet RSSI.
    pub rssi: Rssi,
    /// Packet SNR.
    pub snr: Snr,
}

/// The state of the radio
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub enum RadioMode {
    /// Sleep mode
    Sleep,
    /// Standby mode
    Standby,
    /// Frequency synthesis mode
    FrequencySynthesis,
    /// Transmit (TX) mode
    Transmit,
    /// Receive (RX) mode
    Receive(RxMode),
    /// Listen mode
    Listen,
    /// Channel activity detection (CAD) mode
    ChannelActivityDetection,
}

impl From<RxMode> for RadioMode {
    fn from(rx_mode: RxMode) -> Self {
        RadioMode::Receive(rx_mode)
    }
}

/// Listening mode for LoRaWAN packet detection/reception
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub enum RxMode {
    /// Single shot Rx Mode to listen until packet preamble is detected or RxTimeout occurs.
    /// The device will stay in RX Mode until a packet is received.
    /// Preamble length as symbols is configured via following registers:
    /// * sx126x: uses `SetLoRaSymbNumTimeout(0 < n < 255)` + `SetStopRxTimerOnPreamble(1)`
    /// * sx127x: uses `RegSymbTimeout (4 < n < 1023)`
    Single(u16),
    /// Single shot Rx mode closed by the chip's wall-clock RX timer instead of the
    /// symbol counter, for windows longer than the symbol counter can express
    /// (see [`RadioKind::MAX_SINGLE_RX_SYMBOLS`](crate::mod_traits::RadioKind::MAX_SINGLE_RX_SYMBOLS)).
    /// Like [`RxMode::Single`], the timer stops on preamble detection and the radio
    /// stays in RX until the packet completes. Not available on the sx127x, which
    /// has no wall-clock RX timer
    /// ([`RadioKind::SUPPORTS_TIMED_SINGLE_RX`](crate::mod_traits::RadioKind::SUPPORTS_TIMED_SINGLE_RX)).
    SingleMs(u32),
    /// Continuous Rx mode to listen for incoming packets continuously
    Continuous,
    /// Receive in Duty Cycle mode (NB! Not supported on sx127x)
    DutyCycle(DutyCycleParams),
}

/// Modulation parameters for a send and/or receive communication channel
pub struct ModulationParams {
    /// Spreading Factor: higher value improves sensitivity at the cost of time-on-air
    pub spreading_factor: SpreadingFactor,
    /// Signal Bandwidth: lower value improves sensitivity at the cost of time-on-air
    pub bandwidth: Bandwidth,
    /// Coding Rate: controls number of redundancy bits
    pub coding_rate: CodingRate,
    /// Set to 1 to improve reliability at the cost of time-on-air.
    /// LoRaWAN enable this mode for SF11/12 at bandwidth 125kHz and SF12 at bandwidth 250kHz
    pub low_data_rate_optimize: u8,
    /// Channel frequency in Hertz
    pub frequency_in_hz: u32,
    /// LR20xx only: the chip's own coding rate value (1..=9, datasheet Table
    /// 9-4) in place of `coding_rate`; 0 for none. Other chips ignore it.
    pub raw_coding_rate: u8,
}

impl From<ModulationParams> for BaseBandModulationParams {
    fn from(value: ModulationParams) -> Self {
        Self::new(value.spreading_factor, value.bandwidth, value.coding_rate)
    }
}

/// Packet parameters for a send or receive communication channel
pub struct PacketParams {
    /// Number of LoRa symbols in the preamble (typical value are 12 for SF5/6 and 8 for SF7 to 12)
    pub preamble_length: u16,
    /// When true length, CodingRate and CRC must be known by the RX.
    /// When false, a header is automatically added to the packet allowing the RX to automatically discover the settings
    pub implicit_header: bool,
    /// Length of the payload in bytes: at most 255, except on an LR2021's
    /// FLRC modem (511); see [`PacketParams::short_payload_length`].
    pub payload_length: u16,
    /// Enable CRC
    pub crc_on: bool,
    /// Use inverted chirp direction (generally used to distinguished uplink/downlink)
    pub iq_inverted: bool,
}

impl PacketParams {
    pub(crate) fn set_payload_length(&mut self, payload_length: usize) -> Result<(), RadioError> {
        if payload_length > MAX_PAYLOAD_LENGTH {
            return Err(RadioError::PayloadSizeUnexpected(payload_length));
        }
        self.payload_length = payload_length as u16;
        Ok(())
    }

    /// The payload length for a register or command of one byte: every
    /// modem but the LR2021's FLRC.
    pub fn short_payload_length(&self) -> Result<u8, RadioError> {
        u8::try_from(self.payload_length)
            .map_err(|_| RadioError::PayloadSizeUnexpected(usize::from(self.payload_length)))
    }
}

/// Largest payload any modem takes: the LR2021's FLRC packet (its datasheet:
/// 6 to 511 bytes, through FIFO streaming over 256).
pub const MAX_PAYLOAD_LENGTH: usize = 511;

impl PacketParams {}

/// Receive duty cycle parameters
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct DutyCycleParams {
    /// receive interval
    pub rx_time: u32,
    /// sleep interval
    pub sleep_time: u32,
}

// The canonical sync word form is the 16-bit value the sx126x writes to its
// two sync word registers. The single-byte form used by the older chips
// (sx127x register, lr11xx SetLoRaSyncWord) maps into it as 0xYZ <-> 0xY4Z4;
// the LoRaWAN public/private words 0x34/0x12 are 0x3444/0x1424.
pub(crate) fn sync_word_from_legacy(sync_word: u8) -> u16 {
    u16::from_be_bytes([(sync_word & 0xF0) | 0x04, ((sync_word & 0x0F) << 4) | 0x04])
}

pub(crate) fn sync_word_to_legacy(sync_word: u16) -> Result<u8, RadioError> {
    let [msb, lsb] = sync_word.to_be_bytes();
    if (msb & 0x0F == 0x04) && (lsb & 0x0F == 0x04) {
        Ok((msb & 0xF0) | (lsb >> 4))
    } else {
        Err(RadioError::InvalidSyncWord)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sync_word_legacy_mapping() {
        assert_eq!(sync_word_from_legacy(0x34), 0x3444);
        assert_eq!(sync_word_from_legacy(0x12), 0x1424);
        assert_eq!(sync_word_to_legacy(0x3444), Ok(0x34));
        assert_eq!(sync_word_to_legacy(0x1424), Ok(0x12));
        // values outside the 0xY4Z4 shape have no single-byte equivalent
        assert_eq!(sync_word_to_legacy(0x3445), Err(RadioError::InvalidSyncWord));
        assert_eq!(sync_word_to_legacy(0x0012), Err(RadioError::InvalidSyncWord));
    }
}
