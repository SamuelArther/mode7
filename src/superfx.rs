//! The Super FX chip (Nintendo calls it the GSU: "Graphics Support Unit").
//!
//! It's a little computer inside the cartridge, much faster at math than the SNES CPU. Games
//! like Star Fox, Stunt Race FX, Doom and Yoshi's Island use it to draw their 3D shapes and
//! stretchy sprites into the cartridge's RAM, and then the SNES copies the finished picture into
//! video memory.
//!
//! How it works, in short:
//! - 16 registers, R0 to R15. R15 is the program counter (where the next instruction is).
//! - Most instructions are one byte. Little "prefix" bytes in front change what they do:
//!   ALT1/ALT2/ALT3 pick a different version of the next instruction, and TO/WITH/FROM pick
//!   which registers it uses (otherwise R0 is used).
//! - It's "pipelined": while one instruction runs, the next byte is already being read. So
//!   after a jump, the byte right after the jump still runs before the jump lands
//!   (the "delay slot").
//! - It has a 512-byte code cache (instructions in it run fast), a 1-byte ROM read-ahead
//!   buffer (for GETB and friends), a 1-word RAM write buffer, and two 8-pixel "pixel
//!   caches" that collect PLOTted pixels before writing them into RAM as SNES tiles.
//! - It runs at 21.4 MHz (one cycle = one SNES master clock) or 10.7 MHz (two master clocks).
//! - While it runs, it owns the ROM and/or RAM (the RON and RAN bits in SCMR), and the SNES
//!   can't use them.
//!
//! Written from the nocash "fullsnes" document and the SNESdev wiki.

/// The cartridge pieces the Super FX can reach: the game ROM and the Game Pak RAM.
pub struct Mem<'a> {
    pub rom: &'a [u8],
    pub ram: &'a mut [u8],
}

/// One of the two 8-pixel caches that PLOT fills up.
#[derive(Clone, Copy, Default)]
struct PixelCache {
    /// Which 8-pixel row this is: X (a multiple of 8) and Y.
    x: u8,
    y: u8,
    /// Bit 7 = pixel 0 ... bit 0 = pixel 7. A set bit means that pixel was plotted.
    flags: u8,
    /// The color of each of the 8 pixels.
    color: [u8; 8],
}

pub struct SuperFx {
    /// R0-R15. R15 is the program counter.
    pub r: [u16; 16],

    // ----- SFR, the status/flag register -----
    pub z: bool,
    pub cy: bool,
    pub s: bool,
    pub ov: bool,
    /// The chip is running.
    pub go: bool,
    pub alt1: bool,
    pub alt2: bool,
    /// Set by WITH: makes the next TO/FROM byte act as MOVE/MOVES.
    pub b: bool,
    /// The chip stopped (STOP instruction). Cleared when the SNES reads $3031.
    pub irq: bool,
    /// Which registers the next instruction reads from (Sreg) and writes to (Dreg).
    pub sreg: usize,
    pub dreg: usize,

    // ----- other registers -----
    /// Program bank: where instructions come from.
    pub pbr: u8,
    /// ROM bank for GETB/GETC (ROMB instruction).
    pub rombr: u8,
    /// RAM bank (0 or 1) for loads and stores (RAMB instruction).
    pub rambr: u8,
    /// Cache base: the code cache holds the 512 bytes starting here.
    pub cbr: u16,
    /// Screen base for PLOT, in 1 KB steps.
    pub scbr: u8,
    /// Screen mode: colors, height, and who owns the ROM (RON) and RAM (RAN).
    pub scmr: u8,
    /// The color PLOT draws with.
    pub colr: u8,
    /// Plot options (CMODE): transparency, dither, high nibble, freeze high, OBJ mode.
    pub por: u8,
    /// Backup RAM enable (no real cartridge has the backup RAM it's for).
    pub bramr: u8,
    /// Config: bit 5 = fast multiplier, bit 7 = don't send an IRQ to the SNES on STOP.
    pub cfgr: u8,
    /// Clock select: bit 0 = 21.4 MHz, otherwise 10.7 MHz.
    pub clsr: u8,
    /// Version code: 1 = the first "Mario Chip" (Star Fox), 4 = GSU-2.
    pub vcr: u8,

    /// The SNES writes registers one byte at a time; the low byte waits here.
    latch: u8,
    /// The next instruction byte, already read (the pipeline).
    pipe: u8,
    /// The pipeline is empty (the SNES just set R15) and must be filled before running.
    refill: bool,
    /// An instruction wrote R15 (a jump): where to go after the delay slot byte.
    jump_to: Option<u16>,
    /// LJMP also changes the program bank, after the delay slot byte has been read.
    ljmp_bank: Option<u8>,
    /// R14 changed during this instruction, so the ROM buffer has to read again.
    r14_changed: bool,

    /// The 512-byte code cache. Address A lives at cache[A & $1FF].
    pub cache: [u8; 512],
    /// Bit n = cache line n (16 bytes each) is filled.
    cache_lines: u32,

    /// The ROM read-ahead buffer: the byte at [ROMBR:R14].
    rom_buffer: u8,
    /// When the ROM buffer's read finishes (master clock).
    rom_ready: u64,
    /// When the ROM bus is free again.
    rom_free: u64,
    /// When the RAM bus is free again (a buffered write or pixel flush is still going).
    ram_free: u64,
    /// The last RAM address a load used (for SBK).
    ram_addr: u16,

    /// PLOT writes here first...
    primary: PixelCache,
    /// ...and full rows move here on their way to RAM.
    secondary: PixelCache,

    /// The chip's own time, in SNES master clocks.
    pub clock: u64,
}

