//! The SA-1 ("Super Accelerator"): a second 65816 CPU inside the cartridge, running at
//! 10.74 MHz (about 3 times faster than the SNES's own CPU).
//!
//! Games like Super Mario RPG, Kirby Super Star, Kirby's Dream Land 3 and PGA Tour 96 use it to
//! do the heavy work while the SNES CPU looks after the picture and sound. Besides the CPU
//! (the same 65816 code as the main CPU, in src/cpu.rs, just plugged into a different bus)
//! the chip has:
//! - 2 KB of fast "I-RAM" both CPUs can use, and the cartridge's "BW-RAM" (backup/work RAM).
//! - A "Super MMC" that can show any 1 MB piece of an up-to-8 MB ROM in four windows.
//! - Messages and interrupts the two CPUs send each other, and an H/V timer.
//! - A math unit (multiply, divide, multiply-and-add), a bit-stream reader, and DMA that
//!   copies memory or turns bitmaps into SNES tiles ("character conversion").
//!
//! Written from the nocash "fullsnes" document.

use crate::cart::mirror;
use crate::cpu::{self, Cpu};

/// What part of the cartridge an access touches. The two CPUs share these, and when both
/// want the same one at the same moment, the SA-1 has to wait.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Region {
    Rom,
    Bwram,
    Iram,
    Io,
    #[default]
    None,
}

/// Everything in the SA-1 except its CPU.
pub struct Sa1Io {
    /// The 2 KB of on-chip RAM.
    pub iram: [u8; 0x800],

    // ----- control and interrupts -----
    /// $2200 CCNT (SNES -> SA-1): message, NMI, reset, wait, IRQ.
    pub ccnt: u8,
    /// $2201 SIE: which SA-1 -> SNES interrupts are on.
    pub sie: u8,
    /// Bits 5 and 7 of $2300 SFR: the SNES's interrupt flags (character DMA, SA-1 IRQ).
    pub snes_flags: u8,
    /// $2209 SCNT (SA-1 -> SNES): message, vector choices, IRQ.
    pub scnt: u8,
    /// $220A CIE: which interrupts the SA-1 CPU takes.
    pub cie: u8,
    /// Bits 4-7 of $2301 CFR: the SA-1's interrupt flags (SNES NMI, DMA, timer, SNES IRQ).
    pub sa1_flags: u8,
    /// Vectors: SA-1 reset/NMI/IRQ, and the SNES's optional NMI/IRQ.
    pub crv: u16,
    pub cnv: u16,
    pub civ: u16,
    pub snv: u16,
    pub siv: u16,
    /// The SNES let go of the reset bit: the SA-1 CPU starts from CRV.
    reset_pending: bool,
    /// The SNES sent an NMI.
    nmi_pending: bool,

    // ----- timer -----
    /// $2210 TMC: bit 0 = H match, bit 1 = V match, bit 7 = one long "linear" counter.
    pub tmc: u8,
    /// $2212-$2215: the H and V positions where the timer IRQ fires.
    pub hcnt: u16,
    pub vcnt: u16,
    pub h: u16,
    pub v: u16,
    latched_h: u16,
    latched_v: u16,
    /// Master clock the timer has counted up to (one count per 4 master clocks).
    timer_clock: u64,
    pub pal: bool,

    // ----- memory mapping -----
    /// $2220-$2223: which 1 MB of ROM shows in each of the four windows.
    pub mmc: [u8; 4],
    /// $2224 BMAPS / $2225 BMAP: which 8 KB of BW-RAM shows at $6000-$7FFF (SNES / SA-1).
    pub bmaps: u8,
    pub bmap: u8,
    /// $2226 SBWE / $2227 CBWE: BW-RAM writes allowed (SNES / SA-1).
    pub sbwe: u8,
    pub cbwe: u8,
    /// $2228 BWPA: the start of BW-RAM that stays write-protected (256 << n bytes).
    pub bwpa: u8,
    /// $2229 SIWP / $222A CIWP: which 256-byte pieces of I-RAM can be written (SNES / SA-1).
    pub siwp: u8,
    pub ciwp: u8,
    /// $223F BBF: the bitmap view of BW-RAM ($60-$6F) uses 2 bits per pixel (else 4).
    pub bbf: u8,

    // ----- DMA -----
    pub dcnt: u8,
    pub cdma: u8,
    pub sda: u32,
    pub dda: u32,
    pub dtc: u16,
    /// $2240-$224F: two rows of 8 pixels for character conversion type 2.
    pub brf: [u8; 16],
    /// Character conversion type 1 is running (the SNES reads tiles out of BW-RAM).
    pub cc1_active: bool,
    /// Character conversion type 2: which row of the tile, and which of the two tiles.
    cc2_row: u32,
    cc2_tile: u32,
    /// A normal DMA finishes (and raises its IRQ) at this master clock.
    dma_done_at: Option<u64>,

    // ----- math -----
    pub mcnt: u8,
    pub ma: u16,
    pub mb: u16,
    /// The result: up to 40 bits.
    pub mr: u64,
    pub overflow: bool,
    /// The math unit takes a moment: 5 SA-1 cycles to multiply or divide, 6 to multiply
    /// and add (fullsnes). Until master clock `math_done_at`, reading the result still
    /// gives the old one (`mr_before`).
    math_done_at: u64,
    mr_before: u64,

    // ----- bit stream reader -----
    pub vbd: u8,
    pub vda: u32,
    vbit: u32,

    // ----- time -----
    /// The SA-1's own clock, in master clocks (one SA-1 cycle = 2 master clocks).
    pub clock: u64,
    /// The SNES is using this part of the cartridge until this master clock.
    pub snes_busy: (Region, u64),
    /// The last byte on the SA-1's data bus (for open bus).
    mdr: u8,
}

pub struct Sa1 {
    pub cpu: Cpu,
    pub io: Sa1Io,
}

/// The SA-1 CPU's view of the cartridge.
struct Sa1Bus<'a> {
    io: &'a mut Sa1Io,
    rom: &'a [u8],
    bwram: &'a mut [u8],
}

