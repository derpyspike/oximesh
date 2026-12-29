// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Firmware implementation of the command context.
//!
//! The command engine sees snapshots and small mutations. This file is the only
//! bridge between those commands and the shared runtime state, so handlers do
//! not reach into `state` directly.

use core::sync::atomic::Ordering;
use oximesh_proto::BufWriter;
use oximesh_proto::Codec;

use heapless::{String, Vec};
use oximesh_nexus::{
    ChannelSummary, CpuInfo, CpuSetError, LoRaInfo, NexusContext, NodeCounts, NodeSummary,
    PacketStats, PositionInfo, RxSummary, SystemInfo, TelemetryInfo, TimeInfo, TransportInfo,
    MAX_CHANNEL_VIEW,
};
use oximesh_proto::meshtastic::{Channel_, Config_, HardwareModel};

use crate::state;

/// Command context backed by the firmware's shared state.
pub struct NodeContext;

impl NexusContext for NodeContext {
    fn system(&self) -> SystemInfo {
        let user = state::our_user();
        let memory = state::memory_stats();
        SystemInfo {
            node_num: state::our_num(),
            long_name: String::try_from(user.long_name.as_str()).unwrap_or_default(),
            short_name: String::try_from(user.short_name.as_str()).unwrap_or_default(),
            firmware_version: crate::FIRMWARE_VERSION,
            commit: crate::GIT_HASH,
            hardware: hardware_name(user.hw_model),
            board: state::board_info(),
            role_id: user.role.0 as u8,
            boot_reason: state::boot_reason(),
            uptime_secs: (state::now_ms64() / 1000) as u32,
            heap_used: memory.used,
            heap_total: memory.total,
            heap_free: memory.free,
            heap_high_water: memory.high_water,
            cpu_temp_tenths: state::cpu_temp_tenths(),
        }
    }

    fn mcu_facts(&self) -> Option<oximesh_nexus::McuFacts> {
        state::mcu_facts()
    }

    fn random_sample(&self) -> u32 {
        state::random_u32()
    }

    fn ram(&self) -> oximesh_nexus::context::RamInfo {
        let stats = state::ram_stats();
        let (psram_total, psram_used) = state::psram_usage();
        oximesh_nexus::context::RamInfo {
            static_used: stats.static_used,
            stack_used: stats.stack_used,
            stack_total: stats.stack_total,
            psram_total,
            psram_used,
            heap_largest: state::largest_heap_block(),
        }
    }

    fn lora(&self) -> LoRaInfo {
        let config = state::config();
        let lora = config.lora().cloned().unwrap_or_default();
        LoRaInfo {
            spread_factor: lora.spread_factor,
            bandwidth: u32::from(lora.bandwidth),
            coding_rate: u32::from(lora.coding_rate),
            modem_preset: lora.modem_preset.0 as u32,
            use_preset: lora.use_preset,
            override_frequency_mhz: lora.override_frequency,
            tx_power_dbm: i32::from(lora.tx_power),
            ignore_mqtt: lora.ignore_mqtt,
            ok_to_mqtt: lora.config_ok_to_mqtt,
            rebroadcast_mode: config
                .device()
                .map(|device| device.rebroadcast_mode.0 as u32)
                .unwrap_or(0),
            region: lora.region.0 as u32,
        }
    }

    fn channels(&self) -> Vec<ChannelSummary, MAX_CHANNEL_VIEW> {
        let mut channels = Vec::new();
        for index in 0..MAX_CHANNEL_VIEW {
            let Some(entry) = state::channel_entry_for_index(index) else {
                continue;
            };
            let _ = channels.push(ChannelSummary {
                index: entry.index as u8,
                name: String::try_from(entry.settings.name.as_str()).unwrap_or_default(),
                role: channel_role_name(entry.role),
                role_id: entry.role.0 as u8,
                hash: entry.hash.as_u8(),
            });
        }
        channels
    }

    fn node_detail(&self, num: u32) -> Option<oximesh_nexus::NodeDetail> {
        critical_section::with(|cs| {
            let table = state::NODES.borrow(cs).borrow();
            let record = table.get(oximesh_mesh::NodeNum::from_u32(num))?;
            Some(oximesh_nexus::NodeDetail {
                summary: node_summary(record),
                hw_model: record.user.hw_model.0,
                licensed: record.user.is_licensed,
                key_verified: record.is_key_manually_verified,
                position: table
                    .position(record.num)
                    .map(|p| (p.latitude_i, p.longitude_i, p.altitude)),
                next_hop: record.next_hop,
                metrics: table
                    .device_metrics(record.num)
                    .map(|m| (m.voltage, m.battery_level, m.uptime_seconds)),
            })
        })
    }

    fn visit_nodes(&self, visit: &mut dyn FnMut(&NodeSummary)) {
        critical_section::with(|cs| {
            let table = state::NODES.borrow(cs).borrow();
            for record in table.iter() {
                if record.num.as_u32() == state::our_num() {
                    continue;
                }
                visit(&node_summary(record));
            }
        });
    }

    fn position(&self) -> Option<PositionInfo> {
        state::last_position().map(|position| PositionInfo {
            latitude_i: position.latitude_i,
            longitude_i: position.longitude_i,
            altitude: position.altitude,
            time: position.time,
        })
    }

    fn telemetry(&self) -> TelemetryInfo {
        let telemetry = state::device_telemetry();
        TelemetryInfo {
            battery_level: telemetry.battery_level,
            voltage_mv: telemetry.voltage_mv,
            channel_utilization: telemetry.channel_utilization,
            air_util_tx: telemetry.air_util_tx,
            uptime_secs: (state::now_ms64() / 1000) as u32,
        }
    }

    fn transports(&self) -> TransportInfo {
        let wifi = state::wifi_status();
        let mut ssid = String::new();
        for character in wifi.ssid.as_str().chars().take(32) {
            let _ = ssid.push(character);
        }
        TransportInfo {
            serial_active: state::PHONE_ACTIVE.load(Ordering::Relaxed),
            ble_enabled: cfg!(feature = "ble") && state::bluetooth_enabled(),
            ble_connected: state::BLE_CONNECTED.load(Ordering::Relaxed),
            ble_pin: state::ble_pin(),
            wifi_present: cfg!(feature = "wifi"),
            wifi_connected: wifi.connected,
            wifi_ssid: ssid,
            wifi_ip: wifi.ip,
            wifi_rssi: wifi.rssi,
            wifi_bssid: wifi.bssid,
            wifi_app: wifi.app,
        }
    }

    fn psram(&self) -> Option<(u32, u32)> {
        let (total, used) = state::psram_usage();
        Some((total as u32, total.saturating_sub(used) as u32))
    }

    fn stats(&self) -> PacketStats {
        PacketStats {
            rx_good: state::PACKETS_RX.load(Ordering::Relaxed),
            rx_bad: state::PACKETS_RX_BAD.load(Ordering::Relaxed),
            rx_dupe: state::PACKETS_RX_DUPE.load(Ordering::Relaxed),
            tx: state::PACKETS_TX.load(Ordering::Relaxed),
            tx_relay: state::PACKETS_TX_RELAY.load(Ordering::Relaxed),
            tx_relay_canceled: state::PACKETS_RELAY_CANCELED.load(Ordering::Relaxed),
            tx_drop: state::PACKETS_TX_DROP.load(Ordering::Relaxed),
            noise_dbm: crate::radio_stats::measured_noise_floor(),
        }
    }

    fn node_counts(&self) -> NodeCounts {
        // C++ NUM_ONLINE_SECS: heard within the last two hours.
        const ONLINE_SECS: u32 = 2 * 60 * 60;
        let now_ms = state::now_ms();
        let epoch = state::epoch_now();
        let our_num = state::our_num();
        critical_section::with(|cs| {
            let table = state::NODES.borrow(cs).borrow();
            // Our own node is not in the peer table; C++ counts it in the
            // total and as online.
            let mut counts = NodeCounts {
                total: 1,
                capacity: table.max_nodes(),
                online: 1,
                ..NodeCounts::default()
            };
            for record in table.iter() {
                if record.num.as_u32() == our_num {
                    continue;
                }
                counts.total += 1;
                let heard_recently = record.last_heard.is_some_and(|heard| {
                    now_ms.wrapping_sub(heard.as_millis()) / 1000 < ONLINE_SECS
                }) || record
                    .last_heard_epoch
                    .zip(epoch)
                    .is_some_and(|(heard, now)| now.saturating_sub(heard) < ONLINE_SECS);
                if heard_recently {
                    counts.online += 1;
                }
                if record.hops_away == Some(0) {
                    counts.direct += 1;
                }
                if record.is_favorite {
                    counts.favorites += 1;
                }
            }
            counts
        })
    }

    fn time(&self) -> TimeInfo {
        // Every OxiMesh time source is local (phone time, phone position,
        // SETTIME), which C++ rates RTCQualityNTP. Without one, C++ getTime()
        // counts from boot.
        match state::epoch_now() {
            Some(utc) => TimeInfo {
                utc,
                quality: "NTP",
            },
            None => TimeInfo {
                utc: (state::now_ms64() / 1000) as u32,
                quality: "None",
            },
        }
    }

