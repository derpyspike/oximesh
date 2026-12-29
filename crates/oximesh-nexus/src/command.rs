// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Command metadata and the flat command table.
//!
//! A command is data: names, usage, summary, category, scope and a small `run`
//! function. Dispatch is a lookup, not a growing `if/else` chain.

use core::fmt::Write as _;

use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// Command grouping used by `HELP`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// Help and build information.
    Help,
    /// System health, identity and memory.
    System,
    /// Radio, modulation and TIER.
    Radio,
    /// Channels and configuration.
    Channels,
    /// Node database and targeting.
    Nodes,
    /// Firewall and packet filtering.
    Firewall,
    /// Security and feature bits.
    Security,
    /// Routing, hop masks and rate limits.
    Routing,
    /// Telemetry and sensors.
    Telemetry,
    /// Text, DMs and messaging.
    Text,
    /// Vault and filesystem.
    Storage,
    /// Packet and traffic statistics.
    Stats,
    /// Scans and signal observation.
    Sigint,
    /// JenCore, RNode and other personas.
    Personas,
    /// Macros, groups and cron.
    Automation,
    /// Left out of the help index; `HELP <name>` still answers.
    Unlisted,
}

impl Category {
    /// Display order used by the help index.
    pub const ALL: &'static [Category] = &[
        Self::System,
        Self::Help,
        Self::Radio,
        Self::Channels,
        Self::Nodes,
        Self::Firewall,
        Self::Security,
        Self::Routing,
        Self::Telemetry,
        Self::Text,
        Self::Storage,
        Self::Stats,
        Self::Sigint,
        Self::Personas,
        Self::Automation,
    ];

    /// Human-readable label used by help output.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Help => "HELP",
            Self::System => "SYSTEM",
            Self::Radio => "RADIO",
            Self::Channels => "CHANNELS",
            Self::Nodes => "NODES",
            Self::Firewall => "FIREWALL",
            Self::Security => "SECURITY",
            Self::Routing => "ROUTING",
            Self::Telemetry => "TELEMETRY",
            Self::Text => "TEXT",
            Self::Storage => "STORAGE",
            Self::Stats => "STATS",
            Self::Sigint => "SIGINT",
            Self::Personas => "PERSONAS",
            Self::Automation => "AUTOMATION",
            Self::Unlisted => "UNLISTED",
        }
    }
}

/// Which interface may run a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Phone/local interface only.
    Local,
    /// Nexus-channel mesh traffic only.
    Mesh,
    /// Both local and mesh.
    Any,
    /// Local, or from the mesh only when addressed to this node
    /// (`-device`/`-node`/`-mac`/`-group` or a DM): never a plain `/nexus`
    /// broadcast that every hearing node would run (REBOOT, SDS, FSFORMAT).
    Targeted,
}

impl Scope {
    /// True when this scope allows the origin.
    pub const fn allows(self, origin: Origin) -> bool {
        matches!(
            (self, origin),
            (Self::Any | Self::Targeted, _)
                | (Self::Local, Origin::Local)
                | (Self::Mesh, Origin::Mesh)
        )
    }

    /// [`Self::allows`], plus the broadcast rule of [`Self::Targeted`]:
    /// `targeted` is true when the request names this node or is a DM.
    pub const fn permits(self, origin: Origin, targeted: bool) -> bool {
        self.allows(origin)
            && (!matches!(self, Self::Targeted) || matches!(origin, Origin::Local) || targeted)
    }

    /// Human-readable label used by help output.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Mesh => "mesh",
            Self::Any => "local or mesh",
            Self::Targeted => "local or targeted",
        }
    }
}

/// Where a command came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Phone app, USB console or another local interface.
    Local,
    /// A Nexus-channel packet received from the radio.
    Mesh,
}

/// A command handler.
pub type RunCommand =
    fn(&Invocation<'_>, &mut dyn NexusContext, &mut Response) -> Result<(), CommandError>;

/// A text only `HELP` prints; takes no room in an image without it.
#[cfg(not(feature = "no-cmd-help"))]
pub type HelpText = &'static str;
/// A text only `HELP` prints: nothing, as this image has no `HELP`.
#[cfg(feature = "no-cmd-help")]
pub type HelpText = ();

/// One registered command.
#[derive(Clone, Copy)]
pub struct CommandSpec {
    /// Primary name first, then aliases.
    pub names: &'static [&'static str],
    /// Usage string shown by help.
    pub usage: HelpText,
    /// One-line summary shown by help.
    pub summary: HelpText,
    /// Help category.
    pub category: Category,
    /// Interface scope.
    pub scope: Scope,
    /// Command implementation.
    pub run: RunCommand,
}

