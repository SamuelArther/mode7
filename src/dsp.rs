//! The S-DSP: the SNES sound chip that actually makes the noise.
//!
//! The SPC700 is just the "brain" that runs the music program. The S-DSP does the
//! real work: it plays 8 "voices" at once. Each voice reads a compressed sound sample
//! (BRR format) out of the sound RAM, plays it at some pitch, shapes its volume with an
//! envelope (ADSR or GAIN), and pans it left/right. Then everything gets mixed together,
//! with an optional echo effect, into one stereo sample 32,000 times a second.
//!
//! The SPC700 talks to it through 128 registers (via $F2/$F3, see apu.rs). In the
//! names below, "x" is a voice number 0-7, so VxPITCHL for voice 3 is register $32.
//!
//! ## Timing
//! Making one stereo sample takes the DSP 32 steps, one per SPC700 cycle. The real chip
//! doesn't do all of voice 0, then all of voice 1... It overlaps them: while one voice
//! is reading its sample data, another is working out its volume and a third is
//! mixing. Each voice goes through the same 9 jobs (we call them V1-V9, with V3 split
//! into three parts), staggered 3 steps apart. Games can read the registers at any
//! moment, so we do every job on the exact step the real chip does it. That order
//! comes from fullsnes's "SNES APU Low Level Timings" chart (which RAM bytes and
//! registers the chip touches on each step T0-T31) and from blargg's and anomie's
//! hardware tests of when each register changes.
//!
//! Sound values: a "15-bit" sample is -16384..16383. The mixer uses 16-bit values.

/// The Gaussian interpolation table (512 entries), typed in from fullsnes.
/// It's a smooth bell-shaped curve used to blend 4 neighbouring samples together, which
/// is what gives SNES music its soft, slightly muffled sound.
#[rustfmt::skip]
pub static GAUSS: [i32; 512] = [
    0x000, 0x000, 0x000, 0x000, 0x000, 0x000, 0x000, 0x000, 0x000, 0x000, 0x000, 0x000, 0x000, 0x000, 0x000, 0x000,
    0x001, 0x001, 0x001, 0x001, 0x001, 0x001, 0x001, 0x001, 0x001, 0x001, 0x001, 0x002, 0x002, 0x002, 0x002, 0x002,
    0x002, 0x002, 0x003, 0x003, 0x003, 0x003, 0x003, 0x004, 0x004, 0x004, 0x004, 0x004, 0x005, 0x005, 0x005, 0x005,
    0x006, 0x006, 0x006, 0x006, 0x007, 0x007, 0x007, 0x008, 0x008, 0x008, 0x009, 0x009, 0x009, 0x00A, 0x00A, 0x00A,
    0x00B, 0x00B, 0x00B, 0x00C, 0x00C, 0x00D, 0x00D, 0x00E, 0x00E, 0x00F, 0x00F, 0x00F, 0x010, 0x010, 0x011, 0x011,
    0x012, 0x013, 0x013, 0x014, 0x014, 0x015, 0x015, 0x016, 0x017, 0x017, 0x018, 0x018, 0x019, 0x01A, 0x01B, 0x01B,
    0x01C, 0x01D, 0x01D, 0x01E, 0x01F, 0x020, 0x020, 0x021, 0x022, 0x023, 0x024, 0x024, 0x025, 0x026, 0x027, 0x028,
    0x029, 0x02A, 0x02B, 0x02C, 0x02D, 0x02E, 0x02F, 0x030, 0x031, 0x032, 0x033, 0x034, 0x035, 0x036, 0x037, 0x038,
    0x03A, 0x03B, 0x03C, 0x03D, 0x03E, 0x040, 0x041, 0x042, 0x043, 0x045, 0x046, 0x047, 0x049, 0x04A, 0x04C, 0x04D,
    0x04E, 0x050, 0x051, 0x053, 0x054, 0x056, 0x057, 0x059, 0x05A, 0x05C, 0x05E, 0x05F, 0x061, 0x063, 0x064, 0x066,
    0x068, 0x06A, 0x06B, 0x06D, 0x06F, 0x071, 0x073, 0x075, 0x076, 0x078, 0x07A, 0x07C, 0x07E, 0x080, 0x082, 0x084,
    0x086, 0x089, 0x08B, 0x08D, 0x08F, 0x091, 0x093, 0x096, 0x098, 0x09A, 0x09C, 0x09F, 0x0A1, 0x0A3, 0x0A6, 0x0A8,
    0x0AB, 0x0AD, 0x0AF, 0x0B2, 0x0B4, 0x0B7, 0x0BA, 0x0BC, 0x0BF, 0x0C1, 0x0C4, 0x0C7, 0x0C9, 0x0CC, 0x0CF, 0x0D2,
    0x0D4, 0x0D7, 0x0DA, 0x0DD, 0x0E0, 0x0E3, 0x0E6, 0x0E9, 0x0EC, 0x0EF, 0x0F2, 0x0F5, 0x0F8, 0x0FB, 0x0FE, 0x101,
    0x104, 0x107, 0x10B, 0x10E, 0x111, 0x114, 0x118, 0x11B, 0x11E, 0x122, 0x125, 0x129, 0x12C, 0x130, 0x133, 0x137,
    0x13A, 0x13E, 0x141, 0x145, 0x148, 0x14C, 0x150, 0x153, 0x157, 0x15B, 0x15F, 0x162, 0x166, 0x16A, 0x16E, 0x172,
    0x176, 0x17A, 0x17D, 0x181, 0x185, 0x189, 0x18D, 0x191, 0x195, 0x19A, 0x19E, 0x1A2, 0x1A6, 0x1AA, 0x1AE, 0x1B2,
    0x1B7, 0x1BB, 0x1BF, 0x1C3, 0x1C8, 0x1CC, 0x1D0, 0x1D5, 0x1D9, 0x1DD, 0x1E2, 0x1E6, 0x1EB, 0x1EF, 0x1F3, 0x1F8,
    0x1FC, 0x201, 0x205, 0x20A, 0x20F, 0x213, 0x218, 0x21C, 0x221, 0x226, 0x22A, 0x22F, 0x233, 0x238, 0x23D, 0x241,
    0x246, 0x24B, 0x250, 0x254, 0x259, 0x25E, 0x263, 0x267, 0x26C, 0x271, 0x276, 0x27B, 0x280, 0x284, 0x289, 0x28E,
    0x293, 0x298, 0x29D, 0x2A2, 0x2A6, 0x2AB, 0x2B0, 0x2B5, 0x2BA, 0x2BF, 0x2C4, 0x2C9, 0x2CE, 0x2D3, 0x2D8, 0x2DC,
    0x2E1, 0x2E6, 0x2EB, 0x2F0, 0x2F5, 0x2FA, 0x2FF, 0x304, 0x309, 0x30E, 0x313, 0x318, 0x31D, 0x322, 0x326, 0x32B,
    0x330, 0x335, 0x33A, 0x33F, 0x344, 0x349, 0x34E, 0x353, 0x357, 0x35C, 0x361, 0x366, 0x36B, 0x370, 0x374, 0x379,
    0x37E, 0x383, 0x388, 0x38C, 0x391, 0x396, 0x39B, 0x39F, 0x3A4, 0x3A9, 0x3AD, 0x3B2, 0x3B7, 0x3BB, 0x3C0, 0x3C5,
    0x3C9, 0x3CE, 0x3D2, 0x3D7, 0x3DC, 0x3E0, 0x3E5, 0x3E9, 0x3ED, 0x3F2, 0x3F6, 0x3FB, 0x3FF, 0x403, 0x408, 0x40C,
    0x410, 0x415, 0x419, 0x41D, 0x421, 0x425, 0x42A, 0x42E, 0x432, 0x436, 0x43A, 0x43E, 0x442, 0x446, 0x44A, 0x44E,
    0x452, 0x455, 0x459, 0x45D, 0x461, 0x465, 0x468, 0x46C, 0x470, 0x473, 0x477, 0x47A, 0x47E, 0x481, 0x485, 0x488,
    0x48C, 0x48F, 0x492, 0x496, 0x499, 0x49C, 0x49F, 0x4A2, 0x4A6, 0x4A9, 0x4AC, 0x4AF, 0x4B2, 0x4B5, 0x4B7, 0x4BA,
    0x4BD, 0x4C0, 0x4C3, 0x4C5, 0x4C8, 0x4CB, 0x4CD, 0x4D0, 0x4D2, 0x4D5, 0x4D7, 0x4D9, 0x4DC, 0x4DE, 0x4E0, 0x4E3,
    0x4E5, 0x4E7, 0x4E9, 0x4EB, 0x4ED, 0x4EF, 0x4F1, 0x4F3, 0x4F5, 0x4F6, 0x4F8, 0x4FA, 0x4FB, 0x4FD, 0x4FF, 0x500,
    0x502, 0x503, 0x504, 0x506, 0x507, 0x508, 0x50A, 0x50B, 0x50C, 0x50D, 0x50E, 0x50F, 0x510, 0x511, 0x511, 0x512,
    0x513, 0x514, 0x514, 0x515, 0x516, 0x516, 0x517, 0x517, 0x517, 0x518, 0x518, 0x518, 0x518, 0x518, 0x519, 0x519,
];