impl SuperFx {
    pub fn new(vcr: u8) -> SuperFx {
        SuperFx {
            r: [0; 16],
            z: false, cy: false, s: false, ov: false,
            go: false, alt1: false, alt2: false, b: false, irq: false,
            sreg: 0, dreg: 0,
            pbr: 0, rombr: 0, rambr: 0, cbr: 0,
            scbr: 0, scmr: 0, colr: 0, por: 0, bramr: 0, cfgr: 0, clsr: 0, vcr,
            latch: 0, pipe: 0x01, refill: false, jump_to: None, ljmp_bank: None, r14_changed: false,
            cache: [0; 512], cache_lines: 0,
            rom_buffer: 0, rom_ready: 0, rom_free: 0, ram_free: 0, ram_addr: 0,
            primary: PixelCache::default(), secondary: PixelCache::default(),
            clock: 0,
        }
    }

    /// The reset button: the chip stops and its registers clear.
    pub fn reset(&mut self) {
        let (vcr, clock) = (self.vcr, self.clock);
        *self = SuperFx::new(vcr);
        self.clock = clock;
    }

    /// The SNES's IRQ wire: the chip stopped and the game didn't turn the IRQ off.
    pub fn irq_line(&self) -> bool { self.irq && self.cfgr & 0x80 == 0 }

    /// While the chip runs with RON set, the SNES can't see the ROM.
    pub fn snes_has_rom(&self) -> bool { !(self.go && self.scmr & 0x10 != 0) }
    /// While the chip runs with RAN set, the SNES can't see the RAM.
    pub fn snes_has_ram(&self) -> bool { !(self.go && self.scmr & 0x08 != 0) }

    /// What the SNES reads from "ROM" while the chip owns it: fixed numbers that make the
    /// interrupt vectors point into WRAM ($0104 for COP, $0108 for NMI, $010C for IRQ, $0100
    /// for the rest), so the SNES can still handle interrupts.
    pub fn rom_stand_in(addr: u16) -> u8 {
        if addr & 1 != 0 {
            0x01
        } else {
            match addr & 0x0e {
                0x4 => 0x04,
                0xa => 0x08,
                0xe => 0x0c,
                _ => 0x00,
            }
        }
    }

    // ---------- clocks ----------

    /// Master clocks per chip cycle: 1 at 21.4 MHz, 2 at 10.7 MHz.
    fn cycle(&self) -> u64 { if self.clsr & 1 != 0 { 1 } else { 2 } }
    /// Master clocks for one byte of ROM or RAM: 5 cycles at 21.4 MHz, 3 at 10.7 MHz.
    fn mem_time(&self) -> u64 { if self.clsr & 1 != 0 { 5 } else { 6 } }
    fn tick(&mut self, cycles: u64) { self.clock += cycles * self.cycle(); }

    /// Run until the chip's clock reaches `target` (a master clock time).
    pub fn run_until(&mut self, m: &mut Mem, target: u64) {
        while self.go && self.clock < target {
            if !self.step(m) {
                // Waiting for the SNES to give back the ROM or RAM.
                self.clock = target;
            }
        }
        if !self.go && self.clock < target { self.clock = target; }
    }

    // ---------- memory, as the chip sees it ----------

    fn is_ram_bank(bank: u8) -> bool { bank & 0x70 == 0x70 }

    /// A ROM byte at a chip address. Banks $00-$3F show the ROM in 32 KB pieces (both halves
    /// of the bank are the same); banks $40-$5F show it in 64 KB pieces.
    fn rom_byte(m: &Mem, bank: u8, addr: u16) -> u8 {
        if m.rom.is_empty() { return 0; }
        let bank = bank as usize & 0x7f;
        let offset = if bank < 0x40 {
            (bank << 15) | (addr as usize & 0x7fff)
        } else {
            ((bank & 0x1f) << 16) | addr as usize
        };
        m.rom[crate::cart::mirror(offset, m.rom.len())]
    }

    fn ram_index(m: &Mem, bank: u8, addr: u16) -> usize {
        crate::cart::mirror(((bank as usize & 1) << 16) | addr as usize, m.ram.len())
    }
    fn ram_read(m: &Mem, bank: u8, addr: u16) -> u8 {
        if m.ram.is_empty() { return 0; }
        m.ram[Self::ram_index(m, bank, addr)]
    }
    fn ram_write(m: &mut Mem, bank: u8, addr: u16, value: u8) {
        if m.ram.is_empty() { return; }
        let i = Self::ram_index(m, bank, addr);
        m.ram[i] = value;
    }

    /// Read one instruction byte straight from ROM or RAM (not the cache). Waits for the bus.
    fn bus_fetch(&mut self, m: &Mem, addr: u16) -> u8 {
        let bank = self.pbr;
        if Self::is_ram_bank(bank) {
            self.clock = self.clock.max(self.ram_free) + self.mem_time();
            self.ram_free = self.clock;
            Self::ram_read(m, bank, addr)
        } else {
            self.clock = self.clock.max(self.rom_free) + self.mem_time();
            self.rom_free = self.clock;
            Self::rom_byte(m, bank, addr)
        }
    }

    /// Is this address inside the 512 bytes the code cache covers?
    fn in_cache(&self, addr: u16) -> bool { addr.wrapping_sub(self.cbr) < 0x200 }
    fn line_of(addr: u16) -> u32 { (addr as u32 & 0x1f0) >> 4 }

    /// Read one instruction byte. Inside the cache area it comes from the cache (one cycle),
    /// loading the whole 16-byte line first if it's empty. Outside, it's a slow ROM/RAM read.
    fn fetch(&mut self, m: &Mem, addr: u16) -> u8 {
        if self.in_cache(addr) {
            let line = Self::line_of(addr);
            if self.cache_lines & (1 << line) == 0 {
                // The real chip loads a line while it runs through it, and always finishes
                // the line (even after jumping in or out of the middle), so the whole line
                // costs the same either way.
                let start = addr & 0xfff0;
                for i in 0..16 {
                    let a = start.wrapping_add(i);
                    self.cache[a as usize & 0x1ff] = self.bus_fetch(m, a);
                }
                self.cache_lines |= 1 << line;
            }
            self.tick(1);
            self.cache[addr as usize & 0x1ff]
        } else {
            self.bus_fetch(m, addr)
        }
    }

