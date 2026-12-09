//! The NEC uPD77C25: the little math computer inside DSP-1, DSP-2, DSP-3 and DSP-4 games.
//!
//! Nintendo programmed it at the factory with math routines (3D rotation, projection,
//! sine/cosine...). Pilotwings and Super Mario Kart use the DSP-1 to turn the Mode 7 floor
//! into a 3D-looking world.
//!
//! The chip's program ("firmware") belongs to Nintendo, so it isn't part of Mode7. You put
//! a copy of the right file in ~/.mode7/firmware/ (dsp1b.rom, dsp1.rom, dsp2.rom, dsp3.rom or
//! dsp4.rom) and this file runs it, one instruction at a time, like the real chip.
//!
//! How the chip works:
//! - Every instruction is 24 bits and takes one clock (the cartridge gives it 7.6 MHz).
//! - 2048 instructions of program ROM, 1024 16-bit numbers of data ROM (tables like sine),
//!   and 256 16-bit numbers of RAM.
//! - Two accumulators (A and B) with their own flags, a multiplier that always has K x L
//!   ready, and pointers into RAM (DP) and data ROM (RP).
//! - One instruction can do a lot at once: an ALU operation, a copy from one register to
//!   another, moving DP and RP, and returning from a subroutine.
//! - The SNES talks to it through two ports: DR (data, 8 or 16 bits) and SR (status). The
//!   RQM bit in SR says "I'm waiting for you to read or write DR".
//!
//! The bigger brother, the NEC uPD96050, is inside Seta's ST010 (F1 Race of Champions) and
//! ST011 (Hayazashi Nidan Morita Shogi). Same instructions, but more of everything: 16384
//! instructions of program ROM, 2048 numbers of data ROM, 2048 of RAM (battery-backed, and
//! the SNES can read and write it directly), and an 8-level return stack. `wide` says
//! which chip this is.
//!
//! Written from the nocash "fullsnes" document.

/// The flags of one accumulator.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Flags {
    /// S0: the sign (bit 15) of the result.
    pub s0: bool,
    /// S1: which way the last overflow went (the "real" sign).
    pub s1: bool,
    pub c: bool,
    pub z: bool,
    /// OV0: the last operation overflowed.
    pub ov0: bool,
    /// OV1: an odd number of overflows happened (flips on every overflow).
    pub ov1: bool,
}

// SR bits.
const RQM: u16 = 0x8000;
const DRS: u16 = 0x1000;
const DRC: u16 = 0x0400;

pub struct Upd7725 {
    /// Program ROM: 2048 instructions, 24 bits each.
    pub program: Vec<u32>,
    /// Data ROM: 1024 numbers.
    pub data: Vec<u16>,
    /// Data RAM: 256 numbers (uPD77C25).
    pub ram: [u16; 256],
    /// The uPD96050 (ST010/ST011) instead: 2048 numbers of RAM. Empty on the uPD77C25.
    pub big_ram: Vec<u16>,
    /// This is a uPD96050 (see the top of the file).
    pub wide: bool,
    /// The SNES (or the chip) changed the uPD96050's RAM since the cartridge last copied
    /// it into its battery save.
    pub ram_changed: bool,

    pub pc: u16,
    /// The return-address stack: 4 levels (and 4 more on the uPD96050).
    stack: [u16; 4],
    stack_more: [u16; 4],
    sp: usize,
    pub a: u16,
    pub b: u16,
    pub fa: Flags,
    pub fb: Flags,
    /// TR and TRB: spare registers.
    pub tr: u16,
    pub trb: u16,
    /// The multiplier's two inputs.
    pub k: u16,
    pub l: u16,
    /// Data RAM pointer (8 bits) and data ROM pointer (10 bits).
    pub dp: u16,
    pub rp: u16,
    /// DR: the data port the SNES reads and writes.
    pub dr: u16,
    /// SR: the status port.
    pub sr: u16,
    /// The serial output (not wired to anything in SNES cartridges).
    so: u16,