impl Sa1 {
    pub fn new(pal: bool) -> Sa1 {
        let mut sa1 = Sa1 { cpu: Cpu::new(), io: Sa1Io::new(pal) };
        sa1.cpu.stopped = true;
        sa1
    }

    /// The console's reset button resets the SA-1 too (and holds its CPU in reset again).
    pub fn reset(&mut self) {
        let iram = self.io.iram;
        let clock = self.io.clock;
        self.io = Sa1Io::new(self.io.pal);
        self.io.iram = iram;
        self.io.clock = clock;
        self.io.timer_clock = clock;
    }

    /// Run the SA-1 until master clock `now`.
    pub fn run_until(&mut self, rom: &[u8], bwram: &mut [u8], now: u64) {
        while self.io.clock < now {
            if let Some(t) = self.io.dma_done_at
                && self.io.clock >= t {
                self.io.dma_done_at = None;
                self.io.sa1_flags |= 0x20;
            }
            // Reset (bit 5) or wait (bit 6) from the SNES: the CPU is frozen.
            if self.io.ccnt & 0x60 != 0 {
                self.io.clock = now;
                self.io.advance_timer(now);
                if self.io.dma_done_at.is_some_and(|t| t <= now) {
                    self.io.dma_done_at = None;
                    self.io.sa1_flags |= 0x20;
                }
                break;
            }
            let mut bus = Sa1Bus { io: &mut self.io, rom, bwram };
            if bus.io.reset_pending {
                bus.io.reset_pending = false;
                self.cpu.stopped = false;
                self.cpu.waiting = false;
                self.cpu.nmi_pending = false;
                self.cpu.reset(&mut bus);
                continue;
            }
            if bus.io.nmi_pending {
                bus.io.nmi_pending = false;
                self.cpu.nmi_pending = true;
            }
            self.cpu.irq_line = bus.io.sa1_irq();
            self.cpu.step(&mut bus);
            let t = self.io.clock;
            self.io.advance_timer(t);
        }
    }

    /// Is the SA-1 pulling the SNES's IRQ wire?
    pub fn snes_irq(&self) -> bool { self.io.snes_flags & self.io.sie & 0xa0 != 0 }

    /// The SNES reads one of its interrupt vectors: the SA-1 can swap in its own.
    pub fn snes_vector(&self, addr: u16) -> Option<u8> {
        match addr {
            0xffea | 0xffeb if self.io.scnt & 0x10 != 0 => Some((self.io.snv >> ((addr & 1) * 8)) as u8),
            0xffee | 0xffef if self.io.scnt & 0x40 != 0 => Some((self.io.siv >> ((addr & 1) * 8)) as u8),
            _ => None,
        }
    }

    /// Which part of the cartridge the SNES touches at this address.
    pub fn snes_region(bank: u8, addr: u16) -> Region {
        if bank & 0x40 == 0 {
            match addr {
                0x2200..=0x23ff => Region::Io,
                0x3000..=0x37ff => Region::Iram,
                0x6000..=0x7fff => Region::Bwram,
                0x8000..=0xffff => Region::Rom,
                _ => Region::None,
            }
        } else if (0x40..=0x4f).contains(&bank) {
            Region::Bwram
        } else if bank >= 0xc0 {
            Region::Rom
        } else {
            Region::None
        }
    }

    /// The SNES reads from the cartridge.
    pub fn snes_read(&mut self, rom: &[u8], bwram: &[u8], bank: u8, addr: u16) -> Option<u8> {
        let io = &mut self.io;
        match Self::snes_region(bank, addr) {
            Region::Io => io.snes_io_read(addr),
            Region::Iram => Some(io.iram[addr as usize & 0x7ff]),
            Region::Rom => io.rom_offset(bank, addr).map(|o| rom[mirror(o, rom.len())]),
            Region::Bwram => {
                if bwram.is_empty() { return None; }
                if addr < 0x8000 && bank & 0x40 == 0 {
                    let o = (io.bmaps as usize & 0x1f) * 0x2000 + (addr as usize - 0x6000);
                    Some(bwram[mirror(o, bwram.len())])
                } else {
                    let o = ((bank as usize & 0x0f) << 16) | addr as usize;
                    if io.cc1_active { return Some(io.cc1_byte(bwram, o as u32)); }
                    Some(bwram[mirror(o, bwram.len())])
                }
            }
            Region::None => None,
        }
    }

    /// The SNES writes to the cartridge.
    pub fn snes_write(&mut self, rom: &[u8], bwram: &mut [u8], bank: u8, addr: u16, value: u8) {
        let io = &mut self.io;
        match Self::snes_region(bank, addr) {
            Region::Io => io.snes_io_write(rom, bwram, addr, value),
            Region::Iram => {
                let o = addr as usize & 0x7ff;
                if io.siwp & (1 << (o >> 8)) != 0 { io.iram[o] = value; }
            }
            Region::Bwram => {
                let o = if addr < 0x8000 && bank & 0x40 == 0 {
                    (io.bmaps as usize & 0x1f) * 0x2000 + (addr as usize - 0x6000)
                } else {
                    ((bank as usize & 0x0f) << 16) | addr as usize
                };
                if !bwram.is_empty() && io.bwram_writable(o, io.sbwe) {
                    let i = mirror(o, bwram.len());
                    bwram[i] = value;
                }
            }
            Region::Rom | Region::None => {}
        }
    }
}

impl Sa1Io {
    fn new(pal: bool) -> Sa1Io {
        Sa1Io {
            iram: [0; 0x800],
            ccnt: 0x20, sie: 0, snes_flags: 0, scnt: 0, cie: 0, sa1_flags: 0,
            crv: 0, cnv: 0, civ: 0, snv: 0, siv: 0,
            reset_pending: false, nmi_pending: false,
            tmc: 0, hcnt: 0, vcnt: 0, h: 0, v: 0, latched_h: 0, latched_v: 0, timer_clock: 0, pal,
            mmc: [0, 1, 2, 3], bmaps: 0, bmap: 0, sbwe: 0, cbwe: 0, bwpa: 0xff, siwp: 0, ciwp: 0, bbf: 0,
            dcnt: 0, cdma: 0, sda: 0, dda: 0, dtc: 0, brf: [0; 16], cc1_active: false, cc2_row: 0, cc2_tile: 0,
            dma_done_at: None,
            mcnt: 0, ma: 0, mb: 0, mr: 0, overflow: false, math_done_at: 0, mr_before: 0,
            vbd: 0, vda: 0, vbit: 0,
            clock: 0, snes_busy: (Region::None, 0), mdr: 0,
        }
    }

