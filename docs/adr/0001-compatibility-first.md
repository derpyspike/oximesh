# ADR 0001: Compatibility-first rewrite

- Status: accepted
- Date: 2026-11-14

## Context

Nexus is a fork of Meshtastic with additional protocols and operator features.
Users already run nodes, phones and peers that expect specific wire formats,
phone behaviour and on-flash state. A clean-slate redesign would break the
existing mesh and every configured device.

## Decision

The C++ firmware at `v2.8.202` (`8d66ce8c4`) is the executable specification.
We port behaviour, not source. Every compatibility-sensitive area has a
captured vector or an interop test against the oracle.

## Consequences

- Refactors are allowed, wire changes are not.
- Some C++ behaviour will look odd in Rust; it stays until we deliberately
  change the protocol and all peers can follow.
- Where C++ has a plain bug, we decide case by case whether to copy it and
  write the decision down next to the code and in the parity docs (for
  example BASETEXTS works in OxiMesh, while C++ checks the port of a still
  encrypted packet; and OxiMesh drains its whole MQTT queue on reconnect).
- The oracle checkout is part of the development environment.
- Tests are heavier than a normal greenfield project, because bytes matter.
