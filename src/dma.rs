//! DMA and HDMA: the SNES's 8 "copy machines" (registers $4300-$437F).
//!
//! The SNES has two buses:
//! - the A-bus: the CPU's normal 24-bit address space (ROM, WRAM, save RAM...)
//! - the B-bus: 256 addresses at $2100-$21FF where the PPU, the sound chip ports and
//!   the WRAM port live.
//!
//! DMA copies bytes between the two buses much faster than the CPU could (8 master
//! cycles per byte, while the CPU is paused).
//! - General DMA (start by writing $420B) copies a whole block right away.
//! - HDMA ("H-blank DMA", turned on with $420C) copies a few bytes at the end of every
//!   scanline, following a table in memory. Games use it for wavy water, color
//!   gradients in the sky, and the perspective in Mode 7 racing games.
//!
//! Each channel has a "transfer pattern" that says which B-bus addresses each byte goes
//! to. For example pattern 1 sends bytes to B+0, B+1, B+0, B+1... which is how you fill
//! the two halves of the VRAM data port ($2118/$2119).

use crate::bus::Bus;

/// For each pattern (the low 3 bits of $43x0): which B-bus offsets one "unit" writes to.
pub const PATTERNS: [&[u8]; 8] = [
    &[0],          // 0: one register
    &[0, 1],       // 1: two registers (like VRAM low/high)
    &[0, 0],       // 2: one register, written twice (like palette data)
    &[0, 0, 1, 1], // 3: two registers, each written twice (like scroll registers)
    &[0, 1, 2, 3], // 4: four registers
    &[0, 1, 0, 1], // 5: two registers, twice (an undocumented pattern)
    &[0, 0],       // 6: same as 2
    &[0, 0, 1, 1], // 7: same as 3
];

/// One of the 8 DMA channels. Field names follow the official register names.
#[derive(Clone, Copy, Debug)]
pub struct DmaChannel {
    /// $43x0 DMAPx: bit 7 = direction (0: A-bus to B-bus, 1: B-bus to A-bus),
    /// bit 6 = HDMA indirect, bits 3-4 = A-bus step (0: +1, 2: -1, 1/3: stay put),
    /// bits 0-2 = transfer pattern.
    pub control: u8,
    /// $43x1 BBADx: the B-bus address (the low byte; $21 is always the high byte).
    pub b_addr: u8,
    /// $43x2-$43x4 A1TxL/H + A1Bx: the A-bus address and bank.
    /// (For HDMA this is where the table starts.)
    pub a_addr: u16,
    pub a_bank: u8,
    /// $43x5-$43x6 DASxL/H: how many bytes to copy (0 means 65536).
    /// HDMA in indirect mode uses this as the current data address instead.
    pub count: u16,
    /// $43x7 DASBx: the bank for HDMA indirect data.
    pub indirect_bank: u8,
    /// $43x8-$43x9 A2AxL/H: HDMA's current position in its table.
    pub table_addr: u16,
    /// $43xA NTRLx: HDMA's line counter (bit 7 = "repeat": copy on every line).
    pub line_counter: u8,
    /// $43xB and $43xF: a spare byte that just remembers what was written.
    pub unused: u8,
    /// HDMA reached the end of its table for this frame.
    pub hdma_done: bool,
    /// HDMA will copy data on the next scanline.
    pub hdma_do_transfer: bool,
    /// An HDMA copy happened on this channel, which stops a general DMA running on it.
    pub hdma_stopped_dma: bool,
}

impl Default for DmaChannel {
    fn default() -> Self {
        // Power-on values are all $FF on real hardware.
        DmaChannel {
            control: 0xff, b_addr: 0xff, a_addr: 0xffff, a_bank: 0xff, count: 0xffff,
            indirect_bank: 0xff, table_addr: 0xffff, line_counter: 0xff, unused: 0xff,
            hdma_done: true, hdma_do_transfer: false, hdma_stopped_dma: false,
        }
    }
}

impl DmaChannel {
    pub fn b_to_a(&self) -> bool { self.control & 0x80 != 0 }
    pub fn indirect(&self) -> bool { self.control & 0x40 != 0 }
    pub fn pattern(&self) -> &'static [u8] { PATTERNS[(self.control & 7) as usize] }

