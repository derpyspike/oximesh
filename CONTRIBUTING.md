# Contributing to OxiMesh

The project is a long rewrite, so the code has to stay easy to return to after
weeks away. These rules are part of the design.

## Readability first

- Prefer a **small, obvious module** over a clever abstraction.
- Name things after the protocol or hardware concept they represent. Avoid
  generic names such as `Manager`, `Handler` or `Data`.
- Keep functions short enough that the reader does not need to scroll to see
  the whole decision.
- Do not hide control flow in macros. A macro is acceptable for logging,
  register definitions or generated protocol code — not for business logic.
- Prefer explicit types at module boundaries. `u32` with a newtype is better
  than `u32` plus a comment.

## Nexus command modules

- Commands live in `crates/oximesh-nexus/src/commands/<domain>.rs`; one domain
  per file, with submodules such as `radio/tier.rs` when a domain grows.
- Register a command by adding a `CommandSpec` to `commands::COMMANDS`. Do not
  add another arm to a central `match` or `if/else` chain.
- Keep the `run` function small and use `Args` for parsing. Shared formatting
  belongs in `commands/format.rs`, not copied into handlers.
- Help and tests come from the table: every command needs names, usage, summary,
  category, scope and a help/coverage test.
- Response headers use the `OM` prefix. `JT` is the C++ oracle's prefix and may
  appear only in compatibility comments.
- Document the C++ command or documentation section a handler mirrors.

## Comments

Comments are expected in this project, unlike the upstream C++ firmware.

- Explain **why** a decision exists, what invariant it protects, or what
  hardware quirk it works around.
- Do not restate what the next line does.
- Document public items with `///`; the workspace treats missing docs as a
  warning.
- Mark compatibility-sensitive behaviour with the C++ source it mirrors, for
  example: `// Mirrors NodeDB::saveDeviceStateToDisk() in Nexus v2.8.202.`
- When a constant comes from the wire or from a datasheet, cite the source.

## Module boundaries

Dependency direction is one-way, from hardware to behaviour. This is derived
from each crate's `[dependencies]` (2026-11-28); a crate only depends on crates
below it:

```text
oximesh-fw-esp32s3 / oximesh-fw-nrf52
        |
oximesh-node            (hub: runtime state, admin, phone service, radio task,
        |                routing glue, MQTT rules)
oximesh-nexus, oximesh-persona, oximesh-module
        |
oximesh-mesh, oximesh-phone, oximesh-hybrid, oximesh-store, oximesh-firewall
        |
oximesh-proto, oximesh-crypto, oximesh-time, oximesh-radio,
oximesh-policy, oximesh-meshcore, oximesh-rnode
```

- Only the firmware crates use the hardware-side crates:
  `oximesh-radio-sx126x`, `oximesh-ui` / `oximesh-ui-ssd1306` and
  `oximesh-mqtt` (the MQTT client packets, ESP32 Wi-Fi only). They also use
  lower crates directly (for example `oximesh-mesh` and `oximesh-proto`).
- `oximesh-sim` is a host tool on top of `oximesh-crypto`, `oximesh-phone`
  and `oximesh-time`.
- `oximesh-i2c` has no internal dependencies and no users yet.

- A core crate must never depend on a firmware crate or a HAL.
- `oximesh-mesh` may depend on `oximesh-proto`, `oximesh-crypto` and `oximesh-time`, but not on
  ESP-IDF, embassy-nrf, or a display driver.
- Board-specific pin numbers belong in the board manifest
  (`boards/<family>/<board>/board.toml`) or the firmware crate, not in the
  mesh layer.

## Memory and concurrency

- Core crates are `no_std`. The hot-path crates (`oximesh-proto`,
  `oximesh-crypto`, `oximesh-time`, `oximesh-store`, `oximesh-radio`,
  `oximesh-mesh`, `oximesh-phone`) stay allocation-free. Use fixed-size
  buffers, `heapless` collections and explicit limits.
