/// ZEXDOC / ZEXALL test harness.
///
/// These are Frank Cringle's Z80 exerciser programs, originally CP/M .COM files.
/// They test every Z80 instruction by running it with many inputs and comparing
/// a CRC of the resulting flags/registers against known-good values.
///
/// We load them at $0100 (CP/M TPA), trap BDOS calls at $0005 for console
/// output, and trap JP $0000 (warm boot) as exit.
mod support;

use std::path::{Path, PathBuf};

use emu198x_zilog_z80::Z80;
use support::find_zex_binary;

/// Tests in each exerciser. Both programs are the same length.
const ZEX_CHECKPOINT_COUNT: usize = 67;

// Where the exerciser keeps its tests, read from the .COM files themselves: a
// zero-terminated table of addresses, each pointing at a test whose name, a
// `$`-terminated string, starts 65 bytes in.
const ZEX_TEST_TABLE: usize = 0x013A;
const ZEX_TEST_NAME_OFFSET: usize = 65;

const ZEX_CHECKPOINT_ENV: &str = "EMU198X_ZEX_CHECKPOINT";
const ZEX_SNAPSHOT_DIR_ENV: &str = "EMU198X_ZEX_SNAPSHOT_DIR";
const ZEX_SNAPSHOT_MAGIC: &[u8; 8] = b"ZEXSNAP1";
const ZEX_SNAPSHOT_VERSION: u32 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
enum ZexSuite {
    Doc,
    All,
}

