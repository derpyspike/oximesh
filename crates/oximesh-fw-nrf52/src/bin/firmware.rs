//! nRF52840 firmware: USB phone API, radio owner and `/prefs` persistence.
//!
//! Both supported boards are headless in this slice. The display, GPS and
//! SoftDevice BLE transport are added after the shared runtime is proven on
//! USB serial and the SX1262.

#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_nrf::nvmc::Nvmc;
#[cfg(any(oximesh_pin = "i2c_oled_sda", oximesh_pin = "i2c_sensors_sda"))]
use embassy_nrf::twim;
use embassy_nrf::{bind_interrupts, peripherals, saadc, spim, uarte};
use embassy_time::{Delay, Duration, Timer};
use oximesh_fw_nrf52::isr_crumbs::{self, IsrEnter, IsrExit};
use oximesh_fw_nrf52::logln;
use oximesh_fw_nrf52::phone_task;
use oximesh_fw_nrf52::state::{self, SaveRequest};
use oximesh_fw_nrf52::storage::{storage_task, Storage};
use oximesh_module::ModuleBus;
use oximesh_node::defaults;
use oximesh_proto::meshtastic::HardwareModel;
use oximesh_radio::Radio;
use oximesh_radio_sx126x::lora_support::GenericSx126xInterfaceVariant;
use oximesh_radio_sx126x::MeshtasticRadio;

#[cfg(feature = "ble")]
use embassy_nrf::rng::Rng;
#[cfg(feature = "ble")]
use nrf_sdc::mpsl::{raw as mpsl_raw, MultiprotocolServiceLayer, Peripherals as MpslPeripherals};
#[cfg(feature = "ble")]
use nrf_sdc::{self as sdc, Peripherals as SdcPeripherals};

#[cfg(feature = "boot-delay")]
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
#[cfg(feature = "boot-delay")]
use embassy_sync::channel::Channel;

// The boot trace's build header (`boot-delay` builds).
#[cfg(feature = "boot-delay")]
const BUILD_VERSION: &str = concat!("OxiMesh ", env!("CARGO_PKG_VERSION"));
#[cfg(feature = "boot-delay")]
const BUILD_COMMIT: &str = concat!("commit ", env!("OT_GIT_COMMIT"));
#[cfg(feature = "boot-delay")]
const BUILD_TIME: &str = concat!("built ", env!("OT_BUILD_TIME"));
#[cfg(feature = "boot-delay")]
const BUILD_REPO: &str = concat!("repo ", env!("OT_GIT_REPO"));
#[cfg(feature = "boot-delay")]
const BUILD_BOARD: &str = concat!("board ", env!("OT_BOARD_NAME"));

use defmt_rtt as _;
#[cfg(not(any(feature = "panic-led", feature = "crash-capture")))]
use panic_probe as _;

// The board's pins, radio settings and identity, generated from
// boards/nrf/<board>/board.toml by boards/codegen.rs.
mod board {
    include!(concat!(env!("OUT_DIR"), "/board.rs"));
    pub(crate) use board_pin;
    pub(crate) use hold_pins;
}
use board::board_pin;
use oximesh_fw_nrf52::boot_phase::Phase;

/// The chip the boot probe found (boards with `kind = "auto"`).
#[cfg(oximesh_radio = "auto")]
static PROBED_CHIP: critical_section::Mutex<
    core::cell::Cell<Option<oximesh_radio_sx126x::any::Chip>>,
> = critical_section::Mutex::new(core::cell::Cell::new(None));

use oximesh_fw_nrf52::feed_watchdog;

/// Blinks the user LED forever: 5 blinks for a panic, 10 for a HardFault.
///
/// Both candidate Wio LED pins are driven because the variant files disagree.
#[cfg(feature = "panic-led")]
fn led_pattern(blinks: u32) -> ! {
    use embassy_nrf::gpio::{Level, Output, OutputDrive};

    cortex_m::interrupt::disable();
    // SAFETY: the panic path, with interrupts off and no return: nothing else
    // runs again, so taking the peripherals a second time cannot conflict.
    let p = unsafe { embassy_nrf::Peripherals::steal() };
    // The board's LED, and on the Wio the other C++ LED candidate too.
    let off = if board::LED_ACTIVE_LOW {
        Level::High
    } else {
        Level::Low
    };
    let mut first = Output::new(board_pin!(p, led), off, OutputDrive::Standard);
    #[cfg(oximesh_pin = "led_power")]
    let mut second = Some(Output::new(
        board_pin!(p, led_power),
        off,
        OutputDrive::Standard,
    ));
    #[cfg(not(oximesh_pin = "led_power"))]
    let mut second: Option<Output<'_>> = None;
    let pause = |cycles: u32| {
        feed_watchdog();
        cortex_m::asm::delay(cycles);
    };
    loop {
        for _ in 0..blinks {
            first.toggle();
            if let Some(second) = second.as_mut() {
                second.toggle();
            }
            pause(16_000_000);
            first.toggle();
            if let Some(second) = second.as_mut() {
                second.toggle();
            }
            pause(16_000_000);
        }
        pause(64_000_000);
    }
}

/// Ends a crashed run: blink with `panic-led`, otherwise reset so the next
/// boot can report the record written by `crash-capture`.
#[cfg(any(feature = "panic-led", feature = "crash-capture"))]
fn crash_exit(blinks: u32) -> ! {
    #[cfg(feature = "panic-led")]
    led_pattern(blinks);
    #[cfg(not(feature = "panic-led"))]
    {
        let _ = blinks;
        cortex_m::peripheral::SCB::sys_reset()
    }
}

#[cfg(any(feature = "panic-led", feature = "crash-capture"))]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    #[cfg(feature = "crash-capture")]
    oximesh_fw_nrf52::crash::record_panic(info);
    #[cfg(not(feature = "crash-capture"))]
    let _ = info;
    crash_exit(5)
}

#[cfg(any(feature = "panic-led", feature = "crash-capture"))]
#[cortex_m_rt::exception]
// SAFETY: cortex-m-rt calls this with the stacked frame; it only records the
// PC/LR and resets.
unsafe fn HardFault(frame: &cortex_m_rt::ExceptionFrame) -> ! {
    #[cfg(feature = "crash-capture")]
    oximesh_fw_nrf52::crash::record_hard_fault(frame.pc(), frame.lr());
    #[cfg(not(feature = "crash-capture"))]
    let _ = frame;
    crash_exit(10)
}

// WDT interrupt trampoline. The nRF52 watchdog raises it shortly before the
// reset; the trampoline passes the interrupted stack pointer to wdt_capture.
#[cfg(feature = "crash-capture")]
core::arch::global_asm!(
    ".section .text.oximesh_wdt, \"ax\", %progbits",
    ".global WDT",
    ".type WDT, %function",
    ".thumb_func",
    "WDT:",
    "mov r0, lr",
    "movs r1, #4",
    "tst r0, r1",
    "bne 0f",
    "mrs r0, MSP",
    "b {capture}",
    "0:",
    "mrs r0, PSP",
    "b {capture}",
    ".size WDT, . - WDT",
    capture = sym wdt_capture,
);

/// Saves the interrupted PC and LR, then waits for the watchdog reset.
#[cfg(feature = "crash-capture")]
extern "C" fn wdt_capture(frame: *const u32) -> ! {
    // SAFETY: the WDT handler (asm above) passes the exception frame's address;
    // words 5 and 6 of a Cortex-M frame are LR and PC.
    let (lr, pc) = unsafe { (frame.add(5).read(), frame.add(6).read()) };
    // First the two words that surely land before the reset (~60 µs).
    oximesh_node::breadcrumb::watchdog(pc, lr);
    oximesh_fw_nrf52::crash::record_watchdog(pc, lr);
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(feature = "crash-capture")]
const WATCHDOG_TICKS: u32 = 8 * 32_768;

#[cfg(feature = "crash-capture")]
fn start_watchdog() {
    use embassy_nrf::interrupt::typelevel::{Interrupt as _, WDT};
    use embassy_nrf::interrupt::Priority;
    use embassy_nrf::wdt::{HaltConfig, SleepConfig};

    // S140 reserves priorities 0, 1 and 4. Until the SoftDevice starts, P1
    // is free: there the watchdog interrupt preempts every P2 handler, so an
    // early-boot hang in one still leaves a hang record. `ble_s140::enable`
    // moves it to P2 first (sd_softdevice_enable refuses an app IRQ at P1).
    #[cfg(feature = "ble-s140")]
    WDT::set_priority(Priority::P1);
    #[cfg(not(feature = "ble-s140"))]
    WDT::set_priority(Priority::P2);

    let wdt = embassy_nrf::pac::WDT;
    let running = wdt.runstatus().read().runstatus();
    if !running {
        wdt.config().write(|w| {
            w.set_sleep(SleepConfig::Run);
            w.set_halt(HaltConfig::Run);
        });
        wdt.crv().write_value(WATCHDOG_TICKS);
        wdt.rren().write_value(embassy_nrf::pac::wdt::regs::Rren(1));
    }
    wdt.intenset().write(|w| w.set_timeout(true));

    let irq = embassy_nrf::interrupt::Interrupt::WDT as usize;
    // SAFETY: setting one ISER bit enables only the WDT interrupt, whose handler
    // is defined above; done once at boot.
    unsafe {
        (*cortex_m::peripheral::NVIC::PTR).iser[irq / 32].write(1 << (irq % 32));
    }

    if !running {
        wdt.tasks_start().write_value(1);
    }
}

#[cfg(feature = "crash-capture")]
const SAFE_MODE_STREAK: u32 = 3;
#[cfg(feature = "crash-capture")]
const HEALTHY_UPTIME_SECS: u32 = 60;
#[cfg(feature = "crash-capture")]
static SAFE_MODE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Board and build facts for `HW` and `COMPILATION`, with the C++
/// PlatformIO env name from the board manifest.
fn board_info() -> state::BoardInfo {
    let built = env!("OT_BUILD_TIME");
    state::BoardInfo {
        env: board::CPP_ENV,
        arch: "nrf52",
        mcu: "nRF52840",
        radio: board::RADIO_CHIP,
        radio_tcxo: board::RADIO_TCXO_MV != 0,
        build_date: built.get(..10).unwrap_or(built),
        hw_model: board::HW_MODEL.0,
        flags: &[
            (cfg!(feature = "ble-s140"), "BLE"),
            (cfg!(feature = "crash-capture"), "CRASH"),
            (cfg!(feature = "module-position-gps"), "GPS"),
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
            (cfg!(feature = "oxicore-repeater-admin"), "REPEATERADMIN"),
            (cfg!(feature = "module-key-verification"), "KEYVERIFY"),
            (cfg!(feature = "module-tak"), "TAK"),
            (cfg!(feature = "module-store-forward"), "SF"),
            (cfg!(feature = "module-traffic-management"), "TM"),
            (cfg!(feature = "module-hop-scaling"), "HOPSCALE"),
            (cfg!(feature = "persona-oxicore"), "OXICORE"),
        ],
    }
}

