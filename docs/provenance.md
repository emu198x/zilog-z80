# Where this code comes from

We checked `emu198x-zilog-z80` on 24 December 2026, at `401cb9d`, before moving
it from GPL-2.0-or-later to MIT OR Apache-2.0.

**What we read:** all of the library, in two passes, and some of the tests. We
found no code taken from a copyleft program.

**Where its facts come from:** Zilog's *Z80 CPU User Manual*, UM0080; Sean
Young, *The Undocumented Z80 Documented*; David Banks's notes on the
undocumented flags; Perfect Z80 traces; Tom Harte's test cases.

One of Tom Harte's test cases is written into `tests/integration.rs` and
credited there.

That is a reader's judgement, not proof that the code is original, and we don't
claim a clean room: the code was written with the help of language models, which
may have seen other people's programs. Facts about hardware aren't code.

Versions published before the change keep the licence they came with.
