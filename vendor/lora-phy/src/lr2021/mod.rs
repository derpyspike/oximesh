//! Semtech LR2021 transceiver driver (LoRa, GFSK, FLRC and ADS-B receive).
//!
//! Ported from RadioLib 7.7.1 (`src/modules/LR2021/`), with the board-level
//! behaviour Meshtastic/Nexus uses on real boards (`src/mesh/LR20x0Interface.cpp`
//! and the LR2021 variants), FLRC from RadioLib 7.8.1's `beginFLRC`, and
//! ADS-B receive on the OOK detector from its `ADSB_Receive` example.
//! FSK, other OOK uses, LR-FHSS and ranging are not ported;
//! [`Lr2021::execute_command`](crate::lr2021::Lr2021::execute_command) and
//! friends leave room for them.
//!
//! # SPI protocol
//!
//! Commands are a 16-bit opcode plus parameters in one transaction. A command
//! that returns data is followed, once BUSY is low, by a separate read
//! transaction that clocks two status bytes (stat1, stat2) and then the data.
//! A command-less read of six bytes returns stat1, stat2 and the 32-bit IRQ
//! status. The RX FIFO is read in a single transaction: the ReadRxFifo opcode,
//! then the data, without status bytes.
//!
//! # Board wiring
//!
//! Use any [`InterfaceVariant`] with a BUSY-aware `wait_on_busy`, for example
//! [`GenericLr1110InterfaceVariant`](crate::iv::GenericLr1110InterfaceVariant)
//! with the host pin wired to the DIO in
//! [`Config::irq_dio`](crate::lr2021::Config::irq_dio). Board-specific
//! settings (TCXO, RF-switch DIOs, PA tables, IRQ DIO) live in
//! [`Config`](crate::lr2021::Config).
//!
//! # Detecting the chip
//!
//! [`lr2021_probe`](crate::lr2021::lr2021_probe) identifies an LR2021 before
//! a driver exists. The raw sequence, after reset with BUSY low:
//!
//! 1. Transaction 1, MOSI `01 01` (GetVersion).
//! 2. Wait for BUSY low (the probe waits 1 ms instead).
//! 3. Transaction 2, four bytes clocked with MOSI `00`: MISO is
//!    `stat1 stat2 major minor`. RadioLib's `findChip` accepts major `0x01`,
//!    minor `0x18` (LR2021.cpp:766-767). LR11xx chips answer the same opcode
//!    with a different layout, so a match on the version bytes is what
//!    tells them apart.

#![allow(missing_docs)]

pub mod radio_kind_params;
#[cfg(test)]
mod test;

use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::spi::{Operation, SpiDevice};

use radio_kind_params::*;
pub use radio_kind_params::{
    DEFAULT_PA_TABLE_HF, DEFAULT_PA_TABLE_LF, EXPECTED_VERSION, PA_TABLE_LEN, PA_TABLE_LF_DATASHEET_915, PaTable,
    PaTableEntry, RfSwitchDio, TcxoVoltage, Version, irq, rf_switch,
};

use crate::mod_params::*;
use crate::mod_traits::IrqState;
use crate::{InterfaceVariant, RadioKind};

/// RadioLib's TCXO start time (LR2021.h:548, setTCXO default delay)
pub const DEFAULT_TCXO_START_TIME_US: u32 = 1_000_000;

/// Board configuration for an LR2021
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// TCXO supply on DIO3, or `None` for a crystal. Default `None`, which is
    /// what Nexus does when a variant defines no `LR2021_DIO3_TCXO_VOLTAGE`
    /// (RadioLib itself defaults to 1.6 V). Known boards: SenseCAP
    /// Mesh-Tracker X1 and RAK3401+RAK13700 1.6 V, ProMicro DIY 1.8 V,
    /// T-Beam 1W 3.0 V.
    pub tcxo: Option<TcxoVoltage>,
    /// How long the chip waits for the TCXO, in microseconds. Default
    /// [`DEFAULT_TCXO_START_TIME_US`] (1 s), RadioLib's default.
    pub tcxo_start_time_us: u32,
    /// The chip DIO (5..=11) routed to the host IRQ pin. Default 5, RadioLib's
    /// `irqDioNum`. X1 and RAK3401 use 8, ProMicro DIY 9, T-Beam 1W 10.
    pub irq_dio: u8,
    /// DIOs the chip drives as RF-switch lines (RadioLib setRfSwitchTable).
    /// Default empty (no DIO switch, as on the X1). The ProMicro DIY table
    /// (Nexus `nrf52_promicro_diy_tcxo/rfswitch.h`) is
    /// `[{5, RX|TX}, {6, TX}, {7, 0}, {8, RX|TX}]` with [`rf_switch`] bits.
    pub rf_switch: &'static [RfSwitchDio],
    /// LF PA table, or `None` for [`DEFAULT_PA_TABLE_LF`] (RadioLib's).
    /// Nexus boards with `LR2021_CUSTOM_PA_TABLE` use
    /// [`PA_TABLE_LF_DATASHEET_915`], only at 500..=1000 MHz.
    pub pa_table_lf: Option<&'static PaTable>,
    /// HF PA table, or `None` for [`DEFAULT_PA_TABLE_HF`] (RadioLib's)
    pub pa_table_hf: Option<&'static PaTable>,
    /// RX gain boost level 0..=7 on the LF path. Default 0, RadioLib's
    /// default; Meshtastic uses 7 when boosted RX gain is on.
    pub rx_boost_lf: u8,
    /// RX gain boost level 0..=7 on the HF path. Default 4, RadioLib's default.
    pub rx_boost_hf: u8,
    /// CAD length in symbols below 1.5 GHz. Default 4, Nexus `NUM_SYM_CAD`
    /// (RadioLib scans 2).
    pub cad_symbols_lf: u8,
    /// CAD length in symbols on the HF path. Default 8, Nexus
    /// `NUM_SYM_CAD_24GHZ`.
    pub cad_symbols_hf: u8,
    /// Transmit with the long interleaver, except at 4/7 which has none
    /// (Meshtastic `setCodingRate(cr, cr != 7)`)
    pub long_interleave: bool,
    /// The DC-DC (SIMO) regulator, else LDO only. Nexus `applyRegulator`:
    /// DC-DC unless the variant defines `LR2021_REGULATOR_LDO` (modules
    /// without the SIMO inductor, such as the X1). Default false.
    pub dcdc: bool,
    /// DIOs held as a static high GPIO after the RF switch is set up, as
    /// Nexus `LR2021_DIO7_PAEN_ALWAYS_HIGH` (the NiceRF modules' DIO7 PA
    /// enable). Default none.
    pub gpio_high: &'static [u8],
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tcxo: None,
            tcxo_start_time_us: DEFAULT_TCXO_START_TIME_US,
            irq_dio: 5,
            rf_switch: &[],
            pa_table_lf: None,
            pa_table_hf: None,
            rx_boost_lf: RX_BOOST_LF_DEFAULT,
            rx_boost_hf: RX_BOOST_HF_DEFAULT,
            cad_symbols_lf: 4,
            cad_symbols_hf: 8,
            long_interleave: false,
            dcdc: false,
            gpio_high: &[],
        }
    }
}

