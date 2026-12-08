//! Protocol-neutral packet firewall policy.
//!
//! The firewall deliberately does not know how a frame is transported. It
//! matches a small metadata view supplied by the radio/persona layer: protocol,
//! direction, channel index, port number and endpoints. This keeps the same
//! rules usable for Meshtastic, MeshCore/JenCore, RNode and future personas.

#![forbid(unsafe_code)]
#![no_std]

/// Protocols the firewall can reason about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    /// Meshtastic packets.
    Meshtastic,
    /// MeshCore / JenCore frames.
    MeshCore,
    /// Reticulum RNode frames.
    RNode,
    /// JenWAN LoRaWAN frames.
    JenWan,
    /// A protocol the firewall does not classify yet.
    Unknown,
}

/// Traffic direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Frame received from the radio.
    Ingress,
    /// Frame about to be transmitted.
    Egress,
}

/// Firewall outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Forward and deliver the packet.
    Allow,
    /// Drop the packet silently.
    Drop,
}

/// Metadata available to the firewall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketMeta {
    /// Protocol that owns the frame.
    pub protocol: Protocol,
    /// Whether this is receive or transmit.
    pub direction: Direction,
    /// Channel index when one is known.
    pub channel: Option<u8>,
    /// Meshtastic port number or a protocol-specific port when known.
    pub portnum: Option<u32>,
    /// Sender node number when known.
    pub from: Option<u32>,
    /// Destination node number when known.
    pub to: Option<u32>,
    /// Raw frame length in bytes.
    pub len: usize,
}

/// One ordered firewall rule.
///
/// A field set to `None` matches any value. Rules are evaluated in insertion
/// order and the first match wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    /// Protocol to match.
    pub protocol: Option<Protocol>,
    /// Direction to match.
    pub direction: Option<Direction>,
    /// Channel index to match.
    pub channel: Option<u8>,
    /// Port number to match.
    pub portnum: Option<u32>,
    /// Sender to match.
    pub from: Option<u32>,
    /// Destination to match.
    pub to: Option<u32>,
    /// Action when the rule matches.
    pub action: Action,
}

impl Rule {
    /// A rule that matches everything.
    pub const fn any(action: Action) -> Self {
        Self {
            protocol: None,
            direction: None,
            channel: None,
            portnum: None,
            from: None,
            to: None,
            action,
        }
    }

    /// Restricts the rule to a protocol.
    pub const fn protocol(mut self, protocol: Protocol) -> Self {
        self.protocol = Some(protocol);
        self
    }

    /// Restricts the rule to a traffic direction.
    pub const fn direction(mut self, direction: Direction) -> Self {
        self.direction = Some(direction);
        self
    }

    /// Restricts the rule to a channel index.
    pub const fn channel(mut self, channel: u8) -> Self {
        self.channel = Some(channel);
        self
    }

    /// Restricts the rule to a port number.
    pub const fn portnum(mut self, portnum: u32) -> Self {
        self.portnum = Some(portnum);
        self
    }

    /// Restricts the rule to a sender.
    pub const fn from(mut self, from: u32) -> Self {
        self.from = Some(from);
        self
    }

    /// Restricts the rule to a destination.
    pub const fn to(mut self, to: u32) -> Self {
        self.to = Some(to);
        self
    }

    /// True when this rule applies to the packet.
    pub fn matches(&self, meta: &PacketMeta) -> bool {
        self.protocol.is_none_or(|value| value == meta.protocol)
            && self.direction.is_none_or(|value| value == meta.direction)
            && self.channel.is_none_or(|value| Some(value) == meta.channel)
            && self.portnum.is_none_or(|value| Some(value) == meta.portnum)
            && self.from.is_none_or(|value| Some(value) == meta.from)
            && self.to.is_none_or(|value| Some(value) == meta.to)
    }
}

/// A firewall verdict including the rule that matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    /// Action to take.
    pub action: Action,
    /// Index of the first matching rule, or `None` for the default action.
    pub rule: Option<usize>,
}

