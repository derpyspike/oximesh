// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The Wio Tracker L1's QSPI flash (P25Q16H, 2 MiB) for Nexus `EXT`, as
//! C++ `nexus::extflash`: single-line FAST_READ/PP at 2 MHz, size from the
//! JEDEC density byte. The partitions and their texts are
//! `oximesh_store::ext_storage`.

use core::cell::RefCell;

use embassy_nrf::qspi::{self, Qspi};
use embassy_time::{Duration, Timer};
use oximesh_store::ext_storage::{ExtFlash, ExtStorage};

use crate::state;

/// A 4-byte aligned bounce buffer: the QSPI DMA asserts on unaligned
/// addresses, lengths and buffers.
#[repr(align(4))]
struct Bounce([u8; 256]);

/// The chip on the QSPI bus.
pub struct QspiFlash {
    qspi: Qspi<'static>,
    jedec: u32,
    bytes: u32,
    ready: bool,
}

impl QspiFlash {
    /// Wraps the bus; nothing is read before [`ExtFlash::begin`].
    pub fn new(qspi: Qspi<'static>) -> Self {
        Self {
            qspi,
            jedec: 0,
            bytes: 0,
            ready: false,
        }
    }

    /// The QSPI settings C++ uses (single line, 2 MHz).
    pub fn config() -> qspi::Config {
        let mut config = qspi::Config::default();
        config.read_opcode = qspi::ReadOpcode::Fastread;
        config.write_opcode = qspi::WriteOpcode::Pp;
        config.frequency = qspi::Frequency::M2;
        config.sck_delay = 5;
        // Real bounds come from the JEDEC id; the driver's own check only
        // needs to let every 24-bit address through.
        config.capacity = 16 * 1024 * 1024;
        config
    }
}

impl ExtFlash for QspiFlash {
    fn begin(&mut self) -> bool {
        // Release from deep power-down, then read the JEDEC id.
        let _ = self.qspi.blocking_custom_instruction(0xAB, &[], &mut []);
        embassy_time::block_for(Duration::from_micros(50));
        let mut id = [0u8; 3];
        if self
            .qspi
            .blocking_custom_instruction(0x9F, &[], &mut id)
            .is_err()
        {
            self.ready = false;
            return false;
        }
        self.jedec = u32::from(id[0]) << 16 | u32::from(id[1]) << 8 | u32::from(id[2]);
        self.bytes = if id[2] < 32 { 1 << id[2] } else { 0 };
        self.ready = id[0] != 0x00 && id[0] != 0xFF;
        self.ready
    }

    fn jedec(&self) -> u32 {
        self.jedec
    }

    fn capacity(&self) -> u32 {
        self.bytes
    }

    fn read(&mut self, address: u32, out: &mut [u8]) -> bool {
        if !self.ready {
            return false;
        }
        let mut bounce = Bounce([0; 256]);
        let mut done = 0;
        while done < out.len() {
            let at = address + done as u32;
            let start = at & !3;
            let skip = (at - start) as usize;
            let take = (out.len() - done).min(256 - skip);
            let span = (skip + take).next_multiple_of(4);
            if self
                .qspi
                .blocking_read_raw(start, &mut bounce.0[..span])
                .is_err()
            {
                return false;
            }
            out[done..done + take].copy_from_slice(&bounce.0[skip..skip + take]);
            done += take;
        }
        true
    }

    fn program(&mut self, address: u32, data: &[u8]) -> bool {
        if !self.ready {
            return false;
        }
        // Padding with 0xFF leaves NOR flash bits as they are (C++ too).
        let mut bounce = Bounce([0xFF; 256]);
        let mut done = 0;
        while done < data.len() {
            let at = address + done as u32;
            let start = at & !3;
            let skip = (at - start) as usize;
            let take = (data.len() - done).min(256 - skip);
            let span = (skip + take).next_multiple_of(4);
            bounce.0.fill(0xFF);
            bounce.0[skip..skip + take].copy_from_slice(&data[done..done + take]);
            if self
                .qspi
                .blocking_write_raw(start, &bounce.0[..span])
                .is_err()
            {
                return false;
            }
            done += take;
        }
        true
    }

