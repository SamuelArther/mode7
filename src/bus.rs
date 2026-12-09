//! The SNES memory map: who answers when the CPU reads or writes an address, and how
//! long each access takes.
//!
//! The SNES runs on a "master clock" of about 21.477 MHz. A CPU cycle costs 6, 8 or 12
//! master cycles depending on WHAT it touches:
//! - 6 ("fast"): internal operations, most I/O registers, and FastROM (if the game turns it on)
//! - 8 ("slow"): WRAM, save RAM, and normal ROM
//! - 12 ("extra slow"): the old-style joypad ports $4000-$41FF
//!
//! Banks $00-$3F and $80-$BF are the "system" banks: the bottom half ($0000-$7FFF) has
//! WRAM, I/O registers and maybe save RAM; the top half ($8000-$FFFF) is cartridge.
//! Banks $40-$7D and $C0-$FF are all cartridge. Banks $7E-$7F are the 128 KB of WRAM.
//!
//! Reading an address nobody answers gives "open bus": whatever byte was last on the
//! data bus (we keep it in `mdr`). Some games accidentally depend on that!

use crate::alu::Alu;
use crate::apu::Apu;
use crate::cart::Cart;
use crate::cpu;
use crate::dma::DmaChannel;
use crate::joypad::Joypads;
use crate::ppu::Ppu;
use crate::timing::Timing;

pub const WRAM_SIZE: usize = 0x20000;

/// The CPU grabs the byte it reads 4 master cycles BEFORE the end of the read cycle, not
/// at the very end. byuu's cycle-by-cycle trace of snestest (libclock_cycles.txt, recorded
/// against a real SNES) only lines up with this: then his seek_frame loop lands exactly on
/// line 0, dot 0, the same as his trace.
const READ_BEFORE_END: u64 = 4;

/// A new IRQ or NMI flag takes 4 master cycles to reach the CPU's interrupt check, and
/// reading $4210/$4211 in those 4 cycles doesn't clear it yet. byuu's notes: "IRQ trigger
/// at HTIME*4+18, $4211 flag at +14". byuu's test_irq/test_nmi pass with this.
const SIGNAL_DELAY: u64 = 4;

pub struct Bus {
    pub cart: Cart,
    /// Work RAM, 128 KB.
    pub wram: Vec<u8>,
    /// $2181-$2183: where the WRAM port ($2180) reads and writes next (17 bits).
    pub wram_port_addr: u32,
    /// The last byte that went across the data bus ("memory data register"), for open bus reads.
    pub mdr: u8,
    /// Total master clock cycles since power on.
    pub master_clock: u64,

    // ----- CPU-side I/O registers ($4200-$421F) -----
    /// $4200 NMITIMEN: bit 7 = NMI on, bits 4-5 = H/V timer IRQ, bit 0 = auto joypad read.
    pub nmitimen: u8,
    /// $4201 WRIO / $4213 RDIO: the programmable I/O port.
    pub wrio: u8,
    /// $4207-$420A HTIME / VTIME: where the timer IRQ fires (9 bits each).
    pub htime: u16,
    pub vtime: u16,
    /// $420D MEMSEL bit 0: FastROM on (banks $80-$FF run at 6 cycles instead of 8).
    pub fast_rom: bool,
    /// The multiplier/divider.
    pub alu: Alu,
    /// The 8 DMA channels and the HDMA enable bits ($420C).
    pub dma: [DmaChannel; 8],
    pub hdma_enable: u8,

    // ----- timing, the picture chip, and the controllers -----
    /// The H/V counters and the frame timing (src/timing.rs).
    pub timing: Timing,
    /// The picture chip (src/ppu.rs), registers $2100-$213F.
    pub ppu: Ppu,
    /// The controllers (src/joypad.rs).
    pub joy: Joypads,
    /// $4210 bit 7: an NMI (start of vertical blank) happened. Cleared by reading $4210.
    pub nmi_flag: bool,
    /// $4211 bit 7: a timer IRQ happened. Cleared by reading $4211.
    pub irq_flag: bool,
    /// $4212 bit 7: in vertical blank.
    pub in_vblank: bool,

