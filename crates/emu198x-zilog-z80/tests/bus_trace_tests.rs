//! The bus, T-state by T-state, against Tom Harte's Z80 single-step tests.
//!
//! Each case lists one row per T-state: an address, sometimes a data byte, and
//! which of RD, WR, MREQ and IORQ are active (`"rwmi"`, with `-` for inactive).
//! This runs the CPU, records its pins on every half-cycle, reduces the
//! recording to rows of the same shape and compares them one by one.
//!
//! ## What the rows mean
//!
//! Every one of the 1,604,000 cases uses the same few patterns. Real pin edges
//! are from the timing diagrams in Zilog's *Z80 CPU User Manual* (UM0080);
//! `a` and `b` are the first and second halves of a T-state.
//!
//! | cycle | request pin really low | row with strobes | row with data |
//! |---|---|---|---|
//! | opcode fetch | MREQ T1b–T2b | T2 | T3 |
//! | memory read | MREQ T1b–T3a | T2 | T3 |
//! | memory write | MREQ T1b–T3a, WR T2b–T3a | T2 | T2 |
//! | I/O read | IORQ T2a–T3a, with TW between | TW | T3 |
//! | I/O write | IORQ T2a–T3a, with TW between | TW | TW |
//!
//! No single half of the T-state gives that table. Sampling the first half
//! would show MREQ in T3 of a memory read; sampling the second would show it in
//! T1. Both would show the refresh MREQ, or a second strobe row, that the
//! corpus never has. The rows are a summary of whole T-states, and one rule
//! turns pins into rows for all five kinds of cycle:
//!
//! - The strobes appear in the **last T-state that MREQ or IORQ is low all the
//!   way through**, with RD or WR as they stand in its second half. (WR falls
//!   halfway through T2 of a memory write, so the first half would miss it.)
//! - Read data appears in the **T-state in which RD is released**, which is when
//!   the CPU takes the byte: T3 rising for an opcode, T3 falling otherwise.
//! - Write data appears in the same row as the strobes.
//! - The address holds for the whole T-state. It is the refresh address (I and
//!   R) for T3 and T4 of a fetch, and otherwise stays at its last value through
//!   internal T-states.
//!
//! ## What is compared
//!
//! In every T-state: the address, in both halves; which of RD, WR, MREQ and
//! IORQ the row shows, including that idle rows are idle; and the data byte
//! where the row has one. RD or WR low without exactly one of MREQ and IORQ,
//! and an access too short to fill a T-state, also fail.
//!
//! Memory and ports are filled from the case's `ram` and `ports`, never from its
//! `cycles`. Read data is offered only while RD is low, and its complement at
//! all other times, so the final registers, which are also compared, show that
//! the CPU took the byte while the access was active.
//!
//! ## What is not compared
//!
//! - Which half of a T-state a strobe starts or ends in, beyond what the rule
//!   above needs. The corpus doesn't record it; `bus_pin_waveform.rs` does.
//! - MREQ during refresh, which the corpus leaves out. It is ignored only while
//!   it is low for less than a whole T-state and without RD or WR.
//! - M1, RFSH, HALT, WAIT and BUSRQ/BUSAK, which the corpus has no column for,
//!   and interrupts, which it never raises.
//! - The CPU's data output in rows where the corpus gives no byte.
//!
//! ```sh
//! EMU198X_Z80_TOM_HARTE_DIR=... cargo test --release --test bus_trace_tests -- --ignored --nocapture
//! ```

mod support;

use emu198x_zilog_z80::Z80;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::find_tom_harte_z80_dir;
use support::harte::{TestCase, check_z80, opcode_files, parse_opcode_tests, setup_z80};

/// The pins as they stand for one half-cycle.
#[derive(Clone, Copy)]
struct Half {
    addr: u16,
    mreq: bool,
    iorq: bool,
    rd: bool,
    wr: bool,
    /// The byte on the bus: the CPU's when writing, the test's when reading.
    data: u8,
}

impl Half {
    fn requesting(&self) -> bool {
        self.mreq || self.iorq
    }

