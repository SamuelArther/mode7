//! The sound CPU: a Sony SPC700 (inside the S-SMP chip).
//!
//! The SNES has a whole second little computer just for sound. Its CPU is the SPC700,
//! an 8-bit chip a lot like the 6502 (the NES CPU), but with its own opcode numbers
//! and some extra instructions (16-bit "word" math, multiply, divide, bit operations).
//! It runs at about 1.024 MHz and has 64 KB of its own RAM ("ARAM").
//!
//! Registers:
//! - A, X, Y: 8-bit. Y and A together make the 16-bit "YA" for word instructions.
//! - SP: stack pointer. The stack lives at $0100-$01FF.
//! - PC: program counter (16 bits).
//! - PSW: the flags (see the FLAG_ constants below).
//!
//! "Direct page" addresses are one byte long and point into page 0 ($00xx), or
//! page 1 ($01xx) when the P flag is on.
//!
//! Just like our 65816, every memory access goes through the `Bus` trait, one call per
//! CPU cycle, so the timers and the DSP can tick along at exactly the right moments.
//! Cycles where the CPU is only thinking call `idle()`.
//!
//! Written from the fullsnes / nocash documentation and proven against the
//! SingleStepTests spc700 suite (tests/spc700.rs), which checks every bus cycle.

/// What the SPC700 is plugged into. Each call is exactly one CPU cycle.
pub trait Bus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8);
    /// A cycle where the CPU doesn't touch memory.
    fn idle(&mut self);
}

// The bits of PSW.
pub const FLAG_C: u8 = 0x01; // carry
pub const FLAG_Z: u8 = 0x02; // zero
pub const FLAG_I: u8 = 0x04; // interrupts on (the SNES never sends the SPC700 any, so it does nothing)
pub const FLAG_H: u8 = 0x08; // half carry (carry out of bit 3), used by DAA/DAS
pub const FLAG_B: u8 = 0x10; // set by BRK
pub const FLAG_P: u8 = 0x20; // direct page is $01xx instead of $00xx
pub const FLAG_V: u8 = 0x40; // overflow (signed math went out of range)
pub const FLAG_N: u8 = 0x80; // negative (top bit of the result)

pub struct Spc700 {
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub sp: u8,
    pub pc: u16,
    pub psw: u8,
    /// SLEEP or STOP ran. The SNES has nothing that can wake the SPC700 up, so it
    /// stays like this until the console is reset.
    pub halted: bool,
    /// While halted the chip keeps going "idle, read, idle, read...". This remembers which is next.
    halt_read_next: bool,
}

impl Default for Spc700 {
    fn default() -> Self { Self::new() }
}

impl Spc700 {
    pub fn new() -> Spc700 {
        Spc700 { a: 0, x: 0, y: 0, sp: 0, pc: 0, psw: 0, halted: false, halt_read_next: false }
    }

    /// The reset button: start at the address stored in $FFFE-$FFFF
    /// (that's inside the boot ROM, which points to $FFC0).
    pub fn reset(&mut self, bus: &mut impl Bus) {
        self.psw = 0;
        self.halted = false;
        self.halt_read_next = false;
        let lo = bus.read(0xfffe) as u16;
        let hi = bus.read(0xffff) as u16;
        self.pc = hi << 8 | lo;
    }

    pub fn ya(&self) -> u16 { (self.y as u16) << 8 | self.a as u16 }
    fn set_ya(&mut self, v: u16) {
        self.y = (v >> 8) as u8;
        self.a = v as u8;
    }

    fn flag(&self, f: u8) -> bool { self.psw & f != 0 }
    fn set_flag(&mut self, f: u8, on: bool) {
        if on { self.psw |= f } else { self.psw &= !f }
    }
    /// Set N and Z from an 8-bit result.
    fn nz(&mut self, v: u8) {
        self.set_flag(FLAG_N, v & 0x80 != 0);
        self.set_flag(FLAG_Z, v == 0);
    }
    /// Set N and Z from a 16-bit result.
    fn nz16(&mut self, v: u16) {
        self.set_flag(FLAG_N, v & 0x8000 != 0);
        self.set_flag(FLAG_Z, v == 0);
    }

    // ---------- bus helpers ----------

