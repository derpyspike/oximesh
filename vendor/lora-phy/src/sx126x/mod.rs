mod radio_kind_params;

// OxiMesh: the upstream comparison suites need dev-dependencies (tokio, strum,
// smtc-modem-cores) the vendored copy does not carry; build them with
// RUSTFLAGS='--cfg lora_phy_upstream_tests' once those are restored.
#[cfg(all(test, lora_phy_upstream_tests))]
mod test;

#[cfg(test)]
mod clock_test;

use core::sync::atomic::{AtomicBool, Ordering};
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::spi::*;
pub use radio_kind_params::TcxoCtrlVoltage;
use radio_kind_params::*;

use crate::mod_params::*;
use crate::mod_traits::IrqState;
use crate::{InterfaceVariant, RadioKind, SpiInterface};
use lora_modulation::BaseBandModulationParams;
mod variant;
pub use variant::*;

/// A chip with `tcxo_optional` turned out to run from a crystal.
pub static CRYSTAL_FOUND: AtomicBool = AtomicBool::new(false);

// Maximum number of registers that can be added to the retention list
const MAX_RETENTION_REGS: usize = 4;

// Internal frequency of the radio
const SX126X_XTAL_FREQ: u32 = 32000000;

// Scaling factor used to perform fixed-point operations
const SX126X_PLL_STEP_SHIFT_AMOUNT: u32 = 14;

// PLL step - scaled with SX126X_PLL_STEP_SHIFT_AMOUNT
const SX126X_PLL_STEP_SCALED: u32 = SX126X_XTAL_FREQ >> (25 - SX126X_PLL_STEP_SHIFT_AMOUNT);

// Maximum value for parameter symbNum
const SX126X_MAX_LORA_SYMB_NUM_TIMEOUT: u8 = 248;

// Time required for the TCXO to wakeup [ms].
const BRD_TCXO_WAKEUP_TIME: u32 = 10;

// GetDeviceErrors, low byte: the 32 MHz oscillator did not start.
const XOSC_START_ERR: u8 = 1 << 5;

// SetRx timeout argument for enabling continuous mode
const RX_CONTINUOUS_TIMEOUT: u32 = 0xffffff;

/// Power amplifier selection
#[repr(u8)]
pub enum DeviceSel {
    /// Low power, power amplifier, used by sx1261
    LowPowerPA = 1,
    /// High power, power amplifier, used by sx1262
    HighPowerPA = 0,
}

/// Configuration for SX126x-based boards
pub struct Config<C: Sx126xVariant + Sized> {
    /// LoRa chip variant on this board
    pub chip: C,
    /// Board is using TCXO (once enabled DIO3 cannot be used as IRQ).
    ///
    /// The TCXO configuration must match your board's hardware.
    /// If your board does not have a TCXO (Temperature-Compensated Crystal Oscillator),
    /// set `tcxo_ctrl` to `None`. An incorrect setting will cause transmission & receiving
    /// functions (e.g., `lora.tx()`, `lora.rx()`) to hang indefinitely.
    pub tcxo_ctrl: Option<TcxoCtrlVoltage>,
    /// The module may have a crystal instead of the TCXO: if the TCXO does
    /// not start, `init_lora` drops `tcxo_ctrl` and asks for another reset.
    pub tcxo_optional: bool,
    /// Whether board is using optional DCDC in addition to LDO
    pub use_dcdc: bool,
    /// Whether to boost receive
    pub rx_boost: bool,
}

/// Base for the RadioKind implementation for the LoRa chip kind and board type
pub struct Sx126x<SPI, IV, C: Sx126xVariant + Sized> {
    intf: SpiInterface<SPI, IV>,
    config: Config<C>,
    rx_no_crc: bool,
    /// GFSK while set, read through [`Self::gfsk`]
    gfsk: Option<GfskParams>,
}

