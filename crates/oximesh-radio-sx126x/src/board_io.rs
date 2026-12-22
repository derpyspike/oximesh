// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Board-level radio interface helpers.
//!
//! `lora-phy` already provides [`GenericSx126xInterfaceVariant`] for the common
//! reset / BUSY / DIO1 / RF-switch case. This module adds the extra front-end
//! control that the Heltec V4 needs on top of it.
//!
//! [`GenericSx126xInterfaceVariant`]: lora_phy::iv::GenericSx126xInterfaceVariant

use core::sync::atomic::{AtomicU32, Ordering};

use embassy_futures::select::{select, Either};
use embedded_hal::digital::OutputPin;
use lora_phy::mod_params::RadioError;
use lora_phy::mod_traits::InterfaceVariant;
use lora_phy::DelayNs;

/// The RF front end on a Heltec V4, told apart at boot as C++
/// `LoRaFEMInterface::init` does: with the front-end supply on, the shared
/// CSD line (GPIO2) reads high on a KCT8103L (V4.3) and low on a GC1109.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrontendKind {
    /// GC1109: CPS (GPIO46) selects full PA (high) or bypass for TX.
    Gc1109,
    /// KCT8103L: CTX (GPIO5) selects TX/RX bypass (high) or the RX LNA (low).
    Kct8103l,
}

impl FrontendKind {
    /// C++ `LoRaFEMInterface::powerConversion` gain curves: the dB the PA
    /// adds at each SX1262 output level, from 0 dBm up. The board hands the
    /// detected one to the node's TX power conversion.
    pub fn tx_gain(self) -> &'static [u8] {
        match self {
            FrontendKind::Gc1109 => &[
                11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 10, 10, 9, 9, 8, 7,
            ],
            FrontendKind::Kct8103l => &[
                13, 13, 13, 13, 13, 13, 13, 13, 13, 13, 13, 13, 13, 13, 12, 12, 11, 11, 10, 9, 8, 7,
            ],
        }
    }
}

/// Wraps another `InterfaceVariant` and drives the Heltec V4 front end
/// (GC1109 or KCT8103L), as C++ `LoRaFEMInterface`:
///
/// - `pa_power` (GPIO7) powers the front end's LDO;
/// - `csd` (GPIO2) enables the chip;
/// - `mode` is the chip's own MCU-driven line: GC1109 CPS (GPIO46, high =
///   full PA on TX, low on RX) or KCT8103L CTX (GPIO5, high = TX/bypass,
///   low = RX through the LNA).
///
/// The TX/RX path itself follows SX1262 DIO2. `lora-phy` calls
/// `disable_rf_switch` on every standby, so that leaves the front end
/// powered; call [`HeltecV4Frontend::power_off`] before deep sleep.
pub struct HeltecV4Frontend<I, POWER, CSD, MODE> {
    inner: I,
    kind: FrontendKind,
    pa_power: POWER,
    csd: CSD,
    mode: MODE,
}

impl<I, POWER, CSD, MODE> HeltecV4Frontend<I, POWER, CSD, MODE>
where
    POWER: OutputPin,
    CSD: OutputPin,
    MODE: OutputPin,
{
    /// Creates the wrapper for the front end `kind` (detected by the board).
    pub fn new(inner: I, kind: FrontendKind, pa_power: POWER, csd: CSD, mode: MODE) -> Self {
        Self {
            inner,
            kind,
            pa_power,
            csd,
            mode,
        }
    }

    /// The detected front end.
    pub fn kind(&self) -> FrontendKind {
        self.kind
    }

    fn set(&mut self, tx: bool) -> Result<(), RadioError> {
        let error = || {
            if tx {
                RadioError::RfSwitchTx
            } else {
                RadioError::RfSwitchRx
            }
        };
        self.pa_power.set_high().map_err(|_| error())?;
        self.csd.set_high().map_err(|_| error())?;
        // GC1109 CPS high = full PA; KCT8103L CTX high = TX path. Both low
        // for RX; on the KCT8103L, high in RX bypasses the LNA
        // (`lora.fem_lna_mode` DISABLED).
        let bypass = self.kind == FrontendKind::Kct8103l
            && oximesh_radio::FEM_LNA_BYPASS.load(Ordering::Relaxed);
        if tx || bypass {
            self.mode.set_high().map_err(|_| error())
        } else {
            self.mode.set_low().map_err(|_| error())
        }
    }

    /// Removes front-end power. Call this before board-level deep sleep.
    pub fn power_off(&mut self) -> Result<(), RadioError> {
        self.mode.set_low().map_err(|_| RadioError::RfSwitchRx)?;
        self.csd.set_low().map_err(|_| RadioError::RfSwitchRx)?;
        self.pa_power.set_low().map_err(|_| RadioError::RfSwitchRx)
    }
}

