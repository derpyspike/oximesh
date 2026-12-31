// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! ESP32-S3 firmware support modules.

#![no_std]

extern crate alloc;

#[cfg(feature = "firmware")]
pub use oximesh_node::admin;

/// Shared blocking I2C bus used by the display and any sensor drivers.
#[cfg(feature = "firmware")]
pub type SharedI2c = critical_section::Mutex<
    core::cell::RefCell<esp_hal::i2c::master::I2c<'static, esp_hal::Blocking>>,
>;
/// The board's identity, radio settings and wiring, generated from
/// `boards/esp/<board>/board.toml` by `boards/codegen.rs`.
#[cfg(any(feature = "firmware", feature = "storage"))]
pub mod board {
    include!(concat!(env!("OUT_DIR"), "/board.rs"));
}
#[cfg(all(
    feature = "firmware",
    any(oximesh_pin = "battery_ctrl", oximesh_pin = "battery_ctrl_pca9535-p10")
))]
pub mod battery_task;
#[cfg(feature = "ble")]
pub mod ble_task;
#[cfg(feature = "firmware")]
pub mod cpu_clock;
#[cfg(feature = "firmware")]
pub mod crash;
#[cfg(feature = "firmware")]
pub mod display_task;
#[cfg(all(feature = "firmware", oximesh_frontend = "station-g3"))]
pub mod g3;
#[cfg(feature = "firmware")]
pub mod gpio;
#[cfg(all(
    feature = "firmware",
    feature = "module-position-gps",
    oximesh_pin = "gps_rx"
))]
pub mod gps_task;
#[cfg(feature = "firmware")]
pub mod heap;
#[cfg(feature = "firmware")]
pub mod ota;
#[cfg(any(
    test,
    all(feature = "firmware", oximesh_pin = "radio_reset_pca9535-p13")
))]
pub mod pca9535;
#[cfg(feature = "firmware")]
pub mod phone_task;
#[cfg(all(
    feature = "firmware",
    any(feature = "sensor-bme280", feature = "sensor-ina")
))]
pub mod sensor_task;
#[cfg(feature = "firmware")]
pub mod sleep_task;
#[cfg(all(feature = "firmware", oximesh_pin = "led_power"))]
pub mod status_led;
#[cfg(feature = "firmware")]
pub mod system_task;
#[cfg(feature = "firmware")]
pub mod temp;
#[cfg(feature = "firmware")]
pub mod watchdog;
#[cfg(feature = "firmware")]
pub use oximesh_node::radio_task;
#[cfg(feature = "firmware")]
pub use oximesh_node::state;
#[cfg(feature = "storage")]
pub mod oxi_backup;
#[cfg(feature = "module-serial")]
pub mod serial_task;
#[cfg(feature = "storage")]
pub mod storage;
#[cfg(feature = "storage")]
pub mod storage_task;
#[cfg(feature = "wifi")]
pub mod wifi_task;

#[cfg(feature = "firmware")]
// SAFETY: linker-script symbols; only their addresses are taken (the stack
// guard word is never written).
extern "C" {
    static _data_start: u8;
    static _bss_end: u8;
    static _stack_end: u8;
    static _stack_start: u8;
    /// esp-hal's stack canary, `_stack_end + STACK_GUARD_OFFSET`. esp-hal arms
    /// a hardware write watchpoint on it, so it must never be painted.
    static __stack_chk_guard: u32;
}

#[cfg(feature = "firmware")]
const STACK_PATTERN: u32 = 0x5A5A_5A5A;
#[cfg(feature = "firmware")]
static STACK_BASE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(feature = "firmware")]
static STACK_TOP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(feature = "firmware")]
static STACK_PAINT_END: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Paints the unused ESP32 main stack and records the tracked RAM layout.
#[cfg(feature = "firmware")]
pub fn init_stack_guard() {
    use core::sync::atomic::Ordering;

    let base = core::ptr::addr_of!(_stack_end) as usize;
    let top = core::ptr::addr_of!(_stack_start) as usize;
    let sp = esp_hal::xtensa_lx::get_stack_pointer() as usize;
    // Paint only above esp-hal's stack guard word. Writing the guard trips its
    // debug watchpoint, the panic handler resets, and the board boot-loops
    // before printing anything. Reaching the guard is already a stack
    // overflow that esp-hal reports, so the few bytes below it need no paint.
    let guard = core::ptr::addr_of!(__stack_chk_guard) as usize;
    let paint_floor = if (base..top).contains(&guard) {
        guard + 4
    } else {
        base
    };

    let start = (paint_floor + 3) & !3;
    STACK_BASE.store(start as u32, Ordering::Relaxed);
    STACK_TOP.store(top as u32, Ordering::Relaxed);
    paint_stack_below(sp.saturating_sub(2048));

    let static_used = (core::ptr::addr_of!(_bss_end) as usize)
        .saturating_sub(core::ptr::addr_of!(_data_start) as usize);
    let stack_total = top.saturating_sub(base);
    let heap_total = heap::internal().1;
    let app_total = static_used
        .saturating_add(stack_total)
        .saturating_add(heap_total);
    state::set_ram_layout(static_used, stack_total, 0, app_total);
    state::set_stack_stats(0, stack_total);
}

