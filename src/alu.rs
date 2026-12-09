//! The 5A22's math helper: an 8x8 multiplier and a 16/8 divider
//! (registers $4202-$4206 to start, $4214-$4217 for the answers).
//!
//! The 65816 can't multiply or divide by itself, so Ricoh added this little unit.
//! It isn't instant: it works out one bit of the answer per CPU cycle, so a multiply
//! takes 8 cycles and a divide takes 16. A game that reads the answer too early gets a
//! half-finished number, and we reproduce that by doing the math exactly the way the
//! hardware does, one step at a time.

#[derive(Default, Clone)]
pub struct Alu {
    /// $4202 WRMPYA: the first number to multiply.
    pub wrmpya: u8,
    /// $4204/$4205 WRDIVL/WRDIVH: the number to divide.
    pub wrdiv: u16,
    /// $4216/$4217 RDMPY: the product (after a multiply) or the remainder (after a divide).
    pub rdmpy: u16,
    /// $4214/$4215 RDDIV: the quotient (after a divide).
    /// During a multiply this register is used as scratch space (see `start_multiply`),
    /// so afterwards it holds the second number.
    pub rddiv: u16,
    /// The number being added in (multiply) or subtracted (divide), already shifted.
    shift: u32,
    multiply_steps_left: u8,
    divide_steps_left: u8,
}

impl Alu {
    pub fn new() -> Alu {
        Alu { wrmpya: 0xff, wrdiv: 0xffff, ..Default::default() }
    }

    /// Is a multiply or divide still being worked on?
    pub fn busy(&self) -> bool {
        self.multiply_steps_left > 0 || self.divide_steps_left > 0
    }

    /// Writing $4203 (WRMPYB) starts WRMPYA x WRMPYB.
    ///
    /// It's "long multiplication" in binary: look at the bits of A one at a time,
    /// and every time a bit is 1, add B (moved over to that bit's place) to the answer.
    /// The hardware keeps A in the low half of RDDIV and B in the high half, and shifts
    /// the whole thing right once per step, so after 8 steps only B is left in RDDIV.
    ///
    /// While a multiply is already going, writing WRMPYB only clears the product so far;
    /// the multiply carries on with its old numbers and the value written is ignored.
    /// (While a divide is going, it's ignored completely.) From blargg's mul_behavior.
    pub fn start_multiply(&mut self, b: u8) {
        if self.multiply_steps_left > 0 { self.rdmpy = 0; return; }
        if self.divide_steps_left > 0 { return; }
        self.rdmpy = 0;
        self.rddiv = (b as u16) << 8 | self.wrmpya as u16;
        self.shift = b as u32;
        self.multiply_steps_left = 8;
        self.divide_steps_left = 0;
    }

    /// Writing $4206 (WRDIVB) starts WRDIV / WRDIVB.
    ///
    /// It's "long division" in binary: start with B moved 16 places to the left, and
    /// each step slide it one place right; if it fits into what's left of the number,
    /// subtract it and write a 1 into the answer, otherwise write a 0.
    /// Dividing by zero never fails to "fit", so the answer is $FFFF and the remainder
    /// is the original number - the same thing real hardware gives.
    ///
    /// While a divide is already going, writing WRDIVB puts the latest WRDIV back into
    /// RDMPY and carries on (the value written is ignored). From blargg's div_behavior.
    pub fn start_divide(&mut self, b: u8) {
        if self.divide_steps_left > 0 { self.rdmpy = self.wrdiv; return; }
        if self.multiply_steps_left > 0 { return; }
        self.rdmpy = self.wrdiv;
        // RDDIV isn't cleared: the old value gets shifted out as the new quotient's bits
        // are shifted in (blargg's div_timing, from a real SNES).
        self.shift = (b as u32) << 16;
        self.divide_steps_left = 16;
        self.multiply_steps_left = 0;
    }