/// How many samples go by between envelope (or noise) steps, for each of the 32 rates.
/// Rate 0 means "never". From fullsnes / anomie's S-DSP document.
#[rustfmt::skip]
pub static RATE_PERIOD: [u16; 32] = [
    0, 2048, 1536, 1280, 1024, 768, 640, 512, 384, 320, 256, 192, 160, 128, 96, 80,
    64, 48, 40, 32, 24, 20, 16, 12, 10, 8, 6, 5, 4, 3, 2, 1,
];
/// The rates in each column of 3 are "out of step" with each other by these amounts,
/// so their steps don't all land on the same sample. (anomie's S-DSP document)
#[rustfmt::skip]
pub static RATE_OFFSET: [u16; 32] = [
    0, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536,
    0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0,
];
/// The shared rate counter counts down from this and wraps around (30720 = 2048 x 3 x 5,
/// so every period above divides into it evenly).
const COUNTER_RANGE: u16 = 30720;

// Register numbers. Voice registers are at (voice * $10) + these.
pub const VOLL: usize = 0x0;
pub const VOLR: usize = 0x1;
pub const PITCHL: usize = 0x2;
pub const PITCHH: usize = 0x3;
pub const SRCN: usize = 0x4;
pub const ADSR1: usize = 0x5;
pub const ADSR2: usize = 0x6;
pub const GAIN: usize = 0x7;
pub const ENVX: usize = 0x8;
pub const OUTX: usize = 0x9;
// Global registers.
pub const MVOLL: usize = 0x0c;
pub const MVOLR: usize = 0x1c;
pub const EVOLL: usize = 0x2c;
pub const EVOLR: usize = 0x3c;
pub const KON: usize = 0x4c;
pub const KOFF: usize = 0x5c;
pub const FLG: usize = 0x6c;
pub const ENDX: usize = 0x7c;
pub const EFB: usize = 0x0d;
pub const PMON: usize = 0x2d;
pub const NON: usize = 0x3d;
pub const EON: usize = 0x4d;
pub const DIR: usize = 0x5d;
pub const ESA: usize = 0x6d;
pub const EDL: usize = 0x7d;
/// FIR filter coefficient n is at register $nF.
pub const FIR: usize = 0x0f;

/// Which part of its envelope a voice is in.
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
pub enum EnvMode {
    Release,
    Attack,
    Decay,
    Sustain,
}

#[derive(Clone)]
pub struct Voice {
    /// The last 12 decoded samples (15-bit), in a ring. `buf_pos` is where the next
    /// 4 decoded samples will go, which is also where the oldest ones are.
    pub buf: [i16; 12],
    pub buf_pos: usize,
    /// Where we are in the sample: bits 12-15 pick which of the decoded samples
    /// we're on, bits 4-11 say how far between it and the next one (for blending).
    pub interp_pos: i32,
    /// The BRR block being decoded, and which byte of it is next (1-8; byte 0 is the header).
    pub brr_addr: u16,
    pub brr_offset: u16,
    /// After a key-on, the voice waits 5 samples before playing. Counts down 5..0.
    pub kon_delay: u8,
    pub env_mode: EnvMode,
    /// The envelope volume, 0..$7FF.
    pub env: i32,
    /// The envelope value before it was clamped (the "bent" GAIN mode looks at it).
    pub hidden_env: i32,
    /// ENVX value waiting to be written to the register.
    pub envx_out: u8,
}

impl Voice {
    fn new() -> Voice {
        Voice {
            buf: [0; 12],
            buf_pos: 0,
            interp_pos: 0,
            brr_addr: 0,
            brr_offset: 1,
            kon_delay: 0,
            env_mode: EnvMode::Release,
            env: 0,
            hidden_env: 0,
            envx_out: 0,
        }
    }
}

pub struct Dsp {
    /// The 128 registers, as the SPC700 sees them.
    pub regs: [u8; 128],
    pub voices: [Voice; 8],
    /// Which of the 32 steps (T0-T31) comes next.
    pub step: u8,
    /// The shared rate counter for envelopes and noise.
    pub counter: u16,
    /// KON and KOFF are only looked at every other sample. This flips each sample.
    pub every_other_sample: bool,
    /// The last value the SPC700 wrote to KON (bits get cleared once they've been used).
    pub kon_latch: u8,
    /// The KON bits being acted on this time.
    pub kon: u8,
    /// The noise generator: a 15-bit shift register.
    pub noise: i32,
    /// The last 8 samples read from the echo buffer (15-bit, left and right) for the FIR filter.
    pub echo_hist: [[i32; 2]; 8],
    pub echo_hist_pos: usize,
    /// Where we are in the echo buffer (bytes from ESA*$100), and how big it is.
    pub echo_offset: u16,
    pub echo_length: u16,

    // Values the chip copies out of the registers (or works out) on one step and uses
    // on a later step. Real hardware has latches like these; keeping them separate is
    // what makes register writes take effect at exactly the right moment.
    t_dir: u8,
    t_srcn: u8,
    t_dir_addr: u16,
    t_brr_next_addr: u16,
    t_adsr1: u8,
    t_pitch: i32,
    t_brr_header: u8,
    t_brr_byte: u8,
    t_output: i32,
    t_looped: u8,
    t_pmon: u8,
    t_non: u8,
    t_eon: u8,
    t_koff: u8,
    t_esa: u8,
    t_echo_flags: u8,
    t_echo_ptr: u16,
    main_out: [i32; 2],
    echo_out: [i32; 2],
    echo_in: [i32; 2],
    endx_buf: u8,
    envx_buf: u8,
    outx_buf: u8,

    /// Finished stereo samples (left, right, left, right...) at 32 kHz.
    pub output: Vec<i16>,
}

impl Default for Dsp {
    fn default() -> Self { Self::new() }
}

/// Squash a number into the 16-bit range (-32768..32767) instead of letting it wrap.
fn clamp16(v: i32) -> i32 {
    v.clamp(-0x8000, 0x7fff)
}

