# ADR 0003: One radio owner and explicit leases

- Status: accepted; lease mechanism superseded (amendment 2026-11-27)
- Date: 2026-11-14

## Context

Nexus can run several personas on one radio: Meshtastic, JenCore, RNode and
LoRaWAN. Historically each persona could reconfigure the radio directly. That
produced races, especially around multi-SF side detectors, syncword changes and
TX/RX arming.

## Decision

A single radio task owns the peripheral. Other tasks request a `RadioLease`
from an arbiter. A lease carries the configuration allowed for that persona
and is dropped when the work is done. The arbiter is responsible for:

- restoring the previous configuration after a lease;
- re-arming RX;
- serialising TX;
- keeping syncword/side-detector state consistent.

Radio drivers expose a small, explicit API. They do not know about Meshtastic,
MeshCore or Reticulum.

## Consequences

- Personas cannot silently change the radio.
- Multi-persona switching is explicit and testable.
- A small amount of plumbing is needed before the first persona works, but the
  first multi-persona bug is prevented by construction.
- The arbiter is the place to add duty-cycle and airtime accounting later.

## Amendment (2026-11-27)

The single-owner half of this decision holds; the lease half was never built.

- One radio loop, `oximesh-node::radio_task::run`, owns the peripheral. Other
  tasks send a `RadioCommand` (`SendPacket`, `SendNodeInfo`, `SendBroadcast`,
  `ReloadLink`, `SendDeferredReplies`, `MqttDownlink`) on the
  `RADIO_COMMANDS` channel (`oximesh-node/src/state.rs`). The radio loop also
  owns the TX queue, so relay cancelling and the ROUTER_LATE late window are
  plain queue operations there (2026-11-28).
- There is no `RadioLease` type and no arbiter anywhere in the code.
- Multi-protocol behaviour went through a persona action queue instead
  (9382c26, "add persona seam", 2026-11-18; 3bc60a4, RNode host link in the
  WiFi task). `oximesh-persona` defines `Persona` and `PersonaSet`; a persona
  consumes a classified frame and returns `PersonaAction::Transmit(TxFrame)`,
  `HostData` or `Log` in a bounded `ActionQueue`. The radio loop applies the
  actions and queues TX frames itself, so personas still cannot change the
  radio directly.
- Restoring configuration, syncword/side-detector consistency and airtime
  accounting are therefore radio-loop concerns, not arbiter concerns. If
  per-persona radio reconfiguration (TIER) is added later, it belongs there
  or in a new ADR.

## Amendment (2026-11-30): interrupt driven, never cancelled

The T1000-E radio died for good after `radio: CAD stuck` / `reset sleep
timed out`. Reading the code: the loop raced `radio.receive()` against the
command channel and the timer, so every tick dropped a receive wherever it
was, mid-SPI included. `ExclusiveDevice` (embedded-hal-bus 0.3) then left CS
low and embassy-nrf's SPIM left its DMA running into the dropped future; an
LR11xx with NSS held low keeps BUSY high, and lora-phy waits on BUSY before
every command, forever. C++ never cancels a radio operation.

- `Radio` is interrupt driven: `start_receive` arms a continuous receive,
  `wait_irq` waits on the IRQ line only, and `service_receive` handles one
  interrupt. Only `wait_irq` may be raced; everything else runs to completion
  and bounds its own waits (`RadioError::Stuck`).
- The receiver stays armed across loop turns (it used to be re-armed, deaf,
  on every tick), and a preamble/header holds the TX path as C++
  `isActivelyReceiving`.
- BUSY waits give up after 50 ms (1 s during init), as RadioLib with Nexus's
  `MESHTASTIC_RADIOLIB_SPI_TIMEOUT_MS` (`BoundedBusy`).
- A chip that stops answering gets C++ `maybeRecoverChipStateLoss`: hardware
  reset and full re-init at most every 30 s, reboot in 7 s after 5 re-inits
  that never got RX armed again; reported in `/nexus FAULTS` as Radio.
- LR1110 CAD as RadioLib `startChannelScan`: a CAD-only IRQ mask (plus the
  frame's end after a CAD_RX exit) and all IRQs cleared first; RX clears them
  too. SX126x clears before RX and CAD, and clears only the IRQs it read.
- The nRF radio SPI device (`radio_spi.rs`) does each transaction with
  blocking transfers, no `.await` between CS low and CS high, so even a
  dropped future can never cut a command in half (about 1 us a byte at
  8 MHz). A `radio: health` line every 60 s logs traffic, stuck events,
  re-inits and BUSY timeouts.