    /// Read a register ($43x0-$43xF, `reg` = the low 4 bits). None = open bus.
    pub fn read(&self, reg: u16) -> Option<u8> {
        Some(match reg {
            0x0 => self.control,
            0x1 => self.b_addr,
            0x2 => self.a_addr as u8,
            0x3 => (self.a_addr >> 8) as u8,
            0x4 => self.a_bank,
            0x5 => self.count as u8,
            0x6 => (self.count >> 8) as u8,
            0x7 => self.indirect_bank,
            0x8 => self.table_addr as u8,
            0x9 => (self.table_addr >> 8) as u8,
            0xa => self.line_counter,
            0xb | 0xf => self.unused,
            _ => return None,
        })
    }

    pub fn write(&mut self, reg: u16, value: u8) {
        match reg {
            0x0 => self.control = value,
            0x1 => self.b_addr = value,
            0x2 => self.a_addr = (self.a_addr & 0xff00) | value as u16,
            0x3 => self.a_addr = (self.a_addr & 0x00ff) | (value as u16) << 8,
            0x4 => self.a_bank = value,
            0x5 => self.count = (self.count & 0xff00) | value as u16,
            0x6 => self.count = (self.count & 0x00ff) | (value as u16) << 8,
            0x7 => self.indirect_bank = value,
            0x8 => self.table_addr = (self.table_addr & 0xff00) | value as u16,
            0x9 => self.table_addr = (self.table_addr & 0x00ff) | (value as u16) << 8,
            0xa => self.line_counter = value,
            0xb | 0xf => self.unused = value,
            _ => {}
        }
    }
}

impl Bus {
    /// Copy one byte between the A-bus and the B-bus, in the channel's direction. 8 master cycles.
    fn dma_copy_byte(&mut self, b_to_a: bool, a_full: u32, b_reg: u8) {
        self.dma_tick(8);
        self.dma_move_byte(b_to_a, a_full, b_reg);
    }

    /// The copy itself, with no time passing.
    fn dma_move_byte(&mut self, b_to_a: bool, a_full: u32, b_reg: u8) {
        // The WRAM port ($2180) can't be used to copy WRAM to WRAM: WRAM can't be read
        // and written in the same moment. Copying WRAM -> $2180 writes nothing. The other
        // way ($2180 -> WRAM) does write the WRAM byte, but not with real data: byuu's
        // test_dmavalid saw $00 on a real SNES.
        if b_reg == 0x80 && self.is_wram(a_full) {
            if b_to_a { self.dma_a_bus_write(a_full, 0x00); }
            return;
        }
        if b_to_a {
            let v = self.b_bus_read(b_reg).unwrap_or(self.mdr);
            self.mdr = v;
            self.dma_a_bus_write(a_full, v);
        } else {
            let v = self.dma_a_bus_read(a_full);
            self.mdr = v;
            self.b_bus_write(b_reg, v);
        }
    }

    /// DMA can't reach the B-bus or the DMA registers through the A-bus.
    fn dma_a_bus_blocked(addr: u32) -> bool {
        let bank = (addr >> 16) as u8;
        let a = addr as u16;
        bank & 0x40 == 0 && ((0x2100..=0x21ff).contains(&a) || (0x4300..=0x437f).contains(&a) || a == 0x420b || a == 0x420c)
    }
    fn dma_a_bus_read(&mut self, addr: u32) -> u8 {
        if Self::dma_a_bus_blocked(addr) { return self.mdr; }
        self.read_byte(addr).unwrap_or(self.mdr)
    }
    fn dma_a_bus_write(&mut self, addr: u32, value: u8) {
        if !Self::dma_a_bus_blocked(addr) { self.write_byte(addr, value); }
    }

