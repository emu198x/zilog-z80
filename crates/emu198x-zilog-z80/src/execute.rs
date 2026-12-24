use crate::alu;
use crate::mcycle;
use crate::registers::*;
use crate::walker::Prefix;
use crate::z80::{ExecutionFlow, Z80};

/// Execute the current instruction's operation using staged data.
///
/// Called when the walker reaches an Execute step. The walker's staged
/// data (data_lo, data_hi, addr, etc.) has been populated by previous
/// MSteps (FetchByte, ReadAddr, etc.). This function applies the ALU
/// operation and stores the result.
///
/// For instructions with multiple Execute steps (e.g., IN A,(n) has
/// two: one to stage the port address, one to store the result), the
/// execute_idx tracks which Execute we're processing.
pub(crate) fn execute(z80: &mut Z80) {
    match z80.walker.prefix.opcode_prefix() {
        Prefix::CB => {
            execute_cb(z80);
            return;
        }
        Prefix::ED => {
            execute_ed(z80);
            return;
        }
        Prefix::DD | Prefix::FD => {
            // DD/FD instructions use the same execute as unprefixed
            // but with IX/IY substituted for HL.
            execute_dd_fd(z80);
            return;
        }
        Prefix::DDCB | Prefix::FDCB => {
            execute_ddcb(z80);
            return;
        }
        Prefix::InterruptNmi => {
            execute_nmi(z80);
            return;
        }
        Prefix::InterruptIm0 => {
            execute_int_im0(z80);
            return;
        }
        Prefix::InterruptIm1 => {
            execute_int_im1(z80);
            return;
        }
        Prefix::InterruptIm2 => {
            execute_int_im2(z80);
            return;
        }
        Prefix::None => {}
        _ => unreachable!("opcode_prefix removes injected variants"),
    }

    execute_unprefixed(z80);
}

fn execute_int_im0(z80: &mut Z80) {
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);
    if exec_count == 0 {
        // Legacy snapshot continuation only: preserve the former RST-only
        // response for saves taken inside it. New interrupts use the shared
        // opcode decoder, including operands and prefixes.
        let ack = z80.walker.staged.data_lo;
        let target = if ack & 0xC7 == 0xC7 {
            (ack & 0x38) as u16
        } else {
            0x0038
        };
        z80.walker.staged.push_val = z80.regs.pc;
        z80.regs.pc = target;
        z80.regs.wz = target;
    }
}

fn execute_int_im1(z80: &mut Z80) {
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);
    if exec_count == 0 {
        // After IntAck: stage push of current PC, then jump to 0x0038
        z80.walker.staged.push_val = z80.regs.pc;
        z80.regs.pc = 0x0038;
        z80.regs.wz = 0x0038;
    }
}

fn execute_int_im2(z80: &mut Z80) {
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);
    match exec_count {
        0 => {
            // After IntAck: stage push of current PC, compute vector address
            z80.walker.staged.push_val = z80.regs.pc;
            // Vector table address = (I << 8) | vector latched by IntAck.
            let vector_addr = ((z80.regs.i as u16) << 8) | z80.walker.staged.data_lo as u16;
            z80.walker.staged.addr = vector_addr;
            z80.regs.wz = vector_addr; // temporary
        }
        1 => {
            // After ReadAddr + ReadAddrHi: data_lo/hi contain the handler address
            let handler =
                u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.regs.pc = handler;
            z80.regs.wz = handler;
        }
        _ => {}
    }
}

fn execute_nmi(z80: &mut Z80) {
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);
    if exec_count == 0 {
        // After NmiAck: stage push of current PC, jump to 0x0066
        z80.walker.staged.push_val = z80.regs.pc;
        z80.regs.pc = 0x0066;
        z80.regs.wz = 0x0066;
    }
}

