//! Seta's ST018: a little ARM computer (an ARMv3 CPU, the same family as the Game Boy
//! Advance's, but older) inside the cartridge of Hayazashi Nidan Morita Shogi 2. It plays
//! shogi (Japanese chess) against you. The SNES and the ARM talk one byte at a time
//! through a few ports.
//!
//! Its programs (128 KB, plus 32 KB of tables) belong to Seta, so they come from the
//! firmware file st018.rom.
//!
//! Written from the nocash "fullsnes" document (and its ARM CPU chapter). Nobody has
//! measured the chip's timing, so every instruction takes one tick of its 21.44 MHz clock.

/// The CPU's modes (the low 5 bits of CPSR).
const USR: u32 = 0x10;
const FIQ: u32 = 0x11;
const IRQ: u32 = 0x12;
const SVC: u32 = 0x13;
const ABT: u32 = 0x17;
const UND: u32 = 0x1b;

// The flags in CPSR.
const N: u32 = 1 << 31;
const Z: u32 = 1 << 30;
const C: u32 = 1 << 29;
const V: u32 = 1 << 28;
const I_BIT: u32 = 1 << 7;
const F_BIT: u32 = 1 << 6;

// The status bits both sides can see.
const TO_SNES: u8 = 0x01; // the ARM left a byte for the SNES
const FLAG: u8 = 0x04; // the ARM waved at the SNES
const TO_ARM: u8 = 0x08; // the SNES left a byte for the ARM

pub struct St018 {
    /// 128 KB of program (read 32 bits at a time) and 32 KB of tables (8 bits at a time).
    program: Vec<u8>,
    tables: Vec<u8>,
    /// 16 KB of RAM.
    pub ram: Vec<u8>,

    /// R0-R15 as the current mode sees them. R15 is the address of the instruction
    /// running now (reading it as an operand gives that + 8, like the real pipeline).
    pub r: [u32; 16],
    pub cpsr: u32,
    /// The registers each mode keeps for itself: R8-R14 for FIQ, R13-R14 for the others,
    /// and the saved CPSR of each exception mode.
    fiq_r8_14: [u32; 7],
    usr_r8_14: [u32; 7],
    banked_r13_14: [[u32; 2]; 6],
    spsr: [u32; 6],

    // The ports between the SNES and the ARM.
    status: u8,
    to_snes: u8,
    to_arm: u8,
    config: [u8; 4],
    /// The SNES is holding the ARM in reset.
    pub held: bool,

    clock_hz: u64,
    pub master_hz: u64,
    master: u64,
    remainder: u64,
    pub instructions: u64,
}

/// Which slot in the banked lists a mode uses (usr/sys = 0).
fn bank_of(mode: u32) -> usize {
    match mode & 0x1f {
        FIQ => 1,
        IRQ => 2,
        SVC => 3,
        ABT => 4,
        UND => 5,
        _ => 0,
    }
}

impl St018 {
    /// Build the chip from st018.rom (128 KB of program, then 32 KB of tables).
    pub fn new(firmware: &[u8]) -> Result<St018, String> {
        if firmware.len() != 0x28000 {
            return Err(format!("st018.rom should be 163840 bytes, not {}", firmware.len()));
        }
        let mut chip = St018 {
            program: firmware[..0x20000].to_vec(),
            tables: firmware[0x20000..].to_vec(),
            ram: vec![0; 0x4000],
            r: [0; 16],
            cpsr: SVC | I_BIT | F_BIT,
            fiq_r8_14: [0; 7],
            usr_r8_14: [0; 7],
            banked_r13_14: [[0; 2]; 6],
            spsr: [0; 6],
            status: 0,
            to_snes: 0,
            to_arm: 0,
            config: [0; 4],
            held: false,
            clock_hz: 21_440_000,
            master_hz: 21_477_273,
            master: 0,
            remainder: 0,
            instructions: 0,
        };
        chip.reset();
        Ok(chip)
    }

    /// The reset wire: supervisor mode, interrupts off, start at address 0.
    pub fn reset(&mut self) {
        self.set_mode(SVC);
        self.cpsr = SVC | I_BIT | F_BIT;
        self.r[15] = 0;
        self.status = 0;
    }

