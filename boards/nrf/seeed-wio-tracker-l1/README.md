# Seeed Wio Tracker L1

nRF52840 · SX1262 (TCXO 1.8 V) · SH1106 128×64 OLED · L76K GPS · QSPI
flash · D-pad · BLE (S140 v7 SoftDevice).

- **Pins from:** Nexus `variants/nrf52840/seeed_wio_tracker_L1/variant.h`
  and `variant.cpp`.
- **Status:** built by default and tested on hardware by Jenny (UF2).
- **Build:** `./build-oximesh.sh jenny --targets seeed-wio-tracker-l1`.
- **Flash:** UF2 only, onto the Seeed bootloader (UF2 0.9.2, "TRACKER L1",
  S140 7.3.0). No zip DFU: Jenny does not want a bricking risk.

## Quirks learned the hard way

- **Interrupt priorities:** every peripheral IRQ must sit at P2 or lower
  (QSPI, TEMP, GPIOTE, RTC1, SAADC, SPIM3, TWISPI0, UARTE0, USBD). One at P0
  makes `sd_softdevice_enable` fail and the board boot-loops.
- **Flash budget:** the app region is 0x27000..0xEA000 (798,720 B), as in
  C++: the Seeed bootloader silently rejects an image with blocks past
  0xEA000 (one ending at 0xEA300 stayed on the drive, 2026-11-30). Release
  builds use build-std with `panic=immediate-abort`; check the image size
  after every feature. Normal nRF images carry no log lines (they only
  reached defmt/RTT; 28 KB); TRACE images (`boot-delay`) do, and the Wio's
  is 2 KB too big with every module: build it without
  `module-external-notification`.
- **RAM:** 64 KB heap and about 69 KB of stack; stream big files record by
  record, never whole-file `Vec`s.
- **BLE events** need the 256-byte buffer (`evt-max-size-256`): at 128 a
  large write (SetOwner) panicked with `NRF_ERROR_DATA_SIZE`.
- **Die temperature** comes from `sd_temp_get` while the SoftDevice runs.
- **Crash reports:** with `crash-capture`, the boot after a crash logs
  `boot: reset=... pc=... lr=...`, readable in the app's debug log. Keep the
  ELF of every image sent.