fn execute_unprefixed(z80: &mut Z80) {
    let opcode = z80.walker.opcode;
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);

    match opcode {
        // NOP
        0x00 => {}

        // LD r, r' — register to register
        0x40..=0x7F
            if opcode != 0x76 && (opcode & 0x07) != 0x06 && (opcode >> 3) & 0x07 != 0x06 =>
        {
            let src = opcode & 0x07;
            let dst = (opcode >> 3) & 0x07;
            let val = alu::read_r8(&z80.regs, src);
            alu::write_r8(&mut z80.regs, dst, val);
        }

        // LD r, (HL) — two Execute steps
        0x46 | 0x4E | 0x56 | 0x5E | 0x66 | 0x6E | 0x7E => {
            if exec_count == 0 {
                // Stage addr = HL
                z80.walker.staged.addr = z80.regs.hl;
            } else {
                // Store data_lo to destination register
                let dst = (opcode >> 3) & 0x07;
                alu::write_r8(&mut z80.regs, dst, z80.walker.staged.data_lo);
            }
        }

        // LD (HL), r — store to memory. Execute stages the write value.
        0x70..=0x75 | 0x77 => {
            let src = opcode & 0x07;
            z80.walker.staged.addr = z80.regs.hl;
            z80.walker.staged.write_val = alu::read_r8(&z80.regs, src);
        }

        // LD r, n — load immediate byte
        0x06 | 0x0E | 0x16 | 0x1E | 0x26 | 0x2E | 0x3E => {
            let dst = (opcode >> 3) & 0x07;
            alu::write_r8(&mut z80.regs, dst, z80.walker.staged.data_lo);
        }

        // LD (HL), n — store immediate to memory
        0x36 => {
            z80.walker.staged.addr = z80.regs.hl;
            z80.walker.staged.write_val = z80.walker.staged.data_lo;
        }

        // LD A, (BC) — two Execute steps
        0x0A => {
            if exec_count == 0 {
                z80.walker.staged.addr = z80.regs.bc;
            } else {
                z80.regs.set_a(z80.walker.staged.data_lo);
                z80.regs.wz = z80.regs.bc.wrapping_add(1);
            }
        }

        // LD A, (DE) — two Execute steps
        0x1A => {
            if exec_count == 0 {
                z80.walker.staged.addr = z80.regs.de;
            } else {
                z80.regs.set_a(z80.walker.staged.data_lo);
                z80.regs.wz = z80.regs.de.wrapping_add(1);
            }
        }

        // LD (BC), A
        0x02 => {
            z80.walker.staged.addr = z80.regs.bc;
            z80.walker.staged.write_val = z80.regs.a();
            z80.regs.wz = ((z80.regs.a() as u16) << 8) | ((z80.regs.bc.wrapping_add(1)) & 0xFF);
        }

        // LD (DE), A
        0x12 => {
            z80.walker.staged.addr = z80.regs.de;
            z80.walker.staged.write_val = z80.regs.a();
            z80.regs.wz = ((z80.regs.a() as u16) << 8) | ((z80.regs.de.wrapping_add(1)) & 0xFF);
        }

        // LD A, (nn) — two Execute steps
        0x3A => {
            if exec_count == 0 {
                // First Execute: stage addr from fetched immediate bytes
                let addr =
                    u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
                z80.walker.staged.addr = addr;
                z80.regs.wz = addr.wrapping_add(1);
            } else {
                // Second Execute: ReadAddr put the byte in data_lo, store to A
                z80.regs.set_a(z80.walker.staged.data_lo);
            }
        }

        // LD (nn), A
        0x32 => {
            let addr = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.walker.staged.addr = addr;
            z80.walker.staged.write_val = z80.regs.a();
            z80.regs.wz = ((z80.regs.a() as u16) << 8) | ((addr.wrapping_add(1)) & 0xFF);
        }

        // LD rr, nn — 16-bit immediate load
        0x01 | 0x11 | 0x21 | 0x31 => {
            let rr = (opcode >> 4) & 0x03;
            let val = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            alu::write_rr(&mut z80.regs, rr, val);
        }

        // LD SP, HL
        0xF9 => {
            z80.regs.sp = z80.regs.hl;
        }

        // LD (nn), HL
        0x22 => {
            // Single Execute: stage addr from fetched bytes + write values from HL
            let addr = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.walker.staged.addr = addr;
            z80.walker.staged.write_val = z80.regs.l();
            z80.walker.staged.write_hi = z80.regs.h();
            z80.regs.wz = addr.wrapping_add(1);
        }

        // LD HL, (nn) — two Execute steps
        0x2A => {
            if exec_count == 0 {
                // First: stage addr from fetched bytes
                let addr =
                    u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
                z80.walker.staged.addr = addr;
                z80.regs.wz = addr.wrapping_add(1);
            } else {
                // Second: ReadAddr/ReadAddrHi have populated data_lo/data_hi
                let val =
                    u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
                z80.regs.hl = val;
            }
        }

        // PUSH rr
        0xC5 | 0xD5 | 0xE5 | 0xF5 => {
            let rr = (opcode >> 4) & 0x03;
            z80.walker.staged.push_val = alu::read_rr_af(&z80.regs, rr);
        }

        // POP rr
        0xC1 | 0xD1 | 0xE1 | 0xF1 => {
            let rr = (opcode >> 4) & 0x03;
            let val = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            alu::write_rr_af(&mut z80.regs, rr, val);
        }

        // ALU A, r — 0x80..=0xBF (register operand)
        0x80..=0xBF if (opcode & 0x07) != 0x06 => {
            let src = opcode & 0x07;
            let val = alu::read_r8(&z80.regs, src);
            execute_alu_op(&mut z80.regs, (opcode >> 3) & 0x07, val);
        }

        // ALU A, (HL) — two Execute steps
        0x86 | 0x8E | 0x96 | 0x9E | 0xA6 | 0xAE | 0xB6 | 0xBE => {
            if exec_count == 0 {
                z80.walker.staged.addr = z80.regs.hl;
            } else {
                let val = z80.walker.staged.data_lo;
                execute_alu_op(&mut z80.regs, (opcode >> 3) & 0x07, val);
            }
        }

        // ALU A, n — immediate operand in data_lo from FetchByte
        0xC6 | 0xCE | 0xD6 | 0xDE | 0xE6 | 0xEE | 0xF6 | 0xFE => {
            let val = z80.walker.staged.data_lo;
            execute_alu_op(&mut z80.regs, (opcode >> 3) & 0x07, val);
        }

        // INC r
        0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x3C => {
            let r = (opcode >> 3) & 0x07;
            let val = alu::read_r8(&z80.regs, r);
            let result = alu::inc8(&mut z80.regs, val);
            alu::write_r8(&mut z80.regs, r, result);
        }

        // DEC r
        0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x3D => {
            let r = (opcode >> 3) & 0x07;
            let val = alu::read_r8(&z80.regs, r);
            let result = alu::dec8(&mut z80.regs, val);
            alu::write_r8(&mut z80.regs, r, result);
        }

        // INC (HL) — two Execute steps
        0x34 => {
            if exec_count == 0 {
                z80.walker.staged.addr = z80.regs.hl;
            } else {
                let result = alu::inc8(&mut z80.regs, z80.walker.staged.data_lo);
                z80.walker.staged.write_val = result;
            }
        }

        // DEC (HL) — two Execute steps
        0x35 => {
            if exec_count == 0 {
                z80.walker.staged.addr = z80.regs.hl;
            } else {
                let result = alu::dec8(&mut z80.regs, z80.walker.staged.data_lo);
                z80.walker.staged.write_val = result;
            }
        }

        // INC rr
        0x03 | 0x13 | 0x23 | 0x33 => {
            let rr = (opcode >> 4) & 0x03;
            let val = alu::read_rr(&z80.regs, rr);
            alu::write_rr(&mut z80.regs, rr, val.wrapping_add(1));
        }

        // DEC rr
        0x0B | 0x1B | 0x2B | 0x3B => {
            let rr = (opcode >> 4) & 0x03;
            let val = alu::read_rr(&z80.regs, rr);
            alu::write_rr(&mut z80.regs, rr, val.wrapping_sub(1));
        }

        // ADD HL, rr
        0x09 | 0x19 | 0x29 | 0x39 => {
            let rr = (opcode >> 4) & 0x03;
            let src = alu::read_rr(&z80.regs, rr);
            let hl = z80.regs.hl;
            z80.regs.hl = alu::add16(&mut z80.regs, hl, src);
            z80.regs.wz = hl.wrapping_add(1);
        }

        // JP nn
        0xC3 => {
            let addr = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.regs.pc = addr;
            z80.regs.wz = addr;
        }

        // JP cc, nn
        0xC2 | 0xCA | 0xD2 | 0xDA | 0xE2 | 0xEA | 0xF2 | 0xFA => {
            let cc = (opcode >> 3) & 0x07;
            let addr = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.regs.wz = addr;
            if alu::condition(&z80.regs, cc) {
                z80.regs.pc = addr;
            }
        }

        // JP (HL)
        0xE9 => {
            z80.regs.pc = z80.regs.hl;
        }

        // JR e
        0x18 => {
            let offset = z80.walker.staged.data_lo as i8;
            z80.regs.pc = z80.regs.pc.wrapping_add_signed(offset as i16);
            z80.regs.wz = z80.regs.pc;
        }

        // JR cc, e
        0x20 | 0x28 | 0x30 | 0x38 => {
            if std::ptr::eq(z80.walker.sequence, mcycle::SEQ_JR_CC_TAKEN) {
                let offset = z80.walker.staged.data_lo as i8;
                z80.regs.pc = z80.regs.pc.wrapping_add_signed(offset as i16);
                z80.regs.wz = z80.regs.pc;
            } else if !z80.walker.prefix.is_injected() {
                z80.regs.pc = z80.regs.pc.wrapping_add(1);
            }
        }

        // DJNZ e
        0x10 => {
            let b = z80.regs.b().wrapping_sub(1);
            z80.regs.set_b(b);
            if std::ptr::eq(z80.walker.sequence, mcycle::SEQ_DJNZ_TAKEN) {
                let offset = z80.walker.staged.data_lo as i8;
                z80.regs.pc = z80.regs.pc.wrapping_add_signed(offset as i16);
                z80.regs.wz = z80.regs.pc;
            } else if !z80.walker.prefix.is_injected() {
                z80.regs.pc = z80.regs.pc.wrapping_add(1);
            }
        }

        // CALL nn
        0xCD => {
            let addr = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.observe_flow(ExecutionFlow::Call {
                return_address: z80.regs.pc,
            });
            z80.walker.staged.push_val = z80.regs.pc;
            z80.regs.pc = addr;
            z80.regs.wz = addr;
        }

        // CALL cc, nn — Execute checks condition, done=true if not taken
        0xC4 | 0xCC | 0xD4 | 0xDC | 0xE4 | 0xEC | 0xF4 | 0xFC => {
            let addr = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.regs.wz = addr;
            let cc = (opcode >> 3) & 0x07;
            if alu::condition(&z80.regs, cc) {
                // Taken: continue to Internal(1) + PushHi + PushLo
                z80.observe_flow(ExecutionFlow::Call {
                    return_address: z80.regs.pc,
                });
                z80.walker.staged.push_val = z80.regs.pc;
                z80.regs.pc = addr;
            } else {
                // Not taken: skip remaining steps
                z80.walker.done = true;
            }
        }

        // RET
        0xC9 => {
            let addr = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.observe_flow(ExecutionFlow::Return);
            z80.regs.pc = addr;
            z80.regs.wz = addr;
        }

        // RET cc — two Execute steps: first checks condition, second sets PC
        0xC0 | 0xC8 | 0xD0 | 0xD8 | 0xE0 | 0xE8 | 0xF0 | 0xF8 => {
            let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);
            if exec_count == 0 {
                // Check condition
                let cc = (opcode >> 3) & 0x07;
                if !alu::condition(&z80.regs, cc) {
                    z80.walker.done = true; // Skip PopLo/PopHi/Execute
                }
            } else {
                // After pops: set PC from popped address
                let addr =
                    u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
                z80.observe_flow(ExecutionFlow::Return);
                z80.regs.pc = addr;
                z80.regs.wz = addr;
            }
        }

        // RST p
        0xC7 | 0xCF | 0xD7 | 0xDF | 0xE7 | 0xEF | 0xF7 | 0xFF => {
            let addr = (opcode & 0x38) as u16;
            z80.observe_flow(ExecutionFlow::Restart {
                return_address: z80.regs.pc,
            });
            z80.walker.staged.push_val = z80.regs.pc;
            z80.regs.pc = addr;
            z80.regs.wz = addr;
        }

        // Rotates on A
        0x07 => alu::rlca(&mut z80.regs),
        0x0F => alu::rrca(&mut z80.regs),
        0x17 => alu::rla(&mut z80.regs),
        0x1F => alu::rra(&mut z80.regs),

        // DAA, CPL, SCF, CCF
        0x27 => alu::daa(&mut z80.regs),
        0x2F => alu::cpl(&mut z80.regs),
        0x37 => alu::scf(&mut z80.regs),
        0x3F => alu::ccf(&mut z80.regs),

        // EX AF, AF'
        0x08 => z80.regs.ex_af(),
        // EXX
        0xD9 => z80.regs.exx(),
        // EX DE, HL
        0xEB => z80.regs.ex_de_hl(),

        // EX (SP), HL
        0xE3 => {
            // PopLo/PopHi already read old (SP) into data_lo/hi.
            // Execute swaps: HL → push_val, data → HL
            let old_sp_val =
                u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.walker.staged.push_val = z80.regs.hl;
            z80.regs.hl = old_sp_val;
            z80.regs.wz = old_sp_val;
        }

        // DI
        0xF3 => {
            z80.regs.iff1 = false;
            z80.regs.iff2 = false;
        }

        // EI
        0xFB => {
            z80.regs.iff1 = true;
            z80.regs.iff2 = true;
            z80.ei_pending = true;
        }

        // HALT
        0x76 => {
            z80.halt = true;
            // PC stays advanced past HALT — the machine loop handles
            // phantom NOP fetches by not advancing PC during HALT.
        }

        // IN A, (n) — two Execute steps
        0xDB => {
            if exec_count == 0 {
                // First Execute: stage port address = (A << 8) | n
                let port = ((z80.regs.a() as u16) << 8) | z80.walker.staged.data_lo as u16;
                z80.walker.staged.addr = port;
                z80.regs.wz = port.wrapping_add(1);
            } else {
                // Second Execute: store read byte in A
                z80.regs.set_a(z80.walker.staged.data_lo);
            }
        }

        // OUT (n), A
        0xD3 => {
            let port = ((z80.regs.a() as u16) << 8) | z80.walker.staged.data_lo as u16;
            z80.walker.staged.addr = port;
            z80.walker.staged.write_val = z80.regs.a();
            z80.regs.wz =
                ((z80.regs.a() as u16) << 8) | ((z80.walker.staged.data_lo.wrapping_add(1)) as u16);
        }

        // Catch-all for stubs / unknown
        _ => {}
    }
}