    /// The interrupt wires as they were at the start of the CPU's latest cycle. When an
    /// instruction ends, that's "just before its last cycle", which is when the real CPU
    /// checks for interrupts (anomie's timing doc). `Snes::step` hands these to the CPU.
    pub poll_nmi: bool,
    pub poll_irq: bool,
    /// Right after a DMA, the CPU's interrupt check is a little behind: for the next 2 CPU
    /// cycles it still sees the interrupt wires as they were before the DMA. So an IRQ that
    /// came during the DMA lets one more short instruction (like INC A) run first. (Found on
    /// real hardware by Sour's dma_irq_test.)
    pub poll_hold: u8,
    /// When the $4211 timer IRQ flag and the $4210 NMI flag were last set (master clock).
    /// The CPU only notices a new flag 4 master cycles later, and reading the register
    /// within those 4 cycles doesn't clear it yet (see `SIGNAL_DELAY`).
    pub irq_flag_at: u64,
    pub nmi_flag_at: u64,
    /// The interrupt check for the cycle right after a write, taken just BEFORE the write
    /// lands (see `write`). `snapshot_taken` says it's waiting to be used.
    pub pending_nmi: bool,
    pub pending_irq: bool,
    pub snapshot_taken: bool,
    /// A general DMA ($420B) is running. HDMA cuts in between its bytes. Always false
    /// between instructions, so save states don't need it.
    pub general_dma_running: bool,
    /// HDMA's time has come (the start-of-frame setup, or a line's copies) and it's
    /// waiting for the bus: from a general DMA, or (a line) from the CPU (`hdma_handover`).
    pub hdma_init_waiting: bool,
    pub hdma_line_waiting: bool,
    /// A CPU cycle has started since HDMA began waiting: the next one hands the bus over.
    pub hdma_armed: bool,

    /// The sound computer (SPC700 + DSP). The CPU talks to it through $2140-$2143.
    pub apu: Apu,
    /// For tests: remember every B-bus write as (register, value).
    pub log_b_bus: bool,
    pub b_bus_log: Vec<(u8, u8)>,
}

impl Bus {
    pub fn new(cart: Cart) -> Bus {
        let pal = cart.header.is_pal();
        Bus {
            timing: Timing::new(pal),
            ppu: Ppu::new(pal),
            joy: Joypads::new(),
            cart,
            wram: vec![0; WRAM_SIZE],
            wram_port_addr: 0,
            mdr: 0,
            master_clock: 0,
            nmitimen: 0,
            wrio: 0xff,
            htime: 0x1ff,
            vtime: 0x1ff,
            fast_rom: false,
            alu: Alu::new(),
            dma: [DmaChannel::default(); 8],
            hdma_enable: 0,
            nmi_flag: false,
            irq_flag: false,
            in_vblank: false,
            poll_nmi: false,
            poll_irq: false,
            poll_hold: 0,
            irq_flag_at: 0,
            nmi_flag_at: 0,
            pending_nmi: false,
            pending_irq: false,
            snapshot_taken: false,
            general_dma_running: false,
            hdma_init_waiting: false,
            hdma_line_waiting: false,
            hdma_armed: false,
            apu: {
                let mut apu = Apu::new();
                apu.set_pal(pal);
                // Nintendo's own boot ROM, if you have a copy: ~/.mode7/firmware/spc700.rom.
                // Without it, our own boot program does the same job.
                if let Some(rom) = crate::apu::boot_rom_in(&crate::cart::firmware_dir()) { apu.use_boot_rom(rom); }
                apu
            },
            log_b_bus: false,
            b_bus_log: Vec::new(),
        }
    }

    /// How many master cycles a CPU access to this address takes.
    pub fn access_cycles(&self, addr: u32) -> u64 {
        let bank = (addr >> 16) as u8;
        let a = addr as u16;
        let fast_rom = if bank & 0x80 != 0 && self.fast_rom { 6 } else { 8 };
        if bank & 0x40 == 0 {
            // system banks $00-$3F, $80-$BF
            match a {
                0x0000..=0x1fff => 8,  // WRAM
                0x2000..=0x3fff => 6,  // B-bus (PPU, sound ports, WRAM port)
                0x4000..=0x41ff => 12, // old-style joypad ports
                0x4200..=0x5fff => 6,  // CPU I/O and DMA registers
                0x6000..=0x7fff => 8,  // expansion / save RAM
                _ => fast_rom,         // cartridge ROM
            }
        } else if bank & 0xfe == 0x7e {
            8 // WRAM
        } else {
            fast_rom
        }
    }

