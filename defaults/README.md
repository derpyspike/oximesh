# Hardcoded defaults

A file here overrides the defaults a fresh node (or a factory reset) gets,
as upstream Meshtastic's `userPrefs.jsonc` (`USERPREFS_*`) does. Without
one, a node starts as C++ Nexus does: region UNSET (it neither sends nor
listens until a region is set), LONG_FAST, the default channel, plus
OxiMesh's 72 h NodeInfo and position intervals.

```sh
cargo xtask build --board heltec-v3 --release --defaults defaults/spain.toml
./build-oximesh.sh jenny --defaults spain        # defaults/spain.toml
```

Nodes that already have settings keep them: these are defaults only.
`build.rs` (oximesh-node) checks every section and key; a typo stops the
build. `/nexus` and the boot log show which file was built in
(`hardcoded_defaults::NAME`).

| Section | Keys |
|---|---|
| `[device]` | `role` (`"CLIENT"`, `"ROUTER"`, …), `node_info_broadcast_secs` |
| `[lora]` | `region` (`"EU_868"`, `"US"`, …), `use_preset`, `modem_preset` (`"LONG_FAST"`, …), `bandwidth` (kHz code: 62, 125, 250, …), `spread_factor`, `coding_rate` (5–8), `override_frequency` (MHz), `frequency_offset`, `channel_num`, `hop_limit`, `tx_power`, `ignore_mqtt`, `config_ok_to_mqtt` |
| `[position]` | `position_broadcast_secs`, `position_broadcast_smart_enabled`, `fixed_position` |
| `[bluetooth]` | `fixed_pin` (also sets the fixed-PIN mode, as `USERPREFS_FIXED_BLUETOOTH`) |
| `[owner]` | `long_name`, `short_name` |
| `[mqtt]` | `enabled`, `address`, `root`, `map_reporting_enabled` |
| `[telemetry]` | `device_telemetry_enabled`, `device_update_interval`, `environment_measurement_enabled`, `environment_update_interval` |
| `[[channel]]` | one per slot, 0 first (0 is primary): `name`, `psk` (base64, `"AQ=="` is the default key, `""` no encryption; base64 that is not whole bytes, like `"A"`, fails the build), `position_precision` (0 = not shared), `uplink_enabled`, `downlink_enabled`, `is_muted` |

Enum values are written as their protobuf names, as in the app and in
`USERPREFS` (`EU_868`, `LONG_FAST`, `CLIENT_MUTE`).

Files:

- `spain.toml`: SFNarrow for the Spanish community (`-spain` images).