    /// General DMA: started by writing $420B. Runs every channel whose bit is set,
    /// lowest number first, while the CPU waits.
    pub fn run_general_dma(&mut self, enable: u8) {
        if enable == 0 { return; }
        let paused_at = self.master_clock;
        // DMA starts at the DMA unit's next 8-cycle tick, then has 8 cycles of setup.
        let to_tick = self.to_next_dma_tick();
        self.dma_tick(to_tick + 8);
        self.general_dma_running = true;
        for c in self.dma.iter_mut() { c.hdma_stopped_dma = false; }
        for ch in 0..8 {
            if enable & (1 << ch) == 0 { continue; }
            self.dma_tick(8); // each channel has 8 cycles of setup
            let mut position = 0;
            loop {
                // If HDMA used this same channel in the meantime, this DMA is cut short.
                if self.dma[ch].hdma_stopped_dma { break; }
                let c = self.dma[ch];
                let offset = c.pattern()[position % c.pattern().len()];
                let a_full = (c.a_bank as u32) << 16 | c.a_addr as u32;
                self.dma_copy_byte(c.b_to_a(), a_full, c.b_addr.wrapping_add(offset));
                // Step the A-bus address (it never leaves its bank).
                let c = &mut self.dma[ch];
                match (c.control >> 3) & 3 {
                    0 => c.a_addr = c.a_addr.wrapping_add(1),
                    2 => c.a_addr = c.a_addr.wrapping_sub(1),
                    _ => {} // fixed address
                }
                c.count = c.count.wrapping_sub(1);
                position += 1;
                // Now the byte is done, HDMA gets its turn if it was waiting.
                if self.hdma_init_waiting { self.hdma_init_waiting = false; self.hdma_init(); }
                if self.hdma_line_waiting { self.hdma_line_waiting = false; self.hdma_line(); }
                if self.dma[ch].count == 0 { break; }
            }
        }
        self.general_dma_running = false;
        // The CPU then waits to line back up with its own clock: it starts again a whole
        // number of its cycles after it was paused (anomie). Its cycle here is the one that
        // wrote $420B: an I/O register, 6 master cycles.
        let cpu_cycle = 6;
        let paused_for = self.master_clock - paused_at;
        self.dma_tick((cpu_cycle - paused_for % cpu_cycle) % cpu_cycle);
        self.poll_hold = 2;
    }

    /// HDMA start of frame: every enabled channel goes back to the top of its table.
    /// Every channel, enabled or not, gets its "finished" and "copy next line" flags
    /// cleared. So a channel switched on partway through the frame (by writing $420C)
    /// starts working on the next line, from wherever its table address ($43x8) and line
    /// counter ($43xA) are (fullsnes/anomie: HDMA can be started mid-frame that way).
    pub fn hdma_init(&mut self) {
        // The start-up cost (if any channel is on). Cutting into a general DMA, it's 18
        // cycles, like a line. Otherwise it cuts right in (no hand-over from the CPU like a
        // line), waits until the DMA unit's clock is on a tick (0-7 cycles: no wait if it's
        // on one right now), then takes 18 cycles. (byuu's test_hdma test 1 and
        // PeterLemon's StarWars screenshot, both from a real SNES, need exactly this.)
        if self.hdma_enable != 0 {
            let to_tick = if self.general_dma_running { 0 } else { (8 - self.master_clock % 8) % 8 };
            self.dma_tick(to_tick + 18);
        }
        for ch in 0..8 {
            self.dma[ch].hdma_done = false;
            self.dma[ch].hdma_do_transfer = false;
            if self.hdma_enable & (1 << ch) == 0 { continue; }
            // Like a normal HDMA line, setting up a channel stops a DMA that was using
            // it (byuu's test_dma tests 2 and 4, from a real SNES).
            self.dma[ch].hdma_stopped_dma = true;
            self.dma[ch].table_addr = self.dma[ch].a_addr;
            self.hdma_load_entry(ch, 8);
        }
    }

    /// Read the next entry of a channel's HDMA table: a line count byte, and in indirect
    /// mode a 2-byte pointer to the data. A line count of 0 ends the table.
    fn hdma_load_entry(&mut self, ch: usize, read_cost: u64) {
        self.dma_tick(read_cost);
        let c = self.dma[ch];
        let at = (c.a_bank as u32) << 16 | c.table_addr as u32;
        let lines = self.dma_a_bus_read(at);
        let c = &mut self.dma[ch];
        c.table_addr = c.table_addr.wrapping_add(1);
        c.line_counter = lines;
        if lines == 0 {
            c.hdma_done = true;
            c.hdma_do_transfer = false;
            // In indirect mode the hardware still reads one more byte, as the high half of
            // the pointer, and the low half becomes 0 (byuu's test_hdma test 1, checked on
            // a real SNES: the table address ends up 2 past the start).
            if c.indirect() {
                self.dma_tick(8);
                let at = (self.dma[ch].a_bank as u32) << 16 | self.dma[ch].table_addr as u32;
                let hi = self.dma_a_bus_read(at) as u16;
                let c = &mut self.dma[ch];
                c.table_addr = c.table_addr.wrapping_add(1);
                c.count = hi << 8;
            }
            return;
        }
        c.hdma_do_transfer = true;
        let (indirect, base) = (c.indirect(), (c.a_bank as u32) << 16);
        if indirect {
            self.dma_tick(16);
            let lo = self.dma_a_bus_read(base | self.dma[ch].table_addr as u32) as u16;
            let hi = self.dma_a_bus_read(base | self.dma[ch].table_addr.wrapping_add(1) as u32) as u16;
            let c = &mut self.dma[ch];
            c.table_addr = c.table_addr.wrapping_add(2);
            c.count = hi << 8 | lo;
        }
    }

