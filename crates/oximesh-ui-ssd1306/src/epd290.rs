// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The Heltec Vision Master E290's 2.9" e-ink: a DEPG0290BNS800 (C++
//! `GxEPD2_290_BN8`, 128x296 portrait, shown landscape) with C++'s dynamic
//! refresh policy (`EInkDynamicDisplay`).
//!
//! - [`Canvas`] is the UI's draw target: the 128x64 OLED screens drawn on a
//!   148x64 canvas, each pixel doubled onto the 296x128 panel. It keeps the
//!   panel's own buffer (1 = white), turned as C++ `setRotation(3)` with
//!   `flip_screen`, the E290's default (`DISPLAY_FLIP_SCREEN`).
//! - [`RefreshPolicy`] picks a fast or full refresh, or none, per frame.
//! - [`Epd290`] sends the frame with GxEPD2's command sequences.

use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_hal::digital::{InputPin, OutputPin};
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::spi::SpiDevice;

/// Panel columns (the short side).
const PANEL_WIDTH: usize = 128;
/// Panel rows (the long side).
const PANEL_HEIGHT: usize = 296;
/// One bit per pixel, rows of 16 bytes.
pub const BUFFER_LEN: usize = PANEL_WIDTH / 8 * PANEL_HEIGHT;
/// The canvas the UI draws on: half the landscape panel, each way.
pub const CANVAS_SIZE: Size = Size::new(148, 64);

/// The UI's draw target, holding the panel's frame buffer.
pub struct Canvas {
    buffer: [u8; BUFFER_LEN],
}

impl Default for Canvas {
    fn default() -> Self {
        Self::new()
    }
}

impl Canvas {
    /// A white canvas.
    pub const fn new() -> Self {
        Self {
            buffer: [0xFF; BUFFER_LEN],
        }
    }

    /// The panel buffer, as written to its RAM.
    pub fn bytes(&self) -> &[u8; BUFFER_LEN] {
        &self.buffer
    }

    /// FNV-1a over the frame, as C++ `hashImage`.
    pub fn hash(&self) -> u32 {
        self.buffer.iter().fold(2_166_136_261u32, |hash, &byte| {
            (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
        })
    }

    /// Sets one landscape pixel (`x` < 296, `y` < 128); `ink` is black.
    fn set(&mut self, x: usize, y: usize, ink: bool) {
        // C++ draws flipped (295 - x, 127 - y); GxEPD2 rotation 3 then
        // maps (x, y) to column y, row 295 - x.
        let column = PANEL_WIDTH - 1 - y;
        let row = x;
        let index = row * (PANEL_WIDTH / 8) + column / 8;
        let bit = 0x80 >> (column % 8);
        if ink {
            self.buffer[index] &= !bit;
        } else {
            self.buffer[index] |= bit;
        }
    }
}

impl OriginDimensions for Canvas {
    fn size(&self) -> Size {
        CANVAS_SIZE
    }
}

impl DrawTarget for Canvas {
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            let (Ok(x), Ok(y)) = (usize::try_from(point.x), usize::try_from(point.y)) else {
                continue;
            };
            if x >= CANVAS_SIZE.width as usize || y >= CANVAS_SIZE.height as usize {
                continue;
            }
            let ink = color.is_on();
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                self.set(2 * x + dx, 2 * y + dy, ink);
            }
        }
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.buffer.fill(if color.is_on() { 0x00 } else { 0xFF });
        Ok(())
    }
}

/// Why a frame is drawn (C++ frame flags).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    /// A timed redraw (`BACKGROUND`).
    Background,
    /// The user asked for it: a button, a new tab (`RESPONSIVE`).
    Responsive,
    /// Must look clean, such as the boot screen (`COSMETIC`).
    Cosmetic,
}

/// What to do with a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refresh {
    /// Leave the panel as it is.
    Skip,
    /// The quick waveform: a little ghosting, no flashing.
    Fast,
    /// The flashing full waveform, which clears ghosting.
    Full,
}

