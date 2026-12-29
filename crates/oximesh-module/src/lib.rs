// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Protocol-neutral module contract.
//!
//! Modules receive decoded ingress data and reply through a sink. They never
//! own the radio. Meshtastic text, telemetry, the packet firewall, Nexus-RS,
//! MeshCore and RNode can all implement this contract without sharing internal
//! radio state.

#![forbid(unsafe_code)]
#![no_std]

#[cfg(test)]
extern crate std;

pub mod rtttl;
use heapless::String;
use oximesh_proto::meshtastic::{Data, ModuleConfig_, PortNum};

/// Stable module identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleId {
    /// Meshtastic text bridge.
    Text,
    /// Position module.
    Position,
    /// Telemetry module.
    Telemetry,
    /// Packet firewall.
    Firewall,
    /// Nexus command layer.
    Nexus,
    /// MeshCore/JenCore persona.
    MeshCore,
    /// Reticulum/RNode persona.
    RNode,
    /// Sensor/I2C modules.
    Sensors,
    /// External notification output (LED, buzzer or vibration).
    ExternalNotification,
    /// Board or application specific module.
    Custom(u8),
}

/// One decoded ingress event.
#[derive(Clone, Copy, Debug)]
pub struct Ingress<'a> {
    /// Channel index, when the protocol has one.
    pub channel: u8,
    /// Sender node number, when known.
    pub from: u32,
    /// Destination node number, when known.
    pub to: u32,
    /// Decoded Meshtastic data.
    pub data: &'a Data,
    /// Receive RSSI.
    pub rssi_dbm: i16,
    /// Receive SNR in quarter-decibels.
    pub snr_q4: Option<i16>,
    /// Receiver monotonic time in milliseconds.
    pub now_ms: u32,
    /// Addressed to this node (not a broadcast).
    pub to_us: bool,
    /// C++ `isMutedForPacket`: a DM from a muted node, or on a muted channel.
    pub muted: bool,
}

/// Result of module processing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleResult {
    /// The module consumed the packet.
    Handled,
    /// The module did not consume the packet.
    Ignored,
}

/// Side effects a module can request without touching the radio.
pub trait ModuleSink {
    /// Sends decoded data on a channel.
    fn send_data(&mut self, data: Data, channel: u8);
    /// Emits a short diagnostic line.
    fn log(&mut self, text: &str);
}

/// A module implementation.
pub trait Module {
    /// Stable identifier.
    fn id(&self) -> ModuleId;
    /// Whether this module wants a Meshtastic port.
    fn wants(&self, portnum: PortNum) -> bool;
    /// Processes one ingress packet.
    fn on_data(&mut self, input: &Ingress<'_>, sink: &mut dyn ModuleSink) -> ModuleResult;
    /// Periodic housekeeping. Modules with timed outputs override this.
    fn tick(&mut self, _now_ms: u32) {}
}

/// A board output driven by [`ExternalNotification`].
pub trait NotificationOutput {
    /// Turns the logical notification output on or off.
    fn set(&mut self, on: bool);