    /// Could the next instruction byte be read right now? (Not if it has to come from ROM or
    /// RAM that the SNES has taken back.)
    fn can_fetch(&self, addr: u16) -> bool {
        if self.in_cache(addr) && self.cache_lines & (1 << Self::line_of(addr)) != 0 { return true; }
        if Self::is_ram_bank(self.pbr) { self.scmr & 0x08 != 0 } else { self.scmr & 0x10 != 0 }
    }

    /// Read the next byte after the instruction (an immediate number or address).
    fn operand(&mut self, m: &Mem) -> u8 {
        let a = self.r[15];
        let v = self.fetch(m, a);
        self.r[15] = a.wrapping_add(1);
        v
    }

    /// Start reading [ROMBR:R14] into the ROM buffer. It finishes a few cycles later; GETB and
    /// friends wait for it if they come too soon.
    fn start_rom_read(&mut self, m: &Mem) {
        let start = self.clock.max(self.rom_free);
        self.rom_free = start + self.mem_time();
        self.rom_ready = self.rom_free;
        self.rom_buffer = Self::rom_byte(m, self.rombr, self.r[14]);
    }

    fn rom_buffer_byte(&mut self) -> u8 {
        self.clock = self.clock.max(self.rom_ready);
        self.rom_buffer
    }

    /// Load a byte or word from RAM (waits for any write still going).
    fn load(&mut self, m: &Mem, addr: u16, word: bool) -> u16 {
        self.ram_addr = addr;
        let bank = self.rambr;
        let n = if word { 2 } else { 1 };
        self.clock = self.clock.max(self.ram_free) + n * self.mem_time();
        self.ram_free = self.clock;
        let lo = Self::ram_read(m, bank, addr) as u16;
        // A word at an odd address uses the even address next to it for the high byte.
        if word { lo | (Self::ram_read(m, bank, addr ^ 1) as u16) << 8 } else { lo }
    }

    /// Store a byte or word to RAM. It goes into the write buffer, so the chip can keep going
    /// right away, unless the buffer is still busy with the last write.
    fn store(&mut self, m: &mut Mem, addr: u16, value: u16, word: bool) {
        let bank = self.rambr;
        let n = if word { 2 } else { 1 };
        self.clock = self.clock.max(self.ram_free);
        self.ram_free = self.clock + n * self.mem_time();
        Self::ram_write(m, bank, addr, value as u8);
        if word { Self::ram_write(m, bank, addr ^ 1, (value >> 8) as u8); }
    }

    // ---------- registers and flags ----------

    /// Write a register. Writing R15 is a jump (it lands after the delay slot byte).
    fn set_reg(&mut self, n: usize, value: u16) {
        match n {
            15 => self.jump_to = Some(value),
            14 => {
                self.r[14] = value;
                self.r14_changed = true;
            }
            _ => self.r[n] = value,
        }
    }

    fn src(&self) -> u16 { self.r[self.sreg] }

    /// Write the result to Dreg and set S and Z from it.
    fn result(&mut self, value: u16) {
        self.s = value & 0x8000 != 0;
        self.z = value == 0;
        self.set_reg(self.dreg, value);
    }

    /// After almost every instruction, the prefixes are used up.
    fn clear_prefixes(&mut self) {
        self.alt1 = false;
        self.alt2 = false;
        self.b = false;
        self.sreg = 0;
        self.dreg = 0;
    }

    pub fn sfr(&self) -> u16 {
        (self.z as u16) << 1
            | (self.cy as u16) << 2
            | (self.s as u16) << 3
            | (self.ov as u16) << 4
            | (self.go as u16) << 5
            | ((self.rom_ready > self.clock) as u16) << 6
            | (self.alt1 as u16) << 8
            | (self.alt2 as u16) << 9
            | (self.b as u16) << 12
            | (self.irq as u16) << 15
    }

    // ---------- running ----------

    /// Does this instruction (with the current ALT bits) need the ROM or RAM bus for data?
    /// If the SNES has taken that bus back, the chip has to wait.
    fn bus_ready_for(&self, op: u8) -> bool {
        let alt = (self.alt2 as u8) << 1 | self.alt1 as u8;
        let ron = self.scmr & 0x10 != 0;
        let ran = self.scmr & 0x08 != 0;
        match op {
            0x30..=0x3b | 0x40..=0x4b | 0x4c | 0x90 => ran,
            0xa0..=0xaf | 0xf0..=0xff if alt != 0 => ran,
            0xef => ron,
            0xdf if alt < 2 => ron,
            _ => true,
        }
    }

    /// Run one instruction. Returns false if the chip had to wait for the ROM/RAM bus instead.
    pub fn step(&mut self, m: &mut Mem) -> bool {
        if self.refill {
            if !self.can_fetch(self.r[15]) { return false; }
            let a = self.r[15];
            self.pipe = self.fetch(m, a);
            self.r[15] = a.wrapping_add(1);
            self.refill = false;
        }
        let op = self.pipe;
        if !self.bus_ready_for(op) || !self.can_fetch(self.r[15]) { return false; }

        self.execute(m, op);

        if self.r14_changed {
            self.r14_changed = false;
            self.start_rom_read(m);
        }
        // Read the next byte from where R15 was. If this instruction jumped, that byte is the
        // delay slot, and the jump lands after it.
        let a = self.r[15];
        self.pipe = self.fetch(m, a);
        self.r[15] = self.jump_to.take().unwrap_or(a.wrapping_add(1));
        if let Some(bank) = self.ljmp_bank.take() {
            self.pbr = bank;
            self.cbr = self.r[15] & 0xfff0;
            self.cache_lines = 0;
        }
        true
    }