/// Dispatch ALU operation by ALU op code (bits 5:3 of the opcode).
/// 0=ADD, 1=ADC, 2=SUB, 3=SBC, 4=AND, 5=XOR, 6=OR, 7=CP
fn execute_alu_op(regs: &mut Registers, op: u8, val: u8) {
    match op {
        0 => alu::add_a(regs, val),
        1 => alu::adc_a(regs, val),
        2 => alu::sub_a(regs, val, true), // SUB
        3 => alu::sbc_a(regs, val),
        4 => alu::and_a(regs, val),
        5 => alu::xor_a(regs, val),
        6 => alu::or_a(regs, val),
        7 => alu::sub_a(regs, val, false), // CP (no store)
        _ => unreachable!(),
    }
}

/// Count how many Execute steps appear before the given index in a sequence.
fn count_executes_before(sequence: &[crate::mcycle::MStep], idx: usize) -> usize {
    sequence[..idx]
        .iter()
        .filter(|s| matches!(s, crate::mcycle::MStep::Execute))
        .count()
}

// ============================================================================
// CB-prefix execute
// ============================================================================

fn execute_cb(z80: &mut Z80) {
    let opcode = z80.walker.opcode;
    let r = opcode & 0x07;
    let op_type = opcode >> 6; // 0=rot/shift, 1=BIT, 2=RES, 3=SET
    let bit_num = (opcode >> 3) & 0x07;
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);

    if r == 6 {
        // (HL) operand — multi-Execute: first stages addr, second processes result
        if exec_count == 0 {
            z80.walker.staged.addr = z80.regs.hl;
            return;
        }
        let val = z80.walker.staged.data_lo; // byte read from (HL)
        match op_type {
            0 => {
                // Rotate/shift (HL)
                let result = execute_cb_rot(z80, (opcode >> 3) & 0x07, val);
                z80.walker.staged.write_val = result;
            }
            1 => {
                // BIT b, (HL) — read-only
                alu::bit_hl(&mut z80.regs, bit_num, val);
            }
            2 => {
                // RES b, (HL)
                z80.walker.staged.write_val = alu::res(bit_num, val);
            }
            3 => {
                // SET b, (HL)
                z80.walker.staged.write_val = alu::set(bit_num, val);
            }
            _ => unreachable!(),
        }
    } else {
        // Register operand — single Execute
        let val = alu::read_r8(&z80.regs, r);
        let result = match op_type {
            0 => execute_cb_rot(z80, (opcode >> 3) & 0x07, val),
            1 => {
                alu::bit(&mut z80.regs, bit_num, val);
                return;
            }
            2 => alu::res(bit_num, val),
            3 => alu::set(bit_num, val),
            _ => unreachable!(),
        };
        alu::write_r8(&mut z80.regs, r, result);
    }
}

/// Execute a CB-prefix rotate/shift operation.
fn execute_cb_rot(z80: &mut Z80, op: u8, val: u8) -> u8 {
    match op {
        0 => alu::rlc(&mut z80.regs, val),
        1 => alu::rrc(&mut z80.regs, val),
        2 => alu::rl(&mut z80.regs, val),
        3 => alu::rr(&mut z80.regs, val),
        4 => alu::sla(&mut z80.regs, val),
        5 => alu::sra(&mut z80.regs, val),
        6 => alu::sll(&mut z80.regs, val), // undocumented
        7 => alu::srl(&mut z80.regs, val),
        _ => unreachable!(),
    }
}

// ============================================================================
// ED-prefix execute
// ============================================================================