/// The previous run's breadcrumbs (normal code, interrupt), `u16::MAX`
/// when it left none.
static PREVIOUS_CRUMBS: core::sync::atomic::AtomicU16 =
    core::sync::atomic::AtomicU16::new(u16::MAX);
/// PC and LR the previous run's watchdog interrupt found (0: none).
static WDT_PC: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static WDT_LR: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[cfg(feature = "crash-capture")]
fn report_previous_run(spawner: Spawner, reason: &'static str) {
    use core::fmt::Write as _;
    use oximesh_fw_nrf52::crash::{self, Kind};

    static SUMMARY: static_cell::StaticCell<heapless::String<120>> = static_cell::StaticCell::new();
    static MESSAGE: static_cell::StaticCell<
        heapless::String<{ oximesh_fw_nrf52::crash::MESSAGE_LEN }>,
    > = static_cell::StaticCell::new();

    // A watchdog record cut short by the reset reads as none; the PC/LR the
    // interrupt saved first in the breadcrumbs stand in for it.
    let previous = crash::take().or_else(|| {
        let pc = WDT_PC.load(core::sync::atomic::Ordering::Relaxed);
        (reason == "WDT" && pc != 0).then(|| crash::Report {
            kind: Kind::Watchdog,
            pc,
            lr: WDT_LR.load(core::sync::atomic::Ordering::Relaxed),
            message: heapless::String::new(),
        })
    });
    let abnormal = previous.is_some() || matches!(reason, "WDT" | "LOCKUP");
    let safe_mode = crash::note_boot(abnormal) >= SAFE_MODE_STREAK;
    if safe_mode {
        SAFE_MODE.store(true, core::sync::atomic::Ordering::Relaxed);
    }

    let mut text = heapless::String::<120>::new();
    match &previous {
        Some(report) if report.kind == Kind::Panic => {
            let _ = write!(text, "boot: reset={reason} after panic:");
        }
        Some(report) => {
            let what = if report.kind == Kind::HardFault {
                "HardFault"
            } else {
                "hang"
            };
            let _ = write!(
                text,
                "boot: reset={reason} {what} pc=0x{:08X} lr=0x{:08X}",
                report.pc, report.lr
            );
        }
        None if reason == "WDT" => {
            let _ = write!(text, "boot: reset=watchdog, no hang record");
            // Where it was all the same (oximesh_node::breadcrumb).
            let crumbs = PREVIOUS_CRUMBS.load(core::sync::atomic::Ordering::Relaxed);
            if crumbs != u16::MAX {
                // Numbers: oximesh_node::breadcrumb::Spot.
                let [task, isr] = crumbs.to_be_bytes();
                let _ = write!(text, "; last={task} isr={isr}");
            }
        }
        None => {
            let _ = write!(text, "boot: reset={reason}");
        }
    }
    let stored: &'static heapless::String<120> = SUMMARY.init(text);
    let summary = stored.as_str();
    let message: &'static str = match previous {
        Some(report) => {
            let stored: &'static heapless::String<{ oximesh_fw_nrf52::crash::MESSAGE_LEN }> =
                MESSAGE.init(report.message);
            stored.as_str()
        }
        None => "",
    };

    logln!("{}", summary);
    trace(summary);
    if !message.is_empty() {
        logln!("crash: {}", message);
    }
    let mut start_m = 0;
    while start_m < message.len() {
        let end = (start_m + 60).min(message.len());
        trace(&message[start_m..end]);
        start_m = end;
    }
    if safe_mode {
        oximesh_node::faults::report(
            oximesh_node::faults::Subsystem::Boot,
            oximesh_node::faults::Health::Degraded,
            format_args!("safe mode after repeated crashes; radio skipped"),
        );
        trace("boot: safe mode, radio skipped after repeated crashes");
    }
    if abnormal {
        spawner.spawn(phone_report_task(summary, message, safe_mode).expect("boot report task"));
    }
}

#[cfg(feature = "crash-capture")]
#[embassy_executor::task]
async fn phone_report_task(summary: &'static str, message: &'static str, safe_mode: bool) {
    while !state::phone_streaming() {
        Timer::after(Duration::from_secs(2)).await;
    }
    state::queue_log(summary);
    let mut start = 0;
    while start < message.len() {
        let end = (start + 60).min(message.len());
        Timer::after(Duration::from_millis(200)).await;
        state::queue_log(&message[start..end]);
        start = end;
    }
    if safe_mode {
        Timer::after(Duration::from_millis(200)).await;
        state::queue_log("boot: safe mode, radio skipped");
    }
}

bind_interrupts!(struct Irqs {
    SPIM3 => IsrEnter<{ isr_crumbs::SPIM }>, spim::InterruptHandler<peripherals::SPI3>, IsrExit;
});

bind_interrupts!(struct TempIrqs {
    TEMP => embassy_nrf::temp::InterruptHandler;
});

bind_interrupts!(struct UartIrqs {
    UARTE0 => IsrEnter<{ isr_crumbs::UARTE }>, uarte::InterruptHandler<peripherals::UARTE0>, IsrExit;
});

#[cfg(oximesh_pin = "i2c_oled_sda")]
bind_interrupts!(struct DisplayIrqs {
    TWISPI0 => IsrEnter<{ isr_crumbs::TWIM }>, twim::InterruptHandler<peripherals::TWISPI0>, IsrExit;
});

// The sensor bus on a board without a screen on TWISPI0 (the X1).
#[cfg(all(oximesh_pin = "i2c_sensors_sda", not(oximesh_pin = "i2c_oled_sda")))]
bind_interrupts!(struct SensorIrqs {
    TWISPI0 => IsrEnter<{ isr_crumbs::TWIM }>, twim::InterruptHandler<peripherals::TWISPI0>, IsrExit;
});

#[cfg(oximesh_pin = "qspi_sck")]
bind_interrupts!(struct QspiIrqs {
    QSPI => IsrEnter<{ isr_crumbs::QSPI }>, embassy_nrf::qspi::InterruptHandler<peripherals::QSPI>, IsrExit;
});

#[cfg(oximesh_pin = "battery")]
bind_interrupts!(struct SaadcIrqs {
    SAADC => IsrEnter<{ isr_crumbs::SAADC }>, embassy_nrf::saadc::InterruptHandler, IsrExit;
});

#[cfg(feature = "ble")]
bind_interrupts!(struct BleIrqs {
    EGU0_SWI0 => nrf_sdc::mpsl::LowPrioInterruptHandler;
    CLOCK_POWER => nrf_sdc::mpsl::ClockInterruptHandler;
    RADIO => nrf_sdc::mpsl::HighPrioInterruptHandler;
    TIMER0 => nrf_sdc::mpsl::HighPrioInterruptHandler;
    RTC0 => nrf_sdc::mpsl::HighPrioInterruptHandler;
});

#[embassy_executor::main]
#[allow(unreachable_code)]
async fn main(spawner: Spawner) {
    // Before storage makes any default config (its gps_mode).
    oximesh_node::defaults::set_board_has_gps(
        board::HAS_GPS && cfg!(feature = "module-position-gps"),
    );
    oximesh_node::defaults::set_board_has_screen(board::HAS_SCREEN);
    // What OxiRNode answers about this device (RNode_Firmware values).
    #[cfg(feature = "persona-rnode")]
    oximesh_node::rnode::init(oximesh_rnode::host::Device {
        platform: oximesh_rnode::host::PLATFORM_NRF52,
        mcu: oximesh_rnode::host::MCU_NRF52840,
        board: oximesh_rnode::host::BOARD_GENERIC_NRF52,
        max_tx_power: board::RADIO_MAX_POWER.max(0) as u8,
    });
    // Before any task can leave new ones.
    if let Some(left) = oximesh_node::breadcrumb::take() {
        PREVIOUS_CRUMBS.store(
            u16::from_be_bytes([left.task, left.isr]),
            core::sync::atomic::Ordering::Relaxed,
        );
        if let Some((pc, lr)) = left.watchdog {
            WDT_PC.store(pc, core::sync::atomic::Ordering::Relaxed);
            WDT_LR.store(lr, core::sync::atomic::Ordering::Relaxed);
        }
    }
    let mut nrf_config = embassy_nrf::config::Config::default();
    // The 32.768 kHz crystal from the start, as C++ (the Adafruit core's
    // init() for USE_LFXO, which every S140 board here is). Embassy's default
    // is the RC oscillator; sd_softdevice_enable (crystal, ble_s140::enable)
    // then switches the running clock to the crystal and waits for it with
    // interrupts off. On a cold boot that took over 8 s on the X1, and the
    // watchdog reset the node (pc in sd_softdevice_enable, 2026-12-01).
    // Embassy waits for the crystal here, before the watchdog starts.
    #[cfg(feature = "ble-s140")]
    {
        nrf_config.lfclk_source = embassy_nrf::config::LfclkSource::ExternalXtal;
    }
    #[cfg(any(feature = "ble", feature = "ble-s140"))]
    {
        // S140/MPSL own priority 0 (and S140 also reserves 1 and 4). Set the
        // embassy-level priorities before the drivers enable their IRQs.
        nrf_config.gpiote_interrupt_priority = embassy_nrf::interrupt::Priority::P2;
        nrf_config.time_interrupt_priority = embassy_nrf::interrupt::Priority::P2;
    }
    let p = embassy_nrf::init(nrf_config);
    #[cfg(any(feature = "ble", feature = "ble-s140"))]
    {
        use embassy_nrf::interrupt::typelevel::Interrupt as _;
        use embassy_nrf::interrupt::typelevel::{
            GPIOTE, QSPI, RTC1, SAADC, SPIM3, TEMP, TWISPI0, UARTE0, USBD,
        };
        use embassy_nrf::interrupt::Priority;
        // Every interrupt we bind must be off the SoftDevice's levels (0, 1,
        // 4) before it starts, or sd_softdevice_enable refuses: the Wio's
        // external-flash task enabled QSPI at the default P0 and the node
        // boot-looped.
        QSPI::set_priority(Priority::P2);
        TEMP::set_priority(Priority::P2);
        GPIOTE::set_priority(Priority::P2);
        RTC1::set_priority(Priority::P2);
        SAADC::set_priority(Priority::P2);
        SPIM3::set_priority(Priority::P2);
        TWISPI0::set_priority(Priority::P2);
        UARTE0::set_priority(Priority::P2);
        USBD::set_priority(Priority::P2);
    }

    #[cfg(feature = "busy-led-smoke")]
    {
        use embassy_nrf::gpio::{Level, Output, OutputDrive};

        let _ = &spawner;
        let mut led = Output::new(p.P1_01, Level::Low, OutputDrive::Standard);
        loop {
            led.toggle();
            cortex_m::asm::delay(32_000_000);
        }
    }

    #[cfg(feature = "led-smoke")]
    {
        use embassy_nrf::gpio::{Level, Output, OutputDrive};

        // P1.01 is the C++ digital-pin-map LED; P1.15 is the comment in
        // variant.h. P1.01 gives a slow 1 Hz square wave; P1.15 gives a fast
        // 5 Hz square wave, so the working pin is obvious on the board.
        let _ = &spawner;
        let mut slow = Output::new(p.P1_01, Level::Low, OutputDrive::Standard);
        let mut fast = Output::new(p.P1_15, Level::Low, OutputDrive::Standard);
        let mut tick = 0u32;
        loop {
            if tick % 20 == 0 {
                slow.toggle();
            }
            if tick % 2 == 0 {
                fast.toggle();
            }
            tick = tick.wrapping_add(1);
            Timer::after(Duration::from_millis(50)).await;
        }
    }

    #[cfg(feature = "fs-restore")]
    {
        let restored = restore_fs_image(p.NVMC);
        let (usb, cdc) = phone_task::build(p.USBD);
        spawner.spawn(phone_task::usb_device_task(usb).expect("USB task"));
        spawner.spawn(fs_restore_reporter(cdc, restored).expect("fs restore reporter"));
        loop {
            Timer::after(Duration::from_secs(1)).await;
        }
    }

    #[cfg(feature = "fs-dump")]
    {
        let (usb, cdc) = phone_task::build(p.USBD);
        spawner.spawn(phone_task::usb_device_task(usb).expect("USB task"));
        spawner.spawn(fs_dump_writer(cdc).expect("fs dump writer"));
        loop {
            Timer::after(Duration::from_secs(1)).await;
        }
    }

    #[cfg(feature = "usb-smoke")]
    {
        let (usb, cdc) = phone_task::build(p.USBD);
        spawner.spawn(phone_task::usb_device_task(usb).expect("USB smoke task"));
        spawner.spawn(usb_smoke_writer(cdc).expect("USB smoke writer"));
        loop {
            Timer::after(Duration::from_secs(1)).await;
        }
    }

    oximesh_fw_nrf52::init_heap();
    oximesh_fw_nrf52::init_state_platform();
    oximesh_fw_nrf52::init_stack_guard();
    state::set_trace_sink(trace);
    #[cfg(feature = "crash-capture")]
    start_watchdog();
    spawner.spawn(wdt_feed_task().expect("watchdog feed task"));
    spawner.spawn(oximesh_fw_nrf52::heap_task().expect("heap task"));
    spawner.spawn(oximesh_fw_nrf52::stack_task().expect("stack task"));

    run_board(spawner, p).await;
}

