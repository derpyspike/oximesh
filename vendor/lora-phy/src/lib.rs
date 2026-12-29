#![no_std]
#![deny(rust_2018_idioms)]
#![warn(missing_docs)]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! ## Feature flags
#![doc = document_features::document_features!(feature_label = r#"<span class="stab portability"><code>{feature}</code></span>"#)]
#![doc = include_str!("../README.md")]

// This must go FIRST so that all the other modules see its macros.
pub(crate) mod fmt;

/// The read/write interface between an embedded framework/MCU combination and a LoRa chip
pub(crate) mod interface;
/// InterfaceVariant implementations using `embedded-hal`.
pub mod iv;
/// Specific implementation to support Semtech LR1110/LR1120/LR1121 chips
pub mod lr1110;
/// LR11xx-specific SPI interface (different protocol than SX126x/SX127x)
pub(crate) mod lr1110_interface;
/// Specific implementation to support the Semtech LR2021 chip (LoRa only)
pub mod lr2021;
/// Parameters used across the lora-phy crate to support various use cases
pub mod mod_params;
/// Traits implemented externally or internally to support control of LoRa chips
pub mod mod_traits;
/// Specific implementation to support Semtech Sx126x chips
pub mod sx126x;
/// Specific implementation to support Semtech Sx127x chips
pub mod sx127x;
#[cfg(test)]
#[macro_use]
extern crate std;
#[cfg(test)]
pub(crate) mod test_fixtures;

pub use crate::mod_params::RxMode;

pub use embedded_hal_async::delay::DelayNs;
use interface::*;
use mod_params::*;
use mod_traits::*;

/// Sync word for public LoRaWAN networks (0x34 in the legacy single-byte form)
const LORAWAN_PUBLIC_SYNCWORD: u16 = 0x3444;

/// Sync word for private LoRaWAN networks (0x12 in the legacy single-byte form)
const LORAWAN_PRIVATE_SYNCWORD: u16 = 0x1424;

/// Provides the physical layer API to support LoRa chips
pub struct LoRa<RK, DLY>
where
    RK: RadioKind,
    DLY: DelayNs,
{
    radio_kind: RK,
    delay: DLY,
    radio_mode: RadioMode,
    sync_word: u16,
    cold_start: bool,
    calibrate_image: bool,
    /// The frame arriving now has shown its header.
    header_seen: bool,
}

