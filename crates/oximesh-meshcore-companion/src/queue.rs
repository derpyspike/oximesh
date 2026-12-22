// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Upstream's offline queue: received messages wait on the node until the
//! app fetches them with `SYNC_NEXT_MESSAGE`, oldest first.

use crate::{code, Frame};

/// Upstream `OFFLINE_QUEUE_SIZE` without PSRAM.
pub const DEFAULT_SIZE: usize = 16;

fn is_channel_message(frame: &Frame) -> bool {
    matches!(
        frame.first(),
        Some(&code::RESP_CODE_CHANNEL_MSG_RECV)
            | Some(&code::RESP_CODE_CHANNEL_MSG_RECV_V3)
            | Some(&code::RESP_CODE_CHANNEL_DATA_RECV)
    )
}

/// Messages waiting for the app.
#[derive(Debug, Default)]
pub struct OfflineQueue<const N: usize> {
    frames: heapless::Deque<Frame, N>,
}

impl<const N: usize> OfflineQueue<N> {
    /// Empty.
    pub const fn new() -> Self {
        Self {
            frames: heapless::Deque::new(),
        }
    }

    /// Messages waiting.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Nothing waiting.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Upstream `addToOfflineQueue`: when full, the oldest channel message
    /// makes room; with none to drop, the new frame is lost (false).
    pub fn push(&mut self, frame: Frame) -> bool {
        if !self.frames.is_full() {
            let _ = self.frames.push_back(frame);
            return true;
        }
        let Some(oldest_channel) = self.frames.iter().position(is_channel_message) else {
            return false;
        };
        // Rotate the oldest channel message out in place, keeping the
        // others' order: one frame on the stack, not two queues (review
        // H-16, ~5.8 KiB on the radio task).
        for index in 0..self.frames.len() {
            let Some(old) = self.frames.pop_front() else {
                break;
            };
            if index != oldest_channel {
                let _ = self.frames.push_back(old);
            }
        }
        let _ = self.frames.push_back(frame);
        true
    }

    /// Upstream `getFromOfflineQueue`: the oldest message.
    pub fn pop(&mut self) -> Option<Frame> {
        self.frames.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(code: u8, tag: u8) -> Frame {
        Frame::from_slice(&[code, tag]).unwrap()
    }

    #[test]
    fn oldest_first() {
        let mut queue = OfflineQueue::<4>::new();
        assert!(queue.push(message(code::RESP_CODE_CONTACT_MSG_RECV_V3, 1)));
        assert!(queue.push(message(code::RESP_CODE_CHANNEL_MSG_RECV_V3, 2)));
        assert_eq!(queue.pop().unwrap()[1], 1);
        assert_eq!(queue.pop().unwrap()[1], 2);
        assert!(queue.pop().is_none());
    }

    #[test]
    fn when_full_the_oldest_channel_message_goes_and_direct_ones_stay() {
        let dm = code::RESP_CODE_CONTACT_MSG_RECV_V3;
        let ch = code::RESP_CODE_CHANNEL_MSG_RECV_V3;
        let mut queue = OfflineQueue::<3>::new();
        queue.push(message(dm, 1));
        queue.push(message(ch, 2));
        queue.push(message(ch, 3));
        assert!(queue.push(message(dm, 4)));
        let order: heapless::Vec<u8, 3> =
            core::iter::from_fn(|| queue.pop()).map(|f| f[1]).collect();
        assert_eq!(order.as_slice(), &[1, 3, 4]);

        // Only direct messages: the new one is lost.
        let mut queue = OfflineQueue::<2>::new();
        queue.push(message(dm, 1));
        queue.push(message(dm, 2));
        assert!(!queue.push(message(ch, 3)));
        assert_eq!(queue.len(), 2);
    }
}