/// Fast refreshes in a row before a full one (`EINK_LIMIT_FASTREFRESH`).
pub const FAST_REFRESH_LIMIT: u8 = 10;
/// Shortest gap between timed redraws (C++ 30 s).
pub const BACKGROUND_INTERVAL_MS: u32 = 30_000;
/// Shortest gap between user-driven frames (C++ 1 s).
pub const RESPONSIVE_INTERVAL_MS: u32 = 1_000;

/// C++ `EInkDynamicDisplay::determineMode`, without ghost-pixel counting
/// (not enabled on the E290).
#[derive(Clone, Copy, Debug, Default)]
pub struct RefreshPolicy {
    initialized: bool,
    previous_run_ms: Option<u32>,
    previous_hash: Option<u32>,
    fast_count: u8,
    promote_responsive: bool,
}

impl RefreshPolicy {
    /// A policy before the first frame.
    pub const fn new() -> Self {
        Self {
            initialized: false,
            previous_run_ms: None,
            previous_hash: None,
            fast_count: 0,
            promote_responsive: false,
        }
    }

    /// True before the first frame: C++ clears the panel then.
    pub fn first_frame(&self) -> bool {
        !self.initialized
    }

    /// Decides one frame.
    pub fn decide(&mut self, frame: Frame, hash: u32, now_ms: u32) -> Refresh {
        // checkInitialized: the first frame after clearing is fast.
        let demand_fast = !self.initialized;
        self.initialized = true;
        // checkForPromotion: a user frame dropped by the rate limit
        // comes back on the next one.
        let frame = if core::mem::take(&mut self.promote_responsive) && frame == Frame::Background {
            Frame::Responsive
        } else {
            frame
        };
        let since = self.previous_run_ms.map(|then| now_ms.wrapping_sub(then));
        // checkRateLimiting
        if !demand_fast && frame != Frame::Cosmetic {
            let limit = match frame {
                Frame::Background => BACKGROUND_INTERVAL_MS,
                _ => RESPONSIVE_INTERVAL_MS,
            };
            if since.is_some_and(|since| since < limit) {
                self.promote_responsive = frame == Frame::Responsive;
                return Refresh::Skip;
            }
        }
        self.previous_run_ms = Some(now_ms);
        let refresh = if frame == Frame::Cosmetic {
            Refresh::Full
        } else if demand_fast {
            Refresh::Fast
        } else if self.previous_hash == Some(hash) {
            // The same picture: redraw it full once after fast ones.
            if frame == Frame::Background && self.fast_count > 0 {
                Refresh::Full
            } else {
                Refresh::Skip
            }
        } else if self.fast_count >= FAST_REFRESH_LIMIT || frame == Frame::Background {
            Refresh::Full
        } else {
            Refresh::Fast
        };
        match refresh {
            Refresh::Fast => self.fast_count = self.fast_count.saturating_add(1),
            Refresh::Full => self.fast_count = 0,
            Refresh::Skip => {}
        }
        if refresh != Refresh::Skip {
            self.previous_hash = Some(hash);
        }
        refresh
    }
}

/// GxEPD2's experimental fast-refresh waveform (`lut_partial`).
const LUT_FAST: [u8; 153] = [
    0x40, 0x00, 0x40, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x80, 0x80, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x40, 0x40, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x02, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
    0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x00, 0x00, 0x00, //
];

/// The longest a refresh may hold BUSY before we give up on it (GxEPD2
/// `_busy_timeout`, 10 s).
const BUSY_TIMEOUT_MS: u32 = 10_000;

/// Why the panel did not take a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// SPI or a control line failed.
    Bus,
    /// BUSY stayed high past [`BUSY_TIMEOUT_MS`].
    Timeout,
}

/// The DEPG0290BNS800 on SPI with DC, RESET and BUSY (high while busy).
pub struct Epd290<SPI, DC, RST, BUSY, D> {
    spi: SPI,
    dc: DC,
    reset: RST,
    busy: BUSY,
    delay: D,
    cleared: bool,
}