    /// HDMA for one scanline. The future PPU calls this near the end of each visible line.
    pub fn hdma_line(&mut self) {
        if !self.hdma_line_active() { return; }
        self.hdma_line_start_up();
        let on = |bus: &Bus, ch: usize| bus.hdma_enable & (1 << ch) != 0 && !bus.dma[ch].hdma_done;
        // First every channel copies its bytes, 8 cycles each, with the B-bus access
        // halfway through (byuu's test_hdmatiming latches the H counter through $2137
        // from channel 0, then from channel 7: they're 7 bytes apart, nothing more)...
        for ch in 0..8 {
            if !on(self, ch) { continue; }
            let c = self.dma[ch];
            if c.hdma_do_transfer {
                self.dma[ch].hdma_stopped_dma = true;
                for &offset in c.pattern() {
                    let c = self.dma[ch];
                    // Direct mode reads the data right out of the table;
                    // indirect mode reads it from where the table's pointer points.
                    let a_full = if c.indirect() {
                        self.dma[ch].count = c.count.wrapping_add(1);
                        (c.indirect_bank as u32) << 16 | c.count as u32
                    } else {
                        self.dma[ch].table_addr = c.table_addr.wrapping_add(1);
                        (c.a_bank as u32) << 16 | c.table_addr as u32
                    };
                    self.dma_tick(4);
                    self.dma_move_byte(c.b_to_a(), a_full, c.b_addr.wrapping_add(offset));
                    self.dma_tick(4);
                }
            }
        }
        // ...then every channel spends 8 cycles counting down its lines and, if it's
        // time, reading its next table entry. (The copies and the line loads aren't mixed
        // channel by channel: byuu's test_hdmatiming.)
        for ch in 0..8 {
            if !on(self, ch) { continue; }
            self.dma_tick(8);
            // Count down the lines. Bit 7 (repeat) says whether to copy again next line.
            let c = &mut self.dma[ch];
            c.line_counter = c.line_counter.wrapping_sub(1);
            c.hdma_do_transfer = c.line_counter & 0x80 != 0;
            if c.line_counter & 0x7f == 0 {
                self.hdma_load_entry(ch, 0);
            }
        }
    }

    /// Is any HDMA channel on and not finished with its table yet?
    pub fn hdma_line_active(&self) -> bool {
        (0..8).any(|ch| self.hdma_enable & (1 << ch) != 0 && !self.dma[ch].hdma_done)
    }

    /// An HDMA line's start-up cost. Cutting into a general DMA (which is already lined
    /// up with the DMA unit's ticks), it's 18 cycles. Taking the bus from the CPU (see
    /// `hdma_handover`), it waits for the next tick, then takes 8 cycles. Measured with
    /// byuu's test_hdmasync and test_hdmatiming, both recorded on a real SNES.
    fn hdma_line_start_up(&mut self) {
        if self.general_dma_running {
            self.dma_tick(18);
        } else {
            let to_tick = self.to_next_dma_tick();
            self.dma_tick(to_tick + 8);
        }
    }

    /// The DMA unit runs on its own clock that ticks every 8 master cycles (counted from
    /// power-on). A general DMA and an HDMA line start at its next tick: 1 to 8 cycles
    /// away (when it's ticking right now, the next one; byuu's test_hdmatiming test 11).
    fn to_next_dma_tick(&self) -> u64 {
        8 - self.master_clock % 8
    }
}