    /// The four strobes in the corpus's notation.
    fn strobes(&self) -> String {
        [
            (self.rd, 'r'),
            (self.wr, 'w'),
            (self.mreq, 'm'),
            (self.iorq, 'i'),
        ]
        .map(|(active, name)| if active { name } else { '-' })
        .iter()
        .collect()
    }
}

/// One T-state of the CPU's bus activity, in the corpus's terms.
struct Row {
    addr: [u16; 2],
    data: Option<u8>,
    strobes: String,
}

/// Run one case, recording the pins after every half-cycle.
///
/// Returns the recording and any difference in the final registers and memory.
fn record(test: &TestCase) -> (Vec<Half>, Vec<String>) {
    let mut z80 = Z80::new();
    setup_z80(&mut z80, &test.initial);
    let mut ram = test.initial.ram.clone();
    let mut served = 0;
    let mut problems = Vec::new();
    let mut halves = Vec::with_capacity(test.cycles.len() * 2);

    for _ in 0..test.cycles.len() * 2 {
        z80.tick();
        let mut data = z80.data;
        if z80.rd {
            let source = if z80.iorq {
                test.ports
                    .iter()
                    .find(|port| port.0 == z80.addr && port.2 == "r")
                    .map(|port| port.1)
            } else {
                read(&ram, z80.addr)
            };
            data = source.unwrap_or_else(|| {
                problems.push(format!("read of {:04X}, which the case omits", z80.addr));
                0
            });
            served = data;
            z80.data_in = data;
        } else {
            // Make a byte taken outside the access show up as a wrong register.
            z80.data_in = !served;
        }
        if z80.wr && z80.mreq {
            match ram.iter_mut().find(|cell| cell.0 == z80.addr) {
                Some(cell) => cell.1 = z80.data,
                None => ram.push((z80.addr, z80.data)),
            }
        }
        halves.push(Half {
            addr: z80.addr,
            mreq: z80.mreq,
            iorq: z80.iorq,
            rd: z80.rd,
            wr: z80.wr,
            data,
        });
    }

    problems.dedup();
    if z80.instructions_retired() != 1 {
        problems.push(format!(
            "{} instructions finished, expected 1",
            z80.instructions_retired()
        ));
    }
    problems.extend(check_z80(&z80, &test.final_state, |addr| {
        read(&ram, addr).unwrap_or(0)
    }));
    (halves, problems)
}

fn read(ram: &[(u16, u8)], addr: u16) -> Option<u8> {
    ram.iter().find(|cell| cell.0 == addr).map(|cell| cell.1)
}

/// Reduce a recording to one row per T-state, by the rule in the module comment.
fn rows(halves: &[Half], problems: &mut Vec<String>) -> Vec<Row> {
    let mut rows: Vec<Row> = halves
        .as_chunks::<2>()
        .0
        .iter()
        .map(|t| Row {
            addr: [t[0].addr, t[1].addr],
            data: None,
            strobes: "----".to_string(),
        })
        .collect();

    for (at, half) in halves.iter().enumerate() {
        if (half.rd || half.wr) && (half.mreq == half.iorq || half.rd == half.wr) {
            let strobes = half.strobes();
            problems.push(format!("T{}: impossible strobes {strobes}", at / 2 + 1));
        }
    }

    let mut start = 0;
    while start < halves.len() {
        if !halves[start].requesting() {
            start += 1;
            continue;
        }
        let end = (start..halves.len())
            .find(|&at| !halves[at].requesting())
            .unwrap_or(halves.len());
        let access = &halves[start..end];
        let transfers = access.iter().any(|half| half.rd || half.wr);

        // The last T-state with both halves inside start..end.
        let whole = end / 2;
        if whole > start.div_ceil(2) {
            let held = whole - 1;
            let strobes = &halves[held * 2 + 1];
            rows[held].strobes = strobes.strobes();
            if strobes.wr {
                rows[held].data = Some(strobes.data);
                if access.iter().any(|h| h.wr && h.data != strobes.data) {
                    problems.push(format!("T{}: data changes during WR", held + 1));
                }
            }
        } else if transfers {
            problems.push(format!("T{}: access shorter than a T-state", start / 2 + 1));
        }

        if let Some(last) = access.iter().rposition(|half| half.rd) {
            let released = (start + last).div_ceil(2);
            match rows.get_mut(released) {
                Some(row) => row.data = Some(access[last].data),
                None => problems.push("RD still active when the case ends".to_string()),
            }
        }
        start = end;
    }
    rows
}

