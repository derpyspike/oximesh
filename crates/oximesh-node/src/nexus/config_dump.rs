// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! C++ `FULLCONFIGDUMP`: every config and module-config field, section by
//! section, with the C++ names and value spellings. Generated from the C++
//! `appendFCDSection_*` and name helpers, irregular lines ported by hand.
//! As C++, the Wi-Fi PSK, MQTT password and BLE PIN are not printed.

use core::fmt::{self, Write};

use oximesh_proto::meshtastic::{LocalConfig, LocalModuleConfig};

/// Writes the whole dump (the C++ sections, in C++ order).
pub fn write(
    out: &mut dyn Write,
    config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    section_device(out, config, modules)?;
    section_position(out, config, modules)?;
    section_power(out, config, modules)?;
    section_network(out, config, modules)?;
    section_display(out, config, modules)?;
    section_lora(out, config, modules)?;
    section_bluetooth(out, config, modules)?;
    section_mqtt(out, config, modules)?;
    section_serial(out, config, modules)?;
    section_extnotif(out, config, modules)?;
    section_storeforward(out, config, modules)?;
    section_rangetest(out, config, modules)?;
    section_telemetry(out, config, modules)?;
    section_cannedmsg(out, config, modules)?;
    section_audio(out, config, modules)?;
    section_remotehw(out, config, modules)?;
    section_neighborinfo(out, config, modules)?;
    Ok(())
}