/// Paints the stack from its floor up to `limit` (an address below the
/// current stack pointer) and makes that the measured region.
#[cfg(feature = "firmware")]
fn paint_stack_below(limit: usize) {
    use core::sync::atomic::Ordering;

    let start = STACK_BASE.load(Ordering::Relaxed) as usize;
    critical_section::with(|_| {
        let end = limit.max(start) & !3;
        let mut address = start;
        while address < end {
            // SAFETY: aligned words between the stack's end and `limit`, below the
            // running stack and above the guard word, inside a critical section.
            unsafe {
                (address as *mut u32).write_volatile(STACK_PATTERN);
            }
            address += 4;
        }
        STACK_PAINT_END.store(end as u32, Ordering::Relaxed);
    });
}

/// Call once boot is finished: logs the deepest stack use of boot, then
/// repaints the stack so the high-water mark shows use while running
/// (boot is the deepest call chain and would hide it).
#[cfg(feature = "firmware")]
pub fn stack_boot_done() {
    use core::sync::atomic::Ordering;

    let total = (STACK_TOP.load(Ordering::Relaxed) as usize)
        .saturating_sub(STACK_BASE.load(Ordering::Relaxed) as usize);
    esp_println::println!("stack: boot used {} of {} bytes", stack_high_water(), total);
    let sp = esp_hal::xtensa_lx::get_stack_pointer() as usize;
    paint_stack_below(sp.saturating_sub(256));
}

/// Returns the deepest ESP32 stack use observed since the stack was last
/// painted ([`init_stack_guard`], then [`stack_boot_done`]).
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
        // SAFETY: an aligned word inside the painted stack region; reading RAM has
        // no side effect.
        if unsafe { (address as *const u32).read_volatile() } != STACK_PATTERN {
            return top.saturating_sub(address);
        }
        address += 4;
    }
    top.saturating_sub(end)
}

/// Updates the ESP32 RAM tab's stack high-water value.
#[cfg(feature = "firmware")]
#[embassy_executor::task]
pub async fn stack_task() {
    let total = (STACK_TOP.load(core::sync::atomic::Ordering::Relaxed) as usize)
        .saturating_sub(STACK_BASE.load(core::sync::atomic::Ordering::Relaxed) as usize);
    loop {
        state::set_stack_stats(stack_high_water(), total);
        embassy_time::Timer::after(embassy_time::Duration::from_secs(2)).await;
    }
}

/// Installs the ESP32 clock and logger used by the shared node state.
#[cfg(feature = "firmware")]
pub fn init_state_platform() {
    oximesh_node::state::set_clock(|| {
        esp_hal::time::Instant::now()
            .duration_since_epoch()
            .as_millis() as u32
    });
    oximesh_node::state::set_logger(|args| esp_println::println!("{}", args));
    oximesh_node::state::set_random(|bytes| esp_hal::rng::Rng::new().read(bytes));
    let mac = esp_hal::efuse::base_mac_address();
    oximesh_node::state::set_device_id(mac.as_bytes());
    let mac = mac.as_bytes();
    oximesh_node::state::set_mac_suffix(u16::from_be_bytes([mac[4], mac[5]]));
    oximesh_node::state::set_reset(|| esp_hal::system::software_reset());
    oximesh_node::state::set_dfu(|| {
        // ESP32-S3 RTC_CNTL.OPTION1.FORCE_DOWNLOAD_BOOT at 0x6000_812C.
        let option1 = 0x6000_812c as *mut u32;
        // SAFETY: RTC_CNTL_OPTION1_REG (ESP32-S3 TRM): bit 0 forces download boot;
        // a software reset follows at once.
        unsafe {
            option1.write_volatile(option1.read_volatile() | 1);
        }
        esp_hal::system::software_reset()
    });
    oximesh_node::state::set_ota_hooks(ota::HOOKS);
    #[cfg(feature = "radio-ota")]
    oximesh_node::ota_update::set_slot_hooks(ota::SLOT_HOOKS);
    oximesh_node::state::set_board_info(board_info());
    oximesh_node::state::set_boot_reason(reset_reason());
    oximesh_node::state::set_cpu_clock_hooks(oximesh_node::state::CpuClockHooks {
        read: cpu_clock::read,
        set: cpu_clock::set,
    });
}

