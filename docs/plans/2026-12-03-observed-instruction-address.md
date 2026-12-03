# Expose the instruction address to the Spectrum browser

1. Reproduce Emu198x #2441 in the published WASM package with a final JR.
2. Read the current first-byte address from the existing optional execution
   observer in z80.rs. At boundaries expose the upcoming address. Report
   no instruction during interrupt entry, HALT or an unobserved interval.
3. Exercise first prefixes, a self-loop and a true fall-through between
   CPU edges in tests/execution_events.rs. Check both machines' bus state
   and serialized state through the existing observed/unobserved test pair.
4. Run the Z80 workspace tests, format and Clippy. Qualify the Spectrum
   browser with the published chip crate in the consumer change.