    // ---------- the SNES side ($3800-$3804 in banks $00-$3F and $80-$BF) ----------

    /// The SNES's status port. Bits 6 and 7 say "ready"; nobody knows exactly when real
    /// hardware clears them, so here they're always set.
    fn snes_status(&self) -> u8 { (self.status & (TO_SNES | FLAG)) | 0xc0 }

    pub fn snes_read(&mut self, addr: u16) -> Option<u8> {
        match addr & 0xff {
            0x00 => {
                self.status &= !TO_SNES;
                Some(self.to_snes)
            }
            0x02 => {
                self.status &= !FLAG;
                Some(0)
            }
            0x04 => Some(self.snes_status()),
            _ => None,
        }
    }

    pub fn snes_write(&mut self, addr: u16, value: u8) {
        match addr & 0xff {
            0x02 => {
                self.to_arm = value;
                self.status |= TO_ARM;
            }
            0x04 => {
                // Bit 0 holds the ARM in reset; letting go starts it from the top.
                let hold = value & 1 != 0;
                if hold { self.reset(); }
                self.held = hold;
            }
            _ => {}
        }
    }

    // ---------- memory, as the ARM sees it ----------

    fn read8(&mut self, addr: u32) -> u8 {
        match addr >> 29 {
            0 => self.program[addr as usize & 0x1ffff],
            2 => self.read_io(addr),
            5 => self.tables[addr as usize & 0x7fff],
            7 => self.ram[addr as usize & 0x3fff],
            _ => 0,
        }
    }

    /// A 32-bit read. A read from an address that isn't a multiple of 4 gets the word
    /// around it, turned so the addressed byte is at the bottom (like every ARM does).
    fn read32(&mut self, addr: u32) -> u32 {
        let base = addr & !3;
        let word = match base >> 29 {
            0 => { let i = base as usize & 0x1ffff; u32::from_le_bytes(self.program[i..i + 4].try_into().unwrap()) }
            7 => { let i = base as usize & 0x3fff; u32::from_le_bytes(self.ram[i..i + 4].try_into().unwrap()) }
            _ => (0..4).fold(0, |w, k| w | (self.read8(base + k) as u32) << (8 * k)),
        };
        word.rotate_right((addr & 3) * 8)
    }

    fn write8(&mut self, addr: u32, value: u8) {
        match addr >> 29 {
            2 => self.write_io(addr, value),
            7 => self.ram[addr as usize & 0x3fff] = value,
            _ => {}
        }
    }

    /// A 32-bit write always lands on the multiple of 4 below the address.
    fn write32(&mut self, addr: u32, value: u32) {
        let base = addr & !3;
        if base >> 29 == 7 {
            let i = base as usize & 0x3fff;
            self.ram[i..i + 4].copy_from_slice(&value.to_le_bytes());
        } else {
            self.write8(base, value as u8);
        }
    }

    fn read_io(&mut self, addr: u32) -> u8 {
        match addr & 0xff {
            0x10 => {
                self.status &= !TO_ARM;
                self.to_arm
            }
            0x20 => self.status & (TO_SNES | TO_ARM),
            _ => 0,
        }
    }

    fn write_io(&mut self, addr: u32, value: u8) {
        match addr & 0xff {
            0x00 => {
                self.to_snes = value;
                self.status |= TO_SNES;
            }
            0x10 => self.status |= FLAG,
            a @ (0x20 | 0x24 | 0x28 | 0x2c) => self.config[(a as usize - 0x20) / 4] = value,
            _ => {}
        }
    }

    // ---------- registers and modes ----------

    fn mode(&self) -> u32 { self.cpsr & 0x1f }

