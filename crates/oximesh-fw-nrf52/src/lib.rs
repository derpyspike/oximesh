// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! nRF52840 firmware entry points.
//!
//! The first targets are the Seeed Wio Tracker L1 and the DIY ProMicro with an
//! SX1262. Both keep the existing Adafruit/S140 bootloader layout.
//!
//! The shared node runtime lives in `oximesh-node`. This crate supplies the nRF52
//! platform hooks, LittleFS storage, USB CDC phone transport and the SX126x
//! board wiring.

#![no_std]

#[cfg(feature = "firmware")]
extern crate alloc;

/// Critical-section implementation for non-BLE builds.
///
/// BLE builds use nrf-softdevice's, which keeps the SoftDevice's interrupts
/// running.
#[cfg(all(feature = "firmware", not(feature = "ble-s140")))]
struct CriticalSection;

#[cfg(all(feature = "firmware", not(feature = "ble-s140")))]
critical_section::set_impl!(CriticalSection);

#[cfg(all(feature = "firmware", not(feature = "ble-s140")))]
// SAFETY: single-core Cortex-M4: masking interrupts with PRIMASK excludes every
// other context, and `release` restores exactly the state `acquire` saw.
unsafe impl critical_section::Impl for CriticalSection {
    unsafe fn acquire() -> bool {
        let primask = cortex_m::register::primask::read();
        cortex_m::interrupt::disable();
        primask.is_active()
    }

    unsafe fn release(was_active: bool) {
        if was_active {
            cortex_m::interrupt::enable();
        }
    }
}

#[cfg(feature = "firmware")]
pub use oximesh_node::state;

/// Human-readable platform name used in logs and build output.
pub const PLATFORM: &str = "nrf52840";

#[cfg(all(feature = "firmware", oximesh_pin = "battery"))]
pub mod battery_task;
#[cfg(all(feature = "firmware", feature = "ble-s140"))]
pub mod ble_s140;
#[cfg(feature = "firmware")]
pub mod boot_phase;
#[cfg(all(feature = "firmware", oximesh_pin = "button"))]
pub mod button_task;
#[cfg(feature = "firmware")]
pub mod buzzer;
#[cfg(all(feature = "firmware", feature = "crash-capture"))]
pub mod crash;
/// The board's identity, radio settings and wiring, generated from
/// `boards/nrf/<board>/board.toml` by `boards/codegen.rs`.
#[cfg(feature = "firmware")]
pub mod board {
    include!(concat!(env!("OUT_DIR"), "/board.rs"));
}
#[cfg(all(feature = "firmware", oximesh_pin = "i2c_oled_sda"))]
pub mod display_task;
pub mod dpad;
#[cfg(all(feature = "firmware", oximesh_pin = "qspi_sck"))]
pub mod ext_flash;
#[cfg(feature = "firmware")]
pub mod external_notification;
#[cfg(all(feature = "firmware", not(feature = "no-gpio")))]
pub mod gpio;
#[cfg(feature = "firmware")]
pub mod gps_task;
#[cfg(feature = "firmware")]
pub mod phone_task;
#[cfg(feature = "firmware")]
pub mod radio_spi;
#[cfg(all(
    feature = "firmware",
    any(
        oximesh_pin = "i2c_sensors_sda",
        feature = "sensor-bme280",
        feature = "sensor-ina"
    )
))]
pub mod sensors;
#[cfg(feature = "firmware")]
pub mod status_led;
#[cfg(feature = "firmware")]
pub mod storage;

/// Reloads every watchdog channel.
///
/// Reloading a channel that is not enabled has no effect, so this is safe
/// whether the watchdog was started here or was already running at boot.
/// Besides the 1 s feed task, the flash driver calls it after each flash
/// operation: a save blocks the executor for seconds (X1, 2026-12-01: one
/// 7 KB NodeDB save is about 60 page erases, near the 8 s timeout), and a
/// watchdog reset inside a page rewrite loses the page's other blocks.
#[cfg(feature = "firmware")]
pub fn feed_watchdog() {
    for channel in 0..8 {
        embassy_nrf::pac::WDT
            .rr(channel)
            .write(|w| w.set_rr(embassy_nrf::pac::wdt::vals::Rr::Reload));
    }
}

