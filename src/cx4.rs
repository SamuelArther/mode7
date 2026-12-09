//! The Capcom CX4 (a Hitachi HG51B169), the math chip in Mega Man X2 and X3. It draws the
//! spinning wireframes and turns sprites for the SNES.
//!
//! The chip runs programs that sit in the game's ROM, 256 instructions (one "page") at a
//! time. Every instruction is 16 bits. Its numbers are 24 bits wide. It has:
//! - A, the accumulator (where most math happens)
//! - R0-R15, sixteen spare registers the SNES can also see (at $7F80)
//! - 3 KB of RAM the SNES can read and write too (at $6000)
//! - its own data ROM of 1024 numbers: division, square root and sine tables. That ROM is
//!   inside the chip and belongs to Nintendo/Capcom, so it comes from the firmware file
//!   cx4.rom, like the DSP programs.
//!
//! Written from the nocash "fullsnes" document. Nobody has measured how long each
//! instruction takes, so here every instruction takes one tick of the 20 MHz clock.

/// The chip's 24-bit numbers.
const MASK: u32 = 0xff_ffff;

pub struct Cx4 {
    /// The data ROM (cx4.rom): 1024 numbers.
    data_rom: Vec<u32>,
    /// 3 KB of RAM.
    pub ram: Vec<u8>,
    /// The SNES-side registers $7F40-$7F7F, as the SNES last wrote them.
    io: [u8; 0x40],

    pub a: u32,
    /// The two halves of the last multiply.
    mh: u32,
    ml: u32,
    /// The bus: an address in the SNES's ROM (MAR) and the byte read from it (MDR).
    ext_ptr: u32,
    ext_dta: u32,
    /// The last number read from the data ROM.
    rom_dta: u32,
    /// The RAM pointer, and the number being put together from (or split into) RAM bytes.
    ram_ptr: u32,
    ram_dta: u32,
    pub r: [u32; 16],
    /// The "page" a far jump or call goes to.
    p: u32,

    /// Which page of program is running, and where in it.
    page: u32,
    pub pc: u32,
    /// Return addresses (page and place).
    stack: [(u32, u32); 8],
    sp: usize,

    n: bool,
    z: bool,
    c: bool,
    v: bool,

    /// True while the chip is running a program.
    pub busy: bool,

    clock_hz: u64,
    pub master_hz: u64,
    master: u64,
    remainder: u64,
    pub instructions: u64,
}

impl Cx4 {
    /// Build the chip from the 3 KB data ROM (1024 numbers, 3 bytes each, low byte first).
    pub fn new(data_rom: &[u8]) -> Result<Cx4, String> {
        if data_rom.len() != 3072 {
            return Err(format!("cx4.rom should be 3072 bytes, not {}", data_rom.len()));
        }
        let data_rom = data_rom.chunks(3).map(|b| b[0] as u32 | (b[1] as u32) << 8 | (b[2] as u32) << 16).collect();
        Ok(Cx4 {
            data_rom,
            ram: vec![0; 0xc00],
            io: [0; 0x40],
            a: 0, mh: 0, ml: 0, ext_ptr: 0, ext_dta: 0, rom_dta: 0, ram_ptr: 0, ram_dta: 0,
            r: [0; 16], p: 0, page: 0, pc: 0, stack: [(0, 0); 8], sp: 0,
            n: false, z: false, c: false, v: false,
            busy: false,
            clock_hz: 20_000_000,
            master_hz: 21_477_273,
            master: 0,
            remainder: 0,
            instructions: 0,
        })
    }

    /// The reset button stops whatever the chip was doing.
    pub fn reset(&mut self) {
        self.busy = false;
    }

    // ---------- the SNES side ($6000-$7FFF in banks $00-$3F and $80-$BF) ----------

