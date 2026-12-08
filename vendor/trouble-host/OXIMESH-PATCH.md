# OxiMesh fork notes

This is `trouble-host` 0.7.0 with one local addition:

- `trouble_host::set_fixed_passkey(Option<u32>)` pins the legacy and LE Secure
  Connections pairing passkey instead of drawing a random 6-digit value. The
  value is stored in a process-global atomic because a board has one host stack.
- The peripheral and central passkey entry paths use the fixed value when set.

Everything else is upstream 0.7.0. Keep this patch small so it can be
re-applied when trouble-host is updated.