impl ZexSuite {
    fn binary_name(self) -> &'static str {
        match self {
            Self::Doc => "zexdoc",
            Self::All => "zexall",
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::Doc => "ZEXDOC",
            Self::All => "ZEXALL",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
enum ZexCheckpointStatus {
    Ok,
    Error,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
struct ZexCheckpoint {
    index: usize,
    label: String,
    status: ZexCheckpointStatus,
    line: String,
    cycle_count: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ZexRunOptions {
    stop_after_checkpoint: Option<usize>,
    snapshot_dir: Option<PathBuf>,
}

#[derive(Debug, Default)]
struct ZexConsole {
    output: String,
    current_line: String,
    completed_lines: Vec<String>,
}

struct ZexRunResult {
    output: String,
    completed: bool,
    timed_out: bool,
    cycle_count: u64,
    stopped_at_requested_checkpoint: bool,
    resumed_from_checkpoint: Option<usize>,
    checkpoints: Vec<ZexCheckpoint>,
    expected_labels: Vec<String>,
    last_line: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ZexHarnessSnapshot {
    version: u32,
    #[serde(default)]
    source_com: Vec<u8>,
    suite: ZexSuite,
    checkpoint_index: usize,
    cycle_count: u64,
    checkpoints: Vec<ZexCheckpoint>,
    z80: Z80,
}

struct ZexHarnessState {
    source_com: Vec<u8>,
    mem: CpmMemory,
    z80: Z80,
    console: ZexConsole,
    checkpoints: Vec<ZexCheckpoint>,
    cycle_count: u64,
    bdos_call_active: bool,
    last_line: Option<String>,
}

impl ZexConsole {
    fn push_char(&mut self, ch: char) {
        self.output.push(ch);
        match ch {
            '\r' | '\n' => self.finish_line(),
            _ => self.current_line.push(ch),
        }
    }

    fn push_text(&mut self, text: &str) {
        for ch in text.chars() {
            eprint!("{ch}");
            self.push_char(ch);
        }
    }

    fn finish_line(&mut self) {
        if !self.current_line.is_empty() {
            self.completed_lines
                .push(std::mem::take(&mut self.current_line));
        }
    }

    fn drain_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.completed_lines)
    }
}

impl ZexHarnessState {
    fn cold_boot(com_data: &[u8]) -> Self {
        let mut z80 = Z80::new();
        z80.regs.pc = 0x0100;
        z80.regs.sp = 0xFFFE;

        Self {
            source_com: com_data.to_vec(),
            mem: CpmMemory::new(com_data),
            z80,
            console: ZexConsole::default(),
            checkpoints: Vec::new(),
            cycle_count: 0,
            bdos_call_active: false,
            last_line: None,
        }
    }
}

/// The test names a .COM file holds, in the order it runs them.
///
/// Labels come from the console. This list is what they are checked against, so
/// a CPU fault that skips, repeats or garbles a test can't pass unnoticed. A
/// file without a readable table gives a short list, which `load_zex_binary`
/// rejects.
fn labels_in_binary(com: &[u8]) -> Vec<String> {
    let from = |address: usize| com.get(address.checked_sub(0x0100)?..);
    let mut labels = Vec::new();
    while let Some(&[low, high, ..]) = from(ZEX_TEST_TABLE + labels.len() * 2) {
        let test = usize::from(u16::from_le_bytes([low, high]));
        let Some(name) = from(test + ZEX_TEST_NAME_OFFSET) else {
            break;
        };
        let Some(end) = name.iter().position(|&byte| byte == b'$') else {
            break;
        };
        if test == 0 {
            break;
        }
        labels.push(clean_label(&String::from_utf8_lossy(&name[..end])));
    }
    labels
}

/// Drop the dots that pad a test name to a fixed width.
fn clean_label(text: &str) -> String {
    text.trim().trim_end_matches('.').to_string()
}

/// Read a checkpoint from a finished console line: the label the exerciser
/// printed, then its verdict.
///
/// A verdict under any label but the next one in `expected` is an error.
fn parse_checkpoint_line(
    line: &str,
    expected: &[String],
    checkpoints_seen: usize,
    cycle_count: u64,
) -> Result<Option<ZexCheckpoint>, String> {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed == "Z80 instruction exerciser"
        || trimmed.starts_with("Tests complete")
    {
        return Ok(None);
    }

    let (printed, status) = if let Some((printed, _)) = trimmed.split_once("ERROR") {
        (printed, ZexCheckpointStatus::Error)
    } else if let Some((printed, _)) = trimmed.split_once("OK") {
        (printed, ZexCheckpointStatus::Ok)
    } else {
        return Ok(None);
    };

    // Output after the last test is not a checkpoint.
    let Some(next) = expected.get(checkpoints_seen) else {
        return Ok(None);
    };
    let label = clean_label(printed);
    if label != *next {
        return Err(format!(
            "checkpoint {} printed the label {label:?}, but the binary lists {next:?}",
            checkpoints_seen + 1
        ));
    }

    Ok(Some(ZexCheckpoint {
        index: checkpoints_seen + 1,
        label,
        status,
        line: trimmed.to_string(),
        cycle_count,
    }))
}

fn is_zex_completion_line(line: &str) -> bool {
    line.trim().starts_with("Tests complete")
}

fn load_zex_binary(suite: ZexSuite) -> Vec<u8> {
    let path = match find_zex_binary(suite.binary_name()) {
        Ok(path) => path,
        Err(message) => panic!("{message}"),
    };

    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => panic!("failed to read {}: {error}", path.display()),
    };
    assert_eq!(
        labels_in_binary(&bytes).len(),
        ZEX_CHECKPOINT_COUNT,
        "{} does not list the expected number of tests",
        path.display()
    );
    bytes
}

fn zex_checkpoint_target_from_env(suite: ZexSuite) -> usize {
    let raw = std::env::var(ZEX_CHECKPOINT_ENV).unwrap_or_else(|error| {
        panic!(
            "{} checkpoint selection unavailable ({error}); set {} to a value from 1 to {}",
            suite.display_name(),
            ZEX_CHECKPOINT_ENV,
            ZEX_CHECKPOINT_COUNT
        )
    });

    let parsed = match raw.parse::<usize>() {
        Ok(value) => value,
        Err(error) => panic!(
            "failed to parse {}='{}' as checkpoint index: {error}",
            ZEX_CHECKPOINT_ENV, raw
        ),
    };

    assert!(
        (1..=ZEX_CHECKPOINT_COUNT).contains(&parsed),
        "{} must be between 1 and {}",
        ZEX_CHECKPOINT_ENV,
        ZEX_CHECKPOINT_COUNT
    );

    parsed
}

fn default_zex_snapshot_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/zex-snapshots")
        .to_path_buf()
}

fn zex_snapshot_dir() -> PathBuf {
    match std::env::var_os(ZEX_SNAPSHOT_DIR_ENV) {
        Some(path) => PathBuf::from(path),
        None => default_zex_snapshot_dir(),
    }
}

fn zex_snapshot_path(snapshot_dir: &Path, suite: ZexSuite, checkpoint_index: usize) -> PathBuf {
    snapshot_dir
        .join(suite.binary_name())
        .join(format!("checkpoint-{checkpoint_index:02}.bin"))
}

fn save_zex_snapshot(
    snapshot_dir: &Path,
    suite: ZexSuite,
    state: &ZexHarnessState,
    checkpoint_index: usize,
) -> Result<(), String> {
    let path = zex_snapshot_path(snapshot_dir, suite, checkpoint_index);
    let metadata = ZexHarnessSnapshot {
        version: ZEX_SNAPSHOT_VERSION,
        source_com: state.source_com.clone(),
        suite,
        checkpoint_index,
        cycle_count: state.cycle_count,
        checkpoints: state.checkpoints.clone(),
        z80: state.z80.clone(),
    };
    let metadata_bytes = serde_json::to_vec(&metadata).map_err(|error| {
        format!(
            "failed to encode {} snapshot metadata: {error}",
            suite.display_name()
        )
    })?;
    let metadata_len = u32::try_from(metadata_bytes.len()).map_err(|_| {
        format!(
            "{} snapshot metadata exceeded u32 length",
            suite.display_name()
        )
    })?;

    let parent = match path.parent() {
        Some(parent) => parent,
        None => {
            return Err(format!(
                "failed to resolve parent directory for snapshot path {}",
                path.display()
            ));
        }
    };
    std::fs::create_dir_all(parent).map_err(|error| {
        format!(
            "failed to create {} snapshot directory {}: {error}",
            suite.display_name(),
            parent.display()
        )
    })?;

    let mut bytes = Vec::with_capacity(
        ZEX_SNAPSHOT_MAGIC.len() + 4 + metadata_bytes.len() + state.mem.mem.len(),
    );
    bytes.extend_from_slice(ZEX_SNAPSHOT_MAGIC);
    bytes.extend_from_slice(&metadata_len.to_le_bytes());
    bytes.extend_from_slice(&metadata_bytes);
    bytes.extend_from_slice(&state.mem.mem);

    std::fs::write(&path, bytes).map_err(|error| {
        format!(
            "failed to write {} snapshot {}: {error}",
            suite.display_name(),
            path.display()
        )
    })
}

fn load_zex_snapshot(
    path: &Path,
    suite: ZexSuite,
    com_data: &[u8],
) -> Result<ZexHarnessState, String> {
    let bytes = std::fs::read(path).map_err(|error| {
        format!(
            "failed to read {} snapshot {}: {error}",
            suite.display_name(),
            path.display()
        )
    })?;

    let minimum_len = ZEX_SNAPSHOT_MAGIC.len() + 4 + 65_536;
    if bytes.len() < minimum_len {
        return Err(format!(
            "{} snapshot {} is truncated",
            suite.display_name(),
            path.display()
        ));
    }

    if &bytes[..ZEX_SNAPSHOT_MAGIC.len()] != ZEX_SNAPSHOT_MAGIC {
        return Err(format!(
            "{} snapshot {} has an invalid header",
            suite.display_name(),
            path.display()
        ));
    }

    let metadata_len_offset = ZEX_SNAPSHOT_MAGIC.len();
    let metadata_len_end = metadata_len_offset + 4;
    let metadata_len = u32::from_le_bytes([
        bytes[metadata_len_offset],
        bytes[metadata_len_offset + 1],
        bytes[metadata_len_offset + 2],
        bytes[metadata_len_offset + 3],
    ]) as usize;
    let metadata_start = metadata_len_end;
    let metadata_end = metadata_start + metadata_len;

    if bytes.len() < metadata_end + 65_536 {
        return Err(format!(
            "{} snapshot {} is truncated after metadata",
            suite.display_name(),
            path.display()
        ));
    }

    let mut metadata: ZexHarnessSnapshot =
        serde_json::from_slice(&bytes[metadata_start..metadata_end]).map_err(|error| {
            format!(
                "failed to decode {} snapshot metadata from {}: {error}",
                suite.display_name(),
                path.display()
            )
        })?;

    if metadata.version != ZEX_SNAPSHOT_VERSION {
        return Err(format!(
            "{} snapshot {} has version {} instead of {}",
            suite.display_name(),
            path.display(),
            metadata.version,
            ZEX_SNAPSHOT_VERSION
        ));
    }
    if metadata.source_com != com_data {
        return Err(format!(
            "{} snapshot {} belongs to a different COM binary; rebuild checkpoints in a fresh snapshot directory",
            suite.display_name(),
            path.display()
        ));
    }
    if metadata.suite != suite {
        return Err(format!(
            "{} snapshot {} is tagged for {:?}",
            suite.display_name(),
            path.display(),
            metadata.suite
        ));
    }
    if metadata.checkpoint_index != metadata.checkpoints.len() {
        return Err(format!(
            "{} snapshot {} has checkpoint count {} but index {}",
            suite.display_name(),
            path.display(),
            metadata.checkpoints.len(),
            metadata.checkpoint_index
        ));
    }
    metadata.z80.rehydrate_walker_sequence();

    let memory_bytes = &bytes[metadata_end..metadata_end + 65_536];
    let mut mem = [0u8; 65_536];
    mem.copy_from_slice(memory_bytes);

    // A snapshot is usually saved during the print call that ended the line. That
    // call has been handled, so don't print its text again.
    let bdos_call_active = at_bdos_fetch(&metadata.z80);

    Ok(ZexHarnessState {
        source_com: metadata.source_com,
        mem: CpmMemory { mem },
        z80: metadata.z80,
        console: ZexConsole::default(),
        checkpoints: metadata.checkpoints,
        cycle_count: metadata.cycle_count,
        bdos_call_active,
        last_line: None,
    })
}

fn load_best_zex_snapshot(
    snapshot_dir: &Path,
    suite: ZexSuite,
    target_checkpoint: usize,
    com_data: &[u8],
) -> Result<Option<(usize, ZexHarnessState)>, String> {
    for checkpoint_index in (1..=target_checkpoint).rev() {
        let path = zex_snapshot_path(snapshot_dir, suite, checkpoint_index);
        if path.exists() {
            let state = load_zex_snapshot(&path, suite, com_data)?;
            return Ok(Some((checkpoint_index, state)));
        }
    }

    Ok(None)
}

fn assert_full_zex_success(suite: ZexSuite, result: &ZexRunResult) {
    assert!(
        result.resumed_from_checkpoint.is_none(),
        "full ZEX validation must start from cold boot"
    );
    let tests_ok = result
        .checkpoints
        .iter()
        .filter(|checkpoint| checkpoint.status == ZexCheckpointStatus::Ok)
        .count();
    let tests_fail = result
        .checkpoints
        .iter()
        .filter(|checkpoint| checkpoint.status == ZexCheckpointStatus::Error)
        .count();

    eprintln!(
        "{}: {} checkpoints, {} OK, {} ERROR",
        suite.display_name(),
        result.checkpoints.len(),
        tests_ok,
        tests_fail
    );

    assert!(
        !result.timed_out,
        "{} timed out after {} cycles; last line: {:?}\n{}",
        suite.display_name(),
        result.cycle_count,
        result.last_line,
        result.output
    );
    assert!(
        result.completed,
        "{} did not report completion; last line: {:?}\n{}",
        suite.display_name(),
        result.last_line,
        result.output
    );
    assert_eq!(
        result.checkpoints.len(),
        ZEX_CHECKPOINT_COUNT,
        "{} reported {} checkpoints instead of {}",
        suite.display_name(),
        result.checkpoints.len(),
        ZEX_CHECKPOINT_COUNT
    );
    assert_eq!(
        tests_fail,
        0,
        "{} had {} failures; last failing checkpoint: {:?}\n{}",
        suite.display_name(),
        tests_fail,
        result
            .checkpoints
            .iter()
            .rev()
            .find(|checkpoint| checkpoint.status == ZexCheckpointStatus::Error),
        result.output
    );
}

fn assert_checkpoint_target_hit(suite: ZexSuite, result: &ZexRunResult, target: usize) {
    let checkpoint = match result.checkpoints.last() {
        Some(checkpoint) => checkpoint,
        None => panic!("{} produced no checkpoints", suite.display_name()),
    };

    if let Some(resumed_from_checkpoint) = result.resumed_from_checkpoint {
        eprintln!(
            "{} resumed from snapshot after checkpoint {}",
            suite.display_name(),
            resumed_from_checkpoint
        );
    }

    assert!(
        result.stopped_at_requested_checkpoint,
        "{} did not stop at checkpoint {}; got {} checkpoints\n{}",
        suite.display_name(),
        target,
        result.checkpoints.len(),
        result.output
    );
    assert_eq!(
        checkpoint.index,
        target,
        "{} stopped at checkpoint {} instead of {}",
        suite.display_name(),
        checkpoint.index,
        target
    );
    assert_eq!(
        checkpoint.label,
        result.expected_labels[target - 1],
        "{} checkpoint {} label mismatch",
        suite.display_name(),
        target
    );
    assert_eq!(
        checkpoint.status,
        ZexCheckpointStatus::Ok,
        "{} checkpoint {} failed: {}",
        suite.display_name(),
        target,
        checkpoint.line
    );
}

fn run_zex_suite(suite: ZexSuite, options: ZexRunOptions) -> ZexRunResult {
    let com_data = load_zex_binary(suite);
    let options = ZexRunOptions {
        snapshot_dir: Some(options.snapshot_dir.unwrap_or_else(zex_snapshot_dir)),
        ..options
    };
    run_zex(suite, &com_data, options)
}

/// Minimal CP/M memory: 64K flat, .COM loaded at $0100.
#[derive(Clone)]
struct CpmMemory {
    mem: [u8; 65536],
}

impl CpmMemory {
    fn new(com: &[u8]) -> Self {
        let mut mem = [0u8; 65536];
        // Load .COM at $0100
        let end = (0x0100 + com.len()).min(65536);
        mem[0x0100..end].copy_from_slice(&com[..end - 0x0100]);
        // Put RET at $0005 (BDOS entry) — we trap before it executes
        mem[0x0005] = 0xC9; // RET
        // Put HALT at $0000 (warm boot) — we trap this
        mem[0x0000] = 0x76; // HALT
        Self { mem }
    }