    /// Switch to another mode: put away this mode's own registers and bring out the new one's.
    fn set_mode(&mut self, new: u32) {
        let old = self.mode();
        let (ob, nb) = (bank_of(old), bank_of(new));
        if ob != nb {
            self.banked_r13_14[ob] = [self.r[13], self.r[14]];
            if old == FIQ {
                self.fiq_r8_14[..5].copy_from_slice(&self.r[8..13]);
                self.r[8..13].copy_from_slice(&self.usr_r8_14[..5]);
            }
            if new == FIQ {
                self.usr_r8_14[..5].copy_from_slice(&self.r[8..13]);
                self.r[8..13].copy_from_slice(&self.fiq_r8_14[..5]);
            }
            [self.r[13], self.r[14]] = self.banked_r13_14[nb];
        }
        self.cpsr = (self.cpsr & !0x1f) | new;
    }

    fn set_cpsr(&mut self, value: u32) {
        self.set_mode(value & 0x1f);
        self.cpsr = value;
    }

    /// The saved CPSR of this mode (user mode doesn't have one: it gets CPSR).
    fn spsr(&self) -> u32 {
        match bank_of(self.mode()) { 0 => self.cpsr, b => self.spsr[b] }
    }

    fn set_spsr(&mut self, v: u32) {
        let b = bank_of(self.mode());
        if b != 0 { self.spsr[b] = v; }
    }

    /// Go to an exception: save CPSR and the return address, switch mode, jump to the vector.
    fn exception(&mut self, mode: u32, vector: u32, return_to: u32) {
        let old = self.cpsr;
        self.set_mode(mode);
        self.spsr[bank_of(mode)] = old;
        self.r[14] = return_to;
        self.cpsr |= I_BIT;
        self.r[15] = vector;
    }

    /// A register as an instruction's operand (R15 = this instruction + 8, or + `pc_extra`).
    fn reg(&self, i: u32, pc_extra: u32) -> u32 {
        if i == 15 { self.r[15].wrapping_add(pc_extra) } else { self.r[i as usize] }
    }

    // ---------- running ----------

    /// Run until the SNES master clock reaches `now`.
    pub fn run_until(&mut self, now: u64) {
        if now <= self.master { return; }
        let total = (now - self.master) * self.clock_hz + self.remainder;
        self.master = now;
        self.remainder = total % self.master_hz;
        if self.held { return; }
        for _ in 0..total / self.master_hz {
            self.step();
        }
    }

    fn condition(&self, cond: u32) -> bool {
        let f = self.cpsr;
        let (n, z, c, v) = (f & N != 0, f & Z != 0, f & C != 0, f & V != 0);
        match cond {
            0x0 => z,
            0x1 => !z,
            0x2 => c,
            0x3 => !c,
            0x4 => n,
            0x5 => !n,
            0x6 => v,
            0x7 => !v,
            0x8 => c && !z,
            0x9 => !c || z,
            0xa => n == v,
            0xb => n != v,
            0xc => !z && n == v,
            0xd => z || n != v,
            0xe => true,
            _ => false,
        }
    }

    /// Run one instruction.
    pub fn step(&mut self) {
        let pc = self.r[15];
        let op = self.read32(pc);
        self.r[15] = pc.wrapping_add(4);
        self.instructions += 1;
        if !self.condition(op >> 28) { return; }
        // While it runs, R15 holds this instruction's address (operands add 8 themselves).
        self.r[15] = pc;
        let next = pc.wrapping_add(4);
        let jumped = match (op >> 25) & 7 {
            0 if op & 0x0fc0_00f0 == 0x0000_0090 => self.multiply(op),
            0 if op & 0x0fb0_0ff0 == 0x0100_0090 => self.swap(op),
            0 if op & 0x0fbf_0fff == 0x010f_0000 => {
                // MRS: copy CPSR or SPSR into a register.
                let v = if op & (1 << 22) != 0 { self.spsr() } else { self.cpsr };
                self.r[(op >> 12) as usize & 0xf] = v;
                false
            }
            0 if op & 0x0fb0_fff0 == 0x0120_f000 => { let v = self.reg(op & 0xf, 8); self.msr(op, v); false }
            1 if op & 0x0fb0_f000 == 0x0320_f000 => { let (v, _) = self.immediate(op); self.msr(op, v); false }
            0 | 1 => self.data_processing(op),
            2 | 3 if op & 0x0200_0010 == 0x0200_0010 => { self.exception(UND, 0x04, next); true }
            2 | 3 => self.single_transfer(op),
            4 => self.block_transfer(op),
            5 => {
                // B / BL
                if op & (1 << 24) != 0 { self.r[14] = next; }
                let offset = ((op << 8) as i32 >> 6) as u32;
                self.r[15] = pc.wrapping_add(8).wrapping_add(offset);
                true
            }
            7 if op & (1 << 24) != 0 => { self.exception(SVC, 0x08, next); true } // SWI
            // There's no coprocessor, so its instructions are "undefined".
            _ => { self.exception(UND, 0x04, next); true }
        };
        if !jumped { self.r[15] = next; }
    }