    fn execute(&mut self, m: &mut Mem, op: u8) {
        let n = (op & 0x0f) as usize;
        let alt1 = self.alt1;
        let alt2 = self.alt2;
        match op {
            0x00 => {
                // STOP: the chip goes to sleep and tells the SNES.
                self.go = false;
                self.irq = true;
                self.clear_prefixes();
            }
            0x01 => self.clear_prefixes(), // NOP
            0x02 => {
                // CACHE: start caching from here (the start of this 16-byte line).
                let base = self.r[15] & 0xfff0;
                if self.cbr != base {
                    self.cbr = base;
                    self.cache_lines = 0;
                }
                self.clear_prefixes();
            }
            0x03 => {
                // LSR
                let v = self.src();
                self.cy = v & 1 != 0;
                self.result(v >> 1);
                self.clear_prefixes();
            }
            0x04 => {
                // ROL (through carry)
                let v = self.src();
                let r = (v << 1) | self.cy as u16;
                self.cy = v & 0x8000 != 0;
                self.result(r);
                self.clear_prefixes();
            }
            0x05..=0x0f => {
                // Branches. They leave the prefixes alone, so a prefix can sit before the branch
                // and the instruction it changes in the delay slot after it.
                let offset = self.operand(m) as i8;
                let taken = match op {
                    0x05 => true,
                    0x06 => self.s == self.ov,  // BGE
                    0x07 => self.s != self.ov,  // BLT
                    0x08 => !self.z,            // BNE
                    0x09 => self.z,             // BEQ
                    0x0a => !self.s,            // BPL
                    0x0b => self.s,             // BMI
                    0x0c => !self.cy,           // BCC
                    0x0d => self.cy,            // BCS
                    0x0e => !self.ov,           // BVC
                    _ => self.ov,               // BVS
                };
                if taken { self.jump_to = Some(self.r[15].wrapping_add(offset as u16)); }
            }
            0x10..=0x1f => {
                if self.b {
                    // MOVE Rn, Rs (WITH s, then this byte)
                    let v = self.src();
                    self.set_reg(n, v);
                    self.clear_prefixes();
                } else {
                    // TO Rn: the next instruction writes Rn
                    self.dreg = n;
                }
            }
            0x20..=0x2f => {
                // WITH Rn: the next instruction reads and writes Rn
                self.sreg = n;
                self.dreg = n;
                self.b = true;
            }
            0x30..=0x3b => {
                // STW (Rn) / STB (Rn) with ALT1
                let addr = self.r[n];
                let v = self.src();
                self.store(m, addr, v, !alt1);
                self.clear_prefixes();
            }
            0x3c => {
                // LOOP: count R12 down, jump to R13 until it reaches 0.
                let v = self.r[12].wrapping_sub(1);
                self.r[12] = v;
                self.s = v & 0x8000 != 0;
                self.z = v == 0;
                if !self.z { self.jump_to = Some(self.r[13]); }
                self.clear_prefixes();
            }
            0x3d => { self.alt1 = true; }
            0x3e => { self.alt2 = true; }
            0x3f => { self.alt1 = true; self.alt2 = true; }
            0x40..=0x4b => {
                // LDW (Rn) / LDB (Rn) with ALT1
                let addr = self.r[n];
                let v = self.load(m, addr, !alt1);
                self.set_reg(self.dreg, v);
                self.clear_prefixes();
            }
            0x4c => {
                if alt1 { self.rpix(m) } else { self.plot(m) }
                self.clear_prefixes();
            }
            0x4d => {
                // SWAP: trade the two bytes
                let v = self.src();
                self.result(v.rotate_right(8));
                self.clear_prefixes();
            }
            0x4e => {
                if alt1 {
                    // CMODE: set the plot options
                    self.por = self.src() as u8 & 0x1f;
                } else {
                    // COLOR
                    let v = self.src() as u8;
                    self.set_color(v);
                }
                self.clear_prefixes();
            }
            0x4f => {
                // NOT
                let v = !self.src();
                self.result(v);
                self.clear_prefixes();
            }
            0x50..=0x5f => {
                // ADD / ADC / ADD # / ADC #
                let a = self.src();
                let b = if alt2 { n as u16 } else { self.r[n] };
                let carry_in = alt1 && self.cy;
                let sum = a as u32 + b as u32 + carry_in as u32;
                let r = sum as u16;
                self.cy = sum > 0xffff;
                self.ov = (!(a ^ b) & (a ^ r)) & 0x8000 != 0;
                self.result(r);
                self.clear_prefixes();
            }
            0x60..=0x6f => {
                // SUB / SBC / SUB # / CMP
                let a = self.src();
                let b = if alt2 && !alt1 { n as u16 } else { self.r[n] };
                let borrow = alt1 && !alt2 && !self.cy;
                let diff = a as i32 - b as i32 - borrow as i32;
                let r = diff as u16;
                self.cy = diff >= 0;
                self.ov = ((a ^ b) & (a ^ r)) & 0x8000 != 0;
                if alt1 && alt2 {
                    // CMP only sets the flags
                    self.s = r & 0x8000 != 0;
                    self.z = r == 0;
                } else {
                    self.result(r);
                }
                self.clear_prefixes();
            }
            0x70 => {
                // MERGE: the high bytes of R7 and R8 side by side. Its flags are odd: each one
                // looks at some of the top bits of both bytes.
                let r = (self.r[7] & 0xff00) | (self.r[8] >> 8);
                self.s = r & 0x8080 != 0;
                self.ov = r & 0xc0c0 != 0;
                self.cy = r & 0xe0e0 != 0;
                self.z = r & 0xf0f0 != 0;
                self.set_reg(self.dreg, r);
                self.clear_prefixes();
            }
            0x71..=0x7f => {
                // AND / BIC / AND # / BIC #
                let b = if alt2 { n as u16 } else { self.r[n] };
                let b = if alt1 { !b } else { b };
                let v = self.src() & b;
                self.result(v);
                self.clear_prefixes();
            }
            0x80..=0x8f => {
                // MULT / UMULT / MULT # / UMULT #: low byte times low byte
                let b = if alt2 { n as u16 } else { self.r[n] };
                let a = self.src();
                let r = if alt1 {
                    (a & 0xff) * (b & 0xff)
                } else {
                    ((a as u8 as i8 as i16) * (b as u8 as i8 as i16)) as u16
                };
                // The slow multiplier needs one more cycle.
                if self.cfgr & 0x20 == 0 { self.tick(1); }
                self.result(r);
                self.clear_prefixes();
            }
            0x90 => {
                // SBK: store back to the last RAM address a load used
                let (addr, v) = (self.ram_addr, self.src());
                self.store(m, addr, v, true);
                self.clear_prefixes();
            }
            0x91..=0x94 => {
                // LINK #n: R11 = return address (n bytes ahead)
                self.r[11] = self.r[15].wrapping_add(n as u16);
                self.clear_prefixes();
            }
            0x95 => {
                // SEX: sign-extend the low byte
                let v = self.src() as u8 as i8 as i16 as u16;
                self.result(v);
                self.clear_prefixes();
            }
            0x96 => {
                // ASR / DIV2 with ALT1 (DIV2 makes -1 / 2 = 0, like real division)
                let v = self.src();
                self.cy = v & 1 != 0;
                let r = if alt1 && v == 0xffff { 0 } else { ((v as i16) >> 1) as u16 };
                self.result(r);
                self.clear_prefixes();
            }
            0x97 => {
                // ROR (through carry)
                let v = self.src();
                let r = (v >> 1) | (self.cy as u16) << 15;
                self.cy = v & 1 != 0;
                self.result(r);
                self.clear_prefixes();
            }
            0x98..=0x9d => {
                if alt1 {
                    // LJMP Rn: bank = Rn, address = Rs. The cache starts over there.
                    self.ljmp_bank = Some(self.r[n] as u8);
                    self.jump_to = Some(self.src());
                } else {
                    // JMP Rn
                    self.jump_to = Some(self.r[n]);
                }
                self.clear_prefixes();
            }
            0x9e => {
                // LOB: the low byte (S comes from bit 7)
                let v = self.src() & 0xff;
                self.result(v);
                self.s = v & 0x80 != 0;
                self.clear_prefixes();
            }
            0x9f => {
                // FMULT / LMULT with ALT1: 16 x 16 signed multiply
                let p = (self.src() as i16 as i32 * self.r[6] as i16 as i32) as u32;
                if alt1 { self.r[4] = p as u16; }
                self.cy = p & 0x8000 != 0;
                self.tick(if self.cfgr & 0x20 != 0 { 3 } else { 7 });
                self.result((p >> 16) as u16);
                self.clear_prefixes();
            }
            0xa0..=0xaf => {
                let k = self.operand(m);
                if alt2 && !alt1 {
                    // SMS (k*2), Rn
                    let v = self.r[n];
                    self.store(m, (k as u16) << 1, v, true);
                } else if alt1 {
                    // LMS Rn, (k*2)
                    let v = self.load(m, (k as u16) << 1, true);
                    self.set_reg(n, v);
                } else {
                    // IBT Rn, #k (sign-extended)
                    self.set_reg(n, k as i8 as i16 as u16);
                }
                self.clear_prefixes();
            }
            0xb0..=0xbf => {
                if self.b {
                    // MOVES Rd, Rn: copy with flags (OV = bit 7)
                    let v = self.r[n];
                    self.ov = v & 0x80 != 0;
                    self.result(v);
                    self.clear_prefixes();
                } else {
                    // FROM Rn: the next instruction reads Rn
                    self.sreg = n;
                }
            }
            0xc0 => {
                // HIB: the high byte (S comes from bit 7 of it)
                let v = self.src() >> 8;
                self.result(v);
                self.s = v & 0x80 != 0;
                self.clear_prefixes();
            }
            0xc1..=0xcf => {
                // OR / XOR / OR # / XOR #
                let b = if alt2 { n as u16 } else { self.r[n] };
                let v = if alt1 { self.src() ^ b } else { self.src() | b };
                self.result(v);
                self.clear_prefixes();
            }
            0xd0..=0xde => {
                // INC Rn
                let v = self.r[n].wrapping_add(1);
                self.s = v & 0x8000 != 0;
                self.z = v == 0;
                self.set_reg(n, v);
                self.clear_prefixes();
            }
            0xdf => {
                if alt2 && alt1 {
                    // ROMB: the ROM bank for GETB (the buffer keeps the old bank's byte)
                    self.rombr = self.src() as u8;
                } else if alt2 {
                    // RAMB: finish any write to the old bank first
                    self.clock = self.clock.max(self.ram_free);
                    self.rambr = self.src() as u8 & 1;
                } else {
                    // GETC: the color from ROM
                    let v = self.rom_buffer_byte();
                    self.set_color(v);
                }
                self.clear_prefixes();
            }
            0xe0..=0xee => {
                // DEC Rn
                let v = self.r[n].wrapping_sub(1);
                self.s = v & 0x8000 != 0;
                self.z = v == 0;
                self.set_reg(n, v);
                self.clear_prefixes();
            }
            0xef => {
                // GETB / GETBH / GETBL / GETBS: a byte from ROM at [ROMBR:R14]
                let byte = self.rom_buffer_byte() as u16;
                let s = self.src();
                let v = match (alt1, alt2) {
                    (false, false) => byte,
                    (true, false) => (byte << 8) | (s & 0xff),
                    (false, true) => (s & 0xff00) | byte,
                    (true, true) => byte as u8 as i8 as i16 as u16,
                };
                self.set_reg(self.dreg, v);
                self.clear_prefixes();
            }
            0xf0..=0xff => {
                let lo = self.operand(m) as u16;
                let hi = self.operand(m) as u16;
                let addr = hi << 8 | lo;
                if alt2 && !alt1 {
                    // SM (xx), Rn
                    let v = self.r[n];
                    self.store(m, addr, v, true);
                } else if alt1 {
                    // LM Rn, (xx)
                    let v = self.load(m, addr, true);
                    self.set_reg(n, v);
                } else {
                    // IWT Rn, #xx
                    self.set_reg(n, addr);
                }
                self.clear_prefixes();
            }
        }
    }