    fn read(&self, addr: u16) -> u8 {
        self.mem[addr as usize]
    }

    fn write(&mut self, addr: u16, val: u8) {
        self.mem[addr as usize] = val;
    }
}

/// Is the CPU fetching the opcode at the BDOS entry point?
fn at_bdos_fetch(z80: &Z80) -> bool {
    z80.m1 && z80.addr == 0x0005
}

/// Run a ZEX .COM file, returning the console output and completion status.
fn run_zex(suite: ZexSuite, com_data: &[u8], options: ZexRunOptions) -> ZexRunResult {
    let expected_labels = labels_in_binary(com_data);
    let mut resumed_from_checkpoint = None;
    // A complete validation must execute every checkpoint in this run.
    // Resuming is only a targeted debugging convenience, never a full-suite gate.
    let mut state = if let (Some(snapshot_dir), Some(target)) = (
        options.snapshot_dir.as_deref(),
        options.stop_after_checkpoint,
    ) {
        match load_best_zex_snapshot(snapshot_dir, suite, target.saturating_sub(1), com_data) {
            Ok(Some((checkpoint_index, state))) => {
                resumed_from_checkpoint = Some(checkpoint_index);
                eprintln!(
                    "Resuming {} from snapshot after checkpoint {}",
                    suite.display_name(),
                    checkpoint_index
                );
                state
            }
            Ok(None) => ZexHarnessState::cold_boot(com_data),
            Err(message) => panic!("{message}"),
        }
    } else {
        ZexHarnessState::cold_boot(com_data)
    };
    let mut completed = false;
    let mut timed_out = false;
    let mut checkpoint_snapshot_pending = None;
    let mut stopped_at_requested_checkpoint = false;

    let max_cycles: u64 = 500_000_000_000; // Safety limit

    loop {
        state.z80.tick();
        state.cycle_count += 1;

        // Handle bus: memory read/write
        if state.z80.mreq && state.z80.rd {
            state.z80.data_in = state.mem.read(state.z80.addr);
        } else if state.z80.mreq && state.z80.wr {
            state.mem.write(state.z80.addr, state.z80.data);
        } else if state.z80.iorq && state.z80.m1 {
            // Interrupt ack (shouldn't happen — no interrupts)
            state.z80.data_in = 0xFF;
        }

        // Check for BDOS call: handle it once when the M1 fetch at $0005 begins.
        let at_bdos_fetch = at_bdos_fetch(&state.z80);
        if at_bdos_fetch && !state.bdos_call_active {
            state.bdos_call_active = true;
            let func = state.z80.regs.bc & 0xFF; // C register = BDOS function
            match func as u8 {
                2 => {
                    // Print character (E register)
                    let ch = (state.z80.regs.de & 0xFF) as u8 as char;
                    state.console.push_char(ch);
                    eprint!("{ch}");
                }
                9 => {
                    // Print string (DE = address, '$' terminated)
                    let mut addr = state.z80.regs.de;
                    loop {
                        let ch = state.mem.read(addr);
                        if ch == b'$' {
                            break;
                        }
                        state.console.push_char(ch as char);
                        eprint!("{}", ch as char);
                        addr = addr.wrapping_add(1);
                    }
                }
                _ => {}
            }
            // The RET at $0005 will pop back to the caller
        } else if !at_bdos_fetch {
            state.bdos_call_active = false;
        }

        for line in state.console.drain_lines() {
            state.last_line = Some(line.clone());

            if is_zex_completion_line(&line) {
                completed = true;
            }

            match parse_checkpoint_line(
                &line,
                &expected_labels,
                state.checkpoints.len(),
                state.cycle_count,
            ) {
                Ok(Some(checkpoint)) => {
                    let checkpoint_index = checkpoint.index;
                    let checkpoint_failed = checkpoint.status == ZexCheckpointStatus::Error;
                    state.checkpoints.push(checkpoint);

                    if checkpoint_failed {
                        break;
                    }

                    checkpoint_snapshot_pending = Some(checkpoint_index);
                    if options.stop_after_checkpoint == Some(checkpoint_index) {
                        stopped_at_requested_checkpoint = true;
                    }
                }
                Ok(None) => {}
                Err(message) => panic!("{message}\nlast line: {line}"),
            }
        }

        if let Some(checkpoint_index) = checkpoint_snapshot_pending
            && state.z80.instruction_complete()
        {
            if let Some(snapshot_dir) = options.snapshot_dir.as_deref()
                && let Err(message) =
                    save_zex_snapshot(snapshot_dir, suite, &state, checkpoint_index)
            {
                panic!("{message}");
            }
            checkpoint_snapshot_pending = None;

            if stopped_at_requested_checkpoint {
                eprintln!("\nZEX checkpoint stop after {} cycles", state.cycle_count);
                break;
            }
        }

        if state
            .checkpoints
            .last()
            .is_some_and(|checkpoint| checkpoint.status == ZexCheckpointStatus::Error)
        {
            eprintln!("\nZEX failed after {} cycles", state.cycle_count);
            break;
        }

        if completed && checkpoint_snapshot_pending.is_none() {
            eprintln!("\nZEX complete after {} cycles", state.cycle_count);
            break;
        }

        if state.z80.halt && checkpoint_snapshot_pending.is_none() {
            eprintln!("\nZEX complete after {} cycles", state.cycle_count);
            break;
        }

        if state.cycle_count > max_cycles {
            timed_out = true;
            eprintln!("\nZEX timed out after {} cycles", state.cycle_count);
            break;
        }
    }

    state.console.finish_line();
    for line in state.console.drain_lines() {
        state.last_line = Some(line.clone());
        if is_zex_completion_line(&line) {
            completed = true;
        }
        match parse_checkpoint_line(
            &line,
            &expected_labels,
            state.checkpoints.len(),
            state.cycle_count,
        ) {
            Ok(Some(checkpoint)) => state.checkpoints.push(checkpoint),
            Ok(None) => {}
            Err(message) => panic!("{message}\nlast line: {line}"),
        }
    }

    ZexRunResult {
        output: state.console.output,
        completed,
        timed_out,
        cycle_count: state.cycle_count,
        stopped_at_requested_checkpoint,
        resumed_from_checkpoint,
        checkpoints: state.checkpoints,
        expected_labels,
        last_line: state.last_line,
    }
}

#[test]
#[ignore = "FIXTURE: requires local ZEX corpus and runs for minutes"]
fn run_zexdoc() {
    let result = run_zex_suite(ZexSuite::Doc, ZexRunOptions::default());
    assert_full_zex_success(ZexSuite::Doc, &result);
}

#[test]
#[ignore = "FIXTURE: requires local ZEX corpus and runs for minutes"]
fn run_zexall() {
    let result = run_zex_suite(ZexSuite::All, ZexRunOptions::default());
    assert_full_zex_success(ZexSuite::All, &result);
}

#[test]
#[ignore = "FIXTURE: requires local ZEX corpus and EMU198X_ZEX_CHECKPOINT to target one checkpoint"]
fn run_zexdoc_checkpoint() {
    let target = zex_checkpoint_target_from_env(ZexSuite::Doc);

    let result = run_zex_suite(
        ZexSuite::Doc,
        ZexRunOptions {
            stop_after_checkpoint: Some(target),
            ..ZexRunOptions::default()
        },
    );
    assert_checkpoint_target_hit(ZexSuite::Doc, &result, target);
}

#[test]
#[ignore = "FIXTURE: requires local ZEX corpus and EMU198X_ZEX_CHECKPOINT to target one checkpoint"]
fn run_zexall_checkpoint() {
    let target = zex_checkpoint_target_from_env(ZexSuite::All);

    let result = run_zex_suite(
        ZexSuite::All,
        ZexRunOptions {
            stop_after_checkpoint: Some(target),
            ..ZexRunOptions::default()
        },
    );
    assert_checkpoint_target_hit(ZexSuite::All, &result, target);
}

fn made_up_labels() -> Vec<String> {
    ["first <x,y>", "second", "third (1)"]
        .map(String::from)
        .to_vec()
}

/// A .COM image holding only a test table and the given names.
fn com_with_tests(names: &[&str]) -> Vec<u8> {
    let table = ZEX_TEST_TABLE - 0x0100;
    let mut com = vec![0; table + names.len() * 2 + 2];
    for (index, name) in names.iter().enumerate() {
        let address = (0x0100 + com.len()) as u16;
        com[table + index * 2..][..2].copy_from_slice(&address.to_le_bytes());
        com.extend_from_slice(&[0; ZEX_TEST_NAME_OFFSET]);
        com.extend_from_slice(name.as_bytes());
        com.push(b'$');
    }
    com
}

#[test]
fn labels_are_read_from_the_binary_in_order() {
    let com = com_with_tests(&["first <x,y>....", "second.........", "third (1)......"]);
    assert_eq!(labels_in_binary(&com), made_up_labels());
    assert!(labels_in_binary(&[0x76]).is_empty());
    // A table that runs off the end of the file stops there.
    assert_eq!(labels_in_binary(&com[..com.len() - 1]).len(), 2);
}

#[test]
fn checkpoint_label_comes_from_the_printed_line() {
    let checkpoint = parse_checkpoint_line("second.....  OK", &made_up_labels(), 1, 12_345)
        .expect("checkpoint line should parse")
        .expect("checkpoint line should produce a checkpoint");

    assert_eq!(checkpoint.index, 2);
    assert_eq!(checkpoint.label, "second");
    assert_eq!(checkpoint.status, ZexCheckpointStatus::Ok);
    assert_eq!(checkpoint.cycle_count, 12_345);
}

#[test]
fn error_line_is_a_failed_checkpoint() {
    let line = "first <x,y>....  ERROR **** crc expected:01234567 found:89abcdef";
    let checkpoint = parse_checkpoint_line(line, &made_up_labels(), 0, 1)
        .expect("error line should parse")
        .expect("error line should produce a checkpoint");
    assert_eq!(checkpoint.label, "first <x,y>");
    assert_eq!(checkpoint.status, ZexCheckpointStatus::Error);
    assert_eq!(checkpoint.line, line);
}

#[test]
fn checkpoint_out_of_order_or_garbled_is_rejected() {
    for line in ["third (1)..  OK", "first <x,y>..  OK", "secomd..  OK", "OK"] {
        let error = parse_checkpoint_line(line, &made_up_labels(), 1, 1)
            .expect_err("only the second label is due");
        assert!(error.contains("checkpoint 2"), "{error}");
    }
}

#[test]
fn console_capture_splits_crlf_lines() {
    let mut console = ZexConsole::default();
    console.push_text("one\r\ntwo\n\rthree");
    console.finish_line();

    assert_eq!(console.drain_lines(), vec!["one", "two", "three"]);
}

#[test]
fn tests_complete_line_is_treated_as_completion() {
    assert!(is_zex_completion_line("Tests complete"));
    assert!(is_zex_completion_line("Tests complete  OK"));
    assert!(!is_zex_completion_line("second.....  OK"));
}

#[test]
fn extra_output_after_final_checkpoint_is_ignored() {
    assert!(
        parse_checkpoint_line("  OK", &made_up_labels(), 3, 99)
            .expect("extra line should not error")
            .is_none()
    );
}

fn unique_test_snapshot_dir(test_name: &str) -> PathBuf {
    let now = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos(),
        Err(error) => panic!("system clock is before UNIX_EPOCH: {error}"),
    };