impl<SPI, DC, RST, BUSY, D> Epd290<SPI, DC, RST, BUSY, D>
where
    SPI: SpiDevice,
    DC: OutputPin,
    RST: OutputPin,
    BUSY: InputPin,
    D: DelayNs,
{
    /// Takes the bus and lines; nothing is sent until the first frame.
    pub fn new(spi: SPI, dc: DC, reset: RST, busy: BUSY, delay: D) -> Self {
        Self {
            spi,
            dc,
            reset,
            busy,
            delay,
            cleared: false,
        }
    }

    /// Shows `canvas` with `refresh` (nothing for [`Refresh::Skip`]). The
    /// first frame clears the panel with a full refresh first, as C++.
    pub async fn show(&mut self, canvas: &Canvas, refresh: Refresh) -> Result<(), Error> {
        if refresh == Refresh::Skip {
            return Ok(());
        }
        if !self.cleared {
            // clearScreen: hard reset, both RAMs white, full refresh.
            self.hard_reset().await?;
            self.init_common().await?;
            self.fill(0x24, 0xFF).await?;
            self.fill(0x26, 0xFF).await?;
            self.update_full().await?;
            self.cleared = true;
        }
        // writeImage, refresh, writeImageAgain.
        self.init_common().await?;
        self.write(0x24, canvas.bytes()).await?;
        match refresh {
            Refresh::Full => self.update_full().await?,
            _ => self.update_fast().await?,
        }
        self.write(0x26, canvas.bytes()).await?;
        self.command(0x7F, &[]).await?;
        self.wait_busy().await
    }

    /// `_reset` on the first use: RESET low for 1 s, then released.
    async fn hard_reset(&mut self) -> Result<(), Error> {
        self.reset.set_low().map_err(|_| Error::Bus)?;
        self.delay.delay_ms(1_000).await;
        self.reset.set_high().map_err(|_| Error::Bus)?;
        self.wait_busy().await
    }

    /// `_Init_Common`: soft reset, then the whole panel as the RAM window.
    async fn init_common(&mut self) -> Result<(), Error> {
        self.command(0x12, &[]).await?;
        self.wait_busy().await?;
        // Data entry: X then Y increasing.
        self.command(0x11, &[0x03]).await?;
        // X window in bytes, with the panel's one-byte offset; Y 0..=295.
        let right = (PANEL_WIDTH / 8) as u8;
        let bottom = (PANEL_HEIGHT - 1) as u16;
        self.command(0x44, &[1, right]).await?;
        self.command(0x45, &[0, 0, bottom as u8, (bottom >> 8) as u8])
            .await?;
        self.command(0x4E, &[1]).await?;
        self.command(0x4F, &[0, 0]).await
    }

    /// `_Update_Full`: the panel's own (OTP) waveform.
    async fn update_full(&mut self) -> Result<(), Error> {
        self.command(0x22, &[0xF7]).await?;
        self.command(0x20, &[]).await?;
        self.wait_busy().await
    }

    /// `_Init_Part` and `_Update_Part`: border held white, gentler source
    /// voltages and the fast waveform.
    async fn update_fast(&mut self) -> Result<(), Error> {
        self.command(0x3C, &[0x60]).await?;
        self.command(0x04, &[0x41, 0x00, 0x32]).await?;
        self.command(0x32, &LUT_FAST).await?;
        self.wait_busy().await?;
        self.command(0x22, &[0xCF]).await?;
        self.command(0x20, &[]).await?;
        self.wait_busy().await
    }

    async fn write(&mut self, command: u8, data: &[u8; BUFFER_LEN]) -> Result<(), Error> {
        self.command(command, data).await
    }

    async fn fill(&mut self, command: u8, value: u8) -> Result<(), Error> {
        self.command(command, &[]).await?;
        let chunk = [value; 64];
        for _ in 0..BUFFER_LEN / chunk.len() {
            self.spi.write(&chunk).await.map_err(|_| Error::Bus)?;
        }
        let rest = BUFFER_LEN % chunk.len();
        self.spi.write(&chunk[..rest]).await.map_err(|_| Error::Bus)
    }

    async fn command(&mut self, command: u8, data: &[u8]) -> Result<(), Error> {
        self.dc.set_low().map_err(|_| Error::Bus)?;
        self.spi.write(&[command]).await.map_err(|_| Error::Bus)?;
        self.dc.set_high().map_err(|_| Error::Bus)?;
        if !data.is_empty() {
            self.spi.write(data).await.map_err(|_| Error::Bus)?;
        }
        Ok(())
    }

    async fn wait_busy(&mut self) -> Result<(), Error> {
        self.delay.delay_ms(1).await;
        for _ in 0..BUSY_TIMEOUT_MS {
            if !self.busy.is_high().map_err(|_| Error::Bus)? {
                return Ok(());
            }
            self.delay.delay_ms(1).await;
        }
        Err(Error::Timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_pixels_land_where_cpp_draws_them() {
        let mut canvas = Canvas::new();
        // Canvas (0, 0) covers landscape (0..2, 0..2): flipped, that is
        // panel column 127 and 126, rows 0 and 1.
        Pixel(Point::new(0, 0), BinaryColor::On)
            .draw(&mut canvas)
            .unwrap();
        assert_eq!(canvas.bytes()[15], 0xFC);
        assert_eq!(canvas.bytes()[31], 0xFC);
        assert_eq!(canvas.bytes().iter().filter(|&&b| b != 0xFF).count(), 2);
        // The far corner, canvas (147, 63): columns 0 and 1, rows 294-295.
        Pixel(Point::new(147, 63), BinaryColor::On)
            .draw(&mut canvas)
            .unwrap();
        assert_eq!(canvas.bytes()[294 * 16], 0x3F);
        assert_eq!(canvas.bytes()[295 * 16], 0x3F);
        // Off the canvas: ignored.
        Pixel(Point::new(148, 0), BinaryColor::On)
            .draw(&mut canvas)
            .unwrap();
        assert_eq!(canvas.bytes().iter().filter(|&&b| b != 0xFF).count(), 4);
    }

    #[test]
    fn the_first_frame_is_fast_then_background_frames_are_full_and_rate_limited() {
        let mut policy = RefreshPolicy::new();
        assert!(policy.first_frame());
        assert_eq!(policy.decide(Frame::Background, 1, 0), Refresh::Fast);
        assert!(!policy.first_frame());
        // A changed timed frame within 30 s waits; after it, a full one.
        assert_eq!(policy.decide(Frame::Background, 2, 10_000), Refresh::Skip);
        assert_eq!(policy.decide(Frame::Background, 2, 30_000), Refresh::Full);
        // The same picture again: nothing to do.
        assert_eq!(policy.decide(Frame::Background, 2, 60_000), Refresh::Skip);
    }

    #[test]
    fn user_frames_are_fast_and_every_eleventh_is_full() {
        let mut policy = RefreshPolicy::new();
        assert_eq!(policy.decide(Frame::Cosmetic, 0, 0), Refresh::Full);
        let mut now = 0;
        for hash in 1..=10 {
            now += 1_000;
            assert_eq!(
                policy.decide(Frame::Responsive, hash, now),
                Refresh::Fast,
                "frame {hash}"
            );
        }
        now += 1_000;
        assert_eq!(policy.decide(Frame::Responsive, 11, now), Refresh::Full);
    }

    #[test]
    fn a_user_frame_inside_the_second_comes_back_next_time() {
        let mut policy = RefreshPolicy::new();
        assert_eq!(policy.decide(Frame::Cosmetic, 0, 0), Refresh::Full);
        assert_eq!(policy.decide(Frame::Responsive, 1, 500), Refresh::Skip);
        // Promoted: the next (timed) frame is treated as the user's.
        assert_eq!(policy.decide(Frame::Background, 1, 1_000), Refresh::Fast);
    }

    #[test]
    fn a_still_picture_after_fast_frames_is_redrawn_full() {
        let mut policy = RefreshPolicy::new();
        assert_eq!(policy.decide(Frame::Cosmetic, 0, 0), Refresh::Full);
        assert_eq!(policy.decide(Frame::Responsive, 1, 1_000), Refresh::Fast);
        assert_eq!(policy.decide(Frame::Background, 1, 40_000), Refresh::Full);
        assert_eq!(policy.decide(Frame::Background, 1, 80_000), Refresh::Skip);
    }

    #[test]
    fn the_hash_is_cpp_fnv1a() {
        let canvas = Canvas::new();
        let mut hash = 2_166_136_261u32;
        for _ in 0..BUFFER_LEN {
            hash = (hash ^ 0xFF).wrapping_mul(16_777_619);
        }
        assert_eq!(canvas.hash(), hash);
    }
}
