use crate::mod_params::*;

#[derive(Clone, Copy, PartialEq)]
#[allow(dead_code)]
#[allow(clippy::upper_case_acronyms)]
pub enum PacketType {
    GFSK = 0x00,
    LoRa = 0x01,
    None = 0x0F,
}

impl PacketType {
    pub const fn value(self) -> u8 {
        self as u8
    }
}

#[derive(Clone, Copy)]
pub enum IrqMask {
    None = 0x0000,
    TxDone = 0x0001,
    RxDone = 0x0002,
    PreambleDetected = 0x0004,
    SyncwordValid = 0x0008,
    HeaderValid = 0x0010,
    HeaderError = 0x0020,
    CRCError = 0x0040,
    CADDone = 0x0080,
    CADActivityDetected = 0x0100,
    RxTxTimeout = 0x0200,
    All = 0xFFFF,
}

impl IrqMask {
    pub fn value(self) -> u16 {
        self as u16
    }

    pub fn is_set(self, mask: u16) -> bool {
        self.value() & mask == self.value()
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
#[allow(clippy::upper_case_acronyms)]
pub enum Register {
    PacketParams = 0x0704,     // packet configuration
    PayloadLength = 0x0702,    // payload size
    LoraRxCodingRate = 0x0749, // received LoRa coding rate, bits 6:4
    FreqErrorRxCrc = 0x076B,   // frequency error and received CRC status
    /// Number of symbols given as SX126X_REG_LR_SYNCH_TIMEOUT[7:3] * 2 ^ (2*SX126X_REG_LR_SYNCH_TIMEOUT[2:0] + 1)
    /// Info from SDK (not present in user manual).
    SynchTimeout = 0x0706,
    CrcInitial = 0x06BC,            // GFSK CRC start value, then its polynomial
    Syncword = 0x06C0,              // Syncword values
    LoRaSyncword = 0x0740,          // LoRa Syncword value
    GeneratedRandomNumber = 0x0819, //32-bit generated random number
    AnaLNA = 0x08E2,                // disable the LNA
    AnaMixer = 0x08E5,              // disable the mixer
    RxGain = 0x08AC,                // RX gain (0x94: power saving, 0x96: rx boosted)
    XTATrim = 0x0911,               // device internal trimming capacitor
    OCP = 0x08E7,                   // over current protection max value
    RetentionList = 0x029F,         // retention list

    // From 15.4 DS.SX1261-2.W.APP, Rev2.2 Dec 2024
    // Optimizing the Inverted IQ Operation
    IQPolarity = 0x0736,

    // From 15.1 DS.SX1261-2.W.APP, Rev2.2 Dec 2024
    // Modulation Quality with 500kHz LoRa Bandwidth
    TxModulation = 0x0889,

    // From 15.2 DS.SX1261-2.W.APP, Rev2.2 Dec 2024
    // Better Resistance of the SX1261/2 Tx to Antenna Mismatch
    TxClampCfg = 0x08D8,

    // From 15.3 DS.SX1261-2.W.APP, Rev2.2 Dec 2024
    // Implicit Header Mode Timeout Behavior
    RTCCtrl = 0x0902, // RTC control (NB! Datasheet is wrongly showing 0x0920 in code example)
    EvtClr = 0x0944,  // event clear
}

impl Register {
    pub fn addr1(self) -> u8 {
        ((self as u16 & 0xFF00) >> 8) as u8
    }
    pub fn addr2(self) -> u8 {
        (self as u16 & 0x00FF) as u8
    }
}

#[derive(Clone, Copy, PartialEq)]
// `from_repr` lets the sx126x emulator dispatch a wire byte back to a variant
#[cfg_attr(all(test, lora_phy_upstream_tests), derive(strum::FromRepr))]
#[repr(u8)]
#[allow(dead_code)]
pub enum OpCode {
    GetStatus = 0xC0,
    WriteRegister = 0x0D,
    ReadRegister = 0x1D,
    WriteBuffer = 0x0E,
    ReadBuffer = 0x1E,
    SetSleep = 0x84,
    SetStandby = 0x80,
    SetFS = 0xC1,
    SetTx = 0x83,
    SetRx = 0x82,
    SetRxDutyCycle = 0x94,
    SetCAD = 0xC5,
    SetTxContinuousWave = 0xD1,
    SetTxContinuousPremable = 0xD2,
    SetPacketType = 0x8A,
    GetPacketType = 0x11,
    SetRFFrequency = 0x86,
    SetTxParams = 0x8E,
    SetPAConfig = 0x95,
    SetCADParams = 0x88,
    SetBufferBaseAddress = 0x8F,
    SetModulationParams = 0x8B,
    SetPacketParams = 0x8C,
    GetRxBufferStatus = 0x13,
    GetPacketStatus = 0x14,
    GetRSSIInst = 0x15,
    GetStats = 0x10,
    ResetStats = 0x00,
    CfgDIOIrq = 0x08,
    GetIrqStatus = 0x12,
    ClrIrqStatus = 0x02,
    Calibrate = 0x89,
    CalibrateImage = 0x98,
    SetRegulatorMode = 0x96,
    GetDeviceErrors = 0x17,
    ClearDeviceErrors = 0x07,
    SetTCXOMode = 0x97,
    SetTxFallbackMode = 0x93,
    SetDIO2AsRfSwitchCtrl = 0x9d,
    SetStopRxTimerOnPreamble = 0x9F,
    SetLoRaSymbTimeout = 0xA0,
}

impl OpCode {
    pub fn value(self) -> u8 {
        self as u8
    }
}

// See RM0453 Reference manual STM32WL5x advanced Arm®-based 32-bit MCUs with sub-GHz radio solution, section 5.8.5
#[derive(Clone, Copy, PartialEq)]
pub enum OpStatusErrorMask {
    Timeout = (0x03 << 1),
    ProcessingError = (0x04 << 1),
    ExecutionError = (0x05 << 1),
}

impl OpStatusErrorMask {
    pub fn is_error(status: u8) -> bool {
        let error_flags = status & 0x0e;
        OpStatusErrorMask::Timeout as u8 == error_flags
            || OpStatusErrorMask::ProcessingError as u8 == error_flags
            || OpStatusErrorMask::ExecutionError as u8 == error_flags
    }
}

#[derive(Clone, Copy)]
pub struct SleepParams {
    pub wakeup_rtc: bool, // get out of sleep mode if wakeup signal received from RTC
    pub reset: bool,
    pub warm_start: bool,
}

impl SleepParams {
    pub fn value(self) -> u8 {
        ((self.warm_start as u8) << 2) | ((self.reset as u8) << 1) | (self.wakeup_rtc as u8)
    }
}

#[derive(Clone, Copy, PartialEq)]
#[allow(dead_code)]
#[allow(clippy::upper_case_acronyms)]
pub enum StandbyMode {
    RC = 0x00,
    XOSC = 0x01,
}

impl StandbyMode {
    pub fn value(self) -> u8 {
        self as u8
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
pub enum RegulatorMode {
    UseLDO = 0x00,
    UseDCDC = 0x01,
}

impl RegulatorMode {
    pub fn value(self) -> u8 {
        self as u8
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct CalibrationParams {
    pub rc64k_enable: bool,     // calibrate RC64K clock
    pub rc13m_enable: bool,     // calibrate RC13M clock
    pub pll_enable: bool,       // calibrate PLL
    pub adc_pulse_enable: bool, // calibrate ADC Pulse
    pub adc_bulkn_enable: bool, // calibrate ADC bulkN
    pub adc_bulkp_enable: bool, // calibrate ADC bulkP
    pub img_enable: bool,
}

#[allow(dead_code)]
impl CalibrationParams {
    pub fn value(self) -> u8 {
        ((self.img_enable as u8) << 6)
            | ((self.adc_bulkp_enable as u8) << 5)
            | ((self.adc_bulkn_enable as u8) << 4)
            | ((self.adc_pulse_enable as u8) << 3)
            | ((self.pll_enable as u8) << 2)
            | ((self.rc13m_enable as u8) << 1)
            | (self.rc64k_enable as u8)
    }
}

#[allow(missing_docs)]
#[derive(Clone, Copy)]
pub enum TcxoCtrlVoltage {
    Ctrl1V6 = 0x00,
    Ctrl1V7 = 0x01,
    Ctrl1V8 = 0x02,
    Ctrl2V2 = 0x03,
    Ctrl2V4 = 0x04,
    Ctrl2V7 = 0x05,
    Ctrl3V0 = 0x06,
    Ctrl3V3 = 0x07,
}

#[allow(missing_docs)]
impl TcxoCtrlVoltage {
    pub fn value(self) -> u8 {
        self as u8
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
#[allow(clippy::enum_variant_names)]
pub enum RampTime {
    Ramp10Us = 0x00,
    Ramp20Us = 0x01,
    Ramp40Us = 0x02,
    Ramp80Us = 0x03,
    Ramp200Us = 0x04,
    Ramp800Us = 0x05,
    Ramp1700Us = 0x06,
    Ramp3400Us = 0x07,
}

impl RampTime {
    pub fn value(self) -> u8 {
        self as u8
    }
}

pub fn spreading_factor_value(spreading_factor: SpreadingFactor) -> Result<u8, RadioError> {
    match spreading_factor {
        SpreadingFactor::_5 => Ok(0x05),
        SpreadingFactor::_6 => Ok(0x06),
        SpreadingFactor::_7 => Ok(0x07),
        SpreadingFactor::_8 => Ok(0x08),
        SpreadingFactor::_9 => Ok(0x09),
        SpreadingFactor::_10 => Ok(0x0A),
        SpreadingFactor::_11 => Ok(0x0B),
        SpreadingFactor::_12 => Ok(0x0C),
    }
}

pub fn bandwidth_value(bandwidth: Bandwidth) -> Result<u8, RadioError> {
    match bandwidth {
        Bandwidth::_7KHz => Ok(0x00),
        Bandwidth::_10KHz => Ok(0x08),
        Bandwidth::_15KHz => Ok(0x01),
        Bandwidth::_20KHz => Ok(0x09),
        Bandwidth::_31KHz => Ok(0x02),
        Bandwidth::_41KHz => Ok(0x0a),
        Bandwidth::_62KHz => Ok(0x03),
        Bandwidth::_125KHz => Ok(0x04),
        Bandwidth::_250KHz => Ok(0x05),
        Bandwidth::_500KHz => Ok(0x06),
        Bandwidth::_203KHz | Bandwidth::_406KHz | Bandwidth::_812KHz | Bandwidth::_1000KHz => {
            Err(RadioError::UnavailableBandwidth)
        }
    }
}

/// GFSK receive filters: bandwidth in Hz and its code (datasheet Table
/// 13-45), narrowest first
const GFSK_RX_BANDWIDTHS: [(u32, u8); 21] = [
    (4_800, 0x1F),
    (5_800, 0x17),
    (7_300, 0x0F),
    (9_700, 0x1E),
    (11_700, 0x16),
    (14_600, 0x0E),
    (19_500, 0x1D),
    (23_400, 0x15),
    (29_300, 0x0D),
    (39_000, 0x1C),
    (46_900, 0x14),
    (58_600, 0x0C),
    (78_200, 0x1B),
    (93_800, 0x13),
    (117_300, 0x0B),
    (156_200, 0x1A),
    (187_200, 0x12),
    (234_300, 0x0A),
    (312_000, 0x19),
    (373_600, 0x11),
    (467_000, 0x09),
];

/// SetModulationParams for GFSK (datasheet 13.4.5): bit rate as
/// 32 * 32 MHz / rate, no pulse shaping, the next wider receive filter (the
/// widest for more), deviation in steps of 32 MHz / 2^25
pub fn gfsk_modulation_params(params: &GfskParams) -> Result<[u8; 9], RadioError> {
    if !(600..=300_000).contains(&params.bitrate_bps) || !(600..=200_000).contains(&params.deviation_hz) {
        return Err(RadioError::InvalidConfiguration);
    }
    let br = (32 * 32_000_000 / params.bitrate_bps).to_be_bytes();
    let dev = (((u64::from(params.deviation_hz) << 25) / 32_000_000) as u32).to_be_bytes();
    let filter = GFSK_RX_BANDWIDTHS
        .iter()
        .find(|(hz, _)| *hz >= params.rx_bandwidth_hz)
        .map_or(0x09, |(_, code)| *code);
    const SHAPING_NONE: u8 = 0x00;
    Ok([
        OpCode::SetModulationParams.value(),
        br[1],
        br[2],
        br[3],
        SHAPING_NONE,
        filter,
        dev[1],
        dev[2],
        dev[3],
    ])
}

/// SetPacketParams for GFSK (datasheet 13.4.6): a 32-bit sync word, no
/// address filter, a length byte in front of the payload, inverted CRC-16,
/// no whitening
pub fn gfsk_packet_params(preamble_bits: u16, payload_len: u8) -> Result<[u8; 10], RadioError> {
    if preamble_bits < u16::from(GFSK_PREAMBLE_DETECT_BITS) {
        return Err(RadioError::InvalidConfiguration);
    }
    // 0x04 for 8 bits, one more for every 8 after them
    const DETECT: u8 = 0x03 + GFSK_PREAMBLE_DETECT_BITS / 8;
    const SYNC_WORD_BITS: u8 = 32;
    const NO_ADDRESS: u8 = 0x00;
    const VARIABLE_LENGTH: u8 = 0x01;
    const CRC_2_BYTE_INVERTED: u8 = 0x06;
    const NO_WHITENING: u8 = 0x00;
    let [p1, p0] = preamble_bits.to_be_bytes();
    Ok([
        OpCode::SetPacketParams.value(),
        p1,
        p0,
        DETECT,
        SYNC_WORD_BITS,
        NO_ADDRESS,
        VARIABLE_LENGTH,
        payload_len,
        CRC_2_BYTE_INVERTED,
        NO_WHITENING,
    ])
}

pub fn coding_rate_value(coding_rate: CodingRate) -> Result<u8, RadioError> {
    match coding_rate {
        CodingRate::_4_5 => Ok(0x01),
        CodingRate::_4_6 => Ok(0x02),
        CodingRate::_4_7 => Ok(0x03),
        CodingRate::_4_8 => Ok(0x04),
    }
}

#[derive(Clone, Copy)]
pub enum CADSymbols {
    _1 = 0x00,
    _2 = 0x01,
    _4 = 0x02,
    _8 = 0x03,
    _16 = 0x04,
}

impl CADSymbols {
    pub fn value(self) -> u8 {
        self as u8
    }
}