    fn last_rx(&self) -> Option<RxSummary> {
        state::last_rx().map(|rx| RxSummary {
            from: rx.from,
            portnum: rx.portnum,
            rssi_dbm: rx.rssi_dbm,
            snr_q4: rx.snr_q4,
            frequency_error_hz: rx.frequency_error_hz,
            coding_rate: rx.coding_rate,
            hop_limit: rx.hop_limit,
            hop_start: rx.hop_start,
            relay_node: rx.relay_node,
            pki: rx.pki,
            via_mqtt: rx.via_mqtt,
            ok_to_mqtt: rx.ok_to_mqtt,
            signature: rx.signature,
        })
    }

    fn epoch_now(&self) -> Option<u32> {
        state::epoch_now()
    }

    fn set_epoch_seconds(&mut self, epoch: u32) {
        // C++ SETTIME: `perhapsSetRTC(RTCQualityNTP, &tv, true)`.
        state::set_wall_clock(state::ClockQuality::Ntp, epoch, true);
    }

    fn device_id(&self) -> Vec<u8, 16> {
        state::device_id()
    }

    fn requester(&self) -> u32 {
        super::request().0
    }

    fn request_channel(&self) -> u8 {
        super::request().1
    }

    fn request_to_us(&self) -> bool {
        super::request().2
    }

    fn request_dm(&self) -> bool {
        super::request_dm()
    }

    fn request_from_us(&self) -> bool {
        super::request().0 == state::our_num()
    }

    fn redirect_request(&mut self, from: u32, channel: u8, to_us: bool) {
        super::redirect_request(from, channel, to_us);
    }

    fn notification_available(&self) -> bool {
        oximesh_module::notification_present() || oximesh_module::rtttl::buzzer_present()
    }

    fn start_trace(&mut self, node: u32) -> oximesh_nexus::context::TraceStart {
        super::trace::start(node, None)
    }

    fn sf_airtime(&self, slot: usize) -> (f32, f32) {
        crate::airtime::sf_use(slot)
    }

    fn ble_power(&self) -> Option<oximesh_nexus::context::BlePower> {
        let hooks = crate::ble_power::hooks()?;
        Some(oximesh_nexus::context::BlePower {
            dbm: (hooks.get)(),
            settable: hooks.set.is_some(),
            help: hooks.help,
        })
    }

    fn set_ble_power(&mut self, dbm: i32) -> Option<i8> {
        (crate::ble_power::hooks()?.set?)(dbm)
    }

    fn start_trace_pinned(
        &mut self,
        node: u32,
        pin: oximesh_nexus::context::TxPin,
    ) -> oximesh_nexus::context::TraceStart {
        super::trace::start(node, Some(pin))
    }

    fn wait_for_readings(&self) -> bool {
        use super::deferred::Route;
        if !crate::sensors::present() {
            return false;
        }
        // A CLI takes one answer, at once: it gets the last reading, and
        // the next command the one started here.
        let at_once =
            super::current_request().is_none_or(|request| matches!(request.route, Route::Log));
        if at_once {
            crate::sensors::ask();
        }
        !at_once
    }

    fn environment(&self) -> Option<oximesh_nexus::context::EnvironmentReading> {
        let metrics = state::environment()?;
        Some(oximesh_nexus::context::EnvironmentReading {
            temperature: metrics.temperature().copied(),
            humidity: metrics.relative_humidity().copied(),
            pressure: metrics.barometric_pressure().copied(),
            lux: metrics.lux().copied(),
            uv_lux: metrics.uv_lux().copied(),
        })
    }

    fn power_reading(&self) -> Option<oximesh_nexus::context::PowerReading> {
        let metrics = state::power_metrics()?;
        Some(oximesh_nexus::context::PowerReading {
            channels: [
                (
                    metrics.ch1_voltage().copied(),
                    metrics.ch1_current().copied(),
                ),
                (
                    metrics.ch2_voltage().copied(),
                    metrics.ch2_current().copied(),
                ),
                (
                    metrics.ch3_voltage().copied(),
                    metrics.ch3_current().copied(),
                ),
            ],
        })
    }

    fn power_config(&self) -> oximesh_nexus::context::PowerConfigView {
        let power = state::config().power().cloned().unwrap_or_default();
        oximesh_nexus::context::PowerConfigView {
            power_saving: power.is_power_saving,
            shutdown_secs: power.on_battery_shutdown_after_secs,
            bluetooth_wait_secs: power.wait_bluetooth_secs,
            sds_secs: power.sds_secs,
            ls_secs: power.ls_secs,
            min_wake_secs: power.min_wake_secs,
        }
    }

    fn set_power_config(&mut self, change: oximesh_nexus::context::PowerChange) {
        use oximesh_nexus::context::PowerChange;
        state::edit_config(&mut |config| {
            let power = &mut config.power;
            match change {
                PowerChange::Saving(on) => power.is_power_saving = on,
                PowerChange::Shutdown(secs) => power.on_battery_shutdown_after_secs = secs,
                PowerChange::BluetoothWait(secs) => power.wait_bluetooth_secs = secs,
                PowerChange::Sds(secs) => power.sds_secs = secs,
                PowerChange::Ls(secs) => power.ls_secs = secs,
                PowerChange::MinWake(secs) => power.min_wake_secs = secs,
                PowerChange::AdcMultiplier(value) => power.adc_multiplier_override = value,
            }
        });
    }

    fn i2c_devices(&self) -> Vec<oximesh_nexus::context::I2cDevice, 16> {
        state::i2c_devices()
    }

    fn gps_status(&self) -> Option<oximesh_nexus::context::GpsStatus> {
        if state::gps_fitted() && !state::gps_on() {
            return Some(oximesh_nexus::context::GpsStatus {
                off: true,
                ..Default::default()
            });
        }
        // Present once the receiver has said anything (C++ isConnected).
        let status = state::gps_status();
        if status == crate::gps::GpsStatus::default() {
            return None;
        }
        let lock = status.fix_quality > 0;
        let position = self.position().filter(|_| lock);
        Some(oximesh_nexus::context::GpsStatus {
            off: false,
            lock,
            satellites: u32::from(status.total_used),
            // OxiMesh tracks HDOP; C++ prints its DOP here.
            pdop: f32::from(status.hdop_centi) / 100.0,
            latitude_i: position.map_or(0, |fix| fix.latitude_i),
            longitude_i: position.map_or(0, |fix| fix.longitude_i),
            altitude: position.map_or(0, |fix| fix.altitude),
        })
    }

    #[cfg(not(feature = "no-gpio"))]
    fn gpio_read(&mut self, pin: u8) -> Result<bool, oximesh_nexus::context::GpioError> {
        state::gpio_driver()
            .ok_or(oximesh_nexus::context::GpioError::Unavailable)?
            .read(pin)
    }

    #[cfg(not(feature = "no-gpio"))]
    fn gpio_write(&mut self, pin: u8, high: bool) -> Result<(), oximesh_nexus::context::GpioError> {
        state::gpio_driver()
            .ok_or(oximesh_nexus::context::GpioError::Unavailable)?
            .write(pin, high)
    }

    #[cfg(not(feature = "no-gpio"))]
    fn gpio_mode(
        &mut self,
        pin: u8,
        mode: oximesh_nexus::context::GpioMode,
    ) -> Result<(), oximesh_nexus::context::GpioError> {
        state::gpio_driver()
            .ok_or(oximesh_nexus::context::GpioError::Unavailable)?
            .mode(pin, mode)
    }

    fn ext_storage_present(&self) -> bool {
        state::ext_storage_present()
    }

    fn signal_log(
        &self,
        newest: usize,
        visit: &mut dyn FnMut(&oximesh_nexus::context::SignalEntry),
    ) {
        super::scan::visit_log(newest, visit);
    }

    fn signal_log_len(&self) -> usize {
        super::scan::log_len()
    }

    fn noise_floor(&self) -> i32 {
        crate::radio_stats::noise_floor()
    }

    fn chip_states(&self) -> Option<[u32; 8]> {
        Some(crate::radio_stats::chip_counts())
    }

    fn reset_chip_states(&mut self) {
        crate::radio_stats::reset_chip_counts();
    }

    fn start_netscan(&mut self) -> oximesh_nexus::context::ScanStart {
        super::scan::start_netscan()
    }

    fn start_clientscan(&mut self, secs: u32, text: &str) -> oximesh_nexus::context::ScanStart {
        super::scan::start_clientscan(secs, text)
    }

    fn start_noise(&mut self) -> bool {
        super::scan::start_noise()
    }

    fn start_preset_scan(
        &mut self,
        preset: oximesh_nexus::context::ScanPreset,
        minutes: u8,
        total: Option<u8>,
    ) -> oximesh_nexus::context::PresetScanStart {
        crate::preset_scan::start(preset, minutes, total)
    }