/// Logs through defmt while keeping the shared state logger signature.
#[cfg(feature = "firmware")]
pub fn log(arguments: core::fmt::Arguments<'_>) {
    let mut message = heapless::String::<192>::new();
    let _ = core::fmt::write(&mut message, arguments);
    defmt::info!("{=str}", message.as_str());
    #[cfg(feature = "boot-delay")]
    usb_log::push(message.as_str());
}

/// Runtime log lines for the `boot-delay` USB trace port.
///
/// Without a debug probe, defmt/RTT output is invisible, so debug builds also
/// copy each log line here and the firmware's trace writer prints it next to
/// the boot trace. Lines are truncated to `LINE` bytes; when the writer falls
/// behind, new lines are dropped and counted rather than blocking the caller,
/// which may be the SoftDevice event handler.
#[cfg(all(feature = "firmware", feature = "boot-delay"))]
pub mod usb_log {
    use core::sync::atomic::{AtomicU32, Ordering};

    use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
    use embassy_sync::channel::Channel;

    /// Longest line kept.
    pub const LINE: usize = 120;

    /// Lines waiting for the USB writer.
    pub static LINES: Channel<CriticalSectionRawMutex, heapless::String<LINE>, 32> = Channel::new();

    /// Lines dropped because the queue was full.
    pub static DROPPED: AtomicU32 = AtomicU32::new(0);