/// An ordered, fixed-capacity firewall.
#[derive(Clone, Debug)]
pub struct Firewall<const N: usize> {
    rules: [Option<Rule>; N],
    default_action: Action,
}

impl<const N: usize> Firewall<N> {
    /// Creates an empty firewall.
    pub const fn new(default_action: Action) -> Self {
        Self {
            rules: [None; N],
            default_action,
        }
    }

    /// Adds a rule. Returns false when the table is full.
    pub fn push(&mut self, rule: Rule) -> bool {
        if let Some(slot) = self.rules.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(rule);
            return true;
        }
        false
    }

    /// Removes every rule.
    pub fn clear(&mut self) {
        self.rules = [None; N];
    }

    /// Changes the default action.
    pub fn set_default(&mut self, action: Action) {
        self.default_action = action;
    }

    /// Current default action.
    pub fn default_action(&self) -> Action {
        self.default_action
    }

    /// Maximum number of rules.
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Number of configured rules.
    pub fn len(&self) -> usize {
        self.rules.iter().flatten().count()
    }

    /// True when no rules are configured.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the configured rule at `index`.
    pub fn rule(&self, index: usize) -> Option<&Rule> {
        self.rules.get(index).and_then(Option::as_ref)
    }

    /// Evaluates a packet.
    pub fn evaluate(&self, meta: &PacketMeta) -> Decision {
        for (index, rule) in self.rules.iter().enumerate() {
            let Some(rule) = rule else { continue };
            if rule.matches(meta) {
                return Decision {
                    action: rule.action,
                    rule: Some(index),
                };
            }
        }
        Decision {
            action: self.default_action,
            rule: None,
        }
    }
}

impl<const N: usize> Default for Firewall<N> {
    fn default() -> Self {
        Self::new(Action::Allow)
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Direction, Firewall, PacketMeta, Protocol, Rule};

    fn meta(protocol: Protocol, direction: Direction) -> PacketMeta {
        PacketMeta {
            protocol,
            direction,
            channel: Some(0),
            portnum: Some(1),
            from: Some(0x1111),
            to: Some(0x2222),
            len: 40,
        }
    }

    #[test]
    fn default_action_allows_by_default() {
        let firewall = Firewall::<4>::default();
        assert_eq!(
            firewall.evaluate(&meta(Protocol::Meshtastic, Direction::Ingress)),
            super::Decision {
                action: Action::Allow,
                rule: None
            }
        );
    }

    #[test]
    fn first_matching_rule_wins() {
        let mut firewall = Firewall::<4>::new(Action::Drop);
        firewall.push(Rule::any(Action::Allow).protocol(Protocol::MeshCore));
        firewall.push(Rule::any(Action::Drop));

        assert_eq!(
            firewall
                .evaluate(&meta(Protocol::MeshCore, Direction::Ingress))
                .action,
            Action::Allow
        );
        assert_eq!(
            firewall
                .evaluate(&meta(Protocol::Meshtastic, Direction::Ingress))
                .action,
            Action::Drop
        );
    }

    #[test]
    fn rules_can_match_direction_channel_port_and_endpoints() {
        let rule = Rule::any(Action::Drop)
            .direction(Direction::Ingress)
            .channel(2)
            .portnum(7)
            .from(0x1111)
            .to(0x2222);
        let firewall = {
            let mut firewall = Firewall::<1>::default();
            assert!(firewall.push(rule));
            firewall
        };

        let mut packet = meta(Protocol::Meshtastic, Direction::Ingress);
        packet.channel = Some(2);
        packet.portnum = Some(7);
        assert_eq!(firewall.evaluate(&packet).action, Action::Drop);

        packet.channel = Some(3);
        assert_eq!(firewall.evaluate(&packet).action, Action::Allow);
    }

    #[test]
    fn full_table_reports_failure_and_clear_resets() {
        let mut firewall = Firewall::<1>::new(Action::Drop);
        assert!(firewall.push(Rule::any(Action::Allow)));
        assert!(!firewall.push(Rule::any(Action::Drop)));
        assert_eq!(firewall.len(), 1);
        firewall.clear();
        assert!(firewall.is_empty());
    }
}
