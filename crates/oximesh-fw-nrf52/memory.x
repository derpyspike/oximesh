/* SPDX-License-Identifier: AGPL-3.0-or-later */
/* Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors */
/*
 * nRF52840 with the S140 v7 SoftDevice and an Adafruit-style UF2 bootloader.
 *
 * The application runs from 0x27000 to 0xEA000, as in C++
 * (nrf52840_s140_v7.ld). With S140 6.1.1 (feature `s140-v6`, RAK boards)
 * build.rs moves the start to 0x26000, as nrf52840_s140_v6.ld. Some bootloaders take no UF2 block above that: the
 * Seeed "TRACKER L1" UF2 0.9.2 on the Wio accepted an image ending at
 * 0xE9D00 and silently rejected ones ending at 0xEA300 and 0xEA400
 * (2026-11-30). 0xEA000..0xEC000 is unused, 0xEC000..0xED000 is the Oxi
 * Backup page, 0xED000..0xF4000 the LittleFS region, and the bootloader at
 * 0xF4000..0x100000 is fixed and never replaced.
 */
MEMORY
{
  FLASH : ORIGIN = 0x00027000, LENGTH = 0x000EA000 - 0x00027000
  RAM   : ORIGIN = 0x20004000, LENGTH = 0x00040000 - 0x00004000
}