    fn cancel_preset_scan(&mut self) -> bool {
        crate::preset_scan::cancel()
    }

    #[cfg(feature = "persona-rnode")]
    fn rnode(&self) -> Option<oximesh_nexus::context::RNodeView> {
        Some(crate::rnode::view())
    }

    fn jencore(&self) -> Option<oximesh_nexus::context::JenCoreView> {
        use core::sync::atomic::Ordering::Relaxed;
        if !crate::jencore::BUILT {
            return None;
        }
        let now = state::now_ms();
        let (counters, identity, node_type, neighbors) = crate::jencore::peek(|repeater| {
            repeater.map_or(
                (Default::default(), None, 0x02, heapless::Vec::new()),
                |repeater| {
                    (
                        repeater.counters,
                        repeater
                            .identity
                            .as_ref()
                            .map(|identity| identity.public_key),
                        repeater.node_type,
                        heapless::Vec::from_slice(repeater.neighbors()).unwrap_or_default(),
                    )
                },
            )
        });
        let discovery_active = crate::jencore::peek(|repeater| repeater.is_some())
            && crate::jencore::with(|repeater| repeater.discovery_active(now));
        Some(oximesh_nexus::context::JenCoreView {
            counters,
            identity,
            node_type,
            contacts: crate::jc_companion::contact_count(),
            hybrid: crate::jencore::hybrid(),
            policy: crate::jencore::policy(),
            neighbors,
            discovery_active,
            meshtastic: oximesh_nexus::context::MeshtasticContention {
                rx_good: state::PACKETS_RX.load(Relaxed),
                rx_bad: state::PACKETS_RX_BAD.load(Relaxed),
                tx_good: state::PACKETS_TX.load(Relaxed),
                cad_busy: state::MESHTASTIC_CAD_BUSY.load(Relaxed),
                tx_airtime_ms: state::MESHTASTIC_TX_AIRTIME_MS.load(Relaxed),
                rx_airtime_ms: state::MESHTASTIC_RX_AIRTIME_MS.load(Relaxed),
                channel_util: crate::airtime::channel_utilization_percent(),
                tx_util: crate::airtime::tx_utilization_percent(),
            },
        })
    }

    fn update_jencore_policy(
        &mut self,
        change: &mut dyn FnMut(&mut oximesh_meshcore::policy::Policy),
    ) {
        crate::jencore::update_policy(change);
    }

    fn set_jencore_hybrid(&mut self, on: bool) -> bool {
        crate::jencore::set_hybrid(on);
        crate::jencore::BUILT
    }

    fn jencore_discover(&mut self) -> Option<u32> {
        crate::jencore::discover()
    }

    fn jencore_advert(&mut self, flood: bool) -> bool {
        crate::jencore::advert_now(flood)
    }

    fn jencore_advert_schedule_changed(&mut self) {
        crate::jencore::refresh_advert_schedule();
    }

    #[cfg(feature = "oxicore-repeater-admin")]
    fn jencore_admin(&self) -> Option<(oximesh_meshcore::admin::Access, u8)> {
        Some((crate::jc_admin::access(), crate::jc_admin::clients()))
    }

    #[cfg(feature = "oxicore-repeater-admin")]
    fn set_jencore_admin(&mut self, access: oximesh_meshcore::admin::Access) {
        crate::jc_admin::set_access(access);
    }

    #[cfg(feature = "oxicore-room-server")]
    fn jencore_room(&self) -> Option<oximesh_meshcore::room::View> {
        Some(crate::jc_room::view())
    }

    #[cfg(feature = "oxicore-room-server")]
    fn set_jencore_room(
        &mut self,
        settings: oximesh_meshcore::room::Settings,
    ) -> Result<(), oximesh_meshcore::room::StartError> {
        crate::jc_room::set(settings)
    }

    #[cfg(feature = "oxicore-room-server")]
    fn jencore_room_post(&mut self, text: &str) -> bool {
        crate::jc_room::post(text)
    }

    #[cfg(feature = "oxicore-room-server")]
    fn jencore_room_advert(&mut self, flood: bool) -> bool {
        crate::jc_room::advert_now(flood)
    }

    #[cfg(feature = "oxicore-room-server")]
    fn jencore_room_reset(&mut self) {
        crate::jc_room::reset();
    }

    fn jencore_contacts(&self, visit: &mut dyn FnMut(u32, &str, &[u8; 32])) {
        for (num, name, key) in crate::jc_companion::contacts() {
            visit(num, &name, &key);
        }
    }

    fn jencore_contact(&self, name: &str) -> Option<(heapless::String<32>, [u8; 32])> {
        crate::jc_companion::contacts()
            .into_iter()
            .find(|(_, contact, _)| !contact.is_empty() && contact.eq_ignore_ascii_case(name))
            .map(|(_, contact, key)| {
                let mut keep = contact.len().min(31);
                while !contact.is_char_boundary(keep) {
                    keep -= 1;
                }
                (
                    heapless::String::try_from(&contact[..keep]).unwrap_or_default(),
                    key,
                )
            })
    }

    fn jencore_trace_active(&self) -> bool {
        crate::nexus::jctrace::active()
    }

    fn jencore_start_trace(
        &mut self,
        ping: bool,
        hashes: &[u8],
        size: u8,
        hops: u8,
    ) -> Option<u32> {
        crate::nexus::jctrace::start(ping, hashes, size, hops)
    }

    fn hop_scale(&self) -> Option<oximesh_nexus::context::HopScaleView> {
        Some(crate::hop_scaling::inspect(|hs| {
            let per_hop = hs.last_per_hop_counts();
            let trend = hs.last_trend_stats();
            oximesh_nexus::context::HopScaleView {
                entries: hs.entry_count(),
                fill_pct: hs.fill_percentage(),
                sampling: hs.sampling_denominator(),
                filtering: hs.filtering_denominator(),
                suggested_hop: hs.last_suggested_hop(),
                required_hop: hs.last_required_hop(),
                politeness: hs.politeness(),
                per_hop: per_hop.per_hop,
                per_hop_total: per_hop.total,
                trend: [
                    trend.new_this_hour,
                    trend.returning_this_hour,
                    trend.lapsed_since_last_hour,
                    trend.older_than_4h,
                    trend.aging_out,
                ],
                per_hour: trend.scaled_per_hour,
                user_hop: state::hop_limit(),
            }
        }))
    }

    fn chip_power(&self) -> i32 {
        i32::from(state::chip_power(state::tx_power_dbm()))
    }

    fn screen_brightness(&self) -> Option<u8> {
        Some(state::screen_brightness())
    }

    fn set_screen_brightness(&mut self, level: u8) {
        state::set_screen_brightness(level);
    }

    #[cfg(not(feature = "no-gpio"))]
    fn gpio_watch_changed(&mut self) {
        state::GPIO_WATCH_CHANGED.signal(());
    }

    #[cfg(not(feature = "no-gpio"))]
    fn gpio_watch_loaded(&mut self) {
        state::gpio_watch_loaded();
    }

    #[cfg(not(feature = "no-gpio"))]
    fn gpio_watch_started(&mut self, pin: u8) {
        let high = self.gpio_read(pin).unwrap_or(false);
        state::with_gpio_watch_prev(|prev| {
            if high {
                *prev |= 1 << pin;
            } else {
                *prev &= !(1 << pin);
            }
        });
    }

    fn voltage_mv(&self, channel: u8) -> u16 {
        // C++ `getVoltageReadingMv`: the battery (else the first power
        // channel), or power channels 2 and 3.
        let power = state::power_metrics();
        let channel_mv = |volts: Option<&f32>| volts.map_or(0, |v| (v * 1000.0).max(0.0) as u16);
        match channel {
            0 => match self.telemetry().voltage_mv.filter(|&mv| mv > 0) {
                Some(mv) => mv.min(u32::from(u16::MAX)) as u16,
                None => power.map_or(0, |p| channel_mv(p.ch1_voltage())),
            },
            1 => power.map_or(0, |p| channel_mv(p.ch2_voltage())),
            2 => power.map_or(0, |p| channel_mv(p.ch3_voltage())),
            _ => 0,
        }
    }

    fn hibernating(&self) -> bool {
        state::hibernating()
    }

    fn set_hibernating(&mut self, on: bool) {
        state::set_hibernating(on);
    }

    fn with_volt_runtime(
        &mut self,
        f: &mut dyn FnMut(&mut oximesh_nexus::commands::volt::Runtime),
    ) {
        state::with_volt_runtime(|runtime| f(runtime));
    }

    fn replay_count(&self) -> usize {
        super::security::replay_count()
    }

    fn request_signature(&self) -> oximesh_nexus::context::RequestSignature {
        super::current_request()
            .map(|request| request.signature)
            .unwrap_or_default()
    }