- Prefer heapless wherever it makes sense: fixed buffers, `heapless`
  collections and streaming (build one reply page or one packet at a time
  instead of all of them). Like C++, a single static slot that a newer value
  overwrites is fine (the Nexus mesh reply slot).
- `alloc` is allowed in the host simulator, `xtask`, the firmware crates and
  `oximesh-node`. Both MCUs have a global heap: the nRF52 firmware reserves
  64 KiB, ESP32-S3 uses `esp-alloc`. The 31 KiB `NodeDatabase` is built
  directly on the heap (`Box::new` would build it on the stack first). Keep
  heap use to large, rare data and say why in a comment.
- RAM is tight. On the Heltec V3 the main stack is whatever `.data`/`.bss`
  leave; every static shrinks it. Before adding a big static or a big local,
  check the budget in `docs/hardware-bringup.md` ("RAM and stack budget") and
  `/nexus RAM`. Keep large rarely-used locals out of hot functions
  (`#[inline(never)]` helpers).
- Never call `embassy_time::now()` directly in protocol code. Pass `Millis`
  values in, so host tests can drive time deterministically.
- One owner per radio. The radio task in `oximesh-node` owns it; personas
  return `PersonaAction`s and other tasks send a `RadioCommand` (MQTT downlinks
  too). Nothing reconfigures the radio behind the radio task's back.

## C++ behaviour as plain functions

- Port C++ *behaviour*, not its class structure. Write the decision (who
  relays, when to cancel, which MQTT packet goes up, which reply a request
  gets) as a plain function in a library crate, with unit tests taken from
  the C++ source (`oximesh_mesh::relay`, `oximesh_node::mqtt`). The firmware
  and the radio task only gather the inputs and move bytes.
- Cite the C++ file and function a rule mirrors. Where C++ has a bug, decide
  explicitly whether to copy it and write the decision down (for example
  BASETEXTS, which C++ evaluates on a still encrypted packet).

## Tests

- Put unit tests next to the code they cover.
- Every wire-format or compatibility change should be checked against bytes
  from the C++ oracle, not just a round-trip test against our own encoder. So
  far most vectors live inline in the unit tests that use them; larger ones
  go under `tests/vectors/` (see its README). Say in the test where the bytes
  came from. Real C++ dumps hold keys and stay outside the repository.
- Prefer table-driven tests for protocol fields and explicit boundary tests
  for time, length and counter wraparound.
- Run the full host suite before proposing a change:

  ```sh
  ./scripts/check.sh   # fmt check, check, test, clippy
  ```

- The tree is rustfmt-clean on stable (toolchain 1.95.0). The nightly-only
  options in the vendored `rustfmt.toml` files under `vendor/` only print
  warnings. Format with `cargo fmt --all`, or `rustfmt --edition 2021 <file>`
  for single files (the workspace edition is 2021, not 2024).

## Generated code

- `crates/oximesh-proto/src/generated/meshtastic.rs` is generated. Do not edit it by
  hand.
- Regenerate with `nix shell nixpkgs#protobuf -c cargo xtask proto` after
  updating the oracle or `xtask/src/proto.rs`.
- Commit the regenerated file with the generator change so firmware builds do
  not need `protoc`.

## Compatibility

- The oracle is Nexus `v2.8.202` (`8d66ce8c4`) in
  `../nexus-firmware-v2.8.202`.
- Do not silently change a wire format, a `/prefs` file, a vault file or a
  phone-visible command. Write the compatibility note first, then the code.
- `/nexus.bin` keeps the C++ byte layout exactly. Settings only OxiMesh has
  go into `/oximesh.bin` (`oximesh_store::oxi_vault`), appended at the end
  with a version bump.
- Keep a captured test vector for every such change: inline in the test that
  uses it today, or under `tests/vectors/` once a vector is too large to sit
  in the source.
- Do not port the C++ UI. The UI is new code; the behaviour it exposes may
  match, the implementation does not.

## Commits

- Keep commits focused on one subsystem.
- Do not commit generated firmware binaries or build directories.
- Do not commit secrets, node private keys or captured personal mesh traffic.
  Redact node IDs and keys from test vectors unless the vector is synthetic.