impl<SPI, IV, C> Sx126x<SPI, IV, C>
where
    SPI: SpiDevice<u8>,
    IV: InterfaceVariant,
    C: Sx126xVariant,
{
    /// Create an instance of the RadioKind implementation for the LoRa chip kind and board type
    pub fn new(spi: SPI, iv: IV, config: Config<C>) -> Self {
        let intf = SpiInterface::new(spi, iv);
        Self {
            intf,
            config,
            rx_no_crc: false,
            gfsk: None,
        }
    }

    /// The GFSK settings while the chip runs GFSK. Always `None` without the
    /// `gfsk` feature, which leaves all GFSK code out.
    fn gfsk(&self) -> Option<GfskParams> {
        if cfg!(feature = "gfsk") { self.gfsk } else { None }
    }

    async fn set_packet_type(&mut self, packet_type: PacketType) -> Result<(), RadioError> {
        self.intf
            .write(&[OpCode::SetPacketType.value(), packet_type.value()], false)
            .await
    }

    // Utility functions
    async fn add_register_to_retention_list(&mut self, register: Register) -> Result<(), RadioError> {
        let mut buffer = [0x00u8; 1 + 2 * MAX_RETENTION_REGS];

        // Read existing retention list
        self.intf
            .read(
                &[
                    OpCode::ReadRegister.value(),
                    Register::RetentionList.addr1(),
                    Register::RetentionList.addr2(),
                    0x00u8,
                ],
                &mut buffer,
            )
            .await?;

        let number_of_registers = buffer[0] as usize;

        // Handle invalid read due to possible SPI bus issues
        if number_of_registers > MAX_RETENTION_REGS {
            return Err(RadioError::InvalidConfiguration);
        }

        // Check whether register is already present
        for i in 0..number_of_registers {
            if register.addr1() == buffer[1 + 2 * i] && register.addr2() == buffer[2 + 2 * i] {
                return Ok(());
            }
        }

        if number_of_registers < MAX_RETENTION_REGS {
            buffer[0] += 1;

            buffer[1 + 2 * number_of_registers] = register.addr1();
            buffer[2 + 2 * number_of_registers] = register.addr2();

            let register = [
                OpCode::WriteRegister.value(),
                Register::RetentionList.addr1(),
                Register::RetentionList.addr2(),
            ];
            self.intf.write_with_payload(&register, &buffer, false).await
        } else {
            Err(RadioError::InvalidConfiguration)
        }
    }

    async fn update_retention_list(&mut self) -> Result<(), RadioError> {
        self.add_register_to_retention_list(Register::RxGain).await?;
        self.add_register_to_retention_list(Register::TxModulation).await
    }

    // Set the number of symbols the radio will wait to detect a reception
    async fn set_lora_symbol_num_timeout(&mut self, symbol_num: u16) -> Result<(), RadioError> {
        let mut exp = 0u8;
        let mut mant = ((symbol_num.min(SX126X_MAX_LORA_SYMB_NUM_TIMEOUT.into()) + 1) >> 1) as u8;
        while mant > 31 {
            mant = (mant + 3) >> 2;
            exp += 1;
        }
        let val: u8 = mant << ((2 * exp) + 1);
        self.intf
            .write(&[OpCode::SetLoRaSymbTimeout.value(), val], false)
            .await?;

        if symbol_num > 0 {
            let timeout = exp + (mant << 3);
            self.reg_w_8(Register::SynchTimeout, timeout).await?;
        }
        Ok(())
    }

    async fn set_pa_config(&mut self, pa_duty_cycle: u8, hp_max: u8, device_sel: DeviceSel) -> Result<(), RadioError> {
        const PA_LUT_RESERVED: u8 = 0x01;
        let op_code_and_pa_config = [
            OpCode::SetPAConfig.value(),
            pa_duty_cycle,
            hp_max,
            device_sel as u8,
            PA_LUT_RESERVED,
        ];
        self.intf.write(&op_code_and_pa_config, false).await
    }

    fn timeout_1(timeout: u32) -> u8 {
        ((timeout >> 16) & 0xFF) as u8
    }
    fn timeout_2(timeout: u32) -> u8 {
        ((timeout >> 8) & 0xFF) as u8
    }
    fn timeout_3(timeout: u32) -> u8 {
        (timeout & 0xFF) as u8
    }

    fn convert_freq_in_hz_to_pll_step(freq_in_hz: u32) -> u32 {
        // Get integer and fractional parts of the frequency computed with a PLL step scaled value
        let steps_int = freq_in_hz / SX126X_PLL_STEP_SCALED;
        let steps_frac = freq_in_hz - (steps_int * SX126X_PLL_STEP_SCALED);

        (steps_int << SX126X_PLL_STEP_SHIFT_AMOUNT)
            + (((steps_frac << SX126X_PLL_STEP_SHIFT_AMOUNT) + (SX126X_PLL_STEP_SCALED >> 1)) / SX126X_PLL_STEP_SCALED)
    }

    #[cfg(all(test, lora_phy_upstream_tests))]
    fn take_spi(self) -> SPI {
        self.intf.spi
    }

    #[cfg(all(test, lora_phy_upstream_tests))]
    fn spi_mut(&mut self) -> &mut SPI {
        &mut self.intf.spi
    }

    // SX162x WriteRegister wrapper for single u8 value writes
    async fn reg_w_8(&mut self, reg: Register, value: u8) -> Result<(), RadioError> {
        self.intf
            .write(&[OpCode::WriteRegister.value(), reg.addr1(), reg.addr2(), value], false)
            .await
    }
    // SX162x ReadRegister wrapper for single u8 value reads
    async fn reg_r_8(&mut self, reg: Register) -> Result<u8, RadioError> {
        let mut buf = [0u8];
        self.intf
            .read(&[OpCode::ReadRegister.value(), reg.addr1(), reg.addr2(), 0], &mut buf)
            .await?;
        Ok(buf[0])
    }

    // From 15.3 DS.SX1261-2.W.APP, Rev2.2 Dec 2024
    // Implicit Header Mode Timeout Behavior
    async fn handle_implicit_header_mode(&mut self) -> Result<(), RadioError> {
        // Stop RTC counter
        self.reg_w_8(Register::RTCCtrl, 0).await?;

        // Read and clear potential event
        let val = self.reg_r_8(Register::EvtClr).await?;
        self.reg_w_8(Register::EvtClr, val | 1 << 1).await
    }

    async fn do_cad_with_params(
        &mut self,
        mdltn_params: &ModulationParams,
        exit_mode: u8,
        timeout_ms: u32,
    ) -> Result<(), RadioError> {
        if self.gfsk().is_some() {
            return Err(RadioError::InvalidRadioMode);
        }
        self.intf.iv.enable_rf_switch_rx().await?;

        let mut rx_gain_final = 0x94u8;
        // if Rx boosted, set max LNA gain, increase current by ~2mA for around ~3dB in sensitivity
        if self.config.rx_boost {
            rx_gain_final = 0x96u8;
        }

        self.reg_w_8(Register::RxGain, rx_gain_final).await?;

        // See:
        //  https://lora-developers.semtech.com/documentation/tech-papers-and-guides/channel-activity-detection-ensuring-your-lora-packets-are-sent/how-to-ensure-your-lora-packets-are-sent-properly
        // for default values used here.
        let spreading_factor_val = spreading_factor_value(mdltn_params.spreading_factor)?;
        let timeout_ticks = (u64::from(timeout_ms) * 64).min(0x00FF_FFFF) as u32;
        let op_code_and_cad_params = [
            OpCode::SetCADParams.value(),
            CADSymbols::_4.value(),      // number of symbols for detection (Meshtastic SX126x)
            spreading_factor_val + 13u8, // limit for detection of SNR peak
            10u8,                        // minimum symbol recognition
            exit_mode,                   // CAD_ONLY or CAD_GOTO_RX
            ((timeout_ticks >> 16) & 0xFF) as u8,
            ((timeout_ticks >> 8) & 0xFF) as u8,
            (timeout_ticks & 0xFF) as u8,
        ];
        self.intf.write(&op_code_and_cad_params, false).await?;

        // As RadioLib startChannelScan: no flag left from the last operation
        // may read as this scan's verdict.
        self.clear_irq_flags(0xFFFF).await?;
        let op_code_for_set_cad = [OpCode::SetCAD.value()];
        self.intf.write(&op_code_for_set_cad, false).await
    }
}

