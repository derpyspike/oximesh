# nRF52 NiceRF Pro-Micro LR2021 DIY

The ProMicro DIY board with NiceRF's LR2021 module (LoRa2021F33-2G4), no
screen, as C++ Nexus 2.8.301 env `nrf52_promicro_diy_nicerf_lr2021`
(`variants/nrf52840/diy/nrf52_promicro_diy_nicerf_lr2021`).

Status: runs on hardware (Jenny, confirmed 2026-12-08).

## Quirks

- The ProMicro DIY pinout (SPI, RESET P0.09, BUSY P0.29, IRQ P0.10), but
  NiceRF's module wiring: the IRQ comes from DIO9, the TCXO runs at 3.3 V,
  and the module's own RF switch sits on DIO5..DIO8 (868 MHz TX on DIO6).
  `nrf52-promicro-diy-tcxo` detects an LR2021 too, but sets it up for the
  other boards' modules (1.8 V TCXO, another switch table), so it does not
  fit this one.
- C++ patches RadioLib to hold DIO7 (the module's 2.4 GHz PA supply) always
  high. OxiMesh runs sub-GHz only, so DIO7 follows the switch table.
- PIN_3V3_EN (P0.13) is driven high at boot, as C++ `initVariant`.
- Battery on P0.31 with C++'s 1.73 divider; GPS on P0.20/P0.22, enable P0.24.
- 50 nodes, as every nRF board since 673ce3f (C++ keeps 60): the RAM went
  to the RNode host queue.
