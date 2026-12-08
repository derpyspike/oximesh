# Compatibility oracle checkout

The C++ firmware is reference material, not part of this repository. Keep a
clean detached checkout next to the Rust workspace.

From `/home/j/forgejo/oximesh`:

```sh
git -C ../nexus-firmware worktree add --detach \
  ../nexus-firmware-v2.8.202 'v2.8.202^{commit}'
cargo xtask oracle
```

Expected output ends with:

```text
tag:    v2.8.202
commit: 8d66ce8c4f48aaf0943e8e112fa325adfc4ba776
oracle OK
```

The protobuf submodule is needed for code generation:

```sh
git -C ../nexus-firmware-v2.8.202 submodule update --init --depth 1 protobufs
nix shell nixpkgs#protobuf -c cargo xtask proto
```

## Behaviour captured from real nodes

Source code is not the only oracle. Two kinds of captures from C++ nodes back
the compatibility work:

- **Console replies.** `scripts/nexus-oracle.py capture` runs read-only
  `/nexus-local` commands over serial and saves each reply;
  `nexus-oracle.py compare CPP_DIR OXIMESH_DIR [--layout]` diffs a C++ capture
  against an OxiMesh one (`JT` counts as `OM`; `--layout` masks live values).
- **Flash dumps.** `/prefs`, `/nexus.bin` and nRF InternalFS images from C++
  nodes, used by the storage drop-in tests.

Both hold node names, numbers and private keys, so they live in a private
checkout next to this one (`../oximesh-golden`), never in this repository.

## Rules

- Do not edit files in the oracle checkout. It exists so tests can read
  `protobufs/`, `src/` and captured `/prefs` files.
- If the checkout is missing, recreate it from the tag rather than reusing a
  dirty working tree.
- Override the location with `OT_ORACLE=/path/to/checkout` when needed.