    /// The SA-1 CPU's IRQ wire: any interrupt flag that's also turned on.
    fn sa1_irq(&self) -> bool { self.sa1_flags & self.cie & 0xe0 != 0 }

    /// Where a CPU address lands in the ROM, through the Super MMC.
    /// LoROM windows: $00-$1F, $20-$3F, $80-$9F, $A0-$BF (at $8000-$FFFF).
    /// HiROM windows: $C0-$CF, $D0-$DF, $E0-$EF, $F0-$FF.
    pub fn rom_offset(&self, bank: u8, addr: u16) -> Option<usize> {
        if bank & 0x40 == 0 && addr >= 0x8000 {
            let window = ((bank >> 6) & 2 | (bank >> 5) & 1) as usize;
            let reg = self.mmc[window];
            // Unless bit 7 is set, the LoROM windows show the first 4 MB in order.
            let block = if reg & 0x80 != 0 { reg as usize & 7 } else { window };
            Some(block << 20 | (bank as usize & 0x1f) << 15 | (addr as usize & 0x7fff))
        } else if bank >= 0xc0 {
            let reg = self.mmc[(bank as usize >> 4) & 3];
            Some((reg as usize & 7) << 20 | (bank as usize & 0x0f) << 16 | addr as usize)
        } else {
            None
        }
    }

    /// Can this BW-RAM byte be written? The write-enable bit opens all of it; otherwise only
    /// the part after the protected area at the start.
    fn bwram_writable(&self, offset: usize, enable: u8) -> bool {
        enable & 0x80 != 0 || offset >= 0x100 << (self.bwpa & 0x0f)
    }

    // ---------- the timer ----------

    /// Count the timer up to master clock `to` (one count per dot = 4 master clocks).
    fn advance_timer(&mut self, to: u64) {
        while self.timer_clock + 4 <= to {
            self.timer_clock += 4;
            if self.tmc & 0x80 != 0 {
                // Linear mode: one 18-bit counter.
                self.h += 1;
                if self.h > 511 {
                    self.h = 0;
                    self.v = (self.v + 1) & 511;
                }
            } else {
                self.h += 1;
                if self.h > 340 {
                    self.h = 0;
                    self.v += 1;
                    if self.v > if self.pal { 311 } else { 261 } { self.v = 0; }
                }
            }
            let hit = match self.tmc & 3 {
                1 => self.h == self.hcnt,
                2 => self.v == self.vcnt && self.h == 0,
                3 => self.h == self.hcnt && self.v == self.vcnt,
                _ => false,
            };
            if hit { self.sa1_flags |= 0x40; }
        }
    }

    // ---------- registers ----------

    fn snes_io_read(&mut self, addr: u16) -> Option<u8> {
        match addr {
            // SFR: the message from the SA-1, its vector choices, and the SNES's IRQ flags.
            0x2300 => Some((self.scnt & 0x5f) | self.snes_flags),
            _ => None,
        }
    }

    fn sa1_io_read(&mut self, rom: &[u8], addr: u16) -> Option<u8> {
        Some(match addr {
            // CFR: the message from the SNES and the SA-1's interrupt flags.
            0x2301 => (self.ccnt & 0x0f) | self.sa1_flags,
            0x2302 => {
                // Reading the low H byte latches both counters.
                self.latched_h = self.h;
                self.latched_v = self.v;
                self.latched_h as u8
            }
            0x2303 => (self.latched_h >> 8) as u8,
            0x2304 => self.latched_v as u8,
            0x2305 => (self.latched_v >> 8) as u8,
            0x2306..=0x230a => {
                let mr = if self.clock < self.math_done_at { self.mr_before } else { self.mr };
                (mr >> ((addr - 0x2306) * 8)) as u8
            }
            0x230b => (self.overflow as u8) << 7,
            0x230c => self.bit_stream(rom) as u8,
            0x230d => {
                let v = (self.bit_stream(rom) >> 8) as u8;
                // Auto-increment mode moves along after the whole number is read.
                if self.vbd & 0x80 != 0 { self.vbit += self.bit_length(); }
                v
            }
            _ => return None,
        })
    }

    fn snes_io_write(&mut self, rom: &[u8], bwram: &mut [u8], addr: u16, v: u8) {
        match addr {
            0x2200 => {
                let old = self.ccnt;
                self.ccnt = v;
                if v & 0x80 != 0 { self.sa1_flags |= 0x80; }
                if v & 0x10 != 0 {
                    self.sa1_flags |= 0x10;
                    if self.cie & 0x10 != 0 { self.nmi_pending = true; }
                }
                // Letting go of reset starts the SA-1 CPU from its reset vector.
                if old & 0x20 != 0 && v & 0x20 == 0 { self.reset_pending = true; }
            }
            0x2201 => self.sie = v,
            0x2202 => self.snes_flags &= !(v & 0xa0),
            0x2203 => self.crv = (self.crv & 0xff00) | v as u16,
            0x2204 => self.crv = (self.crv & 0x00ff) | (v as u16) << 8,
            0x2205 => self.cnv = (self.cnv & 0xff00) | v as u16,
            0x2206 => self.cnv = (self.cnv & 0x00ff) | (v as u16) << 8,
            0x2207 => self.civ = (self.civ & 0xff00) | v as u16,
            0x2208 => self.civ = (self.civ & 0x00ff) | (v as u16) << 8,
            0x2220..=0x2223 => self.mmc[addr as usize - 0x2220] = v,
            0x2224 => self.bmaps = v,
            0x2226 => self.sbwe = v,
            0x2228 => self.bwpa = v,
            0x2229 => self.siwp = v,
            0x2231..=0x2237 => self.shared_write(rom, bwram, addr, v),
            _ => {}
        }
    }

