//! Timing: the beam that sweeps across the TV, and everything that happens at fixed
//! spots along the way.
//!
//! The picture is drawn line by line. Each line ("scanline") is 1364 master cycles long,
//! split into 340 "dots" (most are 4 master cycles, but dots 323 and 327 are 6). An NTSC
//! (60 Hz) frame has 262 lines, a PAL (50 Hz) frame 312. Lines 1-224 (or 1-239) are the
//! picture; after that comes "vertical blank", when the beam travels back to the top and
//! the game gets to update video memory.
//!
//! We keep two counters: `h` (master cycles into this line) and `v` (the line number).
//! Every time the CPU or DMA spends some cycles, the counters move forward, and when they
//! pass one of these spots something happens (positions in master cycles from the start
//! of the line; from the fullsnes and anomie timing docs):
//!
//! |  h   | what happens                                                     |
//! | ---- | ---------------------------------------------------------------- |
//! |    0 | new line. At the first vblank line: vertical blank starts        |
//! |    2 | first vblank line: the NMI flag is set                           |
//! |   10 | V-IRQ (at line VTIME)                                            |
//! |   24 | line 0: HDMA goes back to the top of its tables                  |
//! |   40 | first vblank line: the OAM address is reloaded                   |
//! |   88 | the PPU starts drawing this line (lines 1-224/239), pixel X at    |
//! |      | dot 22 + X; it catches up whenever the CPU touches the PPU       |
//! |  130 | first vblank line: the automatic joypad read starts              |
//! | ~536 | DRAM refresh: everything pauses for 40 cycles (538 or 534, below) |
//! | 1104 | the line is finished; then HDMA copies its bytes for the next line |
//! | 1096 | H-blank starts ($4212 bit 6), until h = 4 on the next line       |
//! | HTIME*4+14 | H-IRQ (dot HTIME + 3.5); past the end of the line it      |
//! |      | spills into the next line                                        |
//!
//! The DRAM refresh "stutters": the first one is 538 cycles into the first line, and each
//! one after that comes a whole number of 8-cycle steps after the one before, picking the
//! spot closest to 536 (anomie's timing doc). A line is 1364 cycles, which isn't a
//! multiple of 8, so the refresh hops between 538 and 534 from line to line.

use crate::bus::Bus;

/// Where things happen along a line (master cycles from the line start).
const NMI_AT: u16 = 2;
/// The $4210 flag goes up at dot 0.5 (HC 2), but the NMI wire to the CPU only at HC 6
/// (byuu's test_nmi, which counts cycles around the start of vblank on a real SNES).
const NMI_LINE_AT: u16 = 6;
const HDMA_INIT_AT: u16 = 24;
const OAM_RELOAD_AT: u16 = 40;
const JOYPAD_AT: u16 = 130;
const DRAW_START_AT: u16 = 88;
const FIRST_REFRESH_AT: u16 = 538;
const HDMA_AT: u16 = 1104;
const HBLANK_START: u16 = 1096;
const HBLANK_END: u16 = 4;
/// How long the DRAM refresh pauses the CPU and DMA.
const REFRESH_CYCLES: u64 = 40;

#[derive(Default)]
pub struct Timing {
    /// Master cycles since the start of this line.
    pub h: u16,
    /// Line number (0 = the line before the picture starts).
    pub v: u16,
    /// A 50 Hz PAL console (312 lines) instead of 60 Hz NTSC (262).
    pub pal: bool,
    /// Frames finished so far.
    pub frames: u64,
    /// Set when a picture is finished (start of vertical blank). Frontends clear it.
    pub frame_ready: bool,
    /// The line where vertical blank started this frame (225 or 240).
    vblank_line: u16,
    /// The NMI wire: "NMI flag AND NMI enabled". The CPU reacts when it goes from 0 to 1.
    nmi_line: bool,
    /// The CPU should take an NMI (handed over by `Snes::step`).
    pub nmi_request: bool,
    /// Where this line's DRAM refresh starts (538 or 534, see the top of this file).
    pub refresh_at: u16,
    /// How long the line before this one was (the H-IRQ for HTIME=0 counts from it).
    pub prev_line_len: u16,
    /// An H-IRQ that was due past the end of the last line goes off here on this line.
    pub irq_spill: Option<u16>,
}

impl Timing {
    pub fn new(pal: bool) -> Timing {
        Timing { pal, vblank_line: 225, refresh_at: FIRST_REFRESH_AT, prev_line_len: 1364, ..Default::default() }
    }
}

impl Bus {
    /// How long this line is. Two special lines keep the picture in step with the TV's
    /// color signal: one is 4 cycles shorter (NTSC) and one 4 cycles longer (PAL).
    fn line_length(&self) -> u16 {
        let t = &self.timing;
        let interlace = self.ppu.interlace();
        if !t.pal && !interlace && self.ppu.field && t.v == 240 {
            1360
        } else if t.pal && interlace && self.ppu.field && t.v == 311 {
            1368
        } else {
            1364
        }
    }

