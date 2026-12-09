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
//! |  538 | DRAM refresh: everything pauses for 40 cycles                    |
//! | 1104 | the line is finished; then HDMA copies its bytes for the next line |
//! | 1096 | H-blank starts ($4212 bit 6), until h = 4 on the next line       |
//! | HTIME*4+14 | H-IRQ (dot HTIME + 3.5)                                    |

use crate::bus::Bus;

/// Where things happen along a line (master cycles from the line start).
const NMI_AT: u16 = 2;
const V_IRQ_AT: u16 = 10;
const HDMA_INIT_AT: u16 = 24;
const OAM_RELOAD_AT: u16 = 40;
const JOYPAD_AT: u16 = 130;
const DRAW_START_AT: u16 = 88;
const REFRESH_AT: u16 = 538;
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
}

impl Timing {
    pub fn new(pal: bool) -> Timing {
        Timing { pal, vblank_line: 225, ..Default::default() }
    }
}

/// Dot number -> master cycles from the start of the line (dots 323 and 327 are 6 long).
fn dot_to_master(dot: u16) -> u16 {
    match dot {
        0..=323 => dot * 4,
        324..=327 => dot * 4 + 2,
        _ => dot * 4 + 4,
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

    /// Where on this line the H/V timer IRQ fires, if it does.
    fn irq_position(&self) -> Option<u16> {
        let mode = (self.nmitimen >> 4) & 3;
        let v_match = self.timing.v == self.vtime;
        let h_pos = || -> Option<u16> {
            if self.htime > 339 { return None; }
            Some(dot_to_master(self.htime) + 14)
        };
        let pos = match mode {
            0 => None,
            1 => h_pos(),
            2 => if v_match { Some(V_IRQ_AT) } else { None },
            _ => if !v_match { None } else if self.htime == 0 { Some(V_IRQ_AT) } else { h_pos() },
        };
        pos.filter(|&p| p < self.line_length())
    }

    /// $4212 bit 6.
    pub fn in_hblank(&self) -> bool {
        self.timing.h < HBLANK_END || self.timing.h >= HBLANK_START
    }

    /// The next spot on this line where something might happen, after `h`.
    fn next_event(&self) -> u16 {
        let h = self.timing.h;
        let mut next = self.line_length();
        for p in [NMI_AT, V_IRQ_AT, HDMA_INIT_AT, OAM_RELOAD_AT, DRAW_START_AT, JOYPAD_AT, REFRESH_AT, HDMA_AT] {
            if p > h && p < next { next = p; }
        }
        if let Some(p) = self.irq_position() {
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
        }
        match h {
            NMI_AT if first_vblank_line => {
                self.nmi_flag = true;
                self.update_nmi_line();
            }
            OAM_RELOAD_AT if first_vblank_line => self.ppu.reload_oam_addr(),
            JOYPAD_AT if first_vblank_line && self.nmitimen & 1 != 0 => {
                self.joy.start_auto_read(self.master_clock);
            }
            HDMA_INIT_AT if v == 0 => self.hdma_init(),
            DRAW_START_AT if v >= 1 && !self.in_vblank => self.ppu.start_line(v),
            // The refresh and HDMA both make time pass, so they go last.
            REFRESH_AT => self.add_clock(REFRESH_CYCLES),
            HDMA_AT if !self.in_vblank => {
                // The beam has passed the last pixel: finish the line before HDMA
                // changes things for the next one.
                self.ppu.finish_line();
                self.hdma_line();
            }
            _ => {}
        }
    }

    fn new_line(&mut self) {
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
        // vblank starts at line 225; the flag shows up 2 cycles in.
        bus.add_clock(4);
        assert_eq!(bus.timing.v, 225);
        assert!(bus.nmi_flag);
        assert!(bus.timing.nmi_request);
        assert!(bus.in_vblank);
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
    fn refresh_pauses_40_cycles() {
        let mut bus = new_bus();
        bus.timing.v = 100;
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
        crate::save_fields!(s, self, h, v, pal, frames, frame_ready, vblank_line, nmi_line, nmi_request);
    }
}