    #[cfg(not(feature = "no-cmd-watch"))]
    fn with_watchlist(
        &mut self,
        f: &mut dyn FnMut(&mut oximesh_nexus::commands::watch::Watchlist),
    ) {
        state::with_watchlist(|list| f(list));
    }

    fn ring_bell(&mut self) {
        oximesh_module::ring_bell();
        // The ringtone too. Jenny (2026-11-28): BELL always sounds, whatever
        // the buzzer mode and alert settings (C++ gates it on them).
        if oximesh_module::rtttl::buzzer_present() {
            let ringtone = state::ringtone();
            oximesh_module::rtttl::play(if ringtone.is_empty() {
                oximesh_module::rtttl::DEFAULT_RINGTONE
            } else {
                ringtone.as_str()
            });
        }
    }

    fn play_rtttl(&mut self, melody: &str, always: bool) {
        // C++ `playRTTTL`: on the PWM buzzer when it may sound; boards
        // without one stay silent and still answer. STARWARS (`always`)
        // ignores the buzzer mode (Jenny, 2026-11-28).
        let notification = state::module_config()
            .external_notification()
            .cloned()
            .unwrap_or_default();
        let allowed = notification.use_pwm && can_buzz();
        if oximesh_module::rtttl::buzzer_present() && (always || allowed) {
            oximesh_module::rtttl::play(melody);
        }
    }

    fn run_macro_sequence(&mut self, commands: &str) -> bool {
        super::automation::start_sequence(commands)
    }

    fn cron_added(&mut self, slot: usize) {
        super::automation::cron_added(slot);
    }

    fn send_text(&mut self, to: u32, channel: u8, text: &str, want_ack: bool) {
        let mut data = oximesh_proto::meshtastic::Data::default();
        data.set_portnum(oximesh_proto::meshtastic::PortNum::TextMessageApp);
        data.set_payload(Vec::from_slice(text.as_bytes()).unwrap_or_default());
        send_local(to, channel, want_ack, data);
    }