    // ---------- pixels ----------

    /// COLOR and GETC: set the drawing color, with the CMODE options.
    fn set_color(&mut self, v: u8) {
        // "High nibble": use the top 4 bits for the bottom 4 too.
        let v = if self.por & 0x04 != 0 { (v & 0xf0) | (v >> 4) } else { v };
        // "Freeze high": only the bottom 4 bits change.
        self.colr = if self.por & 0x08 != 0 { (self.colr & 0xf0) | (v & 0x0f) } else { v };
    }

    /// Bits per pixel: 2, 4 or 8.
    fn bpp(&self) -> usize {
        match self.scmr & 3 {
            0 => 2,
            3 => 8,
            _ => 4,
        }
    }

    /// Where the 2 bytes for pixel row (x, y) of a tile start in RAM.
    fn tile_row_addr(&self, x: u8, y: u8) -> u16 {
        let (x, y) = (x as u32, y as u32);
        let height = if self.por & 0x10 != 0 { 3 } else { ((self.scmr >> 4) & 2) | ((self.scmr >> 2) & 1) };
        let tile = match height {
            0 => (x >> 3) * 0x10 + (y >> 3),
            1 => (x >> 3) * 0x14 + (y >> 3),
            2 => (x >> 3) * 0x18 + (y >> 3),
            // OBJ mode: laid out like SNES sprite tiles (16 tiles across, in 4 quarters)
            _ => (y >> 7) * 0x200 + (x >> 7) * 0x100 + ((y >> 3) & 0xf) * 0x10 + ((x >> 3) & 0xf),
        };
        let tile_bytes = self.bpp() as u32 * 8;
        (self.scbr as u32 * 0x400 + tile * tile_bytes + (y & 7) * 2) as u16
    }

