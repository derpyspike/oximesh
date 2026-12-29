use embedded_hal_async::delay::DelayNs;

use crate::mod_params::*;

/// Functions implemented for an embedded framework for an MCU/LoRa chip combination
/// to allow this crate to control the LoRa chip.
#[allow(async_fn_in_trait)]
pub trait InterfaceVariant {
    /// Reset the LoRa chip
    async fn reset(&mut self, delay: &mut impl DelayNs) -> Result<(), RadioError>;
    /// Wait for the LoRa chip to become available for an operation
    async fn wait_on_busy(&mut self) -> Result<(), RadioError>;
    /// Wait for the LoRa chip to indicate an event has occurred
    async fn await_irq(&mut self) -> Result<(), RadioError>;
    /// Enable an antenna used for receive operations, disabling other antennas
    async fn enable_rf_switch_rx(&mut self) -> Result<(), RadioError>;
    /// Enable an antenna used for send operations, disabling other antennas
    async fn enable_rf_switch_tx(&mut self) -> Result<(), RadioError>;
    /// Disable all antennas
    async fn disable_rf_switch(&mut self) -> Result<(), RadioError>;
    /// OxiMesh: waits `ms` milliseconds, for a driver step that RadioLib
    /// paces with `hal->delay` (LR2021 front-end calibration retries). The
    /// default does not wait: an interface without a timer keeps the old
    /// back-to-back behaviour. OxiMesh boards use `BoundedBusy`, which waits.
    async fn delay_ms(&mut self, ms: u32) {
        let _ = ms;
    }
}

/// Specifies an IRQ processing state to run the loop to
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IrqState {
    /// Runs the loop until after the preamble has been received
    PreambleReceived,
    /// A LoRa header was read: a frame we can decode is arriving
    HeaderReceived,
    /// Runs the loop until the operation is fully complete
    Done,
    /// The channel activity detection finished and found activity
    /// (`Done` is a CAD that finished on a quiet channel)
    CadDetected,
}

/// Functions implemented for a specific kind of LoRa chip, called internally by the outward facing
/// LoRa physical layer API
#[allow(async_fn_in_trait)]
pub trait RadioKind {
    /// Minimum preamble-detection window, in symbols, for a single receive.
    ///
    /// LoRaWAN receive-window timing adds this many symbols beyond the
    /// calculated window span, ensuring the chip has enough preamble in the
    /// window to detect it regardless of data rate.
    ///
    /// Radio implementations may override the default. It can also be changed
    /// at runtime via
    /// [`LorawanRadio::set_min_rx_symbols`](crate::lorawan_radio::LorawanRadio::set_min_rx_symbols).
    const DEFAULT_MIN_RX_SYMBOLS: u16 = 6;

    /// Whether the chip has a warm sleep that retains receive configuration.
    ///
    /// Used when possible between TX and RX1 and between RX1 and RX2. Only
    /// chips with a real retention sleep should set this.
    const SUPPORTS_WARM_START: bool = false;

    /// Largest symbol count the chip's single-RX preamble timeout can express;
    /// [`RxMode::Single`] requests above it are clamped to it by the driver.
    ///
    /// [`LorawanRadio`](crate::lorawan_radio::LorawanRadio) switches to
    /// [`RxMode::SingleMs`] when the desired timeout exceeds this value and the
    /// chip supports a timed single receive.
    const MAX_SINGLE_RX_SYMBOLS: u16 = u16::MAX;

    /// Whether the chip can close a single receive with its wall-clock RX
    /// timer ([`RxMode::SingleMs`]).
    ///
    /// If the desired timeout exceeds [`RadioKind::MAX_SINGLE_RX_SYMBOLS`] and
    /// this is `false`, the timeout is clamped to the largest supported symbol
    /// count and a warning is logged.
    const SUPPORTS_TIMED_SINGLE_RX: bool = false;

