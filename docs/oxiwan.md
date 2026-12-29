# OxiWAN: telemetry over LoRaWAN

With OxiWAN a node also works as a LoRaWAN device: next to the mesh it sends
its battery, sensors and position to a LoRaWAN gateway. It is OxiMesh's version
of JenWAN from C++ Nexus. The commands are the same, `/nexus JW`, and the
other docs call it JenWAN too.

There are two ways to receive the data:

- **Your own gateway and [OxiLNS](oxilns.md)**, our LoRaWAN server with a web
  page, MQTT and Home Assistant.
- **A network that exists**, such as [The Things Network](#the-things-network-ttn),
  or a server such as [ChirpStack](#chirpstack).

## Which nodes

- ESP32 boards with PSRAM: in the normal images. The Heltec V3 has none.
- T1000-E, Mesh Tracker X1, WisMesh Tag, Wio Tracker L1 and RAK3401 1W: the
  `-oxicore-rnode-jenwan` image.

## Regions

`JW REGION` has to be set; there is no default. It has nothing to do with the
region of the mesh.

| Region | |
|---|---|
| `EU868` | Europe, the one for TTN there |
| `EU433` | Europe, 433 MHz, for radios of that band |
| `IN865` | India |
| `ESP915` | Our own plan at 915 MHz, **only for Spain**: see [ESP915](esp915.md) |

US915, AU915, CN470, AS923 and KR920 are not there yet. The radio and the
antenna have to fit the band.

## What it sends

Every kind of reading is a source with its own interval. All are off at first.

| Source | Sends | Bytes |
|---|---|---|
| `DEV` | Battery in % and volts, chip temperature | 11 |
| `ENV` | Temperature, humidity, air pressure | 11 |
| `PWR` | Voltage and current of an INA sensor | 8 |
| `POS` | Position and altitude | 11 |
| `RADIO` | How the mesh radio and the node are doing | 30 |

```
/nexus-local JW SOURCE DEV ON
/nexus-local JW INTERVAL DEV 900
```

- The interval is in seconds, from 60 to 604800 (a week). 0 is off.
- Sources that are due at about the same time go in one message, as far as it
  fits. The slowest rates carry 51 bytes.
- What the node does not have is left out: no sensor, no reading.
- **`POS` is the last position the node knows, to about 11 m**, whatever
  precision the mesh channels have. It can be an old one.
- `JW TELEMETRY` sends all sources now, `JW UPLINK 10 txt:hello` a text of
  your own on port 10.

There is one radio. For each message it leaves the mesh for about two seconds,
for a join about six, and hears nothing there meanwhile. `JW DUTY ON`, the
default, keeps the band's duty cycle. The node never sends louder than its own
TX power (`lora.tx_power`).

### Format

Messages go out on port 1 (`JW PORT`) as CayenneLPP: for every value a channel,
a type and the number. The types are the standard's, the channels are ours:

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

13 to 17 are analog inputs (0x02): signed, in steps of 0.01. OxiMesh does not
send 5 to 11.

The state of a power bank has a bit each for charging, plugged in, live,
asleep, too hot, object on the pad and wireless active, from bit 0. With
nothing plugged in it only sends channel 5.

### Who can read it

LoRaWAN encrypts the data with keys that come from the AppKey. The server has
that key, so whoever runs the server can read everything, position included.
With TTN that is TTN.

## Your own server: OxiLNS

[OxiLNS](oxilns.md) is one small program for a Raspberry Pi with an SX1302 or
SX1303 gateway. It keeps the readings, shows them on a page with charts and a
map, sends them to MQTT, where Home Assistant finds the nodes by itself, and
can run Nexus commands on a node the mesh does not reach. It only knows
ESP915, so **it is only for Spain**.

"Add node" on its page makes the keys and shows the commands for the node.

## The Things Network (TTN)

**Not tried on TTN yet.** The node speaks normal LoRaWAN 1.0 and joined a
gateway with a test server on EU868, but never TTN itself. You need a TTN
gateway in range. ESP915 does not work there: TTN does not have it.

### 1. Register the node

In the TTN console open your application, or make one, and choose **Register
end device**, then **Enter end device specifics manually**:

| Field | |
|---|---|
| Frequency plan | Europe 863-870 MHz (SF9 for RX2 - recommended) |
| LoRaWAN version | 1.0.3. **Not 1.1**, which needs a second key |
| Regional Parameters version | RP001 1.0.3 revision A |
| JoinEUI | `0000000000000000` if you have none, then **Confirm** |
| DevEUI | **Generate** |
| AppKey | **Generate** |

### 2. Set up the node

The keys go in the order JoinEUI, DevEUI, AppKey, as the console shows them,
without spaces:

```
/nexus-local JW REGION EU868
/nexus-local JW OTAA <JoinEUI> <DevEUI> <AppKey>
/nexus-local JW SOURCE DEV ON
/nexus-local JW INTERVAL DEV 900
/nexus-local JW SOURCE ENV ON
/nexus-local JW INTERVAL ENV 900
/nexus-local JW ON
```

**Type them on the node itself, never over a mesh channel:** the second one
carries the key. The settings are saved at once, without `/nexus SAVE`.

The node now joins. It starts at SF7 and goes one step slower with every try.
`JW STATUS` says `joined` when it worked, and the console shows the join under
"Live data".

### 3. Add the decoder

**Do not choose "CayenneLPP" as the formatter.** TTN's own does not know the
types for battery, voltage, current and uptime, and it drops the whole message
when it meets one.

Choose **Custom JavaScript formatter** for uplinks instead, and paste
[`oxiwan-decoder.js`](oxiwan-decoder.js). A message then looks like this:

```json
{
  "battery_percent": 87,
  "battery_volts": 3.92,
  "chip_celsius": 30.5,
  "temperature_celsius": 21.4,
  "humidity_percent": 55.5,
  "pressure_hpa": 1013.2
}
```

From there TTN can pass it on over MQTT or webhooks.

### 4. Mind the limits

TTN allows each node
[30 seconds of airtime up and 10 messages down per day](https://www.thethingsnetwork.org/docs/lorawan/duty-cycle/).
The node does not count that. For `DEV` and `ENV` together, 22 bytes, we
calculated:

| Rate | One message | Shortest interval |
|---|---|---|
| SF7 | 77 ms | 4 minutes |
| SF8 | 144 ms | 7 minutes |
| SF9 | 247 ms | 12 minutes |
| SF10 | 494 ms | 24 minutes |
| SF11 | 987 ms | 48 minutes |
| SF12 | 1810 ms | 87 minutes |

So 15 minutes are fine up to SF9. Far from a gateway take an hour or more.
Leave `JW ADR ON`, the default, so that TTN can choose a faster rate, and
`JW CONFIRMED OFF`, because every confirmation is a message down.

## ChirpStack

Also not tried yet. Make a device profile for EU868 with LoRaWAN 1.0.3 and
join over the air (OTAA), and put [`oxiwan-decoder.js`](oxiwan-decoder.js) in as
its JavaScript codec: ChirpStack 4 calls the same function. The keys and the
node's commands are those of TTN above, and the airtime limit is only the
law's.

## Messages to the node

The node only listens right after it has sent, so a message waits for the next
uplink. `JW DOWNLINK` says what the node does with one:

| | |
|---|---|
| `OFF` | Nothing, the default |
| `STORE` | Keeps the last ones; `JW DOWNLINK` shows them |
| `TEXT` | Also sends readable text to a mesh channel: `JW DOWNLINK TEXT CHAN 1` |
| `CMD` | As `STORE`, and runs Nexus commands |

**With `CMD`, whoever can send messages in your application controls the
node.** Commands arrive on port 11: one byte with a number of your choice, then
the command as text. The answer comes back on port 11 with the same number, and
the decoder shows it. OxiLNS does all that for you.

## Commands

All of them need a target: `/nexus-local` on the node itself, or
`/nexus-node <name>` over the mesh for everything without a key.

| `JW ...` | |
|---|---|
| `STATUS` | Joined or not, last message, next one |
| `ON`, `OFF` | |
| `REGION`, `OTAA`, `ABP` | Band and keys. A new region or key ends the session |
| `JOIN`, `JOIN CLEAR` | Join now; forget the session |
| `RESTART` | Join again from the start |
| `SOURCE`, `INTERVAL`, `PORT` | What is sent, how often and where |
| `TELEMETRY`, `UPLINK` | Send now |
| `DOWNLINK` | See above |
| `ADR`, `DUTY`, `CONFIRMED` | `ON` or `OFF` |
| `CLEAR` | Wipes everything, keys too |

## It does not join

- `JW STATUS` shows the region and the last four digits of the DevEUI.
- The network has to know the same three keys, in the same byte order.
- The node has to be allowed to send at all (`lora.tx_enabled`).
- After erasing a node its join counter starts at 0 again, and a network
  refuses numbers it has seen. Register it as a new device then.
- Between tries the node waits one minute at first and up to 15 later.
  `JW JOIN` tries at once if the duty cycle allows it.
