# ADR 0004: Readability and modularity are requirements

- Status: accepted
- Date: 2026-11-14

## Context

This rewrite will take a long time and will be revisited by people who were
not present for the original decisions. A compact but clever implementation
would be harder to trust than the C++ it replaces.

## Decision

- Prefer small crates with one responsibility.
- Prefer small modules and named types over generic managers and type aliases.
- Comments explain why a decision exists, what invariant it protects, or which
  C++ function a compatibility path mirrors.
- Control flow stays visible; macros are for logging, registers and generated
  protocol code only.
- Public items are documented.
- New abstractions need a second concrete user before they are introduced.

## Consequences

- Some duplication is accepted instead of a premature generic layer.
- Reviews can ask for a simpler shape even when the code works.
- Files and functions may be larger in count but each one is easier to reason
  about.
- The dependency direction in `docs/architecture/overview.md` is enforced in
  review.