    /// HDMA only takes the bus from the CPU at the start of a CPU cycle, and not at the
    /// first one: the first cycle start after HDMA's time comes gets things ready, and the
    /// one after that hands the bus over. When HDMA is done, the CPU waits until a whole
    /// number of the cycle it's about to start (`cycles` long) has gone by since the hand-
    /// over (if it already has, it waits one more whole cycle), then starts it. byuu's test_hdmasync and
    /// test_hdmatiming, both recorded on a real SNES, only line up with exactly this.
    fn hdma_handover(&mut self, cycles: u64) {
        // (The start-of-frame setup doesn't wait like this. It only waits when a general
        // DMA has the bus, and the DMA normally runs it; this is in case it didn't.)
        if self.hdma_init_waiting {
            self.hdma_init_waiting = false;
            self.hdma_init();
        }
        if self.hdma_line_waiting && !self.hdma_line_active() { self.hdma_line_waiting = false; }
        if !self.hdma_line_waiting {
            self.hdma_armed = false;
            return;
        }
        if !self.hdma_armed {
            self.hdma_armed = true;
            return;
        }
        self.hdma_armed = false;
        let handed_over_at = self.master_clock;
        self.hdma_line_waiting = false;
        self.hdma_line();
        let paused_for = self.master_clock - handed_over_at;
        self.add_clock(cycles - paused_for % cycles);
    }

    /// One CPU cycle of `cycles` master clocks goes by.
    fn cpu_tick(&mut self, cycles: u64) {
        self.cpu_cycle_start(cycles);
        self.add_clock(cycles);
    }

    /// The start of a CPU cycle: this is when the CPU looks at the interrupt wires.
    fn cpu_cycle_start(&mut self, cycles: u64) {
        self.hdma_handover(cycles);
        if self.snapshot_taken {
            self.snapshot_taken = false;
            (self.poll_nmi, self.poll_irq) = (self.pending_nmi, self.pending_irq);
            // (If that write started a DMA, this cycle is the first of the 2 that still
            // see the wires from before the DMA: the snapshot is from before it. Sour's
            // dma_irq_test.)
            self.poll_hold = self.poll_hold.saturating_sub(1);
        } else if self.poll_hold > 0 {
            self.poll_hold -= 1;
        } else {
            self.take_snapshot();
        }
    }

    fn take_snapshot(&mut self) {
        let (n, i) = self.interrupt_lines();
        self.poll_nmi = n;
        self.poll_irq = i;
    }

    /// The NMI and IRQ wires as the CPU sees them right now: a flag set less than
    /// `SIGNAL_DELAY` master cycles ago hasn't reached the CPU yet.
    fn interrupt_lines(&self) -> (bool, bool) {
        (self.timing.nmi_request && self.master_clock >= self.nmi_flag_at + SIGNAL_DELAY,
         self.irq_flag && self.master_clock >= self.irq_flag_at + SIGNAL_DELAY)
    }

    /// Time that passes during DMA (the CPU is paused).
    pub(crate) fn dma_tick(&mut self, cycles: u64) {
        self.add_clock(cycles);
    }

    /// Tests: change a byte of the cartridge ROM (LoROM address in bank $00).
    #[cfg(test)]
    pub(crate) fn rom_patch(&mut self, addr: u16, value: u8) {
        self.cart.rom[(addr & 0x7fff) as usize] = value;
    }

    pub(crate) fn is_wram(&self, addr: u32) -> bool {
        let bank = (addr >> 16) as u8;
        bank & 0xfe == 0x7e || (bank & 0x40 == 0 && (addr as u16) < 0x2000)
    }

    /// Look at memory without side effects (for traces and debuggers).
    /// I/O registers just show 0, since reading some of them changes things.
    pub fn peek(&self, addr: u32) -> u8 {
        let bank = (addr >> 16) as u8;
        let a = addr as u16;
        if bank & 0xfe == 0x7e { return self.wram[(addr & 0x1ffff) as usize]; }
        if bank & 0x40 == 0 && a < 0x2000 { return self.wram[a as usize]; }
        if bank & 0x40 == 0 && (0x2000..0x6000).contains(&a) { return 0; }
        self.cart.read(bank, a).unwrap_or(0)
    }