/// RadioKind implementation for the LR2021
pub struct Lr2021<SPI, IV> {
    spi: SPI,
    iv: IV,
    config: Config,
    /// The last programmed frequency is above 1.5 GHz (HF path and PA)
    high_freq: bool,
    /// Frequency of the last front-end calibration
    calibrated_hz: Option<u32>,
    /// The last programmed frequency, which the DC-DC workaround sets again
    frequency_hz: Option<u32>,
    /// Multi-SF side detectors (Nexus TIER), written after every SetRx
    sides: [SideDetector; 3],
    side_count: usize,
    /// SF and whole-kHz bandwidth of the last SetLoraModulationParams
    main_sf: u8,
    bw_khz: u32,
    /// Detector of the last GetLoraPacketStatus: 0 main, 1..=3 side
    rx_detector: u8,
    /// The main detector's single-byte sync word, written again on every RX
    /// arm (0: not set yet)
    main_sync: u8,
    /// Header coding rate of the last GetLoraPacketStatus
    rx_coding_rate: u8,
    rx_no_crc: bool,
    /// Frequency error in Hz of the last GetLoraPacketStatus
    rx_freq_offset_hz: i32,
    /// FLRC while set: modulation and packet parameters program FLRC
    flrc: Option<FlrcParams>,
    /// GFSK while set, read through [`Self::gfsk`]
    gfsk: Option<GfskParams>,
    /// ADS-B receive: the OOK modem on 1090 MHz, no transmitting
    adsb: bool,
    /// Raw convolutional coding rate in every SetLoraModulationParams (C++
    /// Nexus `CONVOLUTIONAL`), 0 for the configured one. Kept across
    /// `init_lora`, as C++ applies it again after every begin.
    convolutional: u8,
    /// The TCXO is set up (`init_lora` ran since the last reset), so standby
    /// may keep it running. Before that, standby stays on the RC oscillator.
    tcxo_ready: bool,
    /// Settings the chip holds, so the same write again is skipped
    written: Written,
    /// Bytes of the frame coming in already read out of the RX FIFO
    rx_have: u16,
    /// The RX FIFO threshold fired: read the frame out as it arrives
    rx_streaming: bool,
}

/// Settings written to the chip since the last reset, sleep, TCXO setup or
/// packet type change, which keep in standby, RX and TX. Writing one again
/// with the same value is skipped, and so is the DC-DC workaround RadioLib
/// writes after it (after every write that is sent, it still follows): every
/// command is a BUSY wait and an SPI
/// transaction, and re-arming RX after a send took ~29 of them, ~8 ms in
/// which an FLRC node heard nothing (2026-12-19).
#[derive(Clone, Copy, Default)]
struct Written {
    /// Opcode and parameters of the last modulation params
    modulation: Option<(OpCode, [u8; 2])>,
    /// The last SetRxPath (path, boost)
    rx_path: Option<(u8, u8)>,
    /// The last SetRfFrequency
    frequency_hz: Option<u32>,
    /// The last SetDioIrqConfig mask
    irq_mask: Option<u32>,
    /// The last SetPaConfig and SetTxParams
    pa: Option<([u8; 3], [u8; 2])>,
    /// ConfigFifoIrq for FLRC receive is set
    fifo_irq: bool,
}