    fn erase4k(&mut self, address: u32) -> bool {
        self.ready && self.qspi.blocking_erase(address).is_ok()
    }
}

/// The storage, reachable from every task on the thread-mode executor:
/// a lock that masks no interrupt (the flash is slow; the SoftDevice and
/// the radio must keep running), taken only for calls that do not await.
#[cfg(feature = "ext-contacts")]
static STORAGE: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::ThreadModeRawMutex,
    RefCell<oximesh_node::slot::Slot<ThreadOnly>>,
> = embassy_sync::blocking_mutex::Mutex::new(RefCell::new(oximesh_node::slot::Slot::new()));

/// The storage, which borrows its flash through a `&'static RefCell`
/// (not `Sync`, so the storage is not `Send`).
#[cfg(feature = "ext-contacts")]
struct ThreadOnly(ExtStorage<QspiFlash>);

// SAFETY: only reachable through `STORAGE`, whose `ThreadModeRawMutex`
// panics outside thread mode: every access, and so the flash's RefCell,
// stays on the one thread-mode executor (no interrupt, no second core).
#[cfg(feature = "ext-contacts")]
unsafe impl Send for ThreadOnly {}

/// `state::install_ext_files`: the `sec` partition, when ready.
#[cfg(feature = "ext-contacts")]
fn sec_files(f: &mut dyn FnMut(&mut dyn oximesh_store::lfs::Files)) -> bool {
    STORAGE.lock(|storage| {
        // Busy (a nested call) counts as not ready.
        let Ok(mut storage) = storage.try_borrow_mut() else {
            return false;
        };
        storage
            .as_mut()
            .and_then(|storage| storage.0.with_sec_files(|files| f(files)))
            .is_some()
    })
}

/// Runs `f` on the storage.
fn with_storage<R>(
    local: &mut Option<ExtStorage<QspiFlash>>,
    f: impl FnOnce(&mut ExtStorage<QspiFlash>) -> R,
) -> Option<R> {
    #[cfg(feature = "ext-contacts")]
    {
        let _ = local;
        STORAGE.lock(|storage| storage.try_borrow_mut().ok()?.as_mut().map(|s| f(&mut s.0)))
    }
    #[cfg(not(feature = "ext-contacts"))]
    {
        local.as_mut().map(f)
    }
}

/// Runs the partitions' background work and the `EXT` commands.
#[embassy_executor::task]
pub async fn run(qspi: Qspi<'static>) {
    static FLASH: static_cell::StaticCell<RefCell<QspiFlash>> = static_cell::StaticCell::new();
    let flash = FLASH.init(RefCell::new(QspiFlash::new(qspi)));
    #[allow(unused_mut)]
    let mut local = Some(ExtStorage::new(flash));
    #[cfg(feature = "ext-contacts")]
    {
        if let Some(storage) = local.take() {
            STORAGE.lock(|slot| slot.borrow_mut().set(ThreadOnly(storage)));
        }
        state::install_ext_files(sec_files);
    }
    state::set_ext_storage_present();
    loop {
        let (busy, ready) = with_storage(&mut local, |storage| {
            (storage.step(state::now_ms()), storage.is_ready())
        })
        .unwrap_or((false, false));
        oximesh_node::nexus::deferred::run_ext_jobs(&mut |job| {
            use oximesh_nexus::commands::ext::ExtJob;
            with_storage(&mut local, |storage| match job {
                ExtJob::Status => storage.status(),
                ExtJob::Format(which) => storage.format(which),
                ExtJob::Test(which) => storage.self_test(which),
            })
            .unwrap_or_default()
        });
        // The contacts kept here: index at boot, queued writes.
        oximesh_node::ext_contacts::service();
        if busy {
            // An erase step blocks for about 100 ms: leave the radio room.
            Timer::after(Duration::from_millis(20)).await;
        } else if ready {
            // Nothing to do until a contact write or an `EXT` job comes.
            oximesh_node::ext_contacts::work_queued().await;
        } else {
            // The flash did not answer: `step` probes again after 30 s.
            let _ = embassy_futures::select::select(
                oximesh_node::ext_contacts::work_queued(),
                Timer::after(Duration::from_secs(30)),
            )
            .await;
        }
    }
}
