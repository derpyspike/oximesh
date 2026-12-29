# oxilns: a LoRaWAN server for JenWAN nodes

`tools/oxilns` is the network side of [JenWAN on ESP915](esp915.md): one
program that takes the frames of one gateway, keeps the nodes and their
readings, shows them on a web page and hands them to MQTT, where Home
Assistant finds them by itself. **ESP915 is only for Spain.**

It is LoRaWAN 1.0 with devices of class A that join over the air. The server
uses the same `oximesh-lorawan` crate as the nodes.

## Install

The gateway is an SX1302 or SX1303 for 902-928 MHz with Semtech's packet
forwarder, set up for the channels of `docs/esp915.md` and a server at
`127.0.0.1:1700`. For a 64-bit Raspberry Pi, from `tools/oxilns`:

```sh
rustup target add aarch64-unknown-linux-musl
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --release --target aarch64-unknown-linux-musl
```

The result needs nothing else on the Pi. It goes to `/usr/local/bin/oxilns`,
`oxilns.toml` and the forwarder's `gateway.json` to `/etc/oxilns`, and the two
`.service` files to `/etc/systemd/system`.

**The page has no login.** Who reaches it can add nodes and send to them, so
give it an address of a private network, such as Tailscale's.

With `gps` in `oxilns.toml` the page also shows the gateway's own GPS: antenna,
satellites and position. Take `gps_tty_path` out of the forwarder's
`gateway.json` then, two programs cannot read one port.

## Add a node

"Add node" makes the keys and shows the commands to type on the node. They
carry its key: type them on the node itself, not over a mesh channel. They are
shown once; "New key" makes others.

The node sends every 15 minutes; `JW INTERVAL` changes that. What is due at
about the same time goes in one message, as far as it fits. The radio leaves the mesh for about
two seconds each time.

How the mesh radio is doing (noise floor, Wi-Fi signal, channel use, airtime, bad packets, free
memory and uptime) is off at first:

    /nexus-local JW SOURCE RADIO ON
    /nexus-local JW INTERVAL RADIO 900

## MQTT

Give the broker in `[mqtt]` of `oxilns.toml`, and put the password into
`/etc/credstore/oxilns.mqtt-password`.

| Topic | |
|---|---|
| `jenwan/status` | `online` or `offline`, retained |
| `jenwan/<DevEUI>/state` | The latest of every reading as JSON, retained |
| `jenwan/<DevEUI>/send` | A message to the node: text, or `{"port": 10, "hex": "00ff"}` |
| `jenwan/<DevEUI>/command` | A Nexus command as text, with `commands = true` |
| `jenwan/<DevEUI>/answer` | `{"command", "answer"}`, once the answer is complete |

While the broker is away nothing waits for it; the latest readings go out when
it is back. The history on the server has all of them.

A message has up to 48 bytes and goes out after the next uplink of the node,
once: a node that does not hear it does not get it. `JW DOWNLINK` says what
the node does with it.

## Readings

Nodes send CayenneLPP. The type of a value is the standard's, the channel is
ours:

| Channel | |
|---|---|
| 1 | Position |
| 2 | The node: battery, chip temperature (C++) |
| 3 | Weather |
| 4 | INA voltage and current |
| 5 | Power bank (C++, Mesh Pocket V2): battery, voltage, cell temperature, state |
| 6 | Its bus: voltage, current, fast charge protocol |
| 7, 8 | Its ports C1 and C2: 0 idle, 1 charges the bank, 2 powers a device |
| 9 | Its wireless pad: power, protocol |
| 10, 11 | Its board temperatures |
| 12 | Noise floor on the mesh channel in dBm (analog input), uptime in seconds (generic, 0x64) |
| 13 | Wi-Fi signal in dBm |
| 14, 15 | Mesh airtime of everybody, and of the node itself, in % |
| 16 | Mesh packets received damaged since the last report, in % |
| 17 | Free memory in KiB |

13 to 17 are analog inputs (0x02): signed, in steps of 0.01.

The state has a bit each for charging, plugged in, live, asleep, too hot,
object on the pad and wireless active, from bit 0. A power bank with nothing
plugged in only sends channel 5. Anything else shows as
`channel_40_type_67` with the number as it was sent, and not in Home
Assistant.

## Commands

The "Commands" tab of a node runs a command on it, also when the mesh does
not reach it any more. The node has to allow it first, on the node itself or
over a Nexus channel:

```
/nexus-local JW DOWNLINK CMD
```

It is off by default. A command goes down after the next uplink, like a
message, and runs as if typed as `/nexus-local`. The answer comes back in one
or more uplinks as soon as the duty cycle allows, up to 1000 bytes of it.

- **Who reaches the page can command such a node.** There is no login yet.
- MQTT cannot, unless `[mqtt]` has `commands = true`.
- The page and `nodes.json` keep the last 8 commands and answers in the clear.
  Do not send passwords or keys.
- The node refuses `FSFORMAT` and `JW OFF`, `CLEAR`, `REGION`, `OTAA` and
  `ABP`: they would end the connection. Other commands can do that too, such as
  turning its transmitter off.
- A command has up to 48 bytes and is sent once. "No answer yet" can mean that
  the command or its answer was lost: ask again.

The frames are described in `crates/oximesh-lorawan/src/command.rs`.

## Channels

The "Channels" tab counts the messages on each channel at each spreading
factor, and the same for each node. It also shows their average signal and SNR
and their time on the air. "Heard" are uplinks and joins, "Sent" the gateway's
own answers. A stranger is a LoRaWAN frame of no node here.

## The rules

The server keeps the gateway's side of `docs/esp915.md`:

- 1 % on the usual channels and 10 % on the strong ones. An answer that has no
  airtime left in window 1 goes to window 2, or waits for the next uplink.
  A restart forgets the airtime of the last minutes.
- 14 dBm, unless `gateway_dbm` says otherwise.
- "Spreading factor" in a node's settings says who chooses it:
  - **the gateway (ADR)**, the default: it looks at the best of at least 5
    uplinks and wants 10 dB to spare. With 3 dB more it asks for a faster rate
    and then less power, down to 7 dBm. With 3 dB less it asks for more power
    and then a slower rate.
  - **the node**: it keeps the rate it joined with.
  - **always SF7 to SF12**.

  Only the gateway's choice turns the power below "Most power", 14 dBm at
  first. All of them need `JW ADR ON` on the node, its default. Without it the
  server never tells it a rate or a power.
- A node that hears no answer to 96 uplinks takes full power by itself and
  then gets slower. The server corrects that when it hears the node again.

## Files

All in `data`: `nodes.json` has the nodes **with their keys** and counters, and
`history/<DevEUI>.jsonl` every reading, one per line.
`frames.jsonl` has every message on the air for the Channels tab, without its
content. Nothing is ever deleted
from the history, also not when a node is removed. A backup of `nodes.json`
that is older than the last join is of no use: the node has to join again.

The map loads its tiles from OpenStreetMap, which so learns the area your
gateway and nodes are in. It only does so when one of them has a position.
`position.json` is the last position of the gateway.

## Try it without a radio

`cargo run --example node -- 127.0.0.1:1700 <JoinEUI> <DevEUI> <AppKey> 8`
plays a gateway with one node, with the keys of "Add node".