impl<SPI, IV> Lr2021<SPI, IV>
where
    SPI: SpiDevice<u8>,
    IV: InterfaceVariant,
{
    /// Create an LR2021 radio kind
    pub fn new(spi: SPI, iv: IV, config: Config) -> Self {
        Self {
            spi,
            iv,
            config,
            high_freq: false,
            calibrated_hz: None,
            frequency_hz: None,
            written: Written::default(),
            rx_have: 0,
            rx_streaming: false,
            sides: [SideDetector::default(); 3],
            side_count: 0,
            main_sf: 0,
            bw_khz: 0,
            rx_detector: 0,
            main_sync: 0,
            rx_coding_rate: 0,
            rx_no_crc: false,
            rx_freq_offset_hz: 0,
            flrc: None,
            gfsk: None,
            adsb: false,
            convolutional: 0,
            tcxo_ready: false,
        }
    }

    /// The chip runs LoRa (not FLRC, GFSK or ADS-B)
    fn lora(&self) -> bool {
        self.flrc.is_none() && self.gfsk().is_none() && !self.adsb
    }

    /// The GFSK settings while the chip runs GFSK. Always `None` without the
    /// `gfsk` feature, which leaves all GFSK code out.
    fn gfsk(&self) -> Option<GfskParams> {
        if cfg!(feature = "gfsk") { self.gfsk } else { None }
    }

    /// The side-detector table to the chip, unless empty or parked (a TX
    /// left the main SF at or above a side SF).
    async fn write_side_detectors(&mut self) -> Result<(), RadioError> {
        if self.side_count == 0 {
            return Ok(());
        }
        let sides = &self.sides[..self.side_count];
        if let Ok(SideTable::Write(config, sync)) = side_table(sides, self.main_sf, self.bw_khz) {
            let n = self.side_count;
            self.command(OpCode::SetLoraSideDetConfig, &config[..n]).await?;
            self.command(OpCode::SetLoraSideDetSyncword, &sync[..n]).await?;
        }
        Ok(())
    }

    // =========================================================================
    // Low-level access, for extension code
    // =========================================================================

    /// Send a command (16-bit opcode and parameters) that returns nothing
    pub async fn execute_command(&mut self, cmd: &[u8]) -> Result<(), RadioError> {
        self.write(cmd).await
    }

    /// Send a command and read its response (status bytes stripped and
    /// checked)
    pub async fn execute_command_with_response(&mut self, cmd: &[u8], response: &mut [u8]) -> Result<(), RadioError> {
        self.read(cmd, response).await
    }

    /// Send a command with a payload appended in the same transaction
    pub async fn execute_command_with_payload(&mut self, cmd: &[u8], payload: &[u8]) -> Result<(), RadioError> {
        self.iv.wait_on_busy().await?;
        let mut ops = [Operation::Write(cmd), Operation::Write(payload)];
        self.spi.transaction(&mut ops).await.map_err(|_| RadioError::SPI)?;
        self.iv.wait_on_busy().await
    }

    /// Wait for BUSY to go low
    pub async fn wait_on_busy(&mut self) -> Result<(), RadioError> {
        self.iv.wait_on_busy().await
    }

    /// Read the firmware version (GetVersion, LR2021_cmds_chip_control.cpp:197)
    pub async fn get_version(&mut self) -> Result<Version, RadioError> {
        let mut buf = [0u8; 2];
        self.read(&OpCode::GetVersion.bytes(), &mut buf).await?;
        Ok(Version {
            major: buf[0],
            minor: buf[1],
        })
    }

    /// Read the error flags (GetErrors, LR2021_cmds_chip_control.cpp:209)
    pub async fn get_errors(&mut self) -> Result<u16, RadioError> {
        let mut buf = [0u8; 2];
        self.read(&OpCode::GetErrors.bytes(), &mut buf).await?;
        Ok(u16::from_be_bytes(buf))
    }

    /// Clear the error flags
    pub async fn clear_errors(&mut self) -> Result<(), RadioError> {
        self.command(OpCode::ClearErrors, &[]).await
    }

    // =========================================================================
    // SPI transport
    // =========================================================================

    async fn write(&mut self, cmd: &[u8]) -> Result<(), RadioError> {
        self.iv.wait_on_busy().await?;
        self.spi.write(cmd).await.map_err(|_| RadioError::SPI)?;
        trace!("write: {=[u8]:02x}", cmd);
        self.iv.wait_on_busy().await
    }

    /// Opcode plus up to 11 parameter bytes, sent as one transaction
    async fn command(&mut self, opcode: OpCode, params: &[u8]) -> Result<(), RadioError> {
        let mut buf = [0u8; 13];
        let len = 2 + params.len();
        buf[..2].copy_from_slice(&opcode.bytes());
        buf[2..len].copy_from_slice(params);
        self.write(&buf[..len]).await
    }

    /// Command transaction, then a read transaction with two status bytes in
    /// front of the data (LRxxxx::SPIcommand, LR_common.cpp:398-417)
    async fn read(&mut self, cmd: &[u8], data: &mut [u8]) -> Result<(), RadioError> {
        self.write(cmd).await?;
        let mut status = [0u8; 2];
        let mut ops = [Operation::Read(&mut status), Operation::Read(data)];
        self.spi.transaction(&mut ops).await.map_err(|_| RadioError::SPI)?;
        self.iv.wait_on_busy().await?;
        trace!("read: {=[u8]:02x} -> stat {=[u8]:02x}", cmd, status);
        check_stat1(status[0])
    }

    /// Command-less read of stat1, stat2 and the IRQ status
    /// (LRxxxx::getIrqStatus / getStatus, LR_common.cpp:30-39, 192-206)
    async fn read_status(&mut self) -> Result<(u8, u8, u32), RadioError> {
        self.iv.wait_on_busy().await?;
        let mut buf = [0u8; 6];
        self.spi.read(&mut buf).await.map_err(|_| RadioError::SPI)?;
        self.iv.wait_on_busy().await?;
        let irq = u32::from_be_bytes([buf[2], buf[3], buf[4], buf[5]]);
        Ok((buf[0], buf[1], irq))
    }

    /// ReadRxFifo: one transaction without status bytes
    /// (LR2021_cmds_chip_control.cpp:11-17)
    async fn read_rx_fifo(&mut self, into: &mut [u8]) -> Result<(), RadioError> {
        if into.is_empty() {
            return Ok(());
        }
        self.iv.wait_on_busy().await?;
        let op = OpCode::ReadRxFifo.bytes();
        let mut ops = [Operation::Write(&op), Operation::Read(into)];
        self.spi.transaction(&mut ops).await.map_err(|_| RadioError::SPI)?;
        self.iv.wait_on_busy().await
    }

    /// Status of the command just run, as RadioLib's paranoid SPI check
    /// (LRxxxx::SPIcheckStatus, LR_common.cpp:342-353)
    async fn check_last_command(&mut self) -> Result<(), RadioError> {
        let (stat1, _, _) = self.read_status().await?;
        check_stat1(stat1)
    }

    // =========================================================================
    // Commands
    // =========================================================================

    /// ReadRegMem32 of one word (LR2021_cmds_chip_control.cpp:40-73)
    /// GetRssiInst (LR2021_cmds_radio.cpp:159-167): the RSSI in -0.5 dBm
    /// steps
    async fn rssi_inst_raw(&mut self) -> Result<i32, RadioError> {
        let mut buf = [0u8; 2];
        self.read(&OpCode::GetRssiInst.bytes(), &mut buf).await?;
        Ok(((buf[0] as i32) << 1) | ((buf[1] as i32 >> 7) & 0x01))
    }

    async fn read_reg(&mut self, addr: u32) -> Result<u32, RadioError> {
        let [op1, op0] = OpCode::ReadRegMem32.bytes();
        let [_, a2, a1, a0] = addr.to_be_bytes();
        let mut buf = [0u8; 4];
        self.read(&[op1, op0, a2, a1, a0, 1], &mut buf).await?;
        Ok(u32::from_be_bytes(buf))
    }

    /// WriteRegMem32 of one word (LR2021_cmds_chip_control.cpp:22-29)
    async fn write_reg(&mut self, addr: u32, data: u32) -> Result<(), RadioError> {
        let [_, a2, a1, a0] = addr.to_be_bytes();
        let [d3, d2, d1, d0] = data.to_be_bytes();
        self.command(OpCode::WriteRegMem32, &[a2, a1, a0, d3, d2, d1, d0]).await
    }

    async fn write_reg_mask(&mut self, addr: u32, mask: u32, data: u32) -> Result<(), RadioError> {
        self.command(OpCode::WriteRegMemMask32, &write_reg_mask_params(addr, mask, data))
            .await
    }

    /// The DC-DC switcher settings for the current modulation and band, as
    /// RadioLib 7.8.1 writes them after every SetRxPath and modulation
    /// change (`setDCDCworkaround`). The workaround ends by setting the
    /// frequency again, without a calibration.
    async fn dcdc_workaround(&mut self) -> Result<(), RadioError> {
        let adc_ctrl = self.read_reg(REG_DCDC_ADC_CTRL).await?;
        let values = dcdc_workaround(adc_ctrl, self.high_freq);
        self.write_dcdc(values).await
    }

    /// Modulation params and the DC-DC workaround after them, unless the
    /// chip already holds these (see [`Written`]).
    async fn write_modulation(&mut self, opcode: OpCode, params: [u8; 2]) -> Result<(), RadioError> {
        if self.written.modulation == Some((opcode, params)) {
            return Ok(());
        }
        self.written.modulation = None;
        self.command(opcode, &params).await?;
        self.dcdc_workaround().await?;
        self.written.modulation = Some((opcode, params));
        Ok(())
    }

    /// RadioLib's `resetDCDCworkaround`, after every SetPacketType
    async fn reset_dcdc_workaround(&mut self) -> Result<(), RadioError> {
        self.write_dcdc(DCDC_RESET).await
    }

    async fn write_dcdc(&mut self, (upper, lower, freq_lf): (u32, u32, u32)) -> Result<(), RadioError> {
        self.write_reg_mask(REG_DCDC_SWITCHER, 0x0F << 20, upper << 20).await?;
        self.write_reg_mask(REG_DCDC_SWITCHER, 0x0F << 16, lower << 16).await?;
        self.write_reg(REG_DCDC_FREQ_LF, freq_lf).await?;
        if let Some(hz) = self.frequency_hz {
            self.written.frequency_hz = None;
            self.command(OpCode::SetRfFrequency, &hz.to_be_bytes()).await?;
            self.written.frequency_hz = Some(hz);
        }
        Ok(())
    }

    /// SetPacketType, then the DC-DC reset RadioLib 7.8.1 does after it
    /// (LR2021_cmds_radio.cpp:113-119)
    async fn set_packet_type(&mut self, packet_type: u8) -> Result<(), RadioError> {
        self.written = Written::default();
        self.command(OpCode::SetPacketType, &[packet_type]).await?;
        self.reset_dcdc_workaround().await
    }

    async fn clear_irq(&mut self, flags: u32) -> Result<(), RadioError> {
        self.command(OpCode::ClearIrq, &flags.to_be_bytes()).await
    }

    async fn set_dio_irq_config(&mut self, mask: u32) -> Result<(), RadioError> {
        if self.written.irq_mask == Some(mask) {
            return Ok(());
        }
        self.written.irq_mask = None;
        let [m3, m2, m1, m0] = mask.to_be_bytes();
        self.command(OpCode::SetDioIrqConfig, &[self.config.irq_dio, m3, m2, m1, m0])
            .await?;
        self.written.irq_mask = Some(mask);
        Ok(())
    }

    /// SetDioFunction (LR2021_cmds_chip_control.cpp:216-219)
    async fn set_dio_function(&mut self, dio: u8, function: u8, pull: u8) -> Result<(), RadioError> {
        self.command(OpCode::SetDioFunction, &[dio, (function & 0xF0) | (pull & 0x0F)])
            .await
    }

    /// TCXO on DIO3, as RadioLib setTCXO (LR2021_config.cpp:431-479): clear a
    /// pending XOSC start error, then SetTcxoMode
    async fn set_tcxo(&mut self, voltage: TcxoVoltage) -> Result<(), RadioError> {
        // RadioLib LR2021::setTCXO: force the RC oscillator first.
        self.command(OpCode::SetStandby, &[STANDBY_RC]).await?;
        self.tcxo_ready = false;
        self.written = Written::default();
        if self.get_errors().await? & HF_XOSC_START_ERR != 0 {
            self.clear_errors().await?;
        }
        let start = us_to_timer_steps(self.config.tcxo_start_time_us as u64).max(1);
        let [s3, s2, s1, s0] = start.to_be_bytes();
        self.command(OpCode::SetTcxoMode, &[voltage as u8 & 0x07, s3, s2, s1, s0])
            .await
    }

    /// Front-end (image) calibration, retried while it fails on RSSI
    /// saturation (LR2021_config.cpp:97-134)
    async fn calibrate_front_end(&mut self, frequency_in_hz: u32) -> Result<(), RadioError> {
        // Rare (a move of 20 MHz or more): everything is written again after.
        self.written = Written::default();
        let [w1, w0] = front_end_cal_word(frequency_in_hz).to_be_bytes();
        let mut result = Ok(());
        for _ in 0..MAX_CAL_ATTEMPTS {
            self.command(OpCode::CalibFrontEnd, &[w1, w0, 0, 0, 0, 0]).await?;
            result = self.check_last_command().await;
            if result.is_ok() {
                self.calibrated_hz = Some(frequency_in_hz);
                return Ok(());
            }
            let errors = self.get_errors().await?;
            warn!("front-end calibration failed, errors 0x{:04x}", errors);
            if errors & SRC_SATURATION_CALIB_ERR == 0 {
                break;
            }
            // RadioLib waits a little before the next attempt, so a strong
            // signal on air can pass (review M-17.7).
            self.iv.delay_ms(CAL_RETRY_DELAY_MS).await;
        }
        result
    }

    /// SetRxPath for the current band with the configured boost
    /// (LR2021.cpp:978, LR2021_cmds_radio.cpp:154-157)
    async fn set_rx_path(&mut self) -> Result<(), RadioError> {
        let (path, boost) = if self.adsb {
            (RX_PATH_LF, ADSB_RX_BOOST)
        } else if self.high_freq {
            (RX_PATH_HF, self.config.rx_boost_hf)
        } else {
            (RX_PATH_LF, self.config.rx_boost_lf)
        };
        let rx_path = (path & 0x01, boost & 0x07);
        if self.written.rx_path == Some(rx_path) {
            return Ok(());
        }
        self.written.rx_path = None;
        self.command(OpCode::SetRxPath, &[rx_path.0, rx_path.1]).await?;
        self.dcdc_workaround().await?;
        self.written.rx_path = Some(rx_path);
        Ok(())
    }

    async fn start_cad(
        &mut self,
        mdltn_params: &ModulationParams,
        exit_mode: u8,
        timeout: u32,
    ) -> Result<(), RadioError> {
        let symbols = if mdltn_params.frequency_in_hz > LF_CUTOFF_HZ {
            self.config.cad_symbols_hf
        } else {
            self.config.cad_symbols_lf
        };
        let det_peak = cad_det_peak(symbols, mdltn_params.spreading_factor);
        self.command(
            OpCode::SetLoraCadParams,
            &lora_cad_params(symbols, exit_mode, timeout, det_peak),
        )
        .await?;
        self.command(OpCode::SetLoraCad, &[]).await
    }

    fn interpret_irq_flags(flags: u32, radio_mode: RadioMode) -> Result<Option<IrqState>, RadioError> {
        debug!("irq flags 0x{:08x} in radio mode {}", flags, radio_mode);
        let set = |bit: u32| flags & bit != 0;
        match radio_mode {
            RadioMode::Transmit => {
                if set(irq::TX_DONE) {
                    return Ok(Some(IrqState::Done));
                }
                if set(irq::TIMEOUT) {
                    return Err(RadioError::TransmitTimeout);
                }
            }
            RadioMode::Receive(_) => {
                if set(irq::LORA_HDR_CRC_ERROR) {
                    return Err(RadioError::HeaderError);
                }
                if set(irq::CRC_ERROR) {
                    return Err(RadioError::CrcError);
                }
                if set(irq::RX_DONE) {
                    return Ok(Some(IrqState::Done));
                }
                if set(irq::TIMEOUT) {
                    return Err(RadioError::ReceiveTimeout);
                }
                if set(irq::LORA_HEADER_VALID) {
                    return Ok(Some(IrqState::HeaderReceived));
                }
                if set(irq::PREAMBLE_DETECTED) {
                    return Ok(Some(IrqState::PreambleReceived));
                }
            }
            // As RadioLib getChannelScanResult (LR2021.cpp:683-690): a
            // detection counts even before CadDone
            RadioMode::ChannelActivityDetection => {
                if set(irq::CAD_DETECTED) {
                    return Ok(Some(IrqState::CadDetected));
                }
                if set(irq::CAD_DONE) {
                    return Ok(Some(IrqState::Done));
                }
            }
            RadioMode::Sleep | RadioMode::Standby | RadioMode::Listen | RadioMode::FrequencySynthesis => {}
        }
        Ok(None)
    }
}

