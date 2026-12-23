# nRF52: broken code from the machine outliner (2026-12-23)

**Never build with `-machine-outliner-reruns`.** With it, LLVM made code that
returns to a wrong address. It put a T1000-E in a boot loop. All nRF52 images
of one day were affected; ESP32 images never had the option.

## What happened

- Commit `2bce287` (2026-12-22) added
  `-Cllvm-args=-machine-outliner-reruns=4` to the nRF52 release flags in
  `xtask/src/build.rs`, to save 0.7 KB. Compiler: rustc 1.95.0, LLVM 22.1.2.
- The host tests, clippy, the flash check and the stack check all passed. None
  of them runs the nRF52 machine code.
- The first nRF52 board that ran such an image, a T1000-E, reset about once a
  second. Reset reason `LOCKUP`, no crash record.
- Fixed in `8e87236`: the option is gone. Broken: nRF52 images built from
  `2bce287` up to `b2f0b5b`. They were never released.

## The cause

The outliner moves repeated instructions into shared `OUTLINED_FUNCTION_n`
functions. A sequence that ends in a tail call can be moved without saving LR,
because nothing in it changes LR. The reruns then outline *inside* those
functions: they replace the first instructions with a `bl`, which overwrites
LR, and still do not save it. From the T1000-E image:

```text
<OUTLINED_FUNCTION_13>:
  bl    <OUTLINED_FUNCTION_2_38>     ; overwrites LR
  b.w   <PbEncoder::encode_int32>    ; tail call: returns to the wrong LR
```

`encode_int32` then returned into the middle of another function, with the
wrong registers, and that read from an address that does not exist. This is on
the path that encodes protobuf messages, so it hit:

- the node's own NodeInfo, at boot with the radio on;
- the answer to a phone's config request, also in safe mode (radio skipped).

The images had 3 to 18 such functions each. Which messages crash depends on
the image.

## The check

`cargo xtask stack --board <b>` (`lost_returns` in `scripts/stack-depth.py`)
fails with `broken code, N outlined function(s) lose the return address` when
an outlined function makes a call and then leaves with a tail call or `bx lr`
without having restored LR. Run it on every nRF52 image that goes to a node.
It only knows this one kind of broken code.

So also: a new compiler or linker option for size runs on a real nRF52 board
before it goes to `main`.

## How it was found

The usual suspects were ruled out one by one: the stack (about 11 KB of
75 KB in use at the crash), the stored C++ settings (they mount and load),
the battery, and memory overwritten by DMA (a pattern on the stack stayed
intact). What worked:

1. **Back up first.** An `fs-dump` image, then `scripts/nrf-fsdump.py`.
2. **Steps that survive the reset.** A `boot-delay` build that writes the last
   trace steps to `.uninit` RAM and prints them at the next boot. Move the
   steps closer together until one line is left.
3. **Back to the bootloader over USB.** The test build calls
   `state::platform_dfu()` when the host opens the port at 1200 baud, so no
   button is needed between images.
4. **Run the machine code on the PC.** Load the ELF's segments into the
   Unicorn emulator (Python `unicorn` and `pyelftools`, CPU model Cortex-M4),
   set the registers and the stack as at the crash, start at that function and
   print the last functions passed. It crashed in the same place as the
   board, and the trail led to `OUTLINED_FUNCTION_13`.

Two traps on the way:

- A test script that asks for the config after every reconnect crashes the
  node each time, which looks like a faster boot loop.
- The last step printed ("sign") was not the culprit, only the last marker
  before it. The message is encoded once before it is signed, to see whether
  it still fits.

## Why there was no crash record

The runaway code wrote to memory of the SoftDevice. The SoftDevice's memory
watch saw it and called our fault handler, from inside a HardFault. That
handler was a `panic!`, and since `a9c6c26` (2026-11-29) a panic is a trap:
a trap inside a HardFault is a `LOCKUP`, before anything is recorded. Now the
handler (`oximesh_softdevice_fault`) writes the record and resets, without a
panic. The next boot says `S140 memory pc=...`.