/// Board and build facts for `HW` and `COMPILATION`.
///
/// The C++ PlatformIO env and the TCXO come from the board manifest.
#[cfg(feature = "firmware")]
fn board_info() -> oximesh_node::state::BoardInfo {
    let built = env!("OT_BUILD_TIME");
    oximesh_node::state::BoardInfo {
        env: board::CPP_ENV,
        arch: "esp32",
        mcu: "ESP32",
        radio: board::RADIO_CHIP,
        radio_tcxo: board::RADIO_TCXO_MV != 0,
        build_date: built.get(..10).unwrap_or(built),
        hw_model: board::HW_MODEL.0,
        flags: &[
            (cfg!(feature = "wifi"), "WIFI"),
            (cfg!(feature = "ble"), "BLE"),
            (cfg!(feature = "module-environment-telemetry"), "ENV"),
            (cfg!(feature = "module-power-telemetry"), "POWER"),
            (cfg!(feature = "module-neighbor-info"), "NEIGHBOR"),
            (cfg!(feature = "module-status-message"), "STATUS"),
            (cfg!(feature = "module-external-notification"), "EXTNOTIF"),
            (cfg!(feature = "module-detection-sensor"), "DETECT"),
            (cfg!(feature = "module-canned-message"), "CANNED"),
            (cfg!(feature = "module-serial"), "SERIAL"),
            (cfg!(feature = "module-remote-hardware"), "REMOTEHW"),
            (cfg!(feature = "module-mesh-beacon"), "BEACON"),
            (cfg!(feature = "radio-ota"), "RADIOOTA"),
            (cfg!(feature = "oxicore-repeater-admin"), "REPEATERADMIN"),
            (cfg!(feature = "oxicore-room-server"), "ROOMSERVER"),
            (cfg!(feature = "module-key-verification"), "KEYVERIFY"),
            (cfg!(feature = "module-tak"), "TAK"),
            (cfg!(feature = "module-store-forward"), "SF"),
            (cfg!(feature = "module-traffic-management"), "TM"),
            (cfg!(feature = "module-hop-scaling"), "HOPSCALE"),
            (cfg!(feature = "persona-oxicore"), "OXICORE"),
            (cfg!(feature = "persona-rnode"), "RNODE"),
            (cfg!(feature = "jenwan"), "JENWAN"),
            (cfg!(feature = "jentag"), "JENTAG"),
            (cfg!(feature = "ip-modem"), "IPMODEM"),
        ],
    }
}

/// The reset cause in C++ `getResetReason` wording, which follows ESP-IDF's
/// `esp_reset_reason` mapping of the SoC reset reasons. ESP-IDF tells a panic
/// from a plain software reset with a flag its panic handler leaves behind;
/// OxiMesh has no such flag, so both read as `SOFTWARE`.
#[cfg(feature = "firmware")]
fn reset_reason() -> &'static str {
    use esp_hal::rtc_cntl::SocResetReason as Soc;
    match esp_hal::rtc_cntl::reset_reason(esp_hal::system::Cpu::ProCpu) {
        Some(Soc::ChipPowerOn) => "POWER_ON",
        Some(Soc::CoreSw | Soc::CpuSw) => "SOFTWARE",
        Some(Soc::CoreDeepSleep) => "DEEP_SLEEP",
        Some(Soc::CoreMwdt0 | Soc::CpuMwdt0) => "TASK_WDT",
        Some(Soc::CoreMwdt1 | Soc::CpuMwdt1) => "INT_WDT",
        Some(Soc::CoreRtcWdt | Soc::CpuRtcWdt | Soc::SysRtcWdt | Soc::SysSuperWdt) => "WDT",
        Some(Soc::SysBrownOut) => "BROWNOUT",
        _ => "UNKNOWN",
    }
}

/// Logs through the phone-safe console helper.
#[macro_export]
macro_rules! logln {
    ($($arg:tt)*) => {
        $crate::state::log(core::format_args!($($arg)*))
    };
}
