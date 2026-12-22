// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The heap: internal RAM first, a PSRAM spill region after it.
//!
//! esp-alloc hands a block out from the first region that has one, so the
//! internal regions (added at the start of `main`) serve every allocation
//! while they can and the PSRAM region added here only takes what they
//! cannot: a LittleFS save landing on a fragmented internal heap panicked
//! Cherubi three times on 2026-12-09 (`memory allocation of 2560/2944 bytes
//! failed`, 35 KB free in all).
//!
//! What must stay in internal RAM asks for it: esp-radio's and esp-rtos'
//! own allocations use `malloc_internal`/`InternalMemory`. Atomics do not
//! work on ESP32-S3 PSRAM; OxiMesh keeps none on the heap (no `Arc`, no
//! atomic fields in boxed or vector data).

use esp_alloc::{HeapRegion, MemoryCapability, HEAP};

/// The spill region: an eighth of the PSRAM left after the explicit
/// placements, at most this much (a LittleFS save needs up to 28 KiB).
const SPILL_MAX: usize = 256 * 1024;

/// Adds the PSRAM spill region; call once, after the explicit PSRAM
/// placements. Returns its size (0: no PSRAM or no room).
pub fn add_psram_spill() -> usize {
    let (total, used) = crate::state::psram_usage();
    let size = (total.saturating_sub(used) / 8).min(SPILL_MAX) & !15;
    if size < 16 * 1024 {
        return 0;
    }
    let Some(start) = crate::state::psram_take(size, 16) else {
        return 0;
    };
    // SAFETY: psram_take handed out `size` bytes at `start` for good; nothing
    // else uses them, and this is the heap's third and last region.
    unsafe {
        HEAP.add_region(HeapRegion::new(
            start,
            size,
            MemoryCapability::External.into(),
        ));
    }
    crate::state::set_psram_heap(0, size);
    size
}

/// Internal-RAM heap use: (used, size). The PSRAM spill region is left
/// out, so `RAM` and the screens show the memory that can run out.
pub fn internal() -> (usize, usize) {
    region_totals(MemoryCapability::Internal)
}

/// PSRAM spill-region use: (used, size); (0, 0) without one.
pub fn spill() -> (usize, usize) {
    region_totals(MemoryCapability::External)
}

fn region_totals(capability: MemoryCapability) -> (usize, usize) {
    HEAP.stats()
        .region_stats
        .iter()
        .flatten()
        .filter(|region| region.capabilities.contains(capability))
        .fold((0, 0), |(used, size), region| {
            (used + region.used, size + region.size)
        })
}

/// The largest block the internal heap can hand out now, to 16 bytes.
///
/// Found by halving: each try takes an internal-only block and gives it
/// back at once. All tries run in one critical section, so no task or
/// interrupt can ask the heap for memory while a try holds it.
pub fn largest_internal_block() -> usize {
    use core::alloc::{GlobalAlloc, Layout};

    critical_section::with(|_| {
        let (used, size) = internal();
        // Both bounds stay multiples of 16, so each try lies strictly
        // between them and the search ends.
        let (mut fits, mut too_big) = (0usize, (size.saturating_sub(used) + 31) & !15);
        while too_big - fits > 16 {
            let try_len = fits + ((too_big - fits) / 2 & !15);
            let Ok(layout) = Layout::from_size_align(try_len, 4) else {
                break;
            };
            // SAFETY: the layout is non-zero; the block is freed right away
            // with the same layout.
            let block = unsafe { HEAP.alloc_caps(MemoryCapability::Internal.into(), layout) };
            if block.is_null() {
                too_big = try_len;
            } else {
                // SAFETY: allocated from HEAP just above with this layout.
                unsafe { GlobalAlloc::dealloc(&HEAP, block, layout) };
                fits = try_len;
            }
        }
        fits
    })
}
