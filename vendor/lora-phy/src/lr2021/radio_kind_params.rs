//! LR2021 command opcodes, field values and pure command encoders.
//!
//! Every opcode and constant here is taken from RadioLib 7.7.1
//! (`src/modules/LR2021/`); the file:line references point there unless they
//! say otherwise. Only the LoRa subset is listed. The encoders are plain
//! functions so the byte layouts can be unit tested without a bus.

use crate::mod_params::{
    Bandwidth, CodingRate, FlrcCodingRate, FlrcParams, FlrcShaping, GFSK_CRC_INIT, GFSK_CRC_POLY,
    GFSK_PREAMBLE_DETECT_BITS, GfskParams, RadioError, SideDetector, SpreadingFactor,
};

/// LR2021 SPI opcodes (LR2021_commands.h:9-146). All opcodes are 16 bit,
/// sent MSB first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum OpCode {
    Nop = 0x0000,
    ReadRxFifo = 0x0001,
    WriteTxFifo = 0x0002,
    SetSleep = 0x0127,
    SetStandby = 0x0128,
    SetRegMode = 0x0121,
    SetRx = 0x020C,
    SetTx = 0x020D,
    SetRxTxFallbackMode = 0x0206,
    GetRxPktLength = 0x0212,
    Calibrate = 0x0122,
    CalibFrontEnd = 0x0123,
    GetVersion = 0x0101,
    WriteRegMem32 = 0x0104,
    WriteRegMemMask32 = 0x0105,
    ReadRegMem32 = 0x0106,
    ClearErrors = 0x0111,
    GetErrors = 0x0110,
    SetDioFunction = 0x0112,
    SetDioRfSwitchConfig = 0x0113,
    SetDioIrqConfig = 0x0115,
    ClearIrq = 0x0116,
    GetAndClearIrqStatus = 0x0117,
    ClearRxFifo = 0x011E,
    ClearTxFifo = 0x011F,
    ClearFifoIrqFlags = 0x0114,
    ConfigFifoIrq = 0x011A,
    GetRxFifoLevel = 0x011C,
    GetTxFifoLevel = 0x011D,
    SetTcxoMode = 0x0120,
    SetRfFrequency = 0x0200,
    SetRxPath = 0x0201,
    GetRssiInst = 0x020B,
    SetPaConfig = 0x0202,
    SetTxParams = 0x0203,
    SetPacketType = 0x0207,
    SetLoraModulationParams = 0x0220,
    SetLoraPacketParams = 0x0221,
    SetLoraSyncword = 0x0223,
    SetLoraSideDetConfig = 0x0224,
    SetLoraSideDetSyncword = 0x0225,
    SetLoraCadParams = 0x0227,
    SetLoraCad = 0x0228,
    GetLoraPacketStatus = 0x022A,
    SetGfskModulationParams = 0x0240,
    SetGfskPacketParams = 0x0241,
    SetGfskCrcParams = 0x0243,
    SetGfskSyncword = 0x0244,
    GetGfskPacketStatus = 0x0247,
    SetFlrcModulationParams = 0x0248,
    SetFlrcPacketParams = 0x0249,
    GetFlrcPacketStatus = 0x024B,
    SetFlrcSyncword = 0x024C,
    SetAgcGainManual = 0x021A,
    SetOokModulationParams = 0x0281,
    SetOokPacketParams = 0x0282,
    SetOokCrcParams = 0x0283,
    SetOokSyncword = 0x0284,
    GetOokPacketStatus = 0x0287,
    SetOokDetector = 0x0288,
    SetOokWhiteningParams = 0x0289,
    SetTxTestMode = 0x020E,
}

impl OpCode {
    /// The opcode as it goes on the wire
    pub const fn bytes(self) -> [u8; 2] {
        (self as u16).to_be_bytes()
    }
}

/// IRQ bits (LR2021_commands.h:149-182). The same bits are used by
/// SetDioIrqConfig, ClearIrq and the status read.
pub mod irq {
    /// The RX FIFO passed a threshold set with ConfigFifoIrq.
    pub const RX_FIFO: u32 = 1 << 0;
    pub const PREAMBLE_DETECTED: u32 = 1 << 5;
    pub const LORA_HEADER_VALID: u32 = 1 << 6;
    pub const CAD_DETECTED: u32 = 1 << 7;
    pub const LORA_HDR_CRC_ERROR: u32 = 1 << 9;
    pub const RX_DONE: u32 = 1 << 18;
    pub const TX_DONE: u32 = 1 << 19;
    pub const CAD_DONE: u32 = 1 << 20;
    pub const TIMEOUT: u32 = 1 << 21;
    pub const CRC_ERROR: u32 = 1 << 22;
    pub const ALL: u32 = 0xFFFF_FFFF;

    /// What a LoRa receive routes to the IRQ pin: RadioLib's
    /// RADIOLIB_IRQ_RX_DEFAULT_FLAGS (PhysicalLayer.h:23) plus preamble
    /// detection, which Meshtastic adds (RadioLibInterface.h:32).
    pub const RX: u32 = RX_DONE | TIMEOUT | CRC_ERROR | LORA_HEADER_VALID | LORA_HDR_CRC_ERROR | PREAMBLE_DETECTED;
    /// TX mapping, as RadioLib stageMode (LR2021.cpp:1057)
    pub const TX: u32 = TX_DONE | TIMEOUT;
    /// CAD mapping, RADIOLIB_IRQ_CAD_DEFAULT_FLAGS (PhysicalLayer.h:25)
    pub const CAD: u32 = CAD_DONE | CAD_DETECTED;
    /// CAD that falls into RX on detection: the CAD flags plus the end-of-RX
    /// ones, without preamble/header so they don't fire mid-frame
    /// (Nexus LR20x0Interface.cpp:1301-1304)
    pub const CAD_TO_RX: u32 = CAD | RX_DONE | TIMEOUT | CRC_ERROR | LORA_HDR_CRC_ERROR;
    /// ADS-B receive: whole frames and failed CRCs only. The OOK detector's
    /// preamble flag would wake the host on noise.
    pub const ADSB_RX: u32 = RX_DONE | TIMEOUT | CRC_ERROR;
    /// GFSK receive: the end of a frame only, as for FLRC. A frame (up to
    /// 255 bytes) always fits the FIFO.
    pub const GFSK_RX: u32 = RX_DONE | TIMEOUT | CRC_ERROR;
    /// FLRC receive: the end of a frame only, as RadioLib routes it
    /// (`setDioIrqConfig(irqFlags & irqMask)`, LR2021.cpp:1016, with
    /// Meshtastic's mask RX_DONE). FLRC's preamble detector fires on noise
    /// many times a second; on the pin it starved the radio loop.
    /// RX_FIFO: a frame over the FIFO's 256 bytes is read out while it
    /// comes in (FIFO streaming, datasheet 5.3.1).
    pub const FLRC_RX: u32 = RX_DONE | TIMEOUT | CRC_ERROR | RX_FIFO;
}