    /// Time keeping: the chip runs at its own crystal speed, so we count how many of its
    /// clocks fit into the SNES master clocks that have passed.
    pub clock_hz: u64,
    pub master_hz: u64,
    /// Master clock we're caught up to, and the leftover part of a chip clock.
    master: u64,
    remainder: u64,
    /// How many instructions have run (for tests and debugging).
    pub instructions: u64,
}

impl Upd7725 {
    /// Build the chip from a firmware file (any of the 3 layouts people have saved them in).
    pub fn from_firmware(bytes: &[u8]) -> Result<Upd7725, String> {
        let (program, data) = parse_firmware(bytes)?;
        let wide = program.len() > 2048;
        let mut chip = Upd7725 {
            program, data, ram: [0; 256],
            big_ram: if wide { vec![0; 2048] } else { Vec::new() },
            wide, ram_changed: false,
            pc: 0, stack: [0; 4], stack_more: [0; 4], sp: 0,
            a: 0, b: 0, fa: Flags::default(), fb: Flags::default(),
            tr: 0, trb: 0, k: 0, l: 0, dp: 0, rp: 0, dr: 0, sr: 0, so: 0,
            clock_hz: 7_600_000,
            master_hz: 21_477_273,
            master: 0,
            remainder: 0,
            instructions: 0,
        };
        chip.reset();
        Ok(chip)
    }

    /// The reset wire: back to the start. (RAM and most registers keep their values.)
    pub fn reset(&mut self) {
        self.pc = 0;
        self.fa = Flags::default();
        self.fb = Flags::default();
        self.sr = 0;
        self.rp = 0x3ff;
    }

    // How many bits each pointer has on this chip.
    fn pc_mask(&self) -> u16 { if self.wide { 0x3fff } else { 0x7ff } }
    fn rp_mask(&self) -> u16 { if self.wide { 0x7ff } else { 0x3ff } }
    fn dp_mask(&self) -> u16 { if self.wide { 0x7ff } else { 0xff } }

    fn ram_at(&self, i: u16) -> u16 {
        if self.wide { self.big_ram[(i & 0x7ff) as usize] } else { self.ram[(i & 0xff) as usize] }
    }
    fn set_ram(&mut self, i: u16, v: u16) {
        if self.wide {
            self.big_ram[(i & 0x7ff) as usize] = v;
            self.ram_changed = true;
        } else {
            self.ram[(i & 0xff) as usize] = v;
        }
    }

    /// The SNES reads the uPD96050's RAM directly: 4 KB, even addresses are the low half
    /// of each number and odd ones the high half.
    pub fn snes_read_ram(&self, addr: u16) -> u8 {
        let v = self.ram_at(addr >> 1);
        if addr & 1 == 0 { v as u8 } else { (v >> 8) as u8 }
    }
    pub fn snes_write_ram(&mut self, addr: u16, value: u8) {
        let v = self.ram_at(addr >> 1);
        let v = if addr & 1 == 0 { (v & 0xff00) | value as u16 } else { (v & 0x00ff) | (value as u16) << 8 };
        self.set_ram(addr >> 1, v);
    }

    fn stack_slot(&mut self, i: usize) -> &mut u16 {
        if i < 4 { &mut self.stack[i] } else { &mut self.stack_more[i - 4] }
    }
    fn push(&mut self, pc: u16) {
        let depth = if self.wide { 8 } else { 4 };
        *self.stack_slot(self.sp) = pc;
        self.sp = (self.sp + 1) % depth;
    }
    fn pop(&mut self) -> u16 {
        let depth = if self.wide { 8 } else { 4 };
        self.sp = (self.sp + depth - 1) % depth;
        *self.stack_slot(self.sp)
    }

    /// Run until the SNES master clock reaches `now`.
    pub fn run_until(&mut self, now: u64) {
        if now <= self.master { return; }
        let total = (now - self.master) * self.clock_hz + self.remainder;
        self.master = now;
        self.remainder = total % self.master_hz;
        for _ in 0..total / self.master_hz {
            self.step();
        }
    }

    // ---------- the SNES side ----------