impl CommandSpec {
    /// Runs the command; it always leaves an answer.
    pub fn answer(
        &self,
        invocation: &Invocation<'_>,
        context: &mut dyn NexusContext,
        response: &mut Response,
    ) -> Result<(), CommandError> {
        let result = (self.run)(invocation, context, response);
        #[cfg(not(feature = "no-cmd-help"))]
        if result == Err(CommandError::Usage) && response.is_empty() {
            core::write!(response, "OM: Usage: {}", self.usage)
                .map_err(|_| CommandError::Capacity)?;
        }
        // Every command answers (Jenny's rule): one that wrote nothing and
        // left no job behind says so, error or not, unless it stays silent
        // on purpose.
        if response.is_empty()
            && response.deferred().is_none()
            && !response.answered_elsewhere()
            && !response.is_silent()
        {
            let _ = match result {
                Err(error) => core::write!(response, "OM {}: {}", self.name(), error.text()),
                Ok(()) => core::write!(response, "OM {}: done", self.name()),
            };
        }
        result
    }
}

impl CommandSpec {
    /// True when `name` is the primary name or an alias.
    pub fn matches(&self, name: &str) -> bool {
        self.names
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(name))
    }

    /// True when a `*`-suffixed name is a prefix of `name` (C++ commands
    /// matched with `strncasecmp`, such as `SN` followed by flag letters).
    pub fn matches_prefix(&self, name: &str) -> bool {
        self.names.iter().any(|candidate| {
            candidate.strip_suffix('*').is_some_and(|prefix| {
                name.get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            })
        })
    }

    /// Primary command name.
    pub fn name(&self) -> &'static str {
        self.names.first().copied().unwrap_or("?")
    }
}

/// A flat command registry.
#[derive(Clone, Copy)]
pub struct CommandTable {
    commands: &'static [CommandSpec],
}

impl CommandTable {
    /// Creates a table over a static command list.
    pub const fn new(commands: &'static [CommandSpec]) -> Self {
        Self { commands }
    }

    /// All registered commands.
    pub const fn commands(&self) -> &'static [CommandSpec] {
        self.commands
    }

    /// Finds a command by name or alias.
    pub fn find(&self, name: &str) -> Option<&'static CommandSpec> {
        self.commands
            .iter()
            .find(|spec| spec.matches(name))
            .or_else(|| self.commands.iter().find(|spec| spec.matches_prefix(name)))
    }

    /// Why `line` (a command and its arguments, no root) may not be stored
    /// now to run later as a local job (CRON, VOLT, a macro), or `None`
    /// when it may: a job runs as `Local`, so it is checked against its
    /// creator's origin and target when it is created (review NX-02).
    ///
    /// It looks through what runs inside: every step of a `;` sequence, the
    /// command after `R CH|DM <target>`, and the text of a macro `MR` runs.
    /// A command it does not know is refused, and a job made from the mesh
    /// may not make jobs itself (review C-02).
    pub fn refuse_stored(
        &self,
        line: &str,
        creator: &Invocation<'_>,
        context: &mut dyn NexusContext,
    ) -> Option<&'static str> {
        // The phone or USB may run anything now, so later too (as C++).
        if matches!(creator.origin, Origin::Local) {
            return None;
        }
        self.refuse_stored_at(line, creator, context, 0)
    }

    fn refuse_stored_at(
        &self,
        line: &str,
        creator: &Invocation<'_>,
        context: &mut dyn NexusContext,
        depth: u8,
    ) -> Option<&'static str> {
        if depth > crate::commands::automation::MAX_DEPTH {
            return Some("commands nested too deep");
        }
        for step in line.split(';') {
            let mut words = step.split_whitespace();
            let Some(name) = words.next() else {
                continue;
            };
            let Some(spec) = self.find(name) else {
                return Some("unknown command");
            };
            if !spec.scope.allows(creator.origin) {
                return Some("that command is local only");
            }
            if !spec
                .scope
                .permits(creator.origin, is_targeted(creator, context))
            {
                return Some(
                    "that command needs a targeted request (-device, -node, -mac, -group or a DM)",
                );
            }
            let first = words.next().unwrap_or("");
            let inner = match spec.name() {
                // R CH|CHAN <channel> <command>, R DM <node> <command>.
                "REDIRECT" => {
                    let _target = words.next();
                    match words.next() {
                        Some(next) => Some(Inner::Line(&step[offset_of(step, next)..])),
                        None => return Some("R needs CH or DM, a target and a command"),
                    }
                }
                "MACRO" if name.eq_ignore_ascii_case("MR") => Some(Inner::Macro(first)),
                "MACRO" if first.eq_ignore_ascii_case("RUN") => {
                    Some(Inner::Macro(words.next().unwrap_or("")))
                }
                "MACRO" | "CRON" | "VOLTAGE" => {
                    return Some("a job made from the mesh cannot make jobs")
                }
                _ => None,
            };
            let refused = match inner {
                Some(Inner::Line(text)) => self.refuse_stored_at(text, creator, context, depth + 1),
                Some(Inner::Macro(macro_name)) => {
                    match crate::commands::automation::macro_text(context, macro_name) {
                        Some(text) => self.refuse_stored_at(&text, creator, context, depth + 1),
                        None => Some("no such macro"),
                    }
                }
                None => None,
            };
            if refused.is_some() {
                return refused;
            }
        }
        None
    }

    /// Runs one invocation.
    pub fn dispatch(
        &self,
        invocation: &Invocation<'_>,
        origin: Origin,
        context: &mut dyn NexusContext,
        response: &mut Response,
    ) -> Result<(), CommandError> {
        if invocation.command.is_empty() {
            return response.line("OM: Ready. Send HELP for command list.");
        }
        let Some(spec) = self.find(invocation.command) else {
            core::write!(response, "OM: Unknown command '{}'", invocation.line)
                .map_err(|_| CommandError::Capacity)?;
            return Err(CommandError::UnknownCommand);
        };

        if !spec.scope.allows(origin) {
            response.line("OM: command is not available from this interface")?;
            return Err(CommandError::Unsupported);
        }
        if !spec.scope.permits(origin, is_targeted(invocation, context)) {
            core::write!(
                response,
                "OM {}: send it to one node (-device, -node, -mac, -group or a DM), not as a broadcast",
                spec.name()
            )
            .map_err(|_| CommandError::Capacity)?;
            return Err(CommandError::Unsupported);
        }

        let mut invocation = *invocation;
        invocation.origin = origin;
        spec.answer(&invocation, context, response)
    }
}