/// SetStandby: RC oscillator (LR2021_commands.h:191)
pub const STANDBY_RC: u8 = 0x00;
/// SetStandby: crystal / TCXO oscillator kept running (LR2021_commands.h:200)
pub const STANDBY_XOSC: u8 = 0x01;
/// SetRegMode: SIMO off, LDO only (LR2021_commands.h:226)
pub const REG_MODE_SIMO_OFF: u8 = 0x00;
/// SetRegMode: SIMO normal, the DC-DC (LR2021_commands.h:227)
pub const REG_MODE_SIMO_NORMAL: u8 = 0x02;
/// SetSleep: keep configuration (LR2021_commands.h:188)
pub const SLEEP_RETENTION_ENABLED: u8 = 0x02;
/// SetRx timeout for continuous receive (LR2021_commands.h:196)
/// The radio FIFOs' size: a longer frame streams through them.
pub const FIFO_LEN: usize = 256;
/// ConfigFifoIrq flag FifoHigh: the level passed the high threshold.
pub const FIFO_HIGH: u8 = 0x04;
/// RX FIFO level that starts reading a frame out while it arrives. Low, so
/// the 224 bytes above it leave 0.69 ms at FLRC 2600 kbit/s to start.
pub const RX_FIFO_THRESHOLD: u16 = 32;
/// Fill level polls before a stream gives up (each one is an SPI command,
/// tens of microseconds): far longer than a 511-byte frame at 260 kbit/s.
pub const FIFO_POLLS: u32 = 8192;

pub const RX_TIMEOUT_INF: u32 = 0xFF_FFFF;
/// SetTx timeout disabled (LR2021_commands.h:199)
pub const TX_TIMEOUT_NONE: u32 = 0;
/// Fallback after RX/TX: standby RC (LR2021_commands.h:202)
pub const FALLBACK_MODE_STBY_RC: u8 = 0x01;
/// Fallback after RX/TX: standby XOSC (LR2021_commands.h:211)
pub const FALLBACK_MODE_STBY_XOSC: u8 = 0x02;
/// Calibrate everything (LR2021_commands.h:236)
pub const CALIBRATE_ALL: u8 = 0x6F;
/// CalibFrontEnd high-frequency path flag (LR2021_commands.h:240)
pub const CALIBRATE_FE_HF_PATH: u16 = 1 << 15;
/// Recalibrate the front end when the frequency moves this far
/// (RADIOLIB_LR2021_CAL_IMG_FREQ_TRIG_MHZ, LR2021_commands.h:241)
pub const CAL_IMG_FREQ_TRIG_HZ: u32 = 20_000_000;
/// Above this the chip uses its HF (2.4 GHz) path and PA
/// (RADIOLIB_LR2021_LF_CUTOFF_FREQ, LR2021_commands.h:242)
pub const LF_CUTOFF_HZ: u32 = 1_500_000_000;
/// GetErrors bit: HF XOSC failed to start (LR2021_commands.h:266)
pub const HF_XOSC_START_ERR: u16 = 1 << 0;
/// GetErrors bit: RSSI saturation during front-end calibration, the one
/// error RadioLib retries on (LR2021_commands.h:280, LR2021_config.cpp:116)
pub const SRC_SATURATION_CALIB_ERR: u16 = 1 << 14;
/// Front-end calibration attempts (LR2021_config.cpp:12)
pub const MAX_CAL_ATTEMPTS: usize = 10;
/// RadioLib's `delay(5)` between front-end calibration attempts
/// (LR2021_config.cpp:124).
pub const CAL_RETRY_DELAY_MS: u32 = 5;

/// SetDioFunction functions (LR2021_commands.h:285-286)
pub const DIO_FUNCTION_IRQ: u8 = 0x10;
pub const DIO_FUNCTION_RF_SWITCH: u8 = 0x20;
/// SetDioFunction: static GPIO output, high (LR2021_commands.h:296)
pub const DIO_FUNCTION_GPIO_OUTPUT_HIGH: u8 = 0x60;
/// SetDioFunction sleep pulls (LR2021_commands.h:294-296)
pub const DIO_SLEEP_PULL_DOWN: u8 = 0x01;
pub const DIO_SLEEP_PULL_UP: u8 = 0x02;
pub const DIO_SLEEP_PULL_AUTO: u8 = 0x03;

/// SetRxPath (LR2021_commands.h:320-323)
pub const RX_PATH_LF: u8 = 0x00;
pub const RX_PATH_HF: u8 = 0x01;
/// RadioLib's default RX boost levels (LR2021.h:914-915)
pub const RX_BOOST_LF_DEFAULT: u8 = 0x00;
pub const RX_BOOST_HF_DEFAULT: u8 = 0x04;

/// SetPacketType LoRa (LR2021_commands.h:355)
pub const PACKET_TYPE_LORA: u8 = 0x00;

/// SetPacketType GFSK (LR2021_commands.h:356)
pub const PACKET_TYPE_GFSK: u8 = 0x02;