/// The image `fs-restore` writes back, captured by `fs-dump`.
#[cfg(feature = "fs-restore")]
const FS_RESTORE_IMAGE: &[u8] = include_bytes!(env!("OT_FS_RESTORE_IMAGE"));

/// Writes [`FS_RESTORE_IMAGE`] to `FS_DUMP_RANGE` and checks it reads back.
#[cfg(feature = "fs-restore")]
fn restore_fs_image(nvmc: embassy_nrf::Peri<'static, peripherals::NVMC>) -> bool {
    use embedded_storage::nor_flash::NorFlash;

    if FS_RESTORE_IMAGE.len() != FS_DUMP_RANGE.len() {
        return false;
    }
    let mut flash = embassy_nrf::nvmc::Nvmc::new(nvmc);
    let (start, end) = (FS_DUMP_RANGE.start as u32, FS_DUMP_RANGE.end as u32);
    if flash.erase(start, end).is_err() || flash.write(start, FS_RESTORE_IMAGE).is_err() {
        return false;
    }
    // SAFETY: the range is internal flash, memory-mapped and readable; the write
    // above has finished.
    let written = unsafe {
        core::slice::from_raw_parts(FS_DUMP_RANGE.start as *const u8, FS_DUMP_RANGE.len())
    };
    written == FS_RESTORE_IMAGE
}

/// Reports the restore result over USB every few seconds.
#[cfg(feature = "fs-restore")]
#[embassy_executor::task]
async fn fs_restore_reporter(mut cdc: phone_task::PhoneCdc, restored: bool) {
    let line: &[u8] = if restored {
        b"FSRESTORE OK\n"
    } else {
        b"FSRESTORE FAILED\n"
    };
    loop {
        cdc.wait_connection().await;
        let _ = cdc.write_packet(line).await;
        Timer::after(Duration::from_secs(2)).await;
    }
}

/// Flash range `fs-dump` prints: the C++ warm-node-store (0xEA000..0xED000,
/// see the C++ nrf52840_s140_v7.ld) and the 28 KiB Adafruit internal
/// filesystem (0xED000..0xF4000).
#[cfg(any(feature = "fs-dump", feature = "fs-restore"))]
const FS_DUMP_RANGE: core::ops::Range<usize> = 0x000E_A000..0x000F_4000;