    fn sa1_io_write(&mut self, rom: &[u8], bwram: &mut [u8], addr: u16, v: u8) {
        match addr {
            0x2209 => {
                self.scnt = v;
                if v & 0x80 != 0 { self.snes_flags |= 0x80; }
            }
            0x220a => self.cie = v,
            0x220b => self.sa1_flags &= !(v & 0xf0),
            0x220c => self.snv = (self.snv & 0xff00) | v as u16,
            0x220d => self.snv = (self.snv & 0x00ff) | (v as u16) << 8,
            0x220e => self.siv = (self.siv & 0xff00) | v as u16,
            0x220f => self.siv = (self.siv & 0x00ff) | (v as u16) << 8,
            0x2210 => self.tmc = v,
            0x2211 => {
                // Restart the timer from 0.
                self.h = 0;
                self.v = 0;
            }
            0x2212 => self.hcnt = (self.hcnt & 0x100) | v as u16,
            0x2213 => self.hcnt = (self.hcnt & 0x0ff) | ((v as u16 & 1) << 8),
            0x2214 => self.vcnt = (self.vcnt & 0x100) | v as u16,
            0x2215 => self.vcnt = (self.vcnt & 0x0ff) | ((v as u16 & 1) << 8),
            0x2225 => self.bmap = v,
            0x2227 => self.cbwe = v,
            0x222a => self.ciwp = v,
            0x2230 => {
                self.dcnt = v;
                if v & 0x80 == 0 { self.cc2_row = 0; self.cc2_tile = 0; }
            }
            0x2231..=0x2237 => self.shared_write(rom, bwram, addr, v),
            0x2238 => self.dtc = (self.dtc & 0xff00) | v as u16,
            0x2239 => self.dtc = (self.dtc & 0x00ff) | (v as u16) << 8,
            0x223f => self.bbf = v,
            0x2240..=0x224f => {
                let i = addr as usize - 0x2240;
                self.brf[i] = v;
                // Finishing a row of 8 pixels converts it (character conversion type 2).
                if i & 7 == 7 && self.dcnt & 0xb0 == 0xa0 { self.cc2_row_done(i >> 3); }
            }
            0x2250 => {
                self.mcnt = v & 3;
                // Picking the multiply-and-add mode clears the running total.
                if v & 2 != 0 { self.mr = 0; self.overflow = false; }
            }
            0x2251 => self.ma = (self.ma & 0xff00) | v as u16,
            0x2252 => self.ma = (self.ma & 0x00ff) | (v as u16) << 8,
            0x2253 => self.mb = (self.mb & 0xff00) | v as u16,
            0x2254 => {
                self.mb = (self.mb & 0x00ff) | (v as u16) << 8;
                self.do_math();
            }
            0x2258 => {
                self.vbd = v;
                // Writing VBD moves the bit reader along (that's how "fixed mode" steps).
                self.vbit += self.bit_length();
            }
            0x2259 => self.vda = (self.vda & 0xffff00) | v as u32,
            0x225a => self.vda = (self.vda & 0xff00ff) | (v as u32) << 8,
            0x225b => {
                self.vda = (self.vda & 0x00ffff) | (v as u32) << 16;
                self.vbit = 0;
            }
            _ => {}
        }
    }

    /// Registers both CPUs can write: the DMA settings.
    fn shared_write(&mut self, rom: &[u8], bwram: &mut [u8], addr: u16, v: u8) {
        match addr {
            0x2231 => {
                self.cdma = v;
                if v & 0x80 != 0 { self.cc1_active = false; }
            }
            0x2232 => self.sda = (self.sda & 0xffff00) | v as u32,
            0x2233 => self.sda = (self.sda & 0xff00ff) | (v as u32) << 8,
            0x2234 => self.sda = (self.sda & 0x00ffff) | (v as u32) << 16,
            0x2235 => self.dda = (self.dda & 0xffff00) | v as u32,
            0x2236 => {
                self.dda = (self.dda & 0xff00ff) | (v as u32) << 8;
                // Going to I-RAM, writing the middle byte starts the DMA. (Character
                // conversion type 1 may start without the enable bit, says fullsnes.)
                if self.dcnt & 0x20 != 0 {
                    if self.dcnt & 0x90 != 0 { self.start_char_conversion(); }
                } else if self.dcnt & 0x84 == 0x80 {
                    self.normal_dma(rom, bwram);
                }
            }
            0x2237 => {
                self.dda = (self.dda & 0x00ffff) | (v as u32) << 16;
                // Going to BW-RAM, writing the top byte starts it.
                if self.dcnt & 0xa4 == 0x84 { self.normal_dma(rom, bwram); }
            }
            _ => {}
        }
    }

    // ---------- math ----------

    fn do_math(&mut self) {
        // (an SA-1 cycle is 2 master clocks)
        if self.clock >= self.math_done_at { self.mr_before = self.mr; }
        self.math_done_at = self.clock + if self.mcnt & 2 != 0 { 6 * 2 } else { 5 * 2 };
        let a = self.ma as i16 as i64;
        let b = self.mb as i16 as i64;
        match self.mcnt & 3 {
            0 => {
                self.mr = (a * b) as u64 & 0xff_ffff_ffff;
                self.mb = 0;
            }
            1 => {
                // Signed number divided by an unsigned one. The remainder is never negative.
                let divisor = self.mb as i32;
                if divisor == 0 {
                    self.mr = 0;
                } else {
                    let dividend = self.ma as i16 as i32;
                    let q = dividend.div_euclid(divisor);
                    let r = dividend.rem_euclid(divisor);
                    self.mr = (r as u16 as u64) << 16 | q as u16 as u64;
                }
                self.ma = 0;
                self.mb = 0;
            }
            2 => {
                // Multiply and add to a 40-bit running total.
                let total = ((self.mr << 24) as i64 >> 24) + a * b;
                if !(-(1i64 << 39)..(1i64 << 39)).contains(&total) { self.overflow = true; }
                self.mr = total as u64 & 0xff_ffff_ffff;
                self.mb = 0;
            }
            _ => {}
        }
    }

    // ---------- the bit stream reader ----------