impl<SPI, IV, C> RadioKind for Sx126x<SPI, IV, C>
where
    SPI: SpiDevice<u8>,
    IV: InterfaceVariant,
    C: Sx126xVariant,
{
    // The sx126x keeps its configuration across a warm-start sleep, so the
    // stack can use the low-current retention sleep between receive windows.
    const SUPPORTS_WARM_START: bool = true;

    const MAX_SINGLE_RX_SYMBOLS: u16 = SX126X_MAX_LORA_SYMB_NUM_TIMEOUT as u16;

    // SetStopRxTimerOnPreamble(1) gives the SetRx tick timeout the same
    // stop-on-preamble semantics as the symbol timeout.
    const SUPPORTS_TIMED_SINGLE_RX: bool = true;

    async fn init_lora(&mut self, sync_word: u16) -> Result<(), RadioError> {
        // DC-DC regulator setup (default is LDO)
        if self.config.use_dcdc {
            let reg_data = [OpCode::SetRegulatorMode.value(), RegulatorMode::UseDCDC.value()];
            self.intf.write(&reg_data, false).await?;
        }
        // DIO2 acting as RF Switch (default is DIO2 as IRQ)
        if self.config.chip.use_dio2_as_rfswitch() {
            let cmd = [
                OpCode::SetDIO2AsRfSwitchCtrl.value(),
                self.config.chip.use_dio2_as_rfswitch() as u8,
            ];
            self.intf.write(&cmd, false).await?;
        }

        // DIO3 acting as TCXO controller (default is DIO3 as IRQ)
        if let Some(voltage) = self.config.tcxo_ctrl {
            // When TCXO is used, XOSC_START_ERR flag is raised at POR or at
            // wake-up from Sleep mode in cold-start condition. This is an
            // expected behaviour since chip is not yet aware of being clocked
            // by TCXO and therefore this should be initially cleared manually.
            let mut buf = [0u8; 2];
            let _ = self
                .intf
                .read_with_status(&[OpCode::ClearDeviceErrors.value()], &mut buf)
                .await?;

            // Each unit is 15.625uS (which is 1/64th ms)
            let timeout = BRD_TCXO_WAKEUP_TIME << 6;
            let op_code_and_tcxo_control = [
                OpCode::SetTCXOMode.value(),
                voltage.value() & 0x07,
                Self::timeout_1(timeout),
                Self::timeout_2(timeout),
                Self::timeout_3(timeout),
            ];
            self.intf.write(&op_code_and_tcxo_control, false).await?;
            // Re-run calibration now that chip knows that it's running from TCXO
            self.intf
                .write(&[OpCode::Calibrate.value(), 0b0111_1111], false)
                .await?;
            self.intf.iv.wait_on_busy().await?;

            if self.config.tcxo_optional {
                self.config.tcxo_optional = false;
                self.intf
                    .read_with_status(&[OpCode::GetDeviceErrors.value()], &mut buf)
                    .await?;
                if buf[1] & XOSC_START_ERR != 0 {
                    self.config.tcxo_ctrl = None;
                    CRYSTAL_FOUND.store(true, Ordering::Relaxed);
                    // Only a reset takes DIO3 back from the TCXO.
                    return Err(RadioError::ResetNeeded);
                }
            }
        }

        // Enable LoRa packet engine...
        self.gfsk = None;
        self.set_packet_type(PacketType::LoRa).await?;
        // ...and network syncword
        let word = sync_word.to_be_bytes();
        let lora_syncword_set = [
            OpCode::WriteRegister.value(),
            Register::LoRaSyncword.addr1(),
            Register::LoRaSyncword.addr2(),
        ];
        self.intf.write_with_payload(&lora_syncword_set, &word, false).await?;

        self.set_tx_rx_buffer_base_address(0, 0).await?;
        // Update register list to support warm starts from sleep mode
        self.update_retention_list().await?;
        Ok(())
    }

    fn supports_gfsk(&self) -> bool {
        cfg!(feature = "gfsk")
    }

    /// The LoRa sync word has a register of its own and stays as it was.
    async fn set_gfsk(&mut self, params: Option<GfskParams>) -> Result<bool, RadioError> {
        if !cfg!(feature = "gfsk") {
            return Ok(params.is_none());
        }
        let Some(params) = params else {
            if self.gfsk.take().is_some() {
                self.set_packet_type(PacketType::LoRa).await?;
            }
            return Ok(true);
        };
        // Checked before the chip changes modem
        let modulation = gfsk_modulation_params(&params)?;
        let packet = gfsk_packet_params(params.preamble_bits, u8::MAX)?;
        self.set_packet_type(PacketType::GFSK).await?;
        self.intf.write(&modulation, false).await?;
        // 1 for any (G)FSK configuration, see `set_modulation_params`
        let tx_modulation = self.reg_r_8(Register::TxModulation).await?;
        self.reg_w_8(Register::TxModulation, tx_modulation | 0b100).await?;
        self.intf.write(&packet, false).await?;
        let [i1, i0] = GFSK_CRC_INIT.to_be_bytes();
        let [p1, p0] = GFSK_CRC_POLY.to_be_bytes();
        for (register, value) in [
            (Register::CrcInitial, [i1, i0, p1, p0]),
            (Register::Syncword, params.sync_word.to_be_bytes()),
        ] {
            let address = [OpCode::WriteRegister.value(), register.addr1(), register.addr2()];
            self.intf.write_with_payload(&address, &value, false).await?;
        }
        self.gfsk = Some(params);
        Ok(true)
    }

    async fn set_lora_sync_word(&mut self, sync_word: u16) -> Result<(), RadioError> {
        let word = sync_word.to_be_bytes();
        let lora_syncword_set = [
            OpCode::WriteRegister.value(),
            Register::LoRaSyncword.addr1(),
            Register::LoRaSyncword.addr2(),
        ];
        self.intf.write_with_payload(&lora_syncword_set, &word, false).await
    }

    fn create_modulation_params(
        &self,
        spreading_factor: SpreadingFactor,
        bandwidth: Bandwidth,
        coding_rate: CodingRate,
        frequency_in_hz: u32,
    ) -> Result<ModulationParams, RadioError> {
        // Parameter validation
        spreading_factor_value(spreading_factor)?;
        bandwidth_value(bandwidth)?;
        coding_rate_value(coding_rate)?;
        if ((bandwidth == Bandwidth::_250KHz) || (bandwidth == Bandwidth::_500KHz)) && (frequency_in_hz < 400_000_000) {
            return Err(RadioError::InvalidBandwidthForFrequency);
        }

        let low_data_rate_optimize = u8::from(BaseBandModulationParams::low_data_rate_optimize(
            spreading_factor,
            bandwidth,
        ));
        Ok(ModulationParams {
            spreading_factor,
            bandwidth,
            coding_rate,
            low_data_rate_optimize,
            frequency_in_hz,
            raw_coding_rate: 0,
        })
    }

    fn create_packet_params(
        &self,
        mut preamble_length: u16,
        implicit_header: bool,
        payload_length: u16,
        crc_on: bool,
        iq_inverted: bool,
        modulation_params: &ModulationParams,
    ) -> Result<PacketParams, RadioError> {
        if ((modulation_params.spreading_factor == SpreadingFactor::_5)
            || (modulation_params.spreading_factor == SpreadingFactor::_6))
            && (preamble_length < 12)
        {
            preamble_length = 12;
        }

        Ok(PacketParams {
            preamble_length,
            implicit_header,
            payload_length,
            crc_on,
            iq_inverted,
        })
    }

    async fn reset(&mut self, delay: &mut impl DelayNs) -> Result<(), RadioError> {
        self.intf.iv.reset(delay).await
    }

    // Wakeup the radio if it is in Sleep or ReceiveDutyCycle mode; otherwise, ensure it is not busy.
    async fn ensure_ready(&mut self, mode: RadioMode) -> Result<(), RadioError> {
        match mode {
            RadioMode::Sleep | RadioMode::Receive(RxMode::DutyCycle(_)) => {
                let op_code_and_null = [OpCode::GetStatus.value(), 0x00u8];
                self.intf.write(&op_code_and_null, false).await?;
            }
            _ => self.intf.iv.wait_on_busy().await?,
        }
        Ok(())
    }

    // Use standby mode RC (not XOSC).
    async fn set_standby(&mut self) -> Result<(), RadioError> {
        let op_code_and_standby_mode = [OpCode::SetStandby.value(), StandbyMode::RC.value()];
        self.intf.write(&op_code_and_standby_mode, false).await?;
        self.intf.iv.disable_rf_switch().await
    }

    async fn set_sleep(&mut self, warm_start_if_possible: bool, delay: &mut impl DelayNs) -> Result<(), RadioError> {
        self.intf.iv.disable_rf_switch().await?;
        let sleep_params = SleepParams {
            wakeup_rtc: false,
            reset: false,
            warm_start: warm_start_if_possible,
        };
        let op_code_and_sleep_params = [OpCode::SetSleep.value(), sleep_params.value()];
        self.intf.write(&op_code_and_sleep_params, true).await?;
        delay.delay_ms(2).await;

        Ok(())
    }

    async fn set_tx_rx_buffer_base_address(
        &mut self,
        tx_base_addr: usize,
        rx_base_addr: usize,
    ) -> Result<(), RadioError> {
        if tx_base_addr > 255 || rx_base_addr > 255 {
            return Err(RadioError::InvalidBaseAddress(tx_base_addr, rx_base_addr));
        }
        let op_code_and_base_addrs = [
            OpCode::SetBufferBaseAddress.value(),
            tx_base_addr as u8,
            rx_base_addr as u8,
        ];
        self.intf.write(&op_code_and_base_addrs, false).await
    }

    // Set parameters associated with power for a send operation. Currently, over current protection (OCP) uses the default set automatically after set_pa_config()
    //   output_power            desired RF output power (dBm)
    //   mdltn_params            needed for a power vs channel frequency validation
    //   is_tx_prep              indicates which ramp up time to use
    async fn set_tx_power_and_ramp_time(
        &mut self,
        output_power: i32,
        mdltn_params: Option<&ModulationParams>,
        is_tx_prep: bool,
    ) -> Result<(), RadioError> {
        let ramp_time = match is_tx_prep {
            true => RampTime::Ramp40Us,   // for instance, prior to TX or CAD
            false => RampTime::Ramp200Us, // for instance, on initialization
        };

        // PA-specific preconditions
        match self.config.chip.get_device_sel() {
            DeviceSel::LowPowerPA => {
                // For SX1261 the +15 dBm row is only valid above 400 MHz
                // (below, paDutyCycle must not exceed 0x04)
                if output_power >= 15
                    && let Some(m_p) = mdltn_params
                    && m_p.frequency_in_hz < 400_000_000
                {
                    return Err(RadioError::InvalidOutputPowerForFrequency);
                }
            }
            DeviceSel::HighPowerPA => {
                // Provide better resistance of the SX1262 Tx to antenna mismatch
                // Bits 4-1 must be set to `1111`
                let tx_clamp_val = self.reg_r_8(Register::TxClampCfg).await?;
                self.reg_w_8(Register::TxClampCfg, tx_clamp_val | 0b11110).await?;
            }
        }

        // PA config and SetTxParams power come from the variant's const
        // power table (datasheet Table 13-21 for discrete parts; boards
        // with their own PA characterization supply their own table)
        let (entry, tx_params_power) = self.config.chip.pa_table().lookup(output_power);
        self.set_pa_config(entry.pa_duty_cycle, entry.hp_max, self.config.chip.get_device_sel())
            .await?;

        let op_code_and_tx_params = [OpCode::SetTxParams.value(), tx_params_power, ramp_time.value()];
        self.intf.write(&op_code_and_tx_params, false).await
    }

    async fn set_modulation_params(&mut self, mdltn_params: &ModulationParams) -> Result<(), RadioError> {
        if self.gfsk().is_some() {
            // `set_gfsk` wrote them, and they keep until the next switch
            return Ok(());
        }
        let spreading_factor_val = spreading_factor_value(mdltn_params.spreading_factor)?;
        let bandwidth_val = bandwidth_value(mdltn_params.bandwidth)?;
        let coding_rate_val = coding_rate_value(mdltn_params.coding_rate)?;
        debug!(
            "sf = {}, bw = {}, cr = {}",
            spreading_factor_val, bandwidth_val, coding_rate_val
        );
        let op_code_and_mod_params = [
            OpCode::SetModulationParams.value(),
            spreading_factor_val,
            bandwidth_val,
            coding_rate_val,
            mdltn_params.low_data_rate_optimize,
        ];
        self.intf.write(&op_code_and_mod_params, false).await?;

        // From 15.1 DS.SX1261-2.W.APP, Rev2.2 Dec 2024
        // Modulation Quality with 500kHz LoRa Bandwidth
        //
        // Before any packet transmission, bit #2 at address 0x0889 shall be set to:
        // * 0 if the LoRa BW = 500kHz
        // * 1 for any other LoRa BW or any (G)FSK configuration
        let mod_val = self.reg_r_8(Register::TxModulation).await?;
        if mdltn_params.bandwidth == Bandwidth::_500KHz {
            self.reg_w_8(Register::TxModulation, mod_val & 0xfb).await
        } else {
            self.reg_w_8(Register::TxModulation, mod_val | 0b100).await
        }
    }

    async fn set_packet_params(&mut self, pkt_params: &PacketParams) -> Result<(), RadioError> {
        if let Some(gfsk) = self.gfsk() {
            let params = gfsk_packet_params(gfsk.preamble_bits, pkt_params.short_payload_length()?)?;
            return self.intf.write(&params, false).await;
        }
        let op_code_and_pkt_params = [
            OpCode::SetPacketParams.value(),
            ((pkt_params.preamble_length >> 8) & 0xFF) as u8,
            (pkt_params.preamble_length & 0xFF) as u8,
            pkt_params.implicit_header as u8,
            pkt_params.short_payload_length()?,
            pkt_params.crc_on as u8,
            pkt_params.iq_inverted as u8,
        ];
        self.intf.write(&op_code_and_pkt_params, false).await?;

        // From 15.4 DS.SX1261-2.W.APP, Rev2.2 Dec 2024
        // Optimizing the Inverted IQ Operation
        //
        // When exchanging LoRa packets with inverted IQ polarity,
        // some packet losses may be observed for longer packets.
        let val = self.reg_r_8(Register::IQPolarity).await?;
        if pkt_params.iq_inverted {
            self.reg_w_8(Register::IQPolarity, val & 0xfb).await
        } else {
            self.reg_w_8(Register::IQPolarity, val | 0b100).await
        }
    }

    // Calibrate the image rejection based on the given frequency
    async fn calibrate_image(&mut self, frequency_in_hz: u32) -> Result<(), RadioError> {
        let mut cal_freq = [0x00u8, 0x00u8];

        if frequency_in_hz > 900000000 {
            cal_freq[0] = 0xE1;
            cal_freq[1] = 0xE9;
        } else if frequency_in_hz > 850000000 {
            cal_freq[0] = 0xD7;
            cal_freq[1] = 0xDB;
        } else if frequency_in_hz > 770000000 {
            cal_freq[0] = 0xC1;
            cal_freq[1] = 0xC5;
        } else if frequency_in_hz > 460000000 {
            cal_freq[0] = 0x75;
            cal_freq[1] = 0x81;
        } else if frequency_in_hz > 425000000 {
            cal_freq[0] = 0x6B;
            cal_freq[1] = 0x6F;
        }

        let op_code_and_cal_freq = [OpCode::CalibrateImage.value(), cal_freq[0], cal_freq[1]];
        self.intf.write(&op_code_and_cal_freq, false).await
    }

    async fn set_channel(&mut self, frequency_in_hz: u32) -> Result<(), RadioError> {
        debug!("channel = {}", frequency_in_hz);
        let freq_in_pll_steps = Self::convert_freq_in_hz_to_pll_step(frequency_in_hz);
        let op_code_and_pll_steps = [
            OpCode::SetRFFrequency.value(),
            ((freq_in_pll_steps >> 24) & 0xFF) as u8,
            ((freq_in_pll_steps >> 16) & 0xFF) as u8,
            ((freq_in_pll_steps >> 8) & 0xFF) as u8,
            (freq_in_pll_steps & 0xFF) as u8,
        ];
        self.intf.write(&op_code_and_pll_steps, false).await
    }

    async fn set_payload(&mut self, payload: &[u8]) -> Result<(), RadioError> {
        let op_code_and_offset = [OpCode::WriteBuffer.value(), 0x00u8];
        self.intf.write_with_payload(&op_code_and_offset, payload, false).await
    }

    async fn do_tx(&mut self) -> Result<(), RadioError> {
        self.intf.iv.enable_rf_switch_tx().await?;

        // Disable timeout
        let cmd = [
            OpCode::SetTx.value(),
            Self::timeout_1(0),
            Self::timeout_2(0),
            Self::timeout_3(0),
        ];
        self.intf.write(&cmd, false).await
    }

    async fn do_rx(&mut self, rx_mode: RxMode) -> Result<(), RadioError> {
        // As RadioLib startReceiveCommon: a stale flag would raise DIO1 at
        // once and read as this receive's event.
        self.clear_irq_flags(0xFFFF).await?;
        self.intf.iv.enable_rf_switch_rx().await?;

        // Stop the Rx timer on preamble detection
        let op_code_and_true_flag = [OpCode::SetStopRxTimerOnPreamble.value(), 0x01u8];
        self.intf.write(&op_code_and_true_flag, false).await?;

        let num_symbols = match rx_mode {
            RxMode::DutyCycle(_) | RxMode::Continuous | RxMode::SingleMs(_) => 0,
            RxMode::Single(n) => n,
        };
        if self.gfsk().is_none() {
            self.set_lora_symbol_num_timeout(num_symbols).await?;
        }

        let val = if self.config.rx_boost { 0x96 } else { 0x94 };
        self.reg_w_8(Register::RxGain, val).await?;

        match rx_mode {
            RxMode::DutyCycle(args) => {
                let op = [
                    OpCode::SetRxDutyCycle.value(),
                    Self::timeout_1(args.rx_time),
                    Self::timeout_2(args.rx_time),
                    Self::timeout_3(args.rx_time),
                    Self::timeout_1(args.sleep_time),
                    Self::timeout_2(args.sleep_time),
                    Self::timeout_3(args.sleep_time),
                ];
                self.intf.write(&op, false).await
            }
            RxMode::Single(_) => {
                let op = [
                    OpCode::SetRx.value(),
                    Self::timeout_1(0),
                    Self::timeout_2(0),
                    Self::timeout_3(0),
                ];
                self.intf.write(&op, false).await
            }
            RxMode::SingleMs(ms) => {
                // SetRx ticks are 15.625 us, 64 per millisecond; 0xffffff is
                // the continuous sentinel, so saturate below it.
                let ticks = (ms as u64 * 64).min(RX_CONTINUOUS_TIMEOUT as u64 - 1) as u32;
                let op = [
                    OpCode::SetRx.value(),
                    Self::timeout_1(ticks),
                    Self::timeout_2(ticks),
                    Self::timeout_3(ticks),
                ];
                self.intf.write(&op, false).await
            }
            RxMode::Continuous => {
                let op = [
                    OpCode::SetRx.value(),
                    Self::timeout_1(RX_CONTINUOUS_TIMEOUT),
                    Self::timeout_2(RX_CONTINUOUS_TIMEOUT),
                    Self::timeout_3(RX_CONTINUOUS_TIMEOUT),
                ];
                self.intf.write(&op, false).await
            }
        }
    }

    async fn get_rx_payload(
        &mut self,
        rx_pkt_params: &PacketParams,
        receiving_buffer: &mut [u8],
    ) -> Result<u16, RadioError> {
        let (rx_len, offset) = {
            let mut buf = [0x00u8; 2];
            let op_code = [OpCode::GetRxBufferStatus.value()];
            let status = self.intf.read_with_status(&op_code, &mut buf).await?;
            if OpStatusErrorMask::is_error(status) {
                return Err(RadioError::OpError(status));
            }
            (buf[0], buf[1])
        };

        let payload_length = if rx_pkt_params.implicit_header {
            self.reg_r_8(Register::PayloadLength).await?
        } else {
            rx_len
        };

        if (payload_length as usize) > receiving_buffer.len() {
            return Err(RadioError::PayloadSizeMismatch(
                payload_length as usize,
                receiving_buffer.len(),
            ));
        }
        self.intf
            .read(
                &[OpCode::ReadBuffer.value(), offset, 0x00u8],
                &mut receiving_buffer[..payload_length as usize],
            )
            .await?;
        Ok(payload_length.into())
    }

    async fn get_rx_packet_status(&mut self) -> Result<PacketStatus, RadioError> {
        let op_code = [OpCode::GetPacketStatus.value()];
        let mut pkt_status = [0x00u8; 3];
        let read_status = self.intf.read_with_status(&op_code, &mut pkt_status).await?;
        if OpStatusErrorMask::is_error(read_status) {
            return Err(RadioError::OpError(read_status));
        }
        if self.gfsk().is_some() {
            // RxStatus, RssiSync, RssiAvg: no SNR. RssiAvg, as RadioLib.
            return Ok(PacketStatus {
                rssi: Rssi::from_quarter_dbm(-2 * pkt_status[2] as i16),
                snr: Snr::from_quarter_db(0),
            });
        }
        // RssiPkt = -raw / 2 dBm, SnrPkt = raw (signed) / 4 dB
        let rssi = Rssi::from_quarter_dbm(-2 * pkt_status[0] as i16);
        let snr = Snr::from_quarter_db(pkt_status[1] as i8 as i16);

        Ok(PacketStatus { rssi, snr })
    }

    async fn get_rssi(&mut self) -> Result<i16, RadioError> {
        let op_code = [OpCode::GetRSSIInst.value()];
        let mut response = [0x00u8; 1];
        let read_status = self.intf.read_with_status(&op_code, &mut response).await?;
        if OpStatusErrorMask::is_error(read_status) {
            return Err(RadioError::OpError(read_status));
        }
        let rssi = ((-(response[0] as i32)) >> 1) as i16;
        Ok(rssi)
    }

    async fn get_status(&mut self) -> Result<Option<u8>, RadioError> {
        let mut status = [0u8; 1];
        self.intf.read(&[OpCode::GetStatus.value()], &mut status).await?;
        Ok(Some(status[0]))
    }

    async fn get_frequency_error(&mut self, bandwidth_hz: u32) -> Result<Option<i32>, RadioError> {
        if self.gfsk().is_some() {
            self.rx_no_crc = false;
            return Ok(None);
        }
        let register = Register::FreqErrorRxCrc;
        let mut raw = [0u8; 3];
        self.rx_no_crc = false;
        self.intf
            .read(
                &[OpCode::ReadRegister.value(), register.addr1(), register.addr2(), 0],
                &mut raw,
            )
            .await?;
        // Bit 4 of the same register: the header announced a payload CRC
        self.rx_no_crc = raw[0] & 0x10 == 0;

        let raw = ((raw[0] as u32) << 16) | ((raw[1] as u32) << 8) | raw[2] as u32;
        Ok(frequency_error_hz(raw, bandwidth_hz))
    }

    fn rx_no_crc(&self) -> bool {
        self.rx_no_crc
    }

    async fn get_rx_coding_rate(&mut self) -> Result<Option<u8>, RadioError> {
        if self.gfsk().is_some() {
            return Ok(None);
        }
        let raw = self.reg_r_8(Register::LoraRxCodingRate).await?;
        Ok(Some((raw & 0x70) >> 4))
    }

    async fn do_cad(&mut self, mdltn_params: &ModulationParams) -> Result<(), RadioError> {
        self.do_cad_with_params(mdltn_params, 0x00, 0).await
    }

    async fn do_cad_goto_rx(&mut self, mdltn_params: &ModulationParams, timeout_ms: u32) -> Result<(), RadioError> {
        self.do_cad_with_params(mdltn_params, 0x01, timeout_ms).await
    }

    // Set the IRQ mask and DIO masks
    async fn set_irq_params(&mut self, radio_mode: Option<RadioMode>) -> Result<(), RadioError> {
        let mut irq_mask: u16 = IrqMask::None.value();
        let mut dio1_mask: u16 = IrqMask::None.value();
        let dio2_mask: u16 = IrqMask::None.value();
        let dio3_mask: u16 = IrqMask::None.value();

        match radio_mode {
            Some(RadioMode::Standby) => {
                irq_mask = IrqMask::All.value();
                dio1_mask = IrqMask::All.value();
            }
            Some(RadioMode::Transmit) => {
                irq_mask = IrqMask::TxDone.value() | IrqMask::RxTxTimeout.value();
                dio1_mask = IrqMask::TxDone.value() | IrqMask::RxTxTimeout.value();
            }
            // GFSK: the end of a frame only. The preamble detector fires on
            // noise and would keep waking the host.
            Some(RadioMode::Receive(_)) if self.gfsk().is_some() => {
                irq_mask = IrqMask::RxDone.value() | IrqMask::RxTxTimeout.value() | IrqMask::CRCError.value();
                dio1_mask = irq_mask;
            }
            Some(RadioMode::Receive(_)) => {
                irq_mask = IrqMask::All.value();
                dio1_mask = IrqMask::All.value();
            }
            Some(RadioMode::ChannelActivityDetection) => {
                irq_mask = IrqMask::CADDone.value() | IrqMask::CADActivityDetected.value();
                dio1_mask = IrqMask::CADDone.value() | IrqMask::CADActivityDetected.value();
            }
            _ => {}
        }

        let op_code_and_masks = [
            OpCode::CfgDIOIrq.value(),
            ((irq_mask >> 8) & 0x00FF) as u8,
            (irq_mask & 0x00FF) as u8,
            ((dio1_mask >> 8) & 0x00FF) as u8,
            (dio1_mask & 0x00FF) as u8,
            ((dio2_mask >> 8) & 0x00FF) as u8,
            (dio2_mask & 0x00FF) as u8,
            ((dio3_mask >> 8) & 0x00FF) as u8,
            (dio3_mask & 0x00FF) as u8,
        ];
        self.intf.write(&op_code_and_masks, false).await
    }

    async fn set_tx_continuous_wave_mode(&mut self) -> Result<(), RadioError> {
        self.intf.iv.enable_rf_switch_tx().await?;

        let op_code = [OpCode::SetTxContinuousWave.value()];
        self.intf.write(&op_code, false).await
    }

    async fn await_irq(&mut self) -> Result<(), RadioError> {
        self.intf.iv.await_irq().await
    }

    async fn get_irq_state(&mut self, radio_mode: RadioMode) -> Result<Option<IrqState>, RadioError> {
        let irq_flags = self.read_irq_flags(radio_mode).await?;
        Self::interpret_irq_flags(irq_flags, radio_mode)
    }

    async fn clear_irq_status(&mut self) -> Result<(), RadioError> {
        self.clear_irq_flags(0xFFFF).await
    }

    /// Process the radio IRQ. Log unexpected interrupts. Packets from other
    /// devices can cause unexpected interrupts.
    ///
    /// NB! Do not await this future in a select branch as interrupting it
    /// mid-flow could cause radio lock up.
    async fn process_irq_event(
        &mut self,
        radio_mode: RadioMode,
        clear_interrupts: bool,
    ) -> Result<Option<IrqState>, RadioError> {
        let irq_flags = self.read_irq_flags(radio_mode).await?;

        if clear_interrupts {
            // Clear exactly what was read, as the LR1110 driver does. Clearing
            // everything wipes an IRQ that fires between the read and the
            // clear (an RxDone right after HeaderValid), and DIO1 never rises
            // for it again: the receive waits forever.
            //
            // In CAD only the CAD bits: after CAD_GOTO_RX a short packet can
            // already be done (RxDone, CRC error, timeout) when the CAD IRQ
            // is serviced, and the receive that follows must still see it
            // (review C-08; C++ clears CAD_DONE | CAD_DETECTED only).
            let clear = match radio_mode {
                RadioMode::ChannelActivityDetection => {
                    irq_flags & (IrqMask::CADDone.value() | IrqMask::CADActivityDetected.value())
                }
                _ => irq_flags,
            };
            self.clear_irq_flags(clear).await?;
        }

        let irq_state = Self::interpret_irq_flags(irq_flags, radio_mode);

        if let (RadioMode::Receive(RxMode::Single(_)), Ok(Some(IrqState::Done))) = (radio_mode, &irq_state) {
            self.handle_implicit_header_mode().await?;
        }

        irq_state
    }
}