/// Prints the raw filesystem flash over USB every few seconds, as
/// `FSDUMP BEGIN`, lines of `address hex` (16 bytes each) and `FSDUMP END`
/// with a CRC-32 of the whole range. `scripts/nrf-fsdump.py` reassembles it.
#[cfg(feature = "fs-dump")]
#[embassy_executor::task]
async fn fs_dump_writer(mut cdc: phone_task::PhoneCdc) {
    use core::fmt::Write as _;

    // SAFETY: internal flash is memory-mapped and always readable; reading
    // it needs no NVMC access, and nothing writes this range meanwhile.
    let flash = unsafe {
        core::slice::from_raw_parts(FS_DUMP_RANGE.start as *const u8, FS_DUMP_RANGE.len())
    };
    let mut crc = u32::MAX;
    for &byte in flash {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    let crc = !crc;

    loop {
        cdc.wait_connection().await;
        let mut line = heapless::String::<64>::new();
        let _ = write!(
            line,
            "FSDUMP BEGIN {:08X} {} {crc:08X}\n",
            FS_DUMP_RANGE.start,
            FS_DUMP_RANGE.len()
        );
        let mut ok = cdc.write_packet(line.as_bytes()).await.is_ok();
        for (index, chunk) in flash.chunks(16).enumerate() {
            if !ok {
                break;
            }
            line.clear();
            let _ = write!(line, "{:08X} ", FS_DUMP_RANGE.start + index * 16);
            for byte in chunk {
                let _ = write!(line, "{byte:02X}");
            }
            let _ = line.push('\n');
            ok = cdc.write_packet(line.as_bytes()).await.is_ok();
        }
        if ok {
            let _ = cdc.write_packet(b"FSDUMP END\n").await;
        }
        Timer::after(Duration::from_secs(5)).await;
    }
}

#[cfg(feature = "usb-smoke")]
#[embassy_executor::task]
async fn usb_smoke_writer(mut cdc: phone_task::PhoneCdc) {
    loop {
        cdc.wait_connection().await;
        while cdc.write_packet(b"oximesh usb smoke\n").await.is_ok() {
            Timer::after(Duration::from_secs(1)).await;
        }
    }
}

#[cfg(feature = "boot-delay")]
static TRACE: Channel<CriticalSectionRawMutex, &'static str, 32> = Channel::new();

#[cfg(feature = "boot-delay")]
fn trace(message: &'static str) {
    let _ = TRACE.try_send(message);
}

#[cfg(feature = "boot-delay")]
fn trace_build_header() {
    trace(BUILD_VERSION);
    trace(BUILD_COMMIT);
    trace(BUILD_TIME);
    trace(BUILD_REPO);
    trace(BUILD_BOARD);
}

#[cfg(feature = "boot-delay")]
#[embassy_executor::task]
async fn trace_writer(mut cdc: phone_task::PhoneCdc) {
    use embassy_futures::select::{select, Either};
    use oximesh_fw_nrf52::usb_log;

    loop {
        cdc.wait_connection().await;
        loop {
            let dropped = usb_log::take_dropped();
            if dropped != 0 {
                let mut note = heapless::String::<32>::new();
                let _ = core::fmt::write(&mut note, format_args!("log: {dropped} dropped"));
                if write_trace_line(&mut cdc, note.as_bytes()).await.is_err() {
                    break;
                }
            }
            let result = match select(TRACE.receive(), usb_log::LINES.receive()).await {
                Either::First(message) => write_trace_line(&mut cdc, message.as_bytes()).await,
                Either::Second(line) => write_trace_line(&mut cdc, line.as_bytes()).await,
            };
            // A host that closes the port ends the write; wait for the next
            // one instead of silencing the trace for the rest of the run.
            if result.is_err() {
                break;
            }
        }
    }
}

#[cfg(feature = "boot-delay")]
async fn write_trace_line(
    cdc: &mut phone_task::PhoneCdc,
    bytes: &[u8],
) -> Result<(), embassy_usb::driver::EndpointError> {
    for chunk in bytes.chunks(60) {
        cdc.write_packet(chunk).await?;
    }
    cdc.write_packet(b"\n").await
}

/// Reloads every WDT channel the stock bootloader may have enabled.
///
/// nRF WDT cannot be stopped once started; the Adafruit/S140 bootloader leaves
/// it running. OxiMesh does not use WDT for its own supervision yet, so keep it
/// fed until the firmware grows a real watchdog policy.
#[embassy_executor::task]
async fn wdt_feed_task() -> ! {
    #[cfg(feature = "crash-capture")]
    let mut uptime_secs = 0u32;
    loop {
        feed_watchdog();
        Timer::after(Duration::from_secs(1)).await;
        #[cfg(feature = "crash-capture")]
        {
            uptime_secs = uptime_secs.saturating_add(1);
            if uptime_secs == HEALTHY_UPTIME_SECS {
                oximesh_fw_nrf52::crash::clear_streak();
            }
        }
    }
}

const MODULE_SLOTS: usize = oximesh_node::radio_task::MODULE_SLOTS;

#[cfg(any(feature = "ble", feature = "ble-s140"))]
fn ble_start_allowed() -> bool {
    // Safe mode keeps BLE (the way in to see what is wrong) and drops the
    // radio instead; see run_radio_with_modules.
    #[cfg(feature = "ble-failsafe")]
    {
        matches!(state::boot_reason(), Some("POR") | Some("PIN"))
    }
    #[cfg(not(feature = "ble-failsafe"))]
    {
        true
    }
}

/// Disables the bootloader's S140 SoftDevice so MPSL can own the radio.
///
/// SVC 0x11 is `sd_softdevice_disable` from the S140 API. This is diagnostic:
/// it assumes the stock S140 bootloader is present.
#[cfg(feature = "ble-disable-s140")]
// SAFETY: diagnostic only (`ble-disable-s140`): SVC 0x11 is valid only while
// the stock S140 is present, which the caller assumes.
unsafe fn sd_softdevice_disable() -> u32 {
    let ret: u32;
    core::arch::asm!(
        "svc 0x11",
        inlateout("r0") 0u32 => ret,
        options(nostack)
    );
    ret
}

#[cfg(feature = "ble")]
#[embassy_executor::task]
async fn mpsl_task(mpsl: &'static MultiprotocolServiceLayer<'static>) -> ! {
    mpsl.run().await
}

#[cfg(feature = "ble")]
macro_rules! start_ble {
    ($spawner:expr, $p:expr) => {{
        let lfclk_cfg = {
            #[cfg(feature = "ble-lfxo")]
            {
                mpsl_raw::mpsl_clock_lfclk_cfg_t {
                    source: mpsl_raw::MPSL_CLOCK_LF_SRC_XTAL as u8,
                    rc_ctiv: 0,
                    rc_temp_ctiv: 0,
                    accuracy_ppm: mpsl_raw::MPSL_WORST_CLOCK_ACCURACY_PPM as u16,
                    skip_wait_lfclk_started: false,
                }
            }
            #[cfg(not(feature = "ble-lfxo"))]
            {
                mpsl_raw::mpsl_clock_lfclk_cfg_t {
                    source: mpsl_raw::MPSL_CLOCK_LF_SRC_RC as u8,
                    rc_ctiv: 16,
                    rc_temp_ctiv: 2,
                    accuracy_ppm: mpsl_raw::MPSL_WORST_CLOCK_ACCURACY_PPM as u16,
                    skip_wait_lfclk_started: false,
                }
            }
        };
        let mpsl_p = MpslPeripherals::new(
            $p.RTC0,
            $p.TIMER0,
            $p.TEMP,
            $p.PPI_CH19,
            $p.PPI_CH30,
            $p.PPI_CH31,
        );
        static MPSL: static_cell::StaticCell<MultiprotocolServiceLayer> =
            static_cell::StaticCell::new();
        #[cfg(feature = "ble-disable-s140")]
        {
            #[cfg(feature = "boot-delay")]
            trace("ble: disable s140");
            // SAFETY: see `sd_softdevice_disable`.
            let result = unsafe { sd_softdevice_disable() };
            logln!("ble: sd_softdevice_disable -> {result}");
            #[cfg(feature = "boot-delay")]
            trace("ble: s140 disabled");
        }
        #[cfg(feature = "boot-delay")]
        {
            trace("ble: mpsl init");
            Timer::after(Duration::from_millis(250)).await;
        }
        let mpsl = MPSL.init(MultiprotocolServiceLayer::new(mpsl_p, BleIrqs, lfclk_cfg).unwrap());
        #[cfg(feature = "boot-delay")]
        {
            trace("ble: mpsl ready");
            Timer::after(Duration::from_millis(250)).await;
        }
        let sdc_p = SdcPeripherals::new(
            $p.PPI_CH17,
            $p.PPI_CH18,
            $p.PPI_CH20,
            $p.PPI_CH21,
            $p.PPI_CH22,
            $p.PPI_CH23,
            $p.PPI_CH24,
            $p.PPI_CH25,
            $p.PPI_CH26,
            $p.PPI_CH27,
            $p.PPI_CH28,
            $p.PPI_CH29,
        );
        static BLE_RNG: static_cell::StaticCell<Rng<'static, embassy_nrf::mode::Blocking>> =
            static_cell::StaticCell::new();
        let rng = BLE_RNG.init(Rng::new_blocking($p.RNG));
        static SDC_MEM: static_cell::StaticCell<sdc::Mem<8192>> = static_cell::StaticCell::new();
        #[cfg(feature = "boot-delay")]
        {
            trace("ble: sdc build");
            Timer::after(Duration::from_millis(250)).await;
        }
        let controller = sdc::Builder::new()
            .unwrap()
            .support_adv()
            .support_peripheral()
            .build(sdc_p, &mut *rng, mpsl, SDC_MEM.init(sdc::Mem::new()))
            .unwrap();
        #[cfg(feature = "boot-delay")]
        {
            trace("ble: sdc ready");
            Timer::after(Duration::from_millis(250)).await;
        }
        $spawner.spawn(mpsl_task(mpsl).expect("MPSL task"));
        $spawner.spawn(oximesh_fw_nrf52::ble_task::run(controller).expect("BLE task"));
        oximesh_node::ble_power::install(&oximesh_fw_nrf52::ble_task::TX_POWER_HOOKS);
        #[cfg(feature = "boot-delay")]
        {
            trace("ble: tasks spawned");
            Timer::after(Duration::from_millis(250)).await;
        }
    }};
}

/// Brings up the board the manifest describes: every pin comes from
/// `board_pin!`, and each optional part is built only on boards that wire it.
async fn run_board(spawner: Spawner, p: embassy_nrf::Peripherals) -> ! {
    // Lines the board drives from boot (the manifest's [hold]).
    board::hold_pins!(p);
    // Rails the board needs on, held for the whole run (C++ `initVariant`
    // PIN_3V3_EN, `SX126X_POWER_EN`), and the Xiao's charge rate (C++
    // HICHG low: 100 mA). Forgotten, not dropped: a dropped nRF output is
    // disconnected.
    #[cfg(oximesh_pin = "power_3v3")]
    core::mem::forget(embassy_nrf::gpio::Output::new(
        board_pin!(p, power_3v3),
        embassy_nrf::gpio::Level::High,
        embassy_nrf::gpio::OutputDrive::Standard,
    ));
    #[cfg(oximesh_pin = "radio_power")]
    core::mem::forget(embassy_nrf::gpio::Output::new(
        board_pin!(p, radio_power),
        embassy_nrf::gpio::Level::High,
        embassy_nrf::gpio::OutputDrive::Standard,
    ));
    #[cfg(oximesh_pin = "charge_rate")]
    core::mem::forget(embassy_nrf::gpio::Output::new(
        board_pin!(p, charge_rate),
        embassy_nrf::gpio::Level::Low,
        embassy_nrf::gpio::OutputDrive::Standard,
    ));
    prepare_state(spawner, p.NVMC, p.USBD, board::HW_MODEL).await;

    // The LEDs (Jenny's rules). The status LED (`led_power`, else `led`): a
    // 5 ms heartbeat, never shared; on external power it shows the charge
    // (1 s on/off charging, 800/200 ms full). A board with an RGB LED (the
    // X1: `led_red`, `led` green, `led_blue`) shows everything in colour on
    // PWM1 instead (`oximesh_node::status_led::rgb_frame`).
    #[allow(unused_variables)]
    let led_off = embassy_nrf::gpio::Level::from(board::LED_ACTIVE_LOW);
    #[allow(unused_variables)]
    let output = |pin: embassy_nrf::Peri<'static, embassy_nrf::gpio::AnyPin>| {
        oximesh_fw_nrf52::status_led::Led {
            pin: embassy_nrf::gpio::Output::new(
                pin,
                led_off,
                embassy_nrf::gpio::OutputDrive::Standard,
            ),
            active_low: board::LED_ACTIVE_LOW,
        }
    };
    // External power and charging, where the board wires them (the T1000-E
    // and X1); else the battery voltage decides.
    let power = oximesh_fw_nrf52::status_led::PowerInputs {
        #[cfg(oximesh_pin = "ext_pwr_detect")]
        power_detect: Some(embassy_nrf::gpio::Input::new(
            board_pin!(p, ext_pwr_detect),
            embassy_nrf::gpio::Pull::None,
        )),
        #[cfg(not(oximesh_pin = "ext_pwr_detect"))]
        power_detect: None,
        #[cfg(oximesh_pin = "ext_chrg_detect")]
        charge_detect: Some(embassy_nrf::gpio::Input::new(
            board_pin!(p, ext_chrg_detect),
            embassy_nrf::gpio::Pull::None,
        )),
        #[cfg(not(oximesh_pin = "ext_chrg_detect"))]
        charge_detect: None,
    };
    #[cfg(all(oximesh_pin = "led_red", oximesh_pin = "led", oximesh_pin = "led_blue"))]
    {
        // Top 255 at 1 MHz: ~3.9 kHz, one step per colour level.
        let mut config = embassy_nrf::pwm::SimpleConfig::default();
        config.max_duty = 255;
        let pwm = embassy_nrf::pwm::SimplePwm::new_3ch(
            p.PWM1,
            board_pin!(p, led_red),
            board_pin!(p, led),
            board_pin!(p, led_blue),
            &config,
        );
        spawner.spawn(
            oximesh_fw_nrf52::status_led::rgb(
                oximesh_fw_nrf52::status_led::RgbLed::new(pwm),
                power,
            )
            .expect("RGB LED task"),
        );
    }
    #[cfg(not(all(oximesh_pin = "led_red", oximesh_pin = "led", oximesh_pin = "led_blue")))]
    {
        #[cfg(oximesh_pin = "led_power")]
        let status_led = Some(board_pin!(p, led_power));
        #[cfg(all(not(oximesh_pin = "led_power"), oximesh_pin = "led"))]
        let status_led = Some(board_pin!(p, led));
        #[cfg(not(any(oximesh_pin = "led_power", oximesh_pin = "led")))]
        let status_led: Option<embassy_nrf::Peri<'static, embassy_nrf::gpio::AnyPin>> = None;
        if let Some(pin) = status_led {
            spawner.spawn(
                oximesh_fw_nrf52::status_led::run(output(pin.into()), power)
                    .expect("status LED task"),
            );
        }
    }
    // A separate notification LED, where the board has one: the RAK's blue
    // `led_notification`, or the Wio's `led` beside its `led_power`.
    #[cfg(oximesh_pin = "led_notification")]
    let mut notification_led = Some(embassy_nrf::gpio::Output::new(
        board_pin!(p, led_notification),
        led_off,
        embassy_nrf::gpio::OutputDrive::Standard,
    ));
    #[cfg(all(
        not(oximesh_pin = "led_notification"),
        oximesh_pin = "led_power",
        oximesh_pin = "led"
    ))]
    let mut notification_led = Some(embassy_nrf::gpio::Output::new(
        board_pin!(p, led),
        led_off,
        embassy_nrf::gpio::OutputDrive::Standard,
    ));
    #[cfg(not(any(
        oximesh_pin = "led_notification",
        all(oximesh_pin = "led_power", oximesh_pin = "led")
    )))]
    let mut notification_led: Option<embassy_nrf::gpio::Output<'static>> = None;
    // BLE straight after storage, before the GPS, the radio probe and radio
    // init: if any of those fail or hang, the phone can still connect.
    #[cfg(feature = "ble-s140")]
    {
        trace("boot: ble");
        if state::bluetooth_enabled() && ble_start_allowed() {
            trace("ble: s140 enable");
            // A SoftDevice that cannot start leaves BLE off, not the node.
            if let Some(sd) = oximesh_fw_nrf52::ble_s140::enable() {
                oximesh_fw_nrf52::ble_s140::start(spawner, sd);
            }
        }
        trace("boot: ble done");
    }
    // The board's PA gain and SX1262 ceiling (C++ TX_GAIN_LORA,
    // SX126X_MAX_POWER).
    state::set_tx_gain(board::RADIO_TX_GAIN, board::RADIO_MAX_POWER);
    #[cfg(not(feature = "no-gpio"))]
    {
        oximesh_fw_nrf52::gpio::install();
        spawner.spawn(oximesh_fw_nrf52::gpio::watch_task().expect("GPIO watch task"));
    }
    // External QSPI flash for Nexus EXT (the Wio's P25Q16H, the X1's
    // GD25Q64C; C++ NEXUS_ENABLE_EXTERNAL_FLASH).
    #[cfg(oximesh_pin = "qspi_sck")]
    {
        // The X1 powers its flash from a switched rail; it answers JEDEC
        // only once the rail settles (C++ PIN_QSPI_POWER, 100 ms).
        #[cfg(oximesh_pin = "qspi_power")]
        {
            core::mem::forget(embassy_nrf::gpio::Output::new(
                board_pin!(p, qspi_power),
                embassy_nrf::gpio::Level::High,
                embassy_nrf::gpio::OutputDrive::Standard,
            ));
            embassy_time::Timer::after_millis(100).await;
        }
        let qspi = embassy_nrf::qspi::Qspi::new(
            p.QSPI,
            QspiIrqs,
            board_pin!(p, qspi_sck),
            board_pin!(p, qspi_csn),
            board_pin!(p, qspi_io0),
            board_pin!(p, qspi_io1),
            board_pin!(p, qspi_io2),
            board_pin!(p, qspi_io3),
            oximesh_fw_nrf52::ext_flash::QspiFlash::config(),
        );
        spawner.spawn(oximesh_fw_nrf52::ext_flash::run(qspi).expect("external flash task"));
    }
    #[cfg(not(any(feature = "ble", feature = "ble-s140")))]
    {
        let temperature = embassy_nrf::temp::Temp::new(p.TEMP, TempIrqs);
        spawner.spawn(oximesh_fw_nrf52::system_task(temperature).expect("system task"));
    }

    #[cfg(feature = "ble")]
    {
        trace("boot: ble");
        if state::bluetooth_enabled() && ble_start_allowed() {
            start_ble!(spawner, p);
        }
        trace("boot: ble done");
    }

    #[cfg(all(feature = "module-position-gps", oximesh_pin = "gps_rx"))]
    {
        // Wio: STANDBY high keeps the L76K awake; ProMicro: its enable line.
        // Both go to the GPS power task, which holds them for good (a
        // dropped nRF output is disconnected) and follows the button's GPS
        // toggle.
        #[cfg(oximesh_pin = "gps_standby")]
        let gps_standby = Some(embassy_nrf::gpio::Output::new(
            board_pin!(p, gps_standby),
            embassy_nrf::gpio::Level::High,
            embassy_nrf::gpio::OutputDrive::Standard,
        ));
        #[cfg(not(oximesh_pin = "gps_standby"))]
        let gps_standby = None;
        // Reset released (C++ GPS_RESET_MODE is the asserted level).
        #[cfg(oximesh_pin = "gps_reset")]
        core::mem::forget(embassy_nrf::gpio::Output::new(
            board_pin!(p, gps_reset),
            if board::GPS_RESET_ACTIVE_LOW {
                embassy_nrf::gpio::Level::High
            } else {
                embassy_nrf::gpio::Level::Low
            },
            embassy_nrf::gpio::OutputDrive::Standard,
        ));
        #[cfg(oximesh_pin = "gps_enable")]
        let gps_enable = Some(embassy_nrf::gpio::Output::new(
            board_pin!(p, gps_enable),
            if board::GPS_ENABLE_ACTIVE_LOW {
                embassy_nrf::gpio::Level::Low
            } else {
                embassy_nrf::gpio::Level::High
            },
            embassy_nrf::gpio::OutputDrive::Standard,
        ));
        #[cfg(not(oximesh_pin = "gps_enable"))]
        let gps_enable = None;
        spawner.spawn(
            oximesh_fw_nrf52::gps_task::power(
                gps_enable,
                board::GPS_ENABLE_ACTIVE_LOW,
                gps_standby,
            )
            .expect("GPS power task"),
        );
        let mut gps_config = uarte::Config::default();
        gps_config.baudrate = match board::GPS_BAUD {
            115_200 => uarte::Baudrate::Baud115200,
            57_600 => uarte::Baudrate::Baud57600,
            38_400 => uarte::Baudrate::Baud38400,
            _ => uarte::Baudrate::Baud9600,
        };
        let uart = uarte::Uarte::new(
            p.UARTE0,
            board_pin!(p, gps_rx),
            board_pin!(p, gps_tx),
            UartIrqs,
            gps_config,
        );
        let (_tx, rx) = uart.split();
        spawner.spawn(oximesh_fw_nrf52::gps_task::run(rx).expect("GPS task"));
    }
    trace("boot: gps");

    #[cfg(oximesh_pin = "battery")]
    {
        // The divider switch starts off (its inactive level).
        #[cfg(oximesh_pin = "battery_ctrl")]
        let battery_ctrl = Some(embassy_nrf::gpio::Output::new(
            board_pin!(p, battery_ctrl),
            if board::BATTERY_CTRL_ACTIVE_LOW {
                embassy_nrf::gpio::Level::High
            } else {
                embassy_nrf::gpio::Level::Low
            },
            embassy_nrf::gpio::OutputDrive::Standard,
        ));
        #[cfg(not(oximesh_pin = "battery_ctrl"))]
        let battery_ctrl = None;
        let battery_adc = saadc::Saadc::new(
            p.SAADC,
            SaadcIrqs,
            saadc::Config::default(),
            [saadc::ChannelConfig::single_ended(board_pin!(p, battery))],
        );
        spawner.spawn(
            oximesh_fw_nrf52::battery_task::run(battery_ctrl, battery_adc).expect("battery task"),
        );
    }

    // The user button without a screen (C++ userConfigNoScreen): presses
    // send a ping, toggle the GPS or mute, a long hold shuts down.
    #[cfg(all(
        oximesh_pin = "button",
        any(feature = "no-display", not(oximesh_pin = "i2c_oled_sda"))
    ))]
    {
        let pull = if board::BUTTON_ACTIVE_HIGH {
            embassy_nrf::gpio::Pull::Down
        } else {
            embassy_nrf::gpio::Pull::Up
        };
        let button = embassy_nrf::gpio::Input::new(board_pin!(p, button), pull);
        spawner.spawn(
            oximesh_fw_nrf52::button_task::run(button, board::BUTTON_ACTIVE_HIGH)
                .expect("button task"),
        );
    }

    // The screen, its button and D-pad (boards with an OLED).
    #[cfg(all(not(feature = "no-display"), oximesh_pin = "i2c_oled_sda"))]
    {
        let mut i2c_config = twim::Config::default();
        i2c_config.frequency = twim::Frequency::K400;
        static I2C_TX: static_cell::StaticCell<[u8; 64]> = static_cell::StaticCell::new();
        let mut i2c = twim::Twim::new(
            p.TWISPI0,
            DisplayIrqs,
            board_pin!(p, i2c_oled_sda),
            board_pin!(p, i2c_oled_scl),
            i2c_config,
            I2C_TX.init([0; 64]),
        );
        oximesh_i2c::scan::scan(&mut i2c, state::add_i2c_device);
        trace("boot: display spawn");
        spawner.spawn(oximesh_fw_nrf52::display_task::run(i2c).expect("display task"));
        let button =
            embassy_nrf::gpio::Input::new(board_pin!(p, button), embassy_nrf::gpio::Pull::Up);
        spawner.spawn(oximesh_fw_nrf52::display_task::button_task(button).expect("button task"));

        #[cfg(oximesh_pin = "dpad_up")]
        {
            use embassy_nrf::gpio::{Input, Pull};
            let dpad_up = Input::new(board_pin!(p, dpad_up), Pull::Up);
            let dpad_down = Input::new(board_pin!(p, dpad_down), Pull::Up);
            let dpad_left = Input::new(board_pin!(p, dpad_left), Pull::Up);
            let dpad_right = Input::new(board_pin!(p, dpad_right), Pull::Up);
            let dpad_center = Input::new(board_pin!(p, dpad_press), Pull::Up);
            spawner.spawn(
                oximesh_fw_nrf52::dpad::run(dpad_up, dpad_down, dpad_left, dpad_right, dpad_center)
                    .expect("D-pad task"),
            );
        }
    }

    let nss = embassy_nrf::gpio::Output::new(
        board_pin!(p, radio_cs),
        embassy_nrf::gpio::Level::High,
        embassy_nrf::gpio::OutputDrive::Standard,
    );
    let reset = embassy_nrf::gpio::Output::new(
        board_pin!(p, radio_reset),
        embassy_nrf::gpio::Level::Low,
        embassy_nrf::gpio::OutputDrive::Standard,
    );
    #[cfg(oximesh_pin = "radio_rxen")]
    let rxen = Some(embassy_nrf::gpio::Output::new(
        board_pin!(p, radio_rxen),
        embassy_nrf::gpio::Level::Low,
        embassy_nrf::gpio::OutputDrive::Standard,
    ));
    #[cfg(not(oximesh_pin = "radio_rxen"))]
    let rxen: Option<embassy_nrf::gpio::Output<'static>> = None;
    let busy =
        embassy_nrf::gpio::Input::new(board_pin!(p, radio_busy), embassy_nrf::gpio::Pull::None);
    let dio1 =
        embassy_nrf::gpio::Input::new(board_pin!(p, radio_dio1), embassy_nrf::gpio::Pull::Down);

    let mut spi_config = spim::Config::default();
    spi_config.frequency = spim::Frequency::M8;
    let spim = spim::Spim::new(
        p.SPI3,
        Irqs,
        board_pin!(p, radio_sck),
        board_pin!(p, radio_miso),
        board_pin!(p, radio_mosi),
        spi_config,
    );
    #[allow(unused_mut)]
    // Each transaction runs whole (blocking transfers); see radio_spi.
    let mut spi = oximesh_fw_nrf52::radio_spi::RadioSpi::new(spim, nss);
    // Which chip the module carries (C++ nrf52_promicro_diy_tcxo probing).
    #[cfg(oximesh_radio = "auto")]
    let (reset, busy) = {
        let (mut reset, mut busy) = (reset, busy);
        // Bounded: a chip that never releases BUSY must not stall boot.
        let chip = embassy_time::with_timeout(
            RADIO_INIT_TIMEOUT,
            oximesh_radio_sx126x::any::probe(&mut spi, &mut reset, &mut busy, &mut Delay),
        )
        .await
        .unwrap_or(None);
        match chip {
            Some(chip) => logln!("radio: found {}", chip.name()),
            None => logln!("radio: no chip answered the probe; trying SX126x"),
        }
        critical_section::with(|cs| PROBED_CHIP.borrow(cs).set(chip));
        // Nexus `HW` names the chip that answered, as C++.
        let mut info = state::board_info();
        info.radio = chip.map_or("SX126x", |chip| chip.name());
        state::set_board_info(info);
        (reset, busy)
    };

    // BUSY waits give up (50 ms running, 1 s in init) instead of hanging on a
    // chip that holds BUSY, as RadioLib; the radio task then re-inits it.
    let interface = oximesh_radio_sx126x::BoundedBusy::new(
        GenericSx126xInterfaceVariant::new(reset, dio1, busy, rxen, None)
            .expect("SX1262 interface"),
        Delay,
    );
    // 'static: the radio runs as its own task and keeps the module bus.
    // The sensor bus (the X1): the DRV2605 vibration motor driver and the
    // SPA06, as C++ `main.cpp` and `EnvironmentTelemetry` set them up.
    #[cfg(all(oximesh_pin = "i2c_sensors_sda", not(oximesh_pin = "i2c_oled_sda")))]
    let vibration_ready = {
        // PIN_DRV_EN high, then 10 ms (C++). Never dropped: a dropped
        // Output releases the pin and the driver loses power.
        #[cfg(oximesh_pin = "drv_enable")]
        {
            use embassy_nrf::gpio::{Level, Output, OutputDrive};
            core::mem::forget(Output::new(
                board_pin!(p, drv_enable),
                Level::High,
                OutputDrive::Standard,
            ));
            Timer::after(Duration::from_millis(10)).await;
        }
        let mut i2c_config = twim::Config::default();
        i2c_config.frequency = twim::Frequency::K100;
        // Adafruit's nRF52 Wire turns the internal pull-ups on.
        i2c_config.sda_pullup = true;
        i2c_config.scl_pullup = true;
        static SENSOR_TX: static_cell::StaticCell<[u8; 32]> = static_cell::StaticCell::new();
        let mut i2c = twim::Twim::new(
            p.TWISPI0,
            SensorIrqs,
            board_pin!(p, i2c_sensors_sda),
            board_pin!(p, i2c_sensors_scl),
            i2c_config,
            SENSOR_TX.init([0; 32]),
        );
        oximesh_i2c::scan::scan(&mut i2c, state::add_i2c_device);
        oximesh_fw_nrf52::sensors::install(i2c);
        let vibration = oximesh_fw_nrf52::sensors::init_vibration();
        if !vibration {
            oximesh_node::faults::report(
                oximesh_node::faults::Subsystem::Boot,
                oximesh_node::faults::Health::Degraded,
                format_args!("DRV2605 vibration driver did not answer"),
            );
        }
        #[cfg(any(feature = "sensor-spa06", feature = "sensor-bme280"))]
        spawner.spawn(oximesh_fw_nrf52::sensors::environment_task().expect("environment task"));
        #[cfg(feature = "sensor-ina")]
        spawner.spawn(oximesh_fw_nrf52::sensors::power_task().expect("power sensor task"));
        vibration
    };

    static MODULES: static_cell::StaticCell<ModuleBus<MODULE_SLOTS>> =
        static_cell::StaticCell::new();
    let modules = MODULES.init(ModuleBus::<MODULE_SLOTS>::new());
    #[cfg(feature = "module-external-notification")]
    {
        use oximesh_fw_nrf52::external_notification::LedOutput;
        use oximesh_module::{ExternalNotification, NotificationOutput};

        let config = state::module_config()
            .external_notification()
            .cloned()
            .unwrap_or_default();
        // C++ output 0: the notification LED, where the board has one.
        let led = notification_led.take().map(|led| {
            static LED: static_cell::StaticCell<LedOutput> = static_cell::StaticCell::new();
            LED.init(LedOutput::new(led, !board::LED_ACTIVE_LOW))
                as &'static mut dyn NotificationOutput
        });
        // C++ output 1: the DRV2605 vibration motor, where it answered.
        #[cfg(all(oximesh_pin = "i2c_sensors_sda", not(oximesh_pin = "i2c_oled_sda")))]
        let vibration = vibration_ready.then(|| {
            static VIBRATION: static_cell::StaticCell<oximesh_fw_nrf52::sensors::Vibration> =
                static_cell::StaticCell::new();
            VIBRATION.init(oximesh_fw_nrf52::sensors::Vibration)
                as &'static mut dyn NotificationOutput
        });
        #[cfg(not(all(oximesh_pin = "i2c_sensors_sda", not(oximesh_pin = "i2c_oled_sda"))))]
        let vibration: Option<&'static mut dyn NotificationOutput> = None;
        // Registered whenever there is an output, enabled or not, as C++'s
        // module: the app can switch it on and off without a reboot.
        if led.is_some() || vibration.is_some() {
            static NOTIFICATION: static_cell::StaticCell<ExternalNotification> =
                static_cell::StaticCell::new();
            modules.register(NOTIFICATION.init(ExternalNotification::new(led, vibration, &config)));
        }
        // The piezo (C++ PIN_BUZZER), driven by PWM like C++.
        #[cfg(oximesh_pin = "buzzer")]
        {
            let pwm = embassy_nrf::pwm::SimplePwm::new_1ch(
                p.PWM0,
                board_pin!(p, buzzer),
                &embassy_nrf::pwm::SimpleConfig::default(),
            );
            spawner.spawn(oximesh_fw_nrf52::buzzer::run(pwm).expect("buzzer task"));
            // C++ `playStartMelody`, with OxiMesh's own melody.
            oximesh_node::system_sound::boot();
        }
    }
    trace("boot: radio");
    run_radio_with_modules(spawner, spi, interface, modules).await
}