    /// MSR: write CPSR or SPSR. Bit 19 = the flags may change, bit 16 = the control bits
    /// (mode and interrupt switches; not allowed in user mode).
    fn msr(&mut self, op: u32, v: u32) {
        let mut mask = 0;
        if op & (1 << 19) != 0 { mask |= 0xf000_0000; }
        if op & (1 << 16) != 0 && self.mode() != USR { mask |= 0xff; }
        if op & (1 << 22) != 0 {
            let s = self.spsr();
            self.set_spsr((s & !mask) | (v & mask));
        } else {
            let c = self.cpsr;
            self.set_cpsr((c & !mask) | (v & mask));
        }
    }

    /// An 8-bit number turned right by an even amount, and the carry it gives.
    fn immediate(&self, op: u32) -> (u32, bool) {
        let rot = ((op >> 8) & 0xf) * 2;
        let v = (op & 0xff).rotate_right(rot);
        (v, if rot == 0 { self.cpsr & C != 0 } else { v & 0x8000_0000 != 0 })
    }

    /// The shifted-register operand (used by the math instructions and by LDR/STR), and the
    /// carry that falls out of the shift.
    fn shifted_register(&self, op: u32, allow_register_amount: bool) -> (u32, bool) {
        let carry = self.cpsr & C != 0;
        let kind = (op >> 5) & 3;
        if allow_register_amount && op & 0x10 != 0 {
            // Shift by the bottom byte of a register. (R15 reads 12 ahead here.)
            let rm = self.reg(op & 0xf, 12);
            let amount = self.r[(op >> 8) as usize & 0xf] & 0xff;
            if amount == 0 { return (rm, carry); }
            return match kind {
                0 => match amount {
                    1..=31 => (rm << amount, rm >> (32 - amount) & 1 != 0),
                    32 => (0, rm & 1 != 0),
                    _ => (0, false),
                },
                1 => match amount {
                    1..=31 => (rm >> amount, rm >> (amount - 1) & 1 != 0),
                    32 => (0, rm >> 31 != 0),
                    _ => (0, false),
                },
                2 => {
                    if amount >= 32 {
                        let s = ((rm as i32) >> 31) as u32;
                        (s, s & 1 != 0)
                    } else {
                        (((rm as i32) >> amount) as u32, rm >> (amount - 1) & 1 != 0)
                    }
                }
                _ => {
                    let r = amount & 31;
                    if r == 0 { (rm, rm >> 31 != 0) } else { (rm.rotate_right(r), rm >> (r - 1) & 1 != 0) }
                }
            };
        }
        let rm = self.reg(op & 0xf, 8);
        let amount = (op >> 7) & 0x1f;
        match (kind, amount) {
            (0, 0) => (rm, carry),
            (0, a) => (rm << a, rm >> (32 - a) & 1 != 0),
            (1, 0) => (0, rm >> 31 != 0), // LSR #32
            (1, a) => (rm >> a, rm >> (a - 1) & 1 != 0),
            (2, 0) => { let s = ((rm as i32) >> 31) as u32; (s, s & 1 != 0) } // ASR #32
            (2, a) => (((rm as i32) >> a) as u32, rm >> (a - 1) & 1 != 0),
            (_, 0) => (((carry as u32) << 31) | (rm >> 1), rm & 1 != 0), // RRX
            (_, a) => (rm.rotate_right(a), rm >> (a - 1) & 1 != 0),
        }
    }