    std::env::temp_dir().join(format!(
        "emu198x-zex-{test_name}-{}-{now}",
        std::process::id()
    ))
}

fn ok_checkpoint(index: usize, cycle_count: u64) -> ZexCheckpoint {
    ZexCheckpoint {
        index,
        label: format!("test {index}"),
        status: ZexCheckpointStatus::Ok,
        line: format!("test {index}....  OK"),
        cycle_count,
    }
}

#[test]
fn zex_snapshot_roundtrip_restores_harness_state() {
    let snapshot_dir = unique_test_snapshot_dir("roundtrip");
    let mut state = ZexHarnessState::cold_boot(&[0x00, 0x76]);
    state.mem.write(0x2345, 0xA5);
    state.z80.regs.pc = 0x3456;
    state.z80.regs.sp = 0x4567;
    state.z80.regs.set_a(0x89);
    state.cycle_count = 98_765;
    state.checkpoints.push(ok_checkpoint(1, state.cycle_count));

    if let Err(message) = save_zex_snapshot(&snapshot_dir, ZexSuite::Doc, &state, 1) {
        panic!("{message}");
    }

    let snapshot_path = zex_snapshot_path(&snapshot_dir, ZexSuite::Doc, 1);
    let restored = match load_zex_snapshot(&snapshot_path, ZexSuite::Doc, &[0x00, 0x76]) {
        Ok(restored) => restored,
        Err(message) => panic!("{message}"),
    };

    assert_eq!(restored.mem.read(0x2345), 0xA5);
    assert_eq!(restored.z80.regs.pc, 0x3456);
    assert_eq!(restored.z80.regs.sp, 0x4567);
    assert_eq!(restored.z80.regs.a(), 0x89);
    assert_eq!(restored.cycle_count, 98_765);
    assert_eq!(restored.checkpoints.len(), 1);
    assert_eq!(restored.checkpoints[0].label, "test 1");
    assert!(restored.console.output.is_empty());
    assert!(!restored.bdos_call_active);

    let _ = std::fs::remove_dir_all(snapshot_dir);
}

