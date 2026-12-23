# nRF52 crash capture

A diagnostic feature for finding out why an nRF52 node stops, without a debug
probe. It was written to track down the Wio Tracker L1 freeze that follows
BLE start-up.

**Status: built and working** (committed in 26fa1e9). It has produced real
records on the Wio: the S140 `Softdevice memory access violation` panic in
[`nrf52-s140-bringup.md`](nrf52-s140-bringup.md), and the watchdog hang
records in `MPSL_IRQ_CLOCK_Handler` that ruled out the nrf-sdc path (see "Why
not nrf-sdc" there). Everything is behind the `crash-capture` feature, so
builds without it are unaffected apart from two trivial refactors in
`firmware.rs`.

## What it does

With `crash-capture` enabled:

- **A panic** (including MPSL and controller assertions) records its message
  and location, then resets.
- **A HardFault** records the faulting program counter and link register,
  then resets.
- **A hang** is caught by a watchdog. It is started at boot with an 8 s
  period and is fed once a second from an executor task. When the feed stops,
  the watchdog raises an interrupt about 60 microseconds before it resets the
  chip, and that interrupt records the program counter and link register of
  whatever was running.
- **The next boot** reads the record, clears it, and reports it together with
  the reset reason. `RESETREAS` is cleared after reading, so the reason is
  for this boot only.
- **Safe mode.** After three abnormal resets in a row, the next boot skips
  the radio (`FAULTS`: "safe mode after repeated crashes"), while BLE, USB
  and the phone API come up, so a node that dies on every boot stays up
  long enough to report and be updated. The count is cleared after 60 s of
  uptime.

The record lives in RAM that the startup code does not initialise. It
survives a soft or watchdog reset but not a power cycle.

## Building

```sh
scripts/build-nrf-ble.sh --board seeed-wio-tracker-l1 --release \
  --features ble-s140,crash-capture,boot-delay,module-position-gps,module-external-notification
```

BLE on nRF is `ble-s140` (the nrf-sdc/MPSL stack, which did not work with
the stock S140 bootloader, has been removed).

`boot-delay` is what makes the report readable with a plain serial capture:
it sends the boot trace as text over USB and waits five seconds first so the
host can attach. Without `boot-delay` the report goes to the defmt log and,
once a client has connected, to the phone log.

Do not add `panic-led` for this test: with it the node blinks forever instead
of resetting, so the next boot never reports. Use `panic-led` on its own when
only an LED answer is wanted; it now drives both candidate LED pins.

## Reading the result

Capture the serial port across the freeze and the reboot that follows. The
first lines after the reboot are one of:

| Line | Meaning |
|------|---------|
| `boot: reset=software after panic:` followed by the message | A Rust panic. The message names the file and line, or the MPSL or controller assertion |
| `boot: reset=software HardFault pc=0x... lr=0x...` | A CPU fault at that address |
| `boot: reset=software S140 memory pc=0x... lr=0x...` | Our code at `pc` touched memory or a peripheral of the SoftDevice, often a runaway pointer. `lr` is not the link register here: 0 is RAM or flash, else the peripheral bits (PREGION) |
| `boot: reset=software S140 assert pc=0x... lr=0x...` | An assertion inside the SoftDevice failed at `pc`; most often interrupts were off too long |
| `boot: reset=watchdog hang pc=0x... lr=0x...` | The executor stopped running; this is where the CPU was |
| `boot: reset=watchdog, no hang record` | The watchdog fired but its interrupt could not run: the CPU was stuck inside a critical section, with interrupts off, or in another priority-0 interrupt handler |
| `boot: reset=power-on` or `pin`, nothing else | No crash was recorded |
| `boot: safe mode, BLE skipped after repeated crashes` | Third abnormal reset in a row; this boot runs without BLE |

Turn an address into a function and line with the ELF from the same build:

```sh
arm-none-eabi-addr2line -f -i -e out/seeed-wio-tracker-l1/release/firmware.elf 0x000312ab
```

Decode both `pc` and `lr`; `lr` is usually the caller.

What a hang address tells you:

- **Inside `blocking_fill_bytes` or the I2C `blocking_wait`:** a busy-wait on
  a peripheral that never finished.
- **In the executor's idle code (a `wfe` instruction):** nothing is running
  because every task is waiting for a wake-up that never arrives, or
  interrupts were left disabled.
- **In an interrupt handler:** that interrupt is firing continuously.
- **Somewhere implausible, or a HardFault at a strange address:** suspect a
  stack overflow. The lowest 256 bytes of the stack are read-only through
  the MPU (`arm_stack_guard` in `lib.rs`), so an overflow normally faults
  right where it happens, in a deep call chain, or resets as `LOCKUP`. Only
  a single frame bigger than the guard can jump over it and corrupt the
  statics. Check the headroom with `cargo xtask stack`. (`flip-link` does
  not fit here: below the stack it would put the SoftDevice's RAM, not
  unmapped memory.)

## Caveats

- **`LOCKUP` and no record**: a fault inside the fault handling, such as a
  stack that is used up. In images from `a9c6c26` (2026-11-29) up to
  2026-12-23 it was also every fault the SoftDevice reports: it calls our
  handler from inside a HardFault, and that handler was a `panic!`, which is
  a trap in these builds. How to find the place without a record:
  [nrf52-outliner-bug.md](nrf52-outliner-bug.md).
- **The watchdog cannot be stopped** and survives a soft reset. It keeps
  counting during sleep, and during an admin-triggered reboot into the
  bootloader. Whether the bootloader feeds it in DFU mode was not checked,
  so treat this as a diagnostic build until that is confirmed.
- **The bootloader may overwrite the record.** Nothing guarantees it leaves
  that RAM alone. If a deliberate `panic!()` produces a reset with no record,
  that is what happened and the record needs a different home. On the Wio
  with the stock bootloader, records have survived soft and watchdog resets.
- **A hang with interrupts masked leaves no address**, only the "no hang
  record" line. That is still information: it narrows the search to critical
  sections and priority-0 handlers.
- **`RESETREAS` is only cleared with this feature on.** Builds without it
  still report a stale reason, which also affects `ble-failsafe`.
- Reading RAM that Rust never initialised is the usual way to do this on
  Cortex-M but is not strictly covered by the language's rules; the module
  documentation in `crash.rs` says how to make it rigorous.

## First runs (done)

The first runs planned here are done: the mechanism reported panics and
watchdog hangs across a reset on the Wio, and the BLE freeze it was written
for was traced to the nrf-sdc/MPSL path. To re-check the mechanism on a new
board, add a deliberate `panic!("crash-capture self test")` ten seconds after
boot in a build with `crash-capture,boot-delay` and confirm the next boot
prints the message. Capture with `scripts/capture-nrf-serial.sh`.
