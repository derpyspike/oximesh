// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The page and what it asks for.

use std::io::{self, Read};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server as Http};

use crate::mqtt::{read_message, Job};
use crate::server::{Chooser, FrameLine, Node, REGION};
use crate::{lock, now, App};

const PAGE: &str = include_str!("page.html");
const NAME_MAX: usize = 32;
const DAY_MS: u64 = 86_400_000;

/// A status and what to say.
type Reply = (u16, Value);

/// Serves the page. The address may not be there yet (Tailscale at boot), so
/// this waits for it; the radio does not wait for the page.
pub fn start(app: Arc<App>, address: String) {
    thread::spawn(move || {
        let http = loop {
            match Http::http(&address) {
                Ok(http) => break Arc::new(http),
                Err(error) => {
                    eprintln!("web: {address}: {error}, trying again");
                    thread::sleep(Duration::from_secs(10));
                }
            }
        };
        eprintln!("web: http://{address}");
        for _ in 0..4 {
            let (http, app) = (http.clone(), app.clone());
            thread::spawn(move || loop {
                match http.recv() {
                    Ok(request) => {
                        // The browser left before it had everything.
                        let _ = answer(&app, request);
                    }
                    Err(error) => {
                        eprintln!("web: {error}");
                        thread::sleep(Duration::from_secs(1));
                    }
                }
            });
        }
    });
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name, value).expect("only constants come here")
}

fn answer(app: &App, mut request: Request) -> io::Result<()> {
    let url = request.url().to_owned();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    if path == "/" && *request.method() == Method::Get {
        let policy = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
                      connect-src 'self'; img-src data: https://tile.openstreetmap.org; \
                      base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
        let page = Response::from_string(PAGE)
            .with_header(header("Content-Type", "text/html; charset=utf-8"))
            .with_header(header("Content-Security-Policy", policy))
            .with_header(header("Cache-Control", "no-store"));
        return request.respond(page);
    }
    let (status, body) = match request.method() {
        Method::Get => get(app, path, query),
        Method::Post => post(app, path, &mut request),
        _ => failed(405, "GET or POST"),
    };
    let response = Response::from_string(body.to_string())
        .with_status_code(status)
        .with_header(header("Content-Type", "application/json"))
        .with_header(header("Cache-Control", "no-store"));
    request.respond(response)
}

fn failed(status: u16, text: &str) -> Reply {
    (status, json!({ "error": text }))
}

fn get(app: &App, path: &str, query: &str) -> Reply {
    if path == "/api/state" {
        return (200, state(app));
    }
    let days = query
        .strip_prefix("days=")
        .and_then(|days| days.parse().ok());
    let days: u64 = days.unwrap_or(1).clamp(1, 366);
    let from = now().saturating_sub(days * DAY_MS);
    if path == "/api/traffic" {
        return match app.store.traffic(from) {
            Ok(traffic) => {
                let cells: Vec<_> = traffic.cells().collect();
                (200, json!({"since": traffic.since, "cells": cells}))
            }
            Err(error) => failed(500, &error.to_string()),
        };
    }
    if let Some(eui) = path.strip_prefix("/api/history/") {
        if lock(&app.server).node(eui).is_none() {
            return failed(404, "there is no such node");
        }
        return match app.store.history(eui, from) {
            Ok(readings) => (200, json!(readings)),
            Err(error) => failed(500, &error.to_string()),
        };
    }
    failed(404, "there is no such page")
}

/// Everything but the keys.
fn state(app: &App) -> Value {
    let server = lock(&app.server);
    let node = |node: &Node| {
        json!({
            "eui": node.eui_text(),
            "name": node.name,
            "joined": node.is_joined().then_some(node.joined).flatten(),
            "uplinks": node.uplinks,
            "missed": node.missed,
            "waiting": node.queue.len(),
            "commands": node.commands.iter().map(|command| json!({
                "text": command.text,
                "time": command.time,
                "sent": command.sent,
                "answer": command.answer(),
                "done": command.done,
            })).collect::<Vec<_>>(),
            "max_dbm": node.max_dbm,
            "chooser": node.chooser,
            "power_dbm": node.power_dbm(),
            "last": node.last,
            "values": node.values,
            "raw": node.raw,
        })
    };
    let frame = |frame: &FrameLine| {
        let mut line = json!(frame);
        line["airtime_ms"] = json!(frame.airtime_ms());
        line
    };
    json!({
        "now": now(),
        "started": app.started,
        "channels": REGION.channels(),
        "strong_channels": REGION.channels().iter().filter(|&&hz| REGION.is_strong(hz)).collect::<Vec<_>>(),
        "gateway": server.gateway,
        "gps": server.gps,
        "satellites": server.gps.satellites().collect::<Vec<_>>(),
        "nodes": server.book.nodes.iter().map(node).collect::<Vec<_>>(),
        "frames": server.frames.iter().map(frame).collect::<Vec<_>>(),
        "mqtt": {
            "host": app.mqtt_host,
            "connected": app.mqtt.connected.load(Ordering::Relaxed),
            "problem": *lock(&app.mqtt.problem),
        },
    })
}