    /// How many bits each step of the bit reader moves (1-16).
    fn bit_length(&self) -> u32 {
        match self.vbd & 0x0f { 0 => 16, n => n as u32 }
    }

    /// The next 16 bits of the stream, starting at the reader's bit position.
    fn bit_stream(&self, rom: &[u8]) -> u16 {
        let at = self.vda + (self.vbit >> 3);
        let mut word = 0u32;
        for i in 0..3 {
            let a = at + i;
            let o = self.rom_offset((a >> 16) as u8, a as u16).unwrap_or(a as usize);
            word |= (rom[mirror(o, rom.len())] as u32) << (i * 8);
        }
        (word >> (self.vbit & 7)) as u16
    }

    // ---------- DMA ----------

    /// Normal DMA: copy DTC bytes inside the cartridge (ROM/BW-RAM/I-RAM -> I-RAM/BW-RAM).
    fn normal_dma(&mut self, rom: &[u8], bwram: &mut [u8]) {
        let to_bwram = self.dcnt & 0x04 != 0;
        let from = self.dcnt & 3;
        for i in 0..self.dtc as u32 {
            let s = self.sda.wrapping_add(i);
            let byte = match from {
                0 => {
                    let o = self.rom_offset((s >> 16) as u8, s as u16).unwrap_or(s as usize);
                    rom[mirror(o, rom.len())]
                }
                1 if !bwram.is_empty() => bwram[mirror(s as usize & 0x3ffff, bwram.len())],
                2 => self.iram[s as usize & 0x7ff],
                _ => 0,
            };
            let d = self.dda.wrapping_add(i);
            if to_bwram {
                if !bwram.is_empty() {
                    let n = bwram.len();
                    bwram[mirror(d as usize & 0x3ffff, n)] = byte;
                }
            } else {
                self.iram[d as usize & 0x7ff] = byte;
            }
        }
        // ROM to I-RAM runs at 10.74 MHz (2 master clocks a byte); the others at half that.
        let per_byte = if from == 0 && !to_bwram { 2 } else { 4 };
        self.dma_done_at = Some(self.clock + per_byte * self.dtc as u64);
    }

    /// Bits per pixel for character conversion: 8, 4 or 2.
    fn cc_bpp(&self) -> u32 {
        match self.cdma & 3 { 0 => 8, 1 => 4, _ => 2 }
    }

    fn start_char_conversion(&mut self) {
        if self.dcnt & 0x10 != 0 {
            // Type 1: the SNES can now read tiles straight out of BW-RAM. Tell it with an IRQ.
            self.cc1_active = true;
            self.snes_flags |= 0x20;
        } else {
            // Type 2: start at the first row of the first tile.
            self.cc2_row = 0;
            self.cc2_tile = 0;
        }
    }

    /// Store one row of a tile (bit planes) into I-RAM.
    fn store_tile_row(&mut self, tile: u32, row: u32, pixels: &[u8; 8]) {
        let bpp = self.cc_bpp();
        let base = (self.dda & 0x7ff) + tile * 8 * bpp + row * 2;
        for p in 0..bpp {
            let mut bits = 0u8;
            for (x, &c) in pixels.iter().enumerate() {
                if (c >> p) & 1 != 0 { bits |= 0x80 >> x; }
            }
            self.iram[((base + (p >> 1) * 16 + (p & 1)) & 0x7ff) as usize] = bits;
        }
    }

    /// Character conversion type 2: a row of 8 pixels was written to BRF.
    fn cc2_row_done(&mut self, half: usize) {
        let mut pixels = [0u8; 8];
        pixels.copy_from_slice(&self.brf[half * 8..half * 8 + 8]);
        let (tile, row) = (self.cc2_tile, self.cc2_row);
        self.store_tile_row(tile, row, &pixels);
        self.cc2_row += 1;
        if self.cc2_row == 8 {
            self.cc2_row = 0;
            self.cc2_tile ^= 1;
        }
    }

    /// Character conversion type 1: the SNES reads byte `offset` of BW-RAM, and gets the
    /// matching byte of the tiles made from the packed-pixel bitmap that starts at SDA.
    fn cc1_byte(&mut self, bwram: &[u8], offset: u32) -> u8 {
        let bpp = self.cc_bpp();
        let tile_bytes = 8 * bpp;
        let across = 1u32 << ((self.cdma >> 2) & 7).min(5);
        let rel = offset.wrapping_sub(self.sda & 0x3ffff) & 0x3ffff;
        let tile = rel / tile_bytes;
        let in_tile = rel % tile_bytes;
        let (row, plane) = ((in_tile >> 1) & 7, (in_tile & 1) | (in_tile >> 4) << 1);
        let (tx, ty) = (tile % across, tile / across);
        let y = ty * 8 + row;
        let mut pixels = [0u8; 8];
        for (x, px) in pixels.iter_mut().enumerate() {
            // Packed pixels: the leftmost pixel is in the low bits of each byte.
            let pixel_index = y * across * 8 + tx * 8 + x as u32;
            let bit = pixel_index * bpp;
            let byte_at = (self.sda & 0x3ffff) + bit / 8;
            let byte = bwram[mirror(byte_at as usize, bwram.len())];
            *px = (byte >> (bit % 8)) & ((1u16 << bpp) - 1) as u8;
        }
        // Also keep the I-RAM buffer filled, like the chip does.
        if in_tile == 0 || in_tile & 0xf == 0 {
            self.store_tile_row(tile & 1, row, &pixels);
        }
        let mut bits = 0u8;
        for (x, &c) in pixels.iter().enumerate() {
            if (c >> plane) & 1 != 0 { bits |= 0x80 >> x; }
        }
        bits
    }
}

