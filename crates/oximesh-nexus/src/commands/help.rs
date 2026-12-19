//! `HELP` and `HELP <topic>`.
//!
//! Help is generated from the same [`CommandSpec`] table that dispatches the
//! commands, so a new command cannot silently ship without documentation.
// A command left out of the image leaves its helpers unused.
#![cfg_attr(feature = "no-cmd-help", allow(dead_code, unused_imports))]

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::commands::COMMANDS;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `HELP` / `?`.
#[cfg(not(feature = "no-cmd-help"))]
pub const HELP: CommandSpec = CommandSpec {
    names: &["HELP", "?"],
    usage: "HELP [topic]",
    summary: help_text!("List commands or show help for one command"),
    category: Category::Help,
    scope: Scope::Any,
    run: help,
};

fn help(
    invocation: &Invocation<'_>,
    _context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let topic = invocation.args.trim();
    if topic.is_empty() {
        // C++ layout: a paging notice, then `Global Help` with one
        // `CATEGORY: A, B` line per category. The lists come from our own
        // table, so HELP never names a command OxiMesh does not have.
        out.line("OM: Paging help categories...")?;
        out.start_report("Global Help");
        for category in Category::ALL {
            let mut names = COMMANDS
                .iter()
                .filter(|spec| spec.category == *category)
                .map(CommandSpec::name);
            let Some(first) = names.next() else {
                continue;
            };
            write!(out.report(), "{}: {first}", category.label())?;
            for name in names {
                write!(out.report(), ", {name}")?;
            }
            writeln!(out.report())?;
        }
        write!(out.report(), "Try: HELP <topic> (e.g. HELP LORA)")?;
        return Ok(());
    }

    let Some(spec) = COMMANDS.iter().find(|spec| spec.matches(topic)) else {
        writeln!(out, "OM: no help for '{topic}'")?;
        return Ok(());
    };

    writeln!(out, "OM: Paging {} help...", spec.name())?;
    let mut title = heapless::String::<32>::new();
    write!(title, "Help {}", spec.name())?;
    out.start_report(&title);
    let report = out.report();
    writeln!(report, "Usage: {}", spec.usage)?;
    writeln!(report, "What: {}", spec.summary)?;
    write!(report, "Where: {}", spec.scope.label())?;
    if spec.names.len() > 1 {
        write!(report, "\nAlso: {}", spec.names[1])?;
        for name in &spec.names[2..] {
            write!(report, ", {name}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::HELP;
    use crate::command::{Category, CommandTable};
    use crate::commands::COMMANDS;
    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Response;

    #[test]
    fn bare_help_lists_every_command() {
        let invocation = parse("/nexus HELP").unwrap();
        let mut context = TestContext::default();
        let mut response = Response::new();
        let table = CommandTable::new(COMMANDS);

        table
            .dispatch(
                &invocation,
                crate::command::Origin::Local,
                &mut context,
                &mut response,
            )
            .unwrap();

        assert_eq!(response.reply(), "OM: Paging help categories...\n");
        let report = response.report_text();
        assert!(report.starts_with("OM Global Help:\n"));
        for spec in COMMANDS {
            let listed = spec.category != Category::Unlisted;
            assert_eq!(report.contains(spec.name()), listed, "{}", spec.name());
        }
    }

    #[test]
    fn topic_help_shows_usage_and_aliases() {
        let invocation = parse("/nexus HELP FW").unwrap();
        let mut context = TestContext::default();
        let mut response = Response::new();

        (HELP.run)(&invocation, &mut context, &mut response).unwrap();

        assert_eq!(response.reply(), "OM: Paging FIREWALL help...\n");
        let report = response.report_text();
        assert!(report.starts_with("OM Help FIREWALL:\n"));
        assert!(report.contains("Usage: FIREWALL"));
        assert!(report.contains("Also: FW"));
    }
}