#[cfg(not(feature = "boot-delay"))]
fn trace(_message: &'static str) {}

#[cfg(feature = "boot-delay")]
async fn boot_delay() {
    trace("boot: 5s debug delay");
    const DELAY_MARKS: [&str; 5] = [
        "boot: delay 1s",
        "boot: delay 2s",
        "boot: delay 3s",
        "boot: delay 4s",
        "boot: delay 5s",
    ];
    for message in DELAY_MARKS {
        Timer::after(Duration::from_secs(1)).await;
        trace(message);
    }
    trace("boot: debug delay done");
}

#[cfg(not(feature = "boot-delay"))]
async fn boot_delay() {}

async fn prepare_state(
    spawner: Spawner,
    nvmc: embassy_nrf::Peri<'static, peripherals::NVMC>,
    usbd: embassy_nrf::Peri<'static, peripherals::USBD>,
    hardware: HardwareModel,
) {
    let (usb, cdc) = phone_task::build(usbd);
    spawner.spawn(phone_task::usb_device_task(usb).expect("USB task"));
    #[cfg(feature = "boot-delay")]
    {
        spawner.spawn(trace_writer(cdc).expect("trace writer"));
        trace("boot: usb up");
        trace_build_header();
    }
    #[cfg(not(feature = "boot-delay"))]
    spawner.spawn(phone_task::phone_task(cdc).expect("phone task"));
    {
        // Names as C++ `getResetReason` prints them for `SYS`; the order
        // (watchdog first) is ours, because crash capture keys on it.
        let reset = embassy_nrf::pac::POWER.resetreas().read();
        let reason = if reset.dog() {
            "WDT"
        } else if reset.lockup() {
            "LOCKUP"
        } else if reset.sreq() {
            "SREQ"
        } else if reset.resetpin() {
            "PIN"
        } else if reset.off() {
            "OFF"
        } else {
            "POR"
        };
        // Write-one-to-clear so later boots see only their own cause.
        embassy_nrf::pac::POWER.resetreas().write_value(reset);
        state::set_boot_reason(reason);
        state::set_board_info(board_info());
        state::set_mcu_facts(mcu_facts());
        #[cfg(feature = "crash-capture")]
        report_previous_run(spawner, reason);
    }
    boot_delay().await;

    attach_satellites();
    trace("boot: storage start");
    let reset = state::boot_reason().unwrap_or("POR");
    let interrupted = oximesh_fw_nrf52::boot_phase::interrupted();
    let load = if oximesh_fw_nrf52::boot_phase::skip(Phase::Storage, interrupted, reset) {
        // The previous boot reset while loading storage: do not try again
        // (it would hang again); run on RAM defaults, flash untouched.
        oximesh_node::faults::report(
            oximesh_node::faults::Subsystem::Storage,
            oximesh_node::faults::Health::Failed,
            format_args!("previous boot reset ({reset}) while loading; skipped"),
        );
        None
    } else {
        let erase_first = interrupted == Some(Phase::Format);
        oximesh_fw_nrf52::boot_phase::enter(Phase::Storage);
        let load = Storage::load(Nvmc::new(nvmc), hardware, erase_first);
        oximesh_fw_nrf52::boot_phase::leave();
        Some(load)
    };
    oximesh_node::oxi_backup::install(&BACKUP_HOOKS);
    let restore_requested = interrupted == Some(Phase::Restore);
    match load {
        Some(Ok((mut storage, mut loaded))) => {
            // A valid Oxi Backup goes over the settings files that are
            // corrupt, missing (fresh or just formatted filesystem) or lost
            // in a rescue, each on its own; all three when asked to restore.
            let parts = if restore_requested {
                oximesh_node::oxi_backup::Parts::ALL
            } else {
                storage.broken_parts()
            };
            let damaged = storage.damaged_parts();
            let repair = storage.repair();
            let restored = if parts.any() {
                backup_parts_onto(&mut loaded, parts)
            } else {
                None
            };
            state::init(&loaded);
            storage.load_nodes();
            apply_saved_files(&storage);
            if let Some(sequence) = restored {
                // FREEZE (any flag, in the stored vault or the backup's):
                // the restore stays in RAM and nothing is written, ever.
                let frozen_stored = state::freeze_flags() != 0;
                backup_extras();
                let frozen = frozen_stored || state::freeze_flags() != 0;
                if frozen {
                    oximesh_node::faults::report(
                        oximesh_node::faults::Subsystem::Storage,
                        oximesh_node::faults::Health::Degraded,
                        format_args!(
                            "Oxi Backup #{sequence} in RAM only (FREEZE); flash unchanged"
                        ),
                    );
                } else {
                    // The Nexus (and Oxi) vault is only ever saved by /nexus
                    // SAVE: the backup's vault stays in RAM until then.
                    request_parts_saved(parts);
                    #[cfg(any(feature = "ble", feature = "ble-s140"))]
                    state::request_save(SaveRequest::BleBonds);
                    if restore_requested {
                        logln!("storage: Oxi Backup #{sequence} restored on request");
                    }
                }
            } else if restore_requested {
                oximesh_node::faults::report(
                    oximesh_node::faults::Subsystem::Boot,
                    oximesh_node::faults::Health::Degraded,
                    format_args!("restore asked, but no valid Oxi Backup"),
                );
            } else if damaged.any() {
                // No backup: defaults go over the broken files.
                request_parts_saved(damaged);
            }
            if !restore_requested {
                report_storage_repair(repair, damaged, restored);
            }
            spawner.spawn(storage_task(storage).expect("storage task"));
            trace("boot: storage ok");
        }
        other => {
            // Unreadable or skipped: no storage task, so nothing is ever
            // written over what is in flash; BLE and USB still come up. The
            // identity comes from the Oxi Backup when there is one, else the
            // built-in defaults.
            let why = match &other {
                Some(Err(error)) => {
                    logln!("storage: load failed: {}", error.text());
                    error.text()
                }
                _ => "skipped",
            };
            let mut loaded =
                defaults::default_loaded(hardware, state::DEFAULT_NODE_NUM, board::HAS_SCREEN);
            let restored = backup_onto(&mut loaded);
            state::init(&loaded);
            match restored {
                Some(sequence) => {
                    backup_extras();
                    oximesh_node::faults::report(
                        oximesh_node::faults::Subsystem::Storage,
                        oximesh_node::faults::Health::Failed,
                        format_args!("{why}; running from Oxi Backup #{sequence}"),
                    );
                }
                // A filesystem that would not even mount was left as it
                // was; one that mounted may have taken a write (a directory,
                // a default file) before the read failed, and nothing is
                // written after it.
                None => oximesh_node::faults::report(
                    oximesh_node::faults::Subsystem::Storage,
                    oximesh_node::faults::Health::Failed,
                    format_args!(
                        "{why}; no backup, {}",
                        if matches!(
                            other,
                            Some(Err(oximesh_fw_nrf52::storage::StorageError::Unmountable(_)))
                        ) {
                            "flash untouched"
                        } else {
                            "no more writes"
                        }
                    ),
                ),
            }
            state::set_storage_unreadable(oximesh_fw_nrf52::boot_phase::format_on_next_boot);
            trace("boot: storage fail");
        }
    }

    trace("boot: identity");
    let mut seed = [0u8; 32];
    state::random_bytes(&mut seed);
    // A broken config.proto is written over (Jenny, 2026-11-30), so a new
    // key is saved like any other.
    if state::ensure_identity(seed) {
        state::request_save(SaveRequest::Config);
        state::request_save(SaveRequest::Device);
    }

    spawner.spawn(oximesh_node::radio_task::power_task().expect("power task"));
    spawner.spawn(oximesh_node::faults::report_task().expect("fault report task"));
    spawner.spawn(oximesh_node::radio_task::nodeinfo_task().expect("NodeInfo task"));
    spawner.spawn(oximesh_node::radio_task::position_task().expect("position task"));
    spawner.spawn(oximesh_node::radio_task::telemetry_task().expect("telemetry task"));
    #[cfg(feature = "module-environment-telemetry")]
    spawner.spawn(
        oximesh_node::radio_task::environment_telemetry_task().expect("environment telemetry task"),
    );
    #[cfg(feature = "module-power-telemetry")]
    spawner.spawn(oximesh_node::radio_task::power_telemetry_task().expect("power telemetry task"));
    #[cfg(feature = "module-neighbor-info")]
    spawner.spawn(oximesh_node::radio_task::neighbor_info_task().expect("NeighborInfo task"));
    #[cfg(feature = "module-status-message")]
    spawner.spawn(oximesh_node::radio_task::status_message_task().expect("StatusMessage task"));
    #[cfg(feature = "module-mesh-beacon")]
    spawner.spawn(oximesh_node::radio_task::mesh_beacon_task().expect("MeshBeacon task"));
    spawner.spawn(oximesh_fw_nrf52::state::nodes_save_task().expect("NodeDB save task"));
}

/// The radio's SPI interface variant on every nRF board.
type RadioIv = oximesh_radio_sx126x::BoundedBusy<
    GenericSx126xInterfaceVariant<
        embassy_nrf::gpio::Output<'static>,
        embassy_nrf::gpio::Input<'static>,
    >,
    Delay,
>;
type RadioBus = oximesh_fw_nrf52::radio_spi::RadioSpi;

/// The board's radio, one concrete type per manifest `kind` (an embassy
/// task cannot be generic).
#[cfg(oximesh_radio = "auto")]
type RadioKindOf = oximesh_radio_sx126x::any::AnyKind<RadioBus, RadioIv>;
#[cfg(oximesh_radio = "lr2021")]
type RadioKindOf = oximesh_radio_sx126x::lora_support::Lr2021<RadioBus, RadioIv>;
#[cfg(oximesh_radio = "lr1110")]
type RadioKindOf = oximesh_radio_sx126x::lora_support::Lr1110<RadioBus, RadioIv>;
#[cfg(not(any(
    oximesh_radio = "lr1110",
    oximesh_radio = "lr2021",
    oximesh_radio = "auto"
)))]
type RadioKindOf = oximesh_radio_sx126x::lora_support::Sx126x<
    RadioBus,
    RadioIv,
    oximesh_radio_sx126x::lora_support::Sx1262,