    /// One CPU cycle of work.
    pub fn step(&mut self) {
        if self.multiply_steps_left > 0 {
            self.multiply_steps_left -= 1;
            if self.rddiv & 1 != 0 {
                self.rdmpy = self.rdmpy.wrapping_add(self.shift as u16);
            }
            self.rddiv >>= 1;
            self.shift <<= 1;
        } else if self.divide_steps_left > 0 {
            self.divide_steps_left -= 1;
            self.shift >>= 1;
            self.rddiv <<= 1;
            if self.rdmpy as u32 >= self.shift {
                self.rdmpy = (self.rdmpy as u32 - self.shift) as u16;
                self.rddiv |= 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn multiply(a: u8, b: u8) -> Alu {
        let mut alu = Alu::new();
        alu.wrmpya = a;
        alu.start_multiply(b);
        alu
    }

    #[test]
    fn multiply_takes_8_steps() {
        let mut alu = multiply(0xff, 0xff);
        for _ in 0..7 { alu.step(); }
        assert!(alu.busy());
        assert_ne!(alu.rdmpy, 0xfe01, "shouldn't be finished after 7 steps");
        alu.step();
        assert!(!alu.busy());
        assert_eq!(alu.rdmpy, 0xfe01);
        assert_eq!(alu.rddiv, 0xff, "RDDIV ends up holding the second number");
    }

    #[test]
    fn multiply_every_pair() {
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                let mut alu = multiply(a, b);
                for _ in 0..8 { alu.step(); }
                assert_eq!(alu.rdmpy, a as u16 * b as u16);
            }
        }
    }

    #[test]
    fn multiply_partial_result() {
        // After 4 steps only the low 4 bits of A have been used: (A & 15) * B.
        let mut alu = multiply(0b1011_0110, 10);
        for _ in 0..4 { alu.step(); }
        assert_eq!(alu.rdmpy, 0b0110 * 10);
    }

    fn divide(n: u16, d: u8) -> Alu {
        let mut alu = Alu::new();
        alu.wrdiv = n;
        alu.start_divide(d);
        alu
    }

    #[test]
    fn divide_takes_16_steps() {
        let mut alu = divide(50000, 7);
        for _ in 0..15 { alu.step(); }
        assert!(alu.busy());
        alu.step();
        assert!(!alu.busy());
        assert_eq!(alu.rddiv, 50000 / 7);
        assert_eq!(alu.rdmpy, 50000 % 7);
    }

    #[test]
    fn divide_many() {
        for n in (0..=0xffffu32).step_by(97).chain([0xffff]) {
            for d in 1..=255u8 {
                let mut alu = divide(n as u16, d);
                for _ in 0..16 { alu.step(); }
                assert_eq!((alu.rddiv, alu.rdmpy), ((n / d as u32) as u16, (n % d as u32) as u16), "{n}/{d}");
            }
        }
    }

    #[test]
    fn writes_during_a_multiply_follow_blargg() {
        // WRMPYB again mid-multiply: the product so far is wiped, the old numbers carry on.
        let mut alu = multiply(0xff, 0xff);
        for _ in 0..3 { alu.step(); }
        alu.start_multiply(0x01);
        assert_eq!(alu.rdmpy, 0);
        for _ in 0..5 { alu.step(); }
        assert!(!alu.busy());
        assert_eq!(alu.rdmpy, 0xff00 - 0x7f8, "only the last 5 bits' worth: 0xF8 x 0xFF");
        // WRDIVB mid-multiply is ignored.
        let mut alu = multiply(3, 5);
        alu.start_divide(1);
        for _ in 0..8 { alu.step(); }
        assert_eq!(alu.rdmpy, 15);
    }

    #[test]
    fn writes_during_a_divide_follow_blargg() {
        // WRDIVB again mid-divide puts WRDIV back into the remainder and carries on.
        let mut alu = divide(1000, 10);
        for _ in 0..5 { alu.step(); }
        alu.wrdiv = 0x1234;
        alu.start_divide(99);
        assert_eq!(alu.rdmpy, 0x1234);
        assert!(alu.busy());
        // WRMPYB mid-divide is ignored.
        let mut alu = divide(1000, 10);
        alu.start_multiply(7);
        for _ in 0..16 { alu.step(); }
        assert_eq!((alu.rddiv, alu.rdmpy), (100, 0));
    }

    #[test]
    fn divide_by_zero() {
        let mut alu = divide(1234, 0);
        for _ in 0..16 { alu.step(); }
        assert_eq!(alu.rddiv, 0xffff);
        assert_eq!(alu.rdmpy, 1234);
    }
}

// Save states (src/state.rs): every value the multiplier/divider has.
impl crate::state::Save for Alu {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, wrmpya, wrdiv, rdmpy, rddiv, shift, multiply_steps_left, divide_steps_left);
    }
}
