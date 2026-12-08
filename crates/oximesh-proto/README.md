# oximesh-proto

Generated Meshtastic protobuf types and the fixed wire limits shared by the
firmware.

## Generation

The generated file is checked in so firmware builds do not need `protoc`.
Regenerate it from the pinned oracle with:

```sh
nix shell nixpkgs#protobuf -c cargo xtask proto
```

Inputs:

- `../nexus-firmware-v2.8.202/protobufs/meshtastic/*.proto`
- the matching `*.options` files, which provide nanopb sizing hints

`xtask/src/proto.rs` turns `max_size`, `max_count` and `int_size` into
`micropb-gen` configurations. Fields without a hint get a deliberately small
default (32 bytes / 16 elements) so an omitted hint is visible on nRF52 rather
than silently large.

Do not edit `src/generated/meshtastic.rs` by hand. Change the `.proto` input or
the generator configuration.

## Current limitations

These are tracked as later work, not hidden:

- nanopb `fixed_length` / `fixed_count` are not enforced.
- ATAK and interdevice types use the default capacities until those features
  are implemented.
- `NodeDatabase.nodes` is capped at 120 and the satellite arrays at 40, from
  the common nRF52 / non-PSRAM ESP32-S3 limits. PSRAM-backed satellite
  migration (250 entries) is later work.
- Real `/prefs` captures exist for the Heltec V3 and the Wio L1 (private, in
  `../oximesh-golden`, because they hold keys); the Heltec V4 is still to do.
  `cargo xtask prefs <dir>` is the inspector for them.
