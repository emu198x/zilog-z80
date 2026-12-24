//! Loading Tom Harte's Z80 single-step cases, shared by the tests that run them.

use emu198x_zilog_z80::Z80;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
pub struct TestCase {
    pub name: String,
    pub initial: State,
    #[serde(rename = "final")]
    pub final_state: State,
    /// One row per T-state: address, data, and the "rwmi" strobes.
    pub cycles: Vec<Cycle>,
    /// I/O transfers as (port, value, "r" or "w"); absent when there are none.
    #[serde(default)]
    pub ports: Vec<(u16, u8, String)>,
}

// Keep nullable bus values, but reject malformed rows and lossy integers.
#[derive(Deserialize)]
pub struct Cycle(pub Option<u16>, pub Option<u8>, pub String);

#[derive(Deserialize)]
pub struct State {
    pub pc: u16,
    pub sp: u16,
    pub a: u8,
    pub b: u8,
    pub c: u8,
    pub d: u8,
    pub e: u8,
    pub f: u8,
    pub h: u8,
    pub l: u8,
    pub i: u8,
    pub r: u8,
    #[serde(default)]
    pub ei: u8,
    pub wz: u16,
    pub ix: u16,
    pub iy: u16,
    pub af_: u16,
    pub bc_: u16,
    pub de_: u16,
    pub hl_: u16,
    pub im: u8,
    pub p: u8,
    #[serde(default)]
    pub q: Option<u8>,
    pub iff1: u8,
    pub iff2: u8,
    pub ram: Vec<(u16, u8)>,
}

pub fn setup_z80(z80: &mut Z80, state: &State) {
    z80.regs.af = ((state.a as u16) << 8) | state.f as u16;
    z80.regs.bc = ((state.b as u16) << 8) | state.c as u16;
    z80.regs.de = ((state.d as u16) << 8) | state.e as u16;
    z80.regs.hl = ((state.h as u16) << 8) | state.l as u16;
    z80.regs.af_alt = state.af_;
    z80.regs.bc_alt = state.bc_;
    z80.regs.de_alt = state.de_;
    z80.regs.hl_alt = state.hl_;
    z80.regs.ix = state.ix;
    z80.regs.iy = state.iy;
    z80.regs.sp = state.sp;
    z80.regs.pc = state.pc;
    z80.regs.i = state.i;
    z80.regs.r = state.r;
    z80.regs.wz = state.wz;
    z80.regs.im = state.im;
    z80.regs.iff1 = state.iff1 != 0;
    z80.regs.iff2 = state.iff2 != 0;
    // Q register (if present in initial state)
    z80.regs.q = state.q.unwrap_or(0);
}

/// Compare registers and the listed memory with the expected final state.
pub fn check_z80(z80: &Z80, expected: &State, mem: impl Fn(u16) -> u8) -> Vec<String> {
    let mut errors = Vec::new();

    macro_rules! check {
        ($name:expr, $got:expr, $exp:expr) => {
            if $got != $exp {
                errors.push(format!(
                    "{}: got {:#06X}, expected {:#06X}",
                    $name, $got, $exp
                ));
            }
        };
    }

    check!(
        "AF",
        z80.regs.af,
        ((expected.a as u16) << 8) | expected.f as u16
    );
    check!(
        "BC",
        z80.regs.bc,
        ((expected.b as u16) << 8) | expected.c as u16
    );
    check!(
        "DE",
        z80.regs.de,
        ((expected.d as u16) << 8) | expected.e as u16
    );
    check!(
        "HL",
        z80.regs.hl,
        ((expected.h as u16) << 8) | expected.l as u16
    );
    check!("AF'", z80.regs.af_alt, expected.af_);
    check!("BC'", z80.regs.bc_alt, expected.bc_);
    check!("DE'", z80.regs.de_alt, expected.de_);
    check!("HL'", z80.regs.hl_alt, expected.hl_);
    check!("IX", z80.regs.ix, expected.ix);
    check!("IY", z80.regs.iy, expected.iy);
    check!("SP", z80.regs.sp, expected.sp);
    check!("PC", z80.regs.pc, expected.pc);
    check!("WZ", z80.regs.wz, expected.wz);
    check!("I", z80.regs.i as u16, expected.i as u16);
    check!("R", z80.regs.r as u16, expected.r as u16);
    check!("IFF1", z80.regs.iff1 as u16, expected.iff1 as u16);
    check!("IFF2", z80.regs.iff2 as u16, expected.iff2 as u16);
    check!("IM", z80.regs.im as u16, expected.im as u16);

    // Check Q register if expected value is present
    if let Some(expected_q) = expected.q {
        check!("Q", z80.regs.q as u16, expected_q as u16);
    }

    // Check memory
    for &(addr, val) in &expected.ram {
        if mem(addr) != val {
            errors.push(format!(
                "RAM[{:#06X}]: got {:#04X}, expected {:#04X}",
                addr,
                mem(addr),
                val
            ));
        }
    }

    errors
}

pub fn parse_opcode_tests(data: &str, path: &Path) -> Vec<TestCase> {
    let tests: Vec<TestCase> = serde_json::from_str(data).expect("Failed to parse JSON");
    assert!(!tests.is_empty(), "no test cases in {}", path.display());
    tests
}

/// Every opcode file in the corpus folder, in name order.
///
/// An empty or unreadable folder panics: a run that tested nothing must not pass.
pub fn opcode_files(test_path: &Path) -> Vec<PathBuf> {
    let read_dir = match std::fs::read_dir(test_path) {
        Ok(read_dir) => read_dir,
        Err(error) => panic!(
            "failed to read test directory {}: {error}",
            test_path.display()
        ),
    };

    let mut entries: Vec<_> = read_dir
        .map(|entry| entry.expect("failed to read corpus directory entry").path())
        .filter(|path| path.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    entries.sort();
    assert!(
        !entries.is_empty(),
        "no opcode JSON files in {}",
        test_path.display()
    );
    entries
}