impl<I, POWER, CSD, MODE> InterfaceVariant for HeltecV4Frontend<I, POWER, CSD, MODE>
where
    I: InterfaceVariant,
    POWER: OutputPin,
    CSD: OutputPin,
    MODE: OutputPin,
{
    async fn reset(&mut self, delay: &mut impl DelayNs) -> Result<(), RadioError> {
        self.inner.reset(delay).await?;
        self.set(false)
    }

    async fn wait_on_busy(&mut self) -> Result<(), RadioError> {
        self.inner.wait_on_busy().await
    }

    async fn await_irq(&mut self) -> Result<(), RadioError> {
        self.inner.await_irq().await
    }

    async fn enable_rf_switch_rx(&mut self) -> Result<(), RadioError> {
        self.set(false)?;
        self.inner.enable_rf_switch_rx().await
    }

    async fn enable_rf_switch_tx(&mut self) -> Result<(), RadioError> {
        self.set(true)?;
        self.inner.enable_rf_switch_tx().await
    }

    async fn disable_rf_switch(&mut self) -> Result<(), RadioError> {
        // Keep the front end powered: lora-phy calls this on every standby,
        // and the front end needs its supply stable across TX/RX setup.
        self.inner.disable_rf_switch().await
    }
}

/// BUSY wait during normal operation (C++ `MESHTASTIC_RADIOLIB_SPI_TIMEOUT_MS`).
pub const BUSY_TIMEOUT_RUN_MS: u32 = 50;
/// BUSY wait while the chip resets and calibrates (RadioLib's default
/// `spiConfig.timeout`, which C++ keeps through `begin()`).
pub const BUSY_TIMEOUT_INIT_MS: u32 = 1_000;

static BUSY_TIMEOUT_MS: AtomicU32 = AtomicU32::new(BUSY_TIMEOUT_INIT_MS);

/// Sets how long [`BoundedBusy`] waits for BUSY to drop.
pub fn set_busy_timeout_ms(ms: u32) {
    BUSY_TIMEOUT_MS.store(ms, Ordering::Relaxed);
}

/// Wraps an `InterfaceVariant` so a BUSY wait gives up after
/// [`set_busy_timeout_ms`] (`RadioError::Busy`) instead of waiting forever
/// on a chip that holds BUSY: RadioLib bounds every command the same way
/// (C++ then re-inits the chip). The pin wait it abandons is cancel-safe.
pub struct BoundedBusy<I, D> {
    inner: I,
    delay: D,
}

impl<I, D> BoundedBusy<I, D> {
    /// Bounds `inner`'s BUSY waits with timers from `delay`.
    pub fn new(inner: I, delay: D) -> Self {
        Self { inner, delay }
    }
}

