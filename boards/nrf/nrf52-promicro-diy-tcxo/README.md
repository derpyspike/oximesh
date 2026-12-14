# nRF52 ProMicro DIY (any radio)

The ProMicro DIY with whatever LoRa module is fitted, found at boot, as C++
env `nrf52_promicro_diy_tcxo`. Same pins as `nrf52-promicro-diy-sx1262`;
screenless, as the C++ env, because three radio drivers fill the flash:
the release image has 31.3 KB of its 802,816-byte app region left
(`d8e1fb5`), 14.4 KB with `meshcore-app`, 4.8 KB with `persona-rnode` too.

Status: builds; the probe is unit-tested against scripted chips. On
hardware, a ProMicro with an SX1262 should log `radio: found SX126x`.

## The probe (`oximesh_radio_sx126x::any`)

After a reset per family, in C++'s order:

1. SX126x (SX1262, SX1268, LLCC68): the version string at register 0x0320.
2. LR1121: GetVersion (0x0101) answers chip type 3.
3. LR2021: GetVersion answers version 1.0x18 (`lr2021_probe`).

The same opcode answers differently on the two LR families, so the type
byte keeps them apart. If nothing answers, the SX126x driver is tried. The
found chip runs behind `AnyKind`, one `RadioKind`, so the firmware keeps a
single radio loop.

RF95 (SX127x), which C++ probes first, is not supported: OxiMesh leaves the
SX127x out on purpose.

Each chip's settings come from the manifest: SX126x DIO2 switch + RXEN,
LR1121 `[radio.rf_switch]` (the E80 module, C++'s default), LR2021
`[radio.lr2021_rf_switch]`, IRQ on DIO9 and the datasheet LF PA table.

## Not yet

- SX1280, the LR1121 Wio module table, `TCXO_OPTIONAL` crystal fallback.