/// GFSK receive filters: bandwidth in Hz and its code
/// (LR2021_commands.h:439-466), narrowest first
const GFSK_RX_BANDWIDTHS: [(u32, u8); 28] = [
    (4_800, 39),
    (5_800, 215),
    (7_400, 87),
    (9_700, 38),
    (12_000, 30),
    (14_900, 86),
    (19_200, 37),
    (23_100, 213),
    (29_800, 85),
    (38_500, 36),
    (46_300, 212),
    (59_500, 84),
    (76_900, 35),
    (92_600, 211),
    (119_000, 83),
    (153_800, 34),
    (185_200, 210),
    (238_100, 82),
    (307_700, 33),
    (370_400, 209),
    (476_200, 81),
    (555_600, 216),
    (666_700, 152),
    (769_200, 24),
    (1_111_000, 200),
    (2_222_000, 192),
    (2_666_000, 128),
    (3_076_000, 0),
];

/// The bit rate an SX126x really sends for `bitrate_bps`: its clock divider
/// takes whole numbers only, so 300 kbit/s is 300029 bit/s. The LR2021 does
/// any rate but loses long frames that are 0.01 % off (0 of 20 frames of 200
/// bytes from an SX1262 at 300 kbit/s, 2026-12-26), so it follows the SX126x
/// where that chip can go. Two LR2021 don't mind that difference.
fn sx126x_bitrate(bitrate_bps: u32) -> u32 {
    const SX126X_CLOCK: u32 = 32 * 32_000_000;
    if bitrate_bps > 300_000 {
        return bitrate_bps;
    }
    let divider = SX126X_CLOCK / bitrate_bps;
    (SX126X_CLOCK + divider / 2) / divider
}

/// SetGfskModulationParams: bit rate in bit/s, no pulse shaping, the next
/// wider receive filter (the widest for more), deviation in Hz
/// (LR2021_cmds_gfsk.cpp:10-18; ranges of LR2021_config.cpp)
pub fn gfsk_modulation_params(params: &GfskParams) -> Result<[u8; 9], RadioError> {
    if !(500..=2_000_000).contains(&params.bitrate_bps) || !(600..=500_000).contains(&params.deviation_hz) {
        return Err(RadioError::InvalidConfiguration);
    }
    let filter = GFSK_RX_BANDWIDTHS
        .iter()
        .find(|(hz, _)| *hz >= params.rx_bandwidth_hz)
        .map_or(0, |(_, code)| *code);
    const SHAPING_NONE: u8 = 0x00;
    let br = sx126x_bitrate(params.bitrate_bps).to_be_bytes();
    let dev = params.deviation_hz.to_be_bytes();
    Ok([br[0], br[1], br[2], br[3], SHAPING_NONE, filter, dev[1], dev[2], dev[3]])
}

/// SetGfskPacketParams (LR2021_cmds_gfsk.cpp:20-28): no address filter, an
/// 8-bit length in front of the payload, inverted CRC-16, no whitening
pub fn gfsk_packet_params(preamble_bits: u16, payload_len: u8) -> Result<[u8; 7], RadioError> {
    if preamble_bits < u16::from(GFSK_PREAMBLE_DETECT_BITS) {
        return Err(RadioError::InvalidConfiguration);
    }
    const VARIABLE_8BIT: u8 = 0x01;
    const CRC16_INVERTED: u8 = 0x0A;
    let [p1, p0] = preamble_bits.to_be_bytes();
    Ok([
        p1,
        p0,
        GFSK_PREAMBLE_DETECT_BITS,
        VARIABLE_8BIT,
        0,
        payload_len,
        CRC16_INVERTED << 4,
    ])
}

/// SetGfskCrcParams: polynomial, then start value (LR2021_cmds_gfsk.cpp:38)
pub const fn gfsk_crc_params() -> [u8; 8] {
    let poly = GFSK_CRC_POLY.to_be_bytes();
    let init = GFSK_CRC_INIT.to_be_bytes();
    [0, 0, poly[0], poly[1], 0, 0, init[0], init[1]]
}

/// SetGfskSyncword: right-aligned in 8 bytes, then MSB first and its length
/// in bits (LR2021_cmds_gfsk.cpp:48-55)
pub const fn gfsk_sync_word_params(word: u32) -> [u8; 9] {
    let w = word.to_be_bytes();
    [0, 0, 0, 0, w[0], w[1], w[2], w[3], 0x80 | 32]
}

/// Average RSSI of a GetGfskPacketStatus reply, in -0.5 dBm steps
/// (LR2021_cmds_gfsk.cpp:77-99)
pub const fn gfsk_rssi_raw(status: &[u8; 6]) -> i16 {
    ((status[2] as i16) << 1) | ((status[4] as i16 & 0x04) >> 2)
}

/// SetPacketType FLRC (RadioLib 7.8.1 LR2021_commands.h:369)
pub const PACKET_TYPE_FLRC: u8 = 0x05;

/// SetFlrcModulationParams bit rate code (LR2021_commands.h:515-522, the
/// mapping of LR2021_config.cpp `setBitRate`)
pub const fn flrc_bitrate_code(kbps: u16) -> Result<u8, RadioError> {
    Ok(match kbps {
        2600 => 0x00,
        2080 => 0x01,
        1300 => 0x02,
        1040 => 0x03,
        650 => 0x04,
        520 => 0x05,
        325 => 0x06,
        260 => 0x07,
        _ => return Err(RadioError::InvalidConfiguration),
    })
}

/// SetFlrcModulationParams: bit rate code, then coding rate (LR2021_commands.h
/// :523-526) over the pulse shape (:442-448) (LR2021_cmds_flrc.cpp:10-17)
pub const fn flrc_modulation_params(params: &FlrcParams) -> Result<[u8; 2], RadioError> {
    let bitrate = match flrc_bitrate_code(params.bitrate_kbps) {
        Ok(code) => code,
        Err(error) => return Err(error),
    };
    let cr = match params.coding_rate {
        FlrcCodingRate::Half => 0x00,
        FlrcCodingRate::ThreeQuarters => 0x01,
        FlrcCodingRate::Uncoded => 0x02,
    };
    let shaping = match params.shaping {
        FlrcShaping::None => 0x00,
        FlrcShaping::Bt0_3 => 0x04,
        FlrcShaping::Bt0_5 => 0x05,
    };
    Ok([bitrate, (cr << 4) | shaping])
}