/// Does a step happen at this rate when the shared counter is at `counter`?
pub fn rate_fires(counter: u16, rate: u8) -> bool {
    let rate = rate as usize;
    rate != 0 && (counter + RATE_OFFSET[rate]).is_multiple_of(RATE_PERIOD[rate])
}

fn read16(ram: &[u8; 0x10000], addr: u16) -> u16 {
    ram[addr as usize] as u16 | (ram[addr.wrapping_add(1) as usize] as u16) << 8
}

impl Dsp {
    pub fn new() -> Dsp {
        let mut dsp = Dsp {
            regs: [0; 128],
            voices: std::array::from_fn(|_| Voice::new()),
            step: 0,
            counter: 0,
            every_other_sample: true,
            kon_latch: 0,
            kon: 0,
            noise: 0x4000,
            echo_hist: [[0; 2]; 8],
            echo_hist_pos: 0,
            echo_offset: 0,
            echo_length: 0,
            t_dir: 0,
            t_srcn: 0,
            t_dir_addr: 0,
            t_brr_next_addr: 0,
            t_adsr1: 0,
            t_pitch: 0,
            t_brr_header: 0,
            t_brr_byte: 0,
            t_output: 0,
            t_looped: 0,
            t_pmon: 0,
            t_non: 0,
            t_eon: 0,
            t_koff: 0,
            t_esa: 0,
            t_echo_flags: 0,
            t_echo_ptr: 0,
            main_out: [0; 2],
            echo_out: [0; 2],
            echo_in: [0; 2],
            endx_buf: 0,
            envx_buf: 0,
            outx_buf: 0,
            output: Vec::new(),
        };
        // On reset FLG is $E0: all voices off, muted, echo writes off.
        dsp.regs[FLG] = 0xe0;
        dsp
    }

    /// The SPC700 reads a register (through $F3).
    pub fn read(&self, addr: u8) -> u8 {
        self.regs[(addr & 0x7f) as usize]
    }

    /// The SPC700 writes a register (through $F3). Addresses $80-$FF are read-only.
    pub fn write(&mut self, addr: u8, value: u8) {
        if addr >= 0x80 { return; }
        let r = addr as usize;
        self.regs[r] = value;
        match r {
            KON => self.kon_latch = value,
            // Writing anything to ENDX clears all its bits.
            ENDX => {
                self.regs[ENDX] = 0;
                self.endx_buf = 0;
            }
            // ENVX and OUTX can be written, but the chip overwrites them again soon.
            _ if r & 0x0f == ENVX => self.envx_buf = value,
            _ if r & 0x0f == OUTX => self.outx_buf = value,
            _ => {}
        }
    }

    /// Put register values straight in, the way a saved .spc snapshot stores them.
    pub fn load_regs(&mut self, regs: &[u8; 128]) {
        self.regs = *regs;
        self.kon_latch = regs[KON];
        self.t_dir = regs[DIR];
        self.t_esa = regs[ESA];
        self.endx_buf = regs[ENDX];
    }

    fn vreg(&self, v: usize, r: usize) -> u8 {
        self.regs[v * 0x10 + r]
    }

    /// Does an envelope/noise step happen at this rate on this sample?
    fn rate_fires(&self, rate: u8) -> bool {
        rate_fires(self.counter, rate)
    }

    /// Run one of the 32 steps (one SPC700 cycle's worth of DSP work).
    /// `ram_writable` is false if the SPC700's TEST register has turned RAM writes off.
    pub fn clock(&mut self, ram: &mut [u8; 0x10000], ram_writable: bool) {
        // Voice jobs on each step. Each voice does V1..V9 in order, and the voices are
        // staggered 3 steps apart. (fullsnes "Low Level Timings": e.g. T1 is where voice 1
        // reads its sample directory entry and voice 0 does its right-side volume.)
        match self.step {
            0 => { self.v4(0, ram); self.v1(2); }
            1 => { self.v5(0); self.v2(1, ram); }
            2 => { self.v6(0); self.v3(1, ram); }
            3 => { self.v7(0); self.v4(1, ram); self.v1(3); }
            4 => { self.v8(0); self.v5(1); self.v2(2, ram); }
            5 => { self.v9(0); self.v6(1); self.v3(2, ram); }
            6 => { self.v7(1); self.v4(2, ram); self.v1(4); }
            7 => { self.v8(1); self.v5(2); self.v2(3, ram); }
            8 => { self.v9(1); self.v6(2); self.v3(3, ram); }
            9 => { self.v7(2); self.v4(3, ram); self.v1(5); }
            10 => { self.v8(2); self.v5(3); self.v2(4, ram); }
            11 => { self.v9(2); self.v6(3); self.v3(4, ram); }
            12 => { self.v7(3); self.v4(4, ram); self.v1(6); }
            13 => { self.v8(3); self.v5(4); self.v2(5, ram); }
            14 => { self.v9(3); self.v6(4); self.v3(5, ram); }
            15 => { self.v7(4); self.v4(5, ram); self.v1(7); }
            16 => { self.v8(4); self.v5(5); self.v2(6, ram); }
            17 => { self.v9(4); self.v6(5); self.v3(6, ram); }
            18 => { self.v1(0); self.v7(5); self.v4(6, ram); }
            19 => { self.v8(5); self.v5(6); self.v2(7, ram); }
            20 => { self.v9(5); self.v6(6); self.v3(7, ram); }
            21 => { self.v1(1); self.v7(6); self.v4(7, ram); }
            22 => { self.v8(6); self.v5(7); self.v2(0, ram); }
            // Voice 0's V3 is split up around the echo work.
            23 => { self.v3a(0); self.v9(6); self.v6(7); self.echo_read_left(ram); }
            24 => { self.v7(7); self.echo_read_right(ram); }
            25 => { self.v8(7); self.echo_fir_middle(); }
            26 => { self.v3b(0, ram); self.v9(7); self.echo_fir_last(); }
            27 => self.echo_mix_left(),
            28 => { self.t_pmon = self.regs[PMON] & 0xfe; self.echo_output(); }
            29 => {
                self.t_non = self.regs[NON];
                self.t_eon = self.regs[EON];
                self.t_dir = self.regs[DIR];
                self.t_echo_flags = self.regs[FLG];
            }
            30 => { self.kon_poll_first(); self.echo_write_left(ram, ram_writable); }
            _ => { self.kon_poll_second(); self.v3c(0); self.echo_write_right(ram, ram_writable); }
        }
        self.step = (self.step + 1) & 31;
    }

    // ---------- the 9 voice jobs ----------

    /// V1: work out where the previous voice's sample directory entry is (using the source
    /// number read last time), then read this voice's source number (VxSRCN).
    /// (The pairs line up because V2 of that voice always comes right after.)
    fn v1(&mut self, v: usize) {
        self.t_dir_addr = (self.t_dir as u16) << 8 | (self.t_srcn as u16) << 2;
        self.t_srcn = self.vreg(v, SRCN);
    }

    /// V2: read the sample's address from the directory (the start address if the voice
    /// was just keyed on, otherwise the loop address), and ADSR1 and the low byte of pitch.
    fn v2(&mut self, v: usize, ram: &[u8; 0x10000]) {
        let mut entry = self.t_dir_addr;
        if self.voices[v].kon_delay == 0 { entry = entry.wrapping_add(2); }
        self.t_brr_next_addr = read16(ram, entry);
        self.t_adsr1 = self.vreg(v, ADSR1);
        self.t_pitch = self.vreg(v, PITCHL) as i32;
    }