    /// Initialize lora radio
    ///
    /// The sync word is given in the 16-bit sx126x register form; the legacy
    /// single-byte form 0xYZ corresponds to 0xY4Z4.
    async fn init_lora(&mut self, sync_word: u16) -> Result<(), RadioError>;
    /// Apply a new LoRa sync word to the chip, in the same 16-bit form as
    /// [`RadioKind::init_lora`]
    async fn set_lora_sync_word(&mut self, sync_word: u16) -> Result<(), RadioError>;
    /// Create modulation parameters specific to the LoRa chip kind and type
    fn create_modulation_params(
        &self,
        spreading_factor: SpreadingFactor,
        bandwidth: Bandwidth,
        coding_rate: CodingRate,
        frequency_in_hz: u32,
    ) -> Result<ModulationParams, RadioError>;
    /// Create packet parameters specific to the LoRa chip kind and type
    fn create_packet_params(
        &self,
        preamble_length: u16,
        implicit_header: bool,
        payload_length: u16,
        crc_on: bool,
        iq_inverted: bool,
        modulation_params: &ModulationParams,
    ) -> Result<PacketParams, RadioError>;
    /// Reset the loRa chip
    async fn reset(&mut self, delay: &mut impl DelayNs) -> Result<(), RadioError>;
    /// Ensure the LoRa chip is in the appropriate state to allow operation requests
    async fn ensure_ready(&mut self, mode: RadioMode) -> Result<(), RadioError>;
    /// Place the LoRa chip in standby mode
    async fn set_standby(&mut self) -> Result<(), RadioError>;
    /// Place the LoRa chip in power-saving mode
    async fn set_sleep(&mut self, warm_start_if_possible: bool, delay: &mut impl DelayNs) -> Result<(), RadioError>;
    /// Set the LoRa chip send and receive buffer base addresses
    async fn set_tx_rx_buffer_base_address(
        &mut self,
        tx_base_addr: usize,
        rx_base_addr: usize,
    ) -> Result<(), RadioError>;
    /// Perform any necessary LoRa chip power setup prior to a send operation
    async fn set_tx_power_and_ramp_time(
        &mut self,
        output_power: i32,
        mdltn_params: Option<&ModulationParams>,
        is_tx_prep: bool,
    ) -> Result<(), RadioError>;
    /// Set the LoRa chip modulation parameters prior to using a communication channel
    async fn set_modulation_params(&mut self, mdltn_params: &ModulationParams) -> Result<(), RadioError>;
    /// Set the LoRa chip packet parameters prior to sending or receiving packets
    async fn set_packet_params(&mut self, pkt_params: &PacketParams) -> Result<(), RadioError>;
    /// Set the LoRa chip to support a given communication channel frequency
    async fn calibrate_image(&mut self, frequency_in_hz: u32) -> Result<(), RadioError>;
    /// Set the frequency for a communication channel
    async fn set_channel(&mut self, frequency_in_hz: u32) -> Result<(), RadioError>;
    /// Set a payload for a subsequent send operation
    async fn set_payload(&mut self, payload: &[u8]) -> Result<(), RadioError>;
    /// Perform a transmit operation
    /// After `do_tx`: write what [`RadioKind::set_payload`] could not fit in
    /// the chip's buffer while the frame goes out (FIFO streaming). Nothing
    /// for chips whose buffer takes every frame they send.
    async fn feed_tx(&mut self, _payload: &[u8]) -> Result<(), RadioError> {
        Ok(())
    }
    /// During a receive, before the frame has ended: read what has arrived
    /// into `receiving_buffer` when the chip's buffer is too small for the
    /// whole frame (FIFO streaming); [`RadioKind::get_rx_payload`] reads the
    /// rest. Nothing for other chips.
    async fn drain_rx(&mut self, _receiving_buffer: &mut [u8]) -> Result<(), RadioError> {
        Ok(())
    }
    /// Start the transmit set up by `set_payload`
    async fn do_tx(&mut self) -> Result<(), RadioError>;
    /// Set up to perform a receive operation (single-shot, continuous, or duty cycle)
    async fn do_rx(&mut self, rx_mode: RxMode) -> Result<(), RadioError>;
    /// Get an available packet made available as the result of a receive operation
    async fn get_rx_payload(
        &mut self,
        rx_pkt_params: &PacketParams,
        receiving_buffer: &mut [u8],
    ) -> Result<u16, RadioError>;
    /// Get the RSSI and SNR for the packet made available as the result of a receive operation
    async fn get_rx_packet_status(&mut self) -> Result<PacketStatus, RadioError>;
    /// Get the current RSSI
    async fn get_rssi(&mut self) -> Result<i16, RadioError>;
    /// The raw chip status byte (SX126x `GetStatus`), when supported.
    async fn get_status(&mut self) -> Result<Option<u8>, RadioError> {
        Ok(None)
    }
    /// Get the last packet's carrier frequency error in hertz, when supported.
    async fn get_frequency_error(&mut self, _bandwidth_hz: u32) -> Result<Option<i32>, RadioError> {
        Ok(None)
    }
    /// Get the received coding-rate value from the LoRa header, when supported.
    async fn get_rx_coding_rate(&mut self) -> Result<Option<u8>, RadioError> {
        Ok(None)
    }
    /// Set the multi-SF side detectors (LR2021, at most 3; empty clears),
    /// checked against the main detector's `mdltn_params`. They apply from
    /// the next receive. `Ok(false)`: the chip has none.
    async fn set_side_detectors(
        &mut self,
        _sides: &[SideDetector],
        _mdltn_params: &ModulationParams,
    ) -> Result<bool, RadioError> {
        Ok(false)
    }
    /// The detector that caught the frame of the last
    /// [`get_rx_packet_status`](Self::get_rx_packet_status): 0 the main one,
    /// 1..=3 a side detector.
    fn rx_detector(&self) -> u8 {
        0
    }
    /// Whether the last packet's LoRa header said it has no payload CRC, as
    /// RadioLib's `getLoRaRxHeaderInfo`. Read with the packet status, the
    /// frequency error (SX126x) or the coding rate (LR1110), so ask after
    /// those. False when the chip does not tell.
    fn rx_no_crc(&self) -> bool {
        false
    }
    /// Switch the chip to FLRC (`Some`) or back to LoRa (`None`). Call it in
    /// standby, after `init_lora`; the next modulation and packet parameter
    /// calls then program FLRC. `Ok(false)`: the chip has no FLRC.
    async fn set_flrc(&mut self, params: Option<FlrcParams>) -> Result<bool, RadioError> {
        Ok(params.is_none())
    }
    /// Whether [`set_flrc`](Self::set_flrc) can switch this chip to FLRC.
    fn supports_flrc(&self) -> bool {
        false
    }
    /// Switch the chip to GFSK (`Some`) or back to LoRa (`None`), as
    /// [`set_flrc`](Self::set_flrc). `Ok(false)`: the driver has no GFSK.
    async fn set_gfsk(&mut self, params: Option<GfskParams>) -> Result<bool, RadioError> {
        Ok(params.is_none())
    }
    /// Whether [`set_gfsk`](Self::set_gfsk) can switch this chip to GFSK.
    fn supports_gfsk(&self) -> bool {
        false
    }
    /// LR20xx only: send every LoRa packet with a raw coding rate the
    /// configured one can't name, 8 (long interleaver + convolutional 4/6)
    /// or 9 (+ convolutional 4/8); 0 goes back to the configured rate. From
    /// the next modulation parameters on; receiving is unaffected, as the
    /// header carries the rate. `false`: the chip has no such rate.
    fn set_convolutional(&mut self, raw: u8) -> bool {
        raw == 0
    }
    /// Whether [`set_convolutional`](Self::set_convolutional) takes 8 and 9.
    fn supports_convolutional(&self) -> bool {
        false
    }
    /// ADS-B receive on 1090 MHz (`true`) or back to LoRa (`false`). Call it
    /// in standby, after `init_lora`; the chip is set up for the 1090 MHz
    /// frames, refuses to transmit, and the next modulation and packet
    /// parameter calls program the same receiver. `Ok(false)`: the chip has
    /// no ADS-B receiver.
    async fn set_adsb(&mut self, on: bool) -> Result<bool, RadioError> {
        Ok(!on)
    }
    /// Whether [`set_adsb`](Self::set_adsb) can switch this chip to ADS-B.
    fn supports_adsb(&self) -> bool {
        false
    }
    /// Perform a channel activity detection operation
    async fn do_cad(&mut self, mdltn_params: &ModulationParams) -> Result<(), RadioError>;
    /// Perform CAD and enter receive automatically when activity is detected.
    ///
    /// `timeout_ms` bounds the receive window after detection. Drivers that
    /// cannot transition from CAD directly into RX return an error.
    async fn do_cad_goto_rx(&mut self, _mdltn_params: &ModulationParams, _timeout_ms: u32) -> Result<(), RadioError> {
        Err(RadioError::InvalidRadioMode)
    }
    /// Set the LoRa chip to provide notification of specific events based on radio state
    async fn set_irq_params(&mut self, radio_mode: Option<RadioMode>) -> Result<(), RadioError>;
    /// Set the LoRa chip into the TxContinuousWave mode
    async fn set_tx_continuous_wave_mode(&mut self) -> Result<(), RadioError>;

    /// Await for an IRQ event. This is droppable and thus safe to use in a select branch.
    async fn await_irq(&mut self) -> Result<(), RadioError>;
    /// Process LoRa radio IRQs
    async fn process_irq_event(
        &mut self,
        radio_mode: RadioMode,
        clear_interrupts: bool,
    ) -> Result<Option<IrqState>, RadioError>;

    /// Get IRQ state
    async fn get_irq_state(&mut self, radio_mode: RadioMode) -> Result<Option<IrqState>, RadioError>;
    /// Clear IRQ status
    async fn clear_irq_status(&mut self) -> Result<(), RadioError>;
}