/// SetFlrcPacketParams (LR2021_cmds_flrc.cpp:19-27) as RadioLib's
/// `beginFLRC` leaves it with a 4-byte sync word: preamble `bits / 4 - 1`
/// (`setPreambleLength`), sync word length in 16-bit units, sync word 1 sent
/// and matched, variable length, 2-byte CRC (`setCRC(2)`), and the payload
/// length (the largest frame on RX).
pub const fn flrc_packet_params(preamble_bits: u16, payload_len: u16) -> Result<[u8; 4], RadioError> {
    if !preamble_bits.is_multiple_of(4) || preamble_bits < 4 || preamble_bits > 64 || payload_len > 511 {
        return Err(RadioError::InvalidConfiguration);
    }
    let preamble = (preamble_bits / 4 - 1) as u8;
    const SYNC_WORD_BYTES: u8 = 4;
    const SYNC_WORD_TX: u8 = 1;
    const SYNC_MATCH: u8 = 0x01;
    const CRC_2_BYTES: u8 = 1;
    Ok([
        (preamble << 2) | (SYNC_WORD_BYTES / 2),
        (SYNC_WORD_TX << 6) | (SYNC_MATCH << 3) | CRC_2_BYTES,
        (payload_len >> 8) as u8,
        payload_len as u8,
    ])
}

/// SetFlrcSyncword: sync word 1 of 3, MSB first (LR2021_cmds_flrc.cpp:56-63)
pub const fn flrc_sync_word_params(word: u32) -> [u8; 5] {
    let w = word.to_be_bytes();
    [1, w[0], w[1], w[2], w[3]]
}

/// Average RSSI of a GetFlrcPacketStatus reply, in -0.5 dBm steps
/// (LR2021_cmds_flrc.cpp:38-54)
pub const fn flrc_rssi_raw(status: &[u8; 5]) -> i16 {
    ((status[2] as i16) << 1) | ((status[4] as i16 & 0x04) >> 2)
}

/// SetPacketType OOK (RadioLib 7.8.1 LR2021_commands.h:374)
pub const PACKET_TYPE_OOK: u8 = 0x0A;

// ADS-B on 1090 MHz, as RadioLib 7.8.1's `ADSB_Receive` example sets the
// chip up: `beginOOK({1090, 2000, 3076})`, `ADSBClient::begin`, then
// `setRxBoostedGainMode(7)`, `setCRC(3, 0, 0x1FFF409)`, `ookDetector()`,
// `fixedPacketLengthMode(11)`, `setGain(13)` and a detection threshold 10 dB
// over the noise. Each command below holds the values it has after that
// whole sequence (RadioLib sends some of them several times on the way).

/// The ADS-B carrier (ADSB.h:10)
pub const ADSB_FREQUENCY_HZ: u32 = 1_090_000_000;
/// ADS-B data bytes the chip hands over; it checks and keeps the 3 parity
/// bytes itself (the example's `readData(buff, 11)`)
pub const ADSB_PAYLOAD_LEN: u8 = 11;
/// SetOokModulationParams (LR2021_cmds_ook.cpp:10-21): 2 000 000 bit/s, no
/// shaping (`setDataShaping(NONE)`), RX bandwidth 3076 kHz (code 0,
/// LR2021_commands.h:480), full magnitude depth
pub const ADSB_OOK_MODULATION: [u8; 7] = [0x00, 0x1E, 0x84, 0x80, 0x00, 0x00, 0x00];
/// SetOokPacketParams (LR2021_cmds_ook.cpp:23-32): 16-bit preamble
/// (`ADSBClient::begin`), no address filter, fixed length of
/// [`ADSB_PAYLOAD_LEN`], CRC 24 (`setCRC(3, ..)`) over inverted Manchester
/// (`setEncoding(MANCHESTER_INV)`, LR2021_commands.h:535)
pub const ADSB_OOK_PACKET: [u8; 6] = [0x00, 0x10, 0x00, 0x00, ADSB_PAYLOAD_LEN, (0x03 << 4) | 0x09];
/// SetOokCrcParams (LR2021_cmds_ook.cpp:34-43): the Mode S polynomial
/// 0x1FFF409, initial value 0
pub const ADSB_OOK_CRC: [u8; 8] = [0x01, 0xFF, 0xF4, 0x09, 0x00, 0x00, 0x00, 0x00];
/// SetOokSyncword (LR2021_cmds_ook.cpp:45-58): none (`setSyncWord(NULL, 0)`),
/// MSB first
pub const ADSB_OOK_SYNC_WORD: [u8; 5] = [0x00, 0x00, 0x00, 0x00, 0x80];
/// SetOokWhiteningParams (LR2021_cmds_ook.cpp:104-111): off
/// (LR2021_config.cpp:861)
pub const ADSB_OOK_WHITENING: [u8; 4] = [0x00, 0x00, 0x00, 0x00];
/// SetOokDetector (LR2021_cmds_ook.cpp:95-102): RadioLib's `ookDetector`
/// defaults, made for ADS-B (LR2021.h:791-800): the preamble pattern 0x0285
/// of 16 bits (sent as length - 1), no repeats, no raw sync word, falling
/// edge, no start-of-frame delimiter
pub const ADSB_OOK_DETECTOR: [u8; 5] = [0x02, 0x85, 0x0F, 0x00, 0x00];
/// `setRxBoostedGainMode(7)`: the SetRxPath boost while receiving ADS-B
pub const ADSB_RX_BOOST: u8 = 7;
/// `setGain(13)`: SetAgcGainManual (LR2021_config.cpp:1200-1205)
pub const ADSB_AGC_GAIN: u8 = 13;
/// The example's detection threshold: this far over the noise
pub const ADSB_THRESHOLD_OVER_NOISE_DB: i16 = 10;