    fn v3(&mut self, v: usize, ram: &[u8; 0x10000]) {
        self.v3a(v);
        self.v3b(v, ram);
        self.v3c(v);
    }

    /// V3a: the high 6 bits of the pitch.
    fn v3a(&mut self, v: usize) {
        self.t_pitch += ((self.vreg(v, PITCHH) & 0x3f) as i32) << 8;
    }

    /// V3b: read the BRR block header and the next byte of sample data.
    fn v3b(&mut self, v: usize, ram: &[u8; 0x10000]) {
        let voice = &self.voices[v];
        self.t_brr_byte = ram[voice.brr_addr.wrapping_add(voice.brr_offset) as usize];
        self.t_brr_header = ram[voice.brr_addr as usize];
    }

    /// V3c: the big one. Pitch modulation, key on/off, blending the samples together,
    /// noise, and the envelope.
    fn v3c(&mut self, v: usize) {
        let bit = 1u8 << v;
        // Pitch modulation: the previous voice's output bends this voice's pitch.
        // (t_output still holds the previous voice's output at this point.)
        if self.t_pmon & bit != 0 {
            self.t_pitch += ((self.t_output >> 5) * self.t_pitch) >> 10;
        }

        // Just keyed on: a 5-sample warm-up where the decoder fills up with the first samples.
        if self.voices[v].kon_delay > 0 {
            let voice = &mut self.voices[v];
            if voice.kon_delay == 5 {
                voice.brr_addr = self.t_brr_next_addr;
                voice.brr_offset = 1;
                voice.buf_pos = 0;
                self.t_brr_header = 0; // the header isn't looked at on this first sample
            }
            voice.env = 0;
            voice.hidden_env = 0;
            voice.kon_delay -= 1;
            // Samples 2-4 of the warm-up each decode 4 more samples (by pretending we're
            // a whole 4 samples along); the others stay put.
            voice.interp_pos = if voice.kon_delay & 3 != 0 { 0x4000 } else { 0 };
            self.t_pitch = 0;
        }

        // Blend the samples (or use noise instead), then apply the envelope.
        let mut output = self.interpolate(v);
        if self.t_non & bit != 0 {
            output = (self.noise << 1) as i16 as i32;
        }
        let voice = &mut self.voices[v];
        self.t_output = ((output * voice.env) >> 11) & !1;
        voice.envx_out = (voice.env >> 4) as u8;

        // Soft reset (FLG bit 7), or a BRR block with the "end + mute" code, silences
        // the voice right away.
        if self.regs[FLG] & 0x80 != 0 || self.t_brr_header & 3 == 1 {
            voice.env_mode = EnvMode::Release;
            voice.env = 0;
        }

        // Key off and key on (only every other sample).
        if self.every_other_sample {
            if self.t_koff & bit != 0 {
                voice.env_mode = EnvMode::Release;
            }
            if self.kon & bit != 0 {
                voice.kon_delay = 5;
                voice.env_mode = EnvMode::Attack;
            }
        }

        if self.voices[v].kon_delay == 0 {
            self.run_envelope(v);
        }
    }

    /// V4: decode more BRR samples if needed, move along by the pitch, and mix the
    /// voice into the left side.
    fn v4(&mut self, v: usize, ram: &[u8; 0x10000]) {
        self.t_looped = 0;
        if self.voices[v].interp_pos >= 0x4000 {
            self.decode_brr(v, ram);
            let voice = &mut self.voices[v];
            voice.brr_offset += 2;
            if voice.brr_offset >= 9 {
                // Finished this 9-byte block: on to the next one, or back to the loop
                // point if this block had the "end" flag (which also sets ENDX).
                voice.brr_addr = voice.brr_addr.wrapping_add(9);
                if self.t_brr_header & 1 != 0 {
                    voice.brr_addr = self.t_brr_next_addr;
                    self.t_looped = 1 << v;
                }
                voice.brr_offset = 1;
            }
        }
        // Move forward by the pitch. (It can't get more than 8 samples ahead.)
        let voice = &mut self.voices[v];
        voice.interp_pos = ((voice.interp_pos & 0x3fff) + self.t_pitch).min(0x7fff);
        self.voice_output(v, 0);
    }

    /// V5: mix into the right side, and work out the new ENDX bits.
    fn v5(&mut self, v: usize) {
        self.voice_output(v, 1);
        let mut endx = self.regs[ENDX] | self.t_looped;
        // Keying on clears the voice's ENDX bit.
        if self.voices[v].kon_delay == 5 { endx &= !(1 << v); }
        self.endx_buf = endx;
    }

    /// V6: get the voice's OUTX value ready.
    fn v6(&mut self, _v: usize) {
        self.outx_buf = (self.t_output >> 8) as u8;
    }

    /// V7: write ENDX, and get ENVX ready.
    fn v7(&mut self, v: usize) {
        self.regs[ENDX] = self.endx_buf;
        self.envx_buf = self.voices[v].envx_out;
    }

    /// V8: write OUTX.
    fn v8(&mut self, v: usize) {
        self.regs[v * 0x10 + OUTX] = self.outx_buf;
    }

    /// V9: write ENVX.
    fn v9(&mut self, v: usize) {
        self.regs[v * 0x10 + ENVX] = self.envx_buf;
    }

    /// Add this voice (at its volume) into the main mix, and the echo mix if EON is on.
    fn voice_output(&mut self, v: usize, side: usize) {
        let vol = self.vreg(v, VOLL + side) as i8 as i32;
        let amp = (self.t_output * vol) >> 7;
        self.main_out[side] = clamp16(self.main_out[side] + amp);
        if self.t_eon & (1 << v) != 0 {
            self.echo_out[side] = clamp16(self.echo_out[side] + amp);
        }
    }

    // ---------- BRR decoding ----------

    /// Decode the next 4 samples (2 bytes) of the voice's BRR block into its ring buffer.
    ///
    /// A BRR block is 9 bytes: a header, then 16 four-bit "nibbles". The header says how
    /// far to shift each nibble left (its loudness) and which filter to use. The filters
    /// predict each sample from the 2 before it, so the nibbles only have to store the
    /// small difference. (fullsnes "BRR Samples" has the exact formulas.)
    fn decode_brr(&mut self, v: usize, ram: &[u8; 0x10000]) {
        let voice = &mut self.voices[v];
        let second = ram[voice.brr_addr.wrapping_add(voice.brr_offset).wrapping_add(1) as usize];
        let nibbles = (self.t_brr_byte as u16) << 8 | second as u16;
        let header = self.t_brr_header;
        let shift = header >> 4;
        let filter = (header >> 2) & 3;
        for k in 0..4 {
            // Sign-extend the nibble: -8..7.
            let nibble = ((nibbles << (k * 4)) as i16 >> 12) as i32;
            let mut s = if shift <= 12 {
                (nibble << shift) >> 1
            } else {
                // Shifts 13-15 act like 12 with the nibble squashed to 0 or -1.
                (nibble >> 3) << 11
            };
            let old = voice.buf[(voice.buf_pos + 11) % 12] as i32;
            let older = voice.buf[(voice.buf_pos + 10) % 12] as i32;
            s += match filter {
                0 => 0,
                1 => old + ((-old) >> 4),
                2 => old * 2 + ((-old * 3) >> 5) - older + (older >> 4),
                _ => old * 2 + ((-old * 13) >> 6) - older + ((older * 3) >> 4),
            };
            // Clamp to 16 bits, then keep just 15 bits (the top bit is lost, which is a
            // real hardware glitch that some games' sounds depend on).
            let s = ((clamp16(s) << 1) as i16) >> 1;
            voice.buf[voice.buf_pos] = s;
            voice.buf_pos = (voice.buf_pos + 1) % 12;
        }
    }

