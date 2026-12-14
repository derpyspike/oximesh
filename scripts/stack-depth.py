#!/usr/bin/env python3
"""Static worst-case stack depth of an ESP32-S3 (Xtensa) or nRF52840
(Cortex-M, Thumb-2) firmware ELF.

Every task runs on the one main stack, so the deepest call chain any task
can reach, plus the boot frames below it, must fit in the stack.

Xtensa: the call graph comes from direct `callN` targets and the
`l32r aN, <literal>` + `callxN aN` pairs (most calls on Xtensa), whose
target address is read from the literal. Each function's frame is its
`entry a1, N` size (windowed ABI: the caller's register window is spilled
into the callee's frame, so frames add up along a chain). The stack is
`.stack`. Disassemble with the esp toolchain's objdump.

Cortex-M: a function's frame is what its `push`/`vpush` and `sub sp`
reserve; edges are `bl` and branches to another function's start (tail
calls, counted as calls: a little high). The stack runs from `_stack_end`
(after the statics) to `_stack_start` (cortex-m-rt), less the MPU guard at
its low end. The deepest interrupt handler (HardFault aside) is added on
top: handlers run on the same stack.
Disassemble with llvm-objdump (`nix shell nixpkgs#llvm`).

It is a lower bound: calls through trait objects and function pointers
stored elsewhere are not followed, except the ones listed in INDIRECT (and on ESP interrupt frames are not
counted). Recursion: each call cycle counts as one step costing all of its
frames once (high for a cycle that never runs whole, but the same answer
every run; cutting cycles where the search met them made the result depend
on Python's set order, 2026-12-08). Known boot-only edges are left out (see
BOOT_ONLY).

Usage: stack-depth.py --objdump X --nm Y firmware.elf [--min-margin BYTES]
Exit status 1 when the worst task leaves less than --min-margin.
(OxiMesh, Jenny 2026-12-07: after Cherubi's stack overflow; Cortex-M
2026-12-08.)
"""

import argparse
import re
import struct
import subprocess
import sys

sys.setrecursionlimit(200000)

# Callees that only run while the node state is first filled at boot
# (`state::our_num` and friends fall back to filling an empty slot): any
# accessor may call it, but it only does work before `state::init`, early in
# the main task where the stack is still shallow. Every edge to it is left
# out (an exception for `init` callers kept a path that cannot run:
# `init_with_identity` fills the slot itself first).
BOOT_ONLY = ("fill_empty_slot",)

# Calls through function pointers and trait objects that the call graph
# cannot see, added by hand as (callers, callees) regexes: every match of the
# first may call every match of the second. Nexus runs a command through
# `CommandSpec::run` (a fn pointer, from the functions holding
# `CommandTable::dispatch`, which is inlined) and a command reaches the node
# through `&mut dyn NexusContext`. Missing these hid a 20 KB `OXIBACKUP`
# path that overflowed the V3 + RNode stack (2026-12-08). A pattern that
# matches nothing is reported: the dispatcher may have been renamed or
# inlined away.
INDIRECT = (
    (
        r"^oximesh_node::nexus::(run_cli|handle_phone_packet|paging::tick)$"
        r"|^oximesh_node::radio_task::run_mesh_invocation$",
        r"^oximesh_nexus::commands::",
    ),
    (
        r"^oximesh_nexus::commands::",
        r" as oximesh_nexus::context::NexusContext>::",
    ),
)

# Cortex-M interrupt handlers (cortex-m-rt names); HardFault only reports a
# crash, so it is not added.
ARM_HANDLERS = (
    "POWER_CLOCK", "RADIO", "UARTE0_UART0", "SPIM0_SPIS0_TWIM0_TWIS0_SPI0_TWI0",
    "SPIM1_SPIS1_TWIM1_TWIS1_SPI1_TWI1", "NFCT", "GPIOTE", "SAADC", "TIMER0",
    "TIMER1", "TIMER2", "RTC0", "TEMP", "RNG", "ECB", "CCM_AAR", "WDT", "RTC1",
    "QDEC", "COMP_LPCOMP", "SWI0_EGU0", "SWI1_EGU1", "SWI2_EGU2", "SWI3_EGU3",
    "SWI4_EGU4", "SWI5_EGU5", "TIMER3", "TIMER4", "PWM0", "PDM", "MWU", "PWM1",
    "PWM2", "SPIM2_SPIS2_SPI2", "RTC2", "I2S", "FPU", "USBD", "UARTE1", "QSPI",
    "CRYPTOCELL", "PWM3", "SPIM3", "SVCall", "PendSV", "SysTick",
)

EM_ARM = 40
# oximesh-fw-nrf52 STACK_GUARD_SIZE: read-only at the stack's low end.
MPU_GUARD = 256