    /// Read the next byte of the instruction and move PC past it.
    fn fetch(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }
    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch(bus) as u16;
        let hi = self.fetch(bus) as u16;
        hi << 8 | lo
    }
    /// A wasted cycle where the chip reads the next byte but doesn't use it (PC stays put).
    fn dummy_read(&mut self, bus: &mut impl Bus) {
        bus.read(self.pc);
    }
    /// The full address of direct-page byte `d` (page 0, or page 1 if P is on).
    fn dp(&self, d: u8) -> u16 {
        if self.flag(FLAG_P) { 0x100 | d as u16 } else { d as u16 }
    }
    /// Read a 16-bit word from the direct page. The second byte wraps around inside the page.
    fn read_dp16(&mut self, bus: &mut impl Bus, d: u8) -> u16 {
        let lo = bus.read(self.dp(d)) as u16;
        let hi = bus.read(self.dp(d.wrapping_add(1))) as u16;
        hi << 8 | lo
    }
    fn push(&mut self, bus: &mut impl Bus, v: u8) {
        bus.write(0x100 | self.sp as u16, v);
        self.sp = self.sp.wrapping_sub(1);
    }
    fn pop(&mut self, bus: &mut impl Bus) -> u8 {
        self.sp = self.sp.wrapping_add(1);
        bus.read(0x100 | self.sp as u16)
    }

    // ---------- addressing modes (each one does its own bus cycles) ----------
    // They return the address of the operand.

    /// d: one byte of direct page address.
    fn addr_dp(&mut self, bus: &mut impl Bus) -> u16 {
        let d = self.fetch(bus);
        self.dp(d)
    }
    /// d+X (wraps inside the direct page). One extra cycle to do the add.
    fn addr_dp_x(&mut self, bus: &mut impl Bus) -> u16 {
        let d = self.fetch(bus);
        bus.idle();
        self.dp(d.wrapping_add(self.x))
    }
    /// d+Y
    fn addr_dp_y(&mut self, bus: &mut impl Bus) -> u16 {
        let d = self.fetch(bus);
        bus.idle();
        self.dp(d.wrapping_add(self.y))
    }
    /// !a: a full 16-bit address.
    fn addr_abs(&mut self, bus: &mut impl Bus) -> u16 {
        self.fetch16(bus)
    }
    /// !a+X or !a+Y. One extra cycle to do the add.
    fn addr_abs_index(&mut self, bus: &mut impl Bus, index: u8) -> u16 {
        let a = self.fetch16(bus);
        bus.idle();
        a.wrapping_add(index as u16)
    }
    /// [d+X]: there's a 16-bit pointer at d+X; the operand is where it points.
    fn addr_dp_x_indirect(&mut self, bus: &mut impl Bus) -> u16 {
        let d = self.fetch(bus);
        bus.idle();
        self.read_dp16(bus, d.wrapping_add(self.x))
    }
    /// [d]+Y: there's a 16-bit pointer at d; the operand is where it points, plus Y.
    fn addr_dp_indirect_y(&mut self, bus: &mut impl Bus) -> u16 {
        let d = self.fetch(bus);
        bus.idle();
        self.read_dp16(bus, d).wrapping_add(self.y as u16)
    }
    /// The 13-bit address + bit number used by the "1-bit" instructions (OR1, MOV1, ...).
    /// The top 3 bits of the 16-bit operand pick the bit, the low 13 bits are the address.
    fn addr_bit(&mut self, bus: &mut impl Bus) -> (u16, u8) {
        let w = self.fetch16(bus);
        (w & 0x1fff, (w >> 13) as u8)
    }

    // ---------- the math unit ----------

    fn alu(&mut self, op: u8, a: u8, b: u8) -> u8 {
        match op {
            0 => { let r = a | b; self.nz(r); r }   // OR
            1 => { let r = a & b; self.nz(r); r }   // AND
            2 => { let r = a ^ b; self.nz(r); r }   // EOR (exclusive or)
            3 => { self.compare(a, b); a }          // CMP: just the flags, nothing changes
            4 => self.adc(a, b),                    // ADC
            _ => self.adc(a, !b),                   // SBC is ADC with the bits of b flipped
        }
    }
    fn compare(&mut self, a: u8, b: u8) {
        let r = a.wrapping_sub(b);
        self.nz(r);
        self.set_flag(FLAG_C, a >= b);
    }
    /// Add with carry. H = carry out of bit 3, V = the signed answer didn't fit.
    fn adc(&mut self, a: u8, b: u8) -> u8 {
        let sum = a as u16 + b as u16 + self.flag(FLAG_C) as u16;
        let r = sum as u8;
        self.set_flag(FLAG_C, sum > 0xff);
        self.set_flag(FLAG_H, (a ^ b ^ r) & 0x10 != 0);
        self.set_flag(FLAG_V, !(a ^ b) & (a ^ r) & 0x80 != 0);
        self.nz(r);
        r
    }
    /// The shift/rotate/increment/decrement group. `op` is the top 3 bits of the opcode.
    fn shift(&mut self, op: u8, v: u8) -> u8 {
        let r = match op {
            0 => { self.set_flag(FLAG_C, v & 0x80 != 0); v << 1 }                       // ASL
            1 => { let c = self.flag(FLAG_C) as u8; self.set_flag(FLAG_C, v & 0x80 != 0); v << 1 | c } // ROL
            2 => { self.set_flag(FLAG_C, v & 1 != 0); v >> 1 }                          // LSR
            3 => { let c = self.flag(FLAG_C) as u8; self.set_flag(FLAG_C, v & 1 != 0); v >> 1 | c << 7 } // ROR
            4 => v.wrapping_sub(1),                                                     // DEC
            _ => v.wrapping_add(1),                                                     // INC
        };
        self.nz(r);
        r
    }

    /// Relative branch: if `take`, jump by the signed offset (costs 2 more cycles).
    fn branch(&mut self, bus: &mut impl Bus, offset: u8, take: bool) {
        if take {
            bus.idle();
            bus.idle();
            self.pc = self.pc.wrapping_add(offset as i8 as u16);
        }
    }

    /// Call a subroutine: push the return address (high byte first) and jump.
    fn call(&mut self, bus: &mut impl Bus, target: u16) {
        let pc = self.pc;
        self.push(bus, (pc >> 8) as u8);
        self.push(bus, pc as u8);
        self.pc = target;
    }

    /// Run one instruction (or one sleeping cycle if the chip is halted).
    pub fn step(&mut self, bus: &mut impl Bus) {
        if self.halted {
            // Asleep for good: the chip keeps clocking, alternating these two cycles.
            if self.halt_read_next { self.dummy_read(bus) } else { bus.idle() }
            self.halt_read_next = !self.halt_read_next;
            return;
        }
        let op = self.fetch(bus);
        // Many opcodes come in families laid out in a grid: the top 3 bits pick WHAT to do
        // (OR, AND, EOR, CMP, ADC, SBC...) and the low 5 bits pick the addressing mode.
        let group = op >> 5;
        match op {
            // ---------- the 6 math ops (OR AND EOR CMP ADC SBC) on A ----------
            0x04 | 0x24 | 0x44 | 0x64 | 0x84 | 0xa4 => { // A, d
                let ea = self.addr_dp(bus);
                let v = bus.read(ea);
                self.a = self.alu(group, self.a, v);
            }
            0x05 | 0x25 | 0x45 | 0x65 | 0x85 | 0xa5 => { // A, !a
                let ea = self.addr_abs(bus);
                let v = bus.read(ea);
                self.a = self.alu(group, self.a, v);
            }
            0x06 | 0x26 | 0x46 | 0x66 | 0x86 | 0xa6 => { // A, (X)
                self.dummy_read(bus);
                let v = bus.read(self.dp(self.x));
                self.a = self.alu(group, self.a, v);
            }
            0x07 | 0x27 | 0x47 | 0x67 | 0x87 | 0xa7 => { // A, [d+X]
                let ea = self.addr_dp_x_indirect(bus);
                let v = bus.read(ea);
                self.a = self.alu(group, self.a, v);
            }
            0x08 | 0x28 | 0x48 | 0x68 | 0x88 | 0xa8 => { // A, #imm
                let v = self.fetch(bus);
                self.a = self.alu(group, self.a, v);
            }
            0x09 | 0x29 | 0x49 | 0x69 | 0x89 | 0xa9 => { // dd, ds  (two direct page bytes)
                let src = self.addr_dp(bus);
                let b = bus.read(src);
                let dst = self.addr_dp(bus);
                let a = bus.read(dst);
                let r = self.alu(group, a, b);
                if group == 3 { bus.idle() } else { bus.write(dst, r) }
            }
            0x14 | 0x34 | 0x54 | 0x74 | 0x94 | 0xb4 => { // A, d+X
                let ea = self.addr_dp_x(bus);
                let v = bus.read(ea);
                self.a = self.alu(group, self.a, v);
            }
            0x15 | 0x35 | 0x55 | 0x75 | 0x95 | 0xb5 => { // A, !a+X
                let ea = self.addr_abs_index(bus, self.x);
                let v = bus.read(ea);
                self.a = self.alu(group, self.a, v);
            }
            0x16 | 0x36 | 0x56 | 0x76 | 0x96 | 0xb6 => { // A, !a+Y
                let ea = self.addr_abs_index(bus, self.y);
                let v = bus.read(ea);
                self.a = self.alu(group, self.a, v);
            }
            0x17 | 0x37 | 0x57 | 0x77 | 0x97 | 0xb7 => { // A, [d]+Y
                let ea = self.addr_dp_indirect_y(bus);
                let v = bus.read(ea);
                self.a = self.alu(group, self.a, v);
            }
            0x18 | 0x38 | 0x58 | 0x78 | 0x98 | 0xb8 => { // d, #imm
                let b = self.fetch(bus);
                let dst = self.addr_dp(bus);
                let a = bus.read(dst);
                let r = self.alu(group, a, b);
                if group == 3 { bus.idle() } else { bus.write(dst, r) }
            }
            0x19 | 0x39 | 0x59 | 0x79 | 0x99 | 0xb9 => { // (X), (Y)
                self.dummy_read(bus);
                let b = bus.read(self.dp(self.y));
                let dst = self.dp(self.x);
                let a = bus.read(dst);
                let r = self.alu(group, a, b);
                if group == 3 { bus.idle() } else { bus.write(dst, r) }
            }

            // ---------- compare X / Y ----------
            0xc8 => { let v = self.fetch(bus); self.compare(self.x, v); }
            0x3e => { let ea = self.addr_dp(bus); let v = bus.read(ea); self.compare(self.x, v); }
            0x1e => { let ea = self.addr_abs(bus); let v = bus.read(ea); self.compare(self.x, v); }
            0xad => { let v = self.fetch(bus); self.compare(self.y, v); }
            0x7e => { let ea = self.addr_dp(bus); let v = bus.read(ea); self.compare(self.y, v); }
            0x5e => { let ea = self.addr_abs(bus); let v = bus.read(ea); self.compare(self.y, v); }

            // ---------- shifts, rotates, increments, decrements ----------
            0x0b | 0x2b | 0x4b | 0x6b | 0x8b | 0xab => { // d
                let ea = self.addr_dp(bus);
                let v = bus.read(ea);
                let r = self.shift(group, v);
                bus.write(ea, r);
            }
            0x1b | 0x3b | 0x5b | 0x7b | 0x9b | 0xbb => { // d+X
                let ea = self.addr_dp_x(bus);
                let v = bus.read(ea);
                let r = self.shift(group, v);
                bus.write(ea, r);
            }
            0x0c | 0x2c | 0x4c | 0x6c | 0x8c | 0xac => { // !a
                let ea = self.addr_abs(bus);
                let v = bus.read(ea);
                let r = self.shift(group, v);
                bus.write(ea, r);
            }
            0x1c | 0x3c | 0x5c | 0x7c | 0x9c | 0xbc => { // A
                self.dummy_read(bus);
                self.a = self.shift(group, self.a);
            }
            0x1d => { self.dummy_read(bus); self.x = self.shift(4, self.x); } // DEC X
            0x3d => { self.dummy_read(bus); self.x = self.shift(5, self.x); } // INC X
            0xdc => { self.dummy_read(bus); self.y = self.shift(4, self.y); } // DEC Y
            0xfc => { self.dummy_read(bus); self.y = self.shift(5, self.y); } // INC Y

            // ---------- loads ----------
            0xe8 => { self.a = self.fetch(bus); self.nz(self.a); }                 // MOV A,#imm
            0xcd => { self.x = self.fetch(bus); self.nz(self.x); }                 // MOV X,#imm
            0x8d => { self.y = self.fetch(bus); self.nz(self.y); }                 // MOV Y,#imm
            0xe4 => { let ea = self.addr_dp(bus); self.a = bus.read(ea); self.nz(self.a); }
            0xf4 => { let ea = self.addr_dp_x(bus); self.a = bus.read(ea); self.nz(self.a); }
            0xe5 => { let ea = self.addr_abs(bus); self.a = bus.read(ea); self.nz(self.a); }
            0xf5 => { let ea = self.addr_abs_index(bus, self.x); self.a = bus.read(ea); self.nz(self.a); }
            0xf6 => { let ea = self.addr_abs_index(bus, self.y); self.a = bus.read(ea); self.nz(self.a); }
            0xe6 => { self.dummy_read(bus); self.a = bus.read(self.dp(self.x)); self.nz(self.a); } // MOV A,(X)
            0xbf => { // MOV A,(X)+
                self.dummy_read(bus);
                self.a = bus.read(self.dp(self.x));
                bus.idle();
                self.x = self.x.wrapping_add(1);
                self.nz(self.a);
            }
            0xf7 => { let ea = self.addr_dp_indirect_y(bus); self.a = bus.read(ea); self.nz(self.a); }
            0xe7 => { let ea = self.addr_dp_x_indirect(bus); self.a = bus.read(ea); self.nz(self.a); }
            0xf8 => { let ea = self.addr_dp(bus); self.x = bus.read(ea); self.nz(self.x); }
            0xf9 => { let ea = self.addr_dp_y(bus); self.x = bus.read(ea); self.nz(self.x); }
            0xe9 => { let ea = self.addr_abs(bus); self.x = bus.read(ea); self.nz(self.x); }
            0xeb => { let ea = self.addr_dp(bus); self.y = bus.read(ea); self.nz(self.y); }
            0xfb => { let ea = self.addr_dp_x(bus); self.y = bus.read(ea); self.nz(self.y); }
            0xec => { let ea = self.addr_abs(bus); self.y = bus.read(ea); self.nz(self.y); }
            0xba => { // MOVW YA,d
                let d = self.fetch(bus);
                let lo = bus.read(self.dp(d));
                bus.idle();
                let hi = bus.read(self.dp(d.wrapping_add(1)));
                self.a = lo;
                self.y = hi;
                self.nz16(self.ya());
            }

            // ---------- stores ----------
            // Most stores read the address first even though they don't need to (the chip
            // does stores the same way it does read-modify-write). That matters: reading
            // a timer output register clears it!
            0xc4 => { let ea = self.addr_dp(bus); bus.read(ea); bus.write(ea, self.a); }
            0xd4 => { let ea = self.addr_dp_x(bus); bus.read(ea); bus.write(ea, self.a); }
            0xc5 => { let ea = self.addr_abs(bus); bus.read(ea); bus.write(ea, self.a); }
            0xd5 => { let ea = self.addr_abs_index(bus, self.x); bus.read(ea); bus.write(ea, self.a); }
            0xd6 => { let ea = self.addr_abs_index(bus, self.y); bus.read(ea); bus.write(ea, self.a); }
            0xc6 => { // MOV (X),A
                self.dummy_read(bus);
                let ea = self.dp(self.x);
                bus.read(ea);
                bus.write(ea, self.a);
            }
            0xaf => { // MOV (X)+,A  (no extra read on this one)
                self.dummy_read(bus);
                bus.idle();
                bus.write(self.dp(self.x), self.a);
                self.x = self.x.wrapping_add(1);
            }
            0xc7 => { let ea = self.addr_dp_x_indirect(bus); bus.read(ea); bus.write(ea, self.a); }
            0xd7 => { // MOV [d]+Y,A  (the extra cycle comes after reading the pointer here)
                let d = self.fetch(bus);
                let ptr = self.read_dp16(bus, d);
                bus.idle();
                let ea = ptr.wrapping_add(self.y as u16);
                bus.read(ea);
                bus.write(ea, self.a);
            }
            0xd8 => { let ea = self.addr_dp(bus); bus.read(ea); bus.write(ea, self.x); }
            0xd9 => { let ea = self.addr_dp_y(bus); bus.read(ea); bus.write(ea, self.x); }
            0xc9 => { let ea = self.addr_abs(bus); bus.read(ea); bus.write(ea, self.x); }
            0xcb => { let ea = self.addr_dp(bus); bus.read(ea); bus.write(ea, self.y); }
            0xdb => { let ea = self.addr_dp_x(bus); bus.read(ea); bus.write(ea, self.y); }
            0xcc => { let ea = self.addr_abs(bus); bus.read(ea); bus.write(ea, self.y); }
            0x8f => { // MOV d,#imm
                let v = self.fetch(bus);
                let ea = self.addr_dp(bus);
                bus.read(ea);
                bus.write(ea, v);
            }
            0xfa => { // MOV dd,ds  (no extra read of the destination)
                let src = self.addr_dp(bus);
                let v = bus.read(src);
                let dst = self.addr_dp(bus);
                bus.write(dst, v);
            }
            0xda => { // MOVW d,YA  (reads only the low byte first)
                let d = self.fetch(bus);
                bus.read(self.dp(d));
                bus.write(self.dp(d), self.a);
                bus.write(self.dp(d.wrapping_add(1)), self.y);
            }

            // ---------- register to register ----------
            0x7d => { self.dummy_read(bus); self.a = self.x; self.nz(self.a); }   // MOV A,X
            0xdd => { self.dummy_read(bus); self.a = self.y; self.nz(self.a); }   // MOV A,Y
            0x5d => { self.dummy_read(bus); self.x = self.a; self.nz(self.x); }   // MOV X,A
            0xfd => { self.dummy_read(bus); self.y = self.a; self.nz(self.y); }   // MOV Y,A
            0x9d => { self.dummy_read(bus); self.x = self.sp; self.nz(self.x); }  // MOV X,SP
            0xbd => { self.dummy_read(bus); self.sp = self.x; }                   // MOV SP,X (no flags)

            // ---------- stack ----------
            0x2d => { self.dummy_read(bus); self.push(bus, self.a); bus.idle(); }
            0x4d => { self.dummy_read(bus); self.push(bus, self.x); bus.idle(); }
            0x6d => { self.dummy_read(bus); self.push(bus, self.y); bus.idle(); }
            0x0d => { self.dummy_read(bus); self.push(bus, self.psw); bus.idle(); }
            0xae => { self.dummy_read(bus); bus.idle(); self.a = self.pop(bus); }
            0xce => { self.dummy_read(bus); bus.idle(); self.x = self.pop(bus); }
            0xee => { self.dummy_read(bus); bus.idle(); self.y = self.pop(bus); }
            0x8e => { self.dummy_read(bus); bus.idle(); self.psw = self.pop(bus); }

            // ---------- 16-bit (word) math on YA ----------
            0x7a | 0x9a => { // ADDW / SUBW YA,d
                let d = self.fetch(bus);
                let lo = bus.read(self.dp(d)) as u16;
                bus.idle();
                let hi = bus.read(self.dp(d.wrapping_add(1))) as u16;
                let m = hi << 8 | lo;
                // It works like two 8-bit adds: low bytes first, then high bytes with the carry.
                // So H ends up as the carry out of bit 11, V from the high byte.
                let (m, carry_in) = if op == 0x7a { (m, false) } else { (!m, true) };
                self.set_flag(FLAG_C, carry_in);
                let ya = self.ya();
                let lo = self.adc(ya as u8, m as u8);
                let hi = self.adc((ya >> 8) as u8, (m >> 8) as u8);
                self.a = lo;
                self.y = hi;
                self.nz16(self.ya());
            }
            0x5a => { // CMPW YA,d
                let d = self.fetch(bus);
                let m = self.read_dp16(bus, d);
                let ya = self.ya();
                self.nz16(ya.wrapping_sub(m));
                self.set_flag(FLAG_C, ya >= m);
            }
            0x3a | 0x1a => { // INCW / DECW d  (low byte, then high byte, each read then written)
                let d = self.fetch(bus);
                let lo = bus.read(self.dp(d)) as u16;
                let delta = if op == 0x3a { 1u16 } else { 0xffff };
                let low_result = lo.wrapping_add(delta) as u8;
                bus.write(self.dp(d), low_result);
                let hi = bus.read(self.dp(d.wrapping_add(1))) as u16;
                let r = (hi << 8 | lo).wrapping_add(delta);
                bus.write(self.dp(d.wrapping_add(1)), (r >> 8) as u8);
                self.nz16(r);
            }
            0xcf => { // MUL YA: YA = Y * A. N and Z only look at Y (the high byte).
                self.dummy_read(bus);
                for _ in 0..7 { bus.idle(); }
                let r = self.y as u16 * self.a as u16;
                self.set_ya(r);
                self.nz(self.y);
            }
            0x9e => { // DIV YA,X: A = YA / X, Y = remainder
                self.dummy_read(bus);
                for _ in 0..10 { bus.idle(); }
                self.divide();
            }

            // ---------- decimal adjust ----------
            0xdf => { // DAA: fix A up after adding two BCD numbers
                self.dummy_read(bus);
                bus.idle();
                if self.flag(FLAG_C) || self.a > 0x99 {
                    self.a = self.a.wrapping_add(0x60);
                    self.set_flag(FLAG_C, true);
                }
                if self.flag(FLAG_H) || self.a & 0x0f > 9 {
                    self.a = self.a.wrapping_add(6);
                }
                self.nz(self.a);
            }
            0xbe => { // DAS: fix A up after subtracting two BCD numbers
                self.dummy_read(bus);
                bus.idle();
                if !self.flag(FLAG_C) || self.a > 0x99 {
                    self.a = self.a.wrapping_sub(0x60);
                    self.set_flag(FLAG_C, false);
                }
                if !self.flag(FLAG_H) || self.a & 0x0f > 9 {
                    self.a = self.a.wrapping_sub(6);
                }
                self.nz(self.a);
            }
            0x9f => { // XCN: swap the two halves of A
                self.dummy_read(bus);
                bus.idle();
                bus.idle();
                bus.idle();
                self.a = self.a.rotate_left(4);
                self.nz(self.a);
            }

            // ---------- single bits ----------
            _ if op & 0x0f == 0x02 => { // SET1 d.b / CLR1 d.b (bit number = top 3 bits)
                let bit = 1u8 << (op >> 5);
                let ea = self.addr_dp(bus);
                let v = bus.read(ea);
                bus.write(ea, if op & 0x10 == 0 { v | bit } else { v & !bit });
            }
            _ if op & 0x0f == 0x03 => { // BBS d.b,rel / BBC d.b,rel
                let bit = 1u8 << (op >> 5);
                let ea = self.addr_dp(bus);
                let v = bus.read(ea);
                bus.idle();
                let rel = self.fetch(bus);
                let set = v & bit != 0;
                self.branch(bus, rel, if op & 0x10 == 0 { set } else { !set });
            }
            0x0e | 0x4e => { // TSET1 / TCLR1 !a: flags like CMP A,mem, then set/clear A's bits in mem
                let ea = self.addr_abs(bus);
                let v = bus.read(ea);
                self.nz(self.a.wrapping_sub(v));
                bus.read(ea);
                bus.write(ea, if op == 0x0e { v | self.a } else { v & !self.a });
            }
            0x0a | 0x2a => { // OR1 C,m.b  /  OR1 C,/m.b
                let (ea, b) = self.addr_bit(bus);
                let bit = (bus.read(ea) >> b) & 1 != 0;
                bus.idle();
                let bit = if op == 0x2a { !bit } else { bit };
                self.set_flag(FLAG_C, self.flag(FLAG_C) | bit);
            }
            0x4a | 0x6a => { // AND1 C,m.b  /  AND1 C,/m.b
                let (ea, b) = self.addr_bit(bus);
                let bit = (bus.read(ea) >> b) & 1 != 0;
                let bit = if op == 0x6a { !bit } else { bit };
                self.set_flag(FLAG_C, self.flag(FLAG_C) & bit);
            }
            0x8a => { // EOR1 C,m.b
                let (ea, b) = self.addr_bit(bus);
                let bit = (bus.read(ea) >> b) & 1 != 0;
                bus.idle();
                self.set_flag(FLAG_C, self.flag(FLAG_C) ^ bit);
            }
            0xaa => { // MOV1 C,m.b
                let (ea, b) = self.addr_bit(bus);
                let bit = (bus.read(ea) >> b) & 1 != 0;
                self.set_flag(FLAG_C, bit);
            }
            0xca => { // MOV1 m.b,C
                let (ea, b) = self.addr_bit(bus);
                let v = bus.read(ea);
                bus.idle();
                let v = if self.flag(FLAG_C) { v | 1 << b } else { v & !(1 << b) };
                bus.write(ea, v);
            }
            0xea => { // NOT1 m.b
                let (ea, b) = self.addr_bit(bus);
                let v = bus.read(ea);
                bus.write(ea, v ^ 1 << b);
            }

            // ---------- flags ----------
            0x60 => { self.dummy_read(bus); self.set_flag(FLAG_C, false); }  // CLRC
            0x80 => { self.dummy_read(bus); self.set_flag(FLAG_C, true); }   // SETC
            0xed => { self.dummy_read(bus); bus.idle(); self.psw ^= FLAG_C; } // NOTC
            0xe0 => { self.dummy_read(bus); self.psw &= !(FLAG_V | FLAG_H); } // CLRV
            0x20 => { self.dummy_read(bus); self.set_flag(FLAG_P, false); }  // CLRP
            0x40 => { self.dummy_read(bus); self.set_flag(FLAG_P, true); }   // SETP
            0xa0 => { self.dummy_read(bus); bus.idle(); self.set_flag(FLAG_I, true); }  // EI
            0xc0 => { self.dummy_read(bus); bus.idle(); self.set_flag(FLAG_I, false); } // DI

            // ---------- branches and jumps ----------
            0x10 | 0x30 | 0x50 | 0x70 | 0x90 | 0xb0 | 0xd0 | 0xf0 => {
                // BPL BMI BVC BVS BCC BCS BNE BEQ: pairs of (flag clear, flag set).
                let rel = self.fetch(bus);
                let flag = [FLAG_N, FLAG_V, FLAG_C, FLAG_Z][(op >> 6) as usize];
                let want_set = op & 0x20 != 0;
                self.branch(bus, rel, self.flag(flag) == want_set);
            }
            0x2f => { let rel = self.fetch(bus); self.branch(bus, rel, true); } // BRA
            0x2e => { // CBNE d,rel: branch if A != mem
                let ea = self.addr_dp(bus);
                let v = bus.read(ea);
                bus.idle();
                let rel = self.fetch(bus);
                self.branch(bus, rel, self.a != v);
            }
            0xde => { // CBNE d+X,rel
                let ea = self.addr_dp_x(bus);
                let v = bus.read(ea);
                bus.idle();
                let rel = self.fetch(bus);
                self.branch(bus, rel, self.a != v);
            }
            0x6e => { // DBNZ d,rel: decrement mem, branch if it isn't zero
                let ea = self.addr_dp(bus);
                let v = bus.read(ea).wrapping_sub(1);
                bus.write(ea, v);
                let rel = self.fetch(bus);
                self.branch(bus, rel, v != 0);
            }
            0xfe => { // DBNZ Y,rel
                self.dummy_read(bus);
                bus.idle();
                let rel = self.fetch(bus);
                self.y = self.y.wrapping_sub(1);
                self.branch(bus, rel, self.y != 0);
            }
            0x5f => { self.pc = self.addr_abs(bus); } // JMP !a
            0x1f => { // JMP [!a+X]
                let ptr = self.addr_abs_index(bus, self.x);
                let lo = bus.read(ptr) as u16;
                let hi = bus.read(ptr.wrapping_add(1)) as u16;
                self.pc = hi << 8 | lo;
            }
            0x3f => { // CALL !a
                let target = self.addr_abs(bus);
                bus.idle();
                self.call(bus, target);
                bus.idle();
                bus.idle();
            }
            0x4f => { // PCALL u: call $FFxx
                let u = self.fetch(bus);
                bus.idle();
                self.call(bus, 0xff00 | u as u16);
                bus.idle();
            }
            _ if op & 0x0f == 0x01 => { // TCALL n: call through the table at $FFDE going down
                let n = (op >> 4) as u16;
                self.dummy_read(bus);
                bus.idle();
                self.call(bus, 0);
                bus.idle();
                let vector = 0xffde - n * 2;
                let lo = bus.read(vector) as u16;
                let hi = bus.read(vector + 1) as u16;
                self.pc = hi << 8 | lo;
            }
            0x0f => { // BRK: like TCALL 0, but also pushes the flags and sets B
                self.dummy_read(bus);
                self.call(bus, 0);
                self.push(bus, self.psw);
                bus.idle();
                let lo = bus.read(0xffde) as u16;
                let hi = bus.read(0xffdf) as u16;
                self.pc = hi << 8 | lo;
                self.set_flag(FLAG_B, true);
                self.set_flag(FLAG_I, false);
            }
            0x6f => { // RET
                self.dummy_read(bus);
                bus.idle();
                let lo = self.pop(bus) as u16;
                let hi = self.pop(bus) as u16;
                self.pc = hi << 8 | lo;
            }
            0x7f => { // RETI (called RET1 in Sony's docs): pop the flags, then the address
                self.dummy_read(bus);
                bus.idle();
                self.psw = self.pop(bus);
                let lo = self.pop(bus) as u16;
                let hi = self.pop(bus) as u16;
                self.pc = hi << 8 | lo;
            }

            // ---------- the rest ----------
            0x00 => self.dummy_read(bus), // NOP
            0xef | 0xff => { // SLEEP / STOP: halt until reset
                self.dummy_read(bus);
                self.halted = true;
                self.halt_read_next = false;
            }
            _ => unreachable!("every SPC700 opcode is handled above (missing {op:02X})"),
        }
    }

    /// DIV YA,X. For normal cases this is just "A = YA / X, Y = YA mod X". But the chip
    /// only has room for an 8-bit answer, and when the real answer is too big (or X is 0)
    /// it gives strange-looking results. This formula reproduces exactly what the real
    /// chip's step-by-step divider produces in those cases too.
    fn divide(&mut self) {
        let ya = self.ya() as u32;
        let x = self.x as u32;
        // H and V are decided before dividing.
        self.set_flag(FLAG_H, (self.y & 0x0f) >= (self.x & 0x0f));
        self.set_flag(FLAG_V, self.y as u32 >= x);
        if (self.y as u32) < x << 1 {
            // The answer fits in 9 bits: it's a normal divide.
            self.a = (ya / x) as u8;
            self.y = (ya % x) as u8;
        } else {
            // Overflow: the chip's divider ends up computing this instead.
            let over = ya - (x << 9);
            self.a = (255 - over / (256 - x)) as u8;
            self.y = (x + over % (256 - x)) as u8;
        }
        self.nz(self.a);
    }
}

// Save states (src/state.rs): the sound CPU's registers.
impl crate::state::Save for Spc700 {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, a, x, y, sp, pc, psw, halted, halt_read_next);
    }
}