    /// How many lines this frame has. Interlaced frames get one extra line every other time.
    fn lines_per_frame(&self) -> u16 {
        let base = if self.timing.pal { 312 } else { 262 };
        base + (self.ppu.interlace() && !self.ppu.field) as u16
    }

    /// The horizontal dot number (0-339) the PPU's counter shows right now ($213C).
    pub fn h_dot(&self) -> u16 {
        let h = self.timing.h;
        if self.line_length() == 1360 { return h / 4; } // the short line has no long dots
        match h {
            0..=1291 => h / 4,
            1292..=1297 => 323,
            1298..=1309 => 324 + (h - 1298) / 4,
            1310..=1315 => 327,
            _ => 328 + (h - 1316) / 4,
        }
    }

    /// Where (counted from the start of this line) the H/V timer IRQ fires, if it does.
    /// From anomie's timing doc: with HTIME=0 it's 1374 cycles after the start of the line
    /// BEFORE (so about 10 cycles into this one; a V-IRQ is the same), otherwise 14 + HTIME*4
    /// cycles after the start of this line. That can be past the end of the line (see
    /// `new_line`).
    fn irq_position_raw(&self) -> Option<u16> {
        let mode = (self.nmitimen >> 4) & 3;
        let v_match = self.timing.v == self.vtime;
        let h_pos = || -> Option<u16> {
            match self.htime {
                0 => Some(1374 - self.timing.prev_line_len),
                1..=339 => Some(14 + self.htime * 4),
                _ => None, // there's no dot 340-511, so it never matches
            }
        };
        match mode {
            0 => None,
            1 => h_pos(),
            2 => if v_match { Some(1374 - self.timing.prev_line_len) } else { None },
            _ => if v_match { h_pos() } else { None },
        }
    }

    /// The timer IRQ's spot on this line, if it's on this line.
    fn irq_position(&self) -> Option<u16> {
        self.irq_position_raw().filter(|&p| p < self.line_length())
    }

    /// $4212 bit 6.
    pub fn in_hblank(&self) -> bool {
        self.timing.h < HBLANK_END || self.timing.h >= HBLANK_START
    }

    /// The next spot on this line where something might happen, after `h`.
    fn next_event(&self) -> u16 {
        let h = self.timing.h;
        let mut next = self.line_length();
        for p in [NMI_AT, NMI_LINE_AT, HDMA_INIT_AT, OAM_RELOAD_AT, DRAW_START_AT, JOYPAD_AT, self.timing.refresh_at, HDMA_AT] {
            if p > h && p < next { next = p; }
        }
        for p in [self.irq_position(), self.timing.irq_spill].into_iter().flatten() {
            if p > h && p < next { next = p; }
        }
        next
    }

    /// Let `cycles` master cycles go by, doing whatever the timing says on the way.
    pub(crate) fn add_clock(&mut self, cycles: u64) {
        let mut left = cycles;
        while left > 0 {
            let next = self.next_event();
            let step = ((next - self.timing.h) as u64).min(left);
            self.master_clock += step;
            self.timing.h += step as u16;
            left -= step;
            if self.timing.h == next {
                self.timing_event();
            }
        }
    }

    /// Something happens at this spot of the line.
    fn timing_event(&mut self) {
        let h = self.timing.h;
        if h == self.line_length() {
            self.new_line();
            return;
        }
        let v = self.timing.v;
        let first_vblank_line = self.in_vblank && v == self.timing.vblank_line;

        if self.irq_position() == Some(h) {
            self.irq_flag = true;
            self.irq_flag_at = self.master_clock;
        }
        if self.timing.irq_spill == Some(h) {
            self.timing.irq_spill = None;
            // (only if the timer IRQ is still switched on)
            if self.nmitimen & 0x30 != 0 { self.irq_flag = true; self.irq_flag_at = self.master_clock; }
        }
        if h == self.timing.refresh_at {
            // The refresh makes time pass, so it goes last.
            self.timing_event_at(h, v, first_vblank_line);
            self.add_clock(REFRESH_CYCLES);
            return;
        }
        self.timing_event_at(h, v, first_vblank_line);
    }

