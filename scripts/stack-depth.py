#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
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
top: handlers run on the same stack. A `sub sp, rN` frame takes rN's value
from a `movw`/`movt`/`mov` or a `ldr rN, [pc, ..]` literal before it.

Both: the frames below the tasks (entry function and executor, BASE) and
one interrupt (its handler chain plus the exception frame the CPU or the
runtime stacks) count against the stack too; on nRF with S140 the
SoftDevice's own worst-case stack as well (S140_STACK).
Disassemble with llvm-objdump (`nix shell nixpkgs#llvm`).

It is a lower bound: calls through trait objects and function pointers
stored elsewhere are not followed, except the ones listed in INDIRECT.
Interrupts that nest (a higher priority interrupting a lower one) count
once. Register values are followed in straight lines only, not across
branches. Recursion: each call cycle counts as one step costing all of its
frames once (high for a cycle that never runs whole, but the same answer
every run; cutting cycles where the search met them made the result depend
on Python's set order, 2026-12-08). Known boot-only edges are left out (see
BOOT_ONLY).

Usage: stack-depth.py --objdump X --nm Y firmware.elf [--min-margin BYTES]
Exit status 1 when the worst task leaves less than --min-margin, or when
outlined Cortex-M code loses its return address (see `lost_returns`).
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
# inlined away. The third field: a command only gets the node methods it
# calls, by their place in the method table (`method_table`); any method when
# its code does not say. Without it every command seemed to reach every
# method (`RSSI` -> `set_role`), chains that cannot run (2026-12-23).
INDIRECT = (
    (
        r"^oximesh_node::nexus::(run_cli|handle_phone_packet|paging::tick)$"
        r"|^oximesh_node::radio_task::run_mesh_invocation$",
        r"^oximesh_nexus::commands::",
        False,
    ),
    (
        r"^oximesh_nexus::commands::",
        r" as oximesh_nexus::context::NexusContext>::",
        True,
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

# Frames below every task: the entry function and the executor loop that
# polls the tasks (review H-26.3d).
BASE = (
    r"^main$",
    r"^Reset$",
    r"^firmware::__cortex_m_rt_main$",
    r"^<embassy_executor::platform::thread::Executor>::run::",
    r"^<esp_rtos::embassy::Executor>::run(_inner)?::",
)
# Xtensa interrupt entries (xtensa-lx-rt), which reserve XT_STK_FRMSZ for
# the saved context (xtensa-lx-rt 0.23 exception/asm.rs: 256).
XTENSA_HANDLERS = tuple(f"__level_{n}_interrupt" for n in range(1, 8)) + ("__user_exception",)
XTENSA_EXCEPTION_FRAME = 256
# Cortex-M4F exception entry with the FPU in use: 26 words (extended frame)
# plus 4 bytes of alignment.
ARM_EXCEPTION_FRAME = 108
# Nordic's worst-case S140 call stack: the S140/S132 7.x release notes say
# 0x600 to 0x700; not found for our 6.1.1, so the larger. Its interrupts
# (priorities 0, 1 and 4) each stack an FPU frame too.
S140_STACK = 0x700 + 3 * ARM_EXCEPTION_FRAME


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


def method_table(data, starts, thumb):
    """The vtable of the one `NexusContext` implementation: byte offset ->
    function. Found as the longest run of function pointers with its methods
    in it; the 3 words before the first are drop, size and align."""
    method = re.compile(INDIRECT[1][1])
    best = {}
    for _n, typ, addr, off, size in sections(data):
        if typ != 1 or not addr:
            continue
        run, hits = [], 0
        words = struct.unpack_from(f"<{size // 4}I", data, off)
        for word in (*words, 0):
            fn = starts.get(word & ~1 if thumb and word & 1 else word)
            if fn is not None:
                run.append(fn)
                hits += bool(method.search(fn))
                continue
            if hits > 20 and len(run) > len(best):
                best = {12 + 4 * n: f for n, f in enumerate(run)}
            run, hits = [], 0
    return best


def method_offsets(fn, calls, indirect):
    """The table offsets `fn`, or a piece the outliner moved out of it, calls
    through; None in the set: a call whose origin is not known."""
    seen, todo, offsets = set(), [fn], set()
    while todo:
        f = todo.pop()
        if f in seen:
            continue
        seen.add(f)
        offsets |= indirect.get(f, set())
        todo += [c for c in calls.get(f, ()) if "OUTLINED_FUNCTION" in c]
    return offsets


def add_indirect(calls, indirect, table):
    if not table:
        print("warning: no NexusContext method table; every command may call every method")
    for callers, callees, by_table in INDIRECT:
        froms = [f for f in calls if re.search(callers, f)]
        tos = {f for f in calls if re.search(callees, f)}
        if not froms or not tos:
            print(f"warning: indirect calls {callers!r} -> {callees!r} match nothing")
        added = {}
        for f in froms:
            offsets = method_offsets(f, calls, indirect) if by_table and table else {None}
            if None in offsets:
                added[f] = (tos | set(table.values()) if by_table else tos) - {f}
            else:
                added[f] = {table[o] for o in offsets if o in table} - {f}
        for f, more in added.items():
            calls[f] |= more


def drop_boot_only(calls):
    for caller, callees in calls.items():
        calls[caller] = {c for c in callees if not any(b in c for b in BOOT_ONLY)}


def unique(fn, addr, frames):
    """Function names are not unique (generic copies, the outliner's
    OUTLINED_FUNCTION_n per crate): a repeated one gets its address."""
    return f"{fn}@{addr}" if fn in frames else fn


def symbol_ends(elf, nm):
    """End address of every sized symbol, by start address. The disassembly
    runs on to the next symbol, and what lies between (data, padding) decodes
    as instructions: a fake `call4` after `state::our_user` closed an 18-step
    cycle worth 15 KB (2026-12-20). Code past a symbol's size is ignored."""
    ends = {}
    for line in subprocess.run(
        [nm, "-S", "-n", elf], capture_output=True, text=True, check=True
    ).stdout.splitlines():
        parts = line.split(" ", 3)
        if len(parts) == 4 and parts[2] in "tTwW":
            start, size = int(parts[0], 16), int(parts[1], 16)
            if size:
                ends[start] = max(ends.get(start, 0), start + size)
    return ends


def reader(data):
    """read32(addr): a 32-bit word of the image (literals), or None."""
    progbits = [(a, o, s) for (_n, t, a, o, s) in sections(data) if t == 1 and a]

    def read32(addr):
        for a, o, s in progbits:
            if a <= addr < a + s - 3:
                return struct.unpack_from("<I", data, o + addr - a)[0]
        return None

    return read32


# Xtensa mnemonics whose first operand is read, not written.
XTENSA_READS_FIRST = re.compile(r"^(s8i|s16i|s32i|s32e|s32ri|s32nb|ssi|ssx|b|j|call|ret|wsr|wur|wer|wfr)")


def load_xtensa(elf, data, objdump, nm):
    ends = symbol_ends(elf, nm)
    secs = sections(data)
    stack = next((s for (n, _t, _a, _o, s) in secs if n == ".stack"), None)
    read32 = reader(data)

    frames, targets, starts, fn, regs, end = {}, {}, {}, None, {}, None
    # loads: register -> the offset it was loaded from. indirect: function ->
    # those offsets of its calls through a register (None: not known).
    # slots: (function, stack slot) -> the same, for what is stored there.
    loads, indirect, slots = {}, {}, {}
    dis = subprocess.run(
        [objdump, "-d", "-C", elf], capture_output=True, text=True, check=True
    ).stdout
    for line in dis.splitlines():
        m = re.match(r"^([0-9a-f]+) <(.*)>:$", line)
        if m:
            fn = unique(m.group(2), m.group(1), frames)
            start = int(m.group(1), 16)
            starts[start] = fn
            end = ends.get(start)
            frames[fn] = 0
            targets[fn] = set()
            regs, loads = {}, {}
            continue
        if fn is None:
            continue
        m = re.match(r"^\s*([0-9a-f]+):", line)
        if m and end is not None and int(m.group(1), 16) >= end:
            continue
        m = re.search(r"\tentry\ta1, (0x[0-9a-f]+|\d+)", line)
        if m:
            if frames[fn] == 0:
                frames[fn] = int(m.group(1), 0)
            continue
        m = re.search(r"\tl32r\t(a\d+), ([0-9a-f]+)", line)
        if m:
            regs[m.group(1)] = int(m.group(2), 16)
            loads.pop(m.group(1), None)
            continue
        m = re.search(r"\tl32i(?:\.n)?\t(a\d+), (a\d+), (\d+)", line)
        if m:
            regs.pop(m.group(1), None)
            offset = int(m.group(3))
            loads[m.group(1)] = (fn, offset) if m.group(2) == "a1" else offset
            continue
        m = re.search(r"\ts32i(?:\.n)?\t(a\d+), a1, (\d+)", line)
        if m:
            slots.setdefault((fn, int(m.group(2))), set()).add(loads.get(m.group(1)))
            continue
        m = re.search(r"\tmov(?:\.n)?\t(a\d+), (a\d+)", line)
        if m:
            regs.pop(m.group(1), None)
            loads[m.group(1)] = loads.get(m.group(2))
            continue
        m = re.search(r"\tcallx(0|4|8|12)\t(a\d+)", line)
        if m:
            if m.group(2) in regs:
                targets[fn].add(read32(regs[m.group(2)]))
            else:
                indirect.setdefault(fn, set()).add(loads.get(m.group(2)))
            forget_call(regs, int(m.group(1)))
            forget_call(loads, int(m.group(1)))
            continue
        m = re.search(r"\tcall(0|4|8|12)\t([0-9a-f]+) ", line)
        if m:
            targets[fn].add(int(m.group(2), 16))
            forget_call(regs, int(m.group(1)))
            forget_call(loads, int(m.group(1)))
            continue
        # Review H-26.3c: any other write to a register ends what an l32r
        # put there (a callx through it would read the wrong literal).
        m = re.search(r"\t([a-z][a-z0-9.]*)\t(a\d+)\b", line)
        if m and not XTENSA_READS_FIRST.match(m.group(1)):
            regs.pop(m.group(2), None)
            loads.pop(m.group(2), None)
    calls = {f: {starts[a] for a in t if a in starts} for f, t in targets.items()}
    for offsets in indirect.values():
        for slot in [o for o in offsets if isinstance(o, tuple)]:
            offsets.remove(slot)
            stored = slots.get(slot, {None})
            # A slot filled from another slot counts as not known.
            offsets |= {None if isinstance(o, tuple) else o for o in stored}
    return frames, calls, stack, indirect, method_table(data, starts, False)


def forget_call(regs, window):
    """A windowed callN rotates by N: the callee may write the caller's
    aN..a15 (call0: the caller-saved a0, a2..a11)."""
    lost = range(window, 16) if window else [0, *range(2, 12)]
    for n in lost:
        regs.pop(f"a{n}", None)


# Thumb-2 mnemonics whose first operand is read, not written.
ARM_READS_FIRST = re.compile(r"^(st|cmp|cmn|tst|teq|b|cb|push|vst|it|msr)")


def track_loads(line, loads):
    """Updates `loads` (register -> offset it was loaded from) for one Thumb-2
    instruction. Anything else that may write a register forgets it."""
    m = re.search(r"\tldr(?:\.w)?\t(r\d+|lr), \[(\w+)(?:, #(0x[0-9a-f]+|\d+))?\]\s*(?:@.*)?$", line)
    if m and m.group(2) not in ("sp", "pc"):
        loads[m.group(1)] = int(m.group(3) or "0", 0)
        return
    m = re.search(r"\t([a-z][a-z0-9.]*)\t(.*)", line)
    if not m:
        return
    op, operands = m.groups()
    if op == "bl":
        # An outlined piece shares its caller's registers, whatever the ABI.
        lost = list(loads) if "OUTLINED" in line else ["r0", "r1", "r2", "r3", "r12", "lr"]
    elif op.startswith(("ldm", "pop")):
        lost = list(loads)
    elif op.startswith("ldrd"):
        lost = re.findall(r"\w+", operands)[:2]
    elif ARM_READS_FIRST.match(op):
        return
    else:
        lost = re.findall(r"\w+", operands)[:1]
    for reg in lost:
        loads.pop(reg, None)


# What `lost_returns` found in the image (Cortex-M).
LOST_RETURNS = []


def lost_returns(dis):
    """Outlined functions that call another function and then leave with a
    tail call or `bx lr`, without having put LR back: they return to
    garbage. LLVM's machine outliner made such code with
    `-machine-outliner-reruns` (T1000-E boot loop, 2026-12-23)."""
    lost, name, clobbered = [], None, False
    for line in dis.splitlines():
        m = re.match(r"^[0-9a-f]+ <(.*)>:$", line)
        if m:
            name = m.group(1) if m.group(1).startswith("OUTLINED_FUNCTION") else None
            clobbered = False
            continue
        if name is None:
            continue
        if re.search(r"\sblx?\s", line):
            clobbered = True
        elif re.search(r"\s(pop|ldr|ldm)\S*\s.*\blr\b|\smov\s+lr,", line):
            clobbered = False
        elif clobbered:
            tail = re.search(r"\sb(?:\.w)?\s+0x", line) and f"<{name}" not in line
            if tail or re.search(r"\sbx\s", line):
                lost.append(name)
                name = None
    return lost


def load_arm(elf, data, objdump, nm):
    read32 = reader(data)
    frames, targets, starts, fn, values = {}, {}, {}, None, {}
    loads, indirect = {}, {}  # as in load_xtensa
    dis = subprocess.run(
        [objdump, "-d", "--no-show-raw-insn", "-C", elf],
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    LOST_RETURNS.extend(lost_returns(dis))
    for line in dis.splitlines():
        m = re.match(r"^([0-9a-f]+) <(.*)>:$", line)
        if m:
            fn = unique(m.group(2), m.group(1), frames)
            starts[int(m.group(1), 16)] = fn
            frames.setdefault(fn, 0)
            targets.setdefault(fn, set())
            values, loads = {}, {}
            continue
        if fn is None:
            continue
        track_loads(line, loads)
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
        # Review H-26.3b: a frame too big for an immediate is a register.
        m = re.search(r"\ssub(?:s|\.w)?\s+sp,\s+(?:sp,\s+)?(r\d+)\b", line)
        if m:
            if m.group(1) in values:
                frames[fn] += values[m.group(1)]
            else:
                print(f"warning: {short(fn, 80)}: sub sp, {m.group(1)} of unknown size")
            continue
        m = re.search(r"\smovw\s+(r\d+),\s+#(0x[0-9a-f]+|\d+)", line)
        if m:
            values[m.group(1)] = int(m.group(2), 0)
            continue
        m = re.search(r"\smovt\s+(r\d+),\s+#(0x[0-9a-f]+|\d+)", line)
        if m:
            if m.group(1) in values:
                values[m.group(1)] = (values[m.group(1)] & 0xFFFF) | (int(m.group(2), 0) << 16)
            continue
        m = re.search(r"\smovs?(?:\.w)?\s+(r\d+),\s+#(0x[0-9a-f]+|\d+)", line)
        if m:
            values[m.group(1)] = int(m.group(2), 0)
            continue
        m = re.search(r"\sldr(?:\.w)?\s+(r\d+),\s+\[pc,.*@\s+0x([0-9a-f]+)", line)
        if m:
            value = read32(int(m.group(2), 16))
            if value is None:
                values.pop(m.group(1), None)
            else:
                values[m.group(1)] = value
            continue
        # `blx rN`, or `bx rN` as a tail call (`bx lr` returns).
        m = re.search(r"\sblx\w*\s+(r\d+|lr)\b|\sbx\w*\s+(r\d+)\b", line)
        if m:
            indirect.setdefault(fn, set()).add(loads.get(m.group(1) or m.group(2)))
            for n in (0, 1, 2, 3, 12):
                values.pop(f"r{n}", None)
                loads.pop(f"r{n}", None)
            continue
        m = re.search(r"\s(?:bl|b|b\.w)\s+0x([0-9a-f]+)", line)
        if m:
            targets[fn].add(int(m.group(1), 16))
            if "\tbl" in line or " bl" in line:
                for n in range(4):
                    values.pop(f"r{n}", None)
                values.pop("r12", None)
            continue
        m = re.search(r"\t([a-z][a-z0-9.]*)\t(r\d+)\b", line)
        if m and not ARM_READS_FIRST.match(m.group(1)):
            values.pop(m.group(2), None)
    calls = {
        f: {starts[a] for a in t if a in starts and starts[a] != f}
        for f, t in targets.items()
    }
    addresses = symbol_addresses(elf, nm)
    top, end = addresses.get("_stack_start"), addresses.get("_stack_end")
    if top is None or end is None:
        return frames, calls, None, indirect, {}
    # The MPU guard (oximesh-fw-nrf52 `arm_stack_guard`) takes the lowest
    # MPU_GUARD bytes from the first MPU_GUARD-aligned address on.
    guard = (end + MPU_GUARD - 1) & ~(MPU_GUARD - 1)
    return frames, calls, top - (guard + MPU_GUARD), indirect, method_table(data, starts, True)


def load(elf, objdump, nm):
    data = open(elf, "rb").read()
    arm = machine(data) == EM_ARM
    if arm:
        frames, calls, stack, indirect, table = load_arm(elf, data, objdump, nm)
    else:
        frames, calls, stack, indirect, table = load_xtensa(elf, data, objdump, nm)
    add_indirect(calls, indirect, table)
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
    base = sum(frames[f] for f in frames if any(re.search(b, f) for b in BASE))
    print(f"below the tasks (entry, executor): {base} B")
    handler = 0
    names = ARM_HANDLERS if arm else XTENSA_HANDLERS
    handlers = sorted((depth(h)[0], h) for h in names if h in cycle_of)
    if handlers:
        handler, name = handlers[-1]
        frame = ARM_EXCEPTION_FRAME if arm else XTENSA_EXCEPTION_FRAME
        print(f"deepest interrupt handler: {handler} B  {name}, + {frame} B exception frame")
        handler += frame
    if arm and any("nrf_softdevice" in f for f in frames):
        print(f"S140 SoftDevice: {S140_STACK} B (worst case, 7.x release notes)")
        handler += S140_STACK
    margin = stack - worst - base - handler if stack is not None else None
    print(f"worst task chain: {worst} B, margin {margin} B")
    total = 0
    for c in depth(root)[1][: args.chain]:
        total += cost[c]
        print(f"  {cost[c]:6d} {total:7d}  {describe(c)}")
    if LOST_RETURNS:
        names = ", ".join(LOST_RETURNS[:4])
        print(f"FAIL: broken code, {len(LOST_RETURNS)} outlined function(s) lose the return address: {names}")
        return 1
    if margin is not None and margin < args.min_margin:
        print(f"FAIL: margin {margin} B < {args.min_margin} B")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
