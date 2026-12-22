// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! A bounded byte writer shared by the builders.

use crate::Error;

/// Appends to a caller buffer and reports [`Error::NoSpace`] instead of
/// writing past its end.
pub(crate) struct Writer<'a> {
    out: &'a mut [u8],
    len: usize,
}

impl<'a> Writer<'a> {
    pub(crate) fn new(out: &'a mut [u8]) -> Self {
        Self { out, len: 0 }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn push(&mut self, byte: u8) -> Result<(), Error> {
        *self.out.get_mut(self.len).ok_or(Error::NoSpace)? = byte;
        self.len += 1;
        Ok(())
    }

    pub(crate) fn extend(&mut self, bytes: &[u8]) -> Result<(), Error> {
        bytes.iter().try_for_each(|&byte| self.push(byte))
    }

    /// `value` in decimal, zero-padded to `digits` (at most six; its low
    /// digits if it is larger).
    pub(crate) fn decimal(&mut self, value: u32, digits: usize) -> Result<(), Error> {
        let mut text = [b'0'; 6];
        let mut rest = value;
        for slot in text.iter_mut().rev() {
            *slot = b'0' + (rest % 10) as u8;
            rest /= 10;
        }
        self.extend(text.get(6usize.saturating_sub(digits)..).unwrap_or(&text))
    }
}

/// Whether a byte may appear in an information field.
///
/// Refused: `0x00..=0x1B`. Mic-E data uses `0x1C..=0x7F` (APRS101 ch. 10) and
/// comments and messages carry UTF-8 in practice, so bytes from `0x80` pass.
/// A frame can therefore never hold a second LoRa prefix (`0xFF 0x01`), which
/// is what CA2RXU's `checkForStartingBytes` cuts at.
pub(crate) fn is_info_byte(byte: u8) -> bool {
    byte >= 0x1C
}

/// A decimal number of ASCII digits only; `None` on anything else.
pub(crate) fn parse_decimal(digits: &[u8]) -> Option<u32> {
    if digits.is_empty() || digits.len() > 9 {
        return None;
    }
    digits.iter().try_fold(0u32, |value, &byte| {
        byte.is_ascii_digit()
            .then(|| value * 10 + u32::from(byte - b'0'))
    })
}

/// `text` without trailing spaces.
pub(crate) fn trim_end(text: &[u8]) -> &[u8] {
    let len = text
        .iter()
        .rposition(|&byte| byte != b' ')
        .map_or(0, |last| last + 1);
    text.get(..len).unwrap_or(text)
}
