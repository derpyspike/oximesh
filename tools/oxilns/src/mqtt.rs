// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The readings on MQTT, with Home Assistant's discovery, and messages back.
//!
//! `<topic>/<node>/state` has the readings, `<topic>/<node>/send` takes a
//! message, `<topic>/status` is `online` or `offline`. With `commands = true`
//! `<topic>/<node>/command` takes a Nexus command and `<topic>/<node>/answer`
//! has the answer.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use rumqttc::{Client, Event, LastWill, MqttOptions, Packet, QoS};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::lpp;
use crate::server::{from_hex, Message, Node};
use crate::App;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub user: Option<String>,
    #[serde(default = "default_topic")]
    pub topic: String,
    #[serde(default = "default_discovery")]
    pub discovery: String,
    /// Who may write to the broker may command the nodes.
    #[serde(default)]
    pub commands: bool,
}

fn default_port() -> u16 {
    1883
}

fn default_topic() -> String {
    "jenwan".into()
}

fn default_discovery() -> String {
    "homeassistant".into()
}

/// What the publisher has to do.
pub enum Job {
    /// All nodes: the broker is there again.
    Everything,
    Node(String),
    /// The answer to the last command, as far as it came.
    Answer(String),
    Forget(String),
}

/// For the page.
#[derive(Default)]
pub struct Status {
    pub connected: AtomicBool,
    pub problem: Mutex<Option<String>>,
}

/// What Home Assistant is told about a reading: name, unit, device class.
fn describe(value: &str) -> (&str, Option<&str>, Option<&str>) {
    match value {
        "battery" => ("Battery", Some("%"), Some("battery")),
        "battery_voltage" => ("Battery voltage", Some("V"), Some("voltage")),
        "temperature" => ("Temperature", Some("°C"), Some("temperature")),
        "chip_temperature" => ("Chip temperature", Some("°C"), Some("temperature")),
        "humidity" => ("Humidity", Some("%"), Some("humidity")),
        "pressure" => ("Pressure", Some("hPa"), Some("atmospheric_pressure")),
        "bank_state" => ("Power bank", None, None),
        "bank_battery" => ("Power bank battery", Some("%"), Some("battery")),
        "bank_voltage" => ("Power bank voltage", Some("V"), Some("voltage")),
        "cell_temperature" => ("Cell temperature", Some("°C"), Some("temperature")),
        "bus_voltage" => ("Bus voltage", Some("V"), Some("voltage")),
        "bus_current" => ("Bus current", Some("A"), Some("current")),
        "port_c1" => ("Port C1", None, None),
        "port_c2" => ("Port C2", None, None),
        "fast_charge" => ("Fast charge", None, None),
        "wireless_power" => ("Wireless power", Some("W"), Some("power")),
        "wireless_protocol" => ("Wireless protocol", None, None),
        "board_temperature_1" => ("Board temperature 1", Some("°C"), Some("temperature")),
        "board_temperature_2" => ("Board temperature 2", Some("°C"), Some("temperature")),
        "voltage" => ("Voltage", Some("V"), Some("voltage")),
        "current" => ("Current", Some("A"), Some("current")),
        "noise_floor" => ("Noise floor", Some("dBm"), Some("signal_strength")),
        "wifi_signal" => ("Wi-Fi signal", Some("dBm"), Some("signal_strength")),
        "channel_use" => ("Mesh channel use", Some("%"), None),
        "mesh_airtime" => ("Mesh airtime", Some("%"), None),
        "bad_packets" => ("Bad mesh packets", Some("%"), None),
        "free_memory" => ("Free memory", Some("KiB"), Some("data_size")),
        "uptime" => ("Uptime", Some("h"), Some("duration")),
        "altitude" => ("Altitude", Some("m"), Some("distance")),
        "rssi" => ("Signal", Some("dBm"), Some("signal_strength")),
        "snr" => ("Signal to noise", Some("dB"), None),
        "spreading_factor" => ("Spreading factor", None, None),
        _ => (value, None, None),
    }
}