    /// Queues one line without blocking.
    pub fn push(text: &str) {
        let mut line = heapless::String::<LINE>::new();
        for character in text.chars() {
            if line.push(character).is_err() {
                break;
            }
        }
        if LINES.try_send(line).is_err() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Returns and clears the dropped-line count.
    pub fn take_dropped() -> u32 {
        DROPPED.swap(0, Ordering::Relaxed)
    }
}

/// Fills a buffer from the hardware RNG.
///
/// This uses the RNG peripheral directly so the shared `fn(&mut [u8])` platform
/// hook does not have to own a driver object.
#[cfg(feature = "firmware")]
pub fn random_bytes(bytes: &mut [u8]) {
    let rng = embassy_nrf::pac::RNG;
    // Bias correction on: without it the bytes are not uniform, and the
    // PKI identity and channel keys come from here (review M-03).
    rng.config().write(|config| config.set_dercen(true));
    rng.tasks_start().write_value(1);

    for byte in bytes {
        while rng.events_valrdy().read() == 0 {}
        rng.events_valrdy().write_value(0);
        *byte = rng.value().read().value();
    }

    rng.tasks_stop().write_value(1);
}

/// Logs through the shared phone-safe state helper.
#[cfg(feature = "firmware")]
#[macro_export]
macro_rules! logln {
    ($($arg:tt)*) => {
        $crate::state::log(core::format_args!($($arg)*))
    };
}

/// Set once S140 has been enabled, so power/DFU callbacks choose the
/// SoftDevice APIs instead of direct reserved-peripheral access.
#[cfg(feature = "ble-s140")]
pub(crate) static S140_ENABLED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// The software RNG used once the radio stack owns the hardware RNG: a
/// SHA-256 hash DRBG (in the spirit of NIST SP 800-90A Hash_DRBG) keyed with
/// 32 hardware bytes taken before the stack starts. Each request hashes the
/// key with a block counter, then replaces the key with a one-way hash of
/// itself, so earlier output cannot be recovered from a later state. It
/// replaces a 32-bit xorshift whose whole state could be brute-forced from
/// one public key (review CR-02).
#[cfg(feature = "ble-s140")]
static SOFTWARE_RNG: critical_section::Mutex<core::cell::Cell<[u8; 32]>> =
    critical_section::Mutex::new(core::cell::Cell::new([0; 32]));

#[cfg(feature = "ble-s140")]
fn seed_software_rng() {
    let mut seed = [0u8; 32];
    random_bytes(&mut seed);
    critical_section::with(|cs| SOFTWARE_RNG.borrow(cs).set(seed));
}

#[cfg(feature = "ble-s140")]
fn software_random(bytes: &mut [u8]) {
    use sha2::{Digest, Sha256};
    critical_section::with(|cs| {
        let cell = SOFTWARE_RNG.borrow(cs);
        let key = cell.get();
        for (counter, chunk) in bytes.chunks_mut(32).enumerate() {
            let block = Sha256::new()
                .chain_update(key)
                .chain_update([0x01])
                .chain_update((counter as u32).to_le_bytes())
                .finalize();
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
        let next: [u8; 32] = Sha256::new()
            .chain_update(key)
            .chain_update([0x02])
            .finalize()
            .into();
        cell.set(next);
    });
}

/// Installs the nRF52 clock, logger, RNG and device identifier hooks.
#[cfg(feature = "firmware")]
pub fn init_state_platform() {
    state::set_clock(|| embassy_time::Instant::now().as_millis() as u32);
    state::set_logger(log);
    #[cfg(feature = "ble-s140")]
    {
        // Seed now (32 bytes), while the hardware RNG is still available. Identity
        // generation below can keep using the hardware RNG; the S140 transport
        // switches to the seeded software source immediately after enable.
        seed_software_rng();
        state::set_random(random_bytes);
    }
    #[cfg(not(feature = "ble-s140"))]
    state::set_random(random_bytes);

    let ficr = embassy_nrf::pac::FICR;
    let mut id = [0u8; 8];
    id[..4].copy_from_slice(&ficr.deviceid(0).read().to_le_bytes());
    id[4..].copy_from_slice(&ficr.deviceid(1).read().to_le_bytes());
    state::set_device_id(&id);
    // C++ getMacAddr: dmac[5] = DEVICEADDR byte 0, dmac[4] = byte 1.
    let address = ficr.deviceaddr(0).read().to_le_bytes();
    state::set_mac_suffix(u16::from_be_bytes([address[1], address[0]]));
    state::set_reset(|| cortex_m::peripheral::SCB::sys_reset());
    state::set_shutdown(|| {
        #[cfg(feature = "ble-s140")]
        if S140_ENABLED.load(core::sync::atomic::Ordering::Relaxed) {
            // POWER is reserved while S140 is enabled.
            // SAFETY: a SoftDevice call (SVC) while S140 is enabled, as its API requires;
            // it does not return.
            unsafe {
                nrf_softdevice::raw::sd_power_system_off();
            }
            loop {
                cortex_m::asm::wfi();
            }
        }
        embassy_nrf::power::set_system_off();
        loop {
            cortex_m::asm::wfi();
        }
    });
    // The Adafruit bootloader's magics: 0x57 is the UF2 drive, 0xA8 the
    // Bluetooth update (C++ `enterOTADfu`).
    state::set_dfu(|| enter_bootloader(0x57));
    #[cfg(not(feature = "no-cmd-bleota"))]
    state::set_ble_dfu(|| enter_bootloader(0xA8));
}

/// Resets with `magic` in GPREGRET, which tells the bootloader its mode.
#[cfg(feature = "firmware")]
fn enter_bootloader(magic: u8) -> ! {
    #[cfg(feature = "ble-s140")]
    if S140_ENABLED.load(core::sync::atomic::Ordering::Relaxed) {
        // SAFETY: SoftDevice calls (SVC) while S140 is enabled and owns POWER;
        // GPREGRET register 0 is the bootloader's, valid index.
        unsafe {
            nrf_softdevice::raw::sd_power_gpregret_clr(0, 0xFF);
            nrf_softdevice::raw::sd_power_gpregret_set(0, u32::from(magic));
        }
        cortex_m::peripheral::SCB::sys_reset();
    }
    embassy_nrf::pac::POWER
        .gpregret()
        .write(|w| w.set_gpregret(magic));
    cortex_m::peripheral::SCB::sys_reset()
}

/// Switches `ble-s140` to the software RNG after the SoftDevice has reserved
/// the hardware RNG peripheral. The seed was captured before `S140` enable.
#[cfg(feature = "ble-s140")]
pub(crate) fn install_software_rng() {
    state::set_random(software_random);
}

/// Size of the shared heap used by `oximesh-node` and LittleFS.
///
/// Do not shrink this without measuring the BLE + LittleFS boot footprint.
/// The 64 KiB heap already boots; a 48 KiB experiment failed before USB came
/// up.
#[cfg(feature = "firmware")]
const HEAP_SIZE: usize = 64 * 1024;

#[cfg(feature = "firmware")]
static mut HEAP: [u8; HEAP_SIZE] = [0; HEAP_SIZE];

#[cfg(feature = "firmware")]
#[global_allocator]
static ALLOCATOR: linked_list_allocator::LockedHeap = linked_list_allocator::LockedHeap::empty();

/// Initializes the global allocator.
///
/// Must run before `state::init`, because the default NodeDB is boxed.
#[cfg(feature = "firmware")]
pub fn init_heap() {
    let heap = core::ptr::addr_of_mut!(HEAP) as *mut u8;
    // SAFETY: HEAP is a static array of HEAP_SIZE bytes used by nothing else, and
    // this runs once at boot before any allocation.
    unsafe {
        ALLOCATOR.lock().init(heap, HEAP_SIZE);
    }
}

/// Stable-symbol shim for the unstable `alloc_error_handler` attribute.
/// Returns `(used, total, free)` for the shared heap.
#[cfg(feature = "firmware")]
pub fn heap_stats() -> (usize, usize, usize) {
    let heap = ALLOCATOR.lock();
    (heap.used(), heap.size(), heap.free())
}

#[cfg(feature = "firmware")]
// SAFETY: linker-script symbols; only their addresses are taken, never read.
extern "C" {
    static __sdata: u8;
    static __sheap: u8;
    static _stack_start: u8;
}

#[cfg(feature = "firmware")]
const STACK_PATTERN: u32 = 0x5A5A_5A5A;
#[cfg(feature = "firmware")]
static STACK_BASE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(feature = "firmware")]
static STACK_TOP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(feature = "firmware")]
static STACK_PAINT_END: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Paints the unused part of the stack, arms the MPU stack guard at its low
/// end and records the RAM partitioning.
///
/// The region between `__sheap` and `_stack_start` is not a linker-allocated
/// stack object; it is free RAM that the downward-growing stack may use. We
/// paint everything below the current stack pointer (with an interrupt-safe
/// margin), then look for the lowest overwritten word later.
#[cfg(feature = "firmware")]
pub fn init_stack_guard() {
    use core::sync::atomic::Ordering;

    let base = core::ptr::addr_of!(__sheap) as usize;
    let top = core::ptr::addr_of!(_stack_start) as usize;
    let sdata = core::ptr::addr_of!(__sdata) as usize;

    cortex_m::interrupt::free(|_| {
        let sp = cortex_m::register::msp::read() as usize;
        let end = sp.saturating_sub(2048).max(base) & !3;
        let start = base & !3;
        let mut address = start;
        while address < end {
            // SAFETY: word-aligned addresses between the end of the statics and 2 KB below
            // the current stack pointer: unused stack RAM nothing else owns yet.
            unsafe {
                (address as *mut u32).write_volatile(STACK_PATTERN);
            }
            address += 4;
        }
        // The guard is painted with the rest; from here on it is read-only.
        let usable = arm_stack_guard(start, end).unwrap_or(start);
        STACK_BASE.store(usable as u32, Ordering::Relaxed);
        STACK_TOP.store(top as u32, Ordering::Relaxed);
        STACK_PAINT_END.store(end as u32, Ordering::Relaxed);
    });

    // The stack the firmware can use: above the guard.
    let stack_total = top.saturating_sub(STACK_BASE.load(Ordering::Relaxed) as usize);
    let heap_total = heap_stats().1;
    let static_used = base.saturating_sub(sdata).saturating_sub(heap_total);
    let s140_reserved = sdata.saturating_sub(0x2000_0000);
    let app_total = top.saturating_sub(sdata);
    state::set_ram_layout(static_used, stack_total, s140_reserved, app_total);
    state::set_stack_stats(0, stack_total);
}