    pub fn snes_read(&self, addr: u16) -> u8 {
        let a = addr as usize & 0x1fff;
        match a {
            // The RAM, and a copy of it at $7000.
            0x0000..=0x0bff => self.ram[a],
            0x1000..=0x1bff => self.ram[a - 0x1000],
            0x1f40..=0x1f7f => {
                let i = a - 0x1f40;
                match i {
                    0x1e => (self.busy as u8) << 6, // $7F5E: status
                    _ => self.io[i],
                }
            }
            // R0-R15, three bytes each (also seen again at $7FC0).
            0x1f80..=0x1faf | 0x1fc0..=0x1fef => {
                let i = a & 0x3f;
                let (reg, byte) = (i / 3, i % 3);
                (self.r[reg] >> (byte * 8)) as u8
            }
            _ => 0,
        }
    }

    pub fn snes_write(&mut self, rom: &[u8], addr: u16, value: u8) {
        let a = addr as usize & 0x1fff;
        match a {
            0x0000..=0x0bff => self.ram[a] = value,
            0x1000..=0x1bff => self.ram[a - 0x1000] = value,
            0x1f40..=0x1f7f => {
                let i = a - 0x1f40;
                // Some registers only have a few bits.
                self.io[i] = match i {
                    0x08 => value & 0x01, // $7F48
                    0x0c => value & 0x03, // $7F4C
                    0x0e => value & 0x7f, // $7F4E
                    0x10 => value & 0x77, // $7F50
                    0x11 => value & 0x01, // $7F51
                    0x12 => value & 0x01, // $7F52
                    0x13..=0x1f => 0,      // $7F53-$7F5F: nothing there
                    _ => value,
                };
                match i {
                    0x07 => self.dma(rom),
                    0x0f => {
                        // $7F4F: start the program at this place on the page in $7F4D.
                        self.page = self.io[0x0d] as u32 | (self.io[0x0e] as u32) << 8;
                        self.pc = value as u32;
                        self.busy = true;
                    }
                    _ => {}
                }
            }
            0x1f80..=0x1faf | 0x1fc0..=0x1fef => {
                let i = a & 0x3f;
                let (reg, byte) = (i / 3, i % 3);
                let shift = byte * 8;
                self.r[reg] = (self.r[reg] & !(0xff << shift)) | (value as u32) << shift;
            }
            _ => {}
        }
    }

    /// Copy bytes from the game ROM into the chip's RAM ($7F40-$7F46 say what and where).
    fn dma(&mut self, rom: &[u8]) {
        let io = &self.io;
        let source = io[0] as u32 | (io[1] as u32) << 8 | (io[2] as u32) << 16;
        let length = io[3] as u32 | (io[4] as u32) << 8;
        let dest = io[5] as u32 | (io[6] as u32) << 8;
        for i in 0..length {
            let byte = rom_byte(rom, source + i);
            let at = (dest + i) as usize & 0xfff;
            if at < self.ram.len() { self.ram[at] = byte; }
        }
    }

    /// While the chip is busy, the SNES's interrupt vectors come from $7F60-$7F7F (the ROM
    /// is busy). None = read the ROM like normal.
    pub fn vector_override(&self, addr: u16) -> Option<u8> {
        if self.busy && addr >= 0xffe0 { Some(self.io[0x20 + (addr as usize - 0xffe0)]) } else { None }
    }

    // ---------- running ----------

    /// Run until the SNES master clock reaches `now`.
    pub fn run_until(&mut self, rom: &[u8], now: u64) {
        if now <= self.master { return; }
        let total = (now - self.master) * self.clock_hz + self.remainder;
        self.master = now;
        self.remainder = total % self.master_hz;
        for _ in 0..total / self.master_hz {
            if !self.busy { break; }
            self.step(rom);
        }
    }

    /// Read a register for an instruction.
    fn read_reg(&self, rom: &[u8], op: u32) -> u32 {
        match op & 0xff {
            0x00 => self.a,
            0x01 => self.mh,
            0x02 => self.ml,
            0x03 => self.ext_dta,
            0x08 => self.rom_dta,
            0x0c => self.ram_dta,
            0x13 => self.ext_ptr,
            0x1c => self.ram_ptr,
            0x2e => rom_byte(rom, self.ext_ptr) as u32, // a byte from the game ROM
            0x50 => 0x000000,
            0x51 => 0xffffff,
            0x52 => 0x00ff00,
            0x53 => 0xff0000,
            0x54 => 0x00ffff,
            0x55 => 0xffff00,
            0x56 => 0x800000,
            0x57 => 0x7fffff,
            0x58 => 0x008000,
            0x59 => 0x007fff,
            0x5a => 0xff7fff,
            0x5b => 0xffff7f,
            0x5c => 0x010000,
            0x5d => 0xfeffff,
            0x5e => 0x000100,
            0x5f => 0x00feff,
            r @ 0x60..=0x6f => self.r[r as usize & 0xf],
            _ => 0,
        }
    }