>;
type BoardRadio = MeshtasticRadio<RadioKindOf, Delay>;

/// The radio loop as its own task. It used to run at the end of `main`,
/// inside `main`'s poll: every received packet then sat on main's ~23 KiB
/// of boot scratch space, and a little more of it overflowed the stack
/// (the T1000-E, 2026-11-30). Here it starts at the bottom of the stack.
#[embassy_executor::task]
async fn radio_task(radio: BoardRadio, modules: &'static mut ModuleBus<MODULE_SLOTS>) -> ! {
    oximesh_node::radio_task::run_with_modules(radio, modules).await
}

async fn run_radio_with_modules(
    spawner: Spawner,
    spi: RadioBus,
    interface: RadioIv,
    modules: &'static mut ModuleBus<MODULE_SLOTS>,
) -> ! {
    trace("radio: init");
    // A boot that reset inside radio init, or a run of crashes, skips the
    // radio so the node stays reachable over BLE and USB.
    let reset = state::boot_reason().unwrap_or("POR");
    let interrupted = oximesh_fw_nrf52::boot_phase::interrupted();
    if oximesh_fw_nrf52::boot_phase::skip(Phase::Radio, interrupted, reset) {
        radio_down(format_args!(
            "previous boot reset ({reset}) in radio init; skipped"
        ))
        .await;
    }
    #[cfg(feature = "crash-capture")]
    if SAFE_MODE.load(core::sync::atomic::Ordering::Relaxed) {
        radio_down(format_args!("safe mode after repeated crashes; skipped")).await;
    }
    oximesh_fw_nrf52::boot_phase::enter(Phase::Radio);
    // Every transmission's power goes through the board's PA gain and
    // ceiling. The chip and its settings come from the board manifest.
    #[cfg(oximesh_radio = "auto")]
    let mut radio = {
        use oximesh_radio_sx126x::any::{AnyKind, Chip};
        use oximesh_radio_sx126x::lora_support as support;
        let chip = critical_section::with(|cs| PROBED_CHIP.borrow(cs).get());
        let kind = match chip {
            Some(Chip::Lr1121) => AnyKind::Lr1121(support::Lr1110::new(
                spi,
                interface,
                support::lr1110_config(
                    board::RADIO_TCXO_MV,
                    board::RADIO_DCDC,
                    board::RADIO_RX_BOOST,
                    board::RADIO_RF_SWITCH,
                ),
            )),
            Some(Chip::Lr2021) => AnyKind::Lr2021(support::Lr2021::new(
                spi,
                interface,
                support::lr2021_board_config(
                    board::RADIO_TCXO_MV,
                    board::RADIO_RX_BOOST,
                    board::RADIO_IRQ_DIO,
                    board::RADIO_LR2021_RF_SWITCH,
                    board::RADIO_LR2021_PA_DATASHEET,
                    board::RADIO_DCDC,
                    board::RADIO_LR2021_GPIO_HIGH,
                ),
            )),
            Some(Chip::Sx126x) | None => AnyKind::Sx126x(support::Sx126x::new(
                spi,
                interface,
                support::sx1262_config(
                    board::RADIO_TCXO_MV,
                    board::RADIO_DCDC,
                    board::RADIO_RX_BOOST,
                ),
            )),
        };
        radio_ready(
            embassy_time::with_timeout(
                RADIO_INIT_TIMEOUT,
                MeshtasticRadio::from_kind(kind, Delay, state::chip_power),
            )
            .await,
        )
        .await
    };
    #[cfg(oximesh_radio = "lr2021")]
    let mut radio = radio_ready(
        embassy_time::with_timeout(
            RADIO_INIT_TIMEOUT,
            MeshtasticRadio::from_kind(
                oximesh_radio_sx126x::lora_support::Lr2021::new(
                    spi,
                    interface,
                    // The board's RF switch and PA table (review FW-03): the
                    // NiceRF module needs DIO6 high to route sub-GHz TX to
                    // the antenna. The X1 has an empty table, as in C++.
                    oximesh_radio_sx126x::lora_support::lr2021_board_config(
                        board::RADIO_TCXO_MV,
                        board::RADIO_RX_BOOST,
                        board::RADIO_IRQ_DIO,
                        board::RADIO_LR2021_RF_SWITCH,
                        board::RADIO_LR2021_PA_DATASHEET,
                        board::RADIO_DCDC,
                        board::RADIO_LR2021_GPIO_HIGH,
                    ),
                ),
                Delay,
                state::chip_power,
            ),
        )
        .await,
    )
    .await;
    #[cfg(not(any(
        oximesh_radio = "lr1110",
        oximesh_radio = "lr2021",
        oximesh_radio = "auto"
    )))]
    let mut radio = radio_ready(
        embassy_time::with_timeout(
            RADIO_INIT_TIMEOUT,
            MeshtasticRadio::new(
                spi,
                interface,
                oximesh_radio_sx126x::lora_support::sx1262_config(
                    board::RADIO_TCXO_MV,
                    board::RADIO_DCDC,
                    board::RADIO_RX_BOOST,
                ),
                Delay,
                state::chip_power,
            ),
        )
        .await,
    )
    .await;
    #[cfg(oximesh_radio = "lr1110")]
    let mut radio = radio_ready(
        embassy_time::with_timeout(
            RADIO_INIT_TIMEOUT,
            MeshtasticRadio::from_kind(
                oximesh_radio_sx126x::lora_support::Lr1110::new(
                    spi,
                    interface,
                    oximesh_radio_sx126x::lora_support::lr1110_config(
                        board::RADIO_TCXO_MV,
                        board::RADIO_DCDC,
                        board::RADIO_RX_BOOST,
                        board::RADIO_RF_SWITCH,
                    ),
                ),
                Delay,
                state::chip_power,
            ),
        )
        .await,
    )
    .await;
    trace("radio: init done");

    let link = state::link_config();
    trace("radio: set link");
    if let Err(error) = radio.set_link(&link).await {
        logln!("radio: firmware set link failed: {error:?}");
    }
    trace("radio: link done");

    oximesh_fw_nrf52::boot_phase::leave();
    spawner.spawn(radio_task(radio, modules).expect("radio task"));
    // Boot is done; main parks, so its frame is off the stack from now on.
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}