fn tf(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

/// C++ `APPEND_FLAG` names, by bit.
const POSITION_FLAG_NAMES: [&str; 9] = [
    "ALTITUDE",
    "ALTITUDE_METERS",
    "GEOIDAL_SEPARATION",
    "DOP",
    "HEADING",
    "HEADING_DEG",
    "SATELLITES",
    "SEQUENCE_NUMBER",
    "TIMESTAMP",
];

fn section_device(
    out: &mut dyn Write,
    config: &LocalConfig,
    _modules: &LocalModuleConfig,
) -> fmt::Result {
    let d = config.device().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: DEVICE\n--")?;
    writeln!(out, "role: {}", role_name(d.role.0))?;
    writeln!(out, "serial_enabled: {}", tf(d.serial_enabled))?;
    writeln!(out, "button_gpio: {}", d.button_gpio)?;
    writeln!(out, "buzzer_gpio: {}", d.buzzer_gpio)?;
    writeln!(
        out,
        "rebroadcast_mode: {}",
        rebroadcast_name(d.rebroadcast_mode.0)
    )?;
    writeln!(
        out,
        "node_info_broadcast_secs: {}",
        d.node_info_broadcast_secs
    )?;
    writeln!(
        out,
        "double_tap_as_button_press: {}",
        tf(d.double_tap_as_button_press)
    )?;
    writeln!(out, "is_managed: {}", tf(d.is_managed))?;
    writeln!(out, "disable_triple_click: {}", tf(d.disable_triple_click))?;
    writeln!(out, "tzdef: {}", d.tzdef)?;
    writeln!(
        out,
        "led_heartbeat_disabled: {}",
        tf(d.led_heartbeat_disabled)
    )?;
    writeln!(out, "buzzer_mode: {}", buzzer_mode_name(d.buzzer_mode.0))?;
    writeln!(out, "--")
}

fn section_position(
    out: &mut dyn Write,
    config: &LocalConfig,
    _modules: &LocalModuleConfig,
) -> fmt::Result {
    let p = config.position().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: POSITION\n--")?;
    writeln!(
        out,
        "position_broadcast_secs: {}",
        p.position_broadcast_secs
    )?;
    writeln!(
        out,
        "position_broadcast_smart_enabled: {}",
        tf(p.position_broadcast_smart_enabled)
    )?;
    writeln!(out, "fixed_position: {}", tf(p.fixed_position))?;
    writeln!(out, "gps_enabled: {}", tf(p.gps_enabled))?;
    writeln!(out, "gps_update_interval: {}", p.gps_update_interval)?;
    writeln!(out, "gps_attempt_time: {}", p.gps_attempt_time)?;
    let flags = p.position_flags;
    write!(out, "position_flags: 0x{flags:08x} ")?;
    let mut any = false;
    for (bit, name) in POSITION_FLAG_NAMES.iter().enumerate() {
        if flags & (1 << bit) != 0 {
            write!(out, "{}{name}", if any { "|" } else { "" })?;
            any = true;
        }
    }
    writeln!(out, "{}", if any { "" } else { "(none)" })?;
    writeln!(out, "rx_gpio: {}", p.rx_gpio)?;
    writeln!(out, "tx_gpio: {}", p.tx_gpio)?;
    writeln!(
        out,
        "broadcast_smart_minimum_distance: {}",
        p.broadcast_smart_minimum_distance
    )?;
    writeln!(
        out,
        "broadcast_smart_minimum_interval_secs: {}",
        p.broadcast_smart_minimum_interval_secs
    )?;
    writeln!(out, "gps_en_gpio: {}", p.gps_en_gpio)?;
    writeln!(out, "gps_mode: {}", gps_mode_name(p.gps_mode.0))?;
    writeln!(out, "--")
}

fn section_power(
    out: &mut dyn Write,
    config: &LocalConfig,
    _modules: &LocalModuleConfig,
) -> fmt::Result {
    let pw = config.power().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: POWER\n--")?;
    writeln!(out, "is_power_saving: {}", tf(pw.is_power_saving))?;
    writeln!(
        out,
        "on_battery_shutdown_after_secs: {}",
        pw.on_battery_shutdown_after_secs
    )?;
    writeln!(
        out,
        "adc_multiplier_override: {:.3}",
        pw.adc_multiplier_override
    )?;
    writeln!(out, "wait_bluetooth_secs: {}", pw.wait_bluetooth_secs)?;
    writeln!(out, "sds_secs: {}", pw.sds_secs)?;
    writeln!(out, "ls_secs: {}", pw.ls_secs)?;
    writeln!(out, "min_wake_secs: {}", pw.min_wake_secs)?;
    writeln!(
        out,
        "device_battery_ina_address: 0x{:02X}",
        pw.device_battery_ina_address
    )?;
    // C++ means `0x%016llx`; newlib-nano does not know %llx and prints
    // `0x000000000000000lx` whatever the value. OxiMesh prints the value.
    writeln!(out, "powermon_enables: 0x{:016x}", pw.powermon_enables)?;
    writeln!(out, "--")
}

fn section_network(
    out: &mut dyn Write,
    config: &LocalConfig,
    _modules: &LocalModuleConfig,
) -> fmt::Result {
    let nw = config.network().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: NETWORK\n--")?;
    writeln!(out, "wifi_enabled: {}", tf(nw.wifi_enabled))?;
    writeln!(out, "wifi_ssid: {}", nw.wifi_ssid)?;
    writeln!(out, "wifi_psk: ***")?;
    writeln!(out, "ntp_server: {}", nw.ntp_server)?;
    writeln!(out, "eth_enabled: {}", tf(nw.eth_enabled))?;
    writeln!(
        out,
        "address_mode: {}",
        address_mode_name(nw.address_mode.0)
    )?;
    let ipv4 = nw.ipv4_config().cloned().unwrap_or_default();
    for (name, address) in [
        ("ip", ipv4.ip),
        ("gateway", ipv4.gateway),
        ("subnet", ipv4.subnet),
        ("dns", ipv4.dns),
    ] {
        let [a, b, c, d] = address.to_le_bytes();
        writeln!(out, "ipv4_config.{name}: {a}.{b}.{c}.{d}")?;
    }
    writeln!(out, "rsyslog_server: {}", nw.rsyslog_server)?;
    writeln!(out, "enabled_protocols: 0x{:08x}", nw.enabled_protocols)?;
    writeln!(out, "ipv6_enabled: {}", tf(nw.ipv6_enabled))?;
    writeln!(out, "--")
}

fn section_display(
    out: &mut dyn Write,
    config: &LocalConfig,
    _modules: &LocalModuleConfig,
) -> fmt::Result {
    let dp = config.display().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: DISPLAY\n--")?;
    writeln!(out, "screen_on_secs: {}", dp.screen_on_secs)?;
    writeln!(
        out,
        "auto_screen_carousel_secs: {}",
        dp.auto_screen_carousel_secs
    )?;
    writeln!(out, "compass_north_top: {}", tf(dp.compass_north_top))?;
    writeln!(out, "flip_screen: {}", tf(dp.flip_screen))?;
    writeln!(out, "units: {}", units_name(dp.units.0))?;
    writeln!(out, "oled: {}", oled_type_name(dp.oled.0))?;
    writeln!(out, "displaymode: {}", display_mode_name(dp.displaymode.0))?;
    writeln!(out, "heading_bold: {}", tf(dp.heading_bold))?;
    writeln!(
        out,
        "wake_on_tap_or_motion: {}",
        tf(dp.wake_on_tap_or_motion)
    )?;
    writeln!(
        out,
        "compass_orientation: {}",
        compass_orient_name(dp.compass_orientation.0)
    )?;
    writeln!(out, "use_12h_clock: {}", tf(dp.use_12h_clock))?;
    writeln!(out, "use_long_node_name: {}", tf(dp.use_long_node_name))?;
    writeln!(
        out,
        "enable_message_bubbles: {}",
        tf(dp.enable_message_bubbles)
    )?;
    writeln!(out, "--")
}

fn section_lora(
    out: &mut dyn Write,
    config: &LocalConfig,
    _modules: &LocalModuleConfig,
) -> fmt::Result {
    let lr = config.lora().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: LORA\n--")?;
    writeln!(out, "use_preset: {}", tf(lr.use_preset))?;
    writeln!(
        out,
        "modem_preset: {}",
        modem_preset_name(lr.modem_preset.0)
    )?;
    writeln!(out, "bandwidth: {}", lr.bandwidth)?;
    writeln!(out, "spread_factor: {}", lr.spread_factor)?;
    writeln!(out, "coding_rate: {}", lr.coding_rate)?;
    writeln!(out, "frequency_offset: {:.3}", lr.frequency_offset)?;
    writeln!(out, "region: {}", region_name(lr.region.0))?;
    writeln!(out, "hop_limit: {}", lr.hop_limit)?;
    writeln!(out, "tx_enabled: {}", tf(lr.tx_enabled))?;
    writeln!(out, "tx_power: {}", lr.tx_power)?;
    writeln!(out, "channel_num: {}", lr.channel_num)?;
    writeln!(out, "override_duty_cycle: {}", tf(lr.override_duty_cycle))?;
    writeln!(
        out,
        "sx126x_rx_boosted_gain: {}",
        tf(lr.sx126x_rx_boosted_gain)
    )?;
    writeln!(out, "override_frequency: {:.3}", lr.override_frequency)?;
    writeln!(out, "pa_fan_disabled: {}", tf(lr.pa_fan_disabled))?;
    writeln!(out, "ignore_incoming_count: {}", lr.ignore_incoming.len())?;
    for (index, node) in lr.ignore_incoming.iter().take(3).enumerate() {
        writeln!(out, "ignore_incoming[{index}]: !{node:08x}")?;
    }
    writeln!(out, "ignore_mqtt: {}", tf(lr.ignore_mqtt))?;
    writeln!(out, "config_ok_to_mqtt: {}", tf(lr.config_ok_to_mqtt))?;
    writeln!(out, "fem_lna_mode: {}", fem_mode_name(lr.fem_lna_mode.0))?;
    writeln!(out, "serial_hal_only: {}", tf(lr.serial_hal_only))?;
    writeln!(out, "--")
}

fn section_bluetooth(
    out: &mut dyn Write,
    config: &LocalConfig,
    _modules: &LocalModuleConfig,
) -> fmt::Result {
    let bt = config.bluetooth().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: BLUETOOTH\n--")?;
    writeln!(out, "enabled: {}", tf(bt.enabled))?;
    writeln!(out, "mode: {}", pairing_mode_name(bt.mode.0))?;
    writeln!(out, "fixed_pin: [redacted]")?;
    writeln!(out, "--")
}

fn section_mqtt(
    out: &mut dyn Write,
    _config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    let mq = modules.mqtt().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: MQTT\n--")?;
    writeln!(out, "enabled: {}", tf(mq.enabled))?;
    writeln!(out, "address: {}", mq.address)?;
    writeln!(out, "username: {}", mq.username)?;
    writeln!(out, "password: ***")?;
    writeln!(out, "encryption_enabled: {}", tf(mq.encryption_enabled))?;
    writeln!(out, "tls_enabled: {}", tf(mq.tls_enabled))?;
    writeln!(out, "root: {}", mq.root)?;
    writeln!(
        out,
        "proxy_to_client_enabled: {}",
        tf(mq.proxy_to_client_enabled)
    )?;
    writeln!(
        out,
        "map_reporting_enabled: {}",
        tf(mq.map_reporting_enabled)
    )?;
    match mq.map_report_settings() {
        Some(settings) => {
            writeln!(
                out,
                "map_report_settings.publish_interval_secs: {}",
                settings.publish_interval_secs
            )?;
            writeln!(
                out,
                "map_report_settings.position_precision: {}",
                settings.position_precision
            )?;
        }
        None => writeln!(out, "map_report_settings: (not set)")?,
    }
    writeln!(out, "--")
}

fn section_serial(
    out: &mut dyn Write,
    _config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    let se = modules.serial().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: SERIAL\n--")?;
    writeln!(out, "enabled: {}", tf(se.enabled))?;
    writeln!(out, "echo: {}", tf(se.echo))?;
    writeln!(out, "rxd: {}", se.rxd)?;
    writeln!(out, "txd: {}", se.txd)?;
    writeln!(out, "baud: {}", serial_baud_name(se.baud.0))?;
    writeln!(out, "timeout: {}", se.timeout)?;
    writeln!(out, "mode: {}", serial_mode_name(se.mode.0))?;
    writeln!(
        out,
        "override_console_serial_port: {}",
        tf(se.override_console_serial_port)
    )?;
    writeln!(out, "--")
}

fn section_extnotif(
    out: &mut dyn Write,
    _config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    let en = modules.external_notification().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: EXTNOTIF\n--")?;
    writeln!(out, "enabled: {}", tf(en.enabled))?;
    writeln!(out, "output_ms: {}", en.output_ms)?;
    writeln!(out, "output: {}", en.output)?;
    writeln!(out, "active: {}", tf(en.active))?;
    writeln!(out, "alert_message: {}", tf(en.alert_message))?;
    writeln!(out, "alert_bell: {}", tf(en.alert_bell))?;
    writeln!(out, "use_pwm: {}", tf(en.use_pwm))?;
    writeln!(out, "output_vibra: {}", en.output_vibra)?;
    writeln!(out, "output_buzzer: {}", en.output_buzzer)?;
    writeln!(out, "alert_message_vibra: {}", tf(en.alert_message_vibra))?;
    writeln!(out, "alert_message_buzzer: {}", tf(en.alert_message_buzzer))?;
    writeln!(out, "alert_bell_vibra: {}", tf(en.alert_bell_vibra))?;
    writeln!(out, "alert_bell_buzzer: {}", tf(en.alert_bell_buzzer))?;
    writeln!(out, "nag_timeout: {}", en.nag_timeout)?;
    writeln!(out, "use_i2s_as_buzzer: {}", tf(en.use_i2s_as_buzzer))?;
    writeln!(out, "--")
}

fn section_storeforward(
    out: &mut dyn Write,
    _config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    let sf = modules.store_forward().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: STOREFORWARD\n--")?;
    writeln!(out, "enabled: {}", tf(sf.enabled))?;
    writeln!(out, "heartbeat: {}", tf(sf.heartbeat))?;
    writeln!(out, "records: {}", sf.records)?;
    writeln!(out, "history_return_max: {}", sf.history_return_max)?;
    writeln!(out, "history_return_window: {}", sf.history_return_window)?;
    writeln!(out, "is_server: {}", tf(sf.is_server))?;
    writeln!(out, "--")
}

fn section_rangetest(
    out: &mut dyn Write,
    _config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    let rt = modules.range_test().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: RANGETEST\n--")?;
    writeln!(out, "enabled: {}", tf(rt.enabled))?;
    writeln!(out, "sender: {}", rt.sender)?;
    writeln!(out, "save: {}", tf(rt.save))?;
    writeln!(out, "clear_on_reboot: {}", tf(rt.clear_on_reboot))?;
    writeln!(out, "--")
}

fn section_telemetry(
    out: &mut dyn Write,
    _config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    let tl = modules.telemetry().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: TELEMETRY\n--")?;
    writeln!(out, "device_update_interval: {}", tl.device_update_interval)?;
    writeln!(
        out,
        "environment_update_interval: {}",
        tl.environment_update_interval
    )?;
    writeln!(
        out,
        "environment_measurement_enabled: {}",
        tf(tl.environment_measurement_enabled)
    )?;
    writeln!(
        out,
        "environment_screen_enabled: {}",
        tf(tl.environment_screen_enabled)
    )?;
    writeln!(
        out,
        "environment_display_fahrenheit: {}",
        tf(tl.environment_display_fahrenheit)
    )?;
    writeln!(out, "air_quality_enabled: {}", tf(tl.air_quality_enabled))?;
    writeln!(out, "air_quality_interval: {}", tl.air_quality_interval)?;
    writeln!(
        out,
        "power_measurement_enabled: {}",
        tf(tl.power_measurement_enabled)
    )?;
    writeln!(out, "power_update_interval: {}", tl.power_update_interval)?;
    writeln!(out, "power_screen_enabled: {}", tf(tl.power_screen_enabled))?;
    writeln!(
        out,
        "health_measurement_enabled: {}",
        tf(tl.health_measurement_enabled)
    )?;
    writeln!(out, "health_update_interval: {}", tl.health_update_interval)?;
    writeln!(
        out,
        "health_screen_enabled: {}",
        tf(tl.health_screen_enabled)
    )?;
    writeln!(
        out,
        "device_telemetry_enabled: {}",
        tf(tl.device_telemetry_enabled)
    )?;
    writeln!(
        out,
        "air_quality_screen_enabled: {}",
        tf(tl.air_quality_screen_enabled)
    )?;
    writeln!(out, "--")
}

fn section_cannedmsg(
    out: &mut dyn Write,
    _config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    let cm = modules.canned_message().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: CANNEDMSG\n--")?;
    writeln!(out, "rotary1_enabled: {}", tf(cm.rotary1_enabled))?;
    writeln!(out, "inputbroker_pin_a: {}", cm.inputbroker_pin_a)?;
    writeln!(out, "inputbroker_pin_b: {}", cm.inputbroker_pin_b)?;
    writeln!(out, "inputbroker_pin_press: {}", cm.inputbroker_pin_press)?;
    writeln!(out, "inputbroker_event_cw: {}", cm.inputbroker_event_cw.0)?;
    writeln!(out, "inputbroker_event_ccw: {}", cm.inputbroker_event_ccw.0)?;
    writeln!(
        out,
        "inputbroker_event_press: {}",
        cm.inputbroker_event_press.0
    )?;
    writeln!(out, "updown1_enabled: {}", tf(cm.updown1_enabled))?;
    writeln!(out, "enabled: {}", tf(cm.enabled))?;
    writeln!(out, "allow_input_source: {}", cm.allow_input_source)?;
    writeln!(out, "send_bell: {}", tf(cm.send_bell))?;
    writeln!(out, "--")
}

fn section_audio(
    out: &mut dyn Write,
    _config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    let au = modules.audio().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: AUDIO\n--")?;
    writeln!(out, "codec2_enabled: {}", tf(au.codec2_enabled))?;
    writeln!(out, "ptt_pin: {}", au.ptt_pin)?;
    writeln!(out, "bitrate: {}", au.bitrate.0)?;
    writeln!(out, "i2s_ws: {}", au.i2s_ws)?;
    writeln!(out, "i2s_sd: {}", au.i2s_sd)?;
    writeln!(out, "i2s_din: {}", au.i2s_din)?;
    writeln!(out, "i2s_sck: {}", au.i2s_sck)?;
    writeln!(out, "--")
}

fn section_remotehw(
    out: &mut dyn Write,
    _config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    let rh = modules.remote_hardware().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: REMOTEHW\n--")?;
    writeln!(out, "enabled: {}", tf(rh.enabled))?;
    writeln!(
        out,
        "allow_undefined_pin_access: {}",
        tf(rh.allow_undefined_pin_access)
    )?;
    writeln!(out, "available_pins_count: {}", rh.available_pins.len())?;
    for (index, pin) in rh.available_pins.iter().take(4).enumerate() {
        writeln!(
            out,
            "available_pins[{index}]: gpio={} name={}",
            pin.gpio_pin, pin.name
        )?;
    }
    writeln!(out, "--")
}

fn section_neighborinfo(
    out: &mut dyn Write,
    _config: &LocalConfig,
    modules: &LocalModuleConfig,
) -> fmt::Result {
    let nb = modules.neighbor_info().cloned().unwrap_or_default();
    writeln!(out, "OM Full Config: NEIGHBORINFO\n--")?;
    writeln!(out, "enabled: {}", tf(nb.enabled))?;
    writeln!(out, "update_interval: {}", nb.update_interval)?;
    writeln!(out, "transmit_over_lora: {}", tf(nb.transmit_over_lora))?;
    writeln!(out, "--")
}

/// C++ `roleName`.
fn role_name(value: i32) -> &'static str {
    match value {
        0 => "CLIENT",
        1 => "CLIENT_MUTE",
        2 => "ROUTER",
        3 => "ROUTER_CLIENT",
        4 => "REPEATER",
        5 => "TRACKER",
        6 => "SENSOR",
        7 => "TAK",
        8 => "CLIENT_HIDDEN",
        9 => "LOST_AND_FOUND",
        10 => "TAK_TRACKER",
        11 => "ROUTER_LATE",
        12 => "CLIENT_BASE",
        _ => "UNKNOWN",
    }
}

