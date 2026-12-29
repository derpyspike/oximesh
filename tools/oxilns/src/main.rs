// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! A small LoRaWAN network server for JenWAN nodes on ESP915.
//!
//! `oxilns <config.toml>`; see `docs/oxilns.md`.

mod gateway;
mod gps;
mod lpp;
mod mqtt;
mod server;
mod store;
mod traffic;
mod web;

use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};
use std::{env, error, fs, io, mem, thread};

use serde::Deserialize;

use gateway::{Gateway, Packet};
use mqtt::Job;
use server::{Message, Server};
use store::Store;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// Where the page is.
    #[serde(default = "default_web")]
    web: String,
    /// Where the packet forwarder sends to.
    #[serde(default = "default_gateway")]
    gateway: String,
    /// Power of our answers, at the radio's connector.
    #[serde(default = "default_power")]
    gateway_dbm: i8,
    /// Serial port of the gateway's GPS.
    gps: Option<String>,
    data: PathBuf,
    mqtt: Option<mqtt::Config>,
}

fn default_web() -> String {
    "127.0.0.1:8080".into()
}

fn default_gateway() -> String {
    "127.0.0.1:1700".into()
}

fn default_power() -> i8 {
    14
}

/// What all threads share.
pub struct App {
    pub server: Mutex<Server>,
    pub store: Store,
    pub mqtt: mqtt::Status,
    pub mqtt_host: Option<String>,
    pub started: u64,
    jobs: mpsc::Sender<Job>,
}

impl App {
    /// Tells the MQTT side, if there is one.
    pub fn publish(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    /// Keeps a message for a node, over a restart too.
    pub fn send(&self, eui: &str, message: Message) -> Result<(), &'static str> {
        let mut server = lock(&self.server);
        server.send(eui, message)?;
        self.keep(&server)
    }

    /// The same for a Nexus command.
    pub fn command(&self, eui: &str, text: &str) -> Result<(), &'static str> {
        let mut server = lock(&self.server);
        server.command(now(), eui, text)?;
        self.keep(&server)
    }

    fn keep(&self, server: &Server) -> Result<(), &'static str> {
        self.store.save(&server.book).map_err(|error| {
            eprintln!("nodes.json: {error}");
            "it is not saved, see the log"
        })
    }
}

/// A thread that panicked is no reason for the others to stop.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Milliseconds since 1970.
pub fn now() -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.unwrap_or_default().as_millis() as u64
}

/// The broker's password, from systemd's credentials.
fn password() -> Option<String> {
    let directory = PathBuf::from(env::var_os("CREDENTIALS_DIRECTORY")?);
    let text = fs::read_to_string(directory.join("oxilns.mqtt-password")).ok()?;
    Some(text.trim_end().to_owned())
}

fn main() -> Result<(), Box<dyn error::Error>> {
    let path = env::args_os().nth(1).ok_or("usage: oxilns <config.toml>")?;
    let config: Config = toml::from_str(&fs::read_to_string(path)?)?;
    let store = Store::open(config.data)?;
    let book = store.load()?;
    let mut server = Server::new(book);
    store.frames(|frame| server.remember(frame))?;
    let mut gateway = Gateway::bind(&config.gateway)?;
    let (jobs, receiver) = mpsc::channel();
    let app = Arc::new(App {
        server: Mutex::new(server),
        store,
        mqtt: mqtt::Status::default(),
        mqtt_host: config.mqtt.as_ref().map(|mqtt| mqtt.host.clone()),
        started: now(),
        jobs,
    });
    // The first start makes the network's number.
    app.store.save(&lock(&app.server).book)?;
    if let Some(mqtt) = config.mqtt {
        mqtt::start(app.clone(), mqtt, password(), receiver);
    }
    if let Some(gps) = config.gps {
        gps::start(app.clone(), gps);
    }
    web::start(app.clone(), config.web);
    loop {
        if let Err(error) = serve(&app, &mut gateway, config.gateway_dbm) {
            eprintln!("gateway: {error}");
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// One packet of the forwarder.
fn serve(app: &App, gateway: &mut Gateway, power_dbm: i8) -> io::Result<()> {
    let packet = gateway.receive()?;
    let now = now();
    let mut server = lock(&app.server);
    server.gateway.last_seen = Some(now);
    let frames = match packet {
        Packet::Heard(frames) => frames,
        Packet::Status { temperature } => {
            server.gateway.temperature = temperature;
            return Ok(());
        }
        Packet::Refused(error) => {
            eprintln!("gateway: did not send: {error}");
            server.problem(now, error);
            return Ok(());
        }
        Packet::Nothing => return Ok(()),
    };
    for heard in frames {
        let outcome = server.heard(now, &heard);
        // First of all: the window opens in a second, and a card is slow.
        if let Some(transmit) = &outcome.transmit {
            if let Err(error) = gateway.send(transmit, power_dbm) {
                server.problem(now, error.to_string());
            }
        }
        if outcome.changed {
            app.store.save(&server.book)?;
        }
        app.store
            .append_frames(&mem::take(&mut server.new_frames))?;
        if let Some((eui, reading)) = outcome.reading {
            let eui = server::to_hex(&eui);
            app.store.append(&eui, &reading)?;
            if outcome.answered {
                app.publish(Job::Answer(eui.clone()));
            }
            app.publish(Job::Node(eui));
        }
    }
    Ok(())
}