    /// Where bit plane `p` of a row sits: planes go in pairs, 16 bytes apart.
    fn plane_offset(p: usize) -> u16 { ((p >> 1) * 0x10 + (p & 1)) as u16 }

    /// PLOT: put a pixel of COLR at (R1, R2) into the pixel cache, then R1 + 1.
    fn plot(&mut self, m: &mut Mem) {
        let x = self.r[1] as u8;
        let y = self.r[2] as u8;
        let bpp = self.bpp();
        let mut c = self.colr;
        // Dither: on every other pixel (like a checkerboard) use the top 4 bits instead.
        if self.por & 0x02 != 0 && bpp != 8 && (x ^ y) & 1 != 0 { c >>= 4; }
        // Transparent: color 0 isn't drawn (unless CMODE says to).
        let transparent = self.por & 0x01 == 0 && {
            let mask = match bpp {
                2 => 0x03,
                4 => 0x0f,
                _ => if self.por & 0x08 != 0 { 0x0f } else { 0xff },
            };
            c & mask == 0
        };
        if !transparent {
            let row_x = x & 0xf8;
            if self.primary.flags != 0 && (self.primary.x != row_x || self.primary.y != y) {
                self.flush_primary(m);
            }
            self.primary.x = row_x;
            self.primary.y = y;
            self.primary.color[(x & 7) as usize] = c;
            self.primary.flags |= 0x80 >> (x & 7);
            if self.primary.flags == 0xff { self.flush_primary(m); }
        }
        self.r[1] = self.r[1].wrapping_add(1);
    }

    /// Move the primary pixel cache to the secondary one, which then writes itself into RAM.
    /// If the secondary one is still busy writing, wait for it.
    fn flush_primary(&mut self, m: &mut Mem) {
        if self.primary.flags == 0 { return; }
        self.clock = self.clock.max(self.ram_free);
        self.secondary = self.primary;
        self.primary.flags = 0;
        let row = self.secondary;
        let base = self.tile_row_addr(row.x, row.y);
        let bank = self.rambr;
        let mut cost = 0;
        for p in 0..self.bpp() {
            let addr = base.wrapping_add(Self::plane_offset(p));
            let mut bits = 0u8;
            for (i, &c) in row.color.iter().enumerate() {
                if (c >> p) & 1 != 0 { bits |= 0x80 >> i; }
            }
            if row.flags != 0xff {
                // Not every pixel was plotted: keep the old ones (read, mix, write).
                let old = Self::ram_read(m, bank, addr);
                bits = (old & !row.flags) | (bits & row.flags);
                cost += self.mem_time();
            }
            Self::ram_write(m, bank, addr, bits);
            cost += self.mem_time();
        }
        self.ram_free = self.clock + cost;
    }

    /// RPIX: read the pixel at (R1, R2) from RAM. Everything in the pixel caches gets written
    /// out first, and the chip waits for that, so this is slow.
    fn rpix(&mut self, m: &mut Mem) {
        self.flush_primary(m);
        self.clock = self.clock.max(self.ram_free);
        let x = self.r[1] as u8;
        let y = self.r[2] as u8;
        let base = self.tile_row_addr(x, y);
        let bank = self.rambr;
        let mut v = 0u16;
        let bpp = self.bpp();
        for p in 0..bpp {
            let byte = Self::ram_read(m, bank, base.wrapping_add(Self::plane_offset(p)));
            if byte & (0x80 >> (x & 7)) != 0 { v |= 1 << p; }
        }
        self.clock += bpp as u64 * self.mem_time();
        self.ram_free = self.clock;
        self.result(v);
    }

