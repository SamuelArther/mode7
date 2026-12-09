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
    /// An X-Band keyboard plugged into port 2 instead of controller 2 (see `XbandKeyboard`).
    pub xband_keyboard: Option<XbandKeyboard>,
}

/// The X-Band keyboard: a PC-style keyboard made for the X-Band modem (1995), plugged into
/// controller port 2. Written from fullsnes ("SNES Controllers X-Band Keyboard").
///
/// It doesn't use the latch wire. Instead the SNES pulls port 2's I/O wire (IOBIT, $4201
/// bit 7) low, and then every read of $4017 gives the next 2 bits at once, on the two
/// data wires (bits 0 and 1), lowest bits first and upside down (a 1 bit reads as 0):
/// - 8 bits: the ID, $78 ("x")
/// - 4 bits: how many scancodes are coming (0-15)
/// - 8 bits for each scancode.
/// The scancodes are like a PC keyboard's: a key going down sends its code (like $15 for
/// Q), and going up sends $F0 then the code. The keyboard keeps codes in a queue until
/// the SNES reads them.
#[derive(Default)]
pub struct XbandKeyboard {
    /// Scancodes waiting to be read. Whoever is typing adds them with `type_codes`.
    pub queue: std::collections::VecDeque<u8>,
    /// The bits of the transfer going on now (already upside down), 2 per read.
    sending: Vec<u8>,
    /// How many scancodes the transfer going on now is sending (they leave the queue
    /// once the SNES has read the count).
    count: usize,
    /// The last thing the SNES set the I/O wire to.
    iobit: bool,
}

impl XbandKeyboard {
    /// A keyboard just plugged in. ($4201 starts out $FF, so the I/O wire starts high.)
    pub fn new() -> XbandKeyboard { XbandKeyboard { iobit: true, ..Default::default() } }

    pub fn type_codes(&mut self, codes: &[u8]) { self.queue.extend(codes); }

    /// The I/O wire changed. Going low starts a new transfer.
    fn set_iobit(&mut self, high: bool) {
        if self.iobit && !high {
            self.count = self.queue.len().min(15);
            let mut bytes = vec![(0x78u16, 8), (self.count as u16, 4)];
            bytes.extend(self.queue.iter().take(self.count).map(|&c| (c as u16, 8)));
            self.sending.clear();
            for (value, bits) in bytes {
                for pair in (0..bits).step_by(2) {
                    self.sending.push(!(value >> pair) as u8 & 3);
                }
            }
            self.sending.reverse(); // so `pop` gives the next pair
        }
        self.iobit = high;
    }

    /// A read of $4017: the next 2 bits.
    fn read(&mut self) -> u8 {
        let Some(pair) = self.sending.pop() else { return 3 };
        // ID (4 pairs) + count (2 pairs) are done: the codes counted are on their way.
        if self.sending.len() == self.count * 4 { self.queue.drain(..self.count); }
        pair
    }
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
            xband_keyboard: None,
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
        if port == 1 && let Some(kb) = &mut self.xband_keyboard { return kb.read(); }
        if self.strobe { self.latch(); }
        let mut v = 0;
        for (bit, pad) in [(0, port), (1, port + 2)] {
            v |= ((self.shift[pad] >> 15) as u8) << bit;
            // A plugged-in controller shifts in 1s; an empty port reads 0 forever.
            self.shift[pad] = self.shift[pad] << 1 | self.connected[pad] as u16;
        }
        v
    }

    /// The SNES changed port 2's I/O wire ($4201 bit 7).
    pub fn set_port2_iobit(&mut self, high: bool) {
        if let Some(kb) = &mut self.xband_keyboard { kb.set_iobit(high); }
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

    /// The X-Band keyboard sends its ID, the count, then the codes, 2 bits per read,
    /// upside down, when the I/O wire goes low (fullsnes' getbits routine reads it back).
    #[test]
    fn xband_keyboard_transfer() {
        let mut j = Joypads::new();
        j.xband_keyboard = Some(XbandKeyboard::new());
        j.xband_keyboard.as_mut().unwrap().type_codes(&[0x15, 0xf0, 0x15]);
        let getbits = |j: &mut Joypads, n: u32| {
            let mut x = 0u8;
            for _ in 0..n / 2 { x = x >> 2 | j.read_port(1) << 6; }
            (x ^ 0xff) >> (8 - n)
        };
        j.set_port2_iobit(false);
        assert_eq!(getbits(&mut j, 8), 0x78);
        assert_eq!(getbits(&mut j, 4), 3);
        assert!(j.xband_keyboard.as_ref().unwrap().queue.is_empty());
        let codes: Vec<u8> = (0..3).map(|_| getbits(&mut j, 8)).collect();
        assert_eq!(codes, [0x15, 0xf0, 0x15]);
        // Next time: nothing waiting.
        j.set_port2_iobit(true);
        j.set_port2_iobit(false);
        assert_eq!(getbits(&mut j, 8), 0x78);
        assert_eq!(getbits(&mut j, 4), 0);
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
        if let Some(kb) = &mut self.xband_keyboard {
            s.sub("xband_keyboard", kb);
        }
    }
}

// The XBand keyboard's transfer in progress, and the scancodes still waiting.
impl crate::state::Save for XbandKeyboard {
    fn state(&mut self, s: &mut crate::state::State) {
        let mut queue: Vec<u8> = self.queue.iter().copied().collect();
        s.val("queue", &mut queue);
        if !s.is_saving() {
            self.queue = queue.into();
        }
        crate::save_fields!(s, self, sending, count, iobit);
    }
}