fn execute_ed(z80: &mut Z80) {
    let opcode = z80.walker.opcode;
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);

    match opcode {
        // LD I, A
        0x47 => {
            z80.regs.i = z80.regs.a();
        }
        // LD R, A
        0x4F => {
            z80.regs.r = z80.regs.a();
        }
        // LD A, I
        0x57 => {
            let val = z80.regs.i;
            z80.regs.set_a(val);
            let mut f = (z80.regs.f() & FLAG_C) | (val & (FLAG_S | FLAG_3 | FLAG_5));
            if val == 0 {
                f |= FLAG_Z;
            }
            if z80.regs.iff2 {
                f |= FLAG_PV;
            }
            z80.regs.set_f_q(f);
        }
        // LD A, R
        0x5F => {
            let val = z80.regs.r;
            z80.regs.set_a(val);
            let mut f = (z80.regs.f() & FLAG_C) | (val & (FLAG_S | FLAG_3 | FLAG_5));
            if val == 0 {
                f |= FLAG_Z;
            }
            if z80.regs.iff2 {
                f |= FLAG_PV;
            }
            z80.regs.set_f_q(f);
        }

        // NEG
        0x44 | 0x4C | 0x54 | 0x5C | 0x64 | 0x6C | 0x74 | 0x7C => {
            let a = z80.regs.a();
            z80.regs.set_a(0);
            alu::sub_a(&mut z80.regs, a, true);
        }

        // RETI / RETN
        0x45 | 0x4D | 0x55 | 0x5D | 0x65 | 0x6D | 0x75 | 0x7D => {
            let addr = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.observe_flow(ExecutionFlow::InterruptReturn);
            z80.regs.pc = addr;
            z80.regs.wz = addr;
            z80.regs.iff1 = z80.regs.iff2; // RETN restores IFF1 from IFF2
        }

        // IM 0 / IM 1 / IM 2
        0x46 | 0x66 => {
            z80.regs.im = 0;
        }
        0x56 | 0x76 => {
            z80.regs.im = 1;
        }
        0x5E | 0x7E => {
            z80.regs.im = 2;
        }
        0x4E | 0x6E => {
            z80.regs.im = 0;
        } // undocumented: same as IM 0

        // IN r, (C)
        0x40 | 0x48 | 0x50 | 0x58 | 0x60 | 0x68 | 0x70 | 0x78 => {
            if exec_count == 0 {
                // Stage port address = BC, set WZ = BC+1 BEFORE any register changes
                z80.walker.staged.addr = z80.regs.bc;
                z80.regs.wz = z80.regs.bc.wrapping_add(1);
            } else {
                let val = z80.walker.staged.data_lo;
                let r = (opcode >> 3) & 0x07;
                // Set flags (SZ53P, H=0, N=0)
                let f = (z80.regs.f() & FLAG_C) | crate::alu::SZ53P[val as usize];
                z80.regs.set_f_q(f);
                if r != 6 {
                    // IN F, (C) = undocumented, flags only, no store
                    alu::write_r8(&mut z80.regs, r, val);
                }
            }
        }

        // OUT (C), r
        0x41 | 0x49 | 0x51 | 0x59 | 0x61 | 0x69 | 0x71 | 0x79 => {
            let r = (opcode >> 3) & 0x07;
            z80.walker.staged.addr = z80.regs.bc;
            z80.walker.staged.write_val = if r == 6 {
                0
            } else {
                alu::read_r8(&z80.regs, r)
            };
            z80.regs.wz = z80.regs.bc.wrapping_add(1);
        }

        // SBC HL, rr
        0x42 | 0x52 | 0x62 | 0x72 => {
            let rr = (opcode >> 4) & 0x03;
            let src = alu::read_rr(&z80.regs, rr);
            let hl = z80.regs.hl;
            let c = if z80.regs.flag(FLAG_C) { 1u32 } else { 0 };
            let result = (hl as u32).wrapping_sub(src as u32).wrapping_sub(c);
            let r16 = result as u16;

            let mut f = FLAG_N;
            f |= (r16 >> 8) as u8 & (FLAG_S | FLAG_3 | FLAG_5);
            if r16 == 0 {
                f |= FLAG_Z;
            }
            if result & 0x10000 != 0 {
                f |= FLAG_C;
            } // borrow
            if (hl ^ src) & (hl ^ r16) & 0x8000 != 0 {
                f |= FLAG_PV;
            }
            if (hl ^ src ^ r16) & 0x1000 != 0 {
                f |= FLAG_H;
            }

            z80.regs.hl = r16;
            z80.regs.set_f_q(f);
            z80.regs.wz = hl.wrapping_add(1);
        }

        // ADC HL, rr
        0x4A | 0x5A | 0x6A | 0x7A => {
            let rr = (opcode >> 4) & 0x03;
            let src = alu::read_rr(&z80.regs, rr);
            let hl = z80.regs.hl;
            let c = if z80.regs.flag(FLAG_C) { 1u32 } else { 0 };
            let result = hl as u32 + src as u32 + c;
            let r16 = result as u16;

            let mut f = 0u8;
            f |= (r16 >> 8) as u8 & (FLAG_S | FLAG_3 | FLAG_5);
            if r16 == 0 {
                f |= FLAG_Z;
            }
            if result > 0xFFFF {
                f |= FLAG_C;
            }
            if !(hl ^ src) & (hl ^ r16) & 0x8000 != 0 {
                f |= FLAG_PV;
            }
            if (hl ^ src ^ r16) & 0x1000 != 0 {
                f |= FLAG_H;
            }

            z80.regs.hl = r16;
            z80.regs.set_f_q(f);
            z80.regs.wz = hl.wrapping_add(1);
        }

        // LD (nn), rr (ED prefix)
        0x43 | 0x53 | 0x63 | 0x73 => {
            let rr = (opcode >> 4) & 0x03;
            let addr = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            let val = alu::read_rr(&z80.regs, rr);
            z80.walker.staged.addr = addr;
            z80.walker.staged.write_val = val as u8;
            z80.walker.staged.write_hi = (val >> 8) as u8;
            z80.regs.wz = addr.wrapping_add(1);
        }

        // LD rr, (nn) (ED prefix)
        0x4B | 0x5B | 0x6B | 0x7B => {
            if exec_count == 0 {
                let addr =
                    u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
                z80.walker.staged.addr = addr;
                z80.regs.wz = addr.wrapping_add(1);
            } else {
                let rr = (opcode >> 4) & 0x03;
                let val =
                    u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
                alu::write_rr(&mut z80.regs, rr, val);
            }
        }

        // RLD
        0x6F => {
            if exec_count == 0 {
                z80.walker.staged.addr = z80.regs.hl;
            } else {
                let a = z80.regs.a();
                let val = z80.walker.staged.data_lo;
                // A low nibble ← val high nibble; val = (val << 4) | (A low nibble)
                let new_a = (a & 0xF0) | (val >> 4);
                let new_val = ((val << 4) & 0xF0) | (a & 0x0F);
                z80.regs.set_a(new_a);
                z80.walker.staged.write_val = new_val;
                let f = crate::alu::SZ53P[new_a as usize] | (z80.regs.f() & FLAG_C);
                z80.regs.set_f_q(f);
                z80.regs.wz = z80.regs.hl.wrapping_add(1);
            }
        }

        // RRD
        0x67 => {
            if exec_count == 0 {
                z80.walker.staged.addr = z80.regs.hl;
            } else {
                let a = z80.regs.a();
                let val = z80.walker.staged.data_lo;
                let new_a = (a & 0xF0) | (val & 0x0F);
                let new_val = (a << 4) | (val >> 4);
                z80.regs.set_a(new_a);
                z80.walker.staged.write_val = new_val;
                let f = crate::alu::SZ53P[new_a as usize] | (z80.regs.f() & FLAG_C);
                z80.regs.set_f_q(f);
                z80.regs.wz = z80.regs.hl.wrapping_add(1);
            }
        }

        // LDI
        0xA0 => execute_ldi_ldd(z80, true),
        // LDD
        0xA8 => execute_ldi_ldd(z80, false),
        // LDIR
        0xB0 => {
            let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);
            execute_ldi_ldd(z80, true);
            if exec_count == 2 {
                if z80.regs.bc != 0 {
                    z80.regs.pc = z80.regs.pc.wrapping_sub(2);
                    z80.regs.wz = z80.regs.pc.wrapping_add(1);
                    repeat_yf_xf(z80);
                } else {
                    z80.walker.done = true;
                }
            }
        }
        // LDDR
        0xB8 => {
            let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);
            execute_ldi_ldd(z80, false);
            if exec_count == 2 {
                if z80.regs.bc != 0 {
                    z80.regs.pc = z80.regs.pc.wrapping_sub(2);
                    z80.regs.wz = z80.regs.pc.wrapping_add(1);
                    repeat_yf_xf(z80);
                } else {
                    z80.walker.done = true;
                }
            }
        }

        // CPI
        0xA1 => execute_cpi_cpd(z80, true, false),
        // CPD
        0xA9 => execute_cpi_cpd(z80, false, false),
        // CPIR
        0xB1 => execute_cpi_cpd(z80, true, true),
        // CPDR
        0xB9 => execute_cpi_cpd(z80, false, true),

        // INI
        0xA2 => execute_ini_ind(z80, true, false),
        // IND
        0xAA => execute_ini_ind(z80, false, false),
        // INIR
        0xB2 => execute_ini_ind(z80, true, true),
        // INDR
        0xBA => execute_ini_ind(z80, false, true),

        // OUTI
        0xA3 => execute_outi_outd(z80, true, false),
        // OUTD
        0xAB => execute_outi_outd(z80, false, false),
        // OTIR
        0xB3 => execute_outi_outd(z80, true, true),
        // OTDR
        0xBB => execute_outi_outd(z80, false, true),

        _ => {} // Undocumented ED opcodes = NOP
    }
}