    /// The SNES reads DR (`status` = false) or SR (`status` = true).
    pub fn snes_read(&mut self, status: bool) -> u8 {
        if status { return (self.sr >> 8) as u8; }
        if self.sr & DRC != 0 {
            // 8-bit mode: one byte and done.
            self.sr &= !RQM;
            self.dr as u8
        } else if self.sr & DRS == 0 {
            // 16-bit mode: low byte first...
            self.sr |= DRS;
            self.dr as u8
        } else {
            // ...then the high byte, and done.
            self.sr &= !(DRS | RQM);
            (self.dr >> 8) as u8
        }
    }

    /// The SNES writes DR. (SR can't be written from the SNES side.)
    pub fn snes_write(&mut self, status: bool, value: u8) {
        if status { return; }
        if self.sr & DRC != 0 {
            self.dr = (self.dr & 0xff00) | value as u16;
            self.sr &= !RQM;
        } else if self.sr & DRS == 0 {
            self.dr = (self.dr & 0xff00) | value as u16;
            self.sr |= DRS;
        } else {
            self.dr = (self.dr & 0x00ff) | (value as u16) << 8;
            self.sr &= !(DRS | RQM);
        }
    }

    // ---------- running ----------

    /// K x L x 2 as a 32-bit number (the multiplier always has it ready).
    fn product(&self) -> u32 {
        ((self.k as i16 as i32) * (self.l as i16 as i32)).wrapping_mul(2) as u32
    }

    /// Run one instruction.
    pub fn step(&mut self) {
        let op = self.program[(self.pc & self.pc_mask()) as usize];
        self.pc = (self.pc + 1) & self.pc_mask();
        self.instructions += 1;
        match op >> 22 {
            0 | 1 => self.alu(op),
            2 => self.jump(op),
            _ => {
                // LD: put a 16-bit number into a register.
                let value = (op >> 6) as u16;
                self.write_dst(op & 0xf, value);
            }
        }
    }

    fn read_src(&mut self, src: u32) -> u16 {
        match src {
            0x0 => self.trb,
            0x1 => self.a,
            0x2 => self.b,
            0x3 => self.tr,
            0x4 => self.dp,
            0x5 => self.rp,
            0x6 => self.data[(self.rp & self.rp_mask()) as usize],
            // SGN: the biggest number in the direction of the last overflow (for clamping).
            0x7 => if self.fa.s1 { 0x7fff } else { 0x8000 },
            0x8 => {
                // Reading DR means "I took your number": ask the SNES for the next one.
                self.sr = (self.sr | RQM) & !DRS;
                self.dr
            }
            0x9 => self.dr, // DRNF: read DR without asking for more
            0xa => self.sr,
            0xb | 0xc => 0, // serial input: nothing is connected
            0xd => self.k,
            0xe => self.l,
            _ => self.ram_at(self.dp),
        }
    }

    fn write_dst(&mut self, dst: u32, v: u16) {
        match dst {
            0x0 => {}
            0x1 => self.a = v,
            0x2 => self.b = v,
            0x3 => self.tr = v,
            0x4 => self.dp = v & self.dp_mask(),
            0x5 => self.rp = v & self.rp_mask(),
            0x6 => {
                // Writing DR means "here's a number for you": tell the SNES.
                self.dr = v;
                self.sr = (self.sr | RQM) & !DRS;
            }
            // RQM and DRS belong to the hardware; the program sets the rest.
            0x7 => self.sr = (self.sr & (RQM | DRS)) | (v & 0x6f83),
            0x8 | 0x9 => self.so = v,
            0xa => self.k = v,
            0xb => {
                // KLR: K = the value, L = the data ROM number at RP
                self.k = v;
                self.l = self.data[(self.rp & self.rp_mask()) as usize];
            }
            0xc => {
                // KLM: L = the value, K = RAM at DP with bit 6 set
                self.l = v;
                self.k = self.ram_at(self.dp | 0x40);
            }
            0xd => self.l = v,
            0xe => self.trb = v,
            _ => self.set_ram(self.dp, v),
        }
    }