    // ---------- the SNES side: registers $3000-$34FF ----------

    /// The SNES reads a Super FX register or the cache.
    pub fn snes_read(&mut self, addr: u16) -> Option<u8> {
        match addr {
            0x3100..=0x32ff => return Some(self.cache[addr as usize - 0x3100]),
            0x3000..=0x34ff => {}
            _ => return None,
        }
        // $3040-$30FF and $3300-$34FF repeat $3000-$303F; $3020-$302F repeat $3030-$303F.
        let mut reg = addr & 0x3f;
        if (0x20..0x30).contains(&reg) { reg += 0x10; }
        Some(match reg {
            0x00..=0x1f => {
                let v = self.r[reg as usize >> 1];
                if reg & 1 == 0 { v as u8 } else { (v >> 8) as u8 }
            }
            0x30 => self.sfr() as u8,
            0x31 => {
                // Reading the high half clears the IRQ flag.
                let v = (self.sfr() >> 8) as u8;
                self.irq = false;
                v
            }
            0x34 => self.pbr,
            0x36 => self.rombr,
            0x3b => self.vcr,
            0x3c => self.rambr,
            0x3e => self.cbr as u8,
            0x3f => (self.cbr >> 8) as u8,
            _ => 0, // write-only registers read as 0
        })
    }