/// The words for a reading that is a code, by its number.
fn words(value: &str) -> Option<&'static [&'static str]> {
    Some(match value {
        "port_c1" | "port_c2" => &["Idle", "Charges the bank", "Powers a device"],
        "fast_charge" => &[
            "None", "QC2", "QC3", "QC3+", "FCP", "SCP", "PD", "PPS", "PE1.1", "PE2.0", "?", "AFC",
        ],
        "wireless_protocol" => &[
            "None",
            "BPP",
            "Apple 7.5W",
            "Apple",
            "EPP",
            "Samsung",
            "Huawei",
            "Qi2 ltd",
            "Qi2",
        ],
        _ => return None,
    })
}

/// What Home Assistant makes of a value; `none` for one that is gone.
fn template(key: &str) -> String {
    if key == "bank_state" {
        // The bits of C++ `PowerBankFlag`, the most urgent first.
        return "{% set s = value_json.bank_state | default(none) %}\
                {% if s is none %}{{ none }}{% else %}{% set s = s | int %}\
                {{ 'Too hot' if s | bitwise_and(16) else 'Object on the pad' if s | bitwise_and(32) \
                else 'Charging' if s | bitwise_and(1) else 'Plugged in' if s | bitwise_and(2) \
                else 'Idle' if s | bitwise_and(8) else 'On' if s | bitwise_and(4) \
                else 'Silent' }}{% endif %}"
            .into();
    }
    match words(key) {
        None => format!("{{{{ value_json.{key} | default(none) }}}}"),
        Some(words) => format!(
            "{{% set words = {} %}}{{% set n = value_json.{key} | default(-1) | int %}}\
             {{{{ words[n] if 0 <= n < words | length else none }}}}",
            json!(words)
        ),
    }
}

/// The latest of everything a node said.
fn state(node: &Node) -> Value {
    let mut state = serde_json::Map::new();
    for (name, (value, _)) in &node.values {
        state.insert(name.clone(), json!(value));
    }
    if let Some(last) = &node.last {
        state.insert("rssi".into(), json!(last.rssi));
        state.insert("snr".into(), json!(last.snr));
        state.insert("spreading_factor".into(), json!(last.sf));
        state.insert("last_seen".into(), json!(last.time / 1000));
    }
    if let Some(raw) = &node.raw {
        state.insert("raw".into(), json!(raw));
    }
    state.into()
}

/// The newest command with an answer that is complete.
fn answer(node: &mut Node) -> Option<Value> {
    let command = node.commands.iter().find(|command| command.done)?;
    Some(json!({"command": command.text, "answer": command.answer()}))
}

/// Topic and payload of what makes Home Assistant show the node.
fn discovery(config: &Config, node: &Node) -> Vec<(String, Value)> {
    let eui = node.eui_text();
    let state_topic = format!("{}/{eui}/state", config.topic);
    let common = |name: &str, key: &str| {
        json!({
            "name": name,
            "unique_id": format!("jenwan_{eui}_{key}"),
            "availability_topic": format!("{}/status", config.topic),
            "device": {
                "identifiers": [format!("jenwan_{eui}")],
                "name": node.name,
                "manufacturer": "OxiMesh",
                "model": "JenWAN node",
            },
        })
    };
    let topic =
        |kind: &str, key: &str| format!("{}/{kind}/jenwan_{eui}/{key}/config", config.discovery);
    let mut messages = Vec::new();
    for key in state(node)
        .as_object()
        .into_iter()
        .flat_map(|state| state.keys())
    {
        if matches!(key.as_str(), "latitude" | "longitude" | "raw" | "last_seen") {
            continue;
        }
        if lpp::is_unnamed(key) {
            // Of no use there. Empty also takes one away from an older server.
            messages.push((topic("sensor", key), Value::Null));
            continue;
        }
        let (name, unit, class) = describe(key);
        let mut entry = common(name, key);
        entry["state_topic"] = json!(state_topic);
        entry["value_template"] = json!(template(key));
        if key != "bank_state" && words(key).is_none() {
            entry["state_class"] = json!("measurement");
        }
        if let Some(unit) = unit {
            entry["unit_of_measurement"] = json!(unit);
        }
        if let Some(class) = class {
            entry["device_class"] = json!(class);
        }
        if matches!(
            key.as_str(),
            "rssi"
                | "snr"
                | "spreading_factor"
                | "noise_floor"
                | "wifi_signal"
                | "channel_use"
                | "mesh_airtime"
                | "bad_packets"
                | "free_memory"
                | "uptime"
        ) {
            entry["entity_category"] = json!("diagnostic");
        }
        messages.push((topic("sensor", key), entry));
    }
    if node.last.is_some() {
        let mut entry = common("Last seen", "last_seen");
        entry["state_topic"] = json!(state_topic);
        entry["value_template"] = json!("{{ value_json.last_seen | as_datetime }}");
        entry["device_class"] = json!("timestamp");
        entry["entity_category"] = json!("diagnostic");
        messages.push((topic("sensor", "last_seen"), entry));
    }
    if node.values.contains_key("latitude") {
        let mut entry = common("Position", "position");
        entry["json_attributes_topic"] = json!(state_topic);
        entry["source_type"] = json!("gps");
        messages.push((topic("device_tracker", "position"), entry));
    }
    messages
}