    fn alu(&mut self, op: u32) {
        let p_select = (op >> 20) & 3;
        let alu = (op >> 16) & 0xf;
        let use_b = op & 0x8000 != 0;
        let dpl = (op >> 13) & 3;
        let dph = (op >> 9) & 0xf;
        let rp_dec = op & 0x100 != 0;
        let src = (op >> 4) & 0xf;
        let dst = op & 0xf;

        // The first input of the ALU must be read before the copy below can change RAM.
        let ram_value = self.ram_at(self.dp);
        let idb = self.read_src(src);

        if alu != 0 {
            let p = match p_select {
                0 => ram_value,
                1 => idb,
                2 => (self.product() >> 16) as u16, // M: the high half
                _ => self.product() as u16,         // N: the low half
            };
            let (acc, other_c) = if use_b { (self.b, self.fa.c) } else { (self.a, self.fb.c) };
            let mut f = if use_b { self.fb } else { self.fa };
            let result = match alu {
                0x1 => acc | p,
                0x2 => acc & p,
                0x3 => acc ^ p,
                0xa => !acc,
                0xb => ((acc as i16) >> 1) as u16,
                0xc => (acc << 1) | other_c as u16,
                0xd => (acc << 2) | 3,
                0xe => (acc << 4) | 15,
                0xf => acc.rotate_left(8),
                _ => {
                    // The adds and subtracts.
                    let (q, carry_in, subtract) = match alu {
                        0x4 => (p, false, true),
                        0x5 => (p, false, false),
                        0x6 => (p, other_c, true),
                        0x7 => (p, other_c, false),
                        0x8 => (1, false, true),
                        _ => (1, false, false),
                    };
                    let (r, carry) = if subtract {
                        let r = acc as i32 - q as i32 - carry_in as i32;
                        (r as u16, r < 0)
                    } else {
                        let r = acc as u32 + q as u32 + carry_in as u32;
                        (r as u16, r > 0xffff)
                    };
                    let overflow = if subtract {
                        (acc ^ q) & (acc ^ r) & 0x8000 != 0
                    } else {
                        (acc ^ r) & (q ^ r) & 0x8000 != 0
                    };
                    f.s0 = r & 0x8000 != 0;
                    f.z = r == 0;
                    f.c = carry;
                    f.ov0 = overflow;
                    if overflow {
                        f.s1 = f.s0;
                        f.ov1 = !f.ov1;
                    }
                    r
                }
            };
            if !(0x4..=0x9).contains(&alu) {
                // Logic and shifts: no overflow, and S1 follows the sign.
                f.s0 = result & 0x8000 != 0;
                f.s1 = f.s0;
                f.z = result == 0;
                f.ov0 = false;
                f.ov1 = false;
                f.c = match alu {
                    0xb => acc & 1 != 0,
                    0xc => acc & 0x8000 != 0,
                    _ => false,
                };
            }
            if use_b {
                self.b = result;
                self.fb = f;
            } else {
                self.a = result;
                self.fa = f;
            }
        }

        self.write_dst(dst, idb);

        // Move the pointers. DPL changes the low 4 bits of DP; DPH flips some of the top 4.
        let low = self.dp & 0x0f;
        let low = match dpl {
            1 => (low + 1) & 0xf,
            2 => low.wrapping_sub(1) & 0xf,
            3 => 0,
            _ => low,
        };
        self.dp = ((self.dp & (self.dp_mask() & !0xf)) | low) ^ ((dph as u16) << 4);
        if rp_dec { self.rp = self.rp.wrapping_sub(1) & self.rp_mask(); }

        if op & 0x40_0000 != 0 {
            // RT: return from a subroutine.
            self.pc = self.pop();
        }
    }