impl Sa1Bus<'_> {
    /// Where an SA-1 CPU address goes.
    fn region(&self, addr: u32) -> Region {
        let bank = (addr >> 16) as u8;
        let a = addr as u16;
        if bank & 0x40 == 0 {
            match a {
                0x0000..=0x07ff | 0x3000..=0x37ff => Region::Iram,
                0x2200..=0x23ff => Region::Io,
                0x6000..=0x7fff => Region::Bwram,
                0x8000..=0xffff => Region::Rom,
                _ => Region::None,
            }
        } else {
            match bank {
                0x40..=0x4f | 0x60..=0x6f => Region::Bwram,
                0xc0..=0xff => Region::Rom,
                _ => Region::None,
            }
        }
    }

    /// Time passes for one access. BW-RAM is half speed. If the SNES is using the same part
    /// of the cartridge right now, wait for it.
    fn access(&mut self, region: Region) {
        let (busy, until) = self.io.snes_busy;
        if busy == region && region != Region::None && self.io.clock < until {
            self.io.clock = until;
        }
        self.io.clock += if region == Region::Bwram { 4 } else { 2 };
    }

    /// A BW-RAM address: either a normal byte offset, or (bitmap view) a pixel number.
    fn bwram_target(&self, addr: u32) -> (usize, bool) {
        let bank = (addr >> 16) as u8;
        let a = addr as usize & 0xffff;
        if bank & 0x40 == 0 {
            let block = self.io.bmap as usize;
            if block & 0x80 != 0 {
                ((block & 0x7f) * 0x2000 + (a - 0x6000), true)
            } else {
                ((block & 0x1f) * 0x2000 + (a - 0x6000), false)
            }
        } else if bank >= 0x60 {
            (((bank as usize & 0x0f) << 16) | a, true)
        } else {
            (((bank as usize & 0x0f) << 16) | a, false)
        }
    }

    /// For the bitmap view: which byte, which bits, and how many.
    fn pixel_slot(&self, pixel: usize) -> (usize, u32, u8) {
        if self.io.bbf & 0x80 != 0 {
            (pixel >> 2, (pixel as u32 & 3) * 2, 0x03)
        } else {
            (pixel >> 1, (pixel as u32 & 1) * 4, 0x0f)
        }
    }

    fn read_byte(&mut self, addr: u32) -> Option<u8> {
        let bank = (addr >> 16) as u8;
        let a = addr as u16;
        match self.region(addr) {
            Region::Iram => Some(self.io.iram[a as usize & 0x7ff]),
            Region::Io => self.io.sa1_io_read(self.rom, a),
            Region::Rom => self.io.rom_offset(bank, a).map(|o| self.rom[mirror(o, self.rom.len())]),
            Region::Bwram => {
                if self.bwram.is_empty() { return None; }
                let (o, bitmap) = self.bwram_target(addr);
                if bitmap {
                    let (byte, shift, mask) = self.pixel_slot(o);
                    Some((self.bwram[mirror(byte, self.bwram.len())] >> shift) & mask)
                } else {
                    Some(self.bwram[mirror(o, self.bwram.len())])
                }
            }
            Region::None => None,
        }
    }

    fn write_byte(&mut self, addr: u32, value: u8) {
        let a = addr as u16;
        match self.region(addr) {
            Region::Iram => {
                let o = a as usize & 0x7ff;
                if self.io.ciwp & (1 << (o >> 8)) != 0 { self.io.iram[o] = value; }
            }
            Region::Io => self.io.sa1_io_write(self.rom, self.bwram, a, value),
            Region::Bwram => {
                if self.bwram.is_empty() { return; }
                let (o, bitmap) = self.bwram_target(addr);
                let n = self.bwram.len();
                if bitmap {
                    let (byte, shift, mask) = self.pixel_slot(o);
                    if !self.io.bwram_writable(byte, self.io.cbwe) { return; }
                    let i = mirror(byte, n);
                    self.bwram[i] = (self.bwram[i] & !(mask << shift)) | ((value & mask) << shift);
                } else if self.io.bwram_writable(o, self.io.cbwe) {
                    self.bwram[mirror(o, n)] = value;
                }
            }
            Region::Rom | Region::None => {}
        }
    }
}