/// A message from MQTT or the page: `{"port": 10, "text": "hi"}`, `hex`
/// instead of `text`, or only the text.
pub fn read_message(bytes: &[u8]) -> Option<Message> {
    let text = std::str::from_utf8(bytes).ok()?;
    let Ok(Value::Object(object)) = serde_json::from_str(text) else {
        let bytes = text.as_bytes().to_vec();
        return Some(Message { port: 10, bytes });
    };
    let port = match object.get("port") {
        None => 10,
        Some(port) => port.as_u64()?.try_into().ok()?,
    };
    let bytes = match (object.get("text"), object.get("hex")) {
        (Some(text), None) => text.as_str()?.as_bytes().to_vec(),
        (None, Some(hex)) => from_hex(hex.as_str()?)?,
        _ => return None,
    };
    Some(Message { port, bytes })
}

/// Connects, and stays connected.
pub fn start(app: Arc<App>, config: Config, password: Option<String>, jobs: mpsc::Receiver<Job>) {
    let mut options = MqttOptions::new("oxilns", &config.host, config.port);
    options.set_keep_alive(Duration::from_secs(30));
    let status_topic = format!("{}/status", config.topic);
    options.set_last_will(LastWill::new(
        &status_topic,
        "offline",
        QoS::AtLeastOnce,
        true,
    ));
    if let Some(user) = &config.user {
        options.set_credentials(user, password.unwrap_or_default());
    }
    let (client, mut connection) = Client::new(options, 64);

    let sender = client.clone();
    let publisher = (app.clone(), config.clone());
    thread::spawn(move || {
        let (app, config) = publisher;
        for job in jobs {
            // Without a broker nothing waits: Everything comes when it is back.
            if app.mqtt.connected.load(Ordering::Relaxed) {
                if let Err(error) = publish(&app, &config, &sender, job) {
                    eprintln!("mqtt: {error}");
                }
            }
        }
    });

    thread::spawn(move || {
        let prefix = format!("{}/", config.topic);
        for event in connection.iter() {
            match event {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    eprintln!("mqtt: connected to {}", config.host);
                    app.mqtt.connected.store(true, Ordering::Relaxed);
                    *lock(&app.mqtt.problem) = None;
                    // Not from this thread: it empties the queue they fill.
                    let _ = client.try_subscribe(format!("{prefix}+/send"), QoS::AtLeastOnce);
                    if config.commands {
                        let _ =
                            client.try_subscribe(format!("{prefix}+/command"), QoS::AtLeastOnce);
                    }
                    app.publish(Job::Everything);
                }
                Ok(Event::Incoming(Packet::Publish(publish))) => {
                    let topic = publish.topic.strip_prefix(&prefix);
                    // A retained one would come again with every connection.
                    if let (Some((eui, action)), false) = (
                        topic.and_then(|topic| topic.split_once('/')),
                        publish.retain,
                    ) {
                        let result = match action {
                            "send" => read_message(&publish.payload)
                                .ok_or("not a message")
                                .and_then(|message| app.send(eui, message)),
                            "command" if config.commands => std::str::from_utf8(&publish.payload)
                                .map_err(|_| "not text")
                                .and_then(|text| app.command(eui, text)),
                            _ => Ok(()),
                        };
                        if let Err(error) = result {
                            eprintln!("mqtt: message for {eui} refused: {error}");
                        }
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    app.mqtt.connected.store(false, Ordering::Relaxed);
                    let text = error.to_string();
                    let before = lock(&app.mqtt.problem).replace(text.clone());
                    if before.as_ref() != Some(&text) {
                        eprintln!("mqtt: {text}");
                    }
                    thread::sleep(Duration::from_secs(10));
                }
            }
        }
    });
}