/// The stack guard's size. `scripts/stack-depth.py` (`MPU_GUARD`) leaves
/// the same out of the stack it checks against.
#[cfg(feature = "firmware")]
const STACK_GUARD_SIZE: usize = 256;

/// Makes the lowest [`STACK_GUARD_SIZE`] bytes of the stack read-only with
/// the MPU (region 0), so an overflow faults at once instead of writing
/// over the statics below the stack. Returns where the usable stack starts,
/// or `None` if the guard does not fit below `paint_end`.
///
/// The write that reaches the guard is a MemManage fault. MemManage is not
/// enabled, so it escalates to HardFault, which `crash-capture` records
/// (PC and LR) before resetting. The MPU is off in the HardFault handler
/// (HFNMIENA clear), so the handler can push its frame into the guard. If
/// even that fails the core locks up, and the nRF52 resets with the reason
/// `LOCKUP`. Either way the node restarts instead of running on with
/// corrupted statics.
///
/// A single frame larger than the guard can jump over it; `cargo xtask
/// stack` lists the largest frames. The S140 keeps its own RAM safe with
/// the MWU and leaves the MPU to the application (Nordic's nRF5 SDK stack
/// guard uses it the same way).
#[cfg(feature = "firmware")]
fn arm_stack_guard(start: usize, paint_end: usize) -> Option<usize> {
    // The region's base must be aligned to its size.
    let guard = (start + STACK_GUARD_SIZE - 1) & !(STACK_GUARD_SIZE - 1);
    let usable = guard + STACK_GUARD_SIZE;
    if usable > paint_end {
        return None;
    }
    // RASR: execute never, read-only (AP 0b110), normal shareable cached
    // SRAM (TEX 0, S 1, C 1, B 0), size 2^(SIZE+1) bytes, enabled.
    const SIZE: u32 = STACK_GUARD_SIZE.trailing_zeros() - 1;
    const RASR: u32 = 1 << 28 | 0b110 << 24 | 1 << 18 | 1 << 17 | SIZE << 1 | 1;
    // CTRL: ENABLE and PRIVDEFENA (the default map everywhere else);
    // HFNMIENA clear (MPU off in HardFault and NMI).
    const CTRL: u32 = 1 | 1 << 2;
    // SAFETY: the MPU's own registers. Region 0 only covers the guard, the
    // stack's lowest bytes, at least 2 KB below the stack pointer now and
    // used by nothing; every other address keeps the default map.
    unsafe {
        let mpu = &*cortex_m::peripheral::MPU::PTR;
        if (mpu._type.read() >> 8) & 0xff == 0 {
            return None;
        }
        mpu.rnr.write(0);
        mpu.rbar.write(guard as u32);
        mpu.rasr.write(RASR);
        mpu.ctrl.write(CTRL);
    }
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
    Some(usable)
}

