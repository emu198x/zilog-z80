# zilog-z80

The Zilog Z80 CPU, ticked in half-cycles, as a Rust crate you can use on its
own.

| Crate | Registry |
|---|---|
| [`emu198x-zilog-z80`](https://github.com/emu198x/zilog-z80/tree/main/crates/emu198x-zilog-z80) | [crates.io](https://crates.io/crates/emu198x-zilog-z80) |

Part of [Emu198x](https://emu198x.github.io/), a family of cycle-accurate
retro-computing emulators. Its Sinclair, Amstrad, MSX, Sega and other Z80
machines use it, and so does [Play198x](https://play198x.github.io/) for
`.ay` playback.

## What it models

The Z80 is the CPU of the ZX Spectrum, the Amstrad CPC, the MSX and a
generation of arcade hardware. This crate ticks it in half-cycles, so signals
that change mid-cycle can be seen at the right instant: MREQ, IORQ, RFSH, and
the contended-memory behaviour those drive.

- **Pins:** the pins are public fields. The crate has no bus trait; the
  machine reads and drives the pins between ticks.
- **Instructions:** documented and undocumented instructions and flags,
  including the internal WZ register.
- **Interrupts:** maskable interrupts (including IM 0 acknowledge bytes
  supplied by a device), NMI and HALT.
- **WAIT:** sampled on the falling edge. Each accepted request adds a complete
  TW state. Refresh keeps clocking.
- **Observation:** an optional record of each completed instruction, with its
  call or return flow.
- **Helpers:** a disassembler and a `Z80Stepper` trait for single-stepping a
  machine one instruction at a time.

The crate knows nothing about the rest of the machine. The caller supplies
memory and I/O.

It models a single Z80 and makes no distinction between variants or silicon
revisions. I have not checked whether any of them behaves differently.

## Using it

```rust
use emu198x_zilog_z80::Z80;

let mut cpu = Z80::new();
let mut memory = [0u8; 65536];

// One half-cycle per tick. The caller answers the bus between ticks.
for _ in 0..16 {
    cpu.tick();
    if cpu.mreq && cpu.rd {
        cpu.data_in = memory[usize::from(cpu.addr)];
    } else if cpu.mreq && cpu.wr {
        memory[usize::from(cpu.addr)] = cpu.data;
    }
}
```

The [API documentation](https://docs.rs/emu198x-zilog-z80) is on docs.rs.

**Execution observation.** Call `start_execution_observation()` before a
bounded capture and sample `completed_execution_event()` whenever
`instructions_retired()` changes. The latest event includes the first
opcode or prefix address, the stack pointers before and after the interval,
the next PC, and any taken CALL, RST, RET, interrupt entry or RETI/RETN.
Untaken conditions, ordinary jumps and HALT refresh intervals have no
call or return operation. The older `completed_execution()` accessor still
returns just the interval identity.

Events come from the executing operation, not from a later disassembly of
memory. Only the latest retirement is kept, so there is no trace allocation.
Starting observation partway through an instruction gives no event for that
partial interval. `stop_execution_observation()` discards the observer, and
snapshots never contain it, so a restored CPU needs observation enabled again.

These are CPU-coordinate events, not a call stack or a cost report. The
machine must attach the physical mapping at the opcode fetch, count its own
elapsed ticks, and handle capture boundaries, interrupts and stack changes.
In interrupt mode 0 the events report the core's existing RST response and
fallback behaviour.

**WAIT sampling.** WAIT is sampled at T2 falling for memory and opcode
cycles, and at the end of the automatic TW for I/O cycles. A pulse that ends
before the sampling edge adds nothing. Feed the physical pin before each
scheduled CPU edge.

This corrected the earlier rising-edge, half-cycle hold behaviour in 0.9.
A machine that drives WAIT must requalify its timings and saved continuation
before adopting 0.9, because a byte-compatible CPU layout does not establish
identical execution. Emu198x adopted 0.9 for its
[Amstrad Spectrum models](https://github.com/emu198x/emu198x/pull/2285) with a
v20 save boundary for the +2A, +2B and +3, and reconciled the remaining +3
differences under [emu198x#2265](https://github.com/emu198x/emu198x/issues/2265).
The separate [CPC adoption](https://github.com/emu198x/emu198x/pull/2296)
writes v6 saves and rejects v4 and v5 before decoding.

The CPU adds no serialized fields and does not reorder phase variants.
Existing TW phases carry the complete rise and fall pair. Native replay tests
save and resume at every edge of a running memory and I/O program.

## How it is checked

Each row is a group of tests in
[`tests/`](https://github.com/emu198x/zilog-z80/tree/main/crates/emu198x-zilog-z80/tests).
The Tom Harte, FUSE and ZEX rows need corpora that are not in this repository.
They are ignored by default and run nightly in the repository's
[accuracy workflow](https://github.com/emu198x/zilog-z80/blob/main/.github/workflows/nightly-accuracy.yml).
FUSE is an emulator, not a measurement of hardware.

| Area | Checked against |
|---|---|
| Per-instruction register and memory results | Tom Harte's Z80 single-step corpus, with no accepted differences |
| Address, data and strobes on every T-state | Tom Harte's Z80 single-step corpus, all 1,604,000 cases, with no accepted differences |
| Per-T-state bus events and final state | FUSE's Z80 fixture suite, with six pinned disagreements (see Uncertainties) |
| Repeat block instructions' flags and WZ after an iteration | A separate calculation of the published rules, which reproduces Tom Harte's 5,000 cases for these opcodes |
| Instruction behaviour | Frank Cringle's ZEXDOC and ZEXALL exercisers |
| Bus pin waveforms | Zilog UM0080 memory-cycle prose, with a die-derived comparison as corroboration |
| WAIT sampling | Zilog UM008011-0816, figures 5 to 7 and 9 |
| IM 1 interrupt arrival and pulse outcomes | Perfect Z80, commit 9b0d2e5e |
| NMI arrival and pulse outcomes | Perfect Z80, commit 9b0d2e5e |
| Call and return events | Zilog UM0080 for push and pop behaviour |
| Disassembler | Cross-checked against the Isa198x ISA-spec disassembler |

The tests do not compare the crate with a recording from a real Z80. I found
no test that does.

## Known accuracy bugs

Every Emu198x chip shares one issue tracker, in the
[emulator's repository](https://github.com/emu198x/emu198x/issues?q=is%3Aissue%20is%3Aopen%20label%3Achip%3Azilog-z80),
where this chip's issues carry the `chip:zilog-z80` label. This list was last
checked against it on 10 December 2026.

No accuracy bugs are open against this chip.

## Uncertainties

These are places where I don't know that the crate is right.

- **WAIT and interrupt-acknowledge timing against hardware.** The CPC's WAIT
  grid and interrupt-acknowledge timing still need a hardware-derived
  mixed-instruction trace to qualify the 0.9 WAIT behaviour. One CPC
  mixed-instruction timing discrepancy is waiting for a hardware capture.
  ([emu198x#2532](https://github.com/emu198x/emu198x/issues/2532),
  [emu198x#2366](https://github.com/emu198x/emu198x/pull/2366))
- **Six cases where I accept a difference from FUSE.** The FUSE suite is run
  with six cases where the crate and FUSE disagree. Five are repeat block
  instructions (`edb2_1`, `edb3_1`, `edb9_2`, `edba_1`, `edbb_1`), which differ
  on AF or WZ. The crate's values there follow the published flag rules
  and match Tom Harte's corpus. The sixth, `76` (HALT),
  differs on PC. The FUSE test pins both values of each case and accepts
  nothing else. The evidence and its limits are in
  [`fuse-z80-validation.md`](https://github.com/emu198x/emu198x/blob/main/test-data/fuse-z80-validation.md).
- **Bus waveforms are a sample.** The pin waveform tests use selected no-WAIT
  traces. They establish those strobes, not exhaustive equivalence with
  silicon or exact internal register write-back timing.
- **The bus traces have limits.** The Tom Harte corpus records one row per
  T-state, so it can't show which half of a T-state a strobe starts or ends in.
  It leaves out the refresh `/MREQ`, `M1`, `HALT` and `WAIT`, and never raises
  an interrupt.
- **Evidence notes live in the emulator's repository.** Several tests point
  to validation notes for their evidence. Those notes stayed in
  [`emu198x/emu198x`](https://github.com/emu198x/emu198x/blob/main/test-data) when this crate was extracted, and the tests
  link to them there.

## Not modelled

Nothing is recorded as deliberately left out.

## Reporting a difference from real hardware

Open an issue on
[emu198x/emu198x](https://github.com/emu198x/emu198x/issues/new/choose),
whether you use this crate on its own or inside the emulator. This
repository takes pull requests but not issues, so that every report is in
one place and nobody has to know which chip is at fault before filing.

The most useful reports name the Z80 part and its maker, include the program
or pin sequence, and say what real hardware does and how you know: a manual
page, a recording, or a test from a published suite.

## Contributing

See the [contributing guide](https://github.com/emu198x/.github/blob/main/CONTRIBUTING.md).
A fix should cite the hardware source it follows and come with a test that
fails without it.

## Releases and licence

The crate is versioned on its own and bumps only when it changes; see the
[changelog](https://github.com/emu198x/zilog-z80/blob/main/crates/emu198x-zilog-z80/CHANGELOG.md).
Releases go through release-plz: merging its release pull request tags the
crate and publishes it.

Licensed GPL-2.0-or-later.