/// Compare a recording with the corpus rows.
fn compare(test: &TestCase, halves: &[Half]) -> Vec<String> {
    let mut problems = Vec::new();
    let rows = rows(halves, &mut problems);
    if rows.len() != test.cycles.len() {
        problems.push(format!(
            "{} T-states, expected {}",
            rows.len(),
            test.cycles.len()
        ));
    }
    for (at, (row, expected)) in rows.iter().zip(&test.cycles).enumerate() {
        let t = at + 1;
        if let Some(addr) = expected.0
            && row.addr != [addr; 2]
        {
            problems.push(format!(
                "T{t}: address {:04X}/{:04X}, expected {addr:04X}",
                row.addr[0], row.addr[1]
            ));
        }
        if row.strobes != expected.2 {
            problems.push(format!(
                "T{t}: strobes {}, expected {}",
                row.strobes, expected.2
            ));
        }
        if let Some(data) = expected.1
            && row.data != Some(data)
        {
            problems.push(format!("T{t}: data {:02X?}, expected {data:02X}", row.data));
        }
    }
    problems
}

fn run_case(test: &TestCase) -> Vec<String> {
    assert!(!test.cycles.is_empty(), "{}: no T-states", test.name);
    let (halves, state_problems) = record(test);
    let mut problems = compare(test, &halves);
    problems.extend(state_problems);
    problems
}

struct FileResult {
    name: String,
    cases: usize,
    failed: usize,
    examples: Vec<String>,
}

fn run_file(path: &Path) -> FileResult {
    let data = std::fs::read_to_string(path).expect("read opcode file");
    let tests = parse_opcode_tests(&data, path);
    let mut result = FileResult {
        name: path.display().to_string(),
        cases: tests.len(),
        failed: 0,
        examples: Vec::new(),
    };
    for test in &tests {
        let problems = run_case(test);
        if !problems.is_empty() {
            result.failed += 1;
            if result.examples.len() < 3 {
                result
                    .examples
                    .push(format!("{}: {}", test.name, problems.join("; ")));
            }
        }
    }
    result
}

/// Run every file in the folder, sharing them out between threads.
fn run_folder(folder: &Path) {
    let files = opcode_files(folder);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let next = AtomicUsize::new(0);
    let mut results: Vec<FileResult> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        done.push(run_file(path));
                    }
                    done
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("worker thread panicked"))
            .collect()
    });
    assert_eq!(results.len(), files.len(), "not every file was run");
    results.sort_by(|a, b| a.name.cmp(&b.name));

    let cases: usize = results.iter().map(|result| result.cases).sum();
    let failed: usize = results.iter().map(|result| result.failed).sum();
    for result in results.iter().filter(|result| result.failed > 0) {
        println!("{}: {} of {}", result.name, result.failed, result.cases);
        for example in &result.examples {
            println!("  {example}");
        }
    }
    println!(
        "Bus trace: {} of {cases} cases agree, {} files",
        cases - failed,
        files.len()
    );
    assert_eq!(failed, 0, "{failed} of {cases} bus traces disagree");
}

#[test]
#[ignore = "FIXTURE: requires local Tom Harte Z80 corpus"]
fn every_t_state_matches_the_corpus() {
    let folder = find_tom_harte_z80_dir().unwrap_or_else(|message| panic!("{message}"));
    run_folder(&folder);
}

#[test]
fn rejects_an_empty_corpus() {
    let folder = std::env::temp_dir().join(format!("emu198x-empty-bus-{}", std::process::id()));
    std::fs::create_dir(&folder).expect("create empty corpus folder");
    let result = std::panic::catch_unwind(|| run_folder(&folder));
    std::fs::remove_dir(&folder).expect("remove empty corpus folder");
    let panic = result.expect_err("an empty corpus must fail");
    let message = panic.downcast_ref::<String>().expect("panic message");
    assert!(message.contains("no opcode JSON files"), "{message}");
}