def sections(data):
    shoff = struct.unpack_from("<I", data, 0x20)[0]
    shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x2E)
    out = []
    names_off = struct.unpack_from("<IIIIII", data, shoff + shstrndx * shentsize)[4]
    for i in range(shnum):
        name, typ, _flags, addr, off, size = struct.unpack_from(
            "<IIIIII", data, shoff + i * shentsize
        )
        end = data.index(b"\0", names_off + name)
        out.append((data[names_off + name : end].decode(), typ, addr, off, size))
    return out


def machine(data):
    return struct.unpack_from("<H", data, 0x12)[0]


def symbol_addresses(elf, nm):
    addresses = {}
    for line in subprocess.run(
        [nm, "-n", elf], capture_output=True, text=True, check=True
    ).stdout.splitlines():
        parts = line.split(" ", 2)
        if len(parts) == 3:
            addresses.setdefault(parts[2], int(parts[0], 16))
    return addresses


def add_indirect(calls):
    for callers, callees in INDIRECT:
        froms = [f for f in calls if re.search(callers, f)]
        tos = {f for f in calls if re.search(callees, f)}
        if not froms or not tos:
            print(f"warning: indirect calls {callers!r} -> {callees!r} match nothing")
        for f in froms:
            calls[f] |= tos - {f}


def drop_boot_only(calls):
    for caller, callees in calls.items():
        calls[caller] = {c for c in callees if not any(b in c for b in BOOT_ONLY)}


def unique(fn, addr, frames):
    """Function names are not unique (generic copies, the outliner's
    OUTLINED_FUNCTION_n per crate): a repeated one gets its address."""
    return f"{fn}@{addr}" if fn in frames else fn


def load_xtensa(elf, data, objdump):
    secs = sections(data)
    progbits = [(a, o, s) for (_n, t, a, o, s) in secs if t == 1 and a]
    stack = next((s for (n, _t, _a, _o, s) in secs if n == ".stack"), None)

    def read32(addr):
        for a, o, s in progbits:
            if a <= addr < a + s - 3:
                return struct.unpack_from("<I", data, o + addr - a)[0]
        return None

    frames, targets, starts, fn, regs = {}, {}, {}, None, {}
    dis = subprocess.run(
        [objdump, "-d", "-C", elf], capture_output=True, text=True, check=True
    ).stdout
    for line in dis.splitlines():
        m = re.match(r"^([0-9a-f]+) <(.*)>:$", line)
        if m:
            fn = unique(m.group(2), m.group(1), frames)
            starts[int(m.group(1), 16)] = fn
            frames[fn] = 0
            targets[fn] = set()
            regs = {}
            continue
        if fn is None:
            continue
        m = re.search(r"\tentry\ta1, (0x[0-9a-f]+|\d+)", line)
        if m:
            if frames[fn] == 0:
                frames[fn] = int(m.group(1), 0)
            continue
        m = re.search(r"\tl32r\t(a\d+), ([0-9a-f]+)", line)
        if m:
            regs[m.group(1)] = int(m.group(2), 16)
            continue
        m = re.search(r"\tcallx(?:0|4|8|12)\t(a\d+)", line)
        if m:
            if m.group(1) in regs:
                targets[fn].add(read32(regs[m.group(1)]))
            continue
        m = re.search(r"\tcall(?:0|4|8|12)\t([0-9a-f]+) ", line)
        if m:
            targets[fn].add(int(m.group(1), 16))
    calls = {f: {starts[a] for a in t if a in starts} for f, t in targets.items()}
    return frames, calls, stack