    fn send_text_pinned(
        &mut self,
        to: u32,
        channel: u8,
        text: &str,
        pin: oximesh_nexus::context::TxPin,
    ) -> bool {
        use oximesh_proto::meshtastic::{MeshPacket, MeshPacket_};
        let mut data = oximesh_proto::meshtastic::Data::default();
        data.set_portnum(oximesh_proto::meshtastic::PortNum::TextMessageApp);
        data.set_payload(Vec::from_slice(text.as_bytes()).unwrap_or_default());
        let id = state::next_packet_id();
        let mut packet = MeshPacket::default();
        packet
            .set_to(to)
            .set_channel(channel)
            .set_id(id)
            .set_hop_limit(state::hop_limit());
        packet.payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(data));
        // Queued but not sent yet: pin it before the radio picks it up.
        crate::split_tx::pin(id, pin);
        state::RADIO_COMMANDS
            .try_send(state::RadioCommand::SendPacket(packet))
            .is_ok()
    }

    #[cfg(feature = "module-traffic-management")]
    fn traffic_management(&self) -> Option<oximesh_nexus::context::TrafficManagement> {
        let config = state::traffic_management_config();
        let stats = crate::traffic_management::stats().unwrap_or_default();
        Some(oximesh_nexus::context::TrafficManagement {
            position_interval: config.position_min_interval_secs,
            rate_window: config.rate_limit_window_secs,
            rate_max: config.rate_limit_max_packets,
            unknown_max: config.unknown_packet_threshold,
            positions: stats.positions,
            rate_limited: stats.rate_limited,
            unknown: stats.unknown,
        })
    }

    #[cfg(feature = "module-traffic-management")]
    fn set_traffic_management(
        &mut self,
        setting: oximesh_nexus::context::TrafficSetting,
        value: u32,
    ) {
        use oximesh_nexus::context::TrafficSetting;
        let mut modules = state::module_config();
        let mut config = crate::modules::traffic_management_config(&modules);
        match setting {
            TrafficSetting::PositionInterval => config.position_min_interval_secs = value,
            TrafficSetting::RateWindow => config.rate_limit_window_secs = value,
            TrafficSetting::RateMax => config.rate_limit_max_packets = value,
            TrafficSetting::UnknownMax => config.unknown_packet_threshold = value,
        }
        modules.set_traffic_management(config);
        state::set_module_config(modules);
        state::request_save(state::SaveRequest::ModuleConfig);
    }

    #[cfg(feature = "module-traffic-management")]
    fn reset_traffic_management(&mut self) {
        crate::traffic_management::reset_stats();
    }

    fn send_status(&mut self, text: &str, channel: u8) {
        // C++ copies into status[80]: 79 bytes and the terminator.
        let end = (0..=text.len().min(79))
            .rev()
            .find(|&end| text.is_char_boundary(end))
            .unwrap_or(0);
        let message = oximesh_proto::meshtastic::StatusMessage {
            status: String::try_from(&text[..end]).unwrap_or_default(),
        };
        let mut data = oximesh_proto::meshtastic::Data::default();
        if oximesh_mesh::payload::encode_status_message(&message, &mut data).is_ok() {
            send_local(0xFFFF_FFFF, channel, false, data);
        }
    }

    fn send_position(&mut self, to: u32, channel: u8) {
        let Some(position) = state::last_position() else {
            return;
        };
        let mut data = oximesh_proto::meshtastic::Data::default();
        // Cut to the channel's precision, as every position we send (C++
        // `Router::send`).
        let precision =
            crate::position::precision_for_channel(&state::channels().channels, channel.into());
        if oximesh_mesh::payload::encode_position(&position, &mut data).is_ok()
            && crate::position::cut_data(&mut data, precision)
        {
            send_local(to, channel, false, data);
        }
    }

    fn inject_nodeinfo(
        &mut self,
        from: u32,
        channel: u8,
        hop_limit: u8,
        hop_start: u8,
        ok_to_mqtt: bool,
    ) -> bool {
        use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum, User};
        let source = if from == state::our_num() {
            Some(state::our_user())
        } else {
            critical_section::with(|cs| {
                state::NODES
                    .borrow(cs)
                    .borrow()
                    .get(oximesh_mesh::NodeNum::from_u32(from))
                    .map(|record| record.user.clone())
            })
        };
        let Some(source) = source.filter(|user| !user.long_name.is_empty()) else {
            return false;
        };
        // C++ copies these fields from the NodeDB entry.
        let mut user = User::default();
        let mut id = String::<16>::new();
        let _ = core::fmt::Write::write_fmt(&mut id, format_args!("!{from:08x}"));
        user.id = id;
        user.long_name = source.long_name.clone();
        user.short_name = source.short_name.clone();
        user.hw_model = source.hw_model;
        user.is_licensed = source.is_licensed;
        user.role = source.role;
        user.public_key = source.public_key.clone();
        let mut data = Data::default();
        if oximesh_mesh::payload::encode_user(&user, &mut data).is_err() {
            return false;
        }
        data.set_portnum(PortNum::NodeinfoApp);
        if ok_to_mqtt {
            data.set_bitfield(data.bitfield().copied().unwrap_or(0) | 0x01);
        }
        let mut packet = MeshPacket::default();
        packet
            .set_from(from)
            .set_to(0xFFFF_FFFF)
            .set_channel(channel)
            .set_hop_limit(hop_limit & 7)
            .set_hop_start(hop_start & 7);
        packet.payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(data));
        let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::SendInjected(packet));
        true
    }

    fn channel_slot(&self, index: u8) -> Option<oximesh_nexus::context::ChannelSlot> {
        if index >= 8 {
            return None;
        }
        let file = state::channels();
        let channel = file
            .channels
            .iter()
            .find(|channel| channel.index == index as i8);
        let mut slot = oximesh_nexus::context::ChannelSlot {
            index,
            ..Default::default()
        };
        if let Some(channel) = channel {
            slot.role = channel.role.0 as u8;
            if let Some(settings) = channel.settings() {
                slot.name = String::try_from(settings.name.as_str()).unwrap_or_default();
                slot.psk = Vec::from_slice(&settings.psk).unwrap_or_default();
            }
        }
        Some(slot)
    }

    fn write_channel_slot(&mut self, slot: &oximesh_nexus::context::ChannelSlot) -> bool {
        use oximesh_proto::meshtastic::{Channel, Channel_};
        let file = state::channels();
        let mut channel = file
            .channels
            .iter()
            .find(|channel| channel.index == slot.index as i8)
            .cloned()
            .unwrap_or_else(|| Channel {
                index: slot.index as i8,
                ..Default::default()
            });
        channel.role = Channel_::Role(i32::from(slot.role));
        let mut settings = channel.settings().cloned().unwrap_or_default();
        settings.name = String::try_from(slot.name.as_str()).unwrap_or_default();
        settings.psk = Vec::from_slice(&slot.psk).unwrap_or_default();
        channel.set_settings(settings);
        if !crate::admin::set_channel(channel) {
            return false;
        }
        state::request_save(state::SaveRequest::Channels);
        let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::SendNodeInfo);
        true
    }

    fn is_trusted_channel_name(&self, name: &str) -> bool {
        state::is_nexus_channel_name(name)
    }

    fn encode_shared_contact(&self, num: u32, out: &mut [u8]) -> Option<usize> {
        use micropb::PbEncoder;
        let record = critical_section::with(|cs| {
            state::NODES
                .borrow(cs)
                .borrow()
                .get(oximesh_mesh::NodeNum::from_u32(num))
                .cloned()
        })?;
        // C++ fills id, names, hardware, role and key from the NodeDB entry.
        let mut user = oximesh_proto::meshtastic::User::default();
        let mut id = String::<16>::new();
        let _ = core::fmt::Write::write_fmt(&mut id, format_args!("!{num:08x}"));
        user.id = id;
        user.long_name = record.user.long_name.clone();
        user.short_name = record.user.short_name.clone();
        user.hw_model = record.user.hw_model;
        user.role = record.user.role;
        user.public_key = record.user.public_key.clone();
        // nanopb always writes the fixed 6-byte macaddr, zeros here.
        user.macaddr = Vec::from_slice(&[0; 6]).expect("6 bytes");
        let mut contact = oximesh_proto::meshtastic::SharedContact {
            node_num: num,
            ..Default::default()
        };
        contact.set_user(user);
        let mut buffer = Vec::<u8, 256>::new();
        let mut encoder = PbEncoder::new(BufWriter::new(&mut buffer));
        contact.encode_buf(&mut encoder).ok()?;
        let bytes = buffer;
        out.get_mut(..bytes.len())?.copy_from_slice(&bytes);
        Some(bytes.len())
    }

    fn decode_shared_contact(&self, bytes: &[u8]) -> Option<oximesh_nexus::context::ContactView> {
        decode_contact(bytes).map(|contact| contact_view(&contact))
    }

    fn add_shared_contact(&mut self, bytes: &[u8]) -> Option<oximesh_nexus::context::ContactView> {
        let contact = decode_contact(bytes)?;
        let view = contact_view(&contact);
        state::upsert_contact(
            contact.node_num,
            contact.user.clone(),
            contact.should_ignore,
            contact.manually_verified,
        );
        Some(view)
    }

    fn apply_config_value(&mut self, change: oximesh_nexus::context::ConfigValue) {
        use oximesh_nexus::context::ConfigValue;
        use oximesh_proto::meshtastic::Config_::PositionConfig_::GpsMode;
        match change {
            ConfigValue::NodeInfo(secs) => {
                let mut device = state::config().device;
                device.node_info_broadcast_secs = secs;
                crate::admin::set_device_config(device);
                state::request_save(state::SaveRequest::Config);
            }
            ConfigValue::Location(latitude_i, longitude_i) => {
                let mut fix = oximesh_proto::meshtastic::Position::default();
                fix.set_latitude_i(latitude_i);
                fix.set_longitude_i(longitude_i);
                if let Some(epoch) = state::epoch_now() {
                    fix.set_time(epoch);
                }
                state::set_fixed_position(fix);
            }
            ConfigValue::DeviceTelemetry(_)
            | ConfigValue::EnvironmentTelemetry(_)
            | ConfigValue::PowerTelemetry(_) => {
                state::edit_telemetry(&mut |telemetry| match change {
                    ConfigValue::DeviceTelemetry(secs) => telemetry.device_update_interval = secs,
                    ConfigValue::EnvironmentTelemetry(secs) => {
                        telemetry.environment_update_interval = secs
                    }
                    ConfigValue::PowerTelemetry(secs) => telemetry.power_update_interval = secs,
                    _ => {}
                });
            }
            _ => state::edit_config(&mut |config| {
                let position = &mut config.position;
                match change {
                    ConfigValue::Position(secs) => position.position_broadcast_secs = secs,
                    ConfigValue::SmartPosition(on) => {
                        position.position_broadcast_smart_enabled = on
                    }
                    ConfigValue::FixedPosition(on) => position.fixed_position = on,
                    // C++ sets the deprecated gps_enabled, which its GPS
                    // never reads (OFF did nothing, ON only after the boot
                    // conversion): fixed to the mode the GPS follows.
                    ConfigValue::Gps(true) => position.gps_mode = GpsMode::Enabled,
                    ConfigValue::Gps(false) => position.gps_mode = GpsMode::Disabled,
                    _ => {}
                }
            }),
        }
    }

    fn set_role(&mut self, role: u8, ram: bool) {
        use oximesh_proto::meshtastic::Config_::DeviceConfig_::Role;
        let role = Role(i32::from(role));
        if ram {
            // C++ SETROLE ... RAM: config, owner and role defaults in RAM,
            // NodeInfo soon, nothing saved.
            let mut config = state::config();
            let mut device = config.device().cloned().unwrap_or_default();
            device.role = role;
            config.set_device(device);
            let mut modules = state::module_config();
            let mut owner = state::our_user();
            owner.set_role(role);
            crate::role_defaults::install(role, &mut config, &mut modules, &mut owner);
            state::set_config(config);
            state::set_module_config(modules);
            state::set_owner(owner);
        } else {
            let mut device = state::config().device().cloned().unwrap_or_default();
            device.role = role;
            crate::admin::set_device_config(device);
            state::request_save(state::SaveRequest::Config);
        }
        let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::SendNodeInfo);
    }

    fn set_tx_power(&mut self, dbm: i8) {
        state::edit_lora(&|lora| {
            lora.set_tx_power(dbm);
        });
        let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::ReloadLink);
    }

    fn set_ignore_mqtt(&mut self, ignore: bool) {
        state::edit_lora(&|lora| {
            lora.set_ignore_mqtt(ignore);
        });
    }

    #[cfg(not(feature = "no-cmd-lna"))]
    fn lna_control(&self) -> oximesh_nexus::context::LnaControl {
        state::lna_control()
    }

    #[cfg(not(feature = "no-cmd-lna"))]
    fn set_lna(&mut self, enabled: bool) {
        use oximesh_proto::meshtastic::Config_::LoRaConfig_::FEM_LNA_Mode;
        // Switches the LNA for the next receive.
        state::edit_lora(&|lora| {
            lora.set_fem_lna_mode(if enabled {
                FEM_LNA_Mode::Enabled
            } else {
                FEM_LNA_Mode::Disabled
            });
        });
        let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::ReloadLink);
    }

    fn stage_lora(&mut self, change: oximesh_nexus::context::LoraStage) {
        use oximesh_nexus::context::LoraStage;
        let mut lora = state::staged_lora();
        if let LoraStage::Manual {
            sf,
            bw,
            cr,
            freq_mhz,
            region,
        } = change
        {
            lora.set_use_preset(false);
            lora.set_spread_factor(u32::from(sf));
            lora.set_bandwidth(bw);
            lora.set_coding_rate(cr);
            lora.set_override_frequency(freq_mhz);
            if let Some(region) = region {
                lora.set_region(oximesh_proto::meshtastic::Config_::LoRaConfig_::RegionCode(
                    region as i32,
                ));
            }
        }
        state::stage_lora(lora);
    }

    fn alt_modem(&self) -> Option<oximesh_nexus::context::AltModem> {
        crate::alt_modem::wanted()
    }

    fn stage_alt_modem(&mut self, setting: Option<oximesh_nexus::context::AltModem>) -> bool {
        if setting.is_some_and(|modem| !crate::alt_modem::supported(modem)) {
            return false;
        }
        crate::alt_modem::stage(setting);
        true
    }

    fn convolutional(&self) -> u8 {
        crate::convolutional::raw()
    }

    fn set_convolutional(&mut self, raw: u8) -> oximesh_nexus::context::ConvolutionalChange {
        use oximesh_nexus::context::ConvolutionalChange;
        if !crate::convolutional::supported() {
            return ConvolutionalChange::Unsupported;
        }
        // C++: refused while an alternate modem runs (as last asked)
        if raw != 0 && crate::alt_modem::wanted().is_some() {
            return ConvolutionalChange::AltModem;
        }
        crate::convolutional::set(raw);
        ConvolutionalChange::Done
    }

    fn adsb(&self) -> oximesh_nexus::context::AdsbStatus {
        let (frames, bad) = crate::adsb::counts();
        oximesh_nexus::context::AdsbStatus {
            supported: crate::adsb::supported(),
            on: crate::adsb::wanted(),
            frames,
            bad,
            jraw: crate::raw_tunnel::enabled(),
        }
    }

    fn stage_adsb(&mut self, on: bool) -> bool {
        if on && !crate::adsb::supported() {
            return false;
        }
        crate::adsb::stage(on);
        true
    }

    fn tier_radio(&mut self, action: oximesh_nexus::context::TierRadio) -> bool {
        use oximesh_nexus::context::{LoraStage, TierRadio};
        match action {
            // A TIER preset's main link, staged like PRESET. With bridges
            // C++ also turns JenCore on (RAM; SAVE keeps it) and the RNode
            // engine to BRIDGE; OxiMesh's RNode is a persona without modes.
            TierRadio::StageLora {
                sf,
                bw_khz,
                freq_mhz,
                bridges,
            } => {
                if bridges && crate::jencore::BUILT {
                    state::with_nexus_vault(|vault| {
                        oximesh_nexus::jencore::update(vault, |config| config.enabled = true)
                    });
                }
                let bw = if (bw_khz - 62.5).abs() < 0.01 {
                    62
                } else {
                    bw_khz as u16
                };
                self.stage_lora(LoraStage::Manual {
                    sf,
                    bw,
                    cr: 5,
                    freq_mhz,
                    region: None,
                });
                true
            }
            // The radio task hands the vault's table (empty with TIER off)
            // to the radio on a link reload; radios without side detectors
            // ignore it. The chip's verdict is logged there.
            TierRadio::Apply | TierRadio::Clear => state::RADIO_COMMANDS
                .try_send(state::RadioCommand::ReloadLink)
                .is_ok(),
        }
    }

    fn radio_status(&self) -> oximesh_nexus::context::RadioStatus {
        let link = state::link_config();
        let (sf, bw_khz, cr) = match link.modulation {
            oximesh_radio::Modulation::Lora(params) => (
                params.spreading_factor,
                params.bandwidth_hz as f32 / 1000.0,
                params.coding_rate,
            ),
            _ => (0, 0.0, 0),
        };
        let sync = match link.sync_word {
            oximesh_radio::SyncWord::Lora(register) => state::sync_byte(register),
            _ => 0,
        };
        oximesh_nexus::context::RadioStatus {
            freq_mhz: link.frequency_hz as f32 / 1_000_000.0,
            bw_khz,
            sf,
            cr,
            preamble: match link.preamble {
                oximesh_radio::Preamble::LoraSymbols(symbols)
                | oximesh_radio::Preamble::Bits(symbols) => symbols,
            },
            slot_ms: crate::airtime::slot_time_ms(&link),
            sync_byte: sync,
            chip_power_dbm: i32::from(state::chip_power(state::tx_power_dbm())),
            hybrid: crate::jencore::BUILT.then(crate::jencore::hybrid),
            jencore: crate::jencore::BUILT.then(crate::jencore::enabled),
            rnode: false,
        }
    }

    fn request_backup(&mut self) {
        state::request_save(state::SaveRequest::BackupPreferences);
    }

    fn request_restore(&mut self) {
        state::request_save(state::SaveRequest::RestorePreferences);
    }

    fn reboot(&mut self, seconds: u32) {
        state::request_reset(seconds as i32);
    }

    #[cfg(not(feature = "no-cmd-bleota"))]
    fn ble_dfu(&mut self, seconds: u32) -> bool {
        state::request_ble_dfu(seconds as i32)
    }

    fn set_tx_enabled(&mut self, enabled: bool) {
        state::edit_lora(&|lora| {
            lora.set_tx_enabled(enabled);
        });
    }

    fn tx_blocked(&self) -> Option<&'static str> {
        #[cfg(feature = "persona-rnode")]
        if crate::rnode::standalone() {
            return Some("JRNODE is STANDALONE");
        }
        (!state::tx_enabled()).then_some("transmitter is off")
    }

    fn set_owner_names(&mut self, short: Option<&str>, long: &str) {
        let mut owner = state::our_user();
        if let Some(short) = short {
            owner.set_short_name(String::try_from(short).unwrap_or_default());
        }
        owner.set_long_name(String::try_from(long).unwrap_or_default());
        state::set_owner(owner);
        state::request_save(state::SaveRequest::Device);
    }

    fn fix_own_record(&mut self) -> Option<heapless::String<32>> {
        let fixed = state::fix_own_record()?;
        if !fixed.is_empty() {
            state::mark_nodes_dirty();
        }
        Some(fixed)
    }

    fn owner_hw_model(&self) -> i32 {
        state::our_user().hw_model.0
    }

    fn set_owner_hw_model(&mut self, model: i32) {
        state::set_owner_hw_model(HardwareModel(model));
        state::request_save(state::SaveRequest::Device);
    }

    fn node_device_metrics(&self, num: u32) -> Option<Option<(f32, f32)>> {
        state::node_device_metrics(num)
    }

    fn is_admin_key(&self, key: &[u8; 32]) -> bool {
        state::is_admin_key(key)
    }

    fn config_view(&self) -> oximesh_nexus::context::ConfigView {
        let config = state::config();
        let modules = state::module_config();
        let device = config.device().cloned().unwrap_or_default();
        let position = config.position().cloned().unwrap_or_default();
        let telemetry = modules.telemetry().cloned().unwrap_or_default();
        oximesh_nexus::context::ConfigView {
            role: device.role.0 as u8,
            node_info_secs: device.node_info_broadcast_secs,
            device_telemetry_secs: telemetry.device_update_interval,
            environment_secs: telemetry.environment_update_interval,
            power_secs: telemetry.power_update_interval,
            position_secs: position.position_broadcast_secs,
            position_flags: position.position_flags,
            smart_position: position.position_broadcast_smart_enabled,
            // The running state: the deprecated `gps_enabled` is cleared
            // once converted to `gps_mode`, so it always read 0.
            gps_enabled: state::gps_fitted() && state::gps_on(),
            fixed_position: position.fixed_position,
            position: state::last_position()
                .map(|position| (position.latitude_i, position.longitude_i)),
        }
    }

    fn apply_good_practices(&mut self) -> u32 {
        const TWELVE_HOURS: u32 = 43_200;
        const DAY: u32 = 86_400;
        state::edit_config(&mut |config| {
            config.device.node_info_broadcast_secs = 259_200;
            config.position.position_broadcast_secs = 259_200;
            config.position.position_broadcast_smart_enabled = false;
        });
        let mut bumped = 0;
        state::edit_telemetry(&mut |telemetry| {
            for (enabled, interval) in [
                (
                    telemetry.device_telemetry_enabled,
                    &mut telemetry.device_update_interval,
                ),
                (
                    telemetry.environment_measurement_enabled,
                    &mut telemetry.environment_update_interval,
                ),
                (
                    telemetry.air_quality_enabled,
                    &mut telemetry.air_quality_interval,
                ),
                (
                    telemetry.power_measurement_enabled,
                    &mut telemetry.power_update_interval,
                ),
                (
                    telemetry.health_measurement_enabled,
                    &mut telemetry.health_update_interval,
                ),
            ] {
                if enabled && *interval > 0 && *interval < TWELVE_HOURS {
                    *interval = DAY;
                    bumped += 1;
                }
            }
        });
        bumped
    }

    fn loaded_modules(&self) -> heapless::Vec<&'static str, 32> {
        crate::modules::cpp_module_names()
    }

    fn own_public_key(&self) -> Option<[u8; 32]> {
        state::pki_identity().map(|identity| *identity.public_key())
    }

    fn now_ms(&self) -> u32 {
        state::now_ms()
    }

    fn clear_stats(&mut self) {
        let now = state::now_ms();
        state::with_traffic(|stats| stats.clear(now));
        crate::firewall::clear_stats();
    }

    fn with_traffic(&self, f: &mut dyn FnMut(&oximesh_nexus::traffic::TrafficStats)) {
        state::with_traffic(|stats| f(stats));
    }

    fn zero_hop_auto(&self) -> oximesh_nexus::zero_hop::AutoMasks {
        state::with_zero_hop_auto(|masks| *masks)
    }

    fn clear_zero_hop_auto(&mut self, router: bool) {
        state::with_zero_hop_auto(|masks| {
            if router {
                masks.router = [0; 32];
            } else {
                masks.client = [0; 32];
            }
        });
    }

    fn tier_link(&self) -> (u8, f32) {
        let link = state::link_config();
        let bw_khz = match link.modulation {
            oximesh_radio::Modulation::Lora(params) => params.bandwidth_hz as f32 / 1000.0,
            _ => 0.0,
        };
        (link.spreading_factor().unwrap_or(0), bw_khz)
    }

    fn mqtt_status(&self) -> oximesh_nexus::context::MqttStatus {
        let config = state::module_config().mqtt().cloned().unwrap_or_default();
        oximesh_nexus::context::MqttStatus {
            enabled: config.enabled,
            connected: crate::mqtt::CONNECTED.load(core::sync::atomic::Ordering::Relaxed),
            proxy: config.enabled && config.proxy_to_client_enabled,
            address: config.address,
            map_reports: config.map_reporting_enabled,
        }
    }

    fn mqtt_raw_mode(&self) -> u8 {
        state::with_oxi_vault(|vault| vault.u8(oximesh_store::oxi_vault::fields::MQTT_RAW_MODE))
    }

    fn autoformat(&self) -> bool {
        state::with_oxi_vault(|vault| {
            vault.u8(oximesh_store::oxi_vault::fields::AUTOFORMAT_OFF) == 0
        })
    }

    fn set_autoformat(&mut self, on: bool) {
        state::with_oxi_vault(|vault| {
            vault.set_u8(
                oximesh_store::oxi_vault::fields::AUTOFORMAT_OFF,
                u8::from(!on),
            )
        });
    }

    fn set_mqtt_raw_mode(&mut self, mode: u8) {
        state::with_oxi_vault(|vault| {
            vault.set_u8(oximesh_store::oxi_vault::fields::MQTT_RAW_MODE, mode)
        });
    }

    #[cfg(feature = "g3")]
    fn g3_frontend(&self) -> Option<oximesh_nexus::context::G3Frontend> {
        state::g3_frontend()
    }

    fn storage_unreadable(&self) -> bool {
        state::storage_unreadable()
    }

    fn backup_status(
        &self,
    ) -> Result<oximesh_nexus::context::BackupInfo, oximesh_nexus::context::BackupProblem> {
        crate::oxi_backup::status()
            .map(|status| oximesh_nexus::context::BackupInfo {
                sequence: status.sequence,
                bytes: status.bytes,
                node_num: status.node_num,
                node_matches_key: status.node_matches_key,
                short_name: status.short_name,
                channels: status.channels,
                bonds: status.bonds,
                nexus_bytes: status.nexus_bytes,
                oxi_bytes: status.oxi_bytes,
                nexus_left_out: status.nexus_left_out,
                oxi_left_out: status.oxi_left_out,
                nexus_newer: status.nexus_newer,
                oxi_newer: status.oxi_newer,
                bonds_left_out: status.bonds_left_out,
                fields_defaulted: status.fields_defaulted,
            })
            .map_err(backup_problem)
    }

    fn backup_now(&mut self) -> Result<(), oximesh_nexus::context::BackupProblem> {
        crate::oxi_backup::write_now().map_err(backup_problem)
    }

    fn backup_restore(&mut self) -> Result<(), oximesh_nexus::context::BackupProblem> {
        crate::oxi_backup::restore().map_err(backup_problem)
    }

    fn format_storage(&mut self) -> Result<(), &'static str> {
        #[cfg(feature = "jenwan")]
        if crate::jenwan::by_command() {
            return Err("not over LoRaWAN, it would cut us off");
        }
        state::request_storage_format().map_err(|refused| match refused {
            state::FormatRefused::StorageHealthy => "storage is readable",
            state::FormatRefused::Unsupported => "not supported on this board",
            state::FormatRefused::Frozen => "FREEZE is on (only SAVE and DBFLUSH write)",
        })
    }

    fn faults(&self) -> heapless::Vec<oximesh_nexus::context::FaultLine, 7> {
        crate::faults::active()
            .into_iter()
            .map(|fault| oximesh_nexus::context::FaultLine {
                subsystem: fault.subsystem.name(),
                health: fault.health.name(),
                note: fault.note,
            })
            .collect()
    }

    #[cfg(feature = "g3")]
    fn g3_set(&mut self, part: oximesh_nexus::context::G3Part, on: bool) {
        state::g3_set(part, on);
    }

    #[cfg(feature = "g3")]
    fn g3_reinit(&mut self) -> Option<oximesh_nexus::context::G3Frontend> {
        state::g3_reinit()
    }

    #[cfg(feature = "cmd-full-config-dump")]
    fn write_config_dump(&self, out: &mut dyn core::fmt::Write) {
        let config = state::config();
        let modules = state::module_config();
        let _ = super::config_dump::write(out, &config, &modules);
    }

    #[cfg(feature = "jenwan")]
    fn jenwan(&mut self, args: &str, out: &mut dyn core::fmt::Write) {
        crate::jenwan::command(args, out);
    }

    #[cfg(feature = "radio-ota")]
    fn radio_ota(&mut self, args: &str, out: &mut dyn core::fmt::Write) -> bool {
        use crate::ota_update::{control, status, Control};

        // `OFFER` and `QUERY` take a channel index; without one, channel 0.
        let mut words = args.split_ascii_whitespace();
        let word = words.next().unwrap_or("");
        let channel = match words.next().map(str::parse::<u8>) {
            None => 0,
            Some(Ok(channel)) if state::channel_entry_for_index(usize::from(channel)).is_some() => {
                channel
            }
            Some(_) => return false,
        };
        let request = if word.is_empty() {
            Control::Check
        } else if word.eq_ignore_ascii_case("OFFER") {
            Control::Offer(channel)
        } else if word.eq_ignore_ascii_case("QUERY") {
            Control::Query(channel)
        } else if word.eq_ignore_ascii_case("STOP") {
            Control::Stop
        } else {
            return false;
        };
        let queued = control(request);
        let _ = match request {
            // The look at the slots happens after this answer: ask twice.
            Control::Check => status(out),
            _ if !queued => out.write_str("busy, try again"),
            Control::Offer(_) => out.write_str("offering to radio neighbours, serving for 12 h"),
            Control::Query(_) => out.write_str("asking radio neighbours"),
            Control::Stop => out.write_str("stopped"),
        };
        true
    }

    fn ota_status(&self) -> Option<oximesh_nexus::context::OtaStatus> {
        state::ota_hooks().map(|hooks| (hooks.status)())
    }

    fn set_ota_mode(&mut self, mode: oximesh_nexus::context::OtaMode) -> Result<(), &'static str> {
        let hooks = state::ota_hooks().ok_or("Only available on ESP32")?;
        (hooks.set_mode)(mode)
    }

    fn rollback(&mut self) -> Result<(), &'static str> {
        let hooks = state::ota_hooks().ok_or("Only available on ESP32")?;
        (hooks.rollback)()?;
        state::request_reset(2);
        Ok(())
    }

    #[cfg(feature = "deep-sleep")]
    fn sleep_view(&self) -> oximesh_nexus::context::SleepView {
        let (tz, local_time) = crate::deep_sleep::zone();
        oximesh_nexus::context::SleepView {
            supported: state::deep_sleep_supported(),
            button_wake: crate::deep_sleep::button_wake(),
            sds_secs: crate::deep_sleep::sds_secs(),
            bat_sleep: crate::deep_sleep::bat_sleep(),
            winter: crate::deep_sleep::Window::saved().map(|window| (window.start, window.end)),
            local_time,
            minute_now: crate::deep_sleep::minute_now(&tz),
        }
    }

    #[cfg(feature = "deep-sleep")]
    fn enter_deep_sleep(&mut self, secs: u32) -> bool {
        if !state::deep_sleep_supported() {
            return false;
        }
        state::log(format_args!("sds: asked for {secs} s"));
        crate::deep_sleep::request(secs);
        true
    }

    #[cfg(feature = "deep-sleep")]
    fn set_bat_sleep(&mut self, on: bool) {
        crate::deep_sleep::set_bat_sleep(on);
    }

    #[cfg(feature = "deep-sleep")]
    fn set_winter(&mut self, window: Option<(u16, u16)>) {
        crate::deep_sleep::Window::save(
            window.and_then(|(start, end)| crate::deep_sleep::Window::new(start, end)),
        );
    }

    fn cpu(&self) -> Option<CpuInfo> {
        state::cpu_clock_hooks().map(|hooks| (hooks.read)())
    }

    fn set_cpu_mhz(&mut self, mhz: u16) -> Result<u16, CpuSetError> {
        let hooks = state::cpu_clock_hooks().ok_or(CpuSetError::Unsupported)?;
        let now = (hooks.set)(mhz)?;
        state::log(format_args!("cpu: clock now {now} MHz"));
        // Kept by SAVE and applied at boot. The clock fits a byte (240).
        let saved = u8::try_from(now).unwrap_or(0);
        state::with_oxi_vault(|vault| {
            vault.set_u8(oximesh_store::oxi_vault::fields::CPU_MHZ, saved)
        });
        Ok(now)
    }

    fn drop_mask(&self) -> u64 {
        state::drop_mask()
    }

    fn set_drop_mask(&mut self, mask: u64) {
        state::set_drop_mask(mask);
    }

    fn freeze_flags(&self) -> u8 {
        state::freeze_flags()
    }

    fn set_freeze_flags(&mut self, flags: u8) {
        state::set_freeze_flags(flags);
    }

    fn force_save_nodes(&mut self) -> bool {
        state::force_save_nodes()
    }

    fn set_node_flag(
        &mut self,
        num: u32,
        flag: oximesh_nexus::context::NodeFlag,
        on: bool,
        create: bool,
    ) -> Option<String<8>> {
        if create {
            state::ensure_node(num);
        }
        let found = match flag {
            oximesh_nexus::context::NodeFlag::Favorite => state::set_node_favorite(num, on),
            oximesh_nexus::context::NodeFlag::Ignored => state::set_node_ignored(num, on),
        };
        found.then(|| {
            critical_section::with(|cs| {
                let nodes = state::NODES.borrow(cs).borrow();
                let name = nodes
                    .get(oximesh_mesh::NodeNum::from_u32(num))
                    .map(|record| record.user.short_name.as_str())
                    .unwrap_or("");
                String::try_from(name).unwrap_or_default()
            })
        })
    }

    fn delete_node(&mut self, num: u32) {
        state::remove_node(num);
    }

    fn set_rebroadcast_mode(&mut self, mode: u32) {
        let mut device = state::config().device().cloned().unwrap_or_default();
        device.rebroadcast_mode =
            oximesh_proto::meshtastic::Config_::DeviceConfig_::RebroadcastMode(mode as i32);
        crate::admin::set_device_config(device);
        state::request_save(state::SaveRequest::Config);
    }

    fn set_ok_to_mqtt(&mut self, enabled: bool) {
        state::edit_lora(&|lora| {
            lora.set_config_ok_to_mqtt(enabled);
        });
    }

    fn with_vault(&mut self, f: &mut dyn FnMut(&mut oximesh_store::nexus_vault::NexusVault)) {
        state::with_nexus_vault(f);
        // JRNODE MODE takes effect now, not at the host's next byte
        // (review RN-09).
        crate::rnode::recheck_standalone();
    }

    fn with_sf_relay_ram(&mut self, f: &mut dyn FnMut(&mut oximesh_nexus::sf_relay::RamOverrides)) {
        let mut overrides = state::sf_relay_ram();
        f(&mut overrides);
        state::set_sf_relay_ram(overrides);
    }

    fn out_drop_mask(&self) -> u64 {
        state::out_drop_mask()
    }

    fn set_out_drop_mask(&mut self, mask: u64) {
        state::set_out_drop_mask(mask);
    }

    fn invalid_mask(&self) -> u32 {
        state::invalid_mask()
    }

    fn rate_limit_bucket(
        &self,
        bucket: oximesh_firewall::meshtastic::Bucket,
    ) -> (f32, oximesh_firewall::rate_limit::Counters) {
        crate::firewall::bucket_status(bucket)
    }

    fn fill_rate_limit_bucket(&mut self, bucket: oximesh_firewall::meshtastic::Bucket, limit: u16) {
        crate::firewall::fill_bucket(bucket, limit);
    }

    fn firewall_stats(&self) -> oximesh_firewall::meshtastic::Stats {
        crate::firewall::stats()
    }

    #[cfg(feature = "opaque-to-phone")]
    fn forwarded_to_phone(&self) -> (u32, u32) {
        crate::opaque_phone::counts()
    }

    fn private_lists(&self) -> ([u32; 16], [u32; 16]) {
        state::private_lists()
    }

    fn request_nexus_save(&mut self) {
        state::request_save(state::SaveRequest::Nexus);
    }

    fn is_nexus_channel(&self, index: u8) -> bool {
        state::is_nexus_channel(index as usize)
    }
}