    /// Read whatever answers at this address. None = nothing did (open bus).
    pub fn read_byte(&mut self, addr: u32) -> Option<u8> {
        let bank = (addr >> 16) as u8;
        let a = addr as u16;
        if bank & 0xfe == 0x7e {
            return Some(self.wram[(addr & 0x1ffff) as usize]);
        }
        if bank & 0x40 == 0 {
            match a {
                0x0000..=0x1fff => return Some(self.wram[a as usize]),
                0x2100..=0x21ff => return self.b_bus_read(a as u8),
                // Serial joypad ports. $4016 bits 2-7 are open bus; $4017 bits 2-4 are
                // wired to ground (read as 1) and bits 5-7 are open bus.
                0x4016 => return Some((self.mdr & 0xfc) | self.joy.read_port(0)),
                0x4017 => return Some((self.mdr & 0xe0) | 0x1c | self.joy.read_port(1)),
                0x4200..=0x421f => return self.io_read(a),
                0x4300..=0x437f => return self.dma[((a >> 4) & 7) as usize].read(a & 0xf),
                // Nothing on the console here, but a cartridge chip may have registers here.
                0x2000..=0x5fff => return self.cart.cpu_read(bank, a, self.master_clock),
                _ => {}
            }
        }
        self.cart.cpu_read(bank, a, self.master_clock)
    }

    /// Write to whatever answers at this address.
    pub fn write_byte(&mut self, addr: u32, value: u8) {
        let bank = (addr >> 16) as u8;
        let a = addr as u16;
        if bank & 0xfe == 0x7e {
            self.wram[(addr & 0x1ffff) as usize] = value;
            return;
        }
        if bank & 0x40 == 0 {
            match a {
                0x0000..=0x1fff => { self.wram[a as usize] = value; return; }
                0x2100..=0x21ff => { self.b_bus_write(a as u8, value); return; }
                0x4016 => { self.joy.write_strobe(value); return; }
                0x4200..=0x421f => { self.io_write(a, value); return; }
                0x4300..=0x437f => { self.dma[((a >> 4) & 7) as usize].write(a & 0xf, value); return; }
                0x2000..=0x5fff => { self.cart.cpu_write(bank, a, value, self.master_clock); return; }
                _ => {}
            }
        }
        self.cart.cpu_write(bank, a, value, self.master_clock);
    }

    // ---------- the B-bus ($2100-$21FF) ----------

    pub(crate) fn b_bus_read(&mut self, reg: u8) -> Option<u8> {
        match reg {
            // $2137: reading it latches the H/V counters (the value itself is open bus).
            0x37 => { self.latch_counters(); None }
            0x00..=0x3f => { self.ppu_catch_up(); self.ppu.read(reg) }
            0x40..=0x7f => {
                // The sound ports. Catch the sound computer up to "now" first.
                self.apu.run_until(self.master_clock);
                Some(self.apu.read_port(reg as usize & 3))
            }
            0x80 => {
                // WMDATA: read WRAM through the port, then move to the next byte.
                let v = self.wram[self.wram_port_addr as usize];
                self.wram_port_addr = (self.wram_port_addr + 1) & 0x1ffff;
                Some(v)
            }
            _ => None,
        }
    }

    pub(crate) fn b_bus_write(&mut self, reg: u8, value: u8) {
        if self.log_b_bus { self.b_bus_log.push((reg, value)); }
        match reg {
            0x00..=0x3f => { self.ppu_catch_up(); self.ppu.write(reg, value) }
            0x40..=0x7f => {
                self.apu.run_until(self.master_clock);
                self.apu.write_port(reg as usize & 3, value);
            }
            0x80 => {
                self.wram[self.wram_port_addr as usize] = value;
                self.wram_port_addr = (self.wram_port_addr + 1) & 0x1ffff;
            }
            // WMADDL/M/H: set the WRAM port address, one byte at a time.
            0x81 => self.wram_port_addr = (self.wram_port_addr & 0x1ff00) | value as u32,
            0x82 => self.wram_port_addr = (self.wram_port_addr & 0x100ff) | (value as u32) << 8,
            0x83 => self.wram_port_addr = (self.wram_port_addr & 0x0ffff) | ((value as u32 & 1) << 16),
            _ => {}
        }
    }

    // ---------- CPU I/O registers ($4200-$421F) ----------