    /// Gaussian interpolation: blend 4 samples in a row, weighted by how far between
    /// them we are. Returns a 16-bit value (with the bottom bit 0).
    fn interpolate(&self, v: usize) -> i32 {
        let voice = &self.voices[v];
        let i = ((voice.interp_pos >> 4) & 0xff) as usize;
        let start = voice.buf_pos + (voice.interp_pos >> 12) as usize;
        let s = |k: usize| voice.buf[(start + k) % 12] as i32;
        let mut out = (GAUSS[255 - i] * s(0)) >> 10;
        out += (GAUSS[511 - i] * s(1)) >> 10;
        out += (GAUSS[256 + i] * s(2)) >> 10;
        // The chip only has 16 bits here, so this can wrap around (a real glitch).
        out = out as i16 as i32;
        out += (GAUSS[i] * s(3)) >> 10;
        // The last add is clamped instead. Then back down to 15 bits.
        clamp16(out) & !1
    }

    // ---------- envelopes ----------

    /// Work out this voice's envelope for the next sample.
    fn run_envelope(&mut self, v: usize) {
        let adsr1 = self.t_adsr1;
        let mut env_data = self.vreg(v, ADSR2);
        let gain = self.vreg(v, GAIN);
        let counter = self.counter;
        let voice = &mut self.voices[v];
        let mut env = voice.env;

        if voice.env_mode == EnvMode::Release {
            // Release: down by 8 every sample, no matter what.
            voice.env = (env - 8).max(0);
            return;
        }

        let rate;
        if adsr1 & 0x80 != 0 {
            // ADSR mode.
            if voice.env_mode >= EnvMode::Decay {
                // Decay and sustain both curve down: lose 1/256 of the level each step.
                env -= 1;
                env -= env >> 8;
                rate = if voice.env_mode == EnvMode::Decay {
                    ((adsr1 >> 3) & 0x0e) + 0x10
                } else {
                    env_data & 0x1f
                };
            } else {
                // Attack: straight up by 32 each step (or 1024 at the fastest rate).
                rate = (adsr1 & 0x0f) * 2 + 1;
                env += if rate < 31 { 0x20 } else { 0x400 };
            }
        } else {
            // GAIN mode.
            env_data = gain;
            let mode = gain >> 5;
            if mode < 4 {
                // Direct: set the level, right now.
                env = gain as i32 * 0x10;
                rate = 31;
            } else {
                rate = gain & 0x1f;
                match mode {
                    4 => env -= 0x20,                           // straight down
                    5 => { env -= 1; env -= env >> 8; }          // curve down
                    6 => env += 0x20,                           // straight up
                    _ => {
                        // "Bent line" up: fast until $600, then slow.
                        env += if (voice.hidden_env as u32) < 0x600 { 0x20 } else { 0x08 };
                    }
                }
            }
        }

        // Decay turns into sustain once the level gets down to the sustain level.
        // (In GAIN mode the chip still does this check, reading the GAIN register by mistake.)
        if env >> 8 == (env_data >> 5) as i32 && voice.env_mode == EnvMode::Decay {
            voice.env_mode = EnvMode::Sustain;
        }
        voice.hidden_env = env;
        // Keep it in 0..$7FF. Hitting the top ends the attack.
        if !(0..=0x7ff).contains(&env) {
            env = if env < 0 { 0 } else { 0x7ff };
            if voice.env_mode == EnvMode::Attack {
                voice.env_mode = EnvMode::Decay;
            }
        }
        // The level only actually changes on the samples where this rate "ticks".
        // (Everything above happens every sample, though, mode changes included.)
        if rate_fires(counter, rate) {
            voice.env = env;
        }
    }

    // ---------- KON / KOFF / noise (steps 30 and 31) ----------

    fn kon_poll_first(&mut self) {
        self.every_other_sample = !self.every_other_sample;
        if self.every_other_sample {
            // The KON bits that were acted on last time are cleared from the latch.
            self.kon_latch &= !self.kon;
        }
    }

    fn kon_poll_second(&mut self) {
        if self.every_other_sample {
            self.kon = self.kon_latch;
            self.t_koff = self.regs[KOFF];
        }
        // Tick the shared rate counter.
        self.counter = if self.counter == 0 { COUNTER_RANGE - 1 } else { self.counter - 1 };
        // Noise: shift right, feeding bit0 XOR bit1 back in at the top.
        if self.rate_fires(self.regs[FLG] & 0x1f) {
            let feedback = (self.noise ^ (self.noise >> 1)) & 1;
            self.noise = (self.noise >> 1) | feedback << 14;
        }
    }

    // ---------- echo ----------
    //
    // The echo buffer is a ring of 4-byte entries (left, right; 16 bits each) in sound
    // RAM at ESA*$100, EDL*2 KB long. Every sample the oldest entry is read out and goes
    // through an 8-tap FIR filter (a weighted sum of the last 8 entries read), and then
    // that spot gets overwritten with the new echo input (the voices with EON on, plus
    // some of the filtered echo fed back in, by EFB).

    fn fir_tap(&self, tap: usize, side: usize) -> i32 {
        let coef = self.regs[tap * 0x10 + FIR] as i8 as i32;
        // Tap 0 gets the oldest sample, tap 7 the newest.
        (self.echo_hist[(self.echo_hist_pos + tap + 1) & 7][side] * coef) >> 6
    }

    fn echo_read(&mut self, ram: &[u8; 0x10000], side: usize) {
        let s = read16(ram, self.t_echo_ptr.wrapping_add(side as u16 * 2)) as i16 as i32;
        self.echo_hist[self.echo_hist_pos][side] = s >> 1;
    }

    /// T23: read the left echo sample; FIR tap 0.
    fn echo_read_left(&mut self, ram: &[u8; 0x10000]) {
        self.echo_hist_pos = (self.echo_hist_pos + 1) & 7;
        self.t_echo_ptr = ((self.t_esa as u16) << 8).wrapping_add(self.echo_offset);
        self.echo_read(ram, 0);
        self.echo_in = [self.fir_tap(0, 0), self.fir_tap(0, 1)];
    }

    /// T24: read the right echo sample; FIR taps 1 and 2.
    fn echo_read_right(&mut self, ram: &[u8; 0x10000]) {
        for side in 0..2 {
            self.echo_in[side] += self.fir_tap(1, side) + self.fir_tap(2, side);
        }
        self.echo_read(ram, 1);
    }

    /// T25: FIR taps 3, 4 and 5.
    fn echo_fir_middle(&mut self) {
        for side in 0..2 {
            self.echo_in[side] += self.fir_tap(3, side) + self.fir_tap(4, side) + self.fir_tap(5, side);
        }
    }

    /// T26: FIR taps 6 and 7. The sum wraps at 16 bits before the last tap, and the last
    /// tap's add is clamped instead (the chip really does it this unevenly).
    fn echo_fir_last(&mut self) {
        for side in 0..2 {
            let mut s = (self.echo_in[side] + self.fir_tap(6, side)) as i16 as i32;
            s += self.fir_tap(7, side) as i16 as i32;
            self.echo_in[side] = clamp16(s) & !1;
        }
    }

    /// Main volume plus echo volume, for one side.
    fn mixed_output(&self, side: usize) -> i32 {
        let mvol = self.regs[MVOLL + side * 0x10] as i8 as i32;
        let evol = self.regs[EVOLL + side * 0x10] as i8 as i32;
        let main = ((self.main_out[side] * mvol) >> 7) as i16 as i32;
        let echo = ((self.echo_in[side] * evol) >> 7) as i16 as i32;
        clamp16(main + echo)
    }