#[cfg(test)]
mod tests {
    use crate::bus::Bus;

    /// HDMA switched on partway through the frame starts from its table address and line
    /// counter as they are.
    #[test]
    fn hdma_started_mid_frame() {
        let mut rom = vec![0u8; 0x8000];
        rom[0x7ffd] = 0x80;
        let mut bus = Bus::new(Cart::from_bytes(rom).unwrap());
        bus.log_b_bus = true;
        bus.timing.v = 0;
        bus.timing.h = 0;
        bus.add_clock(100); // past the frame's HDMA start, with channel 2 still off
        // Channel 2: direct, 1 byte to $2132, table at $7E:2000 (line counter 1, value $41).
        bus.wram[0x2000] = 0x01;
        bus.wram[0x2001] = 0x41;
        bus.wram[0x2002] = 0x00;
        for (reg, v) in [(0x0, 0x00), (0x1, 0x32), (0x4, 0x7e), (0x8, 0x00), (0x9, 0x20), (0xa, 0x00)] {
            bus.dma[2].write(reg, v);
        }
        bus.hdma_enable = 0x04;
        // (HDMA lines wait for the CPU to hand over the bus, so the CPU has to be running.)
        for _ in 0..1364 * 3 / 6 { crate::cpu::Bus::idle(&mut bus); }
        // The line counter was 0, so the first line counts it down to $FF ("repeat", 127 lines)
        // and copies from the table address on every line after that.
        assert!(bus.b_bus_log.contains(&(0x32, 0x01)), "{:?}", bus.b_bus_log);
    }
    use crate::cart::Cart;

    fn new_bus() -> Bus {
        let mut rom = vec![0u8; 0x8000];
        rom[0x7ffd] = 0x80;
        let mut bus = Bus::new(Cart::from_bytes(rom).unwrap());
        bus.log_b_bus = true;
        quiet(&mut bus);
        bus
    }

    /// Park the TV beam in vertical blank just after the DRAM refresh, so no HDMA or
    /// refresh pause gets mixed into these tests.
    fn quiet(bus: &mut Bus) {
        bus.timing.v = 230;
        bus.timing.h = 540;
        bus.in_vblank = true;
        bus.ppu.vblank = true;
    }

    /// Set channel 0 up to copy `count` bytes from WRAM $7E:1000 using a pattern.
    fn setup(bus: &mut Bus, control: u8, b_addr: u8, count: u16) {
        for i in 0..16 { bus.wram[0x1000 + i] = 0xa0 + i as u8; }
        bus.dma[0].control = control;
        bus.dma[0].b_addr = b_addr;
        bus.dma[0].a_addr = 0x1000;
        bus.dma[0].a_bank = 0x7e;
        bus.dma[0].count = count;
    }

    #[test]
    fn every_transfer_pattern() {
        let expect: [&[u8]; 8] = [
            &[0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18],
            &[0x18, 0x19, 0x18, 0x19, 0x18, 0x19, 0x18, 0x19],
            &[0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18],
            &[0x18, 0x18, 0x19, 0x19, 0x18, 0x18, 0x19, 0x19],
            &[0x18, 0x19, 0x1a, 0x1b, 0x18, 0x19, 0x1a, 0x1b],
            &[0x18, 0x19, 0x18, 0x19, 0x18, 0x19, 0x18, 0x19],
            &[0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18],
            &[0x18, 0x18, 0x19, 0x19, 0x18, 0x18, 0x19, 0x19],
        ];
        for pattern in 0..8u8 {
            let mut bus = new_bus();
            setup(&mut bus, pattern, 0x18, 8);
            bus.run_general_dma(1);
            let regs: Vec<u8> = bus.b_bus_log.iter().map(|&(r, _)| r).collect();
            let values: Vec<u8> = bus.b_bus_log.iter().map(|&(_, v)| v).collect();
            assert_eq!(regs, expect[pattern as usize], "pattern {pattern}");
            assert_eq!(values, (0xa0..0xa8).collect::<Vec<u8>>(), "pattern {pattern}");
            assert_eq!(bus.dma[0].count, 0);
            assert_eq!(bus.dma[0].a_addr, 0x1008);
        }
    }