/// Returns the deepest stack use observed since [`init_stack_guard`].
#[cfg(feature = "firmware")]
pub fn stack_high_water() -> usize {
    use core::sync::atomic::Ordering;

    let base = STACK_BASE.load(Ordering::Relaxed) as usize;
    let top = STACK_TOP.load(Ordering::Relaxed) as usize;
    let end = STACK_PAINT_END.load(Ordering::Relaxed) as usize;
    if base == 0 || top == 0 || end == 0 {
        return 0;
    }

    let mut address = base;
    while address < end {
        // SAFETY: an aligned address inside the stack region painted at boot; reading
        // a word of RAM has no side effect.
        if unsafe { (address as *const u32).read_volatile() } != STACK_PATTERN {
            return top.saturating_sub(address);
        }
        address += 4;
    }
    top.saturating_sub(end)
}

/// Updates the RAM tab's stack high-water value.
#[cfg(feature = "firmware")]
#[embassy_executor::task]
pub async fn stack_task() {
    let total = (STACK_TOP.load(core::sync::atomic::Ordering::Relaxed) as usize)
        .saturating_sub(STACK_BASE.load(core::sync::atomic::Ordering::Relaxed) as usize);
    let mut logged = 0usize;
    let mut warned = false;
    loop {
        let high = stack_high_water();
        state::set_stack_stats(high, total);
        // Each new depth in the log, and a fault once the stack is nearly
        // full (the T1000-E, 2026-11-30: 49.7 of 51.7 KB). An overflow
        // itself faults at the MPU guard and resets the node.
        if high >= logged + 512 {
            logged = high;
            state::log(format_args!("stack: high water {high} of {total} bytes"));
        }
        if !warned && total > 0 && high * 10 >= total * 9 {
            warned = true;
            oximesh_node::faults::report(
                oximesh_node::faults::Subsystem::Boot,
                oximesh_node::faults::Health::Degraded,
                format_args!("stack {high} of {total} bytes used"),
            );
        }
        embassy_time::Timer::after(embassy_time::Duration::from_millis(500)).await;
    }
}

