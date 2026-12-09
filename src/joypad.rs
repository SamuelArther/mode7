//! The controllers.
//!
//! A SNES controller is a "shift register": when the console pulses the latch wire
//! ($4016 bit 0), the controller takes a snapshot of its 12 buttons. Then every time the
//! console reads the data wire, it gets the next button, one bit at a time:
//! B, Y, Select, Start, Up, Down, Left, Right, A, X, L, R, then four 0 bits. After all 16,
//! a real controller keeps sending 1s.
//!
//! Games can do that by hand through $4016/$4017, or turn on "auto read" ($4200 bit 0)
//! and the console reads all 16 bits of every controller at the start of vertical blank,
//! putting them in $4218-$421F.

/// The button bits, in the order they're read (the same layout as $4218/$4219).
pub const B: u16 = 0x8000;
pub const Y: u16 = 0x4000;
pub const SELECT: u16 = 0x2000;
pub const START: u16 = 0x1000;
pub const UP: u16 = 0x0800;
pub const DOWN: u16 = 0x0400;
pub const LEFT: u16 = 0x0200;
pub const RIGHT: u16 = 0x0100;
pub const A: u16 = 0x0080;
pub const X: u16 = 0x0040;
pub const L: u16 = 0x0020;
pub const R: u16 = 0x0010;

/// How long the automatic read takes, in master cycles.
pub const AUTO_READ_CYCLES: u64 = 4224;

pub struct Joypads {
    /// The buttons held on controllers 1-4 right now (1 = pressed). The frontend sets these.
    pub buttons: [u16; 4],
    /// Which controllers are plugged in. Controllers 3 and 4 need a multitap, so normally
    /// only 1 and 2 are.
    pub connected: [bool; 4],
    /// The latch wire ($4016 bit 0). While it's high, the controllers keep re-snapshotting.
    strobe: bool,
    /// Each controller's shift register: the next bit to send is the top one.
    shift: [u16; 4],
    /// $4218-$421F: the results of the automatic read.
    auto_result: [u16; 4],
    /// What $4218-$421F held before the current automatic read started.
    auto_before: [u16; 4],
    /// When (master clock) the last automatic read started.
    auto_start: Option<u64>,
}

impl Default for Joypads {
    fn default() -> Self { Self::new() }
}

impl Joypads {
    pub fn new() -> Joypads {
        Joypads {
            buttons: [0; 4],
            connected: [true, true, false, false],
            strobe: false,
            shift: [0; 4],
            auto_result: [0; 4],
            auto_before: [0; 4],
            auto_start: None,
        }
    }

    fn latch(&mut self) {
        for i in 0..4 {
            self.shift[i] = if self.connected[i] { self.buttons[i] } else { 0 };
        }
    }

    /// Write to $4016: bit 0 is the latch wire.
    pub fn write_strobe(&mut self, v: u8) {
        self.strobe = v & 1 != 0;
        if self.strobe { self.latch(); }
    }

    /// Read one bit from controller port 1 ($4016) or 2 ($4017).
    /// Bit 0 = the first controller on that port, bit 1 = the second (through a multitap).
    pub fn read_port(&mut self, port: usize) -> u8 {
        if self.strobe { self.latch(); }
        let mut v = 0;
        for (bit, pad) in [(0, port), (1, port + 2)] {
            v |= ((self.shift[pad] >> 15) as u8) << bit;
            // A plugged-in controller shifts in 1s; an empty port reads 0 forever.
            self.shift[pad] = self.shift[pad] << 1 | self.connected[pad] as u16;
        }
        v
    }

    /// The automatic read starting at master clock `now`.
    pub fn start_auto_read(&mut self, now: u64) {
        self.auto_before = self.auto_result;
        self.latch();
        let mut result = [0u16; 4];
        for _ in 0..16 {
            let p1 = self.read_port(0);
            let p2 = self.read_port(1);
            result[0] = result[0] << 1 | (p1 & 1) as u16;
            result[1] = result[1] << 1 | (p2 & 1) as u16;
            result[2] = result[2] << 1 | (p1 >> 1) as u16;
            result[3] = result[3] << 1 | (p2 >> 1) as u16;
        }
        self.auto_result = result;
        self.auto_start = Some(now);
    }

    /// Is the automatic read still going ($4212 bit 0)?
    pub fn auto_busy(&self, now: u64) -> bool {
        matches!(self.auto_start, Some(t) if now >= t && now < t + AUTO_READ_CYCLES)
    }

    /// $4218-$421F for controller `pad` at time `now`. During the read the bits are still
    /// sliding in one at a time, so a game that reads too early gets a mix of old and new.
    pub fn auto_value(&self, pad: usize, now: u64) -> u16 {
        match self.auto_start {
            Some(t) if now >= t && now < t + AUTO_READ_CYCLES => {
                let bits = ((now - t) * 16 / AUTO_READ_CYCLES) as u32;
                if bits == 0 { return self.auto_before[pad]; }
                ((self.auto_before[pad] as u32) << bits | (self.auto_result[pad] as u32) >> (16 - bits)) as u16
            }
            _ => self.auto_result[pad],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_read_sends_buttons_then_ones() {
        let mut j = Joypads::new();
        j.buttons[0] = B | START | A;
        j.write_strobe(1);
        j.write_strobe(0);
        let bits: Vec<u8> = (0..18).map(|_| j.read_port(0) & 1).collect();
        assert_eq!(bits, [1, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 1]);
        // Controller 3 isn't plugged in: always 0.
        assert_eq!(j.read_port(0) & 2, 0);
    }

    #[test]
    fn strobe_held_high_repeats_first_button() {
        let mut j = Joypads::new();
        j.buttons[1] = B;
        j.write_strobe(1);
        for _ in 0..5 { assert_eq!(j.read_port(1) & 1, 1); }
    }

    #[test]
    fn auto_read() {
        let mut j = Joypads::new();
        j.buttons[0] = UP | R;
        j.start_auto_read(1000);
        assert!(j.auto_busy(1000));
        assert!(!j.auto_busy(1000 + AUTO_READ_CYCLES));
        assert_eq!(j.auto_value(0, 1000 + AUTO_READ_CYCLES), UP | R);
        assert_eq!(j.auto_value(1, 1000 + AUTO_READ_CYCLES), 0);
    }
}

// Save states (src/state.rs): the controllers' wires and shift registers.
impl crate::state::Save for Joypads {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, buttons, connected, strobe, shift, auto_result, auto_before, auto_start);
    }
}