/// Build a case from the registers that matter; the rest start at zero.
fn case(
    initial: &[(&str, u16)],
    after: &[(&str, u16)],
    ram: &[(u16, u8)],
    ram_after: &[(u16, u8)],
    ports: &[(u16, u8, &str)],
    cycles: &[(u16, Option<u8>, &str)],
) -> TestCase {
    let mut start = serde_json::json!({
        "pc": 0, "sp": 0, "a": 0, "b": 0, "c": 0, "d": 0, "e": 0, "f": 0,
        "h": 0, "l": 0, "i": 0x3F, "r": 0, "wz": 0, "ix": 0, "iy": 0,
        "af_": 0, "bc_": 0, "de_": 0, "hl_": 0, "im": 0, "p": 0,
        "iff1": 0, "iff2": 0, "ram": ram
    });
    for &(name, value) in initial {
        start[name] = value.into();
    }
    let mut end = start.clone();
    for &(name, value) in after {
        end[name] = value.into();
    }
    end["ram"] = serde_json::json!(ram_after);
    serde_json::from_value(serde_json::json!({
        "name": "made up", "initial": start, "final": end,
        "ports": ports, "cycles": cycles
    }))
    .expect("made-up case")
}

/// `LD A,(HL)` at $8000, reading $5A from $9123.
fn memory_read() -> TestCase {
    let ram = [(0x8000, 0x7E), (0x9123, 0x5A)];
    case(
        &[("pc", 0x8000), ("h", 0x91), ("l", 0x23)],
        &[("pc", 0x8001), ("a", 0x5A), ("r", 1)],
        &ram,
        &ram,
        &[],
        &[
            (0x8000, None, "----"),
            (0x8000, None, "r-m-"),
            (0x3F00, Some(0x7E), "----"),
            (0x3F00, None, "----"),
            (0x9123, None, "----"),
            (0x9123, None, "r-m-"),
            (0x9123, Some(0x5A), "----"),
        ],
    )
}

/// `INC (HL)` at $8000: a read, an internal T-state and a write.
fn memory_write() -> TestCase {
    case(
        &[("pc", 0x8000), ("h", 0x91), ("l", 0x23)],
        &[("pc", 0x8001), ("r", 1)],
        &[(0x8000, 0x34), (0x9123, 0x40)],
        &[(0x8000, 0x34), (0x9123, 0x41)],
        &[],
        &[
            (0x8000, None, "----"),
            (0x8000, None, "r-m-"),
            (0x3F00, Some(0x34), "----"),
            (0x3F00, None, "----"),
            (0x9123, None, "----"),
            (0x9123, None, "r-m-"),
            (0x9123, Some(0x40), "----"),
            (0x9123, None, "----"),
            (0x9123, None, "----"),
            (0x9123, Some(0x41), "-wm-"),
            (0x9123, None, "----"),
        ],
    )
}

/// `IN A,($FE)` at $8000 with A = $12, reading $A5 from port $12FE.
fn io_read() -> TestCase {
    let ram = [(0x8000, 0xDB), (0x8001, 0xFE)];
    case(
        &[("pc", 0x8000), ("a", 0x12)],
        &[("pc", 0x8002), ("a", 0xA5), ("r", 1), ("wz", 0x12FF)],
        &ram,
        &ram,
        &[(0x12FE, 0xA5, "r")],
        &[
            (0x8000, None, "----"),
            (0x8000, None, "r-m-"),
            (0x3F00, Some(0xDB), "----"),
            (0x3F00, None, "----"),
            (0x8001, None, "----"),
            (0x8001, None, "r-m-"),
            (0x8001, Some(0xFE), "----"),
            (0x12FE, None, "----"),
            (0x12FE, None, "----"),
            (0x12FE, None, "r--i"),
            (0x12FE, Some(0xA5), "----"),
        ],
    )
}