// ============================================================================
// DD/FD prefix execute (IX/IY substitution)
// ============================================================================

/// Get the current index register value (IX for DD, IY for FD).
fn index_reg(z80: &Z80) -> u16 {
    match z80.walker.prefix.opcode_prefix() {
        Prefix::DD | Prefix::DDCB => z80.regs.ix,
        Prefix::FD | Prefix::FDCB => z80.regs.iy,
        _ => z80.regs.hl, // fallback
    }
}

/// Set the current index register.
fn set_index_reg(z80: &mut Z80, val: u16) {
    match z80.walker.prefix.opcode_prefix() {
        Prefix::DD | Prefix::DDCB => z80.regs.ix = val,
        Prefix::FD | Prefix::FDCB => z80.regs.iy = val,
        _ => z80.regs.hl = val,
    }
}

/// Compute indexed address: IX/IY + displacement.
fn indexed_addr(z80: &Z80) -> u16 {
    let base = index_reg(z80);
    let disp = z80.walker.staged.disp as i16;
    base.wrapping_add_signed(disp)
}

fn execute_dd_fd(z80: &mut Z80) {
    let opcode = z80.walker.opcode;
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);

    match opcode {
        // Indexed memory operations — (IX+d)/(IY+d)
        // LD r, (IX+d)
        0x46 | 0x4E | 0x56 | 0x5E | 0x66 | 0x6E | 0x7E => {
            if exec_count == 0 {
                let addr = indexed_addr(z80);
                z80.walker.staged.addr = addr;
                z80.regs.wz = addr;
            } else {
                let dst = (opcode >> 3) & 0x07;
                alu::write_r8(&mut z80.regs, dst, z80.walker.staged.data_lo);
            }
        }

        // LD (IX+d), r
        0x70..=0x75 | 0x77 => {
            let src = opcode & 0x07;
            let addr = indexed_addr(z80);
            z80.walker.staged.addr = addr;
            z80.walker.staged.write_val = alu::read_r8(&z80.regs, src);
            z80.regs.wz = addr;
        }

        // LD (IX+d), n
        0x36 => {
            let addr = indexed_addr(z80);
            z80.walker.staged.addr = addr;
            z80.walker.staged.write_val = z80.walker.staged.data_lo;
            z80.regs.wz = addr;
        }

        // ALU A, (IX+d)
        0x86 | 0x8E | 0x96 | 0x9E | 0xA6 | 0xAE | 0xB6 | 0xBE => {
            if exec_count == 0 {
                let addr = indexed_addr(z80);
                z80.walker.staged.addr = addr;
                z80.regs.wz = addr;
            } else {
                execute_alu_op(
                    &mut z80.regs,
                    (opcode >> 3) & 0x07,
                    z80.walker.staged.data_lo,
                );
            }
        }

        // INC (IX+d)
        0x34 => {
            if exec_count == 0 {
                let addr = indexed_addr(z80);
                z80.walker.staged.addr = addr;
                z80.regs.wz = addr;
            } else {
                let result = alu::inc8(&mut z80.regs, z80.walker.staged.data_lo);
                z80.walker.staged.write_val = result;
            }
        }

        // DEC (IX+d)
        0x35 => {
            if exec_count == 0 {
                let addr = indexed_addr(z80);
                z80.walker.staged.addr = addr;
                z80.regs.wz = addr;
            } else {
                let result = alu::dec8(&mut z80.regs, z80.walker.staged.data_lo);
                z80.walker.staged.write_val = result;
            }
        }

        // 16-bit operations on IX/IY

        // LD IX/IY, nn
        0x21 => {
            let val = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            set_index_reg(z80, val);
        }

        // ADD IX/IY, rr
        0x09 | 0x19 | 0x29 | 0x39 => {
            let rr_idx = (opcode >> 4) & 0x03;
            // rr=2 means IX/IY itself (not HL)
            let src = if rr_idx == 2 {
                index_reg(z80)
            } else {
                alu::read_rr(&z80.regs, rr_idx)
            };
            let idx = index_reg(z80);
            let result = alu::add16(&mut z80.regs, idx, src);
            set_index_reg(z80, result);
            z80.regs.wz = idx.wrapping_add(1);
        }

        // INC IX/IY
        0x23 => {
            let v = index_reg(z80).wrapping_add(1);
            set_index_reg(z80, v);
        }
        // DEC IX/IY
        0x2B => {
            let v = index_reg(z80).wrapping_sub(1);
            set_index_reg(z80, v);
        }

        // LD SP, IX/IY
        0xF9 => {
            z80.regs.sp = index_reg(z80);
        }

        // JP (IX/IY)
        0xE9 => {
            z80.regs.pc = index_reg(z80);
        }

        // PUSH IX/IY
        0xE5 => {
            z80.walker.staged.push_val = index_reg(z80);
        }

        // POP IX/IY
        0xE1 => {
            let val = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            set_index_reg(z80, val);
        }

        // LD (nn), IX/IY
        0x22 => {
            let addr = u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            let idx = index_reg(z80);
            z80.walker.staged.addr = addr;
            z80.walker.staged.write_val = idx as u8;
            z80.walker.staged.write_hi = (idx >> 8) as u8;
            z80.regs.wz = addr.wrapping_add(1);
        }

        // LD IX/IY, (nn)
        0x2A => {
            if exec_count == 0 {
                let addr =
                    u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
                z80.walker.staged.addr = addr;
                z80.regs.wz = addr.wrapping_add(1);
            } else {
                let val =
                    u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
                set_index_reg(z80, val);
            }
        }

        // EX (SP), IX/IY
        0xE3 => {
            let old_sp_val =
                u16::from_le_bytes([z80.walker.staged.data_lo, z80.walker.staged.data_hi]);
            z80.walker.staged.push_val = index_reg(z80);
            set_index_reg(z80, old_sp_val);
            z80.regs.wz = old_sp_val;
        }

        // Instructions that use H/L as 8-bit registers → IXH/IXL (undocumented)
        // LD r, r' where src or dst is H (4) or L (5) but NOT (HL) (6)
        0x40..=0x7F
            if opcode != 0x76 && (opcode & 0x07) != 0x06 && ((opcode >> 3) & 0x07) != 0x06 =>
        {
            let src_idx = opcode & 0x07;
            let dst_idx = (opcode >> 3) & 0x07;
            let is_ix = z80.walker.prefix.opcode_prefix() == Prefix::DD;
            let val = alu::read_r8_ix(&z80.regs, src_idx, is_ix);
            alu::write_r8_ix(&mut z80.regs, dst_idx, val, is_ix);
        }

        // LD r, n where r is H (4) or L (5)
        0x26 | 0x2E => {
            let dst = (opcode >> 3) & 0x07;
            let is_ix = z80.walker.prefix.opcode_prefix() == Prefix::DD;
            alu::write_r8_ix(&mut z80.regs, dst, z80.walker.staged.data_lo, is_ix);
        }

        // INC r / DEC r where r is H or L
        0x24 | 0x2C => {
            // INC IXH / INC IXL
            let r = (opcode >> 3) & 0x07;
            let is_ix = z80.walker.prefix.opcode_prefix() == Prefix::DD;
            let val = alu::read_r8_ix(&z80.regs, r, is_ix);
            let result = alu::inc8(&mut z80.regs, val);
            alu::write_r8_ix(&mut z80.regs, r, result, is_ix);
        }
        0x25 | 0x2D => {
            // DEC IXH / DEC IXL
            let r = (opcode >> 3) & 0x07;
            let is_ix = z80.walker.prefix.opcode_prefix() == Prefix::DD;
            let val = alu::read_r8_ix(&z80.regs, r, is_ix);
            let result = alu::dec8(&mut z80.regs, val);
            alu::write_r8_ix(&mut z80.regs, r, result, is_ix);
        }

        // ALU A, r where r is H (4) or L (5)
        0x84 | 0x85 | 0x8C | 0x8D | 0x94 | 0x95 | 0x9C | 0x9D | 0xA4 | 0xA5 | 0xAC | 0xAD
        | 0xB4 | 0xB5 | 0xBC | 0xBD => {
            let src = opcode & 0x07;
            let is_ix = z80.walker.prefix.opcode_prefix() == Prefix::DD;
            let val = alu::read_r8_ix(&z80.regs, src, is_ix);
            execute_alu_op(&mut z80.regs, (opcode >> 3) & 0x07, val);
        }

        // All other opcodes: fall through to unprefixed execute
        _ => {
            execute_unprefixed(z80);
        }
    }
}