#[test]
fn zex_snapshot_loader_prefers_highest_cached_checkpoint_below_target() {
    let snapshot_dir = unique_test_snapshot_dir("best");

    let mut checkpoint_1 = ZexHarnessState::cold_boot(&[0x00, 0x76]);
    checkpoint_1.cycle_count = 1_000;
    checkpoint_1
        .checkpoints
        .push(ok_checkpoint(1, checkpoint_1.cycle_count));
    if let Err(message) = save_zex_snapshot(&snapshot_dir, ZexSuite::Doc, &checkpoint_1, 1) {
        panic!("{message}");
    }

    let mut checkpoint_3 = ZexHarnessState::cold_boot(&[0x00, 0x76]);
    checkpoint_3.cycle_count = 3_000;
    checkpoint_3.checkpoints.push(ok_checkpoint(1, 1_000));
    checkpoint_3.checkpoints.push(ok_checkpoint(2, 2_000));
    checkpoint_3.checkpoints.push(ok_checkpoint(3, 3_000));
    checkpoint_3.z80.regs.pc = 0x9999;
    if let Err(message) = save_zex_snapshot(&snapshot_dir, ZexSuite::Doc, &checkpoint_3, 3) {
        panic!("{message}");
    }

    let (checkpoint_index, restored) =
        match load_best_zex_snapshot(&snapshot_dir, ZexSuite::Doc, 4, &[0x00, 0x76]) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => panic!("expected a cached snapshot"),
            Err(message) => panic!("{message}"),
        };

    assert_eq!(checkpoint_index, 3);
    assert_eq!(restored.cycle_count, 3_000);
    assert_eq!(restored.checkpoints.len(), 3);
    assert_eq!(restored.z80.regs.pc, 0x9999);

    let _ = std::fs::remove_dir_all(snapshot_dir);
}