/// How long radio init may take before the radio counts as failed.
const RADIO_INIT_TIMEOUT: Duration = Duration::from_secs(10);

/// The initialised radio, or the radio reported failed and parked for this
/// boot: a dead or missing LoRa chip must not take BLE, USB or Nexus down.
async fn radio_ready<R, E: core::fmt::Debug>(
    result: Result<Result<R, E>, embassy_time::TimeoutError>,
) -> R {
    match result {
        Ok(Ok(radio)) => radio,
        Ok(Err(error)) => match oximesh_radio::health::last_driver_error() {
            Some((what, detail)) => {
                radio_down(format_args!("init failed: {error:?} ({what} 0x{detail:X})")).await
            }
            None => radio_down(format_args!("init failed: {error:?}")).await,
        },
        Err(_) => radio_down(format_args!("init timed out")).await,
    }
}

/// Reports the radio failed and waits forever, leaving every other task
/// running.
async fn radio_down(note: core::fmt::Arguments<'_>) -> ! {
    oximesh_node::faults::report(
        oximesh_node::faults::Subsystem::Radio,
        oximesh_node::faults::Health::Failed,
        note,
    );
    oximesh_fw_nrf52::boot_phase::leave();
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}

/// The Oxi Backup page's hooks for `OXIBACKUP`.
static BACKUP_HOOKS: oximesh_node::oxi_backup::Hooks = oximesh_node::oxi_backup::Hooks {
    status: oximesh_fw_nrf52::storage::backup_status,
    write_now: || state::request_save(SaveRequest::OxiBackup),
    restore_on_boot: oximesh_fw_nrf52::boot_phase::restore_on_next_boot,
};