    /// T27: the final left output, and the echo feedback for both sides.
    fn echo_mix_left(&mut self) {
        self.main_out[0] = self.mixed_output(0);
        let efb = self.regs[EFB] as i8 as i32;
        for side in 0..2 {
            let fb = ((self.echo_in[side] * efb) >> 7) as i16 as i32;
            self.echo_out[side] = clamp16(self.echo_out[side] + fb) & !1;
        }
    }

    /// T28: the final right output. Out goes the finished stereo sample!
    fn echo_output(&mut self) {
        let mut left = self.main_out[0];
        let mut right = self.mixed_output(1);
        self.main_out = [0, 0];
        if self.regs[FLG] & 0x40 != 0 {
            // Muted.
            left = 0;
            right = 0;
        }
        self.output.push(left as i16);
        self.output.push(right as i16);
    }

    /// T30: move along the echo buffer, and write the left echo sample.
    fn echo_write_left(&mut self, ram: &mut [u8; 0x10000], ram_writable: bool) {
        self.t_esa = self.regs[ESA];
        // A new EDL only takes effect when we're back at the start of the buffer.
        if self.echo_offset == 0 {
            self.echo_length = ((self.regs[EDL] & 0x0f) as u16) << 11;
        }
        self.echo_offset += 4;
        if self.echo_offset >= self.echo_length {
            self.echo_offset = 0;
        }
        self.echo_write(ram, ram_writable, 0);
        self.t_echo_flags = self.regs[FLG];
    }

    /// T31: write the right echo sample.
    fn echo_write_right(&mut self, ram: &mut [u8; 0x10000], ram_writable: bool) {
        self.echo_write(ram, ram_writable, 1);
    }