/// The OOK detection threshold register (LR2021_registers.h:20)
pub const REG_OOK_DETECTION_THRESHOLD: u32 = 0xF3_0E14;
/// Its field, bits 26:20
pub const OOK_DETECTION_THRESHOLD_MASK: u32 = 0x7F << 20;

/// `setOokDetectionThreshold(level)` (LR2021_config.cpp:1117-1120): 64 plus
/// the level in dBm, as a 7-bit field
pub const fn ook_detection_threshold(level_dbm: i16) -> u32 {
    (((64 + level_dbm as i32) as u32) << 20) & OOK_DETECTION_THRESHOLD_MASK
}

/// The detection threshold RadioLib's example sets from an instantaneous
/// RSSI of `raw` -0.5 dBm steps: the RSSI plus 10 dB, truncated toward zero
/// as its float-to-`int16_t` conversion does
pub const fn adsb_threshold_dbm(rssi_raw: i32) -> i16 {
    ((2 * ADSB_THRESHOLD_OVER_NOISE_DB as i32 - rssi_raw) / 2) as i16
}

/// RSSI of the high (on) level from GetOokPacketStatus, in -0.5 dBm steps:
/// what RadioLib's `getRSSI()` reports for OOK (LR2021_cmds_ook.cpp:82-86,
/// LR2021.cpp:1221)
pub const fn ook_rssi_high_raw(status: &[u8; 6]) -> i16 {
    ((status[3] as i16) << 1) | (status[4] as i16 & 0x01)
}

/// Registers of the DC-DC workaround (RadioLib 7.8.1 LR2021_registers.h:9-22)
pub const REG_DCDC_FREQ_LF: u32 = 0x80_004C;
pub const REG_DCDC_SWITCHER: u32 = 0xF2_0024;
pub const REG_DCDC_ADC_CTRL: u32 = 0xF4_0200;

/// What RadioLib 7.8.1's `setDCDCworkaround` writes for an ADC control
/// register value (LR2021_cmds_chip_control.cpp:350-379, Semtech's
/// `lr20xx_workarounds.c`): the switcher fields at bits 23:20 and 19:16 and
/// the LF switching frequency. Their magic numbers.
pub const fn dcdc_workaround(adc_ctrl: u32, high_freq: bool) -> (u32, u32, u32) {
    let ana_dec = (adc_ctrl >> 8) & 0x7;
    let (upper, lower) = if !high_freq && (ana_dec == 1 || ana_dec == 2) {
        (11, 13)
    } else {
        (15, 15)
    };
    // 4.3 MHz or 2.8 MHz, times 1.048576
    let freq_lf = if ana_dec == 1 { 4_508_876 } else { 2_936_012 };
    (upper, lower, freq_lf)
}

/// `resetDCDCworkaround`'s values (LR2021_cmds_chip_control.cpp:381-398)
pub const DCDC_RESET: (u32, u32, u32) = (15, 15, 2_936_012);

/// WriteRegMemMask32 parameters: 24-bit address, mask, data
/// (LR2021_cmds_chip_control.cpp:31-38)
pub const fn write_reg_mask_params(addr: u32, mask: u32, data: u32) -> [u8; 11] {
    let a = addr.to_be_bytes();
    let m = mask.to_be_bytes();
    let d = data.to_be_bytes();
    [a[1], a[2], a[3], m[0], m[1], m[2], m[3], d[0], d[1], d[2], d[3]]
}

/// SetPaConfig values (LR2021_commands.h:349-352)
pub const PA_LF_MODE_FSM: u8 = 0x00;
pub const PA_LF_DUTY_CYCLE_UNUSED: u8 = 0x06;
pub const PA_LF_SLICES_UNUSED: u8 = 0x07;
pub const PA_HF_DUTY_CYCLE_UNUSED: u8 = 0x10;
/// SetTxParams ramp time 48 us, RadioLib's default (LR_common.h:63,
/// LR2021_config.cpp:145)
pub const PA_RAMP_48U: u8 = 0x05;

/// SetLoraCadParams exit modes. 0x00 returns to the fallback mode
/// (LR2021_commands.h:338). RadioLib's RX exit value 0x02
/// (LR2021_commands.h:340) is refused by the chip with a processing error;
/// Nexus uses 0x01, as on the LR11x0 (Nexus LR20x0Interface.cpp:1288-1290).
pub const CAD_EXIT_MODE_FALLBACK: u8 = 0x00;
pub const CAD_EXIT_MODE_RX: u8 = 0x01;
/// Standard (not fast) CAD (LR2021_commands.h:408)
pub const LORA_CAD_PNR_DELTA_STANDARD: u8 = 0x00;

/// SetTxTestMode continuous wave (LR2021_commands.h:529)
pub const TX_TEST_MODE_CW: u8 = 0x02;

/// The firmware version RadioLib's findChip accepts (LR2021.cpp:766-767)
pub const EXPECTED_VERSION: Version = Version {
    major: 0x01,
    minor: 0x18,
};

/// LR2021 firmware version, as returned by GetVersion
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct Version {
    pub major: u8,
    pub minor: u8,
}

/// TCXO supply voltage driven on DIO3 (SetTcxoMode tune field,
/// LR_common.h:47-54)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
#[repr(u8)]
pub enum TcxoVoltage {
    V1_6 = 0x00,
    V1_7 = 0x01,
    V1_8 = 0x02,
    V2_2 = 0x03,
    V2_4 = 0x04,
    V2_7 = 0x05,
    V3_0 = 0x06,
    V3_3 = 0x07,
}

/// RF switch modes, one bit each in SetDioRfSwitchConfig. Bit `mode - 1` of
/// RadioLib's LR2021::OpMode_t (LR2021.h:59-71, LR2021_config.cpp:215).
pub mod rf_switch {
    pub const STANDBY: u8 = 1 << 0;
    pub const RX: u8 = 1 << 1;
    pub const TX: u8 = 1 << 2;
    pub const RX_HF: u8 = 1 << 3;
    pub const TX_HF: u8 = 1 << 4;
}