/// Puts a valid Oxi Backup onto `loaded`; returns its sequence. Out of line:
/// the settings live on this frame only (only they are read, not the bonds
/// and vaults).
#[inline(never)]
fn backup_onto(loaded: &mut defaults::Loaded) -> Option<u32> {
    match oximesh_fw_nrf52::storage::read_backup_settings() {
        Ok(settings) => {
            oximesh_node::oxi_backup::apply_to_loaded(&settings, loaded);
            Some(settings.sequence)
        }
        Err(error) => {
            logln!("backup: none usable ({error:?})");
            None
        }
    }
}

/// The backup's sections for `parts` over what was loaded; its sequence
/// when there is a valid backup.
// Out of line: inlined, its frame (a 5.5 KiB backup) stayed under the
// radio loop for good and overflowed the stack (T1000-E, 2026-11-30).
// Only the settings are read: the whole backup made this the deepest point
// of boot (15.6 KB, 2026-12-08).
#[inline(never)]
fn backup_parts_onto(
    loaded: &mut defaults::Loaded,
    parts: oximesh_node::oxi_backup::Parts,
) -> Option<u32> {
    match oximesh_fw_nrf52::storage::read_backup_settings() {
        Ok(settings) => {
            oximesh_node::oxi_backup::apply_parts(&settings, loaded, parts);
            Some(settings.sequence)
        }
        Err(error) => {
            logln!("backup: none usable ({error:?})");
            None
        }
    }
}

/// Writes the settings files in `parts` (over broken ones too).
// Out of line: inlined, its frame (a 5.5 KiB backup) stayed under the
// radio loop for good and overflowed the stack (T1000-E, 2026-11-30).
#[inline(never)]
fn request_parts_saved(parts: oximesh_node::oxi_backup::Parts) {
    for (asked, request) in [
        (parts.config, SaveRequest::Config),
        (parts.channels, SaveRequest::Channels),
        (parts.device, SaveRequest::Device),
    ] {
        if asked {
            state::request_save(request);
        }
    }
}

/// The Storage fault for what boot had to repair, if anything.
// Out of line: inlined, its frame (a 5.5 KiB backup) stayed under the
// radio loop for good and overflowed the stack (T1000-E, 2026-11-30).
#[inline(never)]
fn report_storage_repair(
    repair: oximesh_fw_nrf52::storage::Repair,
    damaged: oximesh_node::oxi_backup::Parts,
    restored: Option<u32>,
) {
    use core::fmt::Write as _;
    use oximesh_fw_nrf52::storage::Repair;
    let mut note = heapless::String::<64>::new();
    let _ = match repair {
        Repair::Rescued { kept, lost } => {
            write!(note, "rescued: {kept} files kept, {lost} lost")
        }
        Repair::Formatted => write!(note, "AUTOFORMAT: unreadable, formatted"),
        Repair::None if damaged.any() => {
            let mut names = heapless::String::<32>::new();
            for (broken, name) in [
                (damaged.config, "config "),
                (damaged.channels, "channels "),
                (damaged.device, "device "),
            ] {
                if broken {
                    let _ = names.push_str(name);
                }
            }
            write!(note, "{}broken", names.as_str())
        }
        Repair::None => match restored {
            Some(sequence) => write!(note, "settings restored from Oxi Backup #{sequence}"),
            None => return,
        },
    };
    if repair != Repair::None || damaged.any() {
        let _ = match restored {
            Some(sequence) => write!(note, "; backup #{sequence}"),
            None => write!(note, "; defaults"),
        };
    }
    oximesh_node::faults::report(
        oximesh_node::faults::Subsystem::Storage,
        oximesh_node::faults::Health::Degraded,
        format_args!("{}", note.as_str()),
    );
}

/// The backup's vaults and bonds into the state, after `state::init`,
/// read in place from the mapped backup page (no `Backup` on the stack).
#[inline(never)]
fn backup_extras() {
    if let Ok(extras) = oximesh_fw_nrf52::storage::read_backup_extras() {
        oximesh_node::oxi_backup::apply_extras(extras);
    }
}

/// The saved vaults and BLE bonds into the state, each read into a fixed
/// buffer on this frame (no heap); out of line so the buffers are gone once
/// boot moves on.
#[inline(never)]
fn apply_saved_files(storage: &Storage) {
    let mut vault = [0u8; oximesh_store::nexus_vault::FILE_LEN];
    state::apply_nexus_vault_file(storage.load_nexus_vault(&mut vault));
    let mut oxi = [0u8; oximesh_store::oxi_vault::LEN];
    state::apply_oxi_vault_file(storage.load_oxi_vault(&mut oxi));
    #[cfg(any(feature = "ble", feature = "ble-s140"))]
    {
        let mut bonds = [0u8; 512];
        state::set_ble_bonds(storage.load_ble_bonds(&mut bonds));
    }
}

/// MCUINFO's chip facts from FICR and UICR (C++ `formatMCUInfo`). Both are
/// memory-mapped and readable while the SoftDevice runs.
fn mcu_facts() -> oximesh_nexus::McuFacts {
    const FICR: usize = 0x1000_0000;
    const UICR: usize = 0x1000_1000;
    // SAFETY: FICR and UICR are read-only information registers, always mapped.
    let read = |address: usize| unsafe { core::ptr::read_volatile(address as *const u32) };
    oximesh_nexus::McuFacts::Nrf52 {
        part: read(FICR + 0x100),
        variant: read(FICR + 0x104),
        package: read(FICR + 0x108),
        ram_kb: read(FICR + 0x10C),
        flash_kb: read(FICR + 0x110),
        device_id: [read(FICR + 0x060), read(FICR + 0x064)],
        uicr_bl: read(UICR + 0x014),
        uicr_mbr: read(UICR + 0x018),
    }
}

/// Gives the satellite NodeDBs their storage before the NodeDB loads: static
/// arrays of the board's C++ caps (`[satellites]` in board.toml). A list the
/// C++ env excludes has length 0 and costs no RAM.
fn attach_satellites() {
    use oximesh_mesh::SatelliteSlot;
    use oximesh_proto::meshtastic::{DeviceMetrics, EnvironmentMetrics, PositionLite};
    static mut POSITIONS: [SatelliteSlot<PositionLite>; board::SATELLITE_POSITIONS] =
        [const { SatelliteSlot::Empty }; board::SATELLITE_POSITIONS];
    static mut TELEMETRY: [SatelliteSlot<DeviceMetrics>; board::SATELLITE_TELEMETRY] =
        [const { SatelliteSlot::Empty }; board::SATELLITE_TELEMETRY];
    static mut ENVIRONMENT: [SatelliteSlot<EnvironmentMetrics>; board::SATELLITE_ENVIRONMENT] =
        [const { SatelliteSlot::Empty }; board::SATELLITE_ENVIRONMENT];
    // The nRF52 builds leave the load and save code of these two lists out
    // (`no-metric-satellites`); a board that wants one has to bring it back.
    const _: () = assert!(board::SATELLITE_TELEMETRY == 0 && board::SATELLITE_ENVIRONMENT == 0);
    // SAFETY: called once at boot, before anything else touches the arrays;
    // the node table owns them from here on.
    unsafe {
        state::attach_satellites(
            &mut *core::ptr::addr_of_mut!(POSITIONS),
            &mut *core::ptr::addr_of_mut!(TELEMETRY),
            &mut *core::ptr::addr_of_mut!(ENVIRONMENT),
        );
    }
}
