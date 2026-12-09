//! The SNES CPU: a Ricoh 5A22, which is a WDC 65C816 core plus some extras
//! (the extras, like DMA and the multiplier, live in bus.rs).
//!
//! The 65816 is a 16-bit upgrade of the 6502 (the NES CPU). It can pretend to BE a
//! 6502 ("emulation mode", E=1), which is how it starts up, or run in "native mode"
//! (E=0) where the A, X and Y registers can each be 8 or 16 bits wide:
//! - the M flag picks the width of A and memory operations (1 = 8-bit, 0 = 16-bit)
//! - the X flag picks the width of X and Y (1 = 8-bit, 0 = 16-bit)
//!
//! Addresses are 24 bits: an 8-bit "bank" number plus a 16-bit address inside the bank.
//! - PBR (program bank) + PC tells where the next instruction is.
//! - DBR (data bank) is the bank used by most "absolute" memory operations.
//! - D (direct page) is a 16-bit offset in bank 0 for the short "direct page" addresses.
//! - S (stack pointer) also lives in bank 0.
//!
//! Every single memory access goes through the `Bus` trait, one call per CPU cycle,
//! so the rest of the system can charge the right amount of time for each one
//! (on the SNES some memory is slower than other memory).
//!
//! Proven against the SingleStepTests 65816 suite (tests/singlestep.rs), which
//! checks registers, memory, and every bus cycle of every instruction.

/// What the CPU is plugged into. Each call is exactly one CPU cycle.
pub trait Bus {
    /// Read one byte from a 24-bit address.
    fn read(&mut self, addr: u32) -> u8;
    /// Write one byte to a 24-bit address.
    fn write(&mut self, addr: u32, value: u8);
    /// An "internal operation" cycle: the CPU is busy thinking and doesn't use memory.
    fn idle(&mut self);
    /// Read a byte of an interrupt or reset vector. The real chip has a pin (VPB) that says
    /// "I'm reading a vector right now", and some cartridge chips (like the SA-1) use it to
    /// hand the CPU a different address. Normally it's just a read.
    fn read_vector(&mut self, addr: u32) -> u8 { self.read(addr) }
}

// The bits of the P (processor status) register.
pub const FLAG_C: u8 = 0x01; // carry
pub const FLAG_Z: u8 = 0x02; // zero: the last result was 0
pub const FLAG_I: u8 = 0x04; // IRQ disable
pub const FLAG_D: u8 = 0x08; // decimal mode for ADC/SBC
pub const FLAG_X: u8 = 0x10; // 8-bit X and Y (in emulation mode this bit is the "B" break flag)
pub const FLAG_M: u8 = 0x20; // 8-bit A and memory
pub const FLAG_V: u8 = 0x40; // overflow (signed math went out of range)
pub const FLAG_N: u8 = 0x80; // negative: the top bit of the last result

/// The different reasons the CPU can jump to an interrupt handler.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Interrupt {
    Cop,
    Brk,
    Abort,
    Nmi,
    Irq,
}

/// A memory address worked out by an addressing mode, plus how it wraps when a
/// 16-bit value needs the byte after it.
#[derive(Clone, Copy)]
struct Ea {
    addr: u32,
    /// Direct page and stack addresses stay inside bank 0 (they wrap from $FFFF to $0000).
    /// Everything else just keeps counting into the next bank.
    bank0: bool,
}

impl Ea {
    fn data(addr: u32) -> Ea { Ea { addr: addr & 0xff_ffff, bank0: false } }
    fn bank0(addr: u32) -> Ea { Ea { addr: addr & 0xffff, bank0: true } }
    /// The address of the next byte (the high half of a 16-bit value).
    fn next(self) -> u32 {
        if self.bank0 { (self.addr + 1) & 0xffff } else { (self.addr + 1) & 0xff_ffff }
    }
}

pub struct Cpu {
    /// The accumulator. When M=1 only the low byte (A) is used and the high byte (B) just waits.
    pub a: u16,
    pub x: u16,
    pub y: u16,
    /// Stack pointer. In emulation mode its high byte is always $01, like a 6502.
    pub s: u16,
    /// Direct page register.
    pub d: u16,
    pub pc: u16,
    /// Program bank (the bank PC is in).
    pub pbr: u8,
    /// Data bank.
    pub dbr: u8,
    /// Processor status flags (see the FLAG_ constants).
    pub p: u8,
    /// Emulation mode: true = acting like a 6502.
    pub e: bool,
    /// Sleeping after WAI until an interrupt shows up.
    pub waiting: bool,
    /// Stopped forever by STP (only a reset wakes it).
    pub stopped: bool,
    /// An NMI happened and hasn't been handled yet.
    pub nmi_pending: bool,
    /// The IRQ wire is being held active by something.
    pub irq_line: bool,
    /// The I flag as the interrupt check sees it. Usually the same as I, but CLI, SEI, PLP,
    /// REP and SEP change I in their very last cycle, AFTER the CPU has already looked at
    /// the interrupt wires (that happens just before the last cycle, anomie's timing doc).
    /// So right after a CLI, one more instruction runs before a waiting IRQ is taken.
    pub irq_blocked: bool,
}

impl Default for Cpu {
    fn default() -> Self { Self::new() }
}

impl Cpu {
    pub fn new() -> Self {
        Cpu {
            a: 0, x: 0, y: 0,
            s: 0x01ff, d: 0,
            pc: 0, pbr: 0, dbr: 0,
            p: FLAG_M | FLAG_X | FLAG_I,
            e: true,
            waiting: false, stopped: false,
            nmi_pending: false, irq_line: false,
            irq_blocked: true,
        }
    }

    /// Power on / reset: go back to emulation mode and jump to the reset vector at $00:FFFC.
    pub fn reset<B: Bus>(&mut self, bus: &mut B) {
        self.e = true;
        self.p = (self.p | FLAG_M | FLAG_X | FLAG_I) & !FLAG_D;
        self.x &= 0xff;
        self.y &= 0xff;
        self.s = 0x0100 | (self.s & 0xff);
        self.d = 0;
        self.dbr = 0;
        self.pbr = 0;
        self.waiting = false;
        self.stopped = false;
        let lo = bus.read_vector(0xfffc) as u16;
        let hi = bus.read_vector(0xfffd) as u16;
        self.pc = hi << 8 | lo;
        self.irq_blocked = true;
    }

    // ---------- flag helpers ----------

    fn flag(&self, f: u8) -> bool { self.p & f != 0 }
    fn set_flag(&mut self, f: u8, on: bool) {
        if on { self.p |= f } else { self.p &= !f }
    }
    /// True when A and memory operations are 8-bit.
    pub fn m8(&self) -> bool { self.p & FLAG_M != 0 }
    /// True when X and Y are 8-bit.
    pub fn x8(&self) -> bool { self.p & FLAG_X != 0 }

    /// Change the whole P register, then apply the rules that always hold:
    /// emulation mode forces M and X to 1, and 8-bit index registers lose their high byte.
    pub fn set_p(&mut self, value: u8) {
        self.p = value;
        if self.e { self.p |= FLAG_M | FLAG_X; }
        if self.x8() {
            self.x &= 0xff;
            self.y &= 0xff;
        }
    }

    /// Set N and Z from a result that is 8 bits (wide=false) or 16 bits (wide=true).
    fn set_nz(&mut self, value: u16, wide: bool) {
        if wide {
            self.set_flag(FLAG_Z, value == 0);
            self.set_flag(FLAG_N, value & 0x8000 != 0);
        } else {
            self.set_flag(FLAG_Z, value & 0xff == 0);
            self.set_flag(FLAG_N, value & 0x80 != 0);
        }
    }