    #[test]
    fn fixed_and_decrementing_addresses() {
        let mut bus = new_bus();
        setup(&mut bus, 0x08, 0x22, 3); // fixed A-bus address
        bus.run_general_dma(1);
        assert_eq!(bus.b_bus_log, vec![(0x22, 0xa0), (0x22, 0xa0), (0x22, 0xa0)]);

        let mut bus = new_bus();
        setup(&mut bus, 0x10, 0x22, 3); // counting down
        bus.dma[0].a_addr = 0x1005;
        bus.run_general_dma(1);
        assert_eq!(bus.b_bus_log, vec![(0x22, 0xa5), (0x22, 0xa4), (0x22, 0xa3)]);
        assert_eq!(bus.dma[0].a_addr, 0x1002);
    }


    #[test]
    fn count_zero_means_65536() {
        let mut bus = new_bus();
        setup(&mut bus, 0x08, 0x22, 0);
        bus.run_general_dma(1);
        assert_eq!(bus.b_bus_log.len(), 65536);
    }

    #[test]
    fn b_bus_to_a_bus() {
        let mut bus = new_bus();
        bus.apu.bus.port_out = [0x11, 0x22, 0x33, 0x44];
        setup(&mut bus, 0x80 | 4, 0x40, 8); // read the 4 sound ports twice
        bus.run_general_dma(1);
        assert_eq!(&bus.wram[0x1000..0x1008], &[0x11, 0x22, 0x33, 0x44, 0x11, 0x22, 0x33, 0x44]);
    }

    #[test]
    fn dma_into_wram_port() {
        // ROM -> $2180 works (it's WRAM -> WRAM that doesn't).
        let mut rom = vec![0u8; 0x8000];
        rom[0..4].copy_from_slice(&[1, 2, 3, 4]);
        let mut bus = Bus::new(Cart::from_bytes(rom).unwrap());
        quiet(&mut bus);
        bus.wram_port_addr = 0x1_2000;
        bus.dma[0] = Default::default();
        bus.dma[0].control = 0;
        bus.dma[0].b_addr = 0x80;
        bus.dma[0].a_addr = 0x8000;
        bus.dma[0].a_bank = 0x00;
        bus.dma[0].count = 4;
        bus.run_general_dma(1);
        assert_eq!(&bus.wram[0x1_2000..0x1_2004], &[1, 2, 3, 4]);
        assert_eq!(bus.wram_port_addr, 0x1_2004);
    }

    #[test]
    fn several_channels_run_in_order() {
        let mut bus = new_bus();
        setup(&mut bus, 0, 0x30, 1);
        bus.dma[3] = bus.dma[0];
        bus.dma[3].b_addr = 0x33;
        bus.run_general_dma(0b1001);
        // channel 3 is a copy of channel 0, so it starts at the same address
        assert_eq!(bus.b_bus_log, vec![(0x30, 0xa0), (0x33, 0xa0)]);
    }

    #[test]
    fn dma_takes_8_cycles_per_byte() {
        let mut bus = new_bus();
        setup(&mut bus, 1, 0x18, 100);
        let before = bus.master_clock;
        bus.run_general_dma(1);
        let spent = bus.master_clock - before;
        // 1-8 cycles to the DMA unit's next tick, 8 to start, 8 for the channel, 800 for
        // the bytes, then 0-5 for the CPU to line back up with its 6-cycle clock.
        assert!((817..=829).contains(&spent), "spent {spent}");
    }

    #[test]
    fn hdma_direct_table() {
        let mut bus = new_bus();
        // Table: 2 lines once with [AA BB], then 2 lines repeating [CC DD] [EE FF], then end.
        let table = [0x02, 0xaa, 0xbb, 0x82, 0xcc, 0xdd, 0xee, 0xff, 0x00];
        bus.wram[0x2000..0x2000 + table.len()].copy_from_slice(&table);
        bus.dma[2].control = 1;
        bus.dma[2].b_addr = 0x0d;
        bus.dma[2].a_addr = 0x2000;
        bus.dma[2].a_bank = 0x7e;
        bus.hdma_enable = 1 << 2;
        bus.hdma_init();
        let mut per_line = Vec::new();
        for _ in 0..6 {
            bus.b_bus_log.clear();
            bus.hdma_line();
            per_line.push(bus.b_bus_log.clone());
        }
        assert_eq!(per_line[0], vec![(0x0d, 0xaa), (0x0e, 0xbb)]);
        assert_eq!(per_line[1], vec![]); // not repeating: holds the value
        assert_eq!(per_line[2], vec![(0x0d, 0xcc), (0x0e, 0xdd)]);
        assert_eq!(per_line[3], vec![(0x0d, 0xee), (0x0e, 0xff)]);
        assert_eq!(per_line[4], vec![]); // table ended
        assert!(bus.dma[2].hdma_done);
    }

