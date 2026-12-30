//! `run_to_bus` against `tick` and `bus_request`, on random programs whose
//! inputs change at random half-cycles.

use emu198x_zilog_z80::{BusOp, BusRun, Z80};

struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) % limit
    }
}

/// A CPU with memory, ports that answer from the address, and its bus log.
#[derive(Clone)]
struct Machine {
    cpu: Z80,
    memory: Vec<u8>,
    log: Vec<(u64, BusOp, u16, u8)>,
    now: u64,
}

impl Machine {
    fn serve(&mut self, op: BusOp) {
        let addr = self.cpu.addr;
        match op {
            BusOp::MemRead => self.cpu.data_in = self.memory[usize::from(addr)],
            BusOp::MemWrite => self.memory[usize::from(addr)] = self.cpu.data,
            BusOp::IoRead | BusOp::IntAck => {
                self.cpu.data_in = (addr >> 3) as u8 ^ addr as u8 ^ (self.now >> 4) as u8;
            }
            BusOp::IoWrite => {}
        }
        self.log.push((self.now, op, addr, self.cpu.data));
    }

    fn step(&mut self, half_cycles: u32) {
        for _ in 0..half_cycles {
            self.cpu.tick();
            self.now += 1;
            if let Some(op) = self.cpu.bus_request() {
                self.serve(op);
            }
        }
    }

    fn run(&mut self, mut half_cycles: u32) {
        while half_cycles != 0 {
            let (ran, request) = self.cpu.run_to_bus(half_cycles);
            assert!(ran != 0 && ran <= half_cycles);
            assert!(ran == half_cycles || request.is_some());
            half_cycles -= ran;
            self.now += u64::from(ran);
            if let Some(op) = request {
                self.serve(op);
            }
        }
    }
}

#[test]
fn running_to_the_bus_matches_ticking() {
    let mut seen = [0_u32; 5];
    let mut halted = 0;
    for seed in 1..=160_u64 {
        let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut memory: Vec<u8> = (0..0x1_0000).map(|_| random.below(256) as u8).collect();
        if seed % 2 == 0 {
            // Half the programs are mostly the prefixed and block opcodes.
            for byte in &mut memory {
                *byte = match random.below(8) {
                    0 => [0xCB, 0xDD, 0xFD, 0xED][random.below(4) as usize],
                    1 => 0xA0 | (*byte & 0x1B),
                    2 => [0xFB, 0x76, 0x00, 0x18][random.below(4) as usize],
                    _ => *byte,
                };
            }
        }
        let mut cpu = Z80::new();
        cpu.regs.sp = random.below(0x1_0000) as u16;
        cpu.regs.im = (seed % 3) as u8;
        cpu.regs.iff1 = true;
        if seed % 5 == 0 {
            cpu.start_execution_observation();
        }
        let mut quick = Machine {
            cpu,
            memory,
            log: Vec::new(),
            now: 0,
        };
        let mut stepped = quick.clone();
        // How long the inputs hold still, from hardly at all to a while.
        let longest = [6, 40, 400][(seed / 3 % 3) as usize];
        for _ in 0..1_500 {
            let half_cycles = 1 + random.below(longest) as u32;
            let (irq, nmi, wait) = (
                random.below(6) == 0,
                random.below(12) == 0,
                random.below(16) == 0,
            );
            for machine in [&mut quick, &mut stepped] {
                (machine.cpu.irq, machine.cpu.nmi, machine.cpu.wait) = (irq, nmi, wait);
            }
            quick.run(half_cycles);
            stepped.step(half_cycles);
            let at = quick.now;
            assert_eq!(quick.log, stepped.log, "seed {seed}, to {at}: bus");
            assert_eq!(
                postcard::to_allocvec(&quick.cpu),
                postcard::to_allocvec(&stepped.cpu),
                "seed {seed}, to {at}: CPU"
            );
            assert_eq!(
                quick.cpu.completed_execution_event(),
                stepped.cpu.completed_execution_event(),
                "seed {seed}, to {at}: observer"
            );
            halted += u32::from(quick.cpu.halt);
            for (_, op, ..) in quick.log.drain(..) {
                seen[op as usize] += 1;
            }
            stepped.log.clear();
        }
        assert!(quick.memory == stepped.memory, "seed {seed}: memory");
    }
    assert!(
        seen.iter().all(|count| *count > 1_500) && halted > 1_000,
        "too little: {seen:?} requests, {halted} halted"
    );
}

