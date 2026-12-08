# ADR 0002: Allocation-free core

- Status: accepted (amended 2026-11-27 and 2026-11-28, see below)
- Date: 2026-11-14

## Context

The nRF52840 target has 256 KB of RAM. The C++ firmware already uses a large
part of it for the node table, packet history, BLE and radio buffers. A Rust
port that leans on `alloc` would fragment and fail under load.

## Decision

Core crates (`oximesh-proto`, `oximesh-crypto`, `oximesh-time`, `oximesh-store`, `oximesh-radio`,
`oximesh-mesh`, `oximesh-phone`) are `no_std` and allocation-free. Fixed-size buffers,
bounded codecs and explicit limits are used instead.

`alloc` is permitted only in:

- host-only tools (`xtask`, `oximesh-sim`);
- ESP32-only subsystems whose memory budget is documented and measured;
- test harnesses.

## Consequences

- Protobuf decoding needs bounded generated code, not a dynamic DOM.
- Collections are fixed-capacity or pool-backed.
- Every board PR records static RAM and the largest stack user.
- Some code is more explicit than an iterator-heavy version would be. That is
  an accepted trade for predictable memory.

## Amendment (2026-11-27)

The decision above is kept as history. Practice has moved on in two places:

- `oximesh-node` uses `alloc`. The node database is a `Box<NodeDatabase>`
  (`oximesh-node/src/defaults.rs`, `state.rs`), allocated once at boot so the
  large table does not sit on a task stack or in a static. Since 614d36b it
  is built directly on the heap (`alloc_zeroed`), because `Box::new` built
  the 31 KiB value on the stack first.
- The nRF52 firmware now has a global heap: 64 KiB through
  `linked_list_allocator` (`oximesh-fw-nrf52/src/lib.rs`, `HEAP_SIZE`). nRF
  storage code also uses `alloc::format!` and `alloc::vec!` for paths and flash
  buffers (`oximesh-fw-nrf52/src/storage.rs`). The ESP32-S3 firmware uses
  `esp-alloc` for storage, WiFi and BLE.

What still holds: the hot-path crates listed in the Decision, plus the newer
`oximesh-persona`, `oximesh-hybrid`, `oximesh-nexus` and `oximesh-module`, do
not use `alloc`. Radio RX/TX, packet handling and persona dispatch stay on
fixed-capacity buffers. New `alloc` use outside the firmware crates and
`oximesh-node` should still be argued in a PR.

## Amendment (2026-11-28)

- Jenny's rule: "as much heapless as possible if it makes sense". Fixed
  buffers and streaming come first: Nexus replies are built one page at a
  time (`Response::pages`), mesh reply packets one at a time, and the mesh
  reply slot is a single static that a newer reply overwrites, as in C++.
- Heap use that remains is rare and transient: the A/B OTA receiver holds a
  4 KiB flash-sector buffer only during an upload. MQTT uses fixed static
  buffers (an 8-message publish queue and 1 KiB socket buffers), not the heap.
- The heap cannot shrink on the ESP32-S3: with Wi-Fi connected it peaks at
  121 of 136 KiB. The tight resource is the Heltec V3's main stack, which is
  whatever `.data`/`.bss` leave. Its budget and how to measure it are in
  `docs/hardware-bringup.md` ("RAM and stack budget").