/// One DIO the chip drives as an RF-switch line: high in every mode set in
/// `modes` (a mask of [`rf_switch`] bits), low otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct RfSwitchDio {
    /// DIO number, 5..=11
    pub dio: u8,
    /// Modes in which the line is high
    pub modes: u8,
}

/// One PA table entry (LR2021_types.h:80-84): the PA configuration for one
/// requested dBm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt-03", derive(defmt::Format))]
pub struct PaTableEntry {
    /// PA duty cycle (4 bit)
    pub duty_cycle: u8,
    /// PA slices (4 bit)
    pub slices: u8,
    /// SetTxParams power in 0.5 dB steps
    pub pa_val: i8,
}

/// Entries in a PA table (RADIOLIB_LR2021_PA_TABLE_LEN, LR2021_commands.h:348)
pub const PA_TABLE_LEN: usize = 32;
/// A PA table, indexed by `dBm - min`: -9..=22 dBm on the LF PA,
/// -19..=12 dBm on the HF PA
pub type PaTable = [PaTableEntry; PA_TABLE_LEN];

/// LF PA output range (LR2021_config.cpp:191-193)
pub const LF_POWER_MIN: i32 = -9;
pub const LF_POWER_MAX: i32 = 22;
/// HF PA output range (LR2021_config.cpp:185-187)
pub const HF_POWER_MIN: i32 = -19;
pub const HF_POWER_MAX: i32 = 12;

const fn pa(duty_cycle: u8, slices: u8, pa_val: i8) -> PaTableEntry {
    PaTableEntry {
        duty_cycle,
        slices,
        pa_val,
    }
}

/// RadioLib's default LF PA table, -9..=22 dBm (paOptTableLf,
/// LR2021_config.cpp:14-47)
pub const DEFAULT_PA_TABLE_LF: PaTable = [
    pa(1, 1, 8),
    pa(2, 2, 1),
    pa(2, 2, 3),
    pa(2, 2, 5),
    pa(1, 2, 13),
    pa(2, 1, 13),
    pa(2, 2, 11),
    pa(2, 2, 13),
    pa(3, 1, 12),
    pa(1, 1, 18),
    pa(1, 1, 20),
    pa(1, 1, 23),
    pa(1, 1, 27),
    pa(1, 1, 33),
    pa(1, 2, 26),
    pa(1, 2, 31),
    pa(1, 3, 27),
    pa(1, 1, 37),
    pa(1, 2, 40),
    pa(2, 1, 38),
    pa(2, 2, 39),
    pa(2, 4, 40),
    pa(2, 7, 41),
    pa(3, 2, 39),
    pa(3, 3, 39),
    pa(3, 6, 38),
    pa(4, 3, 37),
    pa(4, 5, 37),
    pa(4, 7, 38),
    pa(5, 3, 37),
    pa(5, 6, 37),
    pa(6, 7, 35),
];

/// RadioLib's default HF PA table, -19..=12 dBm (paOptTableHf,
/// LR2021_config.cpp:49-82)
pub const DEFAULT_PA_TABLE_HF: PaTable = [
    pa(0, PA_LF_SLICES_UNUSED, -38),
    pa(0, PA_LF_SLICES_UNUSED, -36),
    pa(0, PA_LF_SLICES_UNUSED, -34),
    pa(0, PA_LF_SLICES_UNUSED, -32),
    pa(0, PA_LF_SLICES_UNUSED, -30),
    pa(0, PA_LF_SLICES_UNUSED, -28),
    pa(0, PA_LF_SLICES_UNUSED, -26),
    pa(0, PA_LF_SLICES_UNUSED, -24),
    pa(0, PA_LF_SLICES_UNUSED, -22),
    pa(0, PA_LF_SLICES_UNUSED, -20),
    pa(0, PA_LF_SLICES_UNUSED, -18),
    pa(0, PA_LF_SLICES_UNUSED, -16),
    pa(0, PA_LF_SLICES_UNUSED, -14),
    pa(0, PA_LF_SLICES_UNUSED, -12),
    pa(0, PA_LF_SLICES_UNUSED, -10),
    pa(0, PA_LF_SLICES_UNUSED, -8),
    pa(0, PA_LF_SLICES_UNUSED, -6),
    pa(0, PA_LF_SLICES_UNUSED, -4),
    pa(0, PA_LF_SLICES_UNUSED, -2),
    pa(14, PA_LF_SLICES_UNUSED, 4),
    pa(14, PA_LF_SLICES_UNUSED, 6),
    pa(12, PA_LF_SLICES_UNUSED, 7),
    pa(9, PA_LF_SLICES_UNUSED, 8),
    pa(9, PA_LF_SLICES_UNUSED, 10),
    pa(15, PA_LF_SLICES_UNUSED, 15),
    pa(14, PA_LF_SLICES_UNUSED, 16),
    pa(14, PA_LF_SLICES_UNUSED, 18),
    pa(15, PA_LF_SLICES_UNUSED, 21),
    pa(14, PA_LF_SLICES_UNUSED, 22),
    pa(14, PA_LF_SLICES_UNUSED, 24),
    pa(10, PA_LF_SLICES_UNUSED, 24),
    pa(0, PA_LF_SLICES_UNUSED, 24),
];