fn name(body: &Value) -> Option<String> {
    let name = body["name"].as_str()?.trim();
    let good =
        !name.is_empty() && name.chars().count() <= NAME_MAX && !name.chars().any(char::is_control);
    good.then(|| name.to_owned())
}

fn post(app: &App, path: &str, request: &mut Request) -> Reply {
    // Another site in the same browser cannot send this type unasked.
    let json = request.headers().iter().any(|header| {
        header.field.equiv("Content-Type") && header.value.as_str() == "application/json"
    });
    if !json {
        return failed(415, "application/json, please");
    }
    let mut bytes = Vec::new();
    if request
        .as_reader()
        .take(4096)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return failed(400, "the request was cut off");
    }
    let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
        return failed(400, "not JSON");
    };
    if path == "/api/nodes" {
        let Some(name) = name(&body) else {
            return failed(400, "a name has 1 to 32 characters");
        };
        let mut server = lock(&app.server);
        let (eui, commands) = server.add(name);
        return saved(app, &server, json!({"eui": eui, "commands": commands}));
    }
    let Some((eui, action)) = path
        .strip_prefix("/api/nodes/")
        .and_then(|rest| rest.split_once('/'))
    else {
        return failed(404, "there is no such page");
    };
    if action == "send" {
        let Some(message) = read_message(&bytes) else {
            return failed(400, "text or hex, and a port");
        };
        return match app.send(eui, message) {
            Ok(()) => (200, json!({})),
            Err(error) => failed(400, error),
        };
    }
    if action == "command" {
        let text = body["text"].as_str().unwrap_or_default();
        return match app.command(eui, text) {
            Ok(()) => (200, json!({})),
            Err(error) => failed(400, error),
        };
    }
    let mut server = lock(&app.server);
    let Some(node) = server.node(eui) else {
        return failed(404, "there is no such node");
    };
    let mut result = json!({});
    match action {
        "rename" => {
            let Some(name) = name(&body) else {
                return failed(400, "a name has 1 to 32 characters");
            };
            node.name = name;
        }
        "power" => {
            let dbm = body["max_dbm"]
                .as_i64()
                .filter(|dbm| (7..=27).contains(dbm));
            let Some(dbm) = dbm else {
                return failed(400, "the most power is 7 to 27 dBm");
            };
            node.max_dbm = dbm as i8;
        }
        "rate" => match serde_json::from_value(body["chooser"].clone()) {
            Ok(Chooser::Fixed(sf)) if !(7..=12).contains(&sf) => {
                return failed(400, "the spreading factor is 7 to 12");
            }
            Ok(chooser) => node.chooser = chooser,
            Err(_) => {
                return failed(
                    400,
                    "chooser is \"gateway\", \"node\" or {\"fixed\": 7 to 12}",
                )
            }
        },
        "clear" => node.clear_queue(),
        "key" => result = json!({"commands": server.new_key(eui)}),
        "remove" => server.book.nodes.retain(|node| node.eui_text() != eui),
        _ => return failed(404, "there is no such action"),
    }
    app.publish(if action == "remove" {
        Job::Forget(eui.to_owned())
    } else {
        Job::Node(eui.to_owned())
    });
    saved(app, &server, result)
}

fn saved(app: &App, server: &crate::server::Server, result: Value) -> Reply {
    match app.store.save(&server.book) {
        Ok(()) => (200, result),
        Err(error) => failed(500, &format!("not saved: {error}")),
    }
}