fn hardware_name(hardware: HardwareModel) -> &'static str {
    match hardware {
        HardwareModel::HeltecV3 => "HELTEC_V3",
        HardwareModel::HeltecV4 => "HELTEC_V4",
        HardwareModel::SeeedWioTrackerL1 => "SEEED_WIO_TRACKER_L1",
        HardwareModel::SeeedXiaoS3 => "SEEED_XIAO_S3",
        HardwareModel::Nrf52PromicroDiy => "NRF52_PROMICRO_DIY",
        _ => "UNKNOWN",
    }
}

fn role_name(role: Config_::DeviceConfig_::Role) -> &'static str {
    match role {
        Config_::DeviceConfig_::Role::Client => "CLIENT",
        Config_::DeviceConfig_::Role::ClientMute => "CLIENT_MUTE",
        Config_::DeviceConfig_::Role::Router => "ROUTER",
        Config_::DeviceConfig_::Role::RouterClient => "ROUTER_CLIENT",
        Config_::DeviceConfig_::Role::Repeater => "REPEATER",
        Config_::DeviceConfig_::Role::Tracker => "TRACKER",
        Config_::DeviceConfig_::Role::Sensor => "SENSOR",
        Config_::DeviceConfig_::Role::Tak => "TAK",
        Config_::DeviceConfig_::Role::ClientHidden => "CLIENT_HIDDEN",
        Config_::DeviceConfig_::Role::LostAndFound => "LOST_AND_FOUND",
        Config_::DeviceConfig_::Role::TakTracker => "TAK_TRACKER",
        Config_::DeviceConfig_::Role::RouterLate => "ROUTER_LATE",
        Config_::DeviceConfig_::Role::ClientBase => "CLIENT_BASE",
        _ => "UNKNOWN",
    }
}