    fn jump(&mut self, op: u32) {
        let brch = (op >> 13) & 0x1ff;
        // The uPD96050 keeps address bits 11-12 in the two bits the uPD77C25 leaves empty.
        // Conditional jumps stay in the same half of its program (bit 13 doesn't change);
        // JMP/CALL $101/$141 go to the top half and $100/$140 to the bottom half.
        let target = if self.wide {
            (self.pc & 0x2000) | ((op >> 2) & 0x7ff) as u16 | ((op & 3) as u16) << 11
        } else {
            ((op >> 2) & 0x7ff) as u16
        };
        if self.wide {
            match brch {
                0x000 => { self.pc = self.so & 0x3fff; return; } // JMPSO
                0x100 | 0x101 => { self.pc = (target & 0x1fff) | ((brch & 1) as u16) << 13; return; }
                0x140 | 0x141 => {
                    let back = self.pc;
                    self.push(back);
                    self.pc = (target & 0x1fff) | ((brch & 1) as u16) << 13;
                    return;
                }
                _ => {}
            }
        }
        let rqm = self.sr & RQM != 0;
        let dpl = self.dp & 0xf;
        let (fa, fb) = (self.fa, self.fb);
        let taken = match brch {
            0x100 => true,
            0x140 => {
                // CALL: remember where to come back to.
                let back = self.pc;
                self.push(back);
                true
            }
            0x080 => !fa.c,
            0x082 => fa.c,
            0x084 => !fb.c,
            0x086 => fb.c,
            0x088 => !fa.z,
            0x08a => fa.z,
            0x08c => !fb.z,
            0x08e => fb.z,
            0x090 => !fa.ov0,
            0x092 => fa.ov0,
            0x094 => !fb.ov0,
            0x096 => fb.ov0,
            0x098 => !fa.ov1,
            0x09a => fa.ov1,
            0x09c => !fb.ov1,
            0x09e => fb.ov1,
            0x0a0 => !fa.s0,
            0x0a2 => fa.s0,
            0x0a4 => !fb.s0,
            0x0a6 => fb.s0,
            0x0a8 => !fa.s1,
            0x0aa => fa.s1,
            0x0ac => !fb.s1,
            0x0ae => fb.s1,
            0x0b0 => dpl == 0,
            0x0b1 => dpl != 0,
            0x0b2 => dpl == 0xf,
            0x0b3 => dpl != 0xf,
            // The serial port isn't connected, so its "acknowledge" signals are always 0.
            0x0b4 | 0x0b8 => true,
            0x0b6 | 0x0ba => false,
            0x0bc => !rqm,
            0x0be => rqm,
            _ => false,
        };
        if taken { self.pc = target; }
    }
}