    /// The things at fixed spots of the line (see the table at the top of this file).
    fn timing_event_at(&mut self, h: u16, v: u16, first_vblank_line: bool) {
        match h {
            NMI_AT if first_vblank_line => {
                self.nmi_flag = true;
                self.nmi_flag_at = self.master_clock;
            }
            NMI_LINE_AT if first_vblank_line => self.update_nmi_line(),
            OAM_RELOAD_AT if first_vblank_line => self.ppu.reload_oam_addr(),
            JOYPAD_AT if first_vblank_line && self.nmitimen & 1 != 0 => {
                self.joy.start_auto_read(self.master_clock);
            }
            // HDMA's start-of-frame setup cuts right in, unless a general DMA is copying
            // a byte: then it waits for the byte to finish.
            HDMA_INIT_AT if v == 0 && self.general_dma_running => self.hdma_init_waiting = true,
            HDMA_INIT_AT if v == 0 => self.hdma_init(),
            DRAW_START_AT if v >= 1 && !self.in_vblank => self.ppu.start_line(v),
            // HDMA makes time pass, so it goes last.
            HDMA_AT if !self.in_vblank => {
                // The beam has passed the last pixel: finish the line before HDMA
                // changes things for the next one.
                self.ppu.finish_line();
                // Each line's copies wait for the CPU to hand over the bus (see
                // `hdma_handover`), or for a general DMA's byte to finish.
                self.hdma_line_waiting = true;
            }
            _ => {}
        }
    }

    fn new_line(&mut self) {
        let len = self.line_length();
        // An H-IRQ due after the end of this line goes off early in the next one, except
        // after the short line and the last line of a frame (anomie's timing doc).
        let last_line = self.timing.v + 1 >= self.lines_per_frame();
        self.timing.irq_spill = match self.irq_position_raw() {
            Some(p) if p >= len && len != 1360 && !last_line => Some(p - len),
            _ => None,
        };
        // The next refresh: a whole number of 8-cycle steps after this one, as close to
        // 536 as possible.
        let base = (self.timing.refresh_at as i32 - len as i32).rem_euclid(8);
        let steps = (536 - base + 4) / 8; // round to the nearest step (ties go down)
        let steps = if (536 - base) % 8 == 4 { steps - 1 } else { steps };
        self.timing.refresh_at = (base + steps * 8) as u16;
        self.timing.prev_line_len = len;
        self.timing.h = 0;
        self.timing.v += 1;
        if self.timing.v >= self.lines_per_frame() {
            // A new frame begins: vertical blank is over.
            self.timing.v = 0;
            self.in_vblank = false;
            self.ppu.vblank = false;
            self.nmi_flag = false;
            self.update_nmi_line();
            self.ppu.start_frame();
        }
        let v = self.timing.v;
        // Vertical blank starts after line 224, or after line 239 in "overscan" mode.
        if !self.in_vblank && ((v == 225 && !self.ppu.overscan()) || v == 240) {
            self.in_vblank = true;
            self.ppu.vblank = true;
            self.timing.vblank_line = v;
            self.timing.frames += 1;
            self.timing.frame_ready = true;
            self.ppu.end_frame();
        }
    }

    /// Bring the PPU up to date with the beam, just before the CPU (or DMA) touches it:
    /// draw the pixels the beam has passed, and tell the PPU where the beam is.
    pub(crate) fn ppu_catch_up(&mut self) {
        let h = self.timing.h;
        if h >= DRAW_START_AT && h < HDMA_AT {
            self.ppu.draw_until((h - DRAW_START_AT) / 4);
        }
        self.ppu.beam_v = self.timing.v;
        self.ppu.beam_h = h;
    }

    /// The NMI wire is "NMI flag AND NMI enabled". When it switches on, the CPU gets an NMI.
    /// (So turning NMIs on during vblank, before $4210 is read, fires one right away.)
    pub(crate) fn update_nmi_line(&mut self) {
        let line = self.nmi_flag && self.nmitimen & 0x80 != 0;
        if line && !self.timing.nmi_line {
            self.timing.nmi_request = true;
        }
        self.timing.nmi_line = line;
    }