/// What a stored command runs inside it.
enum Inner<'a> {
    Line(&'a str),
    Macro(&'a str),
}

/// Where `word` (a slice of `line`) starts in `line`.
fn offset_of(line: &str, word: &str) -> usize {
    word.as_ptr() as usize - line.as_ptr() as usize
}

/// The request names this node (any target suffix) or came as a DM to it.
/// A broadcast `R DM <node> ...` stays a broadcast (review C-02).
fn is_targeted(invocation: &Invocation<'_>, context: &dyn NexusContext) -> bool {
    !matches!(invocation.target, crate::invocation::Target::Broadcast) || context.request_dm()
}

#[cfg(test)]
mod tests {
    use super::{CommandSpec, CommandTable, Origin, Scope};
    use crate::commands::COMMANDS;

    #[test]
    fn a_command_that_writes_nothing_still_answers() {
        use crate::command::CommandSpec;
        use crate::context::TestContext;
        use crate::error::CommandError;
        use crate::invocation::parse;
        use crate::response::Response;
        fn silent_error(
            _: &crate::invocation::Invocation<'_>,
            _: &mut dyn crate::context::NexusContext,
            _: &mut Response,
        ) -> Result<(), CommandError> {
            Err(CommandError::InvalidArgument)
        }
        fn silent_ok(
            _: &crate::invocation::Invocation<'_>,
            _: &mut dyn crate::context::NexusContext,
            _: &mut Response,
        ) -> Result<(), CommandError> {
            Ok(())
        }
        const SPECS: &[CommandSpec] = &[
            CommandSpec {
                names: &["QUIETERR"],
                usage: "QUIETERR",
                summary: "",
                category: crate::command::Category::System,
                scope: Scope::Any,
                run: silent_error,
            },
            CommandSpec {
                names: &["QUIETOK"],
                usage: "QUIETOK",
                summary: "",
                category: crate::command::Category::System,
                scope: Scope::Any,
                run: silent_ok,
            },
        ];
        let table = CommandTable::new(SPECS);
        let mut context = TestContext::default();
        for (line, expected) in [
            ("/nexus-local QUIETERR", "OM QUIETERR: invalid argument"),
            ("/nexus-local QUIETOK", "OM QUIETOK: done"),
        ] {
            let mut response = Response::new();
            let _ = table.dispatch(
                &parse(line).unwrap(),
                Origin::Local,
                &mut context,
                &mut response,
            );
            assert_eq!(response.reply(), expected);
        }
    }

    #[test]
    fn lookup_uses_names_and_aliases() {
        let table = CommandTable::new(COMMANDS);
        assert_eq!(table.find("help").unwrap().name(), "HELP");
        assert_eq!(table.find("FW").unwrap().name(), "FIREWALL");
        assert!(table.find("not-a-command").is_none());
    }

    #[test]
    fn scope_filters_origins() {
        assert!(Scope::Any.allows(Origin::Local));
        assert!(Scope::Any.allows(Origin::Mesh));
        assert!(Scope::Local.allows(Origin::Local));
        assert!(!Scope::Local.allows(Origin::Mesh));
        assert!(Scope::Mesh.allows(Origin::Mesh));
        assert!(!Scope::Mesh.allows(Origin::Local));
    }

    #[test]
    fn specs_are_copyable_and_have_names() {
        fn assert_copy<T: Copy>() {}
        assert_copy::<CommandSpec>();
        assert!(COMMANDS.iter().all(|spec| !spec.names.is_empty()));
    }
}