fn channel_role_name(role: Channel_::Role) -> &'static str {
    match role {
        Channel_::Role::Primary => "PRIMARY",
        Channel_::Role::Secondary => "SECONDARY",
        Channel_::Role::Disabled => "DISABLED",
        _ => "UNKNOWN",
    }
}

/// A `SharedContact` from protobuf bytes (C++ `pb_decode_from_bytes`; empty
/// bytes give the defaults).
fn decode_contact(bytes: &[u8]) -> Option<oximesh_proto::meshtastic::SharedContact> {
    let mut contact = oximesh_proto::meshtastic::SharedContact::default();
    contact
        .decode_slice(bytes)
        .map_err(|_: micropb::DecodeError<core::convert::Infallible>| ())
        .ok()?;
    Some(contact)
}

fn contact_view(
    contact: &oximesh_proto::meshtastic::SharedContact,
) -> oximesh_nexus::context::ContactView {
    let user = &contact.user;
    let mut key = [0u8; 32];
    let len = user.public_key.len().min(32);
    key[..len].copy_from_slice(&user.public_key[..len]);
    oximesh_nexus::context::ContactView {
        num: contact.node_num,
        long_name: String::try_from(user.long_name.as_str()).unwrap_or_default(),
        short_name: String::try_from(user.short_name.as_str()).unwrap_or_default(),
        hw_model: user.hw_model.0,
        role: user.role.0 as u8,
        public_key: key,
    }
}