impl cpu::Bus for Sa1Bus<'_> {
    fn read(&mut self, addr: u32) -> u8 {
        let region = self.region(addr);
        self.access(region);
        let v = self.read_byte(addr).unwrap_or(self.io.mdr);
        self.io.mdr = v;
        v
    }
    fn write(&mut self, addr: u32, value: u8) {
        let region = self.region(addr);
        self.access(region);
        self.io.mdr = value;
        self.write_byte(addr, value);
    }
    fn idle(&mut self) {
        self.io.clock += 2;
    }
    /// The SA-1 CPU always gets its reset, NMI and IRQ vectors from the SA-1's registers.
    fn read_vector(&mut self, addr: u32) -> u8 {
        let v = self.read(addr);
        let pick = |w: u16| (w >> ((addr & 1) * 8)) as u8;
        match addr & 0xfffe {
            0xfffc => pick(self.io.crv),
            0xffea | 0xfffa => pick(self.io.cnv),
            0xffee | 0xfffe => pick(self.io.civ),
            _ => v,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1 MB ROM whose SA-1 program starts at $00:8000.
    fn setup(program: &[u8]) -> (Sa1, Vec<u8>, Vec<u8>) {
        let mut rom = vec![0u8; 0x10_0000];
        rom[..program.len()].copy_from_slice(program);
        let mut sa1 = Sa1::new(false);
        let mut bwram = vec![0u8; 0x2000];
        // The SNES sets the reset vector and lets the SA-1 go.
        sa1.snes_write(&rom, &mut bwram, 0x00, 0x2203, 0x00);
        sa1.snes_write(&rom, &mut bwram, 0x00, 0x2204, 0x80);
        sa1.snes_write(&rom, &mut bwram, 0x00, 0x2200, 0x00);
        (sa1, rom, bwram)
    }

    #[test]
    fn starts_from_crv_and_sends_a_message_and_irq() {
        // SA-1: LDA #$85 ; STA $2209 (message 5 + IRQ to the SNES) ; loop: BRA loop
        let (mut sa1, rom, mut bwram) = setup(&[0xa9, 0x85, 0x8d, 0x09, 0x22, 0x80, 0xfe]);
        sa1.run_until(&rom, &mut bwram, 200);
        assert_eq!(sa1.snes_read(&rom, &bwram, 0x00, 0x2300), Some(0x85));
        assert!(!sa1.snes_irq(), "the SNES hasn't turned that IRQ on");
        sa1.snes_write(&rom, &mut bwram, 0x00, 0x2201, 0x80);
        assert!(sa1.snes_irq());
        sa1.snes_write(&rom, &mut bwram, 0x00, 0x2202, 0x80);
        assert!(!sa1.snes_irq());
    }

    #[test]
    fn irq_from_the_snes_uses_civ() {
        // SA-1 main: CLI ; LDA #$80 ; STA $220A ; loop: BRA loop
        // IRQ handler at $8020: LDA #$80 ; STA $220B (clear) ; INC $00 (I-RAM) ; RTI
        let mut program = vec![0u8; 0x30];
        program[..8].copy_from_slice(&[0x58, 0xa9, 0x80, 0x8d, 0x0a, 0x22, 0x80, 0xfe]);
        program[0x20..0x29].copy_from_slice(&[0xa9, 0x80, 0x8d, 0x0b, 0x22, 0xe6, 0x00, 0x40, 0x00]);
        let (mut sa1, rom, mut bwram) = setup(&program);
        sa1.snes_write(&rom, &mut bwram, 0x00, 0x2207, 0x20);
        sa1.snes_write(&rom, &mut bwram, 0x00, 0x2208, 0x80);
        sa1.io.ciwp = 0xff;
        sa1.run_until(&rom, &mut bwram, 400);
        // The SNES sends an IRQ (and message 3).
        sa1.snes_write(&rom, &mut bwram, 0x00, 0x2200, 0x83);
        sa1.run_until(&rom, &mut bwram, 1000);
        assert_eq!(sa1.io.iram[0], 1);
        assert_eq!(sa1.io.sa1_flags & 0x80, 0, "the handler cleared it");
    }

    #[test]
    fn super_mmc_windows() {
        let mut io = Sa1Io::new(false);
        assert_eq!(io.rom_offset(0x00, 0x8000), Some(0));
        assert_eq!(io.rom_offset(0x20, 0x8000), Some(0x10_0000));
        assert_eq!(io.rom_offset(0xa0, 0x8000), Some(0x30_0000));
        assert_eq!(io.rom_offset(0xc0, 0x0000), Some(0));
        assert_eq!(io.rom_offset(0xf1, 0x2345), Some(0x31_2345));
        io.mmc[0] = 0x85; // window C = MB 5, in LoROM too
        assert_eq!(io.rom_offset(0x01, 0x8000), Some(0x50_8000));
        assert_eq!(io.rom_offset(0xc1, 0x0000), Some(0x51_0000));
        io.mmc[1] = 0x06; // window D = MB 6 for HiROM only; LoROM keeps MB 1
        assert_eq!(io.rom_offset(0x20, 0x8000), Some(0x10_0000));
        assert_eq!(io.rom_offset(0xd0, 0x0000), Some(0x60_0000));
        assert_eq!(io.rom_offset(0x40, 0x8000), None);
    }

    /// The result shows up 5 SA-1 cycles (10 master clocks) after the start; before that,
    /// MR still reads the old result.
    #[test]
    fn math_takes_5_cycles() {
        let mut io = Sa1Io::new(false);
        io.mr = 0x1234;
        io.ma = 3;
        io.mb = 4;
        io.mcnt = 0;
        io.do_math();
        let mr = |io: &mut Sa1Io| io.sa1_io_read(&[], 0x2306).unwrap();
        io.clock += 9;
        assert_eq!(mr(&mut io), 0x34, "not done yet");
        io.clock += 1;
        assert_eq!(mr(&mut io), 12);
    }

    #[test]
    fn math_unit() {
        let mut io = Sa1Io::new(false);
        let set = |io: &mut Sa1Io, mode: u8, a: i16, b: u16| {
            io.mcnt = mode;
            io.ma = a as u16;
            io.mb = b;
            io.do_math();
        };
        set(&mut io, 0, -300, 1000);
        assert_eq!(io.mr as u32 as i32, -300_000);
        set(&mut io, 1, -7, 2);
        assert_eq!((io.mr as u16 as i16, (io.mr >> 16) as u16), (-4, 1), "remainder is never negative");
        io.mr = 0;
        set(&mut io, 2, 1000, 1000);
        set(&mut io, 2, 1000, 1000);
        assert_eq!(io.mr, 2_000_000);
        set(&mut io, 1, 5, 0);
        assert_eq!(io.mr, 0, "dividing by zero gives 0");
    }

    #[test]
    fn bitmap_view_of_bwram() {
        // SA-1: LDA #$0A ; STA $600001 (pixel 1, 4-bit mode) ; LDA #$03 ; STA $600002 ; BRA *
        let (mut sa1, rom, mut bwram) = setup(&[0xa9, 0x0a, 0x8f, 0x01, 0x00, 0x60, 0xa9, 0x03, 0x8f, 0x02, 0x00, 0x60, 0x80, 0xfe]);
        sa1.io.cbwe = 0x80;
        sa1.run_until(&rom, &mut bwram, 300);
        assert_eq!(bwram[0], 0xa0, "pixel 1 is the high nibble of byte 0");
        assert_eq!(bwram[1], 0x03);
    }

    #[test]
    fn bwram_write_protection() {
        let rom = vec![0u8; 0x8000];
        let mut sa1 = Sa1::new(false);
        let mut bwram = vec![0u8; 0x2000];
        sa1.io.bwpa = 0x02; // first 1 KB protected
        sa1.snes_write(&rom, &mut bwram, 0x40, 0x0100, 1);
        sa1.snes_write(&rom, &mut bwram, 0x40, 0x0400, 2);
        assert_eq!((bwram[0x100], bwram[0x400]), (0, 2));
        sa1.snes_write(&rom, &mut bwram, 0x00, 0x2226, 0x80);
        sa1.snes_write(&rom, &mut bwram, 0x40, 0x0100, 3);
        assert_eq!(bwram[0x100], 3);
    }

    #[test]
    fn normal_dma_rom_to_iram() {
        let mut rom = vec![0u8; 0x10_0000];
        rom[0x1234..0x1238].copy_from_slice(&[1, 2, 3, 4]);
        let mut sa1 = Sa1::new(false);
        let mut bwram = vec![];
        let io = &mut sa1.io;
        io.sa1_io_write(&rom, &mut bwram, 0x2230, 0x80); // ROM -> I-RAM, on
        for (r, v) in [(0x2232, 0x34), (0x2233, 0x12), (0x2234, 0xc0), (0x2238, 4), (0x2239, 0), (0x2235, 0x10), (0x2236, 0x00)] {
            io.sa1_io_write(&rom, &mut bwram, r, v);
        }
        assert_eq!(&io.iram[0x10..0x14], &[1, 2, 3, 4]);
        sa1.io.cie = 0x20;
        sa1.io.clock = 100;
        sa1.run_until(&rom, &mut bwram, 200);
        assert_eq!(sa1.io.sa1_flags & 0x20, 0x20, "the DMA-finished IRQ flag");
    }

    #[test]
    fn character_conversion_type_2() {
        let rom = vec![0u8; 0x8000];
        let mut bwram = vec![];
        let mut io = Sa1Io::new(false);
        io.sa1_io_write(&rom, &mut bwram, 0x2230, 0xa0); // on, char conversion type 2
        io.sa1_io_write(&rom, &mut bwram, 0x2231, 0x02); // 2 bits per pixel
        io.sa1_io_write(&rom, &mut bwram, 0x2235, 0x00);
        io.sa1_io_write(&rom, &mut bwram, 0x2236, 0x01); // I-RAM $100
        // Row 0: pixels 3,0,0,0,0,0,0,1
        for (i, c) in [3u8, 0, 0, 0, 0, 0, 0, 1].iter().enumerate() {
            io.sa1_io_write(&rom, &mut bwram, 0x2240 + i as u16, *c);
        }
        assert_eq!((io.iram[0x100], io.iram[0x101]), (0x81, 0x80));
    }

    #[test]
    fn variable_length_bits() {
        let mut rom = vec![0u8; 0x10_0000];
        rom[0..3].copy_from_slice(&[0b1010_1100, 0b1111_0000, 0x55]);
        let mut bwram = vec![];
        let mut io = Sa1Io::new(false);
        io.sa1_io_write(&rom, &mut bwram, 0x2259, 0x00);
        io.sa1_io_write(&rom, &mut bwram, 0x225a, 0x80);
        io.sa1_io_write(&rom, &mut bwram, 0x225b, 0x00); // $00:8000 = ROM 0
        assert_eq!(io.sa1_io_read(&rom, 0x230c), Some(0b1010_1100));
        io.sa1_io_write(&rom, &mut bwram, 0x2258, 0x04); // step 4 bits
        assert_eq!(io.sa1_io_read(&rom, 0x230c), Some(0b0000_1010));
        assert_eq!(io.sa1_io_read(&rom, 0x230d), Some(0b0101_1111));
    }

    #[test]
    fn timer_irq_on_h_match() {
        let rom = vec![0u8; 0x8000];
        let mut bwram = vec![];
        let mut io = Sa1Io::new(false);
        io.sa1_io_write(&rom, &mut bwram, 0x2212, 100);
        io.sa1_io_write(&rom, &mut bwram, 0x2210, 0x01);
        io.advance_timer(99 * 4);
        assert_eq!(io.sa1_flags & 0x40, 0);
        io.advance_timer(100 * 4);
        assert_eq!(io.sa1_flags & 0x40, 0x40);
    }

    #[test]
    fn snes_vectors_can_be_swapped() {
        let rom = vec![0u8; 0x8000];
        let mut bwram = vec![];
        let mut sa1 = Sa1::new(false);
        sa1.io.sa1_io_write(&rom, &mut bwram, 0x220c, 0x34);
        sa1.io.sa1_io_write(&rom, &mut bwram, 0x220d, 0x12);
        assert_eq!(sa1.snes_vector(0xffea), None);
        sa1.io.sa1_io_write(&rom, &mut bwram, 0x2209, 0x10);
        assert_eq!((sa1.snes_vector(0xffea), sa1.snes_vector(0xffeb)), (Some(0x34), Some(0x12)));
    }

    #[test]
    fn waits_for_the_snes_on_the_same_bus() {
        // SA-1: NOP NOP NOP ... (reading ROM)
        let (mut sa1, rom, mut bwram) = setup(&[0xea; 64]);
        sa1.run_until(&rom, &mut bwram, 100);
        let start = sa1.io.clock;
        sa1.io.snes_busy = (Region::Rom, start + 50);
        sa1.run_until(&rom, &mut bwram, start + 52);
        // One NOP is 2 cycles (4 master clocks); its fetch had to wait for the SNES.
        assert!(sa1.io.clock >= start + 54);
    }
}

// Save states (src/state.rs). Which part of the cartridge is busy is saved as a number 0-4.
impl crate::state::Value for Region {
    fn put(&self, out: &mut Vec<u8>) { out.push(*self as u8); }
    fn take(&mut self, input: &mut &[u8]) -> Option<()> {
        let mut n = 0u8;
        crate::state::Value::take(&mut n, input)?;
        *self = [Region::Rom, Region::Bwram, Region::Iram, Region::Io, Region::None].get(n as usize).copied()?;
        Some(())
    }
}

impl crate::state::Save for Sa1Io {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, iram, ccnt, sie, snes_flags, scnt, cie, sa1_flags,
            crv, cnv, civ, snv, siv, reset_pending, nmi_pending,
            tmc, hcnt, vcnt, h, v, latched_h, latched_v, timer_clock, pal,
            mmc, bmaps, bmap, sbwe, cbwe, bwpa, siwp, ciwp, bbf,
            dcnt, cdma, sda, dda, dtc, brf, cc1_active, cc2_row, cc2_tile, dma_done_at,
            mcnt, ma, mb, mr, overflow, math_done_at, mr_before, vbd, vda, vbit, clock, snes_busy, mdr);
    }
}

impl crate::state::Save for Sa1 {
    fn state(&mut self, s: &mut crate::state::State) {
        s.sub("cpu", &mut self.cpu);
        s.sub("io", &mut self.io);
    }
}