#[test]
fn explicit_checkpoint_runs_require_selection() {
    for test in ["run_zexdoc_checkpoint", "run_zexall_checkpoint"] {
        let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--ignored", "--exact", test, "--nocapture"])
            .env_remove(ZEX_CHECKPOINT_ENV)
            .env_remove("EMU198X_STRICT_FIXTURES")
            .output()
            .expect("run explicit checkpoint test");
        assert!(
            !output.status.success(),
            "{test} silently skipped missing selection"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(ZEX_CHECKPOINT_ENV), "{stderr}");
        assert!(stderr.contains("1 to 67"), "{stderr}");
    }
}

#[test]
fn full_zex_run_ignores_previously_passed_checkpoints() {
    let snapshot_dir = unique_test_snapshot_dir("full-cold-boot");
    let com = [0x76]; // HALT cannot pass any ZEX checkpoints.
    let mut state = ZexHarnessState::cold_boot(&com);
    // A cached machine poised to print completion with 67 inherited OKs.
    let print_completion = [0x0e, 9, 0x11, 0x09, 0x01, 0xcd, 5, 0, 0x76];
    for (offset, byte) in print_completion
        .iter()
        .chain(b"Tests complete\r\n$")
        .enumerate()
    {
        state.mem.write(0x0100 + offset as u16, *byte);
    }
    state.cycle_count = 1_000;
    state.checkpoints = (1..=67).map(|index| ok_checkpoint(index, 1_000)).collect();
    save_zex_snapshot(&snapshot_dir, ZexSuite::Doc, &state, 67)
        .expect("save synthetic completed prefix");
    let result = run_zex(
        ZexSuite::Doc,
        &com,
        ZexRunOptions {
            snapshot_dir: Some(snapshot_dir.clone()),
            ..ZexRunOptions::default()
        },
    );
    let _ = std::fs::remove_dir_all(snapshot_dir);
    assert_eq!(result.resumed_from_checkpoint, None);
    assert!(result.checkpoints.is_empty());
    assert!(!result.completed);
    assert!(result.cycle_count < 1_000);
}