impl<SPI, IV> RadioKind for Lr2021<SPI, IV>
where
    SPI: SpiDevice<u8>,
    IV: InterfaceVariant,
{
    // RadioLib sleeps with configuration retention by default and wakes with
    // only a NOP and SetStandby (LR2021.cpp:444-478). Not bench-verified.
    const SUPPORTS_WARM_START: bool = true;

    async fn init_lora(&mut self, sync_word: u16) -> Result<(), RadioError> {
        if !(5..=11).contains(&self.config.irq_dio) {
            return Err(RadioError::InvalidConfiguration);
        }
        if let Some(voltage) = self.config.tcxo {
            self.set_tcxo(voltage).await?;
        }

        // RadioLib LR2021::config (LR2021.cpp:795-838). With a TCXO, Nexus
        // `setStandbyXOSC(true)` keeps it running after RX/TX, which saves
        // its start-up on every transition.
        let fallback = if self.config.tcxo.is_some() {
            FALLBACK_MODE_STBY_XOSC
        } else {
            FALLBACK_MODE_STBY_RC
        };
        self.command(OpCode::SetRxTxFallbackMode, &[fallback]).await?;
        self.clear_irq(irq::ALL).await?;
        // DIO5 only accepts a pull-up in sleep (LR2021.cpp:810-811)
        let pull = if self.config.irq_dio == 5 {
            DIO_SLEEP_PULL_UP
        } else {
            DIO_SLEEP_PULL_DOWN
        };
        self.set_dio_function(self.config.irq_dio, DIO_FUNCTION_IRQ, pull)
            .await?;
        self.command(OpCode::Calibrate, &[CALIBRATE_ALL]).await?;
        self.check_last_command().await?;
        self.set_packet_type(PACKET_TYPE_LORA).await?;
        self.flrc = None;
        self.gfsk = None;
        self.adsb = false;

        // RadioLib setRfSwitchTable (LR2021_config.cpp:200-225)
        for sw in self.config.rf_switch {
            if !(5..=11).contains(&sw.dio) {
                return Err(RadioError::InvalidConfiguration);
            }
            let pull = if sw.dio == 5 {
                DIO_SLEEP_PULL_UP
            } else {
                DIO_SLEEP_PULL_AUTO
            };
            self.set_dio_function(sw.dio, DIO_FUNCTION_RF_SWITCH, pull).await?;
            self.command(OpCode::SetDioRfSwitchConfig, &[sw.dio, sw.modes]).await?;
        }
        // Nexus LR2021_DIO7_PAEN_ALWAYS_HIGH (its RadioLib patch, after
        // setRfSwitchTable): a static high output with a pull-up in sleep.
        for &dio in self.config.gpio_high {
            if !(5..=11).contains(&dio) {
                return Err(RadioError::InvalidConfiguration);
            }
            self.set_dio_function(dio, DIO_FUNCTION_GPIO_OUTPUT_HIGH, DIO_SLEEP_PULL_UP)
                .await?;
        }
        // Nexus applyRegulator: SetRegMode is refused outside STBY_RC. A
        // refusal is not fatal there (it logs and carries on), nor here.
        self.command(OpCode::SetStandby, &[STANDBY_RC]).await?;
        let mode = if self.config.dcdc {
            REG_MODE_SIMO_NORMAL
        } else {
            REG_MODE_SIMO_OFF
        };
        self.command(OpCode::SetRegMode, &[mode]).await?;
        let _ = self.check_last_command().await;
        self.tcxo_ready = self.config.tcxo.is_some();

        self.calibrated_hz = None;
        self.frequency_hz = None;
        self.written = Written::default();
        self.set_lora_sync_word(sync_word).await
    }

    async fn set_lora_sync_word(&mut self, sync_word: u16) -> Result<(), RadioError> {
        if !self.lora() {
            return Err(RadioError::InvalidRadioMode);
        }
        // The chip takes the single-byte form: Meshtastic 0x24B4 -> 0x2B,
        // hybrid 0x14B4 -> 0x1B (Nexus passes 0x2B to lora.begin)
        let word = sync_word_to_legacy(sync_word)?;
        self.command(OpCode::SetLoraSyncword, &[word]).await?;
        self.main_sync = word;
        Ok(())
    }

    fn create_modulation_params(
        &self,
        spreading_factor: SpreadingFactor,
        bandwidth: Bandwidth,
        coding_rate: CodingRate,
        frequency_in_hz: u32,
    ) -> Result<ModulationParams, RadioError> {
        bandwidth_value(bandwidth)?;
        let ldro = low_data_rate_optimize(spreading_factor, bandwidth, frequency_in_hz > LF_CUTOFF_HZ);
        Ok(ModulationParams {
            spreading_factor,
            bandwidth,
            coding_rate,
            low_data_rate_optimize: ldro as u8,
            frequency_in_hz,
            raw_coding_rate: 0,
        })
    }

    fn create_packet_params(
        &self,
        preamble_length: u16,
        implicit_header: bool,
        payload_length: u16,
        crc_on: bool,
        iq_inverted: bool,
        _modulation_params: &ModulationParams,
    ) -> Result<PacketParams, RadioError> {
        Ok(PacketParams {
            preamble_length,
            implicit_header,
            payload_length,
            crc_on,
            iq_inverted,
        })
    }

    async fn reset(&mut self, delay: &mut impl DelayNs) -> Result<(), RadioError> {
        self.tcxo_ready = false;
        self.written = Written::default();
        self.iv.reset(delay).await?;
        // "the typical transition duration should be 273 ms" (LR_common.cpp:176-177)
        delay.delay_ms(300).await;
        self.iv.wait_on_busy().await
    }

    async fn ensure_ready(&mut self, mode: RadioMode) -> Result<(), RadioError> {
        if mode == RadioMode::Sleep {
            // A NOP pulls NSS low to wake the chip; BUSY stays high while it
            // sleeps, so don't wait before it (LR2021.cpp:448-452)
            self.spi
                .write(&OpCode::Nop.bytes())
                .await
                .map_err(|_| RadioError::SPI)?;
        }
        self.iv.wait_on_busy().await
    }

    async fn set_standby(&mut self) -> Result<(), RadioError> {
        // With a TCXO, standby keeps it running (Nexus setStandbyXOSC).
        let mode = if self.tcxo_ready { STANDBY_XOSC } else { STANDBY_RC };
        self.command(OpCode::SetStandby, &[mode]).await?;
        self.iv.disable_rf_switch().await
    }

    async fn set_sleep(&mut self, warm_start_if_possible: bool, delay: &mut impl DelayNs) -> Result<(), RadioError> {
        self.written = Written::default();
        self.iv.disable_rf_switch().await?;
        let flags = if warm_start_if_possible {
            SLEEP_RETENTION_ENABLED
        } else {
            0
        };
        let [op1, op0] = OpCode::SetSleep.bytes();
        // BUSY stays high once asleep: wait before, not after (LR2021.cpp:471-475)
        self.iv.wait_on_busy().await?;
        self.spi
            .write(&[op1, op0, flags, 0, 0, 0, 0])
            .await
            .map_err(|_| RadioError::SPI)?;
        delay.delay_ms(1).await;
        Ok(())
    }

    async fn set_tx_rx_buffer_base_address(&mut self, _tx: usize, _rx: usize) -> Result<(), RadioError> {
        // FIFO based: no buffer addresses
        Ok(())
    }

    async fn set_tx_power_and_ramp_time(
        &mut self,
        output_power: i32,
        mdltn_params: Option<&ModulationParams>,
        _is_tx_prep: bool,
    ) -> Result<(), RadioError> {
        let high_freq = mdltn_params.map_or(self.high_freq, |m| m.frequency_in_hz > LF_CUTOFF_HZ);
        let frequency_hz = mdltn_params.map(|m| m.frequency_in_hz).or(self.frequency_hz);
        // A board's own LF table is calibrated for 500..=1000 MHz; at 433
        // MHz RadioLib's default applies (C++ isLr20x0CustomLfPaBand;
        // review H-23).
        let custom_lf_band = frequency_hz.map_or(true, |hz| (500_000_000..=1_000_000_000).contains(&hz));
        let table = if high_freq {
            self.config.pa_table_hf.unwrap_or(&DEFAULT_PA_TABLE_HF)
        } else if custom_lf_band {
            self.config.pa_table_lf.unwrap_or(&DEFAULT_PA_TABLE_LF)
        } else {
            &DEFAULT_PA_TABLE_LF
        };
        let (pa_config, tx_params) = pa_params(output_power, high_freq, table);
        if self.written.pa == Some((pa_config, tx_params)) {
            return Ok(());
        }
        self.written.pa = None;
        self.command(OpCode::SetPaConfig, &pa_config).await?;
        self.command(OpCode::SetTxParams, &tx_params).await?;
        self.written.pa = Some((pa_config, tx_params));
        Ok(())
    }

    async fn set_modulation_params(&mut self, mdltn_params: &ModulationParams) -> Result<(), RadioError> {
        if self.adsb {
            self.command(OpCode::SetOokModulationParams, &ADSB_OOK_MODULATION)
                .await?;
            return self.dcdc_workaround().await;
        }
        if self.gfsk().is_some() {
            // `set_gfsk` wrote them, and they keep until the next switch
            return Ok(());
        }
        if let Some(flrc) = self.flrc {
            return self
                .write_modulation(OpCode::SetFlrcModulationParams, flrc_modulation_params(&flrc)?)
                .await;
        }
        let coding_rate = match (mdltn_params.raw_coding_rate, self.convolutional) {
            (0, 0) => coding_rate_value(mdltn_params.coding_rate, self.config.long_interleave),
            (0, raw) | (raw, _) => raw,
        };
        let params = lora_modulation_params(
            spreading_factor_value(mdltn_params.spreading_factor),
            bandwidth_value(mdltn_params.bandwidth)?,
            coding_rate,
            mdltn_params.low_data_rate_optimize != 0,
        );
        // This also turns every side detector off on the chip; do_rx writes
        // them again after SetRx.
        self.main_sf = spreading_factor_value(mdltn_params.spreading_factor);
        self.bw_khz = mdltn_params.bandwidth.hz() / 1000;
        self.write_modulation(OpCode::SetLoraModulationParams, params).await
    }

    async fn set_packet_params(&mut self, pkt_params: &PacketParams) -> Result<(), RadioError> {
        if self.adsb {
            return self.command(OpCode::SetOokPacketParams, &ADSB_OOK_PACKET).await;
        }
        if let Some(gfsk) = self.gfsk() {
            let params = gfsk_packet_params(gfsk.preamble_bits, pkt_params.short_payload_length()?)?;
            return self.command(OpCode::SetGfskPacketParams, &params).await;
        }
        if let Some(flrc) = self.flrc {
            let params = flrc_packet_params(flrc.preamble_bits, pkt_params.payload_length)?;
            return self.command(OpCode::SetFlrcPacketParams, &params).await;
        }
        let params = lora_packet_params(
            pkt_params.preamble_length,
            pkt_params.implicit_header,
            pkt_params.short_payload_length()?,
            pkt_params.crc_on,
            pkt_params.iq_inverted,
        );
        self.command(OpCode::SetLoraPacketParams, &params).await
    }

    async fn calibrate_image(&mut self, frequency_in_hz: u32) -> Result<(), RadioError> {
        self.calibrate_front_end(frequency_in_hz).await
    }

    async fn set_channel(&mut self, frequency_in_hz: u32) -> Result<(), RadioError> {
        // The ADS-B receiver stays on its carrier
        if self.adsb && frequency_in_hz != ADSB_FREQUENCY_HZ {
            return Err(RadioError::InvalidConfiguration);
        }
        // RadioLib setFrequency recalibrates on a move of 20 MHz or more
        // (LR2021_config.cpp:99). Measured from the last calibration, not the
        // last frequency, so small steps can't drift away unnoticed.
        let recalibrate = self
            .calibrated_hz
            .is_none_or(|cal| cal.abs_diff(frequency_in_hz) >= CAL_IMG_FREQ_TRIG_HZ);
        if recalibrate {
            self.calibrate_front_end(frequency_in_hz).await?;
        }
        if recalibrate || self.written.frequency_hz != Some(frequency_in_hz) {
            self.written.frequency_hz = None;
            self.command(OpCode::SetRfFrequency, &frequency_in_hz.to_be_bytes())
                .await?;
            self.written.frequency_hz = Some(frequency_in_hz);
        }
        self.frequency_hz = Some(frequency_in_hz);
        self.high_freq = frequency_in_hz > LF_CUTOFF_HZ;
        Ok(())
    }

    async fn set_payload(&mut self, payload: &[u8]) -> Result<(), RadioError> {
        // The FIFO appends, so drop anything an aborted TX left behind
        self.command(OpCode::ClearTxFifo, &[]).await?;
        // What fits; feed_tx sends the rest of a longer frame while it goes out
        let first = &payload[..payload.len().min(FIFO_LEN)];
        self.execute_command_with_payload(&OpCode::WriteTxFifo.bytes(), first)
            .await
    }

    async fn feed_tx(&mut self, payload: &[u8]) -> Result<(), RadioError> {
        // FIFO streaming (datasheet 5.3.2): top the FIFO up as it empties.
        // Writes wait for room of a quarter FIFO (or the end) so the SPI
        // isn't kept busy byte by byte.
        let mut rest = payload.get(FIFO_LEN..).unwrap_or(&[]);
        let mut polls = 0;
        while !rest.is_empty() {
            polls += 1;
            if polls > FIFO_POLLS {
                return Err(RadioError::TransmitTimeout);
            }
            let mut level = [0u8; 2];
            self.read(&OpCode::GetTxFifoLevel.bytes(), &mut level).await?;
            let room = FIFO_LEN.saturating_sub(usize::from(u16::from_be_bytes(level)));
            if room < rest.len().min(FIFO_LEN / 4) {
                continue;
            }
            let (now, later) = rest.split_at(room.min(rest.len()));
            self.execute_command_with_payload(&OpCode::WriteTxFifo.bytes(), now)
                .await?;
            rest = later;
        }
        Ok(())
    }

    async fn drain_rx(&mut self, receiving_buffer: &mut [u8]) -> Result<(), RadioError> {
        // FIFO streaming (datasheet 5.3.1): the threshold fired, so read the
        // frame out as it comes in, until it ends (RxDone, CRC error or
        // timeout; get_rx_payload reads the rest then).
        if !self.rx_streaming {
            return Ok(());
        }
        self.rx_streaming = false;
        // So the threshold fires again for the next frame
        self.command(OpCode::ClearFifoIrqFlags, &[0xFF, 0x00]).await?;
        for _ in 0..FIFO_POLLS {
            let (_, _, flags) = self.read_status().await?;
            let mut level = [0u8; 2];
            self.read(&OpCode::GetRxFifoLevel.bytes(), &mut level).await?;
            let level = usize::from(u16::from_be_bytes(level));
            let have = usize::from(self.rx_have);
            if level > 0 && flags & irq::RX_DONE == 0 {
                let Some(into) = receiving_buffer.get_mut(have..have + level) else {
                    self.rx_have = 0;
                    self.command(OpCode::ClearRxFifo, &[]).await?;
                    return Err(RadioError::PayloadSizeMismatch(have + level, receiving_buffer.len()));
                };
                self.read_rx_fifo(into).await?;
                self.rx_have += level as u16;
            }
            if flags & (irq::RX_DONE | irq::CRC_ERROR | irq::TIMEOUT) != 0 {
                break;
            }
        }
        Ok(())
    }

    async fn do_tx(&mut self) -> Result<(), RadioError> {
        // Never on 1090 MHz: ADS-B is receive only
        if self.adsb {
            return Err(RadioError::InvalidRadioMode);
        }
        // RadioLib stageMode/launchMode TX (LR2021.cpp:1073-1103)
        self.clear_irq(irq::ALL).await?;
        self.iv.enable_rf_switch_tx().await?;
        let [_, t2, t1, t0] = TX_TIMEOUT_NONE.to_be_bytes();
        self.command(OpCode::SetTx, &[t2, t1, t0]).await
    }

    async fn do_rx(&mut self, rx_mode: RxMode) -> Result<(), RadioError> {
        let timeout = match rx_mode {
            RxMode::Continuous => RX_TIMEOUT_INF,
            // RadioLib has no LR2021 encoding for StopTimeoutOnPreamble and
            // never uses SetLoraSynchTimeout, so single receives are not
            // offered (a timed SetRx could cut a frame in half)
            RxMode::Single(_) => return Err(RadioError::InvalidRadioMode),
            RxMode::SingleMs(_) => return Err(RadioError::TimedSingleRxUnsupported),
            RxMode::DutyCycle(_) => return Err(RadioError::DutyCycleUnsupported),
        };
        // RadioLib stageMode/launchMode RX (LR2021.cpp:977-1023, 1089-1091)
        self.set_rx_path().await?;
        self.clear_irq(irq::ALL).await?;
        // A frame left in the FIFO would be read as the start of the next one
        // (Nexus LR20x0Interface.cpp:1000-1004)
        self.command(OpCode::ClearRxFifo, &[]).await?;
        self.rx_have = 0;
        self.rx_streaming = false;
        // Nexus applyReceiveConfig (LR20x0Interface.cpp:976-1043) on every
        // RX arm, after the modulation params: the main detector's sync word
        // first ("keep RX on the main word every arm"), then the side
        // detectors; once RX runs they are written again (1074-1084),
        // "re-poked live" as the chip resets its correlator on entering RX.
        let lora = self.lora();
        if lora && self.main_sync != 0 {
            self.command(OpCode::SetLoraSyncword, &[self.main_sync]).await?;
        }
        if lora {
            self.write_side_detectors().await?;
        }
        self.iv.enable_rf_switch_rx().await?;
        let [_, t2, t1, t0] = timeout.to_be_bytes();
        self.command(OpCode::SetRx, &[t2, t1, t0]).await?;
        if lora {
            self.write_side_detectors().await?;
        }
        Ok(())
    }

    fn supports_flrc(&self) -> bool {
        true
    }

    async fn set_flrc(&mut self, params: Option<FlrcParams>) -> Result<bool, RadioError> {
        let Some(params) = params else {
            // Back to LoRa: the next modulation and packet parameters are
            // LoRa ones again, and so is the main sync word
            if self.flrc.take().is_some() {
                self.set_packet_type(PACKET_TYPE_LORA).await?;
                if self.main_sync != 0 {
                    self.command(OpCode::SetLoraSyncword, &[self.main_sync]).await?;
                }
            }
            return Ok(true);
        };
        // Checked before the chip changes modem
        let modulation = flrc_modulation_params(&params)?;
        let packet = flrc_packet_params(params.preamble_bits, crate::mod_params::MAX_PAYLOAD_LENGTH as u16)?;
        // RadioLib beginFLRC (LR2021.cpp:203-243) after its reset: packet
        // type, modulation (bit rate, coding rate, shaping), packet
        // parameters (preamble, sync word length, variable length, 2-byte
        // CRC), then the sync word Nexus sets
        self.set_packet_type(PACKET_TYPE_FLRC).await?;
        self.command(OpCode::SetFlrcModulationParams, &modulation).await?;
        self.dcdc_workaround().await?;
        self.command(OpCode::SetFlrcPacketParams, &packet).await?;
        self.command(OpCode::SetFlrcSyncword, &flrc_sync_word_params(params.sync_word))
            .await?;
        self.flrc = Some(params);
        Ok(true)
    }

    fn supports_gfsk(&self) -> bool {
        cfg!(feature = "gfsk")
    }

    async fn set_gfsk(&mut self, params: Option<GfskParams>) -> Result<bool, RadioError> {
        if !cfg!(feature = "gfsk") {
            return Ok(params.is_none());
        }
        let Some(params) = params else {
            if self.gfsk.take().is_some() {
                self.set_packet_type(PACKET_TYPE_LORA).await?;
                if self.main_sync != 0 {
                    self.command(OpCode::SetLoraSyncword, &[self.main_sync]).await?;
                }
            }
            return Ok(true);
        };
        // Checked before the chip changes modem
        let modulation = gfsk_modulation_params(&params)?;
        let packet = gfsk_packet_params(params.preamble_bits, u8::MAX)?;
        // RadioLib beginGFSK (LR2021.cpp:69-109), with the settings Nexus
        // writes after it (LR20x0Interface.cpp `programAltModemFSK`)
        self.set_packet_type(PACKET_TYPE_GFSK).await?;
        self.command(OpCode::SetGfskModulationParams, &modulation).await?;
        self.dcdc_workaround().await?;
        self.command(OpCode::SetGfskPacketParams, &packet).await?;
        self.command(OpCode::SetGfskCrcParams, &gfsk_crc_params()).await?;
        self.command(OpCode::SetGfskSyncword, &gfsk_sync_word_params(params.sync_word))
            .await?;
        self.gfsk = Some(params);
        Ok(true)
    }

    fn set_convolutional(&mut self, raw: u8) -> bool {
        // C++ setConvolutionalCodingRate's check
        if !matches!(raw, 0 | CR_LI_CONVOLUTIONAL_4_6 | CR_LI_CONVOLUTIONAL_4_8) {
            return false;
        }
        self.convolutional = raw;
        true
    }

    fn supports_convolutional(&self) -> bool {
        true
    }

    fn supports_adsb(&self) -> bool {
        true
    }

    async fn set_adsb(&mut self, on: bool) -> Result<bool, RadioError> {
        if !on {
            // The manual gain and the OOK settings only go with a reset:
            // back to LoRa is `init_lora`
            return if self.adsb {
                Err(RadioError::InvalidRadioMode)
            } else {
                Ok(true)
            };
        }
        // RadioLib's ADSB_Receive set-up after its reset, each command once
        // with its final values (see ADSB_OOK_MODULATION): packet type and
        // carrier with its front-end calibration, the OOK modem, detector,
        // RX path and gain
        self.set_packet_type(PACKET_TYPE_OOK).await?;
        self.adsb = true;
        self.set_channel(ADSB_FREQUENCY_HZ).await?;
        self.command(OpCode::SetOokModulationParams, &ADSB_OOK_MODULATION)
            .await?;
        self.dcdc_workaround().await?;
        self.command(OpCode::SetOokPacketParams, &ADSB_OOK_PACKET).await?;
        self.command(OpCode::SetOokCrcParams, &ADSB_OOK_CRC).await?;
        self.command(OpCode::SetOokSyncword, &ADSB_OOK_SYNC_WORD).await?;
        self.command(OpCode::SetOokWhiteningParams, &ADSB_OOK_WHITENING).await?;
        self.command(OpCode::SetOokDetector, &ADSB_OOK_DETECTOR).await?;
        self.set_rx_path().await?;
        self.command(OpCode::SetAgcGainManual, &[ADSB_AGC_GAIN]).await?;

        // The detection threshold: 10 dB over what the receiver hears now
        // (`getRSSI(false)`: startReceive, GetRssiInst, standby;
        // LR2021.cpp:1199-1209)
        self.clear_irq(irq::ALL).await?;
        self.iv.enable_rf_switch_rx().await?;
        let [_, t2, t1, t0] = RX_TIMEOUT_INF.to_be_bytes();
        self.command(OpCode::SetRx, &[t2, t1, t0]).await?;
        let noise = self.rssi_inst_raw().await?;
        self.set_standby().await?;
        let threshold = ook_detection_threshold(adsb_threshold_dbm(noise));
        self.write_reg_mask(REG_OOK_DETECTION_THRESHOLD, OOK_DETECTION_THRESHOLD_MASK, threshold)
            .await?;
        Ok(true)
    }

    async fn set_side_detectors(
        &mut self,
        sides: &[SideDetector],
        mdltn_params: &ModulationParams,
    ) -> Result<bool, RadioError> {
        // Checked now against the link it will run on, as Nexus applies the
        // table at once; a table that is only parked is kept.
        side_table(
            sides,
            spreading_factor_value(mdltn_params.spreading_factor),
            mdltn_params.bandwidth.hz() / 1000,
        )?;
        // Only SetLoraModulationParams turns side detectors off on the chip:
        // with the table emptied, the next arm must write it even when the
        // params match the cache (C++ configureSideDetectors num == 0;
        // review H-22).
        if sides.is_empty() && self.side_count != 0 {
            self.written.modulation = None;
        }
        self.sides[..sides.len()].copy_from_slice(sides);
        self.side_count = sides.len();
        Ok(true)
    }

    fn rx_detector(&self) -> u8 {
        self.rx_detector
    }

    fn rx_no_crc(&self) -> bool {
        self.rx_no_crc
    }

    async fn get_rx_payload(
        &mut self,
        rx_pkt_params: &PacketParams,
        receiving_buffer: &mut [u8],
    ) -> Result<u16, RadioError> {
        // RadioLib getPacketLength/readData (LR2021.cpp:480-493, 566-616)
        let len = if rx_pkt_params.implicit_header {
            rx_pkt_params.payload_length as usize
        } else {
            let mut buf = [0u8; 2];
            self.read(&OpCode::GetRxPktLength.bytes(), &mut buf).await?;
            u16::from_be_bytes(buf) as usize
        };
        // drain_rx may have read the start already
        let have = usize::from(core::mem::take(&mut self.rx_have));
        let streamed = core::mem::take(&mut self.rx_streaming) || have > 0;
        if len > receiving_buffer.len() || len < have {
            self.command(OpCode::ClearRxFifo, &[]).await?;
            return Err(RadioError::PayloadSizeMismatch(len, receiving_buffer.len()));
        }
        self.read_rx_fifo(&mut receiving_buffer[have..len]).await?;
        self.command(OpCode::ClearRxFifo, &[]).await?;
        if streamed {
            self.command(OpCode::ClearFifoIrqFlags, &[0xFF, 0x00]).await?;
        }
        Ok(len as u16)
    }

    async fn get_rx_packet_status(&mut self) -> Result<PacketStatus, RadioError> {
        if self.adsb {
            // GetOokPacketStatus: the high level's RSSI, as RadioLib reports
            // for OOK; no SNR
            let mut buf = [0u8; 6];
            self.read(&OpCode::GetOokPacketStatus.bytes(), &mut buf).await?;
            self.rx_detector = 0;
            return Ok(PacketStatus {
                rssi: Rssi::from_quarter_dbm(-2 * ook_rssi_high_raw(&buf)),
                snr: Snr::from_quarter_db(0),
            });
        }
        if self.gfsk().is_some() {
            // GetGfskPacketStatus: RSSI only, as for FLRC
            let mut buf = [0u8; 6];
            self.read(&OpCode::GetGfskPacketStatus.bytes(), &mut buf).await?;
            self.rx_detector = 0;
            return Ok(PacketStatus {
                rssi: Rssi::from_quarter_dbm(-2 * gfsk_rssi_raw(&buf)),
                snr: Snr::from_quarter_db(0),
            });
        }
        if self.flrc.is_some() {
            // GetFlrcPacketStatus: FLRC has no SNR, coding rate or
            // frequency error
            let mut buf = [0u8; 5];
            self.read(&OpCode::GetFlrcPacketStatus.bytes(), &mut buf).await?;
            self.rx_detector = 0;
            return Ok(PacketStatus {
                rssi: Rssi::from_quarter_dbm(-2 * flrc_rssi_raw(&buf)),
                snr: Snr::from_quarter_db(0),
            });
        }
        // GetLoraPacketStatus (LR2021_cmds_lora.cpp:78-104): SNR in 0.25 dB,
        // RSSI as a 9-bit value in -0.5 dBm steps. Read to byte 8 for
        // freq_offset (datasheet Rev 2.2, RadioLib 8.0.0). The coding rate,
        // detector and frequency error are kept from this one read, so they
        // describe the same frame as the RSSI and SNR.
        let mut buf = [0u8; 9];
        self.read(&OpCode::GetLoraPacketStatus.bytes(), &mut buf).await?;
        let rssi_raw = ((buf[3] as i16) << 1) | ((buf[5] as i16 & 0x02) >> 1);
        self.rx_detector = packet_detector(buf[5]);
        self.rx_coding_rate = buf[0] & 0x0F;
        self.rx_no_crc = buf[0] & 0x10 == 0;
        self.rx_freq_offset_hz = packet_freq_offset([buf[6], buf[7], buf[8]]);
        Ok(PacketStatus {
            rssi: Rssi::from_quarter_dbm(-2 * rssi_raw),
            snr: Snr::from_quarter_db(buf[2] as i8 as i16),
        })
    }

    async fn get_rssi(&mut self) -> Result<i16, RadioError> {
        // Rounded down to whole dBm as the lr1110 driver does
        let raw = self.rssi_inst_raw().await?;
        Ok((-raw >> 1) as i16)
    }

    async fn get_rx_coding_rate(&mut self) -> Result<Option<u8>, RadioError> {
        // Header CR from GetLoraPacketStatus (LR2021_cmds_lora.cpp:83): 1..=4
        // for 4/5..4/8, 5..=9 for the long-interleaver rates; read with the
        // packet status. A frame from a side detector reads 15: unknown
        // (seen 2026-12-23 at every rate).
        Ok((self.lora() && matches!(self.rx_coding_rate, 1..=9)).then_some(self.rx_coding_rate))
    }

    async fn get_frequency_error(&mut self, _bandwidth_hz: u32) -> Result<Option<i32>, RadioError> {
        // freq_offset from GetLoraPacketStatus, already in Hz
        Ok(self.lora().then_some(self.rx_freq_offset_hz))
    }

    async fn do_cad(&mut self, mdltn_params: &ModulationParams) -> Result<(), RadioError> {
        // RadioLib startChannelScan/startCad (LR2021.cpp:642-670, 840-880);
        // CAD is LoRa only
        if !self.lora() {
            return Err(RadioError::InvalidRadioMode);
        }
        self.set_rx_path().await?;
        self.clear_irq(irq::ALL).await?;
        self.iv.enable_rf_switch_rx().await?;
        self.start_cad(mdltn_params, CAD_EXIT_MODE_FALLBACK, 0).await
    }

    async fn do_cad_goto_rx(&mut self, mdltn_params: &ModulationParams, timeout_ms: u32) -> Result<(), RadioError> {
        // Nexus isChannelActive (LR20x0Interface.cpp:1283-1305): exit into RX
        // with the RX window as the CAD timeout
        if !self.lora() {
            return Err(RadioError::InvalidRadioMode);
        }
        self.set_rx_path().await?;
        self.set_dio_irq_config(irq::CAD_TO_RX).await?;
        self.clear_irq(irq::ALL).await?;
        self.command(OpCode::ClearRxFifo, &[]).await?;
        self.iv.enable_rf_switch_rx().await?;
        let timeout = us_to_timer_steps(timeout_ms as u64 * 1000);
        self.start_cad(mdltn_params, CAD_EXIT_MODE_RX, timeout).await
    }

    async fn set_irq_params(&mut self, radio_mode: Option<RadioMode>) -> Result<(), RadioError> {
        let mask = match radio_mode {
            Some(RadioMode::Transmit) => irq::TX,
            Some(RadioMode::Receive(_)) if self.adsb => irq::ADSB_RX,
            Some(RadioMode::Receive(_)) if self.gfsk().is_some() => irq::GFSK_RX,
            Some(RadioMode::Receive(_)) if self.flrc.is_some() => irq::FLRC_RX,
            Some(RadioMode::Receive(_)) => irq::RX,
            Some(RadioMode::ChannelActivityDetection) => irq::CAD,
            _ => 0,
        };
        if mask == irq::FLRC_RX && !self.written.fifo_irq {
            // RxFifo on FifoHigh at RX_FIFO_THRESHOLD; nothing for TX
            // (feed_tx reads the level)
            let [hi, lo] = RX_FIFO_THRESHOLD.to_be_bytes();
            self.command(OpCode::ConfigFifoIrq, &[FIFO_HIGH, 0, hi, lo]).await?;
            self.written.fifo_irq = true;
        }
        self.set_dio_irq_config(mask).await
    }

    async fn set_tx_continuous_wave_mode(&mut self) -> Result<(), RadioError> {
        if self.adsb {
            return Err(RadioError::InvalidRadioMode);
        }
        // RadioLib transmitDirect (LR2021.cpp:384-397)
        self.iv.enable_rf_switch_tx().await?;
        self.command(OpCode::SetTxTestMode, &[TX_TEST_MODE_CW]).await
    }

    async fn await_irq(&mut self) -> Result<(), RadioError> {
        self.iv.await_irq().await
    }

    async fn process_irq_event(
        &mut self,
        radio_mode: RadioMode,
        clear_interrupts: bool,
    ) -> Result<Option<IrqState>, RadioError> {
        let flags = if clear_interrupts && radio_mode == RadioMode::ChannelActivityDetection {
            // In CAD only the CAD bits: after CAD-to-RX the packet may already
            // be done, and the receive that follows must still see it (review
            // C-08; C++ LR20x0Interface clears CAD_DONE | CAD_DETECTED only).
            let flags = self.read_status().await?.2;
            self.clear_irq(flags & irq::CAD).await?;
            flags
        } else if clear_interrupts {
            // Read and clear in one command, so an IRQ that fires in between
            // can't be wiped unseen (LR2021_cmds_chip_control.cpp:238-243)
            let mut buf = [0u8; 4];
            self.read(&OpCode::GetAndClearIrqStatus.bytes(), &mut buf).await?;
            u32::from_be_bytes(buf)
        } else {
            self.read_status().await?.2
        };

        // A failed frame still lands in the FIFO; drop it so it isn't read as
        // the start of the next one
        if matches!(radio_mode, RadioMode::Receive(_)) && flags & (irq::CRC_ERROR | irq::LORA_HDR_CRC_ERROR) != 0 {
            self.command(OpCode::ClearRxFifo, &[]).await?;
            self.rx_have = 0;
            self.rx_streaming = false;
        } else if matches!(radio_mode, RadioMode::Receive(_)) && flags & irq::RX_FIFO != 0 {
            self.rx_streaming = true;
        }

        Self::interpret_irq_flags(flags, radio_mode)
    }

    async fn get_irq_state(&mut self, radio_mode: RadioMode) -> Result<Option<IrqState>, RadioError> {
        let (_, _, flags) = self.read_status().await?;
        Self::interpret_irq_flags(flags, radio_mode)
    }

    async fn clear_irq_status(&mut self) -> Result<(), RadioError> {
        self.clear_irq(irq::ALL).await
    }
}

/// Detect an LR2021 with nothing but the SPI device, before a driver exists.
///
/// Call after resetting the chip and waiting for BUSY low. Sends GetVersion
/// (`01 01`), waits 1 ms in place of BUSY, then clocks `stat1 stat2 major
/// minor`. Returns `Some` only for the version RadioLib's `findChip` accepts
/// ([`EXPECTED_VERSION`], 1.0x18), `None` for anything else, including an
/// empty bus (all `00` or `FF`) or an LR11xx, whose GetVersion reply has a
/// different layout.
pub async fn lr2021_probe<SPI: SpiDevice<u8>>(
    spi: &mut SPI,
    delay: &mut impl DelayNs,
) -> Result<Option<Version>, RadioError> {
    spi.write(&OpCode::GetVersion.bytes())
        .await
        .map_err(|_| RadioError::SPI)?;
    delay.delay_ms(1).await;
    let mut buf = [0u8; 4];
    spi.read(&mut buf).await.map_err(|_| RadioError::SPI)?;
    if check_stat1(buf[0]).is_err() {
        return Ok(None);
    }
    let version = Version {
        major: buf[2],
        minor: buf[3],
    };
    Ok((version == EXPECTED_VERSION).then_some(version))
}