    /// AND, EOR, SUB, RSB, ADD, ADC, SBC, RSC, TST, TEQ, CMP, CMN, ORR, MOV, BIC, MVN.
    /// Returns true if it wrote R15 (a jump).
    fn data_processing(&mut self, op: u32) -> bool {
        let (b, shift_carry) = if op & (1 << 25) != 0 { self.immediate(op) } else { self.shifted_register(op, true) };
        let register_shift = op & (1 << 25) == 0 && op & 0x10 != 0;
        let a = self.reg((op >> 16) & 0xf, if register_shift { 12 } else { 8 });
        let set_flags = op & (1 << 20) != 0;
        let rd = (op >> 12) & 0xf;
        let carry_in = self.cpsr & C != 0;
        let opcode = (op >> 21) & 0xf;

        // (result, carry out, overflow) — None for overflow = the logic ones that keep V.
        let add = |x: u32, y: u32, c: bool| {
            let full = x as u64 + y as u64 + c as u64;
            let r = full as u32;
            (r, full > 0xffff_ffff, Some(!(x ^ y) & (x ^ r) & 0x8000_0000 != 0))
        };
        let (result, carry, overflow) = match opcode {
            0x0 | 0x8 => (a & b, shift_carry, None),
            0x1 | 0x9 => (a ^ b, shift_carry, None),
            0x2 | 0xa => add(a, !b, true),
            0x3 => add(b, !a, true),
            0x4 | 0xb => add(a, b, false),
            0x5 => add(a, b, carry_in),
            0x6 => add(a, !b, carry_in),
            0x7 => add(b, !a, carry_in),
            0xc => (a | b, shift_carry, None),
            0xd => (b, shift_carry, None),
            0xe => (a & !b, shift_carry, None),
            _ => (!b, shift_carry, None),
        };
        let writes = !(0x8..=0xb).contains(&opcode);
        if set_flags {
            if rd == 15 && writes {
                // "MOVS PC, LR" and friends: return from an exception (CPSR = SPSR).
                let s = self.spsr();
                self.set_cpsr(s);
            } else {
                let mut f = self.cpsr & !(N | Z | C);
                if result & 0x8000_0000 != 0 { f |= N; }
                if result == 0 { f |= Z; }
                if carry { f |= C; }
                if let Some(v) = overflow { f = (f & !V) | if v { V } else { 0 }; }
                self.cpsr = f;
            }
        }
        if writes {
            if rd == 15 {
                self.r[15] = result & !3;
                return true;
            }
            self.r[rd as usize] = result;
        }
        false
    }

    /// MUL / MLA: 32 x 32, keeping the low 32 bits.
    fn multiply(&mut self, op: u32) -> bool {
        let rd = (op >> 16) as usize & 0xf;
        let mut v = self.r[op as usize & 0xf].wrapping_mul(self.r[(op >> 8) as usize & 0xf]);
        if op & (1 << 21) != 0 { v = v.wrapping_add(self.r[(op >> 12) as usize & 0xf]); }
        if rd != 15 { self.r[rd] = v; }
        if op & (1 << 20) != 0 {
            let mut f = self.cpsr & !(N | Z);
            if v & 0x8000_0000 != 0 { f |= N; }
            if v == 0 { f |= Z; }
            self.cpsr = f;
        }
        false
    }

    /// SWP / SWPB: read memory and write a register's value there, in one go.
    fn swap(&mut self, op: u32) -> bool {
        let addr = self.r[(op >> 16) as usize & 0xf];
        let source = self.r[op as usize & 0xf];
        let rd = (op >> 12) as usize & 0xf;
        if op & (1 << 22) != 0 {
            let old = self.read8(addr);
            self.write8(addr, source as u8);
            self.r[rd] = old as u32;
        } else {
            let old = self.read32(addr);
            self.write32(addr, source);
            self.r[rd] = old;
        }
        false
    }