/// C++ `rebroadcastName`.
fn rebroadcast_name(value: i32) -> &'static str {
    match value {
        0 => "ALL",
        1 => "ALL_SKIP_DECODING",
        2 => "LOCAL_ONLY",
        3 => "KNOWN_ONLY",
        _ => "UNKNOWN",
    }
}

/// C++ `buzzerModeName`.
fn buzzer_mode_name(value: i32) -> &'static str {
    match value {
        0 => "ALL_ENABLED",
        1 => "DISABLED",
        2 => "NOTIFICATIONS_ONLY",
        3 => "SYSTEM_ONLY",
        4 => "DIRECT_MSG_ONLY",
        _ => "UNKNOWN",
    }
}

/// C++ `gpsModeName`.
fn gps_mode_name(value: i32) -> &'static str {
    match value {
        1 => "ENABLED",
        0 => "DISABLED",
        2 => "NOT_PRESENT",
        _ => "UNKNOWN",
    }
}

/// C++ `regionName`.
fn region_name(value: i32) -> &'static str {
    match value {
        0 => "UNSET",
        1 => "US",
        2 => "EU_433",
        3 => "EU_868",
        4 => "CN",
        5 => "JP",
        6 => "ANZ",
        7 => "KR",
        8 => "TW",
        9 => "RU",
        10 => "IN",
        11 => "NZ_865",
        12 => "TH",
        13 => "LORA_24",
        14 => "UA_433",
        15 => "UA_868",
        16 => "MY_433",
        17 => "MY_919",
        18 => "SG_923",
        19 => "PH_433",
        20 => "PH_868",
        21 => "PH_915",
        22 => "ANZ_433",
        23 => "KZ_433",
        24 => "KZ_863",
        25 => "NP_865",
        26 => "BR_902",
        27 => "ITU1_2M",
        28 => "ITU2_2M",
        29 => "EU_866",
        30 => "EU_874",
        31 => "EU_917",
        32 => "EU_N_868",
        33 => "ITU3_2M",
        _ => "UNKNOWN",
    }
}