use crate::lock;

fn publish(
    app: &App,
    config: &Config,
    client: &Client,
    job: Job,
) -> Result<(), rumqttc::ClientError> {
    if let Job::Answer(eui) = &job {
        let answer = lock(&app.server).node(eui).and_then(answer);
        if let Some(answer) = answer.filter(|_| config.commands) {
            let topic = format!("{}/{eui}/answer", config.topic);
            client.publish(topic, QoS::AtLeastOnce, false, answer.to_string())?;
        }
        return Ok(());
    }
    let mut messages = Vec::new();
    {
        let mut server = lock(&app.server);
        let mut add = |node: &Node| {
            for (topic, entry) in discovery(config, node) {
                let entry = if entry.is_null() {
                    String::new()
                } else {
                    entry.to_string()
                };
                messages.push((topic, entry));
            }
            if node.last.is_some() {
                let topic = format!("{}/{}/state", config.topic, node.eui_text());
                messages.push((topic, state(node).to_string()));
            }
        };
        match &job {
            Job::Everything => server.book.nodes.iter().for_each(&mut add),
            Job::Node(eui) => {
                if let Some(node) = server.node(eui) {
                    add(node);
                }
            }
            Job::Forget(_) | Job::Answer(_) => {}
        }
    }
    match job {
        Job::Everything => messages.push((format!("{}/status", config.topic), "online".into())),
        Job::Node(_) | Job::Answer(_) => {}
        // An empty message takes a retained one away.
        Job::Forget(eui) => {
            let keys = [
                "battery",
                "battery_voltage",
                "temperature",
                "chip_temperature",
                "humidity",
                "pressure",
                "voltage",
                "current",
                "altitude",
                "rssi",
                "snr",
                "spreading_factor",
                "last_seen",
            ];
            for key in keys
                .into_iter()
                .chain(lpp::POWER_BANK.iter().map(|entry| entry.2))
            {
                let topic = format!("{}/sensor/jenwan_{eui}/{key}/config", config.discovery);
                messages.push((topic, String::new()));
            }
            let topic = format!(
                "{}/device_tracker/jenwan_{eui}/position/config",
                config.discovery
            );
            messages.push((topic, String::new()));
            messages.push((format!("{}/{eui}/state", config.topic), String::new()));
        }
    }
    for (topic, payload) in messages {
        client.publish(topic, QoS::AtLeastOnce, true, payload)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_become_words() {
        let port = template("port_c1");
        assert!(port.contains(r#"["Idle","Charges the bank","Powers a device"]"#));
        assert!(port.ends_with("{{ words[n] if 0 <= n < words | length else none }}"));
        assert_eq!(
            template("battery"),
            "{{ value_json.battery | default(none) }}"
        );
        for entry in lpp::POWER_BANK {
            assert_ne!(describe(entry.2).0, entry.2, "has a name");
        }
    }

    #[test]
    fn messages_as_text_and_as_json() {
        let read = |text: &str| read_message(text.as_bytes()).map(|m| (m.port, m.bytes));
        assert_eq!(read("hello"), Some((10, b"hello".to_vec())));
        assert_eq!(read("42"), Some((10, b"42".to_vec())));
        assert_eq!(read(r#"{"port":7,"hex":"00ff"}"#), Some((7, vec![0, 255])));
        assert_eq!(read(r#"{"text":"hi"}"#), Some((10, b"hi".to_vec())));
        assert_eq!(read(r#"{"port":300,"text":"hi"}"#), None);
        assert_eq!(read(r#"{"hex":"0"}"#), None);
        assert_eq!(read(r#"{"hex":"+1"}"#), None);
        assert_eq!(read(r#"{"port":7}"#), None);
    }
}