    /// LDR / STR (and the byte versions LDRB / STRB).
    fn single_transfer(&mut self, op: u32) -> bool {
        let rn = (op >> 16) & 0xf;
        let rd = (op >> 12) & 0xf;
        let offset = if op & (1 << 25) != 0 { self.shifted_register(op, false).0 } else { op & 0xfff };
        let pre = op & (1 << 24) != 0;
        let up = op & (1 << 23) != 0;
        let byte = op & (1 << 22) != 0;
        let write_back = !pre || op & (1 << 21) != 0;
        let load = op & (1 << 20) != 0;
        let base = self.reg(rn, 8);
        let moved = if up { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
        let addr = if pre { moved } else { base };
        if load {
            let v = if byte { self.read8(addr) as u32 } else { self.read32(addr) };
            if write_back && rn != 15 { self.r[rn as usize] = moved; }
            if rd == 15 {
                self.r[15] = v & !3;
                return true;
            }
            self.r[rd as usize] = v;
        } else {
            let v = self.reg(rd, 12);
            if byte { self.write8(addr, v as u8) } else { self.write32(addr, v) }
            if write_back && rn != 15 { self.r[rn as usize] = moved; }
        }
        false
    }

    /// LDM / STM: load or store a list of registers.
    fn block_transfer(&mut self, op: u32) -> bool {
        let rn = ((op >> 16) & 0xf) as usize;
        let list = op & 0xffff;
        let count = list.count_ones();
        let pre = op & (1 << 24) != 0;
        let up = op & (1 << 23) != 0;
        let s_bit = op & (1 << 22) != 0;
        let write_back = op & (1 << 21) != 0;
        let load = op & (1 << 20) != 0;
        let base = self.r[rn];
        // The registers always go lowest-numbered at the lowest address.
        let (mut addr, new_base) = if up {
            (if pre { base.wrapping_add(4) } else { base }, base.wrapping_add(4 * count))
        } else {
            let low = base.wrapping_sub(4 * count);
            (if pre { low } else { low.wrapping_add(4) }, low)
        };
        // The S bit without R15 being loaded means "use the user-mode registers".
        let user_bank = s_bit && !(load && list & 0x8000 != 0);
        let saved_mode = self.mode();
        if user_bank { self.set_mode(USR); }
        let mut jumped = false;
        if load {
            if write_back { self.r[rn] = new_base; }
            for i in 0..16 {
                if list & (1 << i) == 0 { continue; }
                let v = self.read32(addr);
                addr = addr.wrapping_add(4);
                if i == 15 {
                    self.r[15] = v & !3;
                    jumped = true;
                    if s_bit {
                        let s = self.spsr();
                        self.set_cpsr(s);
                    }
                } else {
                    self.r[i] = v;
                }
            }
        } else {
            let first = list.trailing_zeros() as usize;
            for i in 0..16 {
                if list & (1 << i) == 0 { continue; }
                // The base register is stored as it was if it's first in the list.
                let v = if i == 15 { self.r[15].wrapping_add(12) } else if i == rn && i != first && write_back { new_base } else { self.r[i] };
                self.write32(addr, v);
                addr = addr.wrapping_add(4);
            }
            if write_back { self.r[rn] = new_base; }
        }
        if user_bank { self.set_mode(saved_mode); }
        jumped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A chip whose program is `code` (32-bit ARM instructions) at address 0.
    fn chip(code: &[u32]) -> St018 {
        let mut fw = vec![0u8; 0x28000];
        for (i, w) in code.iter().enumerate() { fw[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes()); }
        fw[0x20000] = 0x5a; // first byte of the tables
        St018::new(&fw).unwrap()
    }

    fn run(c: &mut St018, steps: usize) { for _ in 0..steps { c.step(); } }

    #[test]
    fn math_flags_and_branches() {
        let mut c = chip(&[
            0xe3a0_0005, // MOV R0,#5
            0xe250_0006, // SUBS R0,R0,#6     -> -1, N set, C clear (borrow)
            0x43a0_1001, // MOVMI R1,#1       (runs)
            0x23a0_2001, // MOVCS R2,#1       (doesn't)
            0xe1a0_3080, // MOV R3,R0,LSL #1  -> -2
            0xe080_4003, // ADD R4,R0,R3      -> -3
            0xeb00_0000, // BL +0 (to the next-but-one... i.e. address 0x20)
            0xe3a0_5007, // MOV R5,#7         (skipped by BL)
            0xe1a0_600e, // MOV R6,LR         (LR = 0x1c)
        ]);
        run(&mut c, 8);
        assert_eq!(c.r[0], 0xffff_ffff);
        assert_eq!((c.r[1], c.r[2]), (1, 0));
        assert_eq!(c.r[3], 0xffff_fffe);
        assert_eq!(c.r[4], 0xffff_fffd);
        assert_eq!(c.r[5], 0, "BL jumped over it");
        assert_eq!(c.r[6], 0x1c, "the return address");
    }

    #[test]
    fn memory_and_block_transfers() {
        let mut c = chip(&[
            0xe3a0_020e, // MOV R0,#$E0000000 (the RAM)
            0xe3a0_1012, // MOV R1,#$12
            0xe3a0_2034, // MOV R2,#$34
            0xe880_0006, // STMIA R0,{R1,R2}
            0xe590_3004, // LDR R3,[R0,#4]    -> $34
            0xe3a0_420a, // MOV R4,#$A0000000 (the tables)
            0xe5d4_5000, // LDRB R5,[R4]      -> $5A
            0xe5c0_5009, // STRB R5,[R0,#9]
            0xe590_6008, // LDR R6,[R0,#8]    -> $5A00
            0xe590_7001, // LDR R7,[R0,#1]    -> $12 turned: $12000000 | $000000 >> ...
        ]);
        run(&mut c, 10);
        assert_eq!(&c.ram[0..8], &[0x12, 0, 0, 0, 0x34, 0, 0, 0]);
        assert_eq!(c.r[3], 0x34);
        assert_eq!(c.r[5], 0x5a);
        assert_eq!(c.r[6], 0x5a00);
        assert_eq!(c.r[7], 0x1200_0000, "an unaligned word read turns the word");
    }

    #[test]
    fn talking_to_the_snes() {
        let mut c = chip(&[
            0xe3a0_0101, // MOV R0,#$40000000 (the ports)
            0xe5d0_1020, // wait: LDRB R1,[R0,#$20]
            0xe311_0008, // TST R1,#8 (a byte from the SNES?)
            0x0aff_fffc, // BEQ wait
            0xe5d0_2010, // LDRB R2,[R0,#$10]
            0xe282_2001, // ADD R2,R2,#1
            0xe5c0_2000, // STRB R2,[R0]      (answer the SNES)
            0xeaff_fffe, // B . (forever)
        ]);
        run(&mut c, 50);
        assert_eq!(c.snes_read(0x3804).unwrap() & 1, 0, "nothing for the SNES yet");
        c.snes_write(0x3802, 41);
        run(&mut c, 50);
        assert_eq!(c.snes_read(0x3804).unwrap() & 1, 1);
        assert_eq!(c.snes_read(0x3800), Some(42));
        assert_eq!(c.snes_read(0x3804).unwrap() & 1, 0, "reading the byte took it");
    }

    #[test]
    fn swi_and_return() {
        let mut c = chip(&[
            0xea00_0002, // 0: B 0x10 (reset)
            0, 0xe1b0_f00e, // 4: undefined; 8: SWI handler: MOVS PC,LR
            0,
            0xe3a0_0010, // 0x10: MOV R0,#$10 (user mode)
            0xe129_f000, // MSR CPSR_cf,R0
            0xef00_0000, // SWI
            0xe10f_1000, // MRS R1,CPSR (back in user mode)
        ]);
        run(&mut c, 3);
        assert_eq!(c.mode(), USR);
        run(&mut c, 1);
        assert_eq!(c.mode(), SVC);
        assert_eq!(c.r[15], 8);
        run(&mut c, 2);
        assert_eq!(c.r[1] & 0x1f, USR);
    }
}

// Save states (src/state.rs). The firmware comes from st018.rom, so it isn't saved.
impl crate::state::Save for St018 {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, ram, r, cpsr, fiq_r8_14, usr_r8_14, banked_r13_14, spsr, status,
            to_snes, to_arm, config, held, clock_hz, master_hz, master, remainder, instructions);
    }
}