impl<SPI, IV, C> Sx126x<SPI, IV, C>
where
    SPI: SpiDevice<u8>,
    IV: InterfaceVariant,
    C: Sx126xVariant,
{
    /// GetIrqStatus.
    async fn read_irq_flags(&mut self, radio_mode: RadioMode) -> Result<u16, RadioError> {
        let op_code = [OpCode::GetIrqStatus.value()];
        let mut irq_status = [0x00u8, 0x00u8];
        let read_status = self.intf.read_with_status(&op_code, &mut irq_status).await?;
        let irq_flags = ((irq_status[0] as u16) << 8) | (irq_status[1] as u16);

        if OpStatusErrorMask::is_error(read_status) {
            debug!(
                "process_irq read status error = 0x{:x} in radio mode {}",
                read_status, radio_mode
            );
        }
        Ok(irq_flags)
    }

    /// ClearIrqStatus for `flags` only.
    async fn clear_irq_flags(&mut self, flags: u16) -> Result<(), RadioError> {
        if flags == 0 {
            return Ok(());
        }
        let op_code_and_irq_status = [OpCode::ClrIrqStatus.value(), (flags >> 8) as u8, flags as u8];
        self.intf.write(&op_code_and_irq_status, false).await
    }

    fn interpret_irq_flags(irq_flags: u16, radio_mode: RadioMode) -> Result<Option<IrqState>, RadioError> {
        debug!(
            "process_irq satisfied: irq_flags = 0x{:x} in radio mode {}",
            irq_flags, radio_mode
        );

        if IrqMask::HeaderValid.is_set(irq_flags) {
            debug!("HeaderValid in radio mode {}", radio_mode);
        }
        if IrqMask::PreambleDetected.is_set(irq_flags) {
            debug!("PreambleDetected in radio mode {}", radio_mode);
        }
        if IrqMask::SyncwordValid.is_set(irq_flags) {
            debug!("SyncwordValid in radio mode {}", radio_mode);
        }

        match radio_mode {
            RadioMode::Transmit => {
                if IrqMask::TxDone.is_set(irq_flags) {
                    return Ok(Some(IrqState::Done));
                }
                if IrqMask::RxTxTimeout.is_set(irq_flags) {
                    return Err(RadioError::TransmitTimeout);
                }
            }
            RadioMode::Receive(_) => {
                // A header or payload CRC failure is an outcome of the
                // receive, not a footnote to it: the caller must not read the
                // buffer as a packet.
                if IrqMask::HeaderError.is_set(irq_flags) {
                    debug!("HeaderError in radio mode {}", radio_mode);
                    return Err(RadioError::HeaderError);
                }
                if IrqMask::CRCError.is_set(irq_flags) {
                    debug!("CRCError in radio mode {}", radio_mode);
                    return Err(RadioError::CrcError);
                }
                if IrqMask::RxDone.is_set(irq_flags) {
                    debug!("RxDone in radio mode {}", radio_mode);
                    return Ok(Some(IrqState::Done));
                }
                if IrqMask::RxTxTimeout.is_set(irq_flags) {
                    return Err(RadioError::ReceiveTimeout);
                }
                if IrqMask::HeaderValid.is_set(irq_flags) {
                    return Ok(Some(IrqState::HeaderReceived));
                }
                if IrqMask::PreambleDetected.is_set(irq_flags) {
                    return Ok(Some(IrqState::PreambleReceived));
                }
            }
            RadioMode::ChannelActivityDetection => {
                if IrqMask::CADDone.is_set(irq_flags) {
                    return Ok(Some(if IrqMask::CADActivityDetected.is_set(irq_flags) {
                        IrqState::CadDetected
                    } else {
                        IrqState::Done
                    }));
                }
            }
            RadioMode::Sleep | RadioMode::Standby | RadioMode::Listen => {
                warn!("IRQ during sleep/standby/listen?");
            }
            // Never entered by this driver; a panic here would take the node
            // down for a radio question.
            RadioMode::FrequencySynthesis => {}
        }

        // If none of the specific conditions are met, return None to indicate no IRQ state change.
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    // -17 (0xEF) to +14 (0x0E) dBm by step of 1 dB if low power PA is selected
    // -9 (0xF7) to +22 (0x16) dBm by step of 1 dB if high power PA is selected
    fn power_level_negative_value_conversion() {
        let mut i32_val: i32 = -17;
        assert_eq!(i32_val as u8, 0xefu8);
        i32_val = -9;
        assert_eq!(i32_val as u8, 0xf7u8);
    }
}

/// RadioLib `SX126x::getFrequencyError` (8.0.0 form): the 20-bit two's
/// complement FEI in the low bits of registers 0x076B..=0x076D (the top
/// nibble of 0x076B is the RX CRC flag), scaled as `raw * BW_Hz * 155 /
/// 160_000_000` Hz. The register is not in the SX126x datasheet; Semtech's
/// SX126xLib reads it the same way. `None` without a bandwidth.
pub fn frequency_error_hz(raw: u32, bandwidth_hz: u32) -> Option<i32> {
    if bandwidth_hz == 0 {
        return None;
    }
    let signed = (((raw & 0x000F_FFFF) << 12) as i32) >> 12;
    let numerator = 155i64 * i64::from(signed) * i64::from(bandwidth_hz);
    // Rounded half away from zero.
    let denominator = 160_000_000i64;
    let half = denominator / 2;
    let error = if numerator < 0 {
        (numerator - half) / denominator
    } else {
        (numerator + half) / denominator
    };
    i32::try_from(error).ok()
}

#[cfg(test)]
mod frequency_error_tests {
    use super::frequency_error_hz;

    #[test]
    fn scales_like_radiolib_with_the_exact_bandwidth() {
        // 1.55 * 10000 / (1600 / 62.5) = 605.47 Hz; 62 kHz would give 600.6
        assert_eq!(frequency_error_hz(10_000, 62_500), Some(605));
        assert_eq!(frequency_error_hz(10_000, 125_000), Some(1211));
        // negative: sign-extended from bit 19
        assert_eq!(
            frequency_error_hz(0x000F_FFFF & (-10_000i32 as u32), 125_000),
            Some(-1211)
        );
        // the CRC flag in the top nibble of 0x076B is not part of it
        assert_eq!(frequency_error_hz(0x0010_0000 | 10_000, 125_000), Some(1211));
        // full range at 500 kHz stays in i32
        assert_eq!(frequency_error_hz(0x0007_FFFF, 500_000), Some(253_952));
        assert_eq!(frequency_error_hz(10_000, 0), None);
    }
}

#[cfg(test)]
mod gfsk_tests {
    use super::*;

    /// 50 kbit/s, 25 kHz deviation, 117.3 kHz filter, 32 preamble bits, on
    /// the numbers RadioLib's `beginFSK` computes for them.
    #[test]
    fn encodings_follow_radiolib() {
        let params = GfskParams {
            bitrate_bps: 50_000,
            deviation_hz: 25_000,
            rx_bandwidth_hz: 117_300,
            preamble_bits: 32,
            sync_word: 0x2D4B_D493,
        };
        assert_eq!(
            gfsk_modulation_params(&params),
            Ok([0x8B, 0x00, 0x50, 0x00, 0x00, 0x0B, 0x00, 0x66, 0x66])
        );
        // between two filters the wider one, above all the widest
        let filter = |rx_bandwidth_hz| {
            gfsk_modulation_params(&GfskParams {
                rx_bandwidth_hz,
                ..params
            })
            .unwrap()[5]
        };
        assert_eq!(filter(100_000), 0x0B);
        assert_eq!(filter(4_800), 0x1F);
        assert_eq!(filter(500_000), 0x09);
        assert_eq!(
            gfsk_packet_params(32, 200),
            Ok([0x8C, 0, 32, 0x05, 32, 0, 0x01, 200, 0x06, 0])
        );
        for bad in [
            GfskParams {
                bitrate_bps: 300_001,
                ..params
            },
            GfskParams {
                deviation_hz: 200_001,
                ..params
            },
        ] {
            assert_eq!(gfsk_modulation_params(&bad), Err(RadioError::InvalidConfiguration));
        }
        assert_eq!(gfsk_packet_params(8, 200), Err(RadioError::InvalidConfiguration));
    }
}
