// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `EXT`/`XFLASH`: the external QSPI flash (C++ `nexus::extstorage`, nRF52
//! builds with external flash). The board's flash task runs the job and
//! answers; boards without one answer as C++ builds without it.

use core::fmt::Write as _;

use heapless::String;

use crate::args::skip_token;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{Deferred, Response};

command!(
    EXT,
    ["EXT", "XFLASH"],
    Storage,
    "EXT [STATUS|FORMAT ota|ext|secondary|all|TEST ext|secondary]",
    "External flash status, format and self-test",
    ext
);

/// What the external-flash task is asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtJob {
    /// `EXT` / `EXT STATUS`.
    Status,
    /// `EXT FORMAT [which]`.
    Format(String<16>),
    /// `EXT TEST [which]`.
    Test(String<16>),
}

fn word(text: &str) -> String<16> {
    let end = text.find(' ').unwrap_or(text.len()).min(16);
    String::try_from(&text[..crate::response::floor_char_boundary(text, end)]).unwrap_or_default()
}

fn starts_word(text: &str, word: &str) -> bool {
    text.get(..word.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(word))
        && text.as_bytes().get(word.len()).is_none_or(|&b| b == b' ')
}

fn ext(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !context.ext_storage_present() {
        write!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Err(CommandError::UnknownCommand);
    }
    let sub = invocation.args.trim_start_matches(' ');
    let job = if sub.is_empty() || sub.eq_ignore_ascii_case("STATUS") {
        ExtJob::Status
    } else if starts_word(sub, "FORMAT") {
        ExtJob::Format(word(skip_token(sub)))
    } else if starts_word(sub, "TEST") {
        ExtJob::Test(word(skip_token(sub)))
    } else {
        write!(
            out,
            "OM EXT: EXT [STATUS|FORMAT ota|ext|secondary|all|TEST ext|secondary]"
        )?;
        return Ok(());
    };
    out.defer(Deferred::Ext(job));
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::command::{CommandTable, Origin};
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, line: &str) -> Response {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        response
    }

    #[test]
    fn jobs_or_unknown() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local EXT").reply(),
            "OM: Unknown command 'EXT'"
        );
        context.ext_storage = true;
        assert_eq!(
            run(&mut context, "/nexus-local XFLASH").deferred(),
            Some(&Deferred::Ext(ExtJob::Status))
        );
        assert_eq!(
            run(&mut context, "/nexus-local EXT FORMAT secondary").deferred(),
            Some(&Deferred::Ext(ExtJob::Format(
                String::try_from("secondary").unwrap()
            )))
        );
        assert_eq!(
            run(&mut context, "/nexus-local EXT TEST").deferred(),
            Some(&Deferred::Ext(ExtJob::Test(String::new())))
        );
        assert_eq!(
            run(&mut context, "/nexus-local EXT FORMATX").reply(),
            "OM EXT: EXT [STATUS|FORMAT ota|ext|secondary|all|TEST ext|secondary]"
        );
    }
}