    fn io_read(&mut self, a: u16) -> Option<u8> {
        Some(match a {
            0x4210 => {
                // RDNMI: bit 7 = NMI flag (reading clears it), bits 0-3 = CPU version (2).
                let v = (self.nmi_flag as u8) << 7 | (self.mdr & 0x70) | 0x02;
                // (A flag set in the last 4 master cycles survives the read: byuu's notes.)
                if self.master_clock >= self.nmi_flag_at + SIGNAL_DELAY {
                    self.nmi_flag = false;
                    self.update_nmi_line();
                }
                v
            }
            0x4211 => {
                // TIMEUP: bit 7 = timer IRQ flag (reading clears it).
                let v = (self.irq_flag as u8) << 7 | (self.mdr & 0x7f);
                if self.master_clock >= self.irq_flag_at + SIGNAL_DELAY { self.irq_flag = false; }
                v
            }
            0x4212 => {
                // HVBJOY: bit 7 = vblank, bit 6 = hblank, bit 0 = auto joypad read busy.
                (self.in_vblank as u8) << 7
                    | (self.in_hblank() as u8) << 6
                    | (self.mdr & 0x3e)
                    | self.joy.auto_busy(self.master_clock) as u8
            }
            0x4213 => self.wrio, // RDIO: nothing plugged in, so the pins read what WRIO drives
            0x4214 => self.alu.rddiv as u8,
            0x4215 => (self.alu.rddiv >> 8) as u8,
            0x4216 => self.alu.rdmpy as u8,
            0x4217 => (self.alu.rdmpy >> 8) as u8,
            0x4218..=0x421f => {
                let pad = self.joy.auto_value(((a - 0x4218) / 2) as usize, self.master_clock);
                if a & 1 == 0 { pad as u8 } else { (pad >> 8) as u8 }
            }
            _ => return None, // $4200-$420F are write-only
        })
    }

    fn io_write(&mut self, a: u16, value: u8) {
        match a {
            0x4200 => {
                self.nmitimen = value;
                // Turning the timer IRQ off also clears its flag.
                if value & 0x30 == 0 { self.irq_flag = false; }
                // Turning NMIs on during vblank (flag still set) fires one right away.
                self.update_nmi_line();
            }
            0x4201 => {
                // Bit 7 going from 1 to 0 latches the H/V counters (like reading $2137).
                if self.wrio & 0x80 != 0 && value & 0x80 == 0 {
                    self.latch_counters();
                }
                self.wrio = value;
                self.joy.set_port2_iobit(value & 0x80 != 0);
            }
            0x4202 => self.alu.wrmpya = value,
            0x4203 => self.alu.start_multiply(value),
            0x4204 => self.alu.wrdiv = (self.alu.wrdiv & 0xff00) | value as u16,
            0x4205 => self.alu.wrdiv = (self.alu.wrdiv & 0x00ff) | (value as u16) << 8,
            0x4206 => self.alu.start_divide(value),
            0x4207 => self.htime = (self.htime & 0x100) | value as u16,
            0x4208 => self.htime = (self.htime & 0x0ff) | ((value as u16 & 1) << 8),
            0x4209 => self.vtime = (self.vtime & 0x100) | value as u16,
            0x420a => self.vtime = (self.vtime & 0x0ff) | ((value as u16 & 1) << 8),
            0x420b => self.run_general_dma(value),
            0x420c => self.hdma_enable = value,
            0x420d => self.fast_rom = value & 1 != 0,
            _ => {}
        }
    }
}