/// Sends a packet from us through the phone send path (C++ `sendToMesh`).
fn send_local(to: u32, channel: u8, want_ack: bool, data: oximesh_proto::meshtastic::Data) {
    use oximesh_proto::meshtastic::{MeshPacket, MeshPacket_};
    let mut packet = MeshPacket::default();
    packet
        .set_to(to)
        .set_channel(channel)
        .set_want_ack(want_ack)
        .set_hop_limit(state::hop_limit());
    packet.payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(data));
    let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::SendPacket(packet));
}

/// Broadcasts a text from us on a channel slot.
pub(crate) fn send_broadcast_text(channel: u8, text: &str) {
    let mut data = oximesh_proto::meshtastic::Data::default();
    data.set_portnum(oximesh_proto::meshtastic::PortNum::TextMessageApp);
    data.set_payload(Vec::from_slice(text.as_bytes()).unwrap_or_default());
    send_local(0xFFFF_FFFF, channel, false, data);
}

/// C++ `canBuzz`: the buzzer is present and its mode lets alerts sound.
fn can_buzz() -> bool {
    use oximesh_proto::meshtastic::Config_::DeviceConfig_::BuzzerMode;
    let mode = state::config()
        .device()
        .map(|device| device.buzzer_mode)
        .unwrap_or_default();
    oximesh_module::rtttl::buzzer_present()
        && mode != BuzzerMode::Disabled
        && mode != BuzzerMode::SystemOnly
}

/// `NODES`' view of one record.
fn node_summary(record: &oximesh_mesh::NodeRecord) -> NodeSummary {
    NodeSummary {
        num: record.num.as_u32(),
        short_name: String::try_from(record.user.short_name.as_str()).unwrap_or_default(),
        long_name: String::try_from(record.user.long_name.as_str()).unwrap_or_default(),
        role: role_name(record.user.role),
        snr_q4: record.snr_q4,
        hops_away: record.hops_away,
        last_heard_epoch: record
            .last_heard_epoch
            .or_else(|| record.last_heard.and_then(state::epoch_from_millis)),
        channel: record.channel,
        via_mqtt: record.via_mqtt,
        favorite: record.is_favorite,
        ignored: record.is_ignored,
        has_user: !record.user.id.is_empty(),
        public_key: record.user.public_key.as_slice().try_into().ok(),
        xeddsa_signed: record.has_xeddsa_signed,
        key_verified: record.is_key_manually_verified,
    }
}

fn backup_problem(refused: crate::oxi_backup::Refused) -> oximesh_nexus::context::BackupProblem {
    use oximesh_nexus::context::BackupProblem;
    use oximesh_store::oxi_backup::BackupError;
    match refused {
        crate::oxi_backup::Refused::Unsupported => BackupProblem::Unsupported,
        crate::oxi_backup::Refused::Frozen => BackupProblem::Frozen,
        crate::oxi_backup::Refused::NoBackup(error) => BackupProblem::NoBackup(match error {
            BackupError::NoBackup => "none written yet",
            BackupError::Version(_) => "unknown version",
            BackupError::Length | BackupError::Corrupt => "malformed",
            BackupError::Crc => "damaged (CRC)",
            BackupError::TooLarge => "too large",
        }),
    }
}