    fn echo_write(&mut self, ram: &mut [u8; 0x10000], ram_writable: bool, side: usize) {
        // FLG bit 5 turns echo buffer writes off.
        if self.t_echo_flags & 0x20 == 0 && ram_writable {
            let addr = self.t_echo_ptr.wrapping_add(side as u16 * 2);
            let v = self.echo_out[side] as u16;
            ram[addr as usize] = v as u8;
            ram[addr.wrapping_add(1) as usize] = (v >> 8) as u8;
        }
        self.echo_out[side] = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rig {
        dsp: Dsp,
        ram: Box<[u8; 0x10000]>,
    }

    impl Rig {
        /// A DSP with voice 0 set up to play a looping one-block BRR sample at $0300
        /// (directory at $0200), full volume, direct GAIN, echo writes off.
        fn new(brr_block: [u8; 9]) -> Rig {
            let mut rig = Rig { dsp: Dsp::new(), ram: Box::new([0; 0x10000]) };
            rig.ram[0x200..0x204].copy_from_slice(&[0x00, 0x03, 0x00, 0x03]); // start=loop=$0300
            rig.ram[0x300..0x309].copy_from_slice(&brr_block);
            for (r, v) in [
                (DIR, 0x02), (SRCN, 0), (PITCHL, 0x00), (PITCHH, 0x10), (VOLL, 0x7f), (VOLR, 0x7f),
                (ADSR1, 0x00), (GAIN, 0x7f), (MVOLL, 0x7f), (MVOLR, 0x7f), (FLG, 0x20), (KOFF, 0),
            ] {
                rig.dsp.write(r as u8, v);
            }
            // Let the DSP pick up DIR etc. before keying on.
            rig.samples(2);
            rig
        }
        fn samples(&mut self, n: usize) {
            for _ in 0..n * 32 { self.dsp.clock(&mut self.ram, true); }
        }
        fn key_on(&mut self, voices: u8) {
            self.dsp.write(KON as u8, voices);
        }
    }

    /// Decode one block's first 4 samples with the given "previous two" samples.
    fn decode(header: u8, bytes: [u8; 2], old: i16, older: i16) -> [i16; 4] {
        let mut dsp = Dsp::new();
        let mut ram = Box::new([0u8; 0x10000]);
        ram[0x1000] = header;
        ram[0x1001] = bytes[0];
        ram[0x1002] = bytes[1];
        dsp.voices[0].brr_addr = 0x1000;
        dsp.voices[0].brr_offset = 1;
        dsp.voices[0].buf[11] = old;
        dsp.voices[0].buf[10] = older;
        dsp.v3b(0, &ram);
        dsp.decode_brr(0, &ram);
        let b = dsp.voices[0].buf;
        [b[0], b[1], b[2], b[3]]
    }

    #[test]
    fn brr_shift_and_nibbles() {
        // Filter 0, shift 12: nibble 7 -> (7 << 12) >> 1 = 14336, nibble -8 -> -16384.
        assert_eq!(decode(0xc0, [0x78, 0x01], 0, 0), [14336, -16384, 0, 2048]);
        // Shift 0 loses the bottom bit: 7 -> 3, -1 -> -1.
        assert_eq!(decode(0x00, [0x7f, 0x10], 0, 0), [3, -1, 0, 0]);
        // Shifts 13-15 act like nibble>>3 at shift 12: positive -> 0, negative -> -2048.
        assert_eq!(decode(0xd0, [0x78, 0xf1], 0, 0), [0, -2048, -2048, 0]);
    }

    #[test]
    fn brr_filters() {
        // Filter 1: new = s + old - old/16 (rounded the hardware way).
        let out = decode(0x04, [0x00, 0x00], 1600, 0);
        assert_eq!(out[0], 1600 + ((-1600) >> 4)); // 1500
        assert_eq!(out[1], 1500 + ((-1500) >> 4));
        // Filter 2: new = s + 2*old - 3*old/32 - older + older/16.
        let (old, older) = (1000i32, 800i32);
        let want = 2 * old + ((-old * 3) >> 5) - older + (older >> 4);
        assert_eq!(decode(0x08, [0x00, 0x00], old as i16, older as i16)[0] as i32, want);
        // Filter 3: new = s + 2*old - 13*old/64 - older + 3*older/16.
        let want = 2 * old + ((-old * 13) >> 6) - older + ((older * 3) >> 4);
        assert_eq!(decode(0x0c, [0x00, 0x00], old as i16, older as i16)[0] as i32, want);
    }

    #[test]
    fn brr_15_bit_wraparound() {
        // 14336 + 16383 - 1024 = 29695 doesn't fit in 15 bits: it wraps to negative
        // (fullsnes: "+4000h..+7FFFh becomes -4000h..-1").
        assert_eq!(decode(0xc4, [0x70, 0x00], 16383, 0)[0], -3073); // 29695 - 32768
        // Big overflow: clamped to +7FFF first, then wrapped -> -1.
        assert_eq!(decode(0xc8, [0x70, 0x00], 16383, -16384)[0], -1);
    }

    #[test]
    fn gauss_table_sums() {
        // Each set of 4 weights should add up to about 2048 ($800), i.e. 1.0.
        for i in 0..256 {
            let sum = GAUSS[i] + GAUSS[255 - i] + GAUSS[256 + i] + GAUSS[511 - i];
            assert!((0x7ff..=0x801).contains(&sum), "i={i} sum={sum:x}");
        }
        assert_eq!(GAUSS[511], 0x519);
        assert_eq!(GAUSS[0], 0);
    }

    #[test]
    fn interpolation_of_flat_signal() {
        let mut dsp = Dsp::new();
        dsp.voices[0].buf = [1000; 12];
        for pos in [0, 0x123, 0x800, 0xff0] {
            dsp.voices[0].interp_pos = pos;
            let out = dsp.interpolate(0);
            // 16-bit result of a 15-bit 1000 is about 2000.
            assert!((1990..=2002).contains(&out), "pos {pos:x}: {out}");
        }
    }

    #[test]
    fn rate_table_timing() {
        // Rate 31 fires every sample, rate 1 every 2048, rate 0 never.
        let count = |rate: u8| (0..COUNTER_RANGE).filter(|&c| rate_fires(c, rate)).count();
        assert_eq!(count(31), 30720);
        assert_eq!(count(1), 15);
        assert_eq!(count(0), 0);
        for rate in 1..32u8 {
            assert_eq!(count(rate), COUNTER_RANGE as usize / RATE_PERIOD[rate as usize] as usize);
        }
    }

    /// A one-block looping square wave: 8 samples of +7, 8 of -7, shift 12.
    const SQUARE: [u8; 9] = [0xc3, 0x77, 0x77, 0x77, 0x77, 0x99, 0x99, 0x99, 0x99];

    #[test]
    fn key_on_delay_and_direct_gain() {
        let mut rig = Rig::new(SQUARE);
        rig.key_on(1);
        // KON is only looked at every other sample, then there's the 5-sample warm-up.
        let mut silent = 0;
        while rig.dsp.regs[ENVX] == 0 {
            rig.samples(1);
            silent += 1;
            assert!(silent < 20);
        }
        assert!((6..=9).contains(&silent), "{silent} samples before the envelope started");
        // Direct GAIN $7F: envelope = $7F0, ENVX shows its top 7 bits.
        rig.samples(2);
        assert_eq!(rig.dsp.voices[0].env, 0x7f0);
        assert_eq!(rig.dsp.regs[ENVX], 0x7f);
    }

    #[test]
    fn square_wave_comes_out_at_the_right_pitch() {
        let mut rig = Rig::new(SQUARE);
        rig.key_on(1);
        rig.samples(100);
        rig.dsp.output.clear();
        rig.samples(3200); // 0.1 s
        let left: Vec<i16> = rig.dsp.output.iter().step_by(2).copied().collect();
        let crossings = left.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
        // Pitch $1000 = one BRR sample per output sample; 16 samples per wave = 2000 Hz,
        // so 200 waves (400 crossings) in 0.1 s.
        assert!((398..=402).contains(&crossings), "{crossings} crossings");
        let peak = left.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(peak > 10000, "peak {peak}");
        assert_eq!(rig.dsp.output.len(), 6400);
    }

    #[test]
    fn half_pitch_is_an_octave_down() {
        let mut rig = Rig::new(SQUARE);
        rig.dsp.write(PITCHH as u8, 0x08);
        rig.key_on(1);
        rig.samples(100);
        rig.dsp.output.clear();
        rig.samples(3200);
        let left: Vec<i16> = rig.dsp.output.iter().step_by(2).copied().collect();
        let crossings = left.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
        assert!((198..=202).contains(&crossings), "{crossings} crossings");
    }

    #[test]
    fn endx_set_at_end_and_cleared_by_key_on() {
        let mut rig = Rig::new(SQUARE);
        rig.dsp.write(ENDX as u8, 0);
        rig.key_on(1);
        rig.samples(4);
        assert_eq!(rig.dsp.regs[ENDX] & 1, 0, "cleared by key on");
        rig.samples(30);
        assert_eq!(rig.dsp.regs[ENDX] & 1, 1, "set after the end block");
        rig.dsp.write(ENDX as u8, 0x55); // any write clears every bit
        assert_eq!(rig.dsp.regs[ENDX], 0);
    }

    #[test]
    fn end_without_loop_mutes_the_voice() {
        let mut block = SQUARE;
        block[0] = 0xc1; // end, no loop
        let mut rig = Rig::new(block);
        rig.key_on(1);
        rig.samples(40);
        assert_eq!(rig.dsp.voices[0].env_mode, EnvMode::Release);
        assert_eq!(rig.dsp.voices[0].env, 0);
        assert_eq!(rig.dsp.regs[ENDX] & 1, 1);
    }

    #[test]
    fn adsr_fastest_attack_then_decay_to_sustain() {
        let mut rig = Rig::new(SQUARE);
        // Attack 15 (+$400 per sample), decay 7 (rate 30: every 2 samples), sustain level
        // 3 (= $400), sustain rate 0 (hold forever).
        rig.dsp.write(ADSR1 as u8, 0x80 | 0x70 | 0x0f);
        rig.dsp.write(ADSR2 as u8, 0x60);
        rig.key_on(1);
        let mut saw_max = false;
        for _ in 0..400 {
            rig.samples(1);
            saw_max |= rig.dsp.voices[0].env == 0x7ff;
        }
        assert!(saw_max, "attack reaches the top ($7FF)");
        let v = &rig.dsp.voices[0];
        assert_eq!(v.env_mode, EnvMode::Sustain);
        // Sustain starts when the top 3 bits of the level match the sustain level.
        assert!((3..=4).contains(&(v.env >> 8)), "env {:x}", v.env);
        let held = v.env;
        rig.samples(500);
        assert_eq!(rig.dsp.voices[0].env, held, "sustain rate 0 holds");
    }

    #[test]
    fn slow_attack_takes_about_4_seconds() {
        let mut rig = Rig::new(SQUARE);
        rig.dsp.write(ADSR1 as u8, 0x80); // attack 0 = rate 1 = +32 every 2048 samples
        rig.dsp.write(ADSR2 as u8, 0xe0);
        rig.key_on(1);
        let mut n = 0;
        while rig.dsp.voices[0].env_mode == EnvMode::Attack || rig.dsp.voices[0].kon_delay > 0 || n < 10 {
            rig.samples(64);
            n += 64;
            assert!(n < 200_000);
        }
        // 64 steps x 2048 samples = 131072 samples = 4.1 s (fullsnes says 4100 ms).
        assert!((129_000..=133_200).contains(&n), "{n} samples");
    }

    #[test]
    fn key_off_releases_by_8_per_sample() {
        let mut rig = Rig::new(SQUARE);
        rig.key_on(1);
        rig.samples(20);
        assert_eq!(rig.dsp.voices[0].env, 0x7f0);
        rig.dsp.write(KOFF as u8, 1);
        rig.samples(3);
        assert_eq!(rig.dsp.voices[0].env_mode, EnvMode::Release);
        let a = rig.dsp.voices[0].env;
        rig.samples(10);
        assert_eq!(rig.dsp.voices[0].env, a - 80);
        rig.samples(300);
        assert_eq!(rig.dsp.voices[0].env, 0);
    }

    #[test]
    fn gain_modes() {
        // Linear increase, rate 31: +32 each sample until $7FF.
        let mut rig = Rig::new(SQUARE);
        rig.dsp.write(GAIN as u8, 0xc0 | 31);
        rig.key_on(1);
        rig.samples(12);
        let e1 = rig.dsp.voices[0].env;
        rig.samples(1);
        assert_eq!(rig.dsp.voices[0].env - e1, 32);
        rig.samples(100);
        assert_eq!(rig.dsp.voices[0].env, 0x7ff);
        // Linear decrease: -32 each sample, stopping at 0.
        rig.dsp.write(GAIN as u8, 0x80 | 31);
        rig.samples(2);
        let e1 = rig.dsp.voices[0].env;
        rig.samples(1);
        assert_eq!(e1 - rig.dsp.voices[0].env, 32);
        rig.samples(100);
        assert_eq!(rig.dsp.voices[0].env, 0);
        // Bent increase: +32 below $600, then +8.
        rig.dsp.write(GAIN as u8, 0xe0 | 31);
        rig.samples(1);
        let e1 = rig.dsp.voices[0].env;
        rig.samples(1);
        assert_eq!(rig.dsp.voices[0].env - e1, 32);
        rig.samples(60);
        let e1 = rig.dsp.voices[0].env;
        rig.samples(1);
        assert_eq!(rig.dsp.voices[0].env - e1, 8);
        // Exponential decrease: each step loses 1/256 of the level (plus 1).
        rig.dsp.write(GAIN as u8, 0xa0 | 31);
        rig.samples(2);
        let e1 = rig.dsp.voices[0].env;
        rig.samples(1);
        let e2 = rig.dsp.voices[0].env;
        assert_eq!(e2, (e1 - 1) - ((e1 - 1) >> 8));
    }

    #[test]
    fn soft_reset_silences_everything() {
        let mut rig = Rig::new(SQUARE);
        rig.key_on(1);
        rig.samples(20);
        rig.dsp.write(FLG as u8, 0xa0);
        rig.samples(2);
        assert_eq!(rig.dsp.voices[0].env, 0);
        assert_eq!(rig.dsp.voices[0].env_mode, EnvMode::Release);
    }

    #[test]
    fn mute_flag() {
        let mut rig = Rig::new(SQUARE);
        rig.key_on(1);
        rig.samples(50);
        rig.dsp.write(FLG as u8, 0x60);
        rig.dsp.output.clear();
        rig.samples(10);
        assert!(rig.dsp.output.iter().all(|&s| s == 0));
    }

    #[test]
    fn noise_generator() {
        // The 15-bit shift register repeats every 32767 steps.
        let mut dsp = Dsp::new();
        let mut ram = Box::new([0u8; 0x10000]);
        dsp.write(FLG as u8, 0x1f); // fastest noise rate: a step every sample
        let start = dsp.noise;
        let mut period = 0;
        loop {
            for _ in 0..32 { dsp.clock(&mut ram, true); }
            period += 1;
            if dsp.noise == start || period > 40000 { break; }
        }
        assert_eq!(period, 32767);
    }

    #[test]
    fn noise_replaces_the_sample() {
        let mut rig = Rig::new([0; 9]); // silent sample...
        rig.ram[0x300] = 0x03; // (looping)
        rig.dsp.write(NON as u8, 1); // ...but noise on
        rig.dsp.write(FLG as u8, 0x20 | 0x1f);
        rig.key_on(1);
        rig.samples(50);
        rig.dsp.output.clear();
        rig.samples(100);
        let distinct: std::collections::HashSet<i16> = rig.dsp.output.iter().copied().collect();
        assert!(distinct.len() > 50, "noise should be all over the place");
    }

    #[test]
    fn echo_comes_back_later() {
        let mut rig = Rig::new(SQUARE);
        // Echo buffer at $8000, EDL=1 (2 KB = 512 samples), FIR = just tap 7 at full,
        // no feedback. The voice goes to the echo only (main volume 0, echo volume full).
        for (r, v) in [(ESA, 0x80), (EDL, 1), (EFB, 0), (EON, 1), (MVOLL, 0), (MVOLR, 0), (EVOLL, 0x7f), (EVOLR, 0x7f), (FLG, 0x00)] {
            rig.dsp.write(r as u8, v);
        }
        rig.dsp.write((7 * 0x10 + FIR) as u8, 0x7f);
        rig.samples(600); // let EDL take effect and the buffer fill with silence first
        rig.dsp.output.clear();
        rig.key_on(1);
        rig.samples(1200);
        let left: Vec<i16> = rig.dsp.output.iter().step_by(2).copied().collect();
        let first_sound = left.iter().position(|&s| s != 0).unwrap();
        // The sound starts ~8 samples after key on, then comes back 512 samples later.
        assert!((512..=530).contains(&first_sound), "echo first heard at sample {first_sound}");
        // And the echo buffer in RAM got written.
        assert!(rig.ram[0x8000..0x8800].iter().any(|&b| b != 0));
        assert!(rig.ram[0x8800..0x9000].iter().all(|&b| b == 0), "nothing past the 2 KB buffer");
    }

    #[test]
    fn echo_write_disable() {
        let mut rig = Rig::new(SQUARE);
        for (r, v) in [(ESA, 0x80), (EDL, 1), (EON, 1), (FLG, 0x20)] {
            rig.dsp.write(r as u8, v);
        }
        rig.key_on(1);
        rig.samples(1200);
        assert!(rig.ram[0x8000..0x8800].iter().all(|&b| b == 0));
    }

    #[test]
    fn pitch_modulation_changes_the_pitch() {
        // Voice 1 plays the square at pitch $1000. Voice 0 plays a flat, loud, positive
        // sample (silently), and with PMON bit 1 its output pushes voice 1's pitch up:
        // pitch x (1 + output/32768), so nearly double here.
        let count = |pmon: u8| {
            let mut rig = Rig::new([0xc3, 0x77, 0x77, 0x77, 0x77, 0x77, 0x77, 0x77, 0x77]);
            rig.ram[0x204..0x208].copy_from_slice(&[0x10, 0x03, 0x10, 0x03]); // sample 1 at $0310
            rig.ram[0x310..0x319].copy_from_slice(&SQUARE);
            for (r, v) in [(SRCN, 1), (PITCHL, 0), (PITCHH, 0x10), (VOLL, 0x7f), (VOLR, 0x7f), (ADSR1, 0), (GAIN, 0x7f)] {
                rig.dsp.write((0x10 + r) as u8, v);
            }
            rig.dsp.write(VOLL as u8, 0);
            rig.dsp.write(VOLR as u8, 0);
            rig.dsp.write(PMON as u8, pmon);
            rig.key_on(3);
            rig.samples(100);
            rig.dsp.output.clear();
            rig.samples(3200);
            let left: Vec<i16> = rig.dsp.output.iter().step_by(2).copied().collect();
            left.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count()
        };
        let plain = count(0);
        let modulated = count(2);
        assert!((398..=402).contains(&plain), "plain {plain}");
        assert!((680..=800).contains(&modulated), "modulated {modulated}");
    }
}

// Save states (src/state.rs). The envelope mode is saved as a number 0-3.
impl crate::state::Value for EnvMode {
    fn put(&self, out: &mut Vec<u8>) { out.push(*self as u8); }
    fn take(&mut self, input: &mut &[u8]) -> Option<()> {
        let mut n = 0u8;
        crate::state::Value::take(&mut n, input)?;
        *self = [EnvMode::Release, EnvMode::Attack, EnvMode::Decay, EnvMode::Sustain].get(n as usize).copied()?;
        Some(())
    }
}

impl crate::state::Save for Voice {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, buf, buf_pos, interp_pos, brr_addr, brr_offset, kon_delay, env_mode, env, hidden_env, envx_out);
    }
}

// Every value the DSP has, including the in-between ones ("t_...") it carries from one
// step to the next. (Not `output`: that's sound already on its way to the speakers.)
impl crate::state::Save for Dsp {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, regs, step, counter, every_other_sample, kon_latch, kon, noise,
            echo_hist, echo_hist_pos, echo_offset, echo_length,
            t_dir, t_srcn, t_dir_addr, t_brr_next_addr, t_adsr1, t_pitch, t_brr_header, t_brr_byte,
            t_output, t_looped, t_pmon, t_non, t_eon, t_koff, t_esa, t_echo_flags, t_echo_ptr,
            main_out, echo_out, echo_in, endx_buf, envx_buf, outx_buf);
        s.subs("voice", &mut self.voices);
    }
}
