// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `JW`: the node as a LoRaWAN end device. The node carries it out.

use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

// Never for a whole mesh: the keys belong to one device.
command!(
    JW,
    ["JW", "JENWAN", "LW"],
    Personas,
    "JW [ON|OFF|STATUS|HELP|...]",
    "LoRaWAN end device (JW HELP)",
    jw,
    Targeted
);

fn jw(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    context.jenwan(invocation.args, out);
    Ok(())
}