/// Resuming between two tests must not repeat the first one's verdict.
#[test]
fn resumed_run_does_not_repeat_the_last_print_call() {
    let snapshot_dir = unique_test_snapshot_dir("resume-print");
    // Two calls to print the string at DE, then HALT.
    let mut com = com_with_tests(&["first", "second"]);
    let texts = 0x0100 + com.len() as u16;
    let one = b"first...  OK\r\n$";
    com.extend_from_slice(one);
    com.extend_from_slice(b"second...  OK\r\n$");
    let [low, high] = texts.to_le_bytes();
    let [next_low, next_high] = (texts + one.len() as u16).to_le_bytes();
    let program = [
        0x0E, 9, 0x11, low, high, 0xCD, 5, 0, 0x11, next_low, next_high, 0xCD, 5, 0, 0x76,
    ];
    com[..program.len()].copy_from_slice(&program);

    let run_to = |target| {
        run_zex(
            ZexSuite::Doc,
            &com,
            ZexRunOptions {
                stop_after_checkpoint: Some(target),
                snapshot_dir: Some(snapshot_dir.clone()),
            },
        )
    };
    let first = run_to(1);
    let second = run_to(2);
    let _ = std::fs::remove_dir_all(&snapshot_dir);

    assert_checkpoint_target_hit(ZexSuite::Doc, &first, 1);
    assert_checkpoint_target_hit(ZexSuite::Doc, &second, 2);
    assert_eq!(second.resumed_from_checkpoint, Some(1));
    assert_eq!(second.output, "second...  OK\r\n");
}