    fn write_reg(&mut self, op: u32, v: u32) {
        let v = v & MASK;
        match op & 0xff {
            0x00 => self.a = v,
            0x01 => self.mh = v,
            0x02 => self.ml = v,
            0x03 => self.ext_dta = v,
            0x08 => self.rom_dta = v,
            0x0c => self.ram_dta = v,
            0x13 => self.ext_ptr = v,
            0x1c => self.ram_ptr = v,
            r @ 0x60..=0x6f => self.r[r as usize & 0xf] = v,
            _ => {}
        }
    }

    /// A shifted the way bits 9-8 of the instruction say: A, A*2, A*256 or A*65536.
    fn shifted_a(&self, op: u32) -> u32 {
        (self.a << [0, 1, 8, 16][(op >> 8) as usize & 3]) & MASK
    }

    fn set_nz(&mut self, v: u32) {
        self.n = v & 0x80_0000 != 0;
        self.z = v & MASK == 0;
    }

    /// x - y, setting the flags. Carry is SET when nothing had to be borrowed.
    fn subtract(&mut self, x: u32, y: u32) -> u32 {
        let r = x.wrapping_sub(y) & MASK;
        self.c = x >= y;
        self.v = (x ^ y) & (x ^ r) & 0x80_0000 != 0;
        self.set_nz(r);
        r
    }

    fn add(&mut self, x: u32, y: u32) -> u32 {
        let full = x + y;
        let r = full & MASK;
        self.c = full > MASK;
        self.v = !(x ^ y) & (x ^ r) & 0x80_0000 != 0;
        self.set_nz(r);
        r
    }

    /// Byte `n` (0-2) of a 24-bit number.
    fn byte_of(v: u32, n: u32) -> u8 { (v >> (8 * n.min(2))) as u8 }

    fn put_byte(v: u32, n: u32, b: u8) -> u32 {
        let shift = 8 * n.min(2);
        (v & !(0xff << shift)) | (b as u32) << shift
    }

    fn ram_byte(&self, at: u32) -> u8 {
        self.ram.get(at as usize & 0xfff).copied().unwrap_or(0)
    }

    fn jump_to(&mut self, op: u32) {
        // Bit 9 = far: go to the page in P.
        if op & 0x200 != 0 { self.page = self.p & 0x7fff; }
        self.pc = op & 0xff;
    }