// ============================================================================
// DDCB/FDCB prefix execute (indexed bit operations)
// ============================================================================

fn execute_ddcb(z80: &mut Z80) {
    let sub_opcode = z80.walker.opcode;
    let r = sub_opcode & 0x07;
    let op_type = sub_opcode >> 6;
    let bit_num = (sub_opcode >> 3) & 0x07;
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);

    if exec_count == 0 {
        // Stage addr = IX/IY + d, set WZ
        let addr = indexed_addr(z80);
        z80.walker.staged.addr = addr;
        z80.regs.wz = addr;
        return;
    }

    let val = z80.walker.staged.data_lo;

    let result = match op_type {
        0 => {
            // Rotate/shift
            execute_cb_rot(z80, (sub_opcode >> 3) & 0x07, val)
        }
        1 => {
            // BIT — uses WZ high byte for bits 3/5
            z80.regs.wz = z80.walker.staged.addr;
            alu::bit_hl(&mut z80.regs, bit_num, val);
            return; // No write-back for BIT
        }
        2 => alu::res(bit_num, val),
        3 => alu::set(bit_num, val),
        _ => unreachable!(),
    };

    z80.walker.staged.write_val = result;
    // Undocumented: DDCB SET/RES/rotate also stores result in register r (if r != 6)
    if r != 6 {
        alu::write_r8(&mut z80.regs, r, result);
    }
}

/// Execute LDI or LDD: block transfer single step.
/// Called from 3 Execute steps:
///   0: stage addr = HL (for ReadAddr)
///   1: stage addr = DE, write_val = data_lo (for WriteAddr)
///   2: update HL, DE, BC, flags
fn execute_ldi_ldd(z80: &mut Z80, increment: bool) {
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);

    match exec_count {
        0 => {
            // Stage read address = HL
            z80.walker.staged.addr = z80.regs.hl;
        }
        1 => {
            // Stage write address = DE, value = byte read from (HL)
            z80.walker.staged.addr = z80.regs.de;
            z80.walker.staged.write_val = z80.walker.staged.data_lo;
        }
        _ => {
            // Update registers and flags
            let byte = z80.walker.staged.data_lo;
            if increment {
                z80.regs.hl = z80.regs.hl.wrapping_add(1);
                z80.regs.de = z80.regs.de.wrapping_add(1);
            } else {
                z80.regs.hl = z80.regs.hl.wrapping_sub(1);
                z80.regs.de = z80.regs.de.wrapping_sub(1);
            }
            z80.regs.bc = z80.regs.bc.wrapping_sub(1);

            // Flags: H=0, N=0, PV=(BC!=0), bits 3/5 from A+byte
            let n = z80.regs.a().wrapping_add(byte);
            let mut f = z80.regs.f() & (FLAG_S | FLAG_Z | FLAG_C);
            if z80.regs.bc != 0 {
                f |= FLAG_PV;
            }
            if n & 0x02 != 0 {
                f |= FLAG_5;
            } // bit 1 of (A+byte) → flag 5
            f |= n & FLAG_3; // bit 3 of (A+byte) → flag 3
            z80.regs.set_f_q(f);
        }
    }
}

/// Execute CPI or CPD (and CPIR/CPDR).
/// Two Execute steps:
///   0: stage addr = HL
///   1: compare A with data_lo, update HL, BC, flags
fn execute_cpi_cpd(z80: &mut Z80, increment: bool, repeat: bool) {
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);

    match exec_count {
        0 => {
            z80.walker.staged.addr = z80.regs.hl;
        }
        _ => {
            let a = z80.regs.a();
            let val = z80.walker.staged.data_lo;

            // Compare: A - val (don't store result)
            let result = a.wrapping_sub(val);

            // Update HL and BC
            if increment {
                z80.regs.hl = z80.regs.hl.wrapping_add(1);
            } else {
                z80.regs.hl = z80.regs.hl.wrapping_sub(1);
            }
            z80.regs.bc = z80.regs.bc.wrapping_sub(1);

            // Flags
            let mut f = (z80.regs.f() & FLAG_C) | FLAG_N; // Preserve C, set N

            // S, Z from the subtraction result
            f |= result & FLAG_S;
            if result == 0 {
                f |= FLAG_Z;
            }

            // H from the subtraction
            if (a ^ val ^ result) & 0x10 != 0 {
                f |= FLAG_H;
            }

            // PV = BC != 0
            if z80.regs.bc != 0 {
                f |= FLAG_PV;
            }

            // Bits 3 and 5: from (A - val - H), not from the result directly
            let n = result.wrapping_sub(if f & FLAG_H != 0 { 1 } else { 0 });
            if n & 0x02 != 0 {
                f |= FLAG_5;
            } // bit 1 of n → flag 5
            f |= n & FLAG_3; // bit 3 of n → flag 3

            z80.regs.set_f_q(f);

            // MEMPTR: CPI/CPIR increments, CPD/CPDR decrements
            if increment {
                z80.regs.wz = z80.regs.wz.wrapping_add(1);
            } else {
                z80.regs.wz = z80.regs.wz.wrapping_sub(1);
            }

            // Repeat logic for CPIR/CPDR
            if repeat {
                if z80.regs.bc != 0 && result != 0 {
                    z80.regs.pc = z80.regs.pc.wrapping_sub(2);
                    z80.regs.wz = z80.regs.pc.wrapping_add(1);
                    repeat_yf_xf(z80);
                } else {
                    z80.walker.done = true;
                }
            }
        }
    }
}

/// Execute INI or IND (and INIR/INDR).
/// Three Execute steps:
///   0: decrement B, stage port addr = BC (B already decremented)
///   1: stage write addr = HL, write_val = data_lo (byte from port)
///   2: update HL, set flags
fn execute_ini_ind(z80: &mut Z80, increment: bool, repeat: bool) {
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);

    match exec_count {
        0 => {
            // Stage port address = ORIGINAL BC (before B decrement).
            // The Z80 puts the original B on the address bus, then decrements B internally.
            z80.walker.staged.addr = z80.regs.bc;
            // WZ = original BC ± 1
            if increment {
                z80.regs.wz = z80.regs.bc.wrapping_add(1);
            } else {
                z80.regs.wz = z80.regs.bc.wrapping_sub(1);
            }
            // Now decrement B
            let b = z80.regs.b().wrapping_sub(1);
            z80.regs.set_b(b);
        }
        1 => {
            // Stage write address = HL, value = byte read from port
            z80.walker.staged.addr = z80.regs.hl;
            z80.walker.staged.write_val = z80.walker.staged.data_lo;
        }
        _ => {
            // Update HL
            if increment {
                z80.regs.hl = z80.regs.hl.wrapping_add(1);
            } else {
                z80.regs.hl = z80.regs.hl.wrapping_sub(1);
            }

            let b_after = z80.regs.b(); // already decremented
            let c_stepped = if increment {
                z80.regs.c().wrapping_add(1)
            } else {
                z80.regs.c().wrapping_sub(1)
            };
            let f = block_io_flags(z80.walker.staged.data_lo, c_stepped, b_after);
            z80.regs.set_f_q(f);

            // The repeat cycle leaves WZ at the rewound PC + 1.
            // Rak 1.2a's self-modifying INIR/INDR cases expose this value;
            // see https://github.com/emu198x/emu198x/blob/main/test-data/z80-output-repeat-wz.md for boundary evidence.
            if repeat {
                if b_after != 0 {
                    z80.regs.pc = z80.regs.pc.wrapping_sub(2);
                    z80.regs.wz = z80.regs.pc.wrapping_add(1);
                    repeat_block_io_flags(z80, b_after);
                } else {
                    z80.walker.done = true;
                }
            }
        }
    }
}