/// The CPU's view of the bus: every access costs time based on the address.
impl cpu::Bus for Bus {
    // The multiply/divide unit does one step per CPU cycle. A read sees the answer as it
    // was BEFORE this cycle's step; a write to start a new one comes AFTER the step. So a
    // multiply started by a write and read n cycles later has done n steps (blargg's
    // mul_timing/div_timing, checked on a real SNES).
    fn read(&mut self, addr: u32) -> u8 {
        let c = self.access_cycles(addr);
        self.cpu_cycle_start(c);
        self.add_clock(c - READ_BEFORE_END);
        let v = self.read_byte(addr).unwrap_or(self.mdr);
        self.add_clock(READ_BEFORE_END);
        self.mdr = v;
        self.alu.step();
        v
    }
    fn write(&mut self, addr: u32, value: u8) {
        self.cpu_tick(self.access_cycles(addr));
        self.alu.step();
        // The interrupt check for the NEXT cycle happens before this write lands, so a
        // write that sets off an interrupt (like turning on NMI in $4200 during vblank)
        // is seen one cycle later (byuu's test_nmi test 27, from a real SNES).
        if self.poll_hold == 0 {
            (self.pending_nmi, self.pending_irq) = self.interrupt_lines();
            self.snapshot_taken = true;
        }
        self.mdr = value;
        self.write_byte(addr, value);
    }
    fn idle(&mut self) {
        self.cpu_tick(6);
        self.alu.step();
    }
    /// Vectors are read like normal, but a cartridge chip (the SA-1) may swap in its own.
    fn read_vector(&mut self, addr: u32) -> u8 {
        let v = cpu::Bus::read(self, addr);
        self.cart.vector_override(addr).unwrap_or(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::Bus as _;

    fn new_bus() -> Bus {
        let mut rom = vec![0u8; 0x8000];
        rom[0x7ffd] = 0x80;
        for (i, b) in rom.iter_mut().enumerate().take(0x7f00) { *b = i as u8; }
        Bus::new(Cart::from_bytes(rom).unwrap())
    }

    #[test]
    fn access_speeds() {
        let mut bus = new_bus();
        assert_eq!(bus.access_cycles(0x00_0000), 8); // WRAM
        assert_eq!(bus.access_cycles(0x00_2100), 6); // PPU
        assert_eq!(bus.access_cycles(0x00_4016), 12); // joypad
        assert_eq!(bus.access_cycles(0x00_4200), 6);
        assert_eq!(bus.access_cycles(0x80_8000), 8);
        assert_eq!(bus.access_cycles(0xc0_0000), 8);
        assert_eq!(bus.access_cycles(0x7e_0000), 8);
        bus.write(0x00_420d, 1); // turn FastROM on
        assert_eq!(bus.access_cycles(0x80_8000), 6);
        assert_eq!(bus.access_cycles(0xc0_0000), 6);
        assert_eq!(bus.access_cycles(0x00_8000), 8); // banks $00-$7F are never fast
        assert_eq!(bus.access_cycles(0x40_0000), 8);
    }

    #[test]
    fn cpu_accesses_cost_master_cycles() {
        let mut bus = new_bus();
        bus.read(0x7e_0000);
        bus.idle();
        bus.read(0x00_2140);
        bus.read(0x00_4017);
        assert_eq!(bus.master_clock, 8 + 6 + 6 + 12);
    }

    #[test]
    fn wram_mirrors_and_port() {
        let mut bus = new_bus();
        bus.write(0x7e_0123, 0x42);
        assert_eq!(bus.read(0x00_0123), 0x42);
        assert_eq!(bus.read(0x80_0123), 0x42);
        // Port: set the address to $1_0000 and write through $2180.
        bus.write(0x00_2181, 0x00);
        bus.write(0x00_2182, 0x00);
        bus.write(0x00_2183, 0x01);
        bus.write(0x00_2180, 0xaa);
        bus.write(0x00_2180, 0xbb);
        assert_eq!(bus.read(0x7f_0000), 0xaa);
        assert_eq!(bus.read(0x7f_0001), 0xbb);
        bus.write(0x00_2181, 0x00);
        bus.write(0x00_2182, 0x00);
        bus.write(0x00_2183, 0x01);
        assert_eq!(bus.read(0x00_2180), 0xaa);
        assert_eq!(bus.read(0x00_2180), 0xbb);
        // the address wraps at 128 KB
        bus.write(0x00_2181, 0xff);
        bus.write(0x00_2182, 0xff);
        bus.write(0x00_2180, 0x77);
        assert_eq!(bus.wram_port_addr, 0);
        assert_eq!(bus.wram[0x1ffff], 0x77);
    }

    #[test]
    fn open_bus() {
        let mut bus = new_bus();
        let v = bus.read(0x00_8005); // ROM byte 5
        assert_eq!(v, 5);
        assert_eq!(bus.read(0x00_4200), 5, "write-only register reads open bus");
        assert_eq!(bus.read(0x00_2000), 5, "nothing lives at $2000, so it's open bus too");
    }

    #[test]
    fn rdnmi_and_timeup_clear_on_read() {
        let mut bus = new_bus();
        bus.mdr = 0;
        // The flag goes up right now. The first read grabs its byte 2 cycles later (6-cycle
        // I/O read, 4 before the end): that's too soon to clear it, so it's still there
        // next time. The second read clears it.
        bus.nmi_flag = true;
        bus.nmi_flag_at = bus.master_clock;
        assert_eq!(bus.read(0x00_4210) & 0x8f, 0x82);
        assert_eq!(bus.read(0x00_4210) & 0x8f, 0x82);
        assert_eq!(bus.read(0x00_4210) & 0x8f, 0x02);
        bus.irq_flag = true;
        bus.irq_flag_at = bus.master_clock;
        assert_eq!(bus.read(0x00_4211) & 0x80, 0x80);
        assert_eq!(bus.read(0x00_4211) & 0x80, 0x80);
        assert_eq!(bus.read(0x00_4211) & 0x80, 0x00);
    }

    /// The multiplier through the real registers, read after the number of CPU cycles a
    /// real program would take (a store finishes, then LDA $4216 takes 4 more cycles).
    #[test]
    fn multiplier_registers_and_timing() {
        let mut bus = new_bus();
        bus.write(0x00_4202, 200);
        bus.write(0x00_4203, 150);
        // Too early: 4 idle cycles = 4 of the 8 steps (a read sees the answer from before
        // its own cycle's step). So far only the low 4 bits of 200 (%1100_1000 -> %1000 = 8)
        // have been used: 8 x 150 = 1200 = $04B0.
        for _ in 0..4 { bus.idle(); }
        assert_eq!(bus.read(0x00_4216), 0xb0);
        // That read was step 5; 3 more cycles and all 8 are done.
        for _ in 0..3 { bus.idle(); }
        let lo = bus.read(0x00_4216) as u16;
        let hi = bus.read(0x00_4217) as u16;
        assert_eq!(hi << 8 | lo, 30000);
        assert_eq!(bus.read(0x00_4214), 150);
    }

    #[test]
    fn divider_registers_and_timing() {
        let mut bus = new_bus();
        bus.write(0x00_4204, 0x39); // 12345 = $3039
        bus.write(0x00_4205, 0x30);
        bus.write(0x00_4206, 100);
        // The divider takes 16 steps, one per cycle.
        for _ in 0..16 { bus.idle(); }
        let q = bus.read(0x00_4214) as u16 | (bus.read(0x00_4215) as u16) << 8;
        let r = bus.read(0x00_4216) as u16 | (bus.read(0x00_4217) as u16) << 8;
        assert_eq!((q, r), (123, 45));
    }

    #[test]
    fn dma_registers_read_back() {
        let mut bus = new_bus();
        for reg in 0..16u32 {
            bus.write(0x00_4350 + reg, 0x10 + reg as u8);
        }
        assert_eq!(bus.read(0x00_4350), 0x10);
        assert_eq!(bus.read(0x00_435a), 0x1a);
        assert_eq!(bus.read(0x00_435b), 0x1f, "$43xB and $43xF are the same byte");
        bus.mdr = 0x99;
        assert_eq!(bus.read(0x00_435c), 0x99, "$43xC-E are open bus");
    }

    #[test]
    fn general_dma_from_cpu_write() {
        let mut bus = new_bus();
        bus.log_b_bus = true;
        // channel 1: ROM $00:8010, 4 bytes, pattern 1 -> $2118/$2119
        for (reg, v) in [(0x0, 0x01), (0x1, 0x18), (0x2, 0x10), (0x3, 0x80), (0x4, 0x00), (0x5, 4), (0x6, 0)] {
            bus.write(0x00_4310 + reg, v);
        }
        bus.write(0x00_420b, 0x02);
        assert_eq!(bus.b_bus_log, vec![(0x18, 0x10), (0x19, 0x11), (0x18, 0x12), (0x19, 0x13)]);
    }
}

// Save states (src/state.rs): everything on the CPU's bus.
impl crate::state::Save for Bus {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, wram, wram_port_addr, mdr, master_clock, nmitimen, wrio, htime, vtime,
            fast_rom, hdma_enable, nmi_flag, irq_flag, in_vblank, poll_nmi, poll_irq, poll_hold,
            irq_flag_at, nmi_flag_at, pending_nmi, pending_irq, snapshot_taken,
            hdma_init_waiting, hdma_line_waiting, hdma_armed);
        s.sub("cart", &mut self.cart);
        s.sub("alu", &mut self.alu);
        s.subs("dma", &mut self.dma);
        s.sub("timing", &mut self.timing);
        s.sub("ppu", &mut self.ppu);
        s.sub("joy", &mut self.joy);
        s.sub("apu", &mut self.apu);
    }
}