    /// Run one instruction.
    pub fn step(&mut self, rom: &[u8]) {
        let base = self.io[9] as u32 | (self.io[0xa] as u32) << 8 | (self.io[0xb] as u32) << 16;
        let offset = (self.page * 256 + self.pc) * 2;
        let op = rom_word(rom, base, offset);
        self.pc = (self.pc + 1) & 0xff;
        if self.pc == 0 {
            // Running off the end of a page goes on to the next one.
            self.page = (self.page + 1) & 0x7fff;
        }
        self.instructions += 1;

        let operand = op & 0xff;
        let imm = operand; // the 8-bit number for the "immediate" forms
        let n = (op >> 8) & 3;
        match op >> 10 {
            0x00 => {}                                                     // NOP
            0x02 => self.jump_to(op),                                      // JMP
            0x03 => if self.z { self.jump_to(op) },                        // JZ
            0x04 => if self.c { self.jump_to(op) },                        // JC
            0x05 => if self.n { self.jump_to(op) },                        // JS
            0x07 => {}                                                     // wait for the bus read: it's instant here
            0x09 => {
                // SKIP: hop over the next instruction if the flag is (or isn't) set.
                let flag = match n { 0 => self.v, 1 => self.c, 2 => self.z, _ => self.n };
                if flag == (op & 1 != 0) { self.pc = (self.pc + 1) & 0xff; }
            }
            0x0a..=0x0d => {
                // CALL, CALLZ, CALLC, CALLS
                let go = match op >> 10 { 0x0a => true, 0x0b => self.z, 0x0c => self.c, _ => self.n };
                if go {
                    self.stack[self.sp] = (self.page, self.pc);
                    self.sp = (self.sp + 1) & 7;
                    self.jump_to(op);
                }
            }
            0x0f => {
                // RET
                self.sp = (self.sp + 7) & 7;
                (self.page, self.pc) = self.stack[self.sp];
            }
            0x10 => self.ext_ptr = (self.ext_ptr + 1) & MASK, // next byte on the bus
            0x12 => { let x = self.read_reg(rom, op); let y = self.shifted_a(op); self.subtract(x, y); }
            0x13 => { let y = self.shifted_a(op); self.subtract(imm, y); }
            0x14 => { let x = self.shifted_a(op); let y = self.read_reg(rom, op); self.subtract(x, y); }
            0x15 => { let x = self.shifted_a(op); self.subtract(x, imm); }
            0x16 => {
                // Stretch the sign of a smaller number over all 24 bits.
                self.a = match n {
                    1 => self.a as u8 as i8 as i32 as u32 & MASK,
                    2 => self.a as u16 as i16 as i32 as u32 & MASK,
                    _ => self.a,
                };
                self.set_nz(self.a);
            }
            0x18 | 0x19 => {
                // MOV A / ext_dta / ext_ptr / P, operand
                let v = if op >> 10 == 0x18 { self.read_reg(rom, op) } else { imm };
                match n {
                    0 => self.a = v,
                    1 => self.ext_dta = v,
                    2 => self.ext_ptr = v,
                    _ => self.p = v & 0x7fff,
                }
            }
            0x1a | 0x1b => {
                // Read one RAM byte into ram_dta.
                let at = if op >> 10 == 0x1a { self.read_reg(rom, op) } else { self.ram_ptr + imm };
                let b = self.ram_byte(at);
                self.ram_dta = Self::put_byte(self.ram_dta, n, b);
            }
            0x1c => {
                // Read a number from the data ROM.
                self.rom_dta = self.data_rom[self.read_reg(rom, op) as usize & 0x3ff];
            }
            0x1e | 0x1f => {
                // Set the low or high byte of P.
                let v = if op >> 10 == 0x1e { self.read_reg(rom, op) } else { imm } & 0xff;
                self.p = if n & 1 == 0 { (self.p & 0x7f00) | v } else { (self.p & 0x00ff) | (v << 8) & 0x7f00 };
            }
            0x20 | 0x21 => {
                let y = if op >> 10 == 0x20 { self.read_reg(rom, op) } else { imm };
                let x = self.shifted_a(op);
                self.a = self.add(x, y);
            }
            0x22 | 0x23 => {
                let x = if op >> 10 == 0x22 { self.read_reg(rom, op) } else { imm };
                let y = self.shifted_a(op);
                self.a = self.subtract(x, y);
            }
            0x24 | 0x25 => {
                let x = self.shifted_a(op);
                let y = if op >> 10 == 0x24 { self.read_reg(rom, op) } else { imm };
                self.a = self.subtract(x, y);
            }
            0x26 | 0x27 => {
                // Signed multiply: 24 x 24 = 48 bits, split into MH and ML.
                let y = if op >> 10 == 0x26 { self.read_reg(rom, op) } else { imm };
                let product = sign24(self.a) * sign24(y);
                self.ml = product as u32 & MASK;
                self.mh = (product >> 24) as u32 & MASK;
            }
            0x2a..=0x2f => {
                let y = if (op >> 10) & 1 == 0 { self.read_reg(rom, op) } else { imm };
                let x = self.shifted_a(op);
                self.a = match op >> 11 {
                    0x15 => x ^ y,
                    0x16 => x & y,
                    _ => x | y,
                } & MASK;
                self.set_nz(self.a);
            }
            0x30..=0x37 => {
                let by = if (op >> 10) & 1 == 0 { self.read_reg(rom, op) } else { imm } & 0x1f;
                let a = self.a;
                self.a = match op >> 11 {
                    0x18 => if by >= 24 { 0 } else { a >> by },                        // SHR
                    0x19 => (sign24(a) >> by.min(23)) as u32 & MASK,                    // SAR
                    0x1a => { let s = by % 24; ((a >> s) | (a << (24 - s))) & MASK }     // ROR
                    _ => if by >= 24 { 0 } else { (a << by) & MASK },                   // SHL
                };
                self.set_nz(self.a);
            }
            0x38 => self.write_reg(op, self.a), // MOV register, A
            0x3a | 0x3b => {
                // Write one byte of ram_dta into RAM.
                let at = if op >> 10 == 0x3a { self.read_reg(rom, op) } else { self.ram_ptr + imm } as usize & 0xfff;
                if at < self.ram.len() { self.ram[at] = Self::byte_of(self.ram_dta, n); }
            }
            0x3c => {
                // XCHG register, A
                let v = self.read_reg(rom, op);
                self.write_reg(op, self.a);
                self.a = v;
            }
            0x3f => self.busy = false, // STOP
            _ => {}
        }
    }
}