/// Samples heap usage forever.
///
/// This runs in all builds, including BLE builds where the SoftDevice owns
/// the TEMP peripheral and the temperature task is not started.
#[cfg(feature = "firmware")]
#[embassy_executor::task]
pub async fn heap_task() {
    let mut tick = 0u32;
    loop {
        let (used, total, free) = heap_stats();
        state::set_memory_stats(used, total, free);
        // With S140 the temperature task never starts (the SoftDevice owns
        // TEMP), so the die temperature is read here every 10 s.
        #[cfg(feature = "ble-s140")]
        if tick % 10 == 0 {
            if let Some(quarters) = die_temp_quarters() {
                state::set_cpu_temp_celsius((quarters * 10 / 4) as i16);
            }
        }
        tick = tick.wrapping_add(1);
        embassy_time::Timer::after(embassy_time::Duration::from_secs(1)).await;
    }
}

/// The die temperature in 0.25 °C steps, as C++ `getDieTemp`: from the
/// SoftDevice while it runs (it owns TEMP then), else from the TEMP
/// registers directly (nothing else uses them in an S140 build).
#[cfg(all(feature = "firmware", feature = "ble-s140"))]
fn die_temp_quarters() -> Option<i32> {
    use nrf_softdevice::raw;
    let mut enabled = 0u8;
    // SAFETY: a SoftDevice query (SVC) writing one byte to a local.
    unsafe { raw::sd_softdevice_is_enabled(&mut enabled) };
    if enabled != 0 {
        let mut quarters = 0i32;
        // SAFETY: the SoftDevice owns TEMP while enabled; this is its API for it.
        let result = unsafe { raw::sd_temp_get(&mut quarters) };
        return (result == raw::NRF_SUCCESS).then_some(quarters);
    }
    // TEMP: TASKS_START 0x000, EVENTS_DATARDY 0x100, TEMP 0x508 (0.25 °C).
    const TEMP: usize = 0x4000_C000;
    let reg = |offset: usize| (TEMP + offset) as *mut u32;
    // SAFETY: the TEMP peripheral's documented registers (nRF52840 PS 6.27), used
    // only here and only while the SoftDevice is off (checked above).
    unsafe {
        core::ptr::write_volatile(reg(0x100), 0);
        core::ptr::write_volatile(reg(0x000), 1);
        // A conversion takes about 36 µs; give up after ~1 ms.
        for _ in 0..64_000 {
            if core::ptr::read_volatile(reg(0x100)) != 0 {
                core::ptr::write_volatile(reg(0x100), 0);
                return Some(core::ptr::read_volatile(reg(0x508)) as i32);
            }
        }
    }
    None
}