/// Execute OUTI or OUTD (and OTIR/OTDR).
/// Three Execute steps:
///   0: stage read addr = HL
///   1: decrement B, stage port addr = BC (B decremented), write_val = data_lo
///   2: update HL, set flags
fn execute_outi_outd(z80: &mut Z80, increment: bool, repeat: bool) {
    let exec_count = count_executes_before(z80.walker.sequence, z80.walker.step_idx);

    match exec_count {
        0 => {
            // Stage read address = HL (for ReadAddr)
            z80.walker.staged.addr = z80.regs.hl;
        }
        1 => {
            // Decrement B
            let b = z80.regs.b().wrapping_sub(1);
            z80.regs.set_b(b);
            // Stage port address = BC (with B decremented), data = byte from (HL)
            z80.walker.staged.addr = z80.regs.bc;
            z80.walker.staged.write_val = z80.walker.staged.data_lo;
        }
        _ => {
            // Update HL
            if increment {
                z80.regs.hl = z80.regs.hl.wrapping_add(1);
            } else {
                z80.regs.hl = z80.regs.hl.wrapping_sub(1);
            }

            let b_after = z80.regs.b(); // already decremented
            let f = block_io_flags(z80.walker.staged.data_lo, z80.regs.l(), b_after);
            z80.regs.set_f_q(f);

            // MEMPTR
            if increment {
                z80.regs.wz = z80.regs.bc.wrapping_add(1);
            } else {
                z80.regs.wz = z80.regs.bc.wrapping_sub(1);
            }

            // A non-final iteration overwrites the port-derived value.
            // The die-derived Perfect Z80 probe agrees on PC + 1;
            // the terminating iteration retains BC +/- 1 above.
            // See https://github.com/emu198x/emu198x/blob/main/test-data/z80-output-repeat-wz.md.
            if repeat {
                if b_after != 0 {
                    z80.regs.pc = z80.regs.pc.wrapping_sub(2);
                    z80.regs.wz = z80.regs.pc.wrapping_add(1);
                    repeat_block_io_flags(z80, b_after);
                } else {
                    z80.walker.done = true;
                }
            }
        }
    }
}

/// F after one step of INI, IND, OUTI or OUTD.
///
/// `byte` is the value transferred and `b_after` is B after its decrement.
/// `addend` is the 8-bit register value the CPU adds to `byte`:
///
/// - INI: C + 1, wrapped to 8 bits
/// - IND: C - 1, wrapped to 8 bits
/// - OUTI and OUTD: L after HL has been stepped
///
/// With k = `byte` + `addend`, not wrapped:
///
/// - SF, ZF, YF and XF describe the decremented B
/// - NF is bit 7 of `byte`
/// - HF and CF are both set if k is above 255
/// - PF is set if (k & 7) xor B has an even number of 1 bits
///
/// The source doesn't say which B the PF formula means. This uses the
/// decremented one, the same value that sets SF and ZF.
///
/// Source: Sean Young, "The Undocumented Z80 Documented", section 4.3,
/// "I/O Block Instructions".
fn block_io_flags(byte: u8, addend: u8, b_after: u8) -> u8 {
    let (k, carry) = byte.overflowing_add(addend);

    let mut f = b_after & (FLAG_S | FLAG_5 | FLAG_3);
    if b_after == 0 {
        f |= FLAG_Z;
    }
    if byte & 0x80 != 0 {
        f |= FLAG_N;
    }
    if carry {
        f |= FLAG_H | FLAG_C;
    }
    if ((k & 0x07) ^ b_after).count_ones().is_multiple_of(2) {
        f |= FLAG_PV;
    }
    f
}

/// Apply the YF/XF change shared by every repeating block instruction.
///
/// When the instruction is going to repeat, YF becomes bit 13 of PC and XF
/// becomes bit 11, where PC is the address of the ED prefix. Call this after
/// PC has been moved back. All other flags keep their single-step values.
///
/// Source: David Banks, "Undocumented Flags" (Z80Decoder wiki).
fn repeat_yf_xf(z80: &mut Z80) {
    let [pc_high, _] = z80.regs.pc.to_be_bytes();
    // Bits 13 and 11 of PC are bits 5 and 3 of its high byte.
    let f = (z80.regs.f() & !(FLAG_5 | FLAG_3)) | (pc_high & (FLAG_5 | FLAG_3));
    z80.regs.set_f_q(f);
}