/// C++ `modemPresetName`.
fn modem_preset_name(value: i32) -> &'static str {
    match value {
        0 => "LONG_FAST",
        1 => "LONG_SLOW",
        2 => "VERY_LONG_SLOW",
        3 => "MEDIUM_SLOW",
        4 => "MEDIUM_FAST",
        5 => "SHORT_SLOW",
        6 => "SHORT_FAST",
        7 => "LONG_MODERATE",
        8 => "SHORT_TURBO",
        9 => "LONG_TURBO",
        10 => "LITE_FAST",
        11 => "LITE_SLOW",
        12 => "NARROW_FAST",
        13 => "NARROW_SLOW",
        _ => "UNKNOWN",
    }
}

/// C++ `femModeName`.
fn fem_mode_name(value: i32) -> &'static str {
    match value {
        0 => "DISABLED",
        1 => "ENABLED",
        2 => "NOT_PRESENT",
        _ => "UNKNOWN",
    }
}

/// C++ `addressModeName`.
fn address_mode_name(value: i32) -> &'static str {
    match value {
        0 => "DHCP",
        1 => "STATIC",
        _ => "UNKNOWN",
    }
}

/// C++ `displayModeName`.
fn display_mode_name(value: i32) -> &'static str {
    match value {
        0 => "DEFAULT",
        1 => "TWOCOLOR",
        2 => "INVERTED",
        3 => "COLOR",
        _ => "UNKNOWN",
    }
}