/// Board LF PA table from the LR20xx datasheet rev 2.2 Table 7-19 (915 MHz
/// reference design) for 10..=22 dBm, RadioLib's entries below that. Taken
/// from Nexus `variants/nrf52840/diy/nrf52_promicro_diy_tcxo/pa_table.h`
/// (also used by the RAK3401 LR2021 variant), where it only applies at
/// 500..=1000 MHz and RadioLib's default table elsewhere.
pub const PA_TABLE_LF_DATASHEET_915: PaTable = [
    pa(1, 1, 8),
    pa(2, 2, 1),
    pa(2, 2, 3),
    pa(2, 2, 5),
    pa(1, 2, 13),
    pa(2, 1, 13),
    pa(2, 2, 11),
    pa(2, 2, 13),
    pa(3, 1, 12),
    pa(1, 1, 18),
    pa(1, 1, 20),
    pa(1, 1, 23),
    pa(1, 1, 27),
    pa(1, 1, 33),
    pa(1, 2, 26),
    pa(1, 2, 31),
    pa(1, 3, 27),
    pa(1, 1, 37),
    pa(1, 2, 40),
    pa(1, 2, 32),
    pa(2, 4, 30),
    pa(4, 2, 30),
    pa(4, 2, 32),
    pa(4, 2, 34),
    pa(4, 5, 34),
    pa(7, 3, 34),
    pa(7, 3, 36),
    pa(5, 7, 38),
    pa(5, 7, 40),
    pa(5, 6, 42),
    pa(5, 6, 44),
    pa(7, 7, 44),
];

/// Recommended CAD detection peak per symbol count (rows: 1..=4 symbols)
/// and SF5..=SF12, LR20xx datasheet rev 2.2 Table 6-19 as transcribed in Nexus
/// LR20x0Interface.cpp:1275-1281. Row 2 is RadioLib's only table
/// (LR2021.cpp:857). Longer scans reuse the 4-symbol row, as Nexus does.
pub const CAD_DET_PEAK: [[u8; 8]; 4] = [
    [60, 60, 60, 64, 64, 66, 70, 74],
    [56, 56, 56, 58, 58, 60, 64, 68],
    [51, 51, 52, 54, 56, 60, 60, 65],
    [51, 51, 51, 54, 56, 60, 60, 64],
];

// -----------------------------------------------------------------------------
// Field encoders
// -----------------------------------------------------------------------------

/// SF field of SetLoraModulationParams: the plain SF number
pub fn spreading_factor_value(sf: SpreadingFactor) -> u8 {
    sf.factor() as u8
}

/// What to do with a side-detector table at the current main SF and
/// bandwidth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideTable {
    /// Write it: SetLoraSideDetConfig and SetLoraSideDetSyncword bytes.
    Write([u8; 3], [u8; 3]),
    /// Leave the chip without one: a TX moved the main SF to or above a side
    /// SF (Nexus `applyMultiSFTiers` parks it until the main SF is back).
    Park,
}

/// RadioLib `LR2021::setSideDetector` checks (LR2021_config.cpp:1122-1197)
/// and the Nexus park rule, for `sides` beside a main detector at `main_sf`
/// and `bw_khz` (RadioLib's whole kHz). LDRO and inverted IQ are off, as
/// Nexus sets them.
pub fn side_table(sides: &[SideDetector], main_sf: u8, bw_khz: u32) -> Result<SideTable, RadioError> {
    if sides.len() > 3 {
        return Err(RadioError::InvalidConfiguration);
    }
    if sides.iter().any(|side| main_sf >= side.spreading_factor) {
        return Ok(SideTable::Park);
    }
    if (bw_khz > 500 || main_sf >= 10) && sides.len() > 2 {
        return Err(RadioError::InvalidConfiguration);
    }
    let mut config = [0u8; 3];
    let mut sync = [0u8; 3];
    let mut min_sf = main_sf;
    let mut factors = 0u32;
    for (i, side) in sides.iter().enumerate() {
        let sf = side.spreading_factor;
        if sf - min_sf > 4 {
            return Err(RadioError::InvalidConfiguration);
        }
        min_sf = min_sf.min(sf);
        config[i] = sf << 4;
        sync[i] = side.sync_word;
        factors += 10 + (((u32::from(sf) - 5) >> 1) << 1);
    }
    if factors * bw_khz >= 32_000 {
        return Err(RadioError::InvalidConfiguration);
    }
    for (i, a) in sides.iter().enumerate() {
        if sides[i + 1..].iter().any(|b| b.spreading_factor == a.spreading_factor) {
            return Err(RadioError::InvalidConfiguration);
        }
    }
    Ok(SideTable::Write(config, sync))
}

/// The detector bits of GetLoraPacketStatus byte 5 (RadioLib
/// `getLoRaPacketStatus`): 0 main, 1..=3 side; one-hot, anything else 0.
pub fn packet_detector(status5: u8) -> u8 {
    match (status5 >> 2) & 0x0F {
        0x02 => 1,
        0x04 => 2,
        0x08 => 3,
        _ => 0,
    }
}

/// GetLoraPacketStatus `freq_offset`, bytes 6..=8 (datasheet Rev 2.2
/// §9.9.9): the frequency error in Hz, signed 24 bit, MSB first.
pub fn packet_freq_offset(bytes: [u8; 3]) -> i32 {
    let raw = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
    ((raw << 8) as i32) >> 8
}

/// BW field of SetLoraModulationParams (LR2021_commands.h:371-382). The
/// lora-modulation bandwidths below 31.25 kHz have no LR2021 setting.
pub fn bandwidth_value(bw: Bandwidth) -> Result<u8, RadioError> {
    match bw {
        Bandwidth::_31KHz => Ok(0x02),
        Bandwidth::_41KHz => Ok(0x0A),
        Bandwidth::_62KHz => Ok(0x03),
        Bandwidth::_125KHz => Ok(0x04),
        Bandwidth::_250KHz => Ok(0x05),
        Bandwidth::_500KHz => Ok(0x06),
        Bandwidth::_203KHz => Ok(0x0D),
        Bandwidth::_406KHz => Ok(0x0E),
        Bandwidth::_812KHz => Ok(0x0F),
        Bandwidth::_1000KHz => Ok(0x07),
        Bandwidth::_7KHz | Bandwidth::_10KHz | Bandwidth::_15KHz | Bandwidth::_20KHz => {
            Err(RadioError::UnavailableBandwidth)
        }
    }
}

