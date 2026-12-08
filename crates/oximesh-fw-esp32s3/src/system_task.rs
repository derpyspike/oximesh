//! Platform metrics task for the status screen.

use embassy_time::{Duration, Timer};

use crate::state;

/// Samples heap usage and the internal chip temperature forever.
#[embassy_executor::task]
pub async fn run() {
    let mut temperature = crate::temp::CpuTemperature::new();

    loop {
        let stats = esp_alloc::HEAP.stats();
        state::set_memory_stats(
            stats.current_usage,
            stats.size,
            stats.size.saturating_sub(stats.current_usage),
        );
        if let Some(tenths) = temperature.read_tenths() {
            state::set_cpu_temp_celsius(tenths);
        }
        Timer::after(Duration::from_secs(1)).await;
    }
}