/// Split a firmware file into program ROM and data ROM. Three layouts exist:
/// - 8 KB, little-endian 24-bit instructions (the newest dumps)
/// - 8 KB, big-endian 24-bit instructions
/// - 10 KB, big-endian, each instruction padded to 32 bits
///
/// Every real DSP program starts with "JRQM $" (a wait for the SNES) within its first four
/// instructions, which tells us the byte order.
pub fn parse_firmware(bytes: &[u8]) -> Result<(Vec<u32>, Vec<u16>), String> {
    // (program size, data size): uPD77C25 or uPD96050
    let (program_len, data_len) = if bytes.len() == 0xd000 { (16384, 2048) } else { (2048, 1024) };
    let (width, big_endian) = match bytes.len() {
        0x2000 | 0xd000 => {
            let looks_big = (0..4).any(|i| bytes[i * 3] == 0x97 && bytes[i * 3 + 1] == 0xc0);
            (3, looks_big)
        }
        0x2800 => (4, true),
        n => return Err(format!("a DSP firmware file should be 8192 bytes (or 10240; ST010/ST011: 53248), not {n}")),
    };
    let program: Vec<u32> = (0..program_len)
        .map(|i| {
            let b = &bytes[i * width..i * width + 3];
            if big_endian {
                (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32
            } else {
                (b[2] as u32) << 16 | (b[1] as u32) << 8 | b[0] as u32
            }
        })
        .collect();
    let data_at = program_len * width;
    let data: Vec<u16> = (0..data_len)
        .map(|i| {
            let b = &bytes[data_at + i * 2..data_at + i * 2 + 2];
            if big_endian { (b[0] as u16) << 8 | b[1] as u16 } else { (b[1] as u16) << 8 | b[0] as u16 }
        })
        .collect();
    Ok((program, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Little helpers that build instructions, so the test programs read like assembly.
    const NON: u32 = 0;
    const A: u32 = 1;
    const B: u32 = 2;
    const DP: u32 = 4;
    const DR: u32 = 6; // as a destination
    const SR: u32 = 7;
    const K: u32 = 0xa;
    const L: u32 = 0xd;
    const MEM: u32 = 0xf;
    const SRC_DR: u32 = 8;
    const SRC_A: u32 = 1;
    const SRC_B: u32 = 2;
    const SRC_RO: u32 = 6;
    const SRC_MEM: u32 = 0xf;
    const SRC_NON: u32 = 0;

    fn ld(value: u16, dst: u32) -> u32 { 0xc0_0000 | (value as u32) << 6 | dst }
    /// An ALU instruction: p (0=RAM, 1=IDB, 2=M, 3=N), alu op, use B?, src, dst.
    fn alu(p: u32, op: u32, b: bool, src: u32, dst: u32) -> u32 {
        p << 20 | op << 16 | (b as u32) << 15 | src << 4 | dst
    }
    fn mov(src: u32, dst: u32) -> u32 { alu(0, 0, false, src, dst) }
    fn jp(brch: u32, to: u32) -> u32 { 0x80_0000 | brch << 13 | to << 2 }
    const JRQM: u32 = 0x0be;
    const JNRQM: u32 = 0x0bc;
    const JMP: u32 = 0x100;
    const CALL: u32 = 0x140;

    fn chip(program: &[u32], data: &[u16]) -> Upd7725 {
        // Build a firmware file in the newest layout and load it, so the loader is tested too.
        let mut file = vec![0u8; 0x2000];
        for (i, &op) in program.iter().enumerate() {
            file[i * 3..i * 3 + 3].copy_from_slice(&[op as u8, (op >> 8) as u8, (op >> 16) as u8]);
        }
        for (i, &d) in data.iter().enumerate() {
            file[0x1800 + i * 2..0x1800 + i * 2 + 2].copy_from_slice(&d.to_le_bytes());
        }
        Upd7725::from_firmware(&file).unwrap()
    }

    #[test]
    fn firmware_layouts() {
        let op = jp(JRQM, 0);
        let mut be = vec![0u8; 0x2000];
        be[0..3].copy_from_slice(&[(op >> 16) as u8, (op >> 8) as u8, op as u8]);
        be[0x1800..0x1802].copy_from_slice(&[0x12, 0x34]);
        let (p, d) = parse_firmware(&be).unwrap();
        assert_eq!((p[0], d[0]), (op, 0x1234));
        let mut padded = vec![0u8; 0x2800];
        padded[4..8].copy_from_slice(&[(op >> 16) as u8, (op >> 8) as u8, op as u8, 0xff]);
        let (p, _) = parse_firmware(&padded).unwrap();
        assert_eq!(p[1], op);
        assert!(parse_firmware(&[0; 100]).is_err());
    }

    /// A tiny "add two numbers" program talking to the SNES side the way the DSP-1 does:
    /// wait for RQM to clear (the SNES wrote), read DR, and so on.
    #[test]
    fn talks_to_the_snes_through_dr() {
        let program = [
            ld(0x0400, SR),            // 0: 8-bit DR mode
            mov(SRC_NON, DR),          // 1: write DR (raises RQM: "give me a number")
            jp(JRQM, 2),               // 2: wait for the SNES to write
            mov(SRC_DR, A),            // 3: A = DR (raises RQM again)
            jp(JRQM, 4),               // 4: wait
            alu(1, 5, false, SRC_DR, NON), // 5: A = A + DR
            mov(SRC_A, DR),            // 6: answer
            jp(JRQM, 7),               // 7: wait for the SNES to read it
            jp(JMP, 1),                // 8: again
        ];
        let mut dsp = chip(&program, &[]);
        let run = |dsp: &mut Upd7725| for _ in 0..20 { dsp.step() };
        run(&mut dsp);
        assert_eq!(dsp.snes_read(true) & 0x80, 0x80, "RQM is up: it wants a number");
        dsp.snes_write(false, 30);
        run(&mut dsp);
        dsp.snes_write(false, 12);
        run(&mut dsp);
        assert_eq!(dsp.snes_read(true) & 0x80, 0x80);
        assert_eq!(dsp.snes_read(false), 42);
    }

    #[test]
    fn sixteen_bit_dr_goes_low_byte_first() {
        let mut dsp = chip(&[jp(JMP, 0)], &[]);
        dsp.sr = RQM;
        dsp.snes_write(false, 0x34);
        assert_eq!(dsp.sr & (RQM | DRS), RQM | DRS, "half done");
        dsp.snes_write(false, 0x12);
        assert_eq!(dsp.dr, 0x1234);
        assert_eq!(dsp.sr & (RQM | DRS), 0);
        dsp.dr = 0xbeef;
        assert_eq!((dsp.snes_read(false), dsp.snes_read(false)), (0xef, 0xbe));
    }

    #[test]
    fn multiplier_and_overflow_flags() {
        let program = [
            ld(0x4000, K),             // K = 0.5 (in 1.15 fixed point)
            ld(0x3000, L),             // L = 0.375
            alu(2, 5, false, SRC_NON, NON), // A = A + M (high half of K*L*2) = $1800
            ld(0x7fff, B),
            alu(1, 9, true, SRC_NON, NON),  // B = B + 1: overflows to $8000
            alu(0, 0, false, 7, A),    // A = SGN (B's overflow doesn't count: SGN uses A's S1)
            jp(JMP, 6),
        ];
        let mut dsp = chip(&program, &[]);
        for _ in 0..3 { dsp.step(); }
        assert_eq!(dsp.a, 0x1800);
        for _ in 0..2 { dsp.step(); }
        assert_eq!(dsp.b, 0x8000);
        assert!(dsp.fb.ov0 && dsp.fb.ov1 && dsp.fb.s1 && dsp.fb.s0);
        dsp.step();
        assert_eq!(dsp.a, 0x8000, "A's S1 is 0, so SGN = $8000");
    }

    #[test]
    fn data_rom_ram_pointers_and_calls() {
        let program = [
            ld(0x0002, 5),                 // 0: RP = 2
            alu(0, 0, false, SRC_RO, MEM) | 0x2000 | 0x100, // 1: RAM[DP] = ROM[RP]; DP+1; RP-1
            alu(0, 0, false, SRC_RO, MEM), // 2: RAM[1] = ROM[1]
            jp(CALL, 6),                   // 3: call 6
            mov(SRC_MEM, B),               // 4: B = RAM[DP] (after the call set DP = 0)
            jp(JMP, 5),                    // 5: stop here
            ld(0, DP) | 0,                 // 6: DP = 0
            alu(0, 0, false, SRC_B, NON) | 0x40_0000, // 7: return
        ];
        let mut dsp = chip(&program, &[0x1111, 0x2222, 0x3333]);
        for _ in 0..10 { dsp.step(); }
        assert_eq!(&dsp.ram[..2], &[0x3333, 0x2222]);
        assert_eq!(dsp.b, 0x3333);
        assert_eq!(dsp.pc, 5);
    }

    #[test]
    fn runs_at_its_own_clock_speed() {
        let mut dsp = chip(&[jp(JNRQM, 0)], &[]);
        // 7.6 MHz vs 21.477 MHz: one second of master clocks = 7.6 million instructions.
        dsp.run_until(21_477_273);
        assert_eq!(dsp.instructions, 7_600_000);
        dsp.run_until(21_477_273 + 100);
        assert_eq!(dsp.instructions, 7_600_035, "100 master clocks = 35.4 chip clocks");
    }
}

// Save states (src/state.rs): the registers and RAM (the firmware itself isn't saved: it
// never changes, and it comes from the firmware file).
impl crate::state::Save for Flags {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, s0, s1, c, z, ov0, ov1);
    }
}

impl crate::state::Save for Upd7725 {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, ram, pc, stack, sp, a, b, tr, trb, k, l, dp, rp, dr, sr, so,
            clock_hz, master_hz, master, remainder, instructions, big_ram, stack_more);
        s.sub("fa", &mut self.fa);
        s.sub("fb", &mut self.fb);
    }
}