#[test]
fn zex_snapshot_requires_the_original_com_bytes() {
    let snapshot_dir = unique_test_snapshot_dir("binary-identity");
    let com = [0x00, 0x76];
    let mut state = ZexHarnessState::cold_boot(&com);
    state.checkpoints.push(ok_checkpoint(1, 100));
    // Running programs can change their loaded RAM; identity is the original input.
    state.mem.write(0x0100, 0xff);
    save_zex_snapshot(&snapshot_dir, ZexSuite::Doc, &state, 1).expect("save fixture");
    let path = zex_snapshot_path(&snapshot_dir, ZexSuite::Doc, 1);
    let matching = load_zex_snapshot(&path, ZexSuite::Doc, &com).expect("same binary resumes");
    assert_eq!(matching.mem.read(0x0100), 0xff);
    let changed = load_best_zex_snapshot(&snapshot_dir, ZexSuite::Doc, 2, &[0x00, 0x77]);
    let _ = std::fs::remove_dir_all(snapshot_dir);
    assert!(matches!(changed, Err(message) if message.contains("different COM binary")));
}

#[test]
fn legacy_zex_snapshot_without_binary_identity_is_rejected() {
    let snapshot_dir = unique_test_snapshot_dir("legacy-identity");
    let com = [0x76];
    let mut state = ZexHarnessState::cold_boot(&com);
    state.checkpoints.push(ok_checkpoint(1, 100));
    save_zex_snapshot(&snapshot_dir, ZexSuite::Doc, &state, 1).expect("save fixture");
    let path = zex_snapshot_path(&snapshot_dir, ZexSuite::Doc, 1);
    let bytes = std::fs::read(&path).expect("read fixture");
    let metadata_len = u32::from_le_bytes(bytes[8..12].try_into().expect("length header")) as usize;
    let mut metadata: serde_json::Value =
        serde_json::from_slice(&bytes[12..12 + metadata_len]).expect("metadata JSON");
    metadata["version"] = 1.into();
    metadata
        .as_object_mut()
        .expect("metadata object")
        .remove("source_com");
    let encoded = serde_json::to_vec(&metadata).expect("encode legacy metadata");
    let mut legacy = ZEX_SNAPSHOT_MAGIC.to_vec();
    legacy.extend_from_slice(&(encoded.len() as u32).to_le_bytes());
    legacy.extend_from_slice(&encoded);
    legacy.extend_from_slice(&bytes[12 + metadata_len..]);
    std::fs::write(&path, legacy).expect("write legacy snapshot");
    let result = load_zex_snapshot(&path, ZexSuite::Doc, &com);
    let _ = std::fs::remove_dir_all(snapshot_dir);
    assert!(matches!(result, Err(message) if message.contains("version 1 instead of 2")));
}