def load_arm(elf, objdump, nm):
    frames, targets, starts, fn = {}, {}, {}, None
    dis = subprocess.run(
        [objdump, "-d", "--no-show-raw-insn", "-C", elf],
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    for line in dis.splitlines():
        m = re.match(r"^([0-9a-f]+) <(.*)>:$", line)
        if m:
            fn = unique(m.group(2), m.group(1), frames)
            starts[int(m.group(1), 16)] = fn
            frames.setdefault(fn, 0)
            targets.setdefault(fn, set())
            continue
        if fn is None:
            continue
        m = re.search(r"\s(push(?:\.w)?|vpush)\s+\{([^}]*)\}", line)
        if m:
            regs = 0
            for part in m.group(2).split(","):
                r = re.match(r"\s*[rd](\d+)\s*-\s*[rd](\d+)", part)
                regs += int(r.group(2)) - int(r.group(1)) + 1 if r else 1
            frames[fn] += regs * (8 if m.group(1) == "vpush" else 4)
            continue
        m = re.search(r"\ssub(?:\.w|w)?\s+sp,\s+(?:sp,\s+)?#(0x[0-9a-f]+|\d+)", line)
        if m:
            frames[fn] += int(m.group(1), 0)
            continue
        m = re.search(r"\s(?:bl|b|b\.w)\s+0x([0-9a-f]+)", line)
        if m:
            targets[fn].add(int(m.group(1), 16))
    calls = {
        f: {starts[a] for a in t if a in starts and starts[a] != f}
        for f, t in targets.items()
    }
    addresses = symbol_addresses(elf, nm)
    top, end = addresses.get("_stack_start"), addresses.get("_stack_end")
    if top is None or end is None:
        return frames, calls, None
    # The MPU guard (oximesh-fw-nrf52 `arm_stack_guard`) takes the lowest
    # MPU_GUARD bytes from the first MPU_GUARD-aligned address on.
    guard = (end + MPU_GUARD - 1) & ~(MPU_GUARD - 1)
    return frames, calls, top - (guard + MPU_GUARD)


def load(elf, objdump, nm):
    data = open(elf, "rb").read()
    arm = machine(data) == EM_ARM
    if arm:
        frames, calls, stack = load_arm(elf, objdump, nm)
    else:
        frames, calls, stack = load_xtensa(elf, data, objdump)
    add_indirect(calls)
    drop_boot_only(calls)
    return frames, calls, stack, arm


def cycles(calls):
    """Strongly connected components (Tarjan, iterative): each function's
    component id, and each id's functions."""
    index, low, on, stack, cycle_of, members = {}, {}, set(), [], {}, {}
    counter = 0
    for start in sorted(calls):
        if start in index:
            continue
        work = [(start, iter(sorted(calls.get(start, ()))))]
        index[start] = low[start] = counter
        counter += 1
        stack.append(start)
        on.add(start)
        while work:
            v, children = work[-1]
            advanced = False
            for w in children:
                if w not in index:
                    index[w] = low[w] = counter
                    counter += 1
                    stack.append(w)
                    on.add(w)
                    work.append((w, iter(sorted(calls.get(w, ())))))
                    advanced = True
                    break
                if w in on:
                    low[v] = min(low[v], index[w])
            if advanced:
                continue
            work.pop()
            if work:
                parent = work[-1][0]
                low[parent] = min(low[parent], low[v])
            if low[v] == index[v]:
                group = []
                while True:
                    w = stack.pop()
                    on.discard(w)
                    cycle_of[w] = v
                    group.append(w)
                    if w == v:
                        break
                members[v] = sorted(group)
    return cycle_of, members


def short(name, width=120):
    for _ in range(5):
        name = re.sub(r"<[^<>]*>", "<…>", name)
    return name[:width]


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("elf")
    ap.add_argument("--objdump", required=True)
    ap.add_argument("--nm", required=True)
    ap.add_argument("--min-margin", type=int, default=0)
    ap.add_argument("--chain", type=int, default=25, help="frames of the worst chain to show")
    args = ap.parse_args()

    frames, calls, stack, arm = load(args.elf, args.objdump, args.nm)
    cycle_of, members = cycles(calls)
    cost = {c: sum(frames.get(f, 0) for f in fs) for c, fs in members.items()}
    edges = {c: set() for c in members}
    for f, callees in calls.items():
        edges[cycle_of[f]].update(cycle_of[g] for g in callees if g in cycle_of)
    for c in edges:
        edges[c].discard(c)
    memo = {}

    def step(c):
        """The deepest chain from cycle (or function) `c`: bytes, steps."""
        if c in memo:
            return memo[c]
        best = (0, [])
        for d in sorted(edges[c]):
            below = step(d)
            if below[0] > best[0]:
                best = below
        memo[c] = (cost[c] + best[0], [c] + best[1])
        return memo[c]

    def depth(f):
        return step(cycle_of[f])

    def describe(c):
        fs = members[c]
        if len(fs) == 1:
            return short(fs[0])
        biggest = max(fs, key=lambda f: (frames.get(f, 0), f))
        return f"cycle of {len(fs)}: {short(biggest, 100)}"

    roots = [f for f in calls if "TaskStorage" in f and f.endswith("::poll")]
    ranked = sorted(((depth(r)[0], r) for r in roots), reverse=True)
    print(f"stack: {stack} B ({'_stack_end.._stack_start above the MPU guard' if arm else '.stack'})")
    for d, r in ranked[:8]:
        m = re.search(r"([a-z0-9_]+(?:::[a-z0-9_]+)*)::__run_task|__embassy_main", r)
        label = m.group(0) if m else short(r, 80)
        print(f"{d:7d} B  {label}")
    worst, root = ranked[0]
    handler = 0
    if arm:
        handlers = sorted((depth(h)[0], h) for h in ARM_HANDLERS if h in cycle_of)
        if handlers:
            handler, name = handlers[-1]
            print(f"deepest interrupt handler: {handler} B  {name} (added on top)")
    margin = stack - worst - handler if stack is not None else None
    print(f"worst task chain: {worst} B, margin {margin} B")
    total = 0
    for c in depth(root)[1][: args.chain]:
        total += cost[c]
        print(f"  {cost[c]:6d} {total:7d}  {describe(c)}")
    if margin is not None and margin < args.min_margin:
        print(f"FAIL: margin {margin} B < {args.min_margin} B")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