    /// The SNES writes a Super FX register or the cache.
    pub fn snes_write(&mut self, m: &Mem, addr: u16, value: u8) {
        match addr {
            0x3100..=0x32ff => {
                let i = addr as usize - 0x3100;
                self.cache[i] = value;
                // Writing the last byte of a 16-byte line marks the line as filled.
                if i & 0xf == 0xf { self.cache_lines |= 1 << (i >> 4); }
                return;
            }
            0x3000..=0x34ff => {}
            _ => return,
        }
        let mut reg = addr & 0x3f;
        if (0x20..0x30).contains(&reg) { reg += 0x10; }
        match reg {
            0x00..=0x1f => {
                if reg & 1 == 0 {
                    self.latch = value;
                } else {
                    let n = reg as usize >> 1;
                    self.r[n] = (value as u16) << 8 | self.latch as u16;
                    if n == 14 { self.start_rom_read(m); }
                    if n == 15 {
                        // Writing R15's high byte starts the chip.
                        self.go = true;
                        self.refill = true;
                    }
                }
            }
            0x30 => {
                self.z = value & 0x02 != 0;
                self.cy = value & 0x04 != 0;
                self.s = value & 0x08 != 0;
                self.ov = value & 0x10 != 0;
                let go = value & 0x20 != 0;
                if !go {
                    // Stopping the chip from the SNES side also empties the code cache.
                    self.cbr = 0;
                    self.cache_lines = 0;
                }
                self.go = go;
            }
            0x33 => self.bramr = value & 1,
            0x34 => self.pbr = value,
            0x37 => self.cfgr = value,
            0x38 => self.scbr = value,
            0x39 => self.clsr = value & 1,
            0x3a => self.scmr = value,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny cartridge: the program goes at ROM offset 0 (address $00:8000 for the SNES,
    /// and $00:0000 or $00:8000 for the chip, which sees both halves the same).
    fn run(program: &[u8], ram: &mut Vec<u8>, setup: impl Fn(&mut SuperFx)) -> SuperFx {
        let mut rom = vec![0u8; 0x8000];
        rom[..program.len()].copy_from_slice(program);
        let mut fx = SuperFx::new(4);
        fx.clsr = 1;
        fx.scmr = 0x18; // RON + RAN
        setup(&mut fx);
        let mut m = Mem { rom: &rom, ram };
        fx.snes_write(&m, 0x301e, 0x00);
        fx.snes_write(&m, 0x301f, 0x80);
        let mut limit = 0;
        while fx.go {
            fx.step(&mut m);
            limit += 1;
            assert!(limit < 100_000, "the program never stopped");
        }
        fx
    }

    #[test]
    fn add_flags_and_prefixes() {
        // IWT R1,#$7FFF ; IWT R0,#$8001 ; WITH R1 ; ADC R0 ; STOP ; NOP
        let mut ram = vec![0; 0x8000];
        let fx = run(&[0xf1, 0xff, 0x7f, 0xf0, 0x01, 0x80, 0x21, 0x3d, 0x50, 0x00, 0x01], &mut ram, |_| {});
        assert_eq!(fx.r[1], 0x0000);
        assert!(fx.z && fx.cy && !fx.s && !fx.ov);
        assert!(fx.irq && !fx.go);
        // R15 ends up 2 past the STOP.
        assert_eq!(fx.r[15], 0x8000 + 11);
    }

    #[test]
    fn branch_runs_the_delay_slot() {
        // IBT R0,#0 ; BRA +3 ; INC R1 (delay slot) ; INC R2 (skipped) ; INC R2 (skipped) ;
        // INC R3 ; STOP ; NOP
        let mut ram = vec![0; 0x8000];
        let fx = run(&[0xa0, 0x00, 0x05, 0x03, 0xd1, 0xd2, 0xd2, 0xd3, 0x00, 0x01], &mut ram, |_| {});
        assert_eq!((fx.r[1], fx.r[2], fx.r[3]), (1, 0, 1));
    }

    #[test]
    fn loop_with_move_r13_r15() {
        // IWT R12,#5 ; MOVE R13,R15 (WITH R15, TO R13) ; INC R1 ; LOOP ; INC R2 ; STOP ; NOP
        let mut ram = vec![0; 0x8000];
        let fx = run(&[0xfc, 0x05, 0x00, 0x2f, 0x1d, 0xd1, 0x3c, 0xd2, 0x00, 0x01], &mut ram, |_| {});
        // INC R1 runs 5 times, and so does the delay slot INC R2.
        assert_eq!((fx.r[1], fx.r[2]), (5, 5));
    }

    #[test]
    fn merge_flags() {
        // IWT R7,#$C0FF ; IWT R8,#$30FF ; MERGE ; STOP ; NOP
        let mut ram = vec![0; 0x8000];
        let fx = run(&[0xf7, 0xff, 0xc0, 0xf8, 0xff, 0x30, 0x70, 0x00, 0x01], &mut ram, |_| {});
        assert_eq!(fx.r[0], 0xc030);
        assert_eq!(fx.sfr() as u8, 0x1e);
    }

    #[test]
    fn ram_words_and_sbk() {
        // IWT R0,#$1234 ; IWT R3,#$0100 ; STW (R3) ; LM R5,($0100) ; INC R5 ; FROM R5 ; SBK ; STOP ; NOP
        let mut ram = vec![0; 0x8000];
        run(&[0xf0, 0x34, 0x12, 0xf3, 0x00, 0x01, 0x33, 0x3d, 0xf5, 0x00, 0x01, 0xd5, 0xb5, 0x90, 0x00, 0x01], &mut ram, |_| {});
        assert_eq!((ram[0x100], ram[0x101]), (0x35, 0x12));
    }

    #[test]
    fn getb_reads_rom_through_r14() {
        // IWT R14,#$8010 ; GETB ; TO R1 ; GETBS (ALT3) ; STOP ; NOP ; ... data at $8010
        let mut ram = vec![0; 0x8000];
        let mut prog = vec![0xfe, 0x10, 0x80, 0xef, 0x11, 0x3f, 0xef, 0x00, 0x01];
        prog.resize(0x10, 0);
        prog.push(0x90);
        let fx = run(&prog, &mut ram, |_| {});
        assert_eq!(fx.r[0], 0x0090);
        assert_eq!(fx.r[1], 0xff90);
    }

    #[test]
    fn plot_writes_2bpp_tiles() {
        // 2 colors, 128 high, screen at 0. IBT R0,#3 ; COLOR ; IBT R1,#9 ; IBT R2,#10 ; PLOT ;
        // RPIX (into R0... via TO R4) ; STOP ; NOP
        let mut ram = vec![0; 0x8000];
        let fx = run(&[0xa0, 0x03, 0x4e, 0xa1, 0x09, 0xa2, 0x0a, 0x4c, 0xe1, 0x14, 0x3d, 0x4c, 0x00, 0x01], &mut ram, |fx| fx.scmr = 0x18);
        // x=9, y=10: tile (9/8)*16 + 10/8 = 17, row 2. 2bpp tiles are 16 bytes.
        let at = 17 * 16 + 2 * 2;
        assert_eq!(ram[at], 0x40); // pixel 1 of the row = bit 6
        assert_eq!(ram[at + 1], 0x40);
        assert_eq!(fx.r[4], 3, "RPIX reads the color back");
    }

    #[test]
    fn code_cache_and_snes_view() {
        // CACHE ; IBT R0,#$42 ; STOP ; NOP  -- the line gets cached and shows up at $3100+
        let mut ram = vec![0; 0x8000];
        let mut fx = run(&[0x02, 0xa0, 0x42, 0x00, 0x01], &mut ram, |_| {});
        assert_eq!(fx.cbr, 0x8000);
        assert_eq!(fx.snes_read(0x3101), Some(0xa0));
        assert_eq!(fx.snes_read(0x3102), Some(0x42));
        // Writing GO=0 from the SNES empties the cache and resets CBR.
        let rom = [0u8; 16];
        fx.snes_write(&Mem { rom: &rom, ram: &mut ram }, 0x3030, 0);
        assert_eq!(fx.cbr, 0);
    }

    #[test]
    fn stop_irq_and_reading_clears_it() {
        let mut ram = vec![0; 0x8000];
        let mut fx = run(&[0x00, 0x01], &mut ram, |_| {});
        assert!(fx.irq_line());
        assert_eq!(fx.snes_read(0x3031).unwrap() & 0x80, 0x80);
        assert!(!fx.irq_line());
        // Masked with CFGR bit 7: the flag still sets, but the wire stays quiet.
        let fx = run(&[0x00, 0x01], &mut ram, |fx| fx.cfgr = 0x80);
        assert!(fx.irq && !fx.irq_line());
    }

    #[test]
    fn rom_stand_in_vectors() {
        let word = |a: u16| SuperFx::rom_stand_in(a) as u16 | (SuperFx::rom_stand_in(a + 1) as u16) << 8;
        assert_eq!(word(0xffea), 0x0108); // NMI
        assert_eq!(word(0xffee), 0x010c); // IRQ
        assert_eq!(word(0xffe4), 0x0104); // COP
        assert_eq!(word(0xfffc), 0x0100);
    }
}

// Save states (src/state.rs): every register, the caches, and the chip's clock.
impl crate::state::Save for PixelCache {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, x, y, flags, color);
    }
}

impl crate::state::Save for SuperFx {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, r, z, cy, s, ov, go, alt1, alt2, b, irq, sreg, dreg,
            pbr, rombr, rambr, cbr, scbr, scmr, colr, por, bramr, cfgr, clsr, vcr,
            latch, pipe, refill, jump_to, ljmp_bank, r14_changed, cache, cache_lines,
            rom_buffer, rom_ready, rom_free, ram_free, ram_addr, clock);
        s.sub("primary", &mut self.primary);
        s.sub("secondary", &mut self.secondary);
    }
}