/// C++ `oledTypeName`.
fn oled_type_name(value: i32) -> &'static str {
    match value {
        0 => "OLED_AUTO",
        1 => "OLED_SSD1306",
        2 => "OLED_SH1106",
        3 => "OLED_SH1107",
        4 => "OLED_SH1107_128_128",
        5 => "OLED_SH1107_ROTATED",
        _ => "UNKNOWN",
    }
}

/// C++ `unitsName`.
fn units_name(value: i32) -> &'static str {
    match value {
        0 => "METRIC",
        1 => "IMPERIAL",
        _ => "UNKNOWN",
    }
}

/// C++ `pairingModeName`.
fn pairing_mode_name(value: i32) -> &'static str {
    match value {
        0 => "RANDOM_PIN",
        1 => "FIXED_PIN",
        2 => "NO_PIN",
        _ => "UNKNOWN",
    }
}

/// C++ `serialBaudName`.
fn serial_baud_name(value: i32) -> &'static str {
    match value {
        0 => "DEFAULT",
        1 => "110",
        2 => "300",
        3 => "600",
        4 => "1200",
        5 => "2400",
        6 => "4800",
        7 => "9600",
        8 => "19200",
        9 => "38400",
        10 => "57600",
        11 => "115200",
        12 => "230400",
        13 => "460800",
        14 => "576000",
        15 => "921600",
        _ => "UNKNOWN",
    }
}

/// C++ `serialModeName`.
fn serial_mode_name(value: i32) -> &'static str {
    match value {
        0 => "DEFAULT",
        1 => "SIMPLE",
        2 => "PROTO",
        3 => "TEXTMSG",
        4 => "NMEA",
        5 => "CALTOPO",
        6 => "WS85",
        7 => "VE_DIRECT",
        _ => "UNKNOWN",
    }
}

/// C++ `compassOrientName`.
fn compass_orient_name(value: i32) -> &'static str {
    match value {
        0 => "DEGREES_0",
        1 => "DEGREES_90",
        2 => "DEGREES_180",
        3 => "DEGREES_270",
        4 => "DEGREES_0_INVERTED",
        5 => "DEGREES_90_INVERTED",
        6 => "DEGREES_180_INVERTED",
        7 => "DEGREES_270_INVERTED",
        _ => "UNKNOWN",
    }
}