/// Adjust the flags of INIR, INDR, OTIR or OTDR when it is going to repeat.
///
/// F must hold the single-step result, so NF is bit 7 of the transferred
/// byte. `b_after` is B after its decrement. HF and PF depend on CF and NF:
///
/// | CF | NF | PF toggled by parity of | HF                         |
/// |----|----|-------------------------|----------------------------|
/// | 1  | 1  | (B - 1) & 7             | set if B's low nibble is 0 |
/// | 1  | 0  | (B + 1) & 7             | set if B's low nibble is F |
/// | 0  | -  | B & 7                   | unchanged                  |
///
/// Source: David Banks, "Undocumented Flags" (Z80Decoder wiki); confirmed on
/// real chips by Peter Helcmanovsky's "Z80 Block Flags Test".
fn repeat_block_io_flags(z80: &mut Z80, b_after: u8) {
    repeat_yf_xf(z80);

    let mut f = z80.regs.f();
    let carry = f & FLAG_C != 0;
    let byte_bit_7 = f & FLAG_N != 0;

    let (parity_of, half_carry) = match (carry, byte_bit_7) {
        (true, true) => (b_after.wrapping_sub(1), b_after & 0x0F == 0x00),
        (true, false) => (b_after.wrapping_add(1), b_after & 0x0F == 0x0F),
        (false, _) => (b_after, f & FLAG_H != 0),
    };

    // An odd number of 1 bits flips PF; an even number leaves it alone.
    if (parity_of & 0x07).count_ones() % 2 == 1 {
        f ^= FLAG_PV;
    }
    f &= !FLAG_H;
    if half_carry {
        f |= FLAG_H;
    }
    z80.regs.set_f_q(f);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// F after the block I/O repeat adjustment, given the single-step F.
    fn block_io_repeat(pc: u16, f: u8, b_after: u8) -> u8 {
        let mut z80 = Z80::new();
        z80.regs.pc = pc;
        z80.regs.set_f(f);
        repeat_block_io_flags(&mut z80, b_after);
        assert_eq!(z80.regs.q, z80.regs.f(), "Q must follow F");
        z80.regs.f()
    }

    #[test]
    fn repeat_copies_pc_bits_13_and_11_to_yf_and_xf() {
        for (pc, f, expected) in [
            (0x2000, 0xFF, 0xF7), // bit 13 only: XF cleared
            (0x0800, 0xFF, 0xDF), // bit 11 only: YF cleared
            (0xD7FF, 0xFF, 0xD7), // every bit except 13 and 11
            (0x2800, 0x00, 0x28), // both bits, nothing else set
        ] {
            let mut z80 = Z80::new();
            z80.regs.pc = pc;
            z80.regs.set_f(f);
            repeat_yf_xf(&mut z80);
            assert_eq!(z80.regs.f(), expected, "PC={pc:04X} F={f:02X}");
            assert_eq!(z80.regs.q, expected, "Q must follow F");
        }
    }

    #[test]
    fn repeating_ldxr_and_cpxr_take_yf_and_xf_from_pc() {
        // (HL) = 0, so A alone decides the single-step YF and XF. Each PC
        // asks for the opposite: A=10 gives 0/0, A=1A gives 1/1.
        for (opcode, other_flags) in [
            (0xB0, FLAG_PV),          // LDIR
            (0xB8, FLAG_PV),          // LDDR
            (0xB1, FLAG_PV | FLAG_N), // CPIR
            (0xB9, FLAG_PV | FLAG_N), // CPDR
        ] {
            for (pc, a, yf_xf) in [(0x2800, 0x10, 0x28), (0x1000, 0x1A, 0x00)] {
                let mut z80 = Z80::new();
                z80.regs.pc = pc;
                z80.regs.set_a(a);
                z80.regs.set_f(0);
                z80.regs.hl = 0x8000;
                z80.regs.de = 0x9000;
                z80.regs.bc = 2;

                // One repeating iteration is 21 T-states.
                for _ in 0..42 {
                    z80.tick();
                    if z80.mreq && z80.rd {
                        z80.data_in = match z80.addr {
                            addr if addr == pc => 0xED,
                            addr if addr == pc + 1 => opcode,
                            _ => 0,
                        };
                    }
                }

                assert_eq!(z80.regs.pc, pc, "ED {opcode:02X} should repeat");
                assert_eq!(
                    z80.regs.f(),
                    other_flags | yf_xf,
                    "ED {opcode:02X} at {pc:04X}"
                );
            }
        }
    }

    #[test]
    fn block_io_repeat_with_carry_and_byte_bit_7_set() {
        for (f, b_after, expected) in [
            (0x13, 0x10, 0x17), // B-1 ends 111, odd: PF flips on; HF set
            (0x17, 0x10, 0x13), // the same, PF flips off
            (0x13, 0x14, 0x03), // B-1 ends 011, even: PF stays; HF clear
            (0x17, 0x14, 0x07), // the same, PF stays on
            (0x13, 0x1F, 0x03), // B-1 ends 110, even; low nibble F: HF clear
        ] {
            assert_eq!(
                block_io_repeat(0, f, b_after),
                expected,
                "F={f:02X} B={b_after:02X}"
            );
        }
    }

    #[test]
    fn block_io_repeat_with_carry_and_byte_bit_7_clear() {
        for (f, b_after, expected) in [
            (0x11, 0x1F, 0x11), // B+1 ends 000, even: PF stays; HF set
            (0x15, 0x1F, 0x15), // the same, PF stays on
            (0x11, 0x10, 0x05), // B+1 ends 001, odd: PF flips on; HF clear
            (0x15, 0x10, 0x01), // the same, PF flips off
            (0x15, 0x12, 0x05), // B+1 ends 011, even: PF stays; HF clear
        ] {
            assert_eq!(
                block_io_repeat(0, f, b_after),
                expected,
                "F={f:02X} B={b_after:02X}"
            );
        }
    }

    #[test]
    fn block_io_repeat_with_carry_clear() {
        for (f, b_after, expected) in [
            (0x00, 0x1F, 0x04), // B ends 111, odd: PF flips on
            (0x04, 0x1F, 0x00), // the same, PF flips off
            (0x02, 0x13, 0x02), // B ends 011, even: PF stays
            (0x06, 0x10, 0x06), // B ends 000, even; low nibble 0: HF stays clear
            (0x10, 0x11, 0x14), // B ends 001, odd: PF flips on; HF stays set
        ] {
            assert_eq!(
                block_io_repeat(0, f, b_after),
                expected,
                "F={f:02X} B={b_after:02X}"
            );
        }
    }

    #[test]
    fn block_io_repeat_also_takes_yf_and_xf_from_pc() {
        // B=10 ends 000, so PF stays and only YF/XF change.
        assert_eq!(block_io_repeat(0x2800, 0x00, 0x10), 0x28);
        assert_eq!(block_io_repeat(0xD7FF, 0x28, 0x10), 0x00);
    }

    #[test]
    fn block_io_flags_match_values_worked_by_hand() {
        // (byte, addend, B after, F)
        for (byte, addend, b_after, expected) in [
            // SF, ZF, YF and XF from B. k = 0, so PF is the parity of B.
            (0x00, 0x00, 0x00, 0x44), // ZF; no 1 bits: PF
            (0x00, 0x00, 0x01, 0x00), // every flag clear
            (0x00, 0x00, 0x80, 0x80), // SF
            (0x00, 0x00, 0x20, 0x20), // YF
            (0x00, 0x00, 0x08, 0x08), // XF
            (0x00, 0x00, 0x30, 0x24), // YF; two 1 bits: PF
            // NF from bit 7 of the byte, not of the addend or the sum.
            (0x80, 0x00, 0x01, 0x02),
            (0x00, 0x80, 0x01, 0x00),
            (0x7F, 0x01, 0x01, 0x00), // k = 80
            // HF and CF: k = FF, then k = 100.
            (0x7F, 0x80, 0x01, 0x04), // 7 xor 1 = 6: PF
            (0x7F, 0x81, 0x01, 0x11), // 0 xor 1 = 1: no PF
            (0x80, 0x80, 0x01, 0x13), // the same, with NF
            // PF takes only the low three bits of k.
            (0x01, 0x00, 0x01, 0x04), // 1 xor 1 = 0: PF
            (0x08, 0x00, 0x01, 0x00), // 0 xor 1 = 1: no PF
            // k = 1FE; 6 xor FF = F9, six 1 bits: every flag but ZF.
            (0xFF, 0xFF, 0xFF, 0xBF),
        ] {
            assert_eq!(
                block_io_flags(byte, addend, b_after),
                expected,
                "byte={byte:02X} addend={addend:02X} B={b_after:02X}"
            );
        }
    }

    /// F after one block I/O instruction that transfers `byte`.
    fn run_block_io(opcode: u8, bc: u16, hl: u16, byte: u8, f: u8) -> u8 {
        let mut z80 = Z80::new();
        z80.regs.pc = 0x1000;
        z80.regs.bc = bc;
        z80.regs.hl = hl;
        z80.regs.set_f(f);

        // One non-repeating block I/O instruction is 16 T-states.
        for _ in 0..32 {
            z80.tick();
            if z80.mreq && z80.rd {
                z80.data_in = match z80.addr {
                    0x1000 => 0xED,
                    0x1001 => opcode,
                    _ => byte,
                };
            } else if z80.iorq && z80.rd {
                z80.data_in = byte;
            }
        }
        assert_eq!(z80.regs.pc, 0x1002);
        assert_eq!(z80.regs.b(), (bc >> 8) as u8 - 1);
        assert_eq!(z80.regs.q, z80.regs.f(), "Q must follow F");
        z80.regs.f()
    }

    #[test]
    fn block_io_instructions_add_the_stepped_register() {
        const INI: u8 = 0xA2;
        const IND: u8 = 0xAA;
        const OUTI: u8 = 0xA3;
        const OUTD: u8 = 0xAB;

        // B goes from 2 to 1, so SF, ZF, YF and XF are clear.
        for (opcode, bc, hl, byte, expected) in [
            // The stepped register is 80, either side of the carry boundary.
            (INI, 0x027F, 0x8010, 0x7F, 0x04), // k = FF
            (INI, 0x027F, 0x8010, 0x80, 0x13), // k = 100
            (IND, 0x0281, 0x8010, 0x7F, 0x04),
            (IND, 0x0281, 0x8010, 0x80, 0x13),
            (OUTI, 0x0210, 0x807F, 0x7F, 0x04),
            (OUTI, 0x0210, 0x807F, 0x80, 0x13),
            (OUTD, 0x0210, 0x8081, 0x7F, 0x04),
            (OUTD, 0x0210, 0x8081, 0x80, 0x13),
            // FF steps up to 00, so k = FF: no carry, and 7 xor 1 gives PF.
            (INI, 0x02FF, 0x8010, 0xFF, 0x06),
            (OUTI, 0x0210, 0x80FF, 0xFF, 0x06),
            // 00 steps down to FF, so k = 100: carry, and 0 xor 1 gives no PF.
            (IND, 0x0200, 0x8010, 0x01, 0x11),
            (OUTD, 0x0210, 0x8000, 0x01, 0x11),
        ] {
            // The old F must not leak into the result.
            for old_f in [0x00, 0xFF] {
                assert_eq!(
                    run_block_io(opcode, bc, hl, byte, old_f),
                    expected,
                    "ED {opcode:02X} BC={bc:04X} HL={hl:04X} byte={byte:02X} F={old_f:02X}"
                );
            }
        }
    }
}
