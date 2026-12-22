// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Minimal SH1106 128x64 graphics driver.
//!
//! The Wio Tracker L1 panel is an SH1106 at I2C address 0x3D, not an SSD1306
//! at 0x3C. SH1106 uses page addressing and a two-column RAM offset, so it
//! cannot use the SSD1306 driver's horizontal-address commands.
//!
//! The same driver runs a 128x64 SH1107 (Station G2/G3), as C++ does with
//! `SH1106Wire::setSubtype(7)`: the library's init sequence and no column
//! offset.

use display_interface::{DataFormat::U8, DisplayError, WriteOnlyDataCommand};
use embedded_graphics::{pixelcolor::BinaryColor, prelude::*, primitives::Rectangle};

/// SH1106 init sequence for a 128x64 panel.
const INIT: &[u8] = &[
    0xAE, // display off
    0xD5, 0x80, // clock divide
    0xA8, 0x3F, // multiplex 64
    0xD3, 0x00, // display offset
    0x40, // start line 0
    0xAD, 0x8B, // charge pump on
    0xA1, // segment remap
    0xC8, // COM scan direction
    0xDA, 0x12, // COM pins
    0x81, 0xCF, // contrast
    0xD9, 0x22, // precharge
    0xDB, 0x40, // VCOM
    0xA4, // display follows RAM
    0xA6, // normal (not inverted)
    0xAF, // display on
];

/// C++ `OLEDDisplay::sendInitCommands` for a 128x64 geometry, then
/// `flipScreenVertically` (C++ default, `flip_screen` off): what a Station
/// G2/G3 SH1107 gets.
const INIT_SH1107: &[u8] = &[
    0xAE, // display off
    0xD5, 0xF0, // clock divide
    0xA8, 0x3F, // multiplex 64
    0xD3, 0x00, // display offset
    0x40, // start line 0
    0x8D, 0x14, // charge pump
    0x20, 0x00, // memory mode
    0xA0, // segment remap
    0xC0, // COM scan increasing
    0xDA, 0x12, // COM pins
    0x81, 0xCF, // contrast
    0xD9, 0xF1, // precharge
    0xDB, 0x40, // VCOM
    0xA4, // display follows RAM
    0xA6, // normal (not inverted)
    0x2E, // stop scroll
    0xAF, // display on
    0xA1, // flipScreenVertically: segment remap
    0xC8, // and COM scan decreasing
];

/// Visible column offset in the SH1106's 132-column RAM.
const COLUMN_OFFSET: u8 = 2;

/// A buffered SH1106 (or SH1107 128x64) display.
pub struct Sh1106<DI> {
    interface: DI,
    buffer: [u8; 128 * 64 / 8],
    init: &'static [u8],
    column_offset: u8,
}

impl<DI: WriteOnlyDataCommand> Sh1106<DI> {
    /// Creates an uninitialized 128x64 SH1106 display.
    pub fn new(interface: DI) -> Self {
        Self {
            interface,
            buffer: [0; 128 * 64 / 8],
            init: INIT,
            column_offset: COLUMN_OFFSET,
        }
    }

    /// Creates an uninitialized 128x64 SH1107 display (C++ subtype 7).
    pub fn sh1107(interface: DI) -> Self {
        Self {
            init: INIT_SH1107,
            column_offset: 0,
            ..Self::new(interface)
        }
    }

    /// Sends the SH1106 initialization sequence.
    ///
    /// `display-interface-i2c` prefixes commands into a fixed 8-byte buffer, so
    /// a single `send_commands` call can carry at most 7 command bytes. Split
    /// the init table; splitting a command from its parameter is harmless on
    /// the SH1106 command stream.
    pub fn init(&mut self) -> Result<(), DisplayError> {
        for chunk in self.init.chunks(7) {
            self.interface.send_commands(U8(chunk))?;
        }
        Ok(())
    }

    /// Sets the screen brightness (1..=255) with C++ `setContrast`'s
    /// sequence: pre-charge, contrast, VCOMH, then display on.
    pub fn set_brightness(&mut self, brightness: u8) -> Result<(), DisplayError> {
        let levels = crate::oled_levels(brightness);
        // At most 7 command bytes per call (see `init`).
        self.interface.send_commands(U8(&[
            0xD9,
            levels.precharge,
            0x81,
            levels.contrast,
            0xDB,
            levels.comdetect,
        ]))?;
        self.interface.send_commands(U8(&[0xA4, 0xA6, 0xAF]))
    }

    /// Turns the panel on or off (RAM kept), as the SSD1306 driver does.
    pub fn set_display_on(&mut self, on: bool) -> Result<(), DisplayError> {
        self.interface
            .send_commands(U8(&[if on { 0xAF } else { 0xAE }]))
    }

    /// Writes the framebuffer to the panel.
    pub fn flush(&mut self) -> Result<(), DisplayError> {
        for page in 0..8u8 {
            let low = self.column_offset & 0x0F;
            let high = (self.column_offset >> 4) & 0x0F;
            let commands = [0xB0 | page, low, 0x10 | high];
            self.interface.send_commands(U8(&commands))?;
            let start = usize::from(page) * 128;
            self.interface
                .send_data(U8(&self.buffer[start..start + 128]))?;
        }
        Ok(())
    }

    fn set_pixel(&mut self, point: Point, color: BinaryColor) {
        if !(0..128).contains(&point.x) || !(0..64).contains(&point.y) {
            return;
        }
        let index =
            usize::try_from(point.x).unwrap_or(0) + usize::try_from(point.y / 8).unwrap_or(0) * 128;
        let bit = 1u8 << (point.y as u8 & 7);
        if color.is_on() {
            self.buffer[index] |= bit;
        } else {
            self.buffer[index] &= !bit;
        }
    }
}

impl<DI: WriteOnlyDataCommand> Dimensions for Sh1106<DI> {
    fn bounding_box(&self) -> Rectangle {
        Rectangle::new(Point::zero(), Size::new(128, 64))
    }
}

impl<DI: WriteOnlyDataCommand> DrawTarget for Sh1106<DI> {
    type Color = BinaryColor;
    type Error = DisplayError;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            self.set_pixel(point, color);
        }
        Ok(())
    }
}
