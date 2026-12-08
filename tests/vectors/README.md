# Compatibility vectors

Most oracle vectors are small and sit inline in the unit tests that consume
them (for example the AES-CTR and PKC vectors in `oximesh-crypto`). This
directory is for vectors too large or too numerous to keep in the source.

What is here today:

- `prefs/lfs-v1-synthetic.bin`: a synthetic littlefs v1.7 image in the C++
  nRF52 InternalFS geometry (224 blocks of 128 bytes), written by
  `prefs/lfs-v1-make-image.c` against the littlefs v1.7 sources, with the
  expected file list in `prefs/lfs-v1-synthetic.expected`. It drives the
  read-only v1 reader and the nRF migration tests in `oximesh-store`.

Real dumps from C++ nodes hold private keys, so they never go into the
repository. They live in a private checkout next to this one
(`../oximesh-golden`); tests that use them read the path from an environment
variable (for example `OXIMESH_GOLDEN_PREFS` for
`oximesh-store/tests/golden_prefs.rs`) and skip when it is unset.

Vector files here are captured from the C++ oracle or from real hardware. They are
the evidence that a codec or storage change did not silently alter the wire or
on-flash format.

## Rules

- Prefer bytes produced by Nexus `v2.8.202` over hand-built examples.
- Record where the vector came from in a small sidecar file or in the test
  that consumes it.
- Redact node numbers, keys and personal messages unless the vector is
  synthetic. Do not commit a real node's private key.
- Keep vectors small. A file that needs a large binary blob belongs in a test
  fixture generator, not in the repository.

## Layout

```text
prefs/          /prefs/*.proto and vault files
phone/          StreamAPI FromRadio/ToRadio payloads
mesh/           packet headers, channel payloads, PKI payloads
meshcore/       MeshCore frames (post-v1)
rnode/          KISS/RNode frames (post-v1)
lorawan/        LoRaWAN MAC messages (post-v1)
```

`prefs/` exists; create the others when their first vector is captured.