/// `run_to_bus_or` must stop on the very half-cycle that puts a watched
/// address on the bus, and say what the strobes were just before.
#[test]
fn running_until_an_address_matches_ticking() {
    // Requests, and stops at an address with and without `/MREQ` before.
    let mut seen = [0_u32; 3];
    let mut last_strobes = [0_u32; 3];
    for seed in 1..=120_u64 {
        let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut memory: Vec<u8> = (0..0x1_0000).map(|_| random.below(256) as u8).collect();
        if seed % 2 == 0 {
            for byte in &mut memory {
                *byte = match random.below(8) {
                    0 => [0xCB, 0xDD, 0xFD, 0xED][random.below(4) as usize],
                    1 => 0xA0 | (*byte & 0x1B),
                    2 => [0xFB, 0x76, 0x09, 0x18][random.below(4) as usize],
                    _ => *byte,
                };
            }
        }
        let mut cpu = Z80::new();
        cpu.regs.sp = random.below(0x1_0000) as u16;
        cpu.regs.i = random.below(256) as u8;
        cpu.regs.im = (seed % 3) as u8;
        cpu.regs.iff1 = true;
        let mut quick = Machine {
            cpu,
            memory,
            log: Vec::new(),
            now: 0,
        };
        let mut stepped = quick.clone();
        for _ in 0..4_000 {
            let left = 1 + random.below(40) as u32;
            // A quarter of memory, as the Spectrum has it, that can move.
            let bank = random.below(4) as u16;
            let watched = |addr: u16| addr >> 14 == bank;
            let (irq, nmi, wait) = (
                random.below(6) == 0,
                random.below(12) == 0,
                random.below(16) == 0,
            );
            for machine in [&mut quick, &mut stepped] {
                (machine.cpu.irq, machine.cpu.nmi, machine.cpu.wait) = (irq, nmi, wait);
            }
            let run = quick.cpu.run_to_bus_or(left, watched);
            let mut expected = BusRun::default();
            while expected.half_cycles < left
                && !watched(stepped.cpu.addr)
                && expected.request.is_none()
            {
                (expected.mreq_before, expected.iorq_before) = (stepped.cpu.mreq, stepped.cpu.iorq);
                stepped.cpu.tick();
                expected.half_cycles += 1;
                expected.request = stepped.cpu.bus_request();
            }
            assert_eq!(run, expected, "seed {seed}: how far it got");
            if let Some(op) = run.request {
                quick.serve(op);
                stepped.serve(op);
                seen[0] += 1;
            } else if run.half_cycles != 0 && watched(quick.cpu.addr) {
                seen[1 + usize::from(run.mreq_before)] += 1;
            }
            last_strobes[0] += u32::from(run.mreq_before);
            last_strobes[1] += u32::from(run.iorq_before);
            last_strobes[2] += u32::from(run.half_cycles == left);
            assert_eq!(
                postcard::to_allocvec(&quick.cpu),
                postcard::to_allocvec(&stepped.cpu),
                "seed {seed}: CPU"
            );
            // Get off a watched address, as a host would by stepping.
            let steps = random.below(3) as u32 + u32::from(run.half_cycles == 0);
            quick.step(steps);
            stepped.step(steps);
        }
        assert!(quick.memory == stepped.memory, "seed {seed}: memory");
    }
    assert!(
        seen.iter().all(|count| *count > 1_000) && last_strobes.iter().all(|count| *count > 200),
        "too little: {seen:?}, {last_strobes:?}"
    );
}