    /// Copy the H/V counters into the PPU's latch ($2137 read, or WRIO bit 7 going 1 -> 0).
    pub(crate) fn latch_counters(&mut self) {
        if self.wrio & 0x80 != 0 {
            let (h, v) = (self.h_dot(), self.timing.v);
            self.ppu.latch_counters(h, v);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::bus::Bus;
    use crate::cart::Cart;

    fn new_bus() -> Bus {
        let mut rom = vec![0u8; 0x8000];
        rom[0x7ffd] = 0x80;
        Bus::new(Cart::from_bytes(rom).unwrap())
    }

    #[test]
    fn two_ntsc_frames_one_with_the_short_line() {
        // Power on at line 0, field 0. The second frame (field 1) has the short line 240.
        let mut bus = new_bus();
        let mut new_frames = 0;
        while new_frames < 2 {
            bus.add_clock(1);
            if bus.timing.v == 0 && bus.timing.h == 0 { new_frames += 1; }
        }
        // (The DRAM refresh pauses are part of each line, so they don't change this.)
        assert_eq!(bus.master_clock, 262 * 1364 * 2 - 4);
    }

    #[test]
    fn hdots_with_long_dots() {
        let mut bus = new_bus();
        bus.ppu.field = false;
        for (h, dot) in [(0, 0), (1291, 322), (1292, 323), (1297, 323), (1298, 324), (1310, 327), (1316, 328), (1363, 339)] {
            bus.timing.h = h;
            assert_eq!(bus.h_dot(), dot, "h={h}");
        }
    }

    #[test]
    fn nmi_flag_at_vblank_and_read_clear() {
        let mut bus = new_bus();
        bus.nmitimen = 0x80;
        while !bus.timing.frame_ready { bus.add_clock(2); }
        // vblank starts at line 225; the $4210 flag shows up 2 cycles in...
        bus.add_clock(4);
        assert_eq!(bus.timing.v, 225);
        assert!(bus.nmi_flag);
        assert!(bus.in_vblank);
        assert!(!bus.timing.nmi_request);
        // ...and the NMI wire to the CPU 6 cycles in.
        bus.add_clock(4);
        assert!(bus.timing.nmi_request);
    }

    #[test]
    fn h_irq_fires_every_line() {
        let mut bus = new_bus();
        bus.nmitimen = 0x10; // H-IRQ
        bus.htime = 100;
        let mut lines = Vec::new();
        for _ in 0..(1364 * 3) {
            bus.add_clock(1);
            if bus.irq_flag {
                lines.push((bus.timing.v, bus.timing.h));
                bus.irq_flag = false;
            }
        }
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|&(_, h)| h == 100 * 4 + 14));
    }

    #[test]
    fn v_irq_at_line() {
        let mut bus = new_bus();
        bus.nmitimen = 0x20; // V-IRQ
        bus.vtime = 5;
        while !bus.irq_flag { bus.add_clock(1); }
        assert_eq!((bus.timing.v, bus.timing.h), (5, 10));
    }

    /// Change the backdrop color while the beam is at pixel 100 of line 50: the pixels
    /// before it keep the old color and the ones from 100 on get the new one.
    #[test]
    fn color_change_partway_across_a_line_lands_at_the_right_pixel() {
        let mut bus = new_bus();
        bus.ppu.write(0x00, 0x0f); // screen on, full brightness
        bus.ppu.cgram[0] = 0x001f; // red
        bus.timing.v = 50;
        bus.timing.h = 0;
        bus.add_clock(88 + 100 * 4); // the beam is at dot 122 = pixel 100
        bus.b_bus_write(0x21, 0); // CGRAM address 0...
        bus.b_bus_write(0x22, 0x00); // ...blue
        bus.b_bus_write(0x22, 0x7c);
        bus.add_clock(1364); // to the next line
        let row = &bus.ppu.framebuffer[49 * crate::ppu::FB_WIDTH..];
        assert_eq!(row[99 * 2], 0xff0000, "pixel 99 was drawn before the change");
        assert_eq!(row[100 * 2], 0x0000ff, "pixel 100 is the new color");
        assert_eq!(row[255 * 2], 0x0000ff);
    }

    #[test]
    fn refresh_hops_between_538_and_534() {
        let mut bus = new_bus();
        let mut spots = Vec::new();
        for _ in 0..4 {
            spots.push(bus.timing.refresh_at);
            bus.add_clock(1364);
        }
        assert_eq!(spots, vec![538, 534, 538, 534]);
    }

    #[test]
    fn h_irq_past_the_end_of_the_line_spills_into_the_next() {
        let mut bus = new_bus();
        bus.nmitimen = 0x10;
        bus.htime = 339; // 14 + 339*4 = 1370: 6 cycles into the next line
        bus.timing.v = 10;
        while !bus.irq_flag { bus.add_clock(1); }
        assert_eq!((bus.timing.v, bus.timing.h), (11, 6));
        // HTIME = 0 goes off 1374 cycles after the start of the line before.
        bus.htime = 0;
        bus.irq_flag = false;
        while !bus.irq_flag { bus.add_clock(1); }
        assert_eq!(bus.timing.h, 10);
    }

    #[test]
    fn refresh_pauses_40_cycles() {
        let mut bus = new_bus();
        bus.timing.v = 100;
        bus.timing.refresh_at = 538;
        bus.timing.h = 530;
        let before = bus.master_clock;
        bus.add_clock(20); // crosses the refresh at 538
        assert_eq!(bus.master_clock - before, 60);
        assert_eq!(bus.timing.h, 590);
    }
}

// Save states (src/state.rs): where the beam is.
impl crate::state::Save for Timing {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, h, v, pal, frames, frame_ready, vblank_line, nmi_line, nmi_request,
            refresh_at, prev_line_len, irq_spill);
    }
}