    #[test]
    fn hdma_indirect_table() {
        let mut bus = new_bus();
        // Table: 1 line, data at $7E:3000; 1 line, data at $7E:3010; end.
        let table = [0x01, 0x00, 0x30, 0x01, 0x10, 0x30, 0x00];
        bus.wram[0x2000..0x2000 + table.len()].copy_from_slice(&table);
        bus.wram[0x3000] = 0x55;
        bus.wram[0x3010] = 0x66;
        bus.dma[0].control = 0x40; // indirect, pattern 0
        bus.dma[0].b_addr = 0x21;
        bus.dma[0].a_addr = 0x2000;
        bus.dma[0].a_bank = 0x7e;
        bus.dma[0].indirect_bank = 0x7e;
        bus.hdma_enable = 1;
        bus.hdma_init();
        bus.hdma_line();
        bus.hdma_line();
        bus.hdma_line();
        assert_eq!(bus.b_bus_log, vec![(0x21, 0x55), (0x21, 0x66)]);
        assert!(bus.dma[0].hdma_done);
    }

    #[test]
    fn hdma_128_line_entry() {
        // $80 = 128 lines, copy once (not "repeat 0 lines").
        let mut bus = new_bus();
        bus.wram[0x2000..0x2003].copy_from_slice(&[0x80, 0x42, 0x00]);
        bus.dma[0].control = 0;
        bus.dma[0].b_addr = 0x21;
        bus.dma[0].a_addr = 0x2000;
        bus.dma[0].a_bank = 0x7e;
        bus.hdma_enable = 1;
        bus.hdma_init();
        for _ in 0..127 { bus.hdma_line(); }
        assert!(!bus.dma[0].hdma_done);
        bus.hdma_line();
        assert!(bus.dma[0].hdma_done);
        assert_eq!(bus.b_bus_log, vec![(0x21, 0x42)]);
    }

    /// A general DMA on a channel that HDMA is also using gets stopped as soon as HDMA
    /// copies something on that channel. (PeterLemon's Super FX demos start a DMA on their
    /// HDMA channel by accident and rely on this.)
    #[test]
    fn hdma_stops_a_dma_on_the_same_channel() {
        let mut bus = new_bus();
        // Channel 1: HDMA, a repeating table writing $0F to $2100 every line.
        bus.wram[0x2000..0x2003].copy_from_slice(&[0xff, 0x0f, 0x0f]);
        bus.dma[1].control = 0;
        bus.dma[1].b_addr = 0x00;
        bus.dma[1].a_addr = 0x2000;
        bus.dma[1].a_bank = 0x7e;
        bus.hdma_enable = 1 << 1;
        bus.hdma_init();
        // Channel 0 copies long enough that an HDMA line happens during it.
        setup(&mut bus, 0, 0x80, 0); // 65536 bytes to the WRAM port
        bus.timing.v = 100;
        bus.in_vblank = false;
        bus.ppu.vblank = false;
        // Channel 1's DMA would write 65536 bytes to $2100. HDMA only writes one per line
        // (and channel 0's DMA lasts about 385 lines).
        bus.dma[1].count = 0;
        bus.b_bus_log.clear();
        bus.run_general_dma(0b11);
        let to_2100 = bus.b_bus_log.iter().filter(|&&(r, _)| r == 0x00).count();
        assert!(to_2100 > 0, "HDMA still ran");
        assert!(to_2100 < 1000, "channel 1's DMA should have been stopped by HDMA, but $2100 got {to_2100} writes");
    }
}

// Save states (src/state.rs): one channel's registers and HDMA progress.
impl crate::state::Save for DmaChannel {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, control, b_addr, a_addr, a_bank, count, indirect_bank, table_addr,
            line_counter, unused, hdma_done, hdma_do_transfer, hdma_stopped_dma);
    }
}