/// CR field of SetLoraModulationParams (LR2021_commands.h; RadioLib
/// setCodingRate): 1..=4 with the short interleaver, 5, 6 and 7 for 4/5,
/// 4/6 and 4/8 with the long one. 4/7 has no long form.
pub fn coding_rate_value(cr: CodingRate, long_interleave: bool) -> u8 {
    match (cr, long_interleave) {
        (CodingRate::_4_5, false) => 0x01,
        (CodingRate::_4_6, false) => 0x02,
        (CodingRate::_4_7, _) => 0x03,
        (CodingRate::_4_8, false) => 0x04,
        (CodingRate::_4_5, true) => 0x05,
        (CodingRate::_4_6, true) => 0x06,
        (CodingRate::_4_8, true) => 0x07,
    }
}

/// SetLoraModulationParams coding rates beyond RadioLib's `setCodingRate`
/// (datasheet Table 9-4, C++ Nexus `LR20x0Band.h`): the long interleaver
/// with convolutional coding 4/6 ("CR8") or 4/8 ("CR9"). Only LR20xx chips
/// decode them.
pub const CR_LI_CONVOLUTIONAL_4_6: u8 = 0x08;
pub const CR_LI_CONVOLUTIONAL_4_8: u8 = 0x09;

/// RadioLib's automatic LDRO (LR2021_cmds_lora.cpp:12-21): on when the symbol
/// lasts 16 ms or more, and on the HF path above SF10. (RadioLib's HF test
/// also checks the bandwidth, but with `||` it is always true.)
pub fn low_data_rate_optimize(sf: SpreadingFactor, bw: Bandwidth, high_freq: bool) -> bool {
    // 2^sf / bw_khz >= 16  <=>  2^sf * 1000 >= 16 * bw_hz
    let long_symbol = (1u64 << sf.factor()) * 1000 >= 16 * bw.hz() as u64;
    long_symbol || (high_freq && sf.factor() > 10)
}

/// SetLoraModulationParams payload (LR2021_cmds_lora.cpp:26)
pub fn lora_modulation_params(sf: u8, bw: u8, cr: u8, ldro: bool) -> [u8; 2] {
    [((sf & 0x0F) << 4) | (bw & 0x0F), ((cr & 0x0F) << 4) | ldro as u8]
}

/// SetLoraPacketParams payload (LR2021_cmds_lora.cpp:31-34)
pub fn lora_packet_params(
    preamble: u16,
    implicit_header: bool,
    payload_len: u8,
    crc: bool,
    invert_iq: bool,
) -> [u8; 4] {
    let [pre_hi, pre_lo] = preamble.to_be_bytes();
    [
        pre_hi,
        pre_lo,
        payload_len,
        ((implicit_header as u8) << 2) | ((crc as u8) << 1) | invert_iq as u8,
    ]
}

/// CalibFrontEnd first frequency word: the nearest multiple of 4 MHz plus
/// the HF path flag (LR2021_config.cpp:105-106)
pub fn front_end_cal_word(frequency_in_hz: u32) -> u16 {
    let word = ((frequency_in_hz as u64 + 2_000_000) / 4_000_000) as u16;
    if frequency_in_hz > LF_CUTOFF_HZ {
        word | CALIBRATE_FE_HF_PATH
    } else {
        word
    }
}

/// Microseconds to the chip's 30.52 us timer steps, truncated as RadioLib
/// does with `(float)us / 30.52f` (LR2021_config.cpp:472,
/// LR2021.cpp:871), saturated to the 24-bit field
pub fn us_to_timer_steps(us: u64) -> u32 {
    ((us * 100 / 3052).min(0xFF_FFFF)) as u32
}

/// SetPaConfig and SetTxParams payloads for `power` dBm, clamped to the PA's
/// range (LR2021_config.cpp:148-176, LR2021_cmds_radio.cpp:236-248)
pub fn pa_params(power: i32, high_freq: bool, table: &PaTable) -> ([u8; 3], [u8; 2]) {
    let (min, max) = if high_freq {
        (HF_POWER_MIN, HF_POWER_MAX)
    } else {
        (LF_POWER_MIN, LF_POWER_MAX)
    };
    let entry = table[(power.clamp(min, max) - min) as usize];
    let (lf_duty, hf_duty) = if high_freq {
        (PA_LF_DUTY_CYCLE_UNUSED, entry.duty_cycle + PA_HF_DUTY_CYCLE_UNUSED)
    } else {
        (entry.duty_cycle, PA_HF_DUTY_CYCLE_UNUSED)
    };
    let pa_config = [
        ((high_freq as u8) << 7) | (PA_LF_MODE_FSM & 0x03),
        ((lf_duty & 0x0F) << 4) | (entry.slices & 0x0F),
        hf_duty & 0x1F,
    ];
    (pa_config, [entry.pa_val as u8, PA_RAMP_48U])
}

/// SetLoraCadParams payload (LR2021_cmds_lora.cpp:55-61), preamble-only off
/// as RadioLib (LR2021.cpp:874)
pub fn lora_cad_params(symbols: u8, exit_mode: u8, timeout: u32, det_peak: u8) -> [u8; 7] {
    let [_, t2, t1, t0] = timeout.to_be_bytes();
    [
        symbols,
        LORA_CAD_PNR_DELTA_STANDARD & 0x0F,
        exit_mode,
        t2,
        t1,
        t0,
        det_peak & 0x7F,
    ]
}

/// CAD detection peak for `symbols` and SF (see [`CAD_DET_PEAK`])
pub fn cad_det_peak(symbols: u8, sf: SpreadingFactor) -> u8 {
    let row = symbols.clamp(1, 4) as usize - 1;
    CAD_DET_PEAK[row][sf.factor() as usize - 5]
}

/// Stat1 command status check, as RadioLib's SPIparseStatus
/// (LR_common.cpp:331-340): bits 3:1 FAIL (0) and PERR (1) are errors, and an
/// all-ones byte means nothing answered.
pub fn check_stat1(stat1: u8) -> Result<(), RadioError> {
    let status = (stat1 >> 1) & 0x07;
    if status < 2 || stat1 == 0xFF {
        Err(RadioError::OpError(stat1))
    } else {
        Ok(())
    }
}