    /// Read A at the current width (just the low byte when M=1).
    fn acc(&self) -> u16 { if self.m8() { self.a & 0xff } else { self.a } }
    /// Write A at the current width (when M=1 the high byte is left alone).
    fn set_acc(&mut self, value: u16) {
        if self.m8() { self.a = (self.a & 0xff00) | (value & 0xff) } else { self.a = value }
    }
    /// Write X or Y at the current index width.
    fn index_value(&self, value: u16) -> u16 { if self.x8() { value & 0xff } else { value } }

    // ---------- the basic bus cycles ----------

    /// The full 24-bit address of the program counter.
    pub fn pc_addr(&self) -> u32 { (self.pbr as u32) << 16 | self.pc as u32 }

    /// Read the next byte of the instruction stream. PC wraps inside its bank.
    fn fetch<B: Bus>(&mut self, bus: &mut B) -> u8 {
        let v = bus.read(self.pc_addr());
        self.pc = self.pc.wrapping_add(1);
        v
    }
    fn fetch16<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let lo = self.fetch(bus) as u16;
        let hi = self.fetch(bus) as u16;
        hi << 8 | lo
    }

    /// Read 8 or 16 bits (low byte first).
    fn read_value<B: Bus>(&mut self, bus: &mut B, ea: Ea, wide: bool) -> u16 {
        let lo = bus.read(ea.addr) as u16;
        if !wide { return lo; }
        let hi = bus.read(ea.next()) as u16;
        hi << 8 | lo
    }
    /// Write 8 or 16 bits (low byte first).
    fn write_value<B: Bus>(&mut self, bus: &mut B, ea: Ea, value: u16, wide: bool) {
        bus.write(ea.addr, value as u8);
        if wide { bus.write(ea.next(), (value >> 8) as u8); }
    }

    // ---------- the stack ----------
    //
    // The stack grows downward: a push writes at S and then S goes down by one.
    // In emulation mode the old 6502 instructions keep S inside page $01 the whole time.
    // The newer 65816-only instructions ("_new" below) let S slip out of page $01 while
    // they run, and only snap it back to page $01 when they finish.

    fn push<B: Bus>(&mut self, bus: &mut B, value: u8) {
        bus.write(self.s as u32, value);
        self.s = if self.e { 0x0100 | (self.s.wrapping_sub(1) & 0xff) } else { self.s.wrapping_sub(1) };
    }
    fn pull<B: Bus>(&mut self, bus: &mut B) -> u8 {
        self.s = if self.e { 0x0100 | (self.s.wrapping_add(1) & 0xff) } else { self.s.wrapping_add(1) };
        bus.read(self.s as u32)
    }
    fn push_new<B: Bus>(&mut self, bus: &mut B, value: u8) {
        bus.write(self.s as u32, value);
        self.s = self.s.wrapping_sub(1);
    }
    fn pull_new<B: Bus>(&mut self, bus: &mut B) -> u8 {
        self.s = self.s.wrapping_add(1);
        bus.read(self.s as u32)
    }
    /// After a "_new" stack instruction: emulation mode puts S back in page $01.
    fn fix_stack(&mut self) {
        if self.e { self.s = 0x0100 | (self.s & 0xff); }
    }

    // ---------- addressing modes ----------
    //
    // Each one reads the operand bytes, spends any extra thinking cycles the real chip
    // spends, and returns where the data lives.

    /// Direct page costs one extra cycle when the low byte of D isn't zero.
    fn direct_penalty<B: Bus>(&mut self, bus: &mut B) {
        if self.d & 0xff != 0 { bus.idle(); }
    }

    /// Where direct-page offset `offset` lands. In emulation mode with the low byte of D
    /// equal to zero, it wraps inside the 256-byte page (6502 style). Otherwise it is
    /// simply D + offset, wrapping inside bank 0.
    fn direct_addr(&self, offset: u16) -> u32 {
        if self.e && self.d & 0xff == 0 {
            ((self.d & 0xff00) | (offset & 0xff)) as u32
        } else {
            self.d.wrapping_add(offset) as u32
        }
    }

    /// dp: D + operand
    fn mode_dp<B: Bus>(&mut self, bus: &mut B) -> Ea {
        let op = self.fetch(bus) as u16;
        self.direct_penalty(bus);
        Ea::bank0(self.direct_addr(op))
    }
    /// dp,X or dp,Y: D + operand + index
    fn mode_dp_indexed<B: Bus>(&mut self, bus: &mut B, index: u16) -> Ea {
        let op = self.fetch(bus) as u16;
        self.direct_penalty(bus);
        bus.idle();
        Ea::bank0(self.direct_addr(op.wrapping_add(index)))
    }
    /// Read a 16-bit pointer from the direct page (with the emulation-mode page wrap).
    fn direct_pointer<B: Bus>(&mut self, bus: &mut B, offset: u16) -> u16 {
        let lo = bus.read(self.direct_addr(offset)) as u16;
        let hi = bus.read(self.direct_addr(offset.wrapping_add(1))) as u16;
        hi << 8 | lo
    }
    /// (dp): the data is at DBR:pointer, where the pointer is stored on the direct page.
    fn mode_dp_indirect<B: Bus>(&mut self, bus: &mut B) -> Ea {
        let op = self.fetch(bus) as u16;
        self.direct_penalty(bus);
        let ptr = self.direct_pointer(bus, op);
        Ea::data((self.dbr as u32) << 16 | ptr as u32)
    }
    /// (dp,X): like (dp), but X is added before reading the pointer.
    fn mode_dp_x_indirect<B: Bus>(&mut self, bus: &mut B) -> Ea {
        let op = self.fetch(bus) as u16;
        self.direct_penalty(bus);
        bus.idle();
        let offset = op.wrapping_add(self.x);
        let ptr = if self.e && self.d & 0xff != 0 {
            // An odd one found on real hardware (gilyon's cputest): in emulation mode with
            // the low byte of D not zero, the pointer's low byte is at D + operand + X as
            // usual, but its high byte is at the NEXT byte wrapped inside that same page.
            // (D=$011A, X=$EE, operand $F7: low byte from $02FF, high byte from $0200.)
            let at = self.d.wrapping_add(offset);
            let lo = bus.read(at as u32) as u16;
            let hi = bus.read(((at & 0xff00) | (at.wrapping_add(1) & 0xff)) as u32) as u16;
            hi << 8 | lo
        } else {
            self.direct_pointer(bus, offset)
        };
        Ea::data((self.dbr as u32) << 16 | ptr as u32)
    }
    /// (dp),Y: read the pointer, then add Y. Reads spend an extra cycle if Y is 16-bit
    /// or adding Y crossed into a new page; writes always spend it.
    fn mode_dp_indirect_y<B: Bus>(&mut self, bus: &mut B, write: bool) -> Ea {
        let op = self.fetch(bus) as u16;
        self.direct_penalty(bus);
        let ptr = self.direct_pointer(bus, op);
        let base = (self.dbr as u32) << 16 | ptr as u32;
        let addr = base + self.y as u32;
        if write || !self.x8() || (base ^ addr) & 0xff00 != 0 { bus.idle(); }
        Ea::data(addr)
    }
    /// [dp] and [dp],Y: a 3-byte (24-bit) pointer on the direct page.
    /// These are 65816-only, so they never use the emulation-mode page wrap.
    fn mode_dp_indirect_long<B: Bus>(&mut self, bus: &mut B, index: u16) -> Ea {
        let op = self.fetch(bus) as u16;
        self.direct_penalty(bus);
        let at = self.d.wrapping_add(op);
        let lo = bus.read(at as u32) as u32;
        let mid = bus.read(at.wrapping_add(1) as u32) as u32;
        let bank = bus.read(at.wrapping_add(2) as u32) as u32;
        Ea::data((bank << 16 | mid << 8 | lo) + index as u32)
    }
    /// abs: DBR:operand
    fn mode_abs<B: Bus>(&mut self, bus: &mut B) -> Ea {
        let addr = self.fetch16(bus) as u32;
        Ea::data((self.dbr as u32) << 16 | addr)
    }
    /// abs,X or abs,Y: DBR:operand + index. Same extra-cycle rule as (dp),Y.
    fn mode_abs_indexed<B: Bus>(&mut self, bus: &mut B, index: u16, write: bool) -> Ea {
        let base = (self.dbr as u32) << 16 | self.fetch16(bus) as u32;
        let addr = base + index as u32;
        if write || !self.x8() || (base ^ addr) & 0xff00 != 0 { bus.idle(); }
        Ea::data(addr)
    }
    /// long and long,X: a full 24-bit address in the instruction.
    fn mode_long<B: Bus>(&mut self, bus: &mut B, index: u16) -> Ea {
        let addr = self.fetch16(bus) as u32;
        let bank = self.fetch(bus) as u32;
        Ea::data((bank << 16 | addr) + index as u32)
    }
    /// sr,S: S + operand, in bank 0.
    fn mode_stack_relative<B: Bus>(&mut self, bus: &mut B) -> Ea {
        let op = self.fetch(bus) as u16;
        bus.idle();
        Ea::bank0(self.s.wrapping_add(op) as u32)
    }
    /// (sr,S),Y: a pointer on the stack, plus Y.
    fn mode_stack_relative_indirect_y<B: Bus>(&mut self, bus: &mut B) -> Ea {
        let op = self.fetch(bus) as u16;
        bus.idle();
        let at = self.s.wrapping_add(op);
        let lo = bus.read(at as u32) as u32;
        let hi = bus.read(at.wrapping_add(1) as u32) as u32;
        bus.idle();
        Ea::data(((self.dbr as u32) << 16 | hi << 8 | lo) + self.y as u32)
    }

    /// The addressing mode used by the 8 big "group one" instructions
    /// (ORA AND EOR ADC STA LDA CMP SBC), picked by the low 5 bits of the opcode.
    /// Immediate (#) is handled by the caller.
    fn group_one_address<B: Bus>(&mut self, bus: &mut B, opcode: u8, write: bool) -> Ea {
        match opcode & 0x1f {
            0x01 => self.mode_dp_x_indirect(bus),
            0x03 => self.mode_stack_relative(bus),
            0x05 => self.mode_dp(bus),
            0x07 => self.mode_dp_indirect_long(bus, 0),
            0x0d => self.mode_abs(bus),
            0x0f => self.mode_long(bus, 0),
            0x11 => self.mode_dp_indirect_y(bus, write),
            0x12 => self.mode_dp_indirect(bus),
            0x13 => self.mode_stack_relative_indirect_y(bus),
            0x15 => self.mode_dp_indexed(bus, self.x),
            0x17 => { let y = self.y; self.mode_dp_indirect_long(bus, y) }
            0x19 => self.mode_abs_indexed(bus, self.y, write),
            0x1d => self.mode_abs_indexed(bus, self.x, write),
            0x1f => { let x = self.x; self.mode_long(bus, x) }
            _ => unreachable!("not a group one opcode: {opcode:02x}"),
        }
    }

    // ---------- interrupts ----------

    /// Where each interrupt's handler address is stored (in bank 0).
    fn vector(&self, kind: Interrupt) -> u32 {
        match (self.e, kind) {
            (false, Interrupt::Cop) => 0xffe4,
            (false, Interrupt::Brk) => 0xffe6,
            (false, Interrupt::Abort) => 0xffe8,
            (false, Interrupt::Nmi) => 0xffea,
            (false, Interrupt::Irq) => 0xffee,
            (true, Interrupt::Cop) => 0xfff4,
            (true, Interrupt::Abort) => 0xfff8,
            (true, Interrupt::Nmi) => 0xfffa,
            (true, Interrupt::Brk) | (true, Interrupt::Irq) => 0xfffe,
        }
    }

    /// Save where we were, then jump to the handler. Used by BRK, COP and the hardware interrupts.
    fn enter_interrupt<B: Bus>(&mut self, bus: &mut B, kind: Interrupt) {
        if !self.e { self.push(bus, self.pbr); }
        self.push(bus, (self.pc >> 8) as u8);
        self.push(bus, self.pc as u8);
        // In emulation mode, bit 4 of the pushed flags tells the handler whether this
        // was a BRK (1) or a real hardware interrupt (0).
        let hardware = matches!(kind, Interrupt::Nmi | Interrupt::Irq | Interrupt::Abort);
        let pushed = if self.e && hardware { self.p & !FLAG_X } else { self.p };
        self.push(bus, pushed);
        self.p = (self.p | FLAG_I) & !FLAG_D;
        self.pbr = 0;
        let v = self.vector(kind);
        let lo = bus.read_vector(v) as u16;
        let hi = bus.read_vector(v + 1) as u16;
        self.pc = hi << 8 | lo;
    }

    /// A hardware interrupt (NMI, IRQ or ABORT) arriving between instructions.
    /// The chip wastes two cycles (a thrown-away opcode read, then a think) before saving state.
    pub fn hardware_interrupt<B: Bus>(&mut self, bus: &mut B, kind: Interrupt) {
        self.waiting = false;
        bus.read(self.pc_addr());
        bus.idle();
        self.enter_interrupt(bus, kind);
    }

    /// Run one instruction (or handle a waiting interrupt, or sit still if sleeping).
    pub fn step<B: Bus>(&mut self, bus: &mut B) {
        if self.stopped {
            bus.idle();
            return;
        }
        if self.waiting {
            // WAI wakes up on any interrupt, even an IRQ that I=1 would block.
            // Waking up takes one more idle cycle before the interrupt starts (blargg's
            // timer_at_power_reset only lines up with this).
            if self.nmi_pending || self.irq_line { self.waiting = false; }
            bus.idle();
            return;
        }
        if self.nmi_pending {
            self.nmi_pending = false;
            self.hardware_interrupt(bus, Interrupt::Nmi);
            self.irq_blocked = self.flag(FLAG_I);
            return;
        }
        if self.irq_line && !self.irq_blocked {
            self.hardware_interrupt(bus, Interrupt::Irq);
            self.irq_blocked = self.flag(FLAG_I);
            return;
        }
        let old_i = self.flag(FLAG_I);
        let opcode = self.fetch(bus);
        self.execute(bus, opcode);
        // CLI / SEI / PLP / REP / SEP: the interrupt check already happened with the old I.
        self.irq_blocked = if matches!(opcode, 0x58 | 0x78 | 0x28 | 0xc2 | 0xe2) { old_i } else { self.flag(FLAG_I) };
    }

    // ---------- the math ----------

    fn adc(&mut self, value: u16) {
        let wide = !self.m8();
        let a = self.acc() as u32;
        let v = value as u32;
        let carry = self.flag(FLAG_C) as u32;
        let (result, overflow);
        if !self.flag(FLAG_D) {
            result = a + v + carry;
            let top = if wide { 0x8000 } else { 0x80 };
            overflow = !(a ^ v) & (a ^ result) & top != 0;
            self.set_flag(FLAG_C, result > if wide { 0xffff } else { 0xff });
        } else {
            // Decimal mode: each 4-bit digit is 0-9. Add one digit at a time and fix up
            // any digit that went past 9 by adding 6 (which pushes the carry to the next digit).
            let digits = if wide { 4 } else { 2 };
            let mut r: u32 = 0;
            let mut c = carry;
            let mut over = false;
            for i in 0..digits {
                let shift = i * 4;
                let mask = 0xf << shift;
                r = (a & mask) + (v & mask) + (c << shift) + (r & ((1 << shift) - 1));
                if i == digits - 1 {
                    // The overflow flag is worked out before the last digit gets fixed up.
                    let top = 0x8 << shift;
                    over = !(a ^ v) & (a ^ r) & top != 0;
                }
                if r > (0x9 << shift) | ((1 << shift) - 1) { r += 0x6 << shift; }
                c = (r > (0x10 << shift) - 1) as u32;
            }
            result = r;
            overflow = over;
            self.set_flag(FLAG_C, c != 0);
        }
        self.set_flag(FLAG_V, overflow);
        let result = result as u16;
        self.set_nz(result, wide);
        self.set_acc(result);
    }

    fn sbc(&mut self, value: u16) {
        let wide = !self.m8();
        if !self.flag(FLAG_D) {
            // Binary subtraction is just addition of the flipped value.
            let flipped = if wide { !value } else { !value & 0xff };
            self.adc(flipped);
            return;
        }
        // Decimal mode: add the flipped value digit by digit, and fix a digit up by
        // subtracting 6 whenever it did NOT carry (meaning that digit borrowed).
        let a = self.acc() as i32;
        let v = (if wide { !value } else { !value & 0xff }) as i32;
        let digits = if wide { 4 } else { 2 };
        let mut r: i32 = 0;
        let mut c = self.flag(FLAG_C) as i32;
        let mut overflow = false;
        for i in 0..digits {
            let shift = i * 4;
            let mask = 0xf << shift;
            r = (a & mask) + (v & mask) + (c << shift) + (r & ((1 << shift) - 1));
            if i == digits - 1 {
                let top = 0x8 << shift;
                overflow = !(a ^ v) & (a ^ r) & top != 0;
            }
            if r <= (0x10 << shift) - 1 { r -= 0x6 << shift; }
            c = (r > (0x10 << shift) - 1) as i32;
        }
        self.set_flag(FLAG_C, c != 0);
        self.set_flag(FLAG_V, overflow);
        let result = r as u16;
        self.set_nz(result, wide);
        self.set_acc(result);
    }

    /// CMP, CPX, CPY: subtract without saving the answer, just set N, Z and C.
    fn compare(&mut self, register: u16, value: u16, wide: bool) {
        let (r, v) = if wide { (register as u32, value as u32) } else { (register as u32 & 0xff, value as u32 & 0xff) };
        let diff = r.wrapping_sub(v) as u16;
        self.set_flag(FLAG_C, r >= v);
        self.set_nz(diff, wide);
    }

    /// The 8 "group one" operations, picked by the top 3 bits of the opcode.
    fn group_one_op(&mut self, which: u8, value: u16) {
        let wide = !self.m8();
        match which {
            0 => { let r = self.acc() | value; self.set_nz(r, wide); self.set_acc(r); } // ORA
            1 => { let r = self.acc() & value; self.set_nz(r, wide); self.set_acc(r); } // AND
            2 => { let r = self.acc() ^ value; self.set_nz(r, wide); self.set_acc(r); } // EOR
            3 => self.adc(value),
            5 => { self.set_nz(value, wide); self.set_acc(value); } // LDA
            6 => { let a = self.acc(); self.compare(a, value, wide); } // CMP
            7 => self.sbc(value),
            _ => unreachable!(),
        }
    }

    // Read-modify-write operations. They get the old value and return the new one.
    // The width (8 or 16 bits) comes from the M flag.

    fn top_bit(&self) -> u16 { if self.m8() { 0x80 } else { 0x8000 } }
    fn width_mask(&self) -> u16 { if self.m8() { 0xff } else { 0xffff } }

    fn op_asl(&mut self, v: u16) -> u16 {
        self.set_flag(FLAG_C, v & self.top_bit() != 0);
        let r = (v << 1) & self.width_mask();
        self.set_nz(r, !self.m8());
        r
    }
    fn op_lsr(&mut self, v: u16) -> u16 {
        self.set_flag(FLAG_C, v & 1 != 0);
        let r = v >> 1;
        self.set_nz(r, !self.m8());
        r
    }
    fn op_rol(&mut self, v: u16) -> u16 {
        let carry_in = self.flag(FLAG_C) as u16;
        self.set_flag(FLAG_C, v & self.top_bit() != 0);
        let r = ((v << 1) | carry_in) & self.width_mask();
        self.set_nz(r, !self.m8());
        r
    }
    fn op_ror(&mut self, v: u16) -> u16 {
        let carry_in = if self.flag(FLAG_C) { self.top_bit() } else { 0 };
        self.set_flag(FLAG_C, v & 1 != 0);
        let r = (v >> 1) | carry_in;
        self.set_nz(r, !self.m8());
        r
    }
    fn op_inc(&mut self, v: u16) -> u16 {
        let r = v.wrapping_add(1) & self.width_mask();
        self.set_nz(r, !self.m8());
        r
    }
    fn op_dec(&mut self, v: u16) -> u16 {
        let r = v.wrapping_sub(1) & self.width_mask();
        self.set_nz(r, !self.m8());
        r
    }
    /// TSB: Test and Set Bits. Z says if A and memory had no bits in common; then A's bits get turned on.
    fn op_tsb(&mut self, v: u16) -> u16 {
        let a = self.acc();
        self.set_flag(FLAG_Z, a & v == 0);
        v | a
    }
    /// TRB: Test and Reset Bits. Same test as TSB, but A's bits get turned off.
    fn op_trb(&mut self, v: u16) -> u16 {
        let a = self.acc();
        self.set_flag(FLAG_Z, a & v == 0);
        v & !a
    }

    /// Read, change, and write back a value in memory.
    fn read_modify_write<B: Bus>(&mut self, bus: &mut B, ea: Ea, op: fn(&mut Cpu, u16) -> u16) {
        let wide = !self.m8();
        let old = self.read_value(bus, ea, wide);
        let new = op(self, old);
        if self.e {
            // A 6502 quirk kept for emulation mode: during the "thinking" cycle it writes the
            // OLD value back to memory. (On the SNES this second write really happens!)
            bus.write(ea.addr, old as u8);
        } else {
            bus.idle();
        }
        // 16-bit results are written high byte first.
        if wide { bus.write(ea.next(), (new >> 8) as u8); }
        bus.write(ea.addr, new as u8);
    }

    /// The same operations on the A register itself (ASL A, INC A, and so on): 2 cycles.
    fn modify_accumulator<B: Bus>(&mut self, bus: &mut B, op: fn(&mut Cpu, u16) -> u16) {
        bus.idle();
        let v = self.acc();
        let r = op(self, v);
        self.set_acc(r);
    }

    /// BIT: N and V come from the top two bits of memory, Z from A AND memory.
    /// (The immediate version only changes Z.)
    fn bit(&mut self, value: u16, immediate: bool) {
        let wide = !self.m8();
        let a = self.acc();
        self.set_flag(FLAG_Z, a & value == 0);
        if !immediate {
            let (n, v) = if wide { (0x8000, 0x4000) } else { (0x80, 0x40) };
            self.set_flag(FLAG_N, value & n != 0);
            self.set_flag(FLAG_V, value & v != 0);
        }
    }

    /// Conditional branch: a signed 8-bit jump. Taking it costs a cycle, and in emulation
    /// mode landing in a different page costs one more.
    fn branch<B: Bus>(&mut self, bus: &mut B, condition: bool) {
        let offset = self.fetch(bus) as i8;
        if !condition { return; }
        let target = self.pc.wrapping_add(offset as i16 as u16);
        bus.idle();
        if self.e && (target & 0xff00) != (self.pc & 0xff00) { bus.idle(); }
        self.pc = target;
    }

    /// Load X or Y from an addressing mode (LDX/LDY).
    fn load_index(&mut self, value: u16) -> u16 {
        let wide = !self.x8();
        self.set_nz(value, wide);
        value
    }

    /// Immediate operand: 1 byte, or 2 if `wide`.
    fn immediate<B: Bus>(&mut self, bus: &mut B, wide: bool) -> u16 {
        if wide { self.fetch16(bus) } else { self.fetch(bus) as u16 }
    }

    /// Push a register that is 8 or 16 bits wide (high byte first).
    fn push_value<B: Bus>(&mut self, bus: &mut B, value: u16, wide: bool) {
        bus.idle();
        if wide { self.push(bus, (value >> 8) as u8); }
        self.push(bus, value as u8);
    }
    /// Pull a register that is 8 or 16 bits wide (low byte first), setting N and Z.
    fn pull_value<B: Bus>(&mut self, bus: &mut B, wide: bool) -> u16 {
        bus.idle();
        bus.idle();
        let lo = self.pull(bus) as u16;
        let v = if wide { (self.pull(bus) as u16) << 8 | lo } else { lo };
        self.set_nz(v, wide);
        v
    }

    /// MVN / MVP: copy one byte of a block move. The instruction repeats itself
    /// (by moving PC back) until A counts down past zero.
    fn block_move<B: Bus>(&mut self, bus: &mut B, step: u16) {
        let dest_bank = self.fetch(bus);
        let src_bank = self.fetch(bus);
        self.dbr = dest_bank;
        let v = bus.read((src_bank as u32) << 16 | self.x as u32);
        bus.write((dest_bank as u32) << 16 | self.y as u32, v);
        bus.idle();
        bus.idle();
        self.x = self.index_value(self.x.wrapping_add(step));
        self.y = self.index_value(self.y.wrapping_add(step));
        self.a = self.a.wrapping_sub(1);
        if self.a != 0xffff {
            self.pc = self.pc.wrapping_sub(3);
        }
    }

    /// Run one instruction whose opcode byte has already been fetched.
    pub fn execute<B: Bus>(&mut self, bus: &mut B, opcode: u8) {
        let m16 = !self.m8();
        let x16 = !self.x8();
        match opcode {
            // ===== BRK and COP: software interrupts (2 bytes: opcode + a "signature" byte) =====
            0x00 => { self.fetch(bus); self.enter_interrupt(bus, Interrupt::Brk); }
            0x02 => { self.fetch(bus); self.enter_interrupt(bus, Interrupt::Cop); }

            // ===== BIT, and the immediate exception in group one =====
            0x89 => { let v = self.immediate(bus, m16); self.bit(v, true); }
            0x24 => { let ea = self.mode_dp(bus); let v = self.read_value(bus, ea, m16); self.bit(v, false); }
            0x2c => { let ea = self.mode_abs(bus); let v = self.read_value(bus, ea, m16); self.bit(v, false); }
            0x34 => { let ea = self.mode_dp_indexed(bus, self.x); let v = self.read_value(bus, ea, m16); self.bit(v, false); }
            0x3c => { let ea = self.mode_abs_indexed(bus, self.x, false); let v = self.read_value(bus, ea, m16); self.bit(v, false); }

            // ===== group one: ORA AND EOR ADC STA LDA CMP SBC =====
            // Opcodes ending in 1, 3, 5, 7, 9, D, F (and $x2 in odd rows) follow a pattern:
            // the top 3 bits pick the operation and the low 5 bits pick the addressing mode.
            0x09 | 0x29 | 0x49 | 0x69 | 0xa9 | 0xc9 | 0xe9 => {
                let v = self.immediate(bus, m16);
                self.group_one_op(opcode >> 5, v);
            }
            op if op & 0x03 == 0x01 || (op & 0x1f == 0x03) || (op & 0x1f == 0x07)
                || (op & 0x1f == 0x0f) || (op & 0x1f == 0x12) || (op & 0x1f == 0x13)
                || (op & 0x1f == 0x17) || (op & 0x1f == 0x1f) => {
                let which = op >> 5;
                if which == 4 {
                    // STA
                    let ea = self.group_one_address(bus, op, true);
                    let a = self.a;
                    self.write_value(bus, ea, a, m16);
                } else {
                    let ea = self.group_one_address(bus, op, false);
                    let v = self.read_value(bus, ea, m16);
                    self.group_one_op(which, v);
                }
            }

            // ===== shifts, rotates, INC, DEC, TSB, TRB on memory =====
            0x06 => { let ea = self.mode_dp(bus); self.read_modify_write(bus, ea, Cpu::op_asl); }
            0x0e => { let ea = self.mode_abs(bus); self.read_modify_write(bus, ea, Cpu::op_asl); }
            0x16 => { let ea = self.mode_dp_indexed(bus, self.x); self.read_modify_write(bus, ea, Cpu::op_asl); }
            0x1e => { let ea = self.mode_abs_indexed(bus, self.x, true); self.read_modify_write(bus, ea, Cpu::op_asl); }
            0x26 => { let ea = self.mode_dp(bus); self.read_modify_write(bus, ea, Cpu::op_rol); }
            0x2e => { let ea = self.mode_abs(bus); self.read_modify_write(bus, ea, Cpu::op_rol); }
            0x36 => { let ea = self.mode_dp_indexed(bus, self.x); self.read_modify_write(bus, ea, Cpu::op_rol); }
            0x3e => { let ea = self.mode_abs_indexed(bus, self.x, true); self.read_modify_write(bus, ea, Cpu::op_rol); }
            0x46 => { let ea = self.mode_dp(bus); self.read_modify_write(bus, ea, Cpu::op_lsr); }
            0x4e => { let ea = self.mode_abs(bus); self.read_modify_write(bus, ea, Cpu::op_lsr); }
            0x56 => { let ea = self.mode_dp_indexed(bus, self.x); self.read_modify_write(bus, ea, Cpu::op_lsr); }
            0x5e => { let ea = self.mode_abs_indexed(bus, self.x, true); self.read_modify_write(bus, ea, Cpu::op_lsr); }
            0x66 => { let ea = self.mode_dp(bus); self.read_modify_write(bus, ea, Cpu::op_ror); }
            0x6e => { let ea = self.mode_abs(bus); self.read_modify_write(bus, ea, Cpu::op_ror); }
            0x76 => { let ea = self.mode_dp_indexed(bus, self.x); self.read_modify_write(bus, ea, Cpu::op_ror); }
            0x7e => { let ea = self.mode_abs_indexed(bus, self.x, true); self.read_modify_write(bus, ea, Cpu::op_ror); }
            0xc6 => { let ea = self.mode_dp(bus); self.read_modify_write(bus, ea, Cpu::op_dec); }
            0xce => { let ea = self.mode_abs(bus); self.read_modify_write(bus, ea, Cpu::op_dec); }
            0xd6 => { let ea = self.mode_dp_indexed(bus, self.x); self.read_modify_write(bus, ea, Cpu::op_dec); }
            0xde => { let ea = self.mode_abs_indexed(bus, self.x, true); self.read_modify_write(bus, ea, Cpu::op_dec); }
            0xe6 => { let ea = self.mode_dp(bus); self.read_modify_write(bus, ea, Cpu::op_inc); }
            0xee => { let ea = self.mode_abs(bus); self.read_modify_write(bus, ea, Cpu::op_inc); }
            0xf6 => { let ea = self.mode_dp_indexed(bus, self.x); self.read_modify_write(bus, ea, Cpu::op_inc); }
            0xfe => { let ea = self.mode_abs_indexed(bus, self.x, true); self.read_modify_write(bus, ea, Cpu::op_inc); }
            0x04 => { let ea = self.mode_dp(bus); self.read_modify_write(bus, ea, Cpu::op_tsb); }
            0x0c => { let ea = self.mode_abs(bus); self.read_modify_write(bus, ea, Cpu::op_tsb); }
            0x14 => { let ea = self.mode_dp(bus); self.read_modify_write(bus, ea, Cpu::op_trb); }
            0x1c => { let ea = self.mode_abs(bus); self.read_modify_write(bus, ea, Cpu::op_trb); }

            // ...and on the accumulator
            0x0a => self.modify_accumulator(bus, Cpu::op_asl),
            0x2a => self.modify_accumulator(bus, Cpu::op_rol),
            0x4a => self.modify_accumulator(bus, Cpu::op_lsr),
            0x6a => self.modify_accumulator(bus, Cpu::op_ror),
            0x1a => self.modify_accumulator(bus, Cpu::op_inc),
            0x3a => self.modify_accumulator(bus, Cpu::op_dec),

            // ===== loads, stores and compares for X and Y =====
            0xa2 => { let v = self.immediate(bus, x16); self.x = self.load_index(v); }
            0xa6 => { let ea = self.mode_dp(bus); let v = self.read_value(bus, ea, x16); self.x = self.load_index(v); }
            0xae => { let ea = self.mode_abs(bus); let v = self.read_value(bus, ea, x16); self.x = self.load_index(v); }
            0xb6 => { let ea = self.mode_dp_indexed(bus, self.y); let v = self.read_value(bus, ea, x16); self.x = self.load_index(v); }
            0xbe => { let ea = self.mode_abs_indexed(bus, self.y, false); let v = self.read_value(bus, ea, x16); self.x = self.load_index(v); }
            0xa0 => { let v = self.immediate(bus, x16); self.y = self.load_index(v); }
            0xa4 => { let ea = self.mode_dp(bus); let v = self.read_value(bus, ea, x16); self.y = self.load_index(v); }
            0xac => { let ea = self.mode_abs(bus); let v = self.read_value(bus, ea, x16); self.y = self.load_index(v); }
            0xb4 => { let ea = self.mode_dp_indexed(bus, self.x); let v = self.read_value(bus, ea, x16); self.y = self.load_index(v); }
            0xbc => { let ea = self.mode_abs_indexed(bus, self.x, false); let v = self.read_value(bus, ea, x16); self.y = self.load_index(v); }
            0xe0 => { let v = self.immediate(bus, x16); self.compare(self.x, v, x16); }
            0xe4 => { let ea = self.mode_dp(bus); let v = self.read_value(bus, ea, x16); self.compare(self.x, v, x16); }
            0xec => { let ea = self.mode_abs(bus); let v = self.read_value(bus, ea, x16); self.compare(self.x, v, x16); }
            0xc0 => { let v = self.immediate(bus, x16); self.compare(self.y, v, x16); }
            0xc4 => { let ea = self.mode_dp(bus); let v = self.read_value(bus, ea, x16); self.compare(self.y, v, x16); }
            0xcc => { let ea = self.mode_abs(bus); let v = self.read_value(bus, ea, x16); self.compare(self.y, v, x16); }
            0x86 => { let ea = self.mode_dp(bus); self.write_value(bus, ea, self.x, x16); }
            0x8e => { let ea = self.mode_abs(bus); self.write_value(bus, ea, self.x, x16); }
            0x96 => { let ea = self.mode_dp_indexed(bus, self.y); self.write_value(bus, ea, self.x, x16); }
            0x84 => { let ea = self.mode_dp(bus); self.write_value(bus, ea, self.y, x16); }
            0x8c => { let ea = self.mode_abs(bus); self.write_value(bus, ea, self.y, x16); }
            0x94 => { let ea = self.mode_dp_indexed(bus, self.x); self.write_value(bus, ea, self.y, x16); }

            // ===== STZ: store zero =====
            0x64 => { let ea = self.mode_dp(bus); self.write_value(bus, ea, 0, m16); }
            0x74 => { let ea = self.mode_dp_indexed(bus, self.x); self.write_value(bus, ea, 0, m16); }
            0x9c => { let ea = self.mode_abs(bus); self.write_value(bus, ea, 0, m16); }
            0x9e => { let ea = self.mode_abs_indexed(bus, self.x, true); self.write_value(bus, ea, 0, m16); }

            // ===== branches =====
            0x10 => self.branch(bus, !self.flag(FLAG_N)), // BPL
            0x30 => self.branch(bus, self.flag(FLAG_N)),  // BMI
            0x50 => self.branch(bus, !self.flag(FLAG_V)), // BVC
            0x70 => self.branch(bus, self.flag(FLAG_V)),  // BVS
            0x90 => self.branch(bus, !self.flag(FLAG_C)), // BCC
            0xb0 => self.branch(bus, self.flag(FLAG_C)),  // BCS
            0xd0 => self.branch(bus, !self.flag(FLAG_Z)), // BNE
            0xf0 => self.branch(bus, self.flag(FLAG_Z)),  // BEQ
            0x80 => self.branch(bus, true),               // BRA
            0x82 => {
                // BRL: branch long, a 16-bit signed jump
                let offset = self.fetch16(bus);
                bus.idle();
                self.pc = self.pc.wrapping_add(offset);
            }

            // ===== jumps and calls =====
            0x4c => { self.pc = self.fetch16(bus); } // JMP abs
            0x5c => {
                // JML long
                let addr = self.fetch16(bus);
                self.pbr = self.fetch(bus);
                self.pc = addr;
            }
            0x6c => {
                // JMP (abs): the pointer is in bank 0
                let ptr = self.fetch16(bus);
                let lo = bus.read(ptr as u32) as u16;
                let hi = bus.read(ptr.wrapping_add(1) as u32) as u16;
                self.pc = hi << 8 | lo;
            }
            0x7c => {
                // JMP (abs,X): the pointer is in the program bank
                let base = self.fetch16(bus);
                bus.idle();
                let ptr = base.wrapping_add(self.x);
                let bank = (self.pbr as u32) << 16;
                let lo = bus.read(bank | ptr as u32) as u16;
                let hi = bus.read(bank | ptr.wrapping_add(1) as u32) as u16;
                self.pc = hi << 8 | lo;
            }
            0xdc => {
                // JML [abs]: a 24-bit pointer in bank 0
                let ptr = self.fetch16(bus);
                let lo = bus.read(ptr as u32) as u16;
                let hi = bus.read(ptr.wrapping_add(1) as u32) as u16;
                let bank = bus.read(ptr.wrapping_add(2) as u32);
                self.pc = hi << 8 | lo;
                self.pbr = bank;
            }
            0x20 => {
                // JSR abs: push the address of the last byte of this instruction, then jump
                let addr = self.fetch16(bus);
                bus.idle();
                let ret = self.pc.wrapping_sub(1);
                self.push(bus, (ret >> 8) as u8);
                self.push(bus, ret as u8);
                self.pc = addr;
            }
            0x22 => {
                // JSL long: also pushes the program bank
                let addr = self.fetch16(bus);
                self.push_new(bus, self.pbr);
                bus.idle();
                let bank = self.fetch(bus);
                let ret = self.pc.wrapping_sub(1);
                self.push_new(bus, (ret >> 8) as u8);
                self.push_new(bus, ret as u8);
                self.fix_stack();
                self.pc = addr;
                self.pbr = bank;
            }
            0xfc => {
                // JSR (abs,X): pushes the return address between reading the two operand bytes
                let lo = self.fetch(bus) as u16;
                let ret = self.pc;
                self.push_new(bus, (ret >> 8) as u8);
                self.push_new(bus, ret as u8);
                let hi = self.fetch(bus) as u16;
                bus.idle();
                let ptr = (hi << 8 | lo).wrapping_add(self.x);
                let bank = (self.pbr as u32) << 16;
                let plo = bus.read(bank | ptr as u32) as u16;
                let phi = bus.read(bank | ptr.wrapping_add(1) as u32) as u16;
                self.fix_stack();
                self.pc = phi << 8 | plo;
            }
            0x60 => {
                // RTS
                bus.idle();
                bus.idle();
                let lo = self.pull(bus) as u16;
                let hi = self.pull(bus) as u16;
                bus.idle();
                self.pc = (hi << 8 | lo).wrapping_add(1);
            }
            0x6b => {
                // RTL
                bus.idle();
                bus.idle();
                let lo = self.pull_new(bus) as u16;
                let hi = self.pull_new(bus) as u16;
                let bank = self.pull_new(bus);
                self.fix_stack();
                self.pc = (hi << 8 | lo).wrapping_add(1);
                self.pbr = bank;
            }
            0x40 => {
                // RTI: return from interrupt
                bus.idle();
                bus.idle();
                let p = self.pull(bus);
                self.set_p(p);
                let lo = self.pull(bus) as u16;
                let hi = self.pull(bus) as u16;
                self.pc = hi << 8 | lo;
                if !self.e { self.pbr = self.pull(bus); }
            }

            // ===== stack pushes and pulls =====
            0x48 => { let a = self.a; self.push_value(bus, a, m16); }      // PHA
            0xda => { let x = self.x; self.push_value(bus, x, x16); }      // PHX
            0x5a => { let y = self.y; self.push_value(bus, y, x16); }      // PHY
            0x08 => { bus.idle(); self.push(bus, self.p); }                // PHP
            0x8b => { bus.idle(); self.push(bus, self.dbr); }              // PHB
            0x4b => { bus.idle(); self.push(bus, self.pbr); }              // PHK
            0x0b => {
                // PHD
                bus.idle();
                self.push_new(bus, (self.d >> 8) as u8);
                self.push_new(bus, self.d as u8);
                self.fix_stack();
            }
            0x68 => { let v = self.pull_value(bus, m16); self.set_acc(v); } // PLA
            0xfa => { self.x = self.pull_value(bus, x16); }                 // PLX
            0x7a => { self.y = self.pull_value(bus, x16); }                 // PLY
            0x28 => { bus.idle(); bus.idle(); let p = self.pull(bus); self.set_p(p); } // PLP
            0xab => {
                // PLB
                bus.idle();
                bus.idle();
                self.dbr = self.pull_new(bus);
                self.fix_stack();
                self.set_nz(self.dbr as u16, false);
            }
            0x2b => {
                // PLD
                bus.idle();
                bus.idle();
                let lo = self.pull_new(bus) as u16;
                let hi = self.pull_new(bus) as u16;
                self.fix_stack();
                self.d = hi << 8 | lo;
                self.set_nz(self.d, true);
            }
            0xf4 => {
                // PEA: push a 16-bit number from the instruction
                let v = self.fetch16(bus);
                self.push_new(bus, (v >> 8) as u8);
                self.push_new(bus, v as u8);
                self.fix_stack();
            }
            0xd4 => {
                // PEI: push a 16-bit number read from the direct page.
                // It's a 65816-only instruction, so no emulation-mode page wrap.
                let op = self.fetch(bus) as u16;
                self.direct_penalty(bus);
                let at = self.d.wrapping_add(op);
                let lo = bus.read(at as u32) as u16;
                let hi = bus.read(at.wrapping_add(1) as u32) as u16;
                let v = hi << 8 | lo;
                self.push_new(bus, (v >> 8) as u8);
                self.push_new(bus, v as u8);
                self.fix_stack();
            }
            0x62 => {
                // PER: push PC + a 16-bit offset (handy for code that can run from anywhere)
                let offset = self.fetch16(bus);
                bus.idle();
                let v = self.pc.wrapping_add(offset);
                self.push_new(bus, (v >> 8) as u8);
                self.push_new(bus, v as u8);
                self.fix_stack();
            }

            // ===== register transfers (2 cycles each) =====
            0xaa => { bus.idle(); self.x = self.index_value(self.a); self.set_nz(self.x, x16); } // TAX
            0xa8 => { bus.idle(); self.y = self.index_value(self.a); self.set_nz(self.y, x16); } // TAY
            0x8a => { bus.idle(); self.set_acc(self.x); self.set_nz(self.x, m16); }              // TXA
            0x98 => { bus.idle(); self.set_acc(self.y); self.set_nz(self.y, m16); }              // TYA
            0x9b => { bus.idle(); self.y = self.x; self.set_nz(self.y, x16); }                   // TXY
            0xbb => { bus.idle(); self.x = self.y; self.set_nz(self.x, x16); }                   // TYX
            0xba => { bus.idle(); self.x = self.index_value(self.s); self.set_nz(self.x, x16); } // TSX
            0x9a => {
                // TXS (no flags change)
                bus.idle();
                self.s = if self.e { 0x0100 | (self.x & 0xff) } else { self.x };
            }
            0x1b => {
                // TCS: copy all 16 bits of A to S (no flags change)
                bus.idle();
                self.s = if self.e { 0x0100 | (self.a & 0xff) } else { self.a };
            }
            0x3b => { bus.idle(); self.a = self.s; self.set_nz(self.a, true); } // TSC
            0x5b => { bus.idle(); self.d = self.a; self.set_nz(self.d, true); } // TCD
            0x7b => { bus.idle(); self.a = self.d; self.set_nz(self.a, true); } // TDC
            0xeb => {
                // XBA: swap the two halves of A. Flags come from the new low byte.
                bus.idle();
                bus.idle();
                self.a = self.a.rotate_left(8);
                self.set_nz(self.a, false);
            }

            // ===== counting X and Y =====
            0xe8 => { bus.idle(); self.x = self.index_value(self.x.wrapping_add(1)); self.set_nz(self.x, x16); } // INX
            0xc8 => { bus.idle(); self.y = self.index_value(self.y.wrapping_add(1)); self.set_nz(self.y, x16); } // INY
            0xca => { bus.idle(); self.x = self.index_value(self.x.wrapping_sub(1)); self.set_nz(self.x, x16); } // DEX
            0x88 => { bus.idle(); self.y = self.index_value(self.y.wrapping_sub(1)); self.set_nz(self.y, x16); } // DEY

            // ===== flag instructions =====
            0x18 => { bus.idle(); self.set_flag(FLAG_C, false); } // CLC
            0x38 => { bus.idle(); self.set_flag(FLAG_C, true); }  // SEC
            0x58 => { bus.idle(); self.set_flag(FLAG_I, false); } // CLI
            0x78 => { bus.idle(); self.set_flag(FLAG_I, true); }  // SEI
            0xb8 => { bus.idle(); self.set_flag(FLAG_V, false); } // CLV
            0xd8 => { bus.idle(); self.set_flag(FLAG_D, false); } // CLD
            0xf8 => { bus.idle(); self.set_flag(FLAG_D, true); }  // SED
            0xc2 => {
                // REP: turn flags off
                let mask = self.fetch(bus);
                bus.idle();
                self.set_p(self.p & !mask);
            }
            0xe2 => {
                // SEP: turn flags on
                let mask = self.fetch(bus);
                bus.idle();
                self.set_p(self.p | mask);
            }
            0xfb => {
                // XCE: swap the carry flag with the emulation flag
                bus.idle();
                let carry = self.flag(FLAG_C);
                self.set_flag(FLAG_C, self.e);
                self.e = carry;
                if self.e {
                    self.s = 0x0100 | (self.s & 0xff);
                }
                // M and X are 1 in emulation mode, and switching modes always sets them.
                self.set_p(self.p | if self.e { FLAG_M | FLAG_X } else { 0 });
            }

            // ===== everything else =====
            0xea => bus.idle(),         // NOP
            0x42 => {
                // WDM: a reserved 2-byte "do nothing". The chip reads its second byte
                // like any other operand and ignores it (byuu's test_hdmatiming test 2
                // uses 3 WDMs to shift the CPU by 3 reads, not 3 idle cycles).
                self.fetch(bus);
            }
            0xcb => {
                // WAI: sleep until an interrupt
                bus.idle();
                bus.idle();
                self.waiting = true;
            }
            0xdb => {
                // STP: stop the clock until reset
                bus.idle();
                bus.idle();
                self.stopped = true;
            }
            0x54 => self.block_move(bus, 1),      // MVN: copy upward (X and Y count up)
            0x44 => self.block_move(bus, 0xffff), // MVP: copy downward (X and Y count down)

            _ => unreachable!("opcode {opcode:02x} isn't handled"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 16 MB of plain RAM that counts cycles.
    struct Ram { mem: Vec<u8>, cycles: usize }
    impl Bus for Ram {
        fn read(&mut self, addr: u32) -> u8 { self.cycles += 1; self.mem[addr as usize] }
        fn write(&mut self, addr: u32, value: u8) { self.cycles += 1; self.mem[addr as usize] = value; }
        fn idle(&mut self) { self.cycles += 1; }
    }

    fn ram_with_vectors() -> Ram {
        let mut mem = vec![0xea; 0x100_0000]; // NOPs everywhere
        for (at, v) in [(0xfffc, 0x8000u16), (0xffea, 0x9000), (0xffee, 0x9100), (0xfffa, 0xa000), (0xfffe, 0xa100)] {
            mem[at] = v as u8;
            mem[at + 1] = (v >> 8) as u8;
        }
        Ram { mem, cycles: 0 }
    }

    #[test]
    fn reset_starts_in_emulation_mode() {
        let mut ram = ram_with_vectors();
        let mut cpu = Cpu::new();
        cpu.e = false;
        cpu.p = 0;
        cpu.reset(&mut ram);
        assert!(cpu.e);
        assert_eq!(cpu.pc, 0x8000);
        assert_eq!(cpu.p & (FLAG_M | FLAG_X | FLAG_I | FLAG_D), FLAG_M | FLAG_X | FLAG_I);
        assert_eq!(cpu.s >> 8, 0x01);
    }

    #[test]
    fn native_nmi_pushes_bank_pc_and_flags() {
        let mut ram = ram_with_vectors();
        let mut cpu = Cpu::new();
        cpu.e = false;
        cpu.set_p(FLAG_C);
        cpu.pbr = 0x12;
        cpu.pc = 0x3456;
        cpu.s = 0x1fff;
        cpu.nmi_pending = true;
        cpu.step(&mut ram);
        assert_eq!((cpu.pbr, cpu.pc), (0x00, 0x9000));
        assert_eq!(&ram.mem[0x1ffc..=0x1fff], &[FLAG_C, 0x56, 0x34, 0x12]);
        assert_eq!(cpu.s, 0x1ffb);
        assert!(cpu.flag(FLAG_I));
        assert!(!cpu.nmi_pending);
        assert_eq!(ram.cycles, 8, "2 thrown-away cycles, 4 pushes, 2 vector reads");
    }

    #[test]
    fn emulation_irq_pushes_b_flag_clear() {
        let mut ram = ram_with_vectors();
        let mut cpu = Cpu::new();
        cpu.set_p(FLAG_M | FLAG_X); // I = 0 so IRQs are allowed
        cpu.irq_blocked = false;
        cpu.pc = 0x8000;
        cpu.irq_line = true;
        cpu.step(&mut ram);
        assert_eq!(cpu.pc, 0xa100);
        assert_eq!(ram.mem[0x01fd] & FLAG_X, 0, "B flag clear for a hardware IRQ");
        assert_eq!(ram.cycles, 7);
        // The I flag is now set, so the IRQ (still held) doesn't fire again.
        cpu.step(&mut ram);
        assert_eq!(cpu.pc, 0xa101);
    }

    #[test]
    fn wai_sleeps_until_an_interrupt() {
        let mut ram = ram_with_vectors();
        ram.mem[0x8000] = 0xcb; // WAI
        let mut cpu = Cpu::new();
        cpu.pc = 0x8000;
        cpu.step(&mut ram);
        assert!(cpu.waiting);
        for _ in 0..10 { cpu.step(&mut ram); }
        assert_eq!(cpu.pc, 0x8001, "still asleep");
        // An IRQ while I=1 wakes it up without being taken. Waking up costs one cycle...
        cpu.irq_line = true;
        cpu.step(&mut ram);
        assert!(!cpu.waiting);
        assert_eq!(cpu.pc, 0x8001, "the wake-up cycle");
        // ...then it carries on with the next instruction.
        cpu.step(&mut ram);
        assert_eq!(cpu.pc, 0x8002, "carried on with the next instruction");
    }

    #[test]
    fn stp_stops_for_good() {
        let mut ram = ram_with_vectors();
        ram.mem[0x8000] = 0xdb; // STP
        let mut cpu = Cpu::new();
        cpu.pc = 0x8000;
        cpu.step(&mut ram);
        cpu.nmi_pending = true;
        for _ in 0..5 { cpu.step(&mut ram); }
        assert!(cpu.stopped);
        assert_eq!(cpu.pc, 0x8001);
    }
}

// Save states (src/state.rs): the registers and the interrupt wires.
// (The SA-1's CPU uses this too.)
impl crate::state::Save for Cpu {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, a, x, y, s, d, pc, pbr, dbr, p, e, waiting, stopped, nmi_pending, irq_line, irq_blocked);
    }
}