    /// Starts a message alert. The same as `set(true)` unless the output
    /// has an alert of its own (C++ `triggerVibraOutput` plays the
    /// DRV2605's alert waveform).
    fn alert(&mut self) {
        self.set(true);
    }
}

/// One output with its state (C++ `externalCurrentState`).
struct Output {
    output: &'static mut dyn NotificationOutput,
    on: bool,
}

impl Output {
    fn set(&mut self, on: bool) {
        self.on = on;
        self.output.set(on);
    }
}

/// The C++ ExternalNotification module's message and bell path, on up to
/// three outputs: the notification LED (C++ output 0), the vibration motor
/// (output 1) and the buzzer (output 2). Each has its own alert switches;
/// LED, motor and a plain buzzer pin toggle every `output_ms` while the
/// alert nags, as C++ `runOnce`; with `use_pwm` the board's buzzer plays
/// the ringtone over and over instead, finishing the last one.
pub struct ExternalNotification {
    led: Option<Output>,
    vibra: Option<Output>,
    buzzer: Option<Output>,
    use_pwm: bool,
    alert_message_buzzer: bool,
    alert_bell_buzzer: bool,
    /// The buzzer takes part in this alert (C++ `buzzerShouldAlert`).
    buzzing: bool,
    enabled: bool,
    output_ms: u32,
    alert_message: bool,
    alert_bell: bool,
    alert_message_vibra: bool,
    alert_bell_vibra: bool,
    nag_timeout_secs: u32,
    active: bool,
    next_toggle_ms: u32,
    active_until_ms: u32,
}

static NOTIFICATION_PRESENT: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static RING_BELL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// [`ring_message`] was called.
#[cfg(feature = "waypoint")]
static RING_MESSAGE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static NAGGING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static STOP_NOW: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static MUTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// `config.device.buzzer_mode`, as its number (C++ `canBuzz`).
static BUZZER_MODE: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
/// The ringtone (C++ `/prefs/ringtone.proto`).
static RINGTONE: critical_section::Mutex<core::cell::RefCell<String<231>>> =
    critical_section::Mutex::new(core::cell::RefCell::new(String::new()));

/// The device's buzzer mode and the ringtone changed (boot, admin): alerts
/// use them from now on.
pub fn configure_buzzer(
    mode: oximesh_proto::meshtastic::Config_::DeviceConfig_::BuzzerMode,
    ringtone: &str,
) {
    BUZZER_MODE.store(mode.0, core::sync::atomic::Ordering::Relaxed);
    critical_section::with(|cs| {
        let mut stored = RINGTONE.borrow(cs).borrow_mut();
        stored.clear();
        let _ = stored.push_str(ringtone.get(..ringtone.len().min(231)).unwrap_or(""));
    });
}

/// C++ `canBuzz`: the buzzer is neither off nor kept for system sounds.
fn can_buzz() -> bool {
    use oximesh_proto::meshtastic::Config_::DeviceConfig_::BuzzerMode;
    let mode = BuzzerMode(BUZZER_MODE.load(core::sync::atomic::Ordering::Relaxed));
    mode != BuzzerMode::Disabled && mode != BuzzerMode::SystemOnly
}

fn direct_messages_only() -> bool {
    use oximesh_proto::meshtastic::Config_::DeviceConfig_::BuzzerMode;
    BuzzerMode(BUZZER_MODE.load(core::sync::atomic::Ordering::Relaxed)) == BuzzerMode::DirectMsgOnly
}

/// Starts the ringtone (the C++ default without one).
fn play_ringtone() {
    critical_section::with(|cs| {
        let ringtone = RINGTONE.borrow(cs).borrow();
        rtttl::play(if ringtone.is_empty() {
            rtttl::DEFAULT_RINGTONE
        } else {
            ringtone.as_str()
        });
    });
}

/// A changed module config, for the module's next tick.
static NEW_CONFIG: critical_section::Mutex<
    core::cell::RefCell<Option<ModuleConfig_::ExternalNotificationConfig>>,
> = critical_section::Mutex::new(core::cell::RefCell::new(None));

/// The external notification config changed (admin, Nexus): the module
/// takes it on its next tick, with no reboot (C++ reboots to apply it).
pub fn configure_notification(config: &ModuleConfig_::ExternalNotificationConfig) {
    critical_section::with(|cs| *NEW_CONFIG.borrow(cs).borrow_mut() = Some(*config));
}

/// True while a notification is sounding (C++ `nagging()`).
pub fn notification_nagging() -> bool {
    NAGGING.load(core::sync::atomic::Ordering::Relaxed)
}

/// Silences the sounding notification on the next tick (C++ `stopNow`).
pub fn stop_notification() {
    STOP_NOW.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// Mutes or unmutes the notification until reboot (C++ `setMute`).
pub fn set_notification_muted(muted: bool) {
    MUTED.store(muted, core::sync::atomic::Ordering::Relaxed);
    if muted {
        stop_notification();
    }
}

/// True while muted (C++ `getMute`).
pub fn notification_muted() -> bool {
    MUTED.load(core::sync::atomic::Ordering::Relaxed)
}

/// True once an [`ExternalNotification`] module exists.
pub fn notification_present() -> bool {
    NOTIFICATION_PRESENT.load(core::sync::atomic::Ordering::Relaxed)
}

/// Rings on the next tick as for a message that is no DM (C++
/// `startNotification`, for a new waypoint).
#[cfg(feature = "waypoint")]
pub fn ring_message() {
    RING_MESSAGE.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// Nexus `BELL`: the notification module rings on its next tick, as for a
/// bell character.
pub fn ring_bell() {
    RING_BELL.store(true, core::sync::atomic::Ordering::Relaxed);
}

impl ExternalNotification {
    /// Builds the module from the persisted config, with the board's LED
    /// and vibration motor where it has them.
    pub fn new(
        led: Option<&'static mut dyn NotificationOutput>,
        vibra: Option<&'static mut dyn NotificationOutput>,
        config: &ModuleConfig_::ExternalNotificationConfig,
    ) -> Self {
        Self::with_buzzer(led, vibra, None, config)
    }

    /// As [`Self::new`], with a plain buzzer pin (C++ `output_buzzer`
    /// without `use_pwm`).
    pub fn with_buzzer(
        led: Option<&'static mut dyn NotificationOutput>,
        vibra: Option<&'static mut dyn NotificationOutput>,
        buzzer: Option<&'static mut dyn NotificationOutput>,
        config: &ModuleConfig_::ExternalNotificationConfig,
    ) -> Self {
        NOTIFICATION_PRESENT.store(true, core::sync::atomic::Ordering::Relaxed);
        let output = |output| Output { output, on: false };
        let mut module = Self {
            led: led.map(output),
            vibra: vibra.map(output),
            buzzer: buzzer.map(output),
            use_pwm: false,
            alert_message_buzzer: false,
            alert_bell_buzzer: false,
            buzzing: false,
            enabled: false,
            output_ms: 1_000,
            alert_message: false,
            alert_bell: false,
            alert_message_vibra: false,
            alert_bell_vibra: false,
            nag_timeout_secs: 0,
            active: false,
            next_toggle_ms: 0,
            active_until_ms: 0,
        };
        module.apply(config);
        module
    }

    /// Takes the module's switches from `config`; an alert that may no
    /// longer sound stops now.
    pub fn apply(&mut self, config: &ModuleConfig_::ExternalNotificationConfig) {
        self.enabled = config.enabled;
        self.output_ms = if config.output_ms == 0 {
            1_000
        } else {
            config.output_ms
        };
        self.alert_message = config.alert_message;
        self.alert_bell = config.alert_bell;
        self.alert_message_vibra = config.alert_message_vibra;
        self.alert_bell_vibra = config.alert_bell_vibra;
        self.alert_message_buzzer = config.alert_message_buzzer;
        self.alert_bell_buzzer = config.alert_bell_buzzer;
        self.use_pwm = config.use_pwm;
        self.nag_timeout_secs = u32::from(config.nag_timeout);
        if self.active && !self.enabled {
            self.stop();
        }
        if !self.vibra_configured() {
            if let Some(output) = self.vibra.as_mut().filter(|output| output.on) {
                output.set(false);
            }
        }
    }

    /// The vibration motor may run at all (C++ `setExternalState(1, ...)`
    /// only with a vibration alert configured).
    fn vibra_configured(&self) -> bool {
        self.alert_message_vibra || self.alert_bell_vibra
    }

    /// Starts the nag cycle with the outputs that should alert (C++
    /// `armNagCycle`, `setExternalState(0, true)`, `triggerVibraOutput`
    /// for a message or `setExternalState(1, true)` for a bell).
    fn trigger(&mut self, now_ms: u32, led: bool, vibra: bool, message_alert: bool) {
        self.trigger_all(now_ms, led, vibra, false, message_alert);
    }

    fn trigger_all(
        &mut self,
        now_ms: u32,
        led: bool,
        vibra: bool,
        buzzer: bool,
        message_alert: bool,
    ) {
        if buzzer && !self.buzzing && !notification_muted() {
            // C++ triggerBuzzerOutput: the pin, or the ringtone.
            self.buzzing = true;
            if self.use_pwm {
                if rtttl::buzzer_present() {
                    play_ringtone();
                }
            } else if let Some(output) = self.buzzer.as_mut() {
                output.set(true);
            }
        }
        if self.active || notification_muted() || !(led || vibra || buzzer) {
            return;
        }
        self.active = true;
        NAGGING.store(true, core::sync::atomic::Ordering::Relaxed);
        self.next_toggle_ms = now_ms.wrapping_add(self.output_ms);
        let duration = if self.nag_timeout_secs == 0 {
            self.output_ms
        } else {
            self.nag_timeout_secs.saturating_mul(1_000)
        };
        self.active_until_ms = now_ms.wrapping_add(duration);
        if let (true, Some(output)) = (led, self.led.as_mut()) {
            output.set(true);
        }
        if let (true, Some(output)) = (vibra, self.vibra.as_mut()) {
            output.on = true;
            if message_alert {
                output.output.alert();
            } else {
                output.output.set(true);
            }
        }
    }

    fn stop(&mut self) {
        for output in [self.led.as_mut(), self.vibra.as_mut(), self.buzzer.as_mut()]
            .into_iter()
            .flatten()
        {
            output.set(false);
        }
        if self.buzzing && self.use_pwm {
            // C++ rtttl::stop: an empty melody silences the buzzer.
            rtttl::play("");
        }
        self.buzzing = false;
        self.active = false;
        NAGGING.store(false, core::sync::atomic::Ordering::Relaxed);
    }
}

impl Module for ExternalNotification {
    fn id(&self) -> ModuleId {
        ModuleId::ExternalNotification
    }

    fn wants(&self, portnum: PortNum) -> bool {
        self.enabled && portnum == PortNum::TextMessageApp
    }

    fn on_data(&mut self, input: &Ingress<'_>, _sink: &mut dyn ModuleSink) -> ModuleResult {
        let payload = input.data.payload.as_slice();
        let bell = payload.contains(&0x07);
        // C++ handleReceived: each output has its own condition; a muted
        // sender or channel only rings for a bell.
        let message = !payload.is_empty() && !input.muted;
        let led = (self.alert_bell && bell) || (self.alert_message && message);
        let vibra = (self.alert_bell_vibra && bell) || (self.alert_message_vibra && message);
        let buzzer = can_buzz()
            && ((self.alert_bell_buzzer && bell) || (self.alert_message_buzzer && message))
            // DIRECT_MSG_ONLY: a DM to us or a bell.
            && (!direct_messages_only() || input.to_us || bell);
        if led || vibra || buzzer {
            self.trigger_all(input.now_ms, led, vibra, buzzer, true);
            ModuleResult::Handled
        } else {
            ModuleResult::Ignored
        }
    }

    fn tick(&mut self, now_ms: u32) {
        let changed = critical_section::with(|cs| NEW_CONFIG.borrow(cs).borrow_mut().take());
        if let Some(config) = changed {
            self.apply(&config);
        }
        if RING_BELL.swap(false, core::sync::atomic::Ordering::Relaxed) && self.enabled {
            // C++ triggerNexusBell.
            let led = self.alert_bell || self.alert_message;
            let vibra = self.alert_bell_vibra || self.alert_message_vibra;
            self.trigger(now_ms, led, vibra, false);
        }
        #[cfg(feature = "waypoint")]
        if RING_MESSAGE.swap(false, core::sync::atomic::Ordering::Relaxed) && self.enabled {
            // C++ startNotification; a waypoint is no DM, so the buzzer
            // stays quiet in DIRECT_MSG_ONLY.
            let buzzer = can_buzz() && self.alert_message_buzzer && !direct_messages_only();
            self.trigger_all(
                now_ms,
                self.alert_message,
                self.alert_message_vibra,
                buzzer,
                true,
            );
        }
        let stop = STOP_NOW.swap(false, core::sync::atomic::Ordering::Relaxed);
        if self.active && stop {
            self.stop();
            return;
        }
        if !self.active || !deadline_passed(now_ms, self.next_toggle_ms) {
            return;
        }
        let melody_playing = self.buzzing && self.use_pwm && rtttl::is_playing();
        if deadline_passed(now_ms, self.active_until_ms) {
            // C++: the window is over once the song in progress ends.
            if !melody_playing {
                self.stop();
            }
            return;
        }
        if self.buzzing && self.use_pwm && !melody_playing && rtttl::buzzer_present() {
            // Time left: the ringtone again.
            play_ringtone();
        }
        // C++ runOnce toggles outputs 0 and 1 every output_ms; the motor
        // only with a vibration alert configured; a plain buzzer pin too.
        let vibra = if self.vibra_configured() {
            self.vibra.as_mut()
        } else {
            None
        };
        let buzzer = if self.buzzing && !self.use_pwm {
            self.buzzer.as_mut()
        } else {
            None
        };
        for output in [self.led.as_mut(), vibra, buzzer].into_iter().flatten() {
            let on = !output.on;
            output.set(on);
        }
        self.next_toggle_ms = now_ms.wrapping_add(self.output_ms);
    }
}

fn deadline_passed(now_ms: u32, deadline_ms: u32) -> bool {
    now_ms.wrapping_sub(deadline_ms) < 0x8000_0000
}

/// A fixed-capacity module bus.
pub struct ModuleBus<const N: usize> {
    modules: [Option<&'static mut dyn Module>; N],
    len: usize,
}

impl<const N: usize> ModuleBus<N> {
    /// Creates an empty bus.
    pub const fn new() -> Self {
        Self {
            modules: [const { None }; N],
            len: 0,
        }
    }

    /// Registers a module.
    pub fn register(&mut self, module: &'static mut dyn Module) -> bool {
        if self.len >= N {
            return false;
        }
        self.modules[self.len] = Some(module);
        self.len += 1;
        true
    }

    /// Dispatches one ingress packet to every interested module.
    ///
    /// Returns true when at least one module handled the packet.
    pub fn dispatch(&mut self, input: &Ingress<'_>, sink: &mut dyn ModuleSink) -> bool {
        let mut handled = false;
        for module in self.modules[..self.len].iter_mut().flatten() {
            if module.wants(input.data.portnum) {
                handled |= module.on_data(input, sink) == ModuleResult::Handled;
            }
        }
        handled
    }

    /// Calls periodic housekeeping on every registered module.
    pub fn tick(&mut self, now_ms: u32) {
        for module in self.modules[..self.len].iter_mut().flatten() {
            module.tick(now_ms);
        }
    }

    /// Modules in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &dyn Module> {
        self.modules[..self.len]
            .iter()
            .flatten()
            .map(|module| &**module)
    }
}

impl<const N: usize> Default for ModuleBus<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Small sink used by tests.
pub struct VecSink {
    /// Last data sent.
    pub data: Option<(Data, u8)>,
    /// Last log line.
    pub log: String<80>,
}

impl VecSink {
    /// Creates an empty sink.
    pub const fn new() -> Self {
        Self {
            data: None,
            log: String::new(),
        }
    }
}

impl Default for VecSink {
    fn default() -> Self {
        Self::new()
    }
}

impl ModuleSink for VecSink {
    fn send_data(&mut self, data: Data, channel: u8) {
        self.data = Some((data, channel));
    }

    fn log(&mut self, text: &str) {
        self.log.clear();
        let _ = self.log.push_str(&text[..text.len().min(80)]);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_buzzer_follows_its_alerts_the_mode_and_mutes() {
        use oximesh_proto::meshtastic::Config_::DeviceConfig_::BuzzerMode;
        let mut config = ModuleConfig_::ExternalNotificationConfig::default();
        config
            .set_enabled(true)
            .set_alert_message_buzzer(true)
            .set_use_pwm(false)
            .set_output_ms(100)
            .set_nag_timeout(1);
        let log = std::rc::Rc::new(core::cell::RefCell::new(std::vec::Vec::new()));
        struct Pin(std::rc::Rc<core::cell::RefCell<std::vec::Vec<bool>>>);
        impl NotificationOutput for Pin {
            fn set(&mut self, on: bool) {
                self.0.borrow_mut().push(on);
            }
        }
        let pin: &'static mut dyn NotificationOutput =
            std::boxed::Box::leak(std::boxed::Box::new(Pin(log.clone())));
        let mut module = ExternalNotification::with_buzzer(None, None, Some(pin), &config);
        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        data.set_payload(heapless::Vec::from_slice(b"hola").unwrap());
        let input = |to_us, muted| Ingress {
            channel: 0,
            from: 1,
            to: 2,
            data: &data,
            rssi_dbm: -60,
            snr_q4: None,
            now_ms: 1_000,
            to_us,
            muted,
        };
        let mut sink = VecSink::new();

        configure_buzzer(BuzzerMode::AllEnabled, "");
        // A muted sender or channel: no buzz for a plain message.
        assert_eq!(
            module.on_data(&input(false, true), &mut sink),
            ModuleResult::Ignored
        );
        // Not muted: the pin goes on and toggles while it nags.
        assert_eq!(
            module.on_data(&input(false, false), &mut sink),
            ModuleResult::Handled
        );
        assert_eq!(log.borrow().as_slice(), &[true]);
        module.tick(1_100);
        assert_eq!(log.borrow().as_slice(), &[true, false]);
        module.tick(2_100);
        assert_eq!(
            log.borrow().last(),
            Some(&false),
            "off after the nag timeout"
        );

        // DIRECT_MSG_ONLY: a broadcast does not buzz, a DM does.
        configure_buzzer(BuzzerMode::DirectMsgOnly, "");
        log.borrow_mut().clear();
        assert_eq!(
            module.on_data(&input(false, false), &mut sink),
            ModuleResult::Ignored
        );
        assert_eq!(
            module.on_data(&input(true, false), &mut sink),
            ModuleResult::Handled
        );
        assert_eq!(log.borrow().as_slice(), &[true]);
        module.tick(3_000);

        // Buzzer off or system sounds only: never.
        configure_buzzer(BuzzerMode::SystemOnly, "");
        log.borrow_mut().clear();
        assert_eq!(
            module.on_data(&input(true, false), &mut sink),
            ModuleResult::Ignored
        );
        assert!(log.borrow().is_empty());
        configure_buzzer(BuzzerMode::AllEnabled, "");
    }
    use std::boxed::Box;

    use oximesh_proto::meshtastic::{Data, ModuleConfig_, PortNum};

    use super::{
        configure_buzzer, ExternalNotification, Ingress, Module, ModuleBus, ModuleId, ModuleResult,
        ModuleSink, NotificationOutput, VecSink,
    };

    struct FakeModule {
        id: ModuleId,
        port: PortNum,
        handled: bool,
    }

    impl Module for FakeModule {
        fn id(&self) -> ModuleId {
            self.id
        }

        fn wants(&self, portnum: PortNum) -> bool {
            portnum == self.port
        }

        fn on_data(&mut self, input: &Ingress<'_>, sink: &mut dyn ModuleSink) -> ModuleResult {
            if self.handled {
                sink.log("handled");
                ModuleResult::Handled
            } else {
                sink.send_data(input.data.clone(), input.channel);
                ModuleResult::Ignored
            }
        }
    }

    #[test]
    fn bus_dispatches_by_port() {
        let fake = Box::leak(Box::new(FakeModule {
            id: ModuleId::Text,
            port: PortNum::TextMessageApp,
            handled: true,
        }));
        let mut bus = ModuleBus::<2>::new();
        assert!(bus.register(fake));

        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        let input = Ingress {
            channel: 0,
            from: 1,
            to: 2,
            data: &data,
            rssi_dbm: -60,
            snr_q4: Some(20),
            now_ms: 1_000,
            to_us: false,
            muted: false,
        };
        let mut sink = VecSink::new();
        assert!(bus.dispatch(&input, &mut sink));
        assert_eq!(sink.log.as_str(), "handled");
        assert_eq!(bus.iter().count(), 1);
    }

    #[test]
    fn bus_ignores_unwanted_ports_and_full_registration() {
        struct Idle;
        impl Module for Idle {
            fn id(&self) -> ModuleId {
                ModuleId::Custom(1)
            }
            fn wants(&self, _portnum: PortNum) -> bool {
                false
            }
            fn on_data(
                &mut self,
                _input: &Ingress<'_>,
                _sink: &mut dyn ModuleSink,
            ) -> ModuleResult {
                ModuleResult::Ignored
            }
        }

        let first = Box::leak(Box::new(Idle));
        let second = Box::leak(Box::new(Idle));
        let mut bus = ModuleBus::<1>::new();
        assert!(bus.register(first));
        assert!(!bus.register(second));

        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        let input = Ingress {
            channel: 0,
            from: 1,
            to: 2,
            data: &data,
            rssi_dbm: 0,
            snr_q4: None,
            now_ms: 2_000,
            to_us: false,
            muted: false,
        };
        let mut sink = VecSink::new();
        assert!(!bus.dispatch(&input, &mut sink));
    }

    #[test]
    fn the_vibration_motor_has_its_own_switches_and_alert() {
        use std::cell::RefCell;
        use std::rc::Rc;
        struct Recorder(Rc<RefCell<std::vec::Vec<&'static str>>>);
        impl NotificationOutput for Recorder {
            fn set(&mut self, on: bool) {
                self.0.borrow_mut().push(if on { "on" } else { "off" });
            }
            fn alert(&mut self) {
                self.0.borrow_mut().push("alert");
            }
        }
        let led_log = Rc::new(RefCell::new(std::vec::Vec::new()));
        let vibra_log = Rc::new(RefCell::new(std::vec::Vec::new()));
        let mut config = ModuleConfig_::ExternalNotificationConfig::default();
        // The LED only for bells, the motor for every message.
        config
            .set_enabled(true)
            .set_alert_bell(true)
            .set_alert_message_vibra(true)
            .set_output_ms(100);
        let led: &'static mut dyn NotificationOutput =
            std::boxed::Box::leak(std::boxed::Box::new(Recorder(led_log.clone())));
        let vibra: &'static mut dyn NotificationOutput =
            std::boxed::Box::leak(std::boxed::Box::new(Recorder(vibra_log.clone())));
        let mut module = ExternalNotification::new(Some(led), Some(vibra), &config);

        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        let mut payload = heapless::Vec::<u8, 233>::new();
        payload.extend_from_slice(b"hola").unwrap();
        data.set_payload(payload);
        let input = Ingress {
            channel: 0,
            from: 1,
            to: 2,
            data: &data,
            rssi_dbm: -60,
            snr_q4: None,
            now_ms: 1_000,
            to_us: false,
            muted: false,
        };
        let mut sink = VecSink::new();
        assert_eq!(module.on_data(&input, &mut sink), ModuleResult::Handled);
        assert_eq!(vibra_log.borrow().as_slice(), &["alert"]);
        assert!(led_log.borrow().is_empty(), "no bell, so no LED");
        // output_ms later the cycle ends (no nag timeout): everything off.
        module.tick(1_100);
        assert_eq!(vibra_log.borrow().as_slice(), &["alert", "off"]);
        assert_eq!(led_log.borrow().as_slice(), &["off"]);
    }

    #[test]
    fn switches_follow_the_config_live_and_the_motor_only_its_own() {
        use std::cell::RefCell;
        use std::rc::Rc;
        struct Recorder(Rc<RefCell<std::vec::Vec<&'static str>>>);
        impl NotificationOutput for Recorder {
            fn set(&mut self, on: bool) {
                self.0.borrow_mut().push(if on { "on" } else { "off" });
            }
            fn alert(&mut self) {
                self.0.borrow_mut().push("alert");
            }
        }
        let led_log = Rc::new(RefCell::new(std::vec::Vec::new()));
        let vibra_log = Rc::new(RefCell::new(std::vec::Vec::new()));
        let mut config = ModuleConfig_::ExternalNotificationConfig::default();
        config
            .set_enabled(true)
            .set_alert_message(true)
            .set_alert_message_vibra(true)
            .set_output_ms(100)
            .set_nag_timeout(1);
        let led: &'static mut dyn NotificationOutput =
            std::boxed::Box::leak(std::boxed::Box::new(Recorder(led_log.clone())));
        let vibra: &'static mut dyn NotificationOutput =
            std::boxed::Box::leak(std::boxed::Box::new(Recorder(vibra_log.clone())));
        let mut module = ExternalNotification::new(Some(led), Some(vibra), &config);
        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        data.set_payload(heapless::Vec::from_slice(b"hola").unwrap());
        let input = |now_ms| Ingress {
            channel: 0,
            from: 1,
            to: 2,
            data: &data,
            rssi_dbm: -60,
            snr_q4: None,
            now_ms,
            to_us: false,
            muted: false,
        };
        let mut sink = VecSink::new();
        assert_eq!(
            module.on_data(&input(1_000), &mut sink),
            ModuleResult::Handled
        );
        assert_eq!(vibra_log.borrow().as_slice(), &["alert"]);

        // Vibration switched off in the app while it nags: the motor
        // stops at once and stays off; the LED keeps nagging.
        config.set_alert_message_vibra(false);
        module.apply(&config);
        assert_eq!(vibra_log.borrow().as_slice(), &["alert", "off"]);
        module.tick(1_100);
        module.tick(1_200);
        assert_eq!(
            vibra_log.borrow().as_slice(),
            &["alert", "off"],
            "no toggling"
        );
        assert!(led_log.borrow().len() >= 2, "the LED toggles");
        module.tick(2_100);
        vibra_log.borrow_mut().clear();
        assert_eq!(
            module.on_data(&input(3_000), &mut sink),
            ModuleResult::Handled
        );
        assert!(vibra_log.borrow().is_empty(), "a new message: no vibration");

        // The whole module off: nothing at all, and it stops at once.
        config.set_enabled(false);
        module.apply(&config);
        assert!(!module.wants(PortNum::TextMessageApp));
        led_log.borrow_mut().clear();
        module.tick(3_100);
        module.tick(3_200);
        assert!(vibra_log.borrow().iter().all(|&e| e == "off"), "never on");
        assert!(led_log.borrow().iter().all(|&e| e == "off"));
        assert!(!module.active, "the alert stopped");
    }

    #[test]
    fn external_notification_pulses_and_stops() {
        struct FakeOutput {
            on: std::rc::Rc<std::cell::Cell<bool>>,
        }
        impl NotificationOutput for FakeOutput {
            fn set(&mut self, on: bool) {
                self.on.set(on);
            }
        }

        let state = std::rc::Rc::new(std::cell::Cell::new(false));
        let mut config = ModuleConfig_::ExternalNotificationConfig::default();
        config
            .set_enabled(true)
            .set_alert_message(true)
            .set_output_ms(100);
        let led: &'static mut dyn NotificationOutput =
            std::boxed::Box::leak(std::boxed::Box::new(FakeOutput { on: state.clone() }));
        let mut module = ExternalNotification::new(Some(led), None, &config);

        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        let mut payload = heapless::Vec::<u8, 233>::new();
        payload.extend_from_slice(b"ping").unwrap();
        data.set_payload(payload);
        let input = Ingress {
            channel: 0,
            from: 1,
            to: 2,
            data: &data,
            rssi_dbm: -60,
            snr_q4: Some(20),
            now_ms: 1_000,
            to_us: false,
            muted: false,
        };
        let mut sink = VecSink::new();
        assert_eq!(module.on_data(&input, &mut sink), ModuleResult::Handled);
        assert!(state.get());
        module.tick(1_099);
        assert!(state.get());
        module.tick(1_100);
        assert!(!state.get());

        // Nexus BELL rings on the next tick and stops after output_ms.
        assert!(crate::notification_present());
        crate::ring_bell();
        module.tick(5_000);
        assert!(state.get());
        module.tick(5_100);
        assert!(!state.get());

        // The button: a press stops a nagging alert at once; muted, the
        // alert does not sound at all (C++ stopNow, setMute).
        crate::ring_bell();
        module.tick(6_000);
        assert!(state.get() && crate::notification_nagging());
        crate::stop_notification();
        module.tick(6_010);
        assert!(!state.get() && !crate::notification_nagging());
        crate::set_notification_muted(true);
        crate::ring_bell();
        module.tick(7_000);
        assert!(!state.get() && !crate::notification_nagging());
        crate::set_notification_muted(false);
        module.tick(7_010);
        assert!(!state.get());
    }
}