/// `OUT ($FE),A` at $8000 with A = $12.
fn io_write() -> TestCase {
    let ram = [(0x8000, 0xD3), (0x8001, 0xFE)];
    case(
        &[("pc", 0x8000), ("a", 0x12)],
        &[("pc", 0x8002), ("r", 1), ("wz", 0x12FF)],
        &ram,
        &ram,
        &[(0x12FE, 0x12, "w")],
        &[
            (0x8000, None, "----"),
            (0x8000, None, "r-m-"),
            (0x3F00, Some(0xD3), "----"),
            (0x3F00, None, "----"),
            (0x8001, None, "----"),
            (0x8001, None, "r-m-"),
            (0x8001, Some(0xFE), "----"),
            (0x12FE, None, "----"),
            (0x12FE, None, "----"),
            (0x12FE, Some(0x12), "-w-i"),
            (0x12FE, None, "----"),
        ],
    )
}

/// Every kind of access, with the half-cycle its last machine cycle starts on.
fn made_up_cases() -> [(TestCase, usize); 4] {
    [
        (memory_read(), 8),
        (memory_write(), 16),
        (io_read(), 14),
        (io_write(), 14),
    ]
}

/// Record a case, spoil the recording, and return what the comparison reports.
fn spoiled(test: &TestCase, spoil: impl FnOnce(&mut Vec<Half>)) -> String {
    let (mut halves, _) = record(test);
    spoil(&mut halves);
    compare(test, &halves).join("; ")
}

#[test]
fn accepts_correct_traces() {
    for (test, _) in made_up_cases() {
        assert_eq!(run_case(&test), Vec::<String>::new());
    }
}

#[test]
fn catches_a_wrong_address() {
    for (test, last) in made_up_cases() {
        let report = spoiled(&test, |halves| {
            for half in &mut halves[last..] {
                half.addr ^= 0x0100;
            }
        });
        assert!(report.contains("address"), "{report}");

        // One half of one T-state is enough.
        let report = spoiled(&test, |halves| halves[last + 1].addr ^= 1);
        assert_eq!(report.matches("address").count(), 1, "{report}");
    }
}

#[test]
fn catches_wrong_data() {
    for (test, last) in made_up_cases() {
        let report = spoiled(&test, |halves| {
            for half in &mut halves[last..] {
                half.data ^= 0x01;
            }
        });
        assert_eq!(report.matches("data").count(), 1, "{report}");
    }
}

#[test]
fn catches_a_missing_access() {
    for (test, last) in made_up_cases() {
        let report = spoiled(&test, |halves| {
            for half in &mut halves[last..] {
                (half.mreq, half.iorq, half.rd, half.wr) = (false, false, false, false);
            }
        });
        assert!(report.contains("strobes ----, expected"), "{report}");
    }
}

#[test]
fn catches_the_wrong_kind_of_access() {
    for (test, last) in made_up_cases() {
        let report = spoiled(&test, |halves| {
            for half in &mut halves[last..] {
                (half.mreq, half.iorq) = (half.iorq, half.mreq);
            }
        });
        assert!(report.contains("strobes"), "{report}");
    }
}

#[test]
fn catches_an_access_one_t_state_late() {
    for (test, last) in made_up_cases() {
        // Move only the strobes and data: the address stays right throughout.
        let report = spoiled(&test, |halves| {
            let original = halves.clone();
            for at in last..halves.len() {
                let idle = Half {
                    mreq: false,
                    iorq: false,
                    rd: false,
                    wr: false,
                    ..original[at]
                };
                let source = if at < last + 2 {
                    idle
                } else {
                    original[at - 2]
                };
                halves[at] = Half {
                    addr: original[at].addr,
                    ..source
                };
            }
        });
        assert!(report.contains("strobes ----, expected"), "{report}");
        assert!(!report.contains("address"), "{report}");
    }
}

#[test]
fn catches_an_extra_access() {
    // A read during the last half of T4 of the fetch, where the bus is idle.
    let report = spoiled(&memory_read(), |halves| {
        (halves[7].mreq, halves[7].rd) = (true, true);
    });
    assert!(report.contains("strobes"), "{report}");
    let report = spoiled(&memory_write(), |halves| {
        (halves[15].mreq, halves[15].rd) = (true, true);
    });
    assert!(report.contains("shorter than a T-state"), "{report}");
}

#[test]
fn catches_a_wrong_final_register() {
    let mut test = memory_read();
    test.final_state.a ^= 1;
    let report = run_case(&test).join("; ");
    assert!(report.contains("AF"), "{report}");
}