/// Samples the chip temperature forever.
#[cfg(feature = "firmware")]
#[embassy_executor::task]
pub async fn system_task(mut temperature: embassy_nrf::temp::Temp<'static>) {
    loop {
        let celsius = temperature.read().await.to_num::<i16>();
        state::set_cpu_temp_celsius(celsius.saturating_mul(10));
        embassy_time::Timer::after(embassy_time::Duration::from_secs(10)).await;
    }
}

/// Stable-symbol shim for the unstable `alloc_error_handler` attribute.
#[cfg(feature = "firmware")]
#[no_mangle]
pub extern "C" fn __rust_alloc_error_handler(_size: usize, _align: usize) -> ! {
    defmt::panic!("allocation failed");
}

/// Tells `alloc` to call the handler above instead of an internal panic path.
#[cfg(feature = "firmware")]
#[no_mangle]
pub static __rust_alloc_error_handler_should_panic: u8 = 0;

#[cfg(test)]
mod tests {
    use littlefs_rust::{Config, Filesystem, MemoryBlockDevice};

    use super::PLATFORM;

    #[test]
    fn the_internal_filesystem_geometry_holds_prefs() {
        let config = Config {
            block_size: 4096,
            block_count: 7,
        };
        let mut device = MemoryBlockDevice::new_erased(config).expect("memory device");
        Filesystem::format_device(&mut device).expect("format");

        let mut fs = Filesystem::mount_device_mut(device).expect("mount");
        fs.create_dir("/prefs").expect("prefs dir");
        fs.write_file("/prefs/config.proto", b"oximesh")
            .expect("write");
        fs.sync().expect("sync");

        let device = fs.into_device();
        let fs = Filesystem::mount_device(&device).expect("remount");
        assert_eq!(
            fs.read_file("/prefs/config.proto").expect("read"),
            b"oximesh"
        );
    }

    #[test]
    fn the_platform_is_the_nrf52840() {
        assert_eq!(PLATFORM, "nrf52840");
    }
}

/// Breadcrumb markers around an interrupt's handlers: list `IsrEnter` before
/// them and `IsrExit` after them in `bind_interrupts!`.
#[cfg(feature = "firmware")]
pub mod isr_crumbs {
    use embassy_nrf::interrupt::typelevel::{Handler, Interrupt};
    use oximesh_node::breadcrumb::{isr_enter_code, isr_exit, Spot};

    /// Marks the interrupt `SPOT` as running.
    pub struct IsrEnter<const SPOT: u8>;

    impl<I: Interrupt, const SPOT: u8> Handler<I> for IsrEnter<SPOT> {
        // SAFETY: only records a number in the breadcrumbs; safe in any context.
        unsafe fn on_interrupt() {
            isr_enter_code(SPOT);
        }
    }

    /// Marks the interrupt as done.
    pub struct IsrExit;

    impl<I: Interrupt> Handler<I> for IsrExit {
        // SAFETY: only clears the breadcrumb; safe in any context.
        unsafe fn on_interrupt() {
            isr_exit();
        }
    }

    /// The radio's SPI.
    pub const SPIM: u8 = Spot::IsrSpim as u8;
    /// The GPS UART.
    pub const UARTE: u8 = Spot::IsrUarte as u8;
    /// USB.
    pub const USBD: u8 = Spot::IsrUsbd as u8;
    /// External flash.
    pub const QSPI: u8 = Spot::IsrQspi as u8;
    /// Battery ADC.
    pub const SAADC: u8 = Spot::IsrSaadc as u8;
    /// I2C.
    pub const TWIM: u8 = Spot::IsrTwim as u8;
    /// Die temperature.
    pub const TEMP: u8 = Spot::IsrTemp as u8;
}