impl<I, D> InterfaceVariant for BoundedBusy<I, D>
where
    I: InterfaceVariant,
    D: DelayNs,
{
    async fn reset(&mut self, delay: &mut impl DelayNs) -> Result<(), RadioError> {
        self.inner.reset(delay).await
    }

    async fn wait_on_busy(&mut self) -> Result<(), RadioError> {
        let limit = BUSY_TIMEOUT_MS.load(Ordering::Relaxed);
        match select(self.inner.wait_on_busy(), self.delay.delay_ms(limit)).await {
            Either::First(result) => result,
            Either::Second(()) => {
                oximesh_radio::health::note_busy_timeout();
                Err(RadioError::Busy)
            }
        }
    }

    async fn await_irq(&mut self) -> Result<(), RadioError> {
        self.inner.await_irq().await
    }

    async fn enable_rf_switch_rx(&mut self) -> Result<(), RadioError> {
        self.inner.enable_rf_switch_rx().await
    }

    async fn enable_rf_switch_tx(&mut self) -> Result<(), RadioError> {
        self.inner.enable_rf_switch_tx().await
    }

    async fn disable_rf_switch(&mut self) -> Result<(), RadioError> {
        self.inner.disable_rf_switch().await
    }

    async fn delay_ms(&mut self, ms: u32) {
        self.delay.delay_ms(ms).await;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::convert::Infallible;
    use std::rc::Rc;

    use embedded_hal::digital::{ErrorType, OutputPin};
    use futures::executor::block_on;
    use lora_phy::mod_params::RadioError;
    use lora_phy::mod_traits::InterfaceVariant;
    use lora_phy::DelayNs;

    use super::{FrontendKind, HeltecV4Frontend};

    struct MockOutput(Rc<Cell<bool>>);

    impl ErrorType for MockOutput {
        type Error = Infallible;
    }

    impl OutputPin for MockOutput {
        fn set_low(&mut self) -> Result<(), Self::Error> {
            self.0.set(false);
            Ok(())
        }

        fn set_high(&mut self) -> Result<(), Self::Error> {
            self.0.set(true);
            Ok(())
        }
    }

    struct NoDelay;

    impl DelayNs for NoDelay {
        async fn delay_ns(&mut self, _ns: u32) {}
    }

    struct Inner;

    impl InterfaceVariant for Inner {
        async fn reset(&mut self, _delay: &mut impl DelayNs) -> Result<(), RadioError> {
            Ok(())
        }
        async fn wait_on_busy(&mut self) -> Result<(), RadioError> {
            Ok(())
        }
        async fn await_irq(&mut self) -> Result<(), RadioError> {
            Ok(())
        }
        async fn enable_rf_switch_rx(&mut self) -> Result<(), RadioError> {
            Ok(())
        }
        async fn enable_rf_switch_tx(&mut self) -> Result<(), RadioError> {
            Ok(())
        }
        async fn disable_rf_switch(&mut self) -> Result<(), RadioError> {
            Ok(())
        }
    }

    /// An inner variant whose BUSY never drops, or always has.
    struct Busy(bool);

    impl InterfaceVariant for Busy {
        async fn reset(&mut self, _delay: &mut impl DelayNs) -> Result<(), RadioError> {
            Ok(())
        }
        async fn wait_on_busy(&mut self) -> Result<(), RadioError> {
            if self.0 {
                core::future::pending().await
            } else {
                Ok(())
            }
        }
        async fn await_irq(&mut self) -> Result<(), RadioError> {
            Ok(())
        }
        async fn enable_rf_switch_rx(&mut self) -> Result<(), RadioError> {
            Ok(())
        }
        async fn enable_rf_switch_tx(&mut self) -> Result<(), RadioError> {
            Ok(())
        }
        async fn disable_rf_switch(&mut self) -> Result<(), RadioError> {
            Ok(())
        }
    }

    #[test]
    fn a_held_busy_gives_up_and_is_counted() {
        use super::BoundedBusy;
        let before = oximesh_radio::health::busy_timeouts();
        let mut held = BoundedBusy::new(Busy(true), NoDelay);
        assert_eq!(block_on(held.wait_on_busy()), Err(RadioError::Busy));
        assert_eq!(oximesh_radio::health::busy_timeouts(), before + 1);
        let mut free = BoundedBusy::new(Busy(false), NoDelay);
        assert_eq!(block_on(free.wait_on_busy()), Ok(()));
    }

    #[test]
    fn tx_and_rx_drive_the_front_end_like_cpp() {
        let (power, csd, mode) = (
            Rc::new(Cell::new(false)),
            Rc::new(Cell::new(false)),
            Rc::new(Cell::new(false)),
        );
        let mut frontend = HeltecV4Frontend::new(
            Inner,
            FrontendKind::Gc1109,
            MockOutput(power.clone()),
            MockOutput(csd.clone()),
            MockOutput(mode.clone()),
        );
        block_on(frontend.reset(&mut NoDelay)).unwrap();
        // RX: powered, enabled, CPS low.
        assert_eq!((power.get(), csd.get(), mode.get()), (true, true, false));
        block_on(frontend.enable_rf_switch_tx()).unwrap();
        // TX: CPS high = full PA.
        assert_eq!((power.get(), csd.get(), mode.get()), (true, true, true));
        block_on(frontend.enable_rf_switch_rx()).unwrap();
        assert!(!mode.get());
        block_on(frontend.disable_rf_switch()).unwrap();
        assert!(power.get(), "standby keeps the front end powered");
        frontend.power_off().unwrap();
        assert_eq!((power.get(), csd.get(), mode.get()), (false, false, false));
    }
}