impl<RK, DLY> LoRa<RK, DLY>
where
    RK: RadioKind,
    DLY: DelayNs,
{
    /// Build and return a new instance of the LoRa physical layer API with a specified sync word,
    /// given in the legacy single-byte form (e.g. 0x34 for public LoRaWAN networks)
    pub async fn with_syncword(radio_kind: RK, sync_word: u8, delay: DLY) -> Result<Self, RadioError> {
        Self::with_syncword_raw(radio_kind, sync_word_from_legacy(sync_word), delay).await
    }

    // Build with a sync word in the 16-bit form (see [`LoRa::set_lora_sync_word`])
    async fn with_syncword_raw(radio_kind: RK, sync_word: u16, delay: DLY) -> Result<Self, RadioError> {
        let mut lora = Self {
            radio_kind,
            delay,
            radio_mode: RadioMode::Sleep,
            sync_word,
            cold_start: true,
            calibrate_image: true,
            header_seen: false,
        };
        lora.init().await?;

        Ok(lora)
    }

    /// Build and return a new instance of the LoRa physical layer API to
    /// control an initialized LoRa radio for LoRaWAN public or private network.
    ///
    /// In order to configure radio to use non-LoRaWAN networks, use
    /// [`LoRa::with_syncword()`] which has `sync_word` argument.
    pub async fn new(radio_kind: RK, enable_public_network: bool, delay: DLY) -> Result<Self, RadioError> {
        let sync_word = if enable_public_network {
            LORAWAN_PUBLIC_SYNCWORD
        } else {
            LORAWAN_PRIVATE_SYNCWORD
        };
        Self::with_syncword_raw(radio_kind, sync_word, delay).await
    }

    /// Wait for an IRQ event to occur
    pub async fn wait_for_irq(&mut self) -> Result<(), RadioError> {
        self.radio_kind.await_irq().await
    }

    /// Process an IRQ event and return the new state of the radio
    ///
    /// # Warning
    /// This function is not safe to drop or cancel, as it calls `process_irq_event`, which must run to completion to avoid radio lockups.
    /// Do not call this function within a select branch or in any context where it may be prematurely canceled.
    pub async fn process_irq_event(&mut self) -> Result<Option<IrqState>, RadioError> {
        self.radio_kind.process_irq_event(self.radio_mode, false).await
    }

    /// Create modulation parameters for a communication channel
    pub fn create_modulation_params(
        &mut self,
        spreading_factor: SpreadingFactor,
        bandwidth: Bandwidth,
        coding_rate: CodingRate,
        frequency_in_hz: u32,
    ) -> Result<ModulationParams, RadioError> {
        self.radio_kind
            .create_modulation_params(spreading_factor, bandwidth, coding_rate, frequency_in_hz)
    }

    /// Create packet parameters for a transmit operation on a communication channel
    pub fn create_tx_packet_params(
        &mut self,
        preamble_length: u16,
        implicit_header: bool,
        crc_on: bool,
        iq_inverted: bool,
        modulation_params: &ModulationParams,
    ) -> Result<PacketParams, RadioError> {
        self.radio_kind.create_packet_params(
            preamble_length,
            implicit_header,
            0,
            crc_on,
            iq_inverted,
            modulation_params,
        )
    }

    /// Create packet parameters for a receive operation on a communication channel
    pub fn create_rx_packet_params(
        &mut self,
        preamble_length: u16,
        implicit_header: bool,
        max_payload_length: u16,
        crc_on: bool,
        iq_inverted: bool,
        modulation_params: &ModulationParams,
    ) -> Result<PacketParams, RadioError> {
        self.radio_kind.create_packet_params(
            preamble_length,
            implicit_header,
            max_payload_length,
            crc_on,
            iq_inverted,
            modulation_params,
        )
    }

    /// Initialize the radio for LoRa physical layer communications
    pub async fn init(&mut self) -> Result<(), RadioError> {
        loop {
            self.cold_start = true;
            self.radio_kind.reset(&mut self.delay).await?;
            // A hardware reset leaves the chip in standby whatever mode it was
            // in (a re-init of a wedged chip arrives here mid-operation).
            self.radio_mode = RadioMode::Standby;
            self.radio_kind.ensure_ready(self.radio_mode).await?;
            self.radio_kind.set_standby().await?;
            self.radio_mode = RadioMode::Standby;
            // At most once: an SX126x module without the TCXO.
            match self.do_cold_start().await {
                Err(RadioError::ResetNeeded) => {}
                result => return result,
            }
        }
    }

    async fn do_cold_start(&mut self) -> Result<(), RadioError> {
        self.radio_kind.init_lora(self.sync_word).await?;
        self.radio_kind.set_tx_power_and_ramp_time(0, None, false).await?;
        self.radio_kind.set_irq_params(Some(self.radio_mode)).await?;
        self.cold_start = false;
        self.calibrate_image = true;
        Ok(())
    }

    /// Place the LoRa physical layer in standby mode
    pub async fn enter_standby(&mut self) -> Result<(), RadioError> {
        self.radio_kind.set_standby().await
    }

    /// Apply a new LoRa sync word to the chip.
    ///
    /// The sync word is given in the 16-bit form the sx126x family writes to
    /// its sync word registers; the legacy single-byte form 0xYZ used by the
    /// older chips corresponds to 0xY4Z4 (LoRaWAN public 0x34 -> 0x3444,
    /// private 0x12 -> 0x1424). The sx127x and lr1110 only support values of
    /// that shape and return `RadioError::InvalidSyncWord` for others.
    pub async fn set_lora_sync_word(&mut self, sync_word: u16) -> Result<(), RadioError> {
        self.radio_kind.ensure_ready(self.radio_mode).await?;
        if self.radio_mode != RadioMode::Standby {
            self.radio_kind.set_standby().await?;
            self.radio_mode = RadioMode::Standby;
        }
        self.radio_kind.set_lora_sync_word(sync_word).await?;
        self.sync_word = sync_word;
        Ok(())
    }

    /// Switch the chip to FLRC or back to LoRa, in standby. `Ok(false)`: the
    /// chip has no FLRC. See [`RadioKind::set_flrc`].
    pub async fn set_flrc(&mut self, params: Option<FlrcParams>) -> Result<bool, RadioError> {
        self.radio_kind.ensure_ready(self.radio_mode).await?;
        if self.radio_mode != RadioMode::Standby {
            self.radio_kind.set_standby().await?;
            self.radio_mode = RadioMode::Standby;
        }
        self.radio_kind.set_flrc(params).await
    }

    /// Whether the chip has FLRC.
    pub fn supports_flrc(&self) -> bool {
        self.radio_kind.supports_flrc()
    }

    /// Switch the chip to GFSK or back to LoRa, in standby. `Ok(false)`: the
    /// driver has no GFSK. See [`RadioKind::set_gfsk`].
    pub async fn set_gfsk(&mut self, params: Option<GfskParams>) -> Result<bool, RadioError> {
        self.radio_kind.ensure_ready(self.radio_mode).await?;
        if self.radio_mode != RadioMode::Standby {
            self.radio_kind.set_standby().await?;
            self.radio_mode = RadioMode::Standby;
        }
        self.radio_kind.set_gfsk(params).await
    }

    /// Whether the chip has GFSK.
    pub fn supports_gfsk(&self) -> bool {
        self.radio_kind.supports_gfsk()
    }

    /// LR20xx convolutional coding on every LoRa packet sent, from the next
    /// modulation parameters on. See [`RadioKind::set_convolutional`].
    pub fn set_convolutional(&mut self, raw: u8) -> bool {
        self.radio_kind.set_convolutional(raw)
    }

    /// Whether the chip has the convolutional coding rates.
    pub fn supports_convolutional(&self) -> bool {
        self.radio_kind.supports_convolutional()
    }

    /// Switch the chip to ADS-B receive or back to LoRa, ending in standby.
    /// `Ok(false)`: the chip has no ADS-B receiver. See
    /// [`RadioKind::set_adsb`].
    pub async fn set_adsb(&mut self, on: bool) -> Result<bool, RadioError> {
        self.radio_kind.ensure_ready(self.radio_mode).await?;
        if self.radio_mode != RadioMode::Standby {
            self.radio_kind.set_standby().await?;
            self.radio_mode = RadioMode::Standby;
        }
        self.radio_kind.set_adsb(on).await
    }

    /// Whether the chip has an ADS-B receiver.
    pub fn supports_adsb(&self) -> bool {
        self.radio_kind.supports_adsb()
    }

    /// Place the LoRa physical layer in low power mode, specifying cold or
    /// warm start (if chip supports it)
    pub async fn sleep(&mut self, warm_start_if_possible: bool) -> Result<(), RadioError> {
        if self.radio_mode != RadioMode::Sleep {
            self.radio_kind.ensure_ready(self.radio_mode).await?;
            self.radio_kind
                .set_sleep(warm_start_if_possible, &mut self.delay)
                .await?;
            if !warm_start_if_possible {
                self.cold_start = true;
            }
            self.radio_mode = RadioMode::Sleep;
        }
        Ok(())
    }

    /// Prepare the radio for a transmit operation
    pub async fn prepare_for_tx(
        &mut self,
        mdltn_params: &ModulationParams,
        tx_pkt_params: &mut PacketParams,
        output_power: i32,
        buffer: &[u8],
    ) -> Result<(), RadioError> {
        self.prepare_modem(mdltn_params.frequency_in_hz).await?;

        self.radio_kind.set_modulation_params(mdltn_params).await?;
        self.radio_kind
            .set_tx_power_and_ramp_time(output_power, Some(mdltn_params), true)
            .await?;
        self.radio_kind.ensure_ready(self.radio_mode).await?;
        if self.radio_mode != RadioMode::Standby {
            self.radio_kind.set_standby().await?;
            self.radio_mode = RadioMode::Standby;
        }

        tx_pkt_params.set_payload_length(buffer.len())?;
        self.radio_kind.set_packet_params(tx_pkt_params).await?;
        self.radio_kind.set_channel(mdltn_params.frequency_in_hz).await?;
        self.radio_kind.set_payload(buffer).await?;
        self.radio_mode = RadioMode::Transmit;
        self.radio_kind.set_irq_params(Some(self.radio_mode)).await?;
        Ok(())
    }

    /// Execute a transmit operation
    ///
    /// # Warning
    /// This function is not safe to drop or cancel, as it calls `process_irq_event`, which must run to completion to avoid radio lockups.
    /// Do not call this function within a select branch or in any context where it may be prematurely canceled.
    pub async fn tx(&mut self) -> Result<(), RadioError> {
        if let RadioMode::Transmit = self.radio_mode {
            self.radio_kind.do_tx().await?;
            loop {
                self.wait_for_irq().await?;
                match self.radio_kind.process_irq_event(self.radio_mode, true).await {
                    Ok(Some(
                        IrqState::Done | IrqState::PreambleReceived | IrqState::HeaderReceived | IrqState::CadDetected,
                    )) => {
                        self.radio_mode = RadioMode::Standby;
                        return Ok(());
                    }
                    Ok(None) => continue,
                    Err(err) => {
                        self.radio_kind.ensure_ready(self.radio_mode).await?;
                        self.radio_kind.set_standby().await?;
                        self.radio_mode = RadioMode::Standby;
                        return Err(err);
                    }
                }
            }
        } else {
            Err(RadioError::InvalidRadioMode)
        }
    }

    /// Configure radio for a receive operation
    pub async fn prepare_for_rx(
        &mut self,
        listen_mode: RxMode,
        mdltn_params: &ModulationParams,
        rx_pkt_params: &PacketParams,
    ) -> Result<(), RadioError> {
        trace!("RX mode: {}", listen_mode);
        self.prepare_modem(mdltn_params.frequency_in_hz).await?;

        self.radio_kind.set_modulation_params(mdltn_params).await?;
        self.radio_kind.set_packet_params(rx_pkt_params).await?;
        self.radio_kind.set_channel(mdltn_params.frequency_in_hz).await?;
        self.radio_mode = listen_mode.into();
        self.radio_kind.set_irq_params(Some(self.radio_mode)).await?;
        Ok(())
    }

    /// Reconfigure a radio that is presently receiving to listen on a different frequency,
    /// without going through a full [`LoRa::prepare_for_rx`].
    ///
    /// Only the RF frequency is updated: modulation and packet parameters are kept, and
    /// band-dependent configuration is not re-applied (image calibration, which the driver
    /// performs once per [`LoRa::init`] at the first prepared frequency, and the sx127x
    /// errata workarounds applied at [`LoRa::prepare_for_rx`] time). Intended for hops
    /// between channels in the same band, like LoRaWAN channel hopping; for a band change,
    /// use [`LoRa::prepare_for_rx`].
    pub async fn rx_switch_channel(&mut self, frequency_in_hz: u32) -> Result<(), RadioError> {
        if let RadioMode::Receive(listen_mode) = self.radio_mode {
            self.radio_kind.set_standby().await?;
            self.radio_kind.set_channel(frequency_in_hz).await?;
            self.radio_kind.do_rx(listen_mode).await
        } else {
            Err(RadioError::InvalidRadioMode)
        }
    }

    /// Switch radio to receive mode (prepared via [`LoRa::prepare_for_rx`]).
    /// Call [`LoRa::complete_rx`] to wait and handle result.
    pub async fn start_rx(&mut self) -> Result<(), RadioError> {
        if let RadioMode::Receive(listen_mode) = self.radio_mode {
            self.radio_kind.do_rx(listen_mode).await
        } else {
            Err(RadioError::InvalidRadioMode)
        }
    }

    /// Wait for a previously started receive to complete
    ///
    /// # Warning
    /// This function is not safe to drop or cancel, as it calls `process_irq_event`, which must run to completion to avoid radio lockups.
    /// Do not call this function within a select branch or in any context where it may be prematurely canceled.
    pub async fn complete_rx(
        &mut self,
        packet_params: &PacketParams,
        receiving_buffer: &mut [u8],
    ) -> Result<(u16, PacketStatus), RadioError> {
        if let RadioMode::Receive(_) = self.radio_mode {
            loop {
                match self.radio_kind.process_irq_event(self.radio_mode, true).await {
                    Ok(Some(actual_state)) => match actual_state {
                        IrqState::PreambleReceived | IrqState::HeaderReceived | IrqState::CadDetected => (),
                        IrqState::Done => {
                            let received_len = self.radio_kind.get_rx_payload(packet_params, receiving_buffer).await?;
                            let rx_pkt_status = self.radio_kind.get_rx_packet_status().await?;
                            return Ok((received_len, rx_pkt_status));
                        }
                    },
                    Ok(None) => (),
                    Err(err) => {
                        // if in rx continuous mode, allow the caller to determine whether to keep receiving
                        if self.radio_mode != RadioMode::Receive(RxMode::Continuous) {
                            self.radio_kind.ensure_ready(self.radio_mode).await?;
                            self.radio_kind.set_standby().await?;
                            self.radio_mode = RadioMode::Standby;
                        }
                        return Err(err);
                    }
                }
                self.wait_for_irq().await?;
            }
        } else {
            Err(RadioError::InvalidRadioMode)
        }
    }

    /// Returns the current IRQ state
    pub async fn get_irq_state(&mut self) -> Result<Option<IrqState>, RadioError> {
        self.radio_kind.get_irq_state(self.radio_mode).await
    }

    /// Clears the IRQ status
    pub async fn clear_irq_status(&mut self) -> Result<(), RadioError> {
        self.radio_kind.clear_irq_status().await
    }

    /// Extracts the received payload and packet status after a completed RX IRQ event.
    /// Should be called after receiving `IrqState::Done`.
    pub async fn get_rx_result(
        &mut self,
        packet_params: &PacketParams,
        receiving_buffer: &mut [u8],
    ) -> Result<(u16, PacketStatus), RadioError> {
        if let RadioMode::Receive(_) = self.radio_mode {
            let received_len = self.radio_kind.get_rx_payload(packet_params, receiving_buffer).await?;
            let rx_pkt_status = self.radio_kind.get_rx_packet_status().await?;
            Ok((received_len, rx_pkt_status))
        } else {
            Err(RadioError::InvalidRadioMode)
        }
    }

    /// Start reception and wait for its completion by calling
    /// [`LoRa::start_rx`]  and [`LoRa::complete_rx`] in succession.
    pub async fn rx(
        &mut self,
        packet_params: &PacketParams,
        receiving_buffer: &mut [u8],
    ) -> Result<(u16, PacketStatus), RadioError> {
        self.start_rx().await?;
        self.complete_rx(packet_params, receiving_buffer).await
    }

    /// Start listening to a given frequency and [`Bandwidth`]
    pub async fn listen(&mut self, frequency_in_hz: u32, bandwidth: Bandwidth) -> Result<(), RadioError> {
        self.prepare_modem(frequency_in_hz).await?;

        self.radio_kind.set_channel(frequency_in_hz).await?;
        // We need to set the bandwidth, otherwise sx126x doesn't return
        // reasonable RSSI results. All other params are irrelevant with
        // regard to listening to measure RSSI.
        let modulation_params = self.radio_kind.create_modulation_params(
            SpreadingFactor::_7,
            bandwidth,
            CodingRate::_4_5,
            frequency_in_hz,
        )?;
        self.radio_kind.set_modulation_params(&modulation_params).await?;
        self.radio_mode = RadioMode::Listen;
        self.radio_kind.do_rx(RxMode::Continuous).await?;

        Ok(())
    }

    /// Get the current RSSI
    pub async fn get_rssi(&mut self) -> Result<i16, RadioError> {
        self.radio_kind.get_rssi().await
    }

    /// The raw chip status byte, when the radio kind supports reading it.
    pub async fn get_status(&mut self) -> Result<Option<u8>, RadioError> {
        self.radio_kind.get_status().await
    }

    /// Get the last packet's carrier frequency error in hertz, when supported.
    pub async fn get_frequency_error(&mut self, bandwidth_hz: u32) -> Result<Option<i32>, RadioError> {
        self.radio_kind.get_frequency_error(bandwidth_hz).await
    }

    /// Get the received coding-rate value from the LoRa header, when supported.
    pub async fn get_rx_coding_rate(&mut self) -> Result<Option<u8>, RadioError> {
        self.radio_kind.get_rx_coding_rate().await
    }

    /// Set the multi-SF side detectors (LR2021, at most 3; empty clears),
    /// checked against the main detector's `mdltn_params`. They apply from
    /// the next receive. `Ok(false)`: the chip has none.
    pub async fn set_side_detectors(
        &mut self,
        sides: &[SideDetector],
        mdltn_params: &ModulationParams,
    ) -> Result<bool, RadioError> {
        self.radio_kind.set_side_detectors(sides, mdltn_params).await
    }

    /// The detector that caught the last received frame: 0 the main one,
    /// 1..=3 a side detector.
    pub fn rx_detector(&self) -> u8 {
        self.radio_kind.rx_detector()
    }

    /// Whether the last packet's LoRa header said it has no payload CRC.
    pub fn rx_no_crc(&self) -> bool {
        self.radio_kind.rx_no_crc()
    }

    /// Prepare the radio for a channel activity detection (CAD) operation
    pub async fn prepare_for_cad(&mut self, mdltn_params: &ModulationParams) -> Result<(), RadioError> {
        self.prepare_modem(mdltn_params.frequency_in_hz).await?;

        self.radio_kind.set_modulation_params(mdltn_params).await?;
        self.radio_kind.set_channel(mdltn_params.frequency_in_hz).await?;
        self.radio_mode = RadioMode::ChannelActivityDetection;
        self.radio_kind.set_irq_params(Some(self.radio_mode)).await?;
        Ok(())
    }

    /// Start channel activity detection (CAD) operation and return the result
    ///
    /// # Warning
    /// This function is not safe to drop or cancel, as it calls `process_irq_event`, which must run to completion to avoid radio lockups.
    /// Do not call this function within a select branch or in any context where it may be prematurely canceled.
    pub async fn cad(&mut self, mdltn_params: &ModulationParams) -> Result<bool, RadioError> {
        if self.radio_mode == RadioMode::ChannelActivityDetection {
            self.radio_kind.do_cad(mdltn_params).await?;
            loop {
                self.wait_for_irq().await?;
                match self.radio_kind.process_irq_event(self.radio_mode, true).await {
                    Ok(Some(state @ (IrqState::Done | IrqState::CadDetected))) => {
                        // CAD_ONLY exit returns the chip to STDBY_RC on its own; sync
                        // radio_mode so the next operation starts from a known state.
                        self.radio_kind.set_standby().await?;
                        self.radio_mode = RadioMode::Standby;
                        return Ok(state == IrqState::CadDetected);
                    }
                    // A wake-up without CadDone (a stale interrupt left over from
                    // an earlier operation, for instance) is not a result: keep
                    // waiting for the chip, as tx() and complete_rx() do.
                    Ok(None | Some(IrqState::PreambleReceived | IrqState::HeaderReceived)) => continue,
                    Err(err) => {
                        self.radio_kind.ensure_ready(self.radio_mode).await?;
                        self.radio_kind.set_standby().await?;
                        self.radio_mode = RadioMode::Standby;
                        return Err(err);
                    }
                }
            }
        } else {
            Err(RadioError::InvalidRadioMode)
        }
    }

    /// Run CAD and hand straight into receive when activity is detected.
    ///
    /// Unlike [`LoRa::cad`], this leaves the radio in the receive state after a
    /// positive CAD verdict. The caller must use [`LoRa::complete_rx`] to wait
    /// for the frame (or for the CAD RX timeout). A negative verdict leaves the
    /// radio in standby and returns `Ok(false)`.
    ///
    /// This is the hardware CAD→RX handoff used by the Meshtastic scheduler.
    /// The receive window after detection is bounded by `timeout_ms`.
    pub async fn cad_handoff(
        &mut self,
        listen_mode: RxMode,
        mdltn_params: &ModulationParams,
        rx_pkt_params: &PacketParams,
        timeout_ms: u32,
    ) -> Result<bool, RadioError> {
        self.prepare_for_rx(listen_mode, mdltn_params, rx_pkt_params).await?;
        self.radio_kind.do_cad_goto_rx(mdltn_params, timeout_ms).await?;

        loop {
            self.wait_for_irq().await?;
            match self
                .radio_kind
                .process_irq_event(RadioMode::ChannelActivityDetection, true)
                .await
            {
                Ok(Some(state @ (IrqState::Done | IrqState::CadDetected))) => {
                    if state == IrqState::CadDetected {
                        // The chip entered RX as part of the CAD command. Keep
                        // the receive state so complete_rx() reads the frame.
                        self.radio_mode = listen_mode.into();
                        return Ok(true);
                    }
                    self.radio_kind.set_standby().await?;
                    self.radio_mode = RadioMode::Standby;
                    return Ok(false);
                }
                Ok(None | Some(IrqState::PreambleReceived | IrqState::HeaderReceived)) => continue,
                Err(err) => {
                    self.radio_kind.ensure_ready(self.radio_mode).await?;
                    self.radio_kind.set_standby().await?;
                    self.radio_mode = RadioMode::Standby;
                    return Err(err);
                }
            }
        }
    }

    // -------------------------------------------------------------------
    // Interrupt-driven operation. Each `start_*` and `service_*` call runs
    // to completion (never cancel it: it may be mid-SPI); only
    // `wait_for_irq` waits, and it only watches the IRQ pin, so it is the
    // one future that is safe to race or time out. Each `service_*` reads
    // and clears exactly the IRQs it saw, so the pin drops until the next
    // event.
    // -------------------------------------------------------------------

    /// The mode the driver believes the chip is in.
    pub fn radio_mode(&self) -> RadioMode {
        self.radio_mode
    }

    /// Prepare and start a receive in `listen_mode`; then wait with
    /// [`LoRa::wait_for_irq`] and handle each interrupt with
    /// [`LoRa::service_rx`].
    pub async fn start_receive(
        &mut self,
        listen_mode: RxMode,
        mdltn_params: &ModulationParams,
        rx_pkt_params: &PacketParams,
    ) -> Result<(), RadioError> {
        self.header_seen = false;
        self.prepare_for_rx(listen_mode, mdltn_params, rx_pkt_params).await?;
        self.start_rx().await
    }

    /// After [`LoRa::service_rx`]: a frame is arriving whose LoRa header was
    /// read, so it ends in a frame or an error.
    pub fn header_seen(&self) -> bool {
        self.header_seen
    }

    /// Handle one interrupt of a receive: `Ok(Some(..))` a frame was read,
    /// `Ok(None)` nothing final yet (a preamble or header, or a stray wake),
    /// `Err` the receive ended without a frame (CRC, header error, timeout).
    pub async fn service_rx(
        &mut self,
        packet_params: &PacketParams,
        receiving_buffer: &mut [u8],
    ) -> Result<Option<(u16, PacketStatus)>, RadioError> {
        let RadioMode::Receive(_) = self.radio_mode else {
            return Err(RadioError::InvalidRadioMode);
        };
        let event = self.radio_kind.process_irq_event(self.radio_mode, true).await;
        self.header_seen = match event {
            Ok(Some(IrqState::HeaderReceived)) => true,
            Ok(Some(IrqState::Done)) | Err(_) => false,
            // A late preamble flag says nothing about the frame.
            Ok(_) => self.header_seen,
        };
        match event {
            Ok(Some(IrqState::Done)) => {
                let received_len = self.radio_kind.get_rx_payload(packet_params, receiving_buffer).await?;
                let rx_pkt_status = self.radio_kind.get_rx_packet_status().await?;
                Ok(Some((received_len, rx_pkt_status)))
            }
            Ok(_) => {
                // A frame longer than the chip's buffer is read as it comes.
                self.radio_kind.drain_rx(receiving_buffer).await?;
                Ok(None)
            }
            Err(err) => {
                // A continuous receive keeps listening after a bad frame.
                if self.radio_mode != RadioMode::Receive(RxMode::Continuous) {
                    self.radio_kind.ensure_ready(self.radio_mode).await?;
                    self.radio_kind.set_standby().await?;
                    self.radio_mode = RadioMode::Standby;
                }
                Err(err)
            }
        }
    }

    /// Start a transmit prepared with [`LoRa::prepare_for_tx`]; then wait
    /// with [`LoRa::wait_for_irq`] and handle each interrupt with
    /// [`LoRa::service_tx`].
    pub async fn start_tx(&mut self) -> Result<(), RadioError> {
        if let RadioMode::Transmit = self.radio_mode {
            self.radio_kind.do_tx().await
        } else {
            Err(RadioError::InvalidRadioMode)
        }
    }

    /// After [`LoRa::start_tx`], for a frame longer than the chip's buffer
    /// (an LR2021's FLRC frame over 256 bytes): writes the rest of `buffer`,
    /// the same one given to [`LoRa::prepare_for_tx`], as it goes out.
    pub async fn feed_tx(&mut self, buffer: &[u8]) -> Result<(), RadioError> {
        if self.radio_mode != RadioMode::Transmit {
            return Err(RadioError::InvalidRadioMode);
        }
        if let Err(err) = self.radio_kind.feed_tx(buffer).await {
            self.radio_kind.ensure_ready(self.radio_mode).await?;
            self.radio_kind.set_standby().await?;
            self.radio_mode = RadioMode::Standby;
            return Err(err);
        }
        Ok(())
    }

    /// Handle one interrupt of a transmit: `Ok(true)` sent, `Ok(false)` not
    /// yet (a stray wake).
    pub async fn service_tx(&mut self) -> Result<bool, RadioError> {
        if self.radio_mode != RadioMode::Transmit {
            return Err(RadioError::InvalidRadioMode);
        }
        match self.radio_kind.process_irq_event(self.radio_mode, true).await {
            Ok(Some(
                IrqState::Done | IrqState::PreambleReceived | IrqState::HeaderReceived | IrqState::CadDetected,
            )) => {
                self.radio_mode = RadioMode::Standby;
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(err) => {
                self.radio_kind.ensure_ready(self.radio_mode).await?;
                self.radio_kind.set_standby().await?;
                self.radio_mode = RadioMode::Standby;
                Err(err)
            }
        }
    }

    /// Start CAD that hands straight into a receive of `listen_mode` on
    /// activity; then wait with [`LoRa::wait_for_irq`] and handle each
    /// interrupt with [`LoRa::service_cad`].
    pub async fn start_cad_handoff(
        &mut self,
        listen_mode: RxMode,
        mdltn_params: &ModulationParams,
        rx_pkt_params: &PacketParams,
        timeout_ms: u32,
    ) -> Result<(), RadioError> {
        self.prepare_for_rx(listen_mode, mdltn_params, rx_pkt_params).await?;
        self.radio_kind.do_cad_goto_rx(mdltn_params, timeout_ms).await?;
        self.radio_mode = RadioMode::ChannelActivityDetection;
        Ok(())
    }

    /// Handle one interrupt of a CAD handoff: `Ok(Some(true))` activity,
    /// the chip is now receiving in `listen_mode` (continue with
    /// [`LoRa::service_rx`]); `Ok(Some(false))` the channel is free and the
    /// radio is in standby; `Ok(None)` no verdict yet.
    pub async fn service_cad(&mut self, listen_mode: RxMode) -> Result<Option<bool>, RadioError> {
        if self.radio_mode != RadioMode::ChannelActivityDetection {
            return Err(RadioError::InvalidRadioMode);
        }
        match self
            .radio_kind
            .process_irq_event(RadioMode::ChannelActivityDetection, true)
            .await
        {
            Ok(Some(IrqState::CadDetected)) => {
                self.radio_mode = listen_mode.into();
                Ok(Some(true))
            }
            Ok(Some(IrqState::Done)) => {
                self.radio_kind.set_standby().await?;
                self.radio_mode = RadioMode::Standby;
                Ok(Some(false))
            }
            Ok(_) => Ok(None),
            Err(err) => {
                self.radio_kind.ensure_ready(self.radio_mode).await?;
                self.radio_kind.set_standby().await?;
                self.radio_mode = RadioMode::Standby;
                Err(err)
            }
        }
    }

    /// Place radio in continuous wave mode, generally for regulatory testing
    ///
    /// SemTech app note AN1200.26 “Semtech LoRa FCC 15.247 Guidance” covers usage.
    ///
    /// Presumes that init() is called before this function
    pub async fn continuous_wave(
        &mut self,
        mdltn_params: &ModulationParams,
        output_power: i32,
    ) -> Result<(), RadioError> {
        self.prepare_modem(mdltn_params.frequency_in_hz).await?;

        let tx_pkt_params = self
            .radio_kind
            .create_packet_params(0, false, 16, false, false, mdltn_params)?;
        self.radio_kind.set_packet_params(&tx_pkt_params).await?;
        self.radio_kind.set_modulation_params(mdltn_params).await?;
        self.radio_kind
            .set_tx_power_and_ramp_time(output_power, Some(mdltn_params), true)
            .await?;

        self.radio_kind.ensure_ready(self.radio_mode).await?;
        if self.radio_mode != RadioMode::Standby {
            self.radio_kind.set_standby().await?;
            self.radio_mode = RadioMode::Standby;
        }
        self.radio_kind.set_channel(mdltn_params.frequency_in_hz).await?;
        self.radio_mode = RadioMode::Transmit;
        self.radio_kind.set_irq_params(Some(self.radio_mode)).await?;
        self.radio_kind.set_tx_continuous_wave_mode().await
    }

    async fn prepare_modem(&mut self, frequency_in_hz: u32) -> Result<(), RadioError> {
        self.radio_kind.ensure_ready(self.radio_mode).await?;
        if self.radio_mode != RadioMode::Standby {
            self.radio_kind.set_standby().await?;
            self.radio_mode = RadioMode::Standby;
        }

        if self.cold_start {
            self.do_cold_start().await?;
        }

        if self.calibrate_image {
            self.radio_kind.calibrate_image(frequency_in_hz).await?;
            self.calibrate_image = false;
        }

        Ok(())
    }
}