/// A 24-bit number with its sign stretched out.
fn sign24(v: u32) -> i64 { ((v << 8) as i32 >> 8) as i64 }

/// A byte of the game ROM at a SNES (LoROM) address.
fn rom_byte(rom: &[u8], addr: u32) -> u8 {
    if rom.is_empty() { return 0; }
    let linear = ((addr >> 16) as usize & 0x7f) << 15 | (addr as usize & 0x7fff);
    rom[crate::cart::mirror(linear, rom.len())]
}

/// An instruction: `offset` bytes after the program's SNES address `base`.
fn rom_word(rom: &[u8], base: u32, offset: u32) -> u32 {
    if rom.is_empty() { return 0; }
    let start = ((base >> 16) as usize & 0x7f) << 15 | (base as usize & 0x7fff);
    let at = start + offset as usize;
    rom[crate::cart::mirror(at, rom.len())] as u32 | (rom[crate::cart::mirror(at + 1, rom.len())] as u32) << 8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data ROM where entry i holds i * 3 (good enough to check the right one is read).
    fn chip() -> Cx4 {
        let mut d = Vec::new();
        for i in 0..1024u32 { let v = i * 3; d.extend_from_slice(&[v as u8, (v >> 8) as u8, (v >> 16) as u8]); }
        Cx4::new(&d).unwrap()
    }

    /// A LoROM game ROM with the program at $00:8000.
    fn rom_with(program: &[u16]) -> Vec<u8> {
        let mut rom = vec![0u8; 0x8000];
        for (i, w) in program.iter().enumerate() {
            rom[i * 2] = *w as u8;
            rom[i * 2 + 1] = (*w >> 8) as u8;
        }
        rom
    }

    /// Start the program at $00:8000 and run it until it stops.
    fn run(c: &mut Cx4, rom: &[u8]) {
        for (at, v) in [(0x7f49, 0x00), (0x7f4a, 0x80), (0x7f4b, 0x00), (0x7f4d, 0), (0x7f4e, 0)] {
            c.snes_write(rom, at, v);
        }
        c.snes_write(rom, 0x7f4f, 0);
        assert_eq!(c.snes_read(0x7f5e) & 0x40, 0x40, "busy while running");
        for _ in 0..10_000 {
            if !c.busy { break; }
            c.step(rom);
        }
        assert!(!c.busy, "the program stopped");
        assert_eq!(c.snes_read(0x7f5e) & 0x40, 0, "not busy any more");
    }

    #[test]
    fn registers_ram_and_their_copies() {
        let mut c = chip();
        let rom = rom_with(&[]);
        c.snes_write(&rom, 0x6005, 0x12);
        assert_eq!(c.snes_read(0x7005), 0x12, "$7000 is a copy of $6000");
        c.snes_write(&rom, 0x7f83, 0x34); // R1, low byte
        assert_eq!(c.r[1], 0x34);
        assert_eq!(c.snes_read(0x7fc3), 0x34, "$7FC0 is a copy of $7F80");
        c.snes_write(&rom, 0x7f48, 0xff);
        assert_eq!(c.snes_read(0x7f48), 0x01);
        assert_eq!(c.snes_read(0x7fb5), 0, "nothing at $7FB0-$7FBF");
    }

    #[test]
    fn math_and_flags() {
        let rom = rom_with(&[
            0x6400 | 0x10, // MOV A,#$10
            0x8400 | 0x05, // ADD A,A,#5      -> $15
            0xe000 | 0x60, // MOV R0,A
            0x8700 | 0x01, // ADD A,A*65536,#1 -> $150001
            0xe000 | 0x61, // MOV R1,A
            0x6400 | 0x03, // MOV A,#3
            0x9400 | 0x04, // SUB A,A,#4      -> $FFFFFF, borrow (C=0), negative
            0xe000 | 0x62, // MOV R2,A
            0x9c00 | 0x05, // SMUL A,#5       -> -5
            0x0000,        // NOP
            0x6000 | 0x02, // MOV A,ML
            0xe000 | 0x63, // MOV R3,A
            0x6000 | 0x01, // MOV A,MH
            0xe000 | 0x64, // MOV R4,A
            0xfc00,        // STOP
        ]);
        let mut c = chip();
        run(&mut c, &rom);
        assert_eq!(c.r[0], 0x15);
        assert_eq!(c.r[1], 0x15_0001);
        assert_eq!(c.r[2], 0xff_ffff);
        assert_eq!(c.r[3], 0xff_fffb, "-1 x 5 = -5 (low half)");
        assert_eq!(c.r[4], 0xff_ffff, "the high half is all sign");
    }

    #[test]
    fn calls_skips_ram_and_data_rom() {
        let rom = rom_with(&[
            0x2800 | 0x08, // 0: CALL 8
            0x6400 | 0x07, // 1: MOV A,#7
            0x2500 | 0x01, // 2: SKIPC (carry is set by the CMP at 9)
            0xe000 | 0x6f, // 3: MOV R15,A   (skipped)
            0xe000 | 0x6e, // 4: MOV R14,A
            0xfc00,        // 5: STOP
            0, 0,
            0x6400 | 0x02, // 8: MOV A,#2
            0x5400 | 0x01, // 9: CMP A,#1     (2 - 1: no borrow, C=1)
            0x7000,        // 10: MOV rom_dta,datarom[A]  (entry 2 = 6)
            0x6000 | 0x08, // 11: MOV A,rom_dta
            0xe000 | 0x0c, // 12: MOV ram_dta,A
            0xe800 | 0x5e, // 13: MOVB ram[$100],ram_dta.lsb ... ($5E = $000100)
            0x3c00,        // 14: RET
        ]);
        let mut c = chip();
        run(&mut c, &rom);
        assert_eq!(c.r[14], 7);
        assert_eq!(c.r[15], 0, "skipped");
        assert_eq!(c.ram[0x100], 6, "data ROM entry 2, stored in RAM");
    }

    #[test]
    fn dma_copies_rom_into_ram() {
        let mut rom = rom_with(&[]);
        rom[0x1234] = 0xab;
        rom[0x1235] = 0xcd;
        let mut c = chip();
        // source $00:9234, 2 bytes, to $6010
        for (at, v) in [(0x7f40, 0x34), (0x7f41, 0x92), (0x7f42, 0x00), (0x7f43, 2), (0x7f44, 0), (0x7f45, 0x10), (0x7f46, 0x60)] {
            c.snes_write(&rom, at, v);
        }
        c.snes_write(&rom, 0x7f47, 0);
        assert_eq!(&c.ram[0x10..0x12], &[0xab, 0xcd]);
    }
}

// Save states (src/state.rs). The data ROM comes from the firmware file, so it isn't saved.
impl crate::state::Save for Cx4 {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, ram, io, a, mh, ml, ext_ptr, ext_dta, rom_dta, ram_ptr, ram_dta, r, p,
            page, pc, stack, sp, n, z, c, v, busy, clock_hz, master_hz, master, remainder, instructions);
    }
}
