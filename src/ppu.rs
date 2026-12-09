//! The PPU ("picture processing unit"): the chip that draws the picture.
//!
//! On a real SNES it's actually two chips, PPU1 and PPU2, working as a team. The CPU
//! talks to them through the registers at $2100-$213F. It can't touch the PPU's memory
//! directly; it has to go through "ports" (write the address, then push data in).
//!
//! The PPU has three memories of its own:
//! - VRAM (64 KB): the tiles (little 8x8 pictures) and the tile maps (which tile goes where)
//! - CGRAM (512 bytes): 256 colors, each 15 bits (5 bits each of red, green and blue)
//! - OAM (544 bytes): the 128 sprites ("objects"): where they are, which tile, which colors
//!
//! A picture is made of up to 4 background layers (BG1-BG4) plus the sprites. Each pixel,
//! the PPU picks the front-most layer that isn't see-through. It does that twice, for the
//! "main screen" and the "sub screen", and can then mix those two together ("color math")
//! for see-through water, shadows, fades and so on.
//!
//! We draw the picture a few pixels at a time, following the TV beam: pixel X of a line is
//! drawn when the beam gets to dot 22 + X (fullsnes: "drawing starts at H=22"). Before
//! the CPU (or DMA) changes anything in the PPU, the drawing catches up to where the beam
//! is (`draw_until`), so a change made partway across a line shows up at the right
//! pixel, and changes made between lines (wavy water, sky gradients) land between lines.
//!
//! Written from the hardware docs: fullsnes (nocash), anomie's register docs and the
//! SNESdev wiki.

/// The picture buffer is big enough for the biggest mode: 512 wide (hires) and
/// 478 tall (interlace with the 239-line setting).
pub const FB_WIDTH: usize = 512;
pub const FB_HEIGHT: usize = 478;

/// Sprite sizes for each setting of $2101 bits 5-7: (small, large), each (width, height).
const OBJ_SIZES: [[(i32, i32); 2]; 8] = [
    [(8, 8), (16, 16)],
    [(8, 8), (32, 32)],
    [(8, 8), (64, 64)],
    [(16, 16), (32, 32)],
    [(16, 16), (64, 64)],
    [(32, 32), (64, 64)],
    [(16, 32), (32, 64)], // these last two aren't in Nintendo's manual, but they work
    [(16, 32), (32, 32)],
];

/// How many bits per pixel each background uses in each mode (0 = that BG doesn't exist).
/// More bits = more colors: 2 bits = 4 colors, 4 bits = 16, 8 bits = 256.
const BG_BPP: [[u8; 4]; 8] = [
    [2, 2, 2, 2],
    [4, 4, 2, 0],
    [4, 4, 0, 0], // BG3 is still read, but for its "offset per tile" numbers, not drawn
    [8, 4, 0, 0],
    [8, 2, 0, 0],
    [4, 2, 0, 0],
    [4, 0, 0, 0],
    [8, 0, 0, 0], // Mode 7 is drawn by its own code
];

// Layer numbers used while mixing.
const OBJ: u8 = 4;
const BACKDROP: u8 = 5;

/// Front-to-back drawing order for each mode: (layer, priority).
/// Layer 0-3 = BG1-BG4, 4 = sprites. A BG tile has priority 0 or 1, a sprite 0-3.
/// (Mode 1 with "BG3 on top" is handled separately.)
const ORDER: [&[(u8, u8)]; 8] = [
    &[(4, 3), (0, 1), (1, 1), (4, 2), (0, 0), (1, 0), (4, 1), (2, 1), (3, 1), (4, 0), (2, 0), (3, 0)],
    &[(4, 3), (0, 1), (1, 1), (4, 2), (0, 0), (1, 0), (4, 1), (2, 1), (4, 0), (2, 0)],
    &[(4, 3), (0, 1), (4, 2), (1, 1), (4, 1), (0, 0), (4, 0), (1, 0)],
    &[(4, 3), (0, 1), (4, 2), (1, 1), (4, 1), (0, 0), (4, 0), (1, 0)],
    &[(4, 3), (0, 1), (4, 2), (1, 1), (4, 1), (0, 0), (4, 0), (1, 0)],
    &[(4, 3), (0, 1), (4, 2), (1, 1), (4, 1), (0, 0), (4, 0), (1, 0)],
    &[(4, 3), (0, 1), (4, 2), (4, 1), (0, 0), (4, 0)],
    &[(4, 3), (4, 2), (1, 1), (4, 1), (0, 0), (4, 0), (1, 0)],
];
/// Mode 1 when $2105 bit 3 is set: BG3's high-priority tiles jump in front of everything.
const ORDER_MODE1_BG3_TOP: &[(u8, u8)] =
    &[(2, 1), (4, 3), (0, 1), (1, 1), (4, 2), (0, 0), (1, 0), (4, 1), (4, 0), (2, 0)];

/// One background's settings.
#[derive(Clone, Copy, Default, Debug)]
pub struct Bg {
    /// Where its tile map starts in VRAM (a word address).
    pub map_base: u16,
    /// Map size: 0 = 32x32 tiles, 1 = 64 wide, 2 = 64 tall, 3 = 64x64.
    pub map_size: u8,
    /// Where its tile pictures start in VRAM (a word address).
    pub tile_base: u16,
    /// Scroll position (10 bits each; hofs keeps a few extra bits for the write quirk).
    pub hofs: u16,
    pub vofs: u16,
    /// 16x16 tiles instead of 8x8.
    pub big_tiles: bool,
    /// Mosaic (big blocky pixels) turned on for this layer.
    pub mosaic: bool,
}

/// One pixel of one layer, before the layers are mixed.
#[derive(Clone, Copy, Default)]
struct LayerPx {
    /// Which color: a CGRAM color number 0-255, or (with DIRECT set) a 15-bit color
    /// itself (blue in bits 10-14, green in 5-9, red in 0-4). The color is looked up in
    /// CGRAM at the moment the pixel comes out.
    cg: u16,
    /// 0-1 for backgrounds, 0-3 for sprites.
    prio: u8,
    /// false = see-through (color number 0).
    opaque: bool,
    /// Sprites: uses palette 4-7, so color math is allowed on it.
    math: bool,
}

pub struct Ppu {
    /// 32K words (64 KB).
    pub vram: Vec<u16>,
    pub cgram: [u16; 256],
    pub oam: [u8; 544],

    // ---- $2100 INIDISP ----
    /// Forced blank: the screen is black and the CPU can use all the video memory.
    pub force_blank: bool,
    /// Master brightness 0-15.
    pub brightness: u8,

    // ---- $2101 OBSEL: sprite size and where sprite tiles live ----
    obj_size: u8,
    obj_base: u16,
    obj_gap: u16,

    // ---- $2102-$2104 OAM port ----
    /// The address the CPU wrote (9 bits, counted in words).
    oam_reload: u16,
    /// The real working address (10 bits, counted in bytes).
    oam_addr: u16,
    /// $2103 bit 7: start sprite priority from sprite number (oam_reload / 2) instead of 0.
    oam_priority: bool,
    /// The first byte of a 2-byte OAM write waits here.
    oam_latch: u8,

    // ---- $2105 BGMODE, $2106 MOSAIC, BG settings ----
    pub mode: u8,
    bg3_priority: bool,
    /// Mosaic block size, 1-16 pixels.
    mosaic_size: u8,
    pub bg: [Bg; 4],
    /// The scroll registers are written twice (low byte, then high byte). These remember
    /// the previous byte written. Mode 7 has its own one.
    bg_old: u8,
    m7_old: u8,

    // ---- VRAM port $2115-$2119, $2139-$213A ----
    vram_step: u16,
    vram_remap: u8,
    /// true: the address moves on after the HIGH byte is accessed (else after the low byte).
    vram_incr_high: bool,
    vram_addr: u16,
    /// Reading VRAM goes through this "prefetch" buffer.
    vram_latch: u16,

    // ---- Mode 7 ($211A-$2120, plus $210D/$210E) ----
    m7_hflip: bool,
    m7_vflip: bool,
    /// What's outside the 1024x1024 Mode 7 map: 0/1 = repeat, 2 = see-through, 3 = tile 0.
    m7_over: u8,
    m7a: i16,
    m7b: i16,
    m7c: i16,
    m7d: i16,
    m7x: i16,
    m7y: i16,
    m7hofs: i16,
    m7vofs: i16,

    // ---- CGRAM port $2121, $2122, $213B ----
    cg_addr: u8,
    /// Which half of the color comes next (false = low byte).
    cg_high: bool,
    cg_latch: u8,

    // ---- windows $2123-$212B ----
    /// For BG1, BG2, BG3, BG4, OBJ, and color math: 4 bits each
    /// (bit 1 = use window 1, bit 0 = flip it inside-out; bits 3/2 = same for window 2).
    win_sel: [u8; 6],
    /// How to combine window 1 and 2 for each: 0 = OR, 1 = AND, 2 = XOR, 3 = XNOR.
    win_logic: [u8; 6],
    /// Window 1 left/right, window 2 left/right.
    wh: [u8; 4],

    // ---- screens and color math $212C-$2132 ----
    tm: u8,
    ts: u8,
    tmw: u8,
    tsw: u8,
    cgwsel: u8,
    cgadsub: u8,
    /// The "fixed color" ($2132): red, green, blue.
    fixed: [u8; 3],
    /// $2133 SETINI: interlace, overscan, pseudo-hires, EXTBG...
    pub setini: u8,

    // ---- reading back: status and open bus ----
    /// The last byte read from PPU1 / PPU2 registers. Some unused bits read back as these.
    pub ppu1_mdr: u8,
    pub ppu2_mdr: u8,
    /// The latched H/V counters ($213C/$213D) and their "which byte next" flags.
    h_latch: u16,
    v_latch: u16,
    h_flip: bool,
    v_flip: bool,
    /// $213F bit 6: new counter values were latched.
    pub counters_latched: bool,
    /// $213E: too many sprite tiles on a line (time over), too many sprites (range over).
    pub time_over: bool,
    pub range_over: bool,
    /// Interlace field: flips every frame.
    pub field: bool,
    /// A 50 Hz (European) console.
    pub pal: bool,
    /// Set by the timing code: in vertical blank (the PPU isn't drawing).
    pub vblank: bool,

    // Vertical mosaic: which line the current block started on, and lines left in it.
    mosaic_y: u16,
    mosaic_left: u8,

    // ---- the picture ----
    /// 512 x 478 pixels, each 0x00RRGGBB. Lines without hires repeat each pixel twice.
    pub framebuffer: Vec<u32>,
    // Things the current frame has used so far (for picking the output size).
    cur_hires: bool,
    cur_interlace: bool,
    cur_overscan: bool,
    /// The same, for the last finished frame.
    pub frame_hires: bool,
    pub frame_interlace: bool,
    pub frame_overscan: bool,

    // ---- drawing a line a few pixels at a time (see `draw_until`) ----
    /// The line being drawn right now (0 = none), how many of its 256 pixels are done,
    /// and which framebuffer row it goes in.
    line_y: u16,
    line_x: u16,
    line_row: u16,
    /// This line's sprite pixels, looked up when the line starts (the real PPU finds and
    /// fetches them during the line before). 0 = no sprite, otherwise bit 15 set, the
    /// priority in bits 8-9 and the CGRAM color number in bits 0-7.
    obj_line: Vec<u16>,
    /// In hires, each sub screen half-pixel is mixed with the main screen pixel before it.
    /// This is that pixel (it may have been drawn in an earlier piece of the line).
    prev_valid: bool,
    prev_layer: u8,
    prev_color: u16,
    prev_obj_math: bool,
    prev_math_win: bool,
    /// The CGRAM color number the PPU looked up last. While it's drawing, the CPU's CGRAM
    /// reads and writes go here instead of to the CGRAM address (a hardware quirk).
    cg_render: u8,
    /// Where the TV beam is, set by the bus before every register access: the line, and
    /// master cycles into the line. (The PPU needs it for the things that act differently
    /// while it's drawing.)
    pub beam_v: u16,
    pub beam_h: u16,

    /// Something that watches the PPU draw (netplay's own view, see src/ownview.rs): after
    /// each piece of a line is drawn it gets the PPU (read only) and which pixels
    /// (from..to) of line `line_y()` were drawn. It can't change anything. Not saved.
    pub tap: Option<Box<dyn FnMut(&Ppu, usize, usize) + Send>>,
}

/// `LayerPx::cg` with this bit set holds a direct color instead of a CGRAM number.
const DIRECT: u16 = 0x8000;

impl Ppu {
    pub fn new(pal: bool) -> Ppu {
        Ppu {
            vram: vec![0; 0x8000],
            cgram: [0; 256],
            oam: [0; 544],
            force_blank: true,
            brightness: 0,
            obj_size: 0,
            obj_base: 0,
            obj_gap: 0,
            oam_reload: 0,
            oam_addr: 0,
            oam_priority: false,
            oam_latch: 0,
            mode: 0,
            bg3_priority: false,
            mosaic_size: 1,
            bg: [Bg::default(); 4],
            bg_old: 0,
            m7_old: 0,
            vram_step: 1,
            vram_remap: 0,
            vram_incr_high: false,
            vram_addr: 0,
            vram_latch: 0,
            m7_hflip: false,
            m7_vflip: false,
            m7_over: 0,
            m7a: 0,
            m7b: 0,
            m7c: 0,
            m7d: 0,
            m7x: 0,
            m7y: 0,
            m7hofs: 0,
            m7vofs: 0,
            cg_addr: 0,
            cg_high: false,
            cg_latch: 0,
            win_sel: [0; 6],
            win_logic: [0; 6],
            wh: [0; 4],
            tm: 0,
            ts: 0,
            tmw: 0,
            tsw: 0,
            cgwsel: 0,
            cgadsub: 0,
            fixed: [0; 3],
            setini: 0,
            ppu1_mdr: 0,
            ppu2_mdr: 0,
            h_latch: 0,
            v_latch: 0,
            h_flip: false,
            v_flip: false,
            counters_latched: false,
            time_over: false,
            range_over: false,
            field: false,
            pal,
            vblank: false,
            mosaic_y: 1,
            mosaic_left: 0,
            framebuffer: vec![0; FB_WIDTH * FB_HEIGHT],
            cur_hires: false,
            cur_interlace: false,
            cur_overscan: false,
            frame_hires: false,
            frame_interlace: false,
            frame_overscan: false,
            line_y: 0,
            line_x: 0,
            line_row: 0,
            obj_line: vec![0; 256],
            prev_valid: false,
            prev_layer: 0,
            prev_color: 0,
            prev_obj_math: false,
            prev_math_win: false,
            cg_render: 0,
            beam_v: 0,
            beam_h: 0,
            tap: None,
        }
    }

    /// Is the PPU drawing pixels right now (a visible line, dots 22-273, not forced blank)?
    /// Then it's using CGRAM itself.
    fn drawing_pixels(&self) -> bool {
        !self.force_blank && !self.vblank && self.beam_v >= 1 && (88..1096).contains(&self.beam_h)
    }

    /// Is the PPU busy with the sprites (any part of a line before vertical blank, not forced
    /// blank)? Then it's using the OAM address itself.
    fn using_oam(&self) -> bool { !self.force_blank && !self.vblank }

    /// While it's using OAM, the PPU's own OAM address: during dots 0-255 it checks one
    /// sprite every 2 dots (fullsnes: "128*2 dots"), starting from the priority sprite.
    /// After that it's fetching the sprites it found; we leave it at the last one checked.
    fn oam_render_addr(&self) -> usize {
        let first = if self.oam_priority { ((self.oam_reload >> 1) & 0x7f) as usize } else { 0 };
        let dot = (self.beam_h / 4).min(255) as usize;
        ((first + dot / 2) & 127) * 4
    }

    /// $2133 bit 0: interlace (the TV draws the in-between lines on every other frame).
    pub fn interlace(&self) -> bool { self.setini & 1 != 0 }
    /// $2133 bit 2: 239 visible lines instead of 224.
    pub fn overscan(&self) -> bool { self.setini & 4 != 0 }

    // =====================================================================
    // Registers
    // =====================================================================

    /// The VRAM address, after the optional "remap" ($2115 bits 2-3). The remap rotates
    /// the low bits so that bitmap pictures can be written in plain left-to-right order.
    fn vram_addr_remapped(&self) -> usize {
        let a = self.vram_addr;
        let a = match self.vram_remap {
            0 => a,
            // aaaaaaaaYYYxxxxx -> aaaaaaaaxxxxxYYY
            1 => (a & 0xff00) | ((a & 0x001f) << 3) | ((a >> 5) & 7),
            // aaaaaaaYYYxxxxxP -> aaaaaaaxxxxxPYYY
            2 => (a & 0xfe00) | ((a & 0x003f) << 3) | ((a >> 6) & 7),
            // aaaaaaYYYxxxxxPP -> aaaaaaxxxxxPPYYY
            _ => (a & 0xfc00) | ((a & 0x007f) << 3) | ((a >> 7) & 7),
        };
        (a & 0x7fff) as usize // only 32K words are fitted; the top address bit is ignored
    }

    /// VRAM can only be changed while the PPU isn't drawing (vertical blank or forced blank).
    fn vram_writable(&self) -> bool { self.force_blank || self.vblank }

    /// The CPU writes a PPU register ($2100-$2133; `reg` is the low byte).
    pub fn write(&mut self, reg: u8, v: u8) {
        match reg {
            0x00 => {
                self.force_blank = v & 0x80 != 0;
                self.brightness = v & 0x0f;
            }
            0x01 => {
                self.obj_size = v >> 5;
                self.obj_gap = ((v >> 3) & 3) as u16;
                self.obj_base = ((v & 7) as u16) << 13;
            }
            0x02 => {
                self.oam_reload = (self.oam_reload & 0x100) | v as u16;
                self.oam_addr = self.oam_reload << 1;
            }
            0x03 => {
                self.oam_reload = (self.oam_reload & 0xff) | ((v as u16 & 1) << 8);
                self.oam_priority = v & 0x80 != 0;
                self.oam_addr = self.oam_reload << 1;
            }
            0x04 => self.oam_write(v),
            0x05 => {
                self.mode = v & 7;
                self.bg3_priority = v & 8 != 0;
                for i in 0..4 { self.bg[i].big_tiles = v & (0x10 << i) != 0; }
            }
            0x06 => {
                self.mosaic_size = (v >> 4) + 1;
                for i in 0..4 { self.bg[i].mosaic = v & (1 << i) != 0; }
            }
            0x07..=0x0a => {
                let b = &mut self.bg[(reg - 0x07) as usize];
                b.map_base = ((v & 0xfc) as u16) << 8;
                b.map_size = v & 3;
            }
            0x0b => {
                self.bg[0].tile_base = ((v & 0x0f) as u16) << 12;
                self.bg[1].tile_base = ((v >> 4) as u16) << 12;
            }
            0x0c => {
                self.bg[2].tile_base = ((v & 0x0f) as u16) << 12;
                self.bg[3].tile_base = ((v >> 4) as u16) << 12;
            }
            0x0d..=0x14 => {
                let i = ((reg - 0x0d) / 2) as usize;
                if reg & 1 == 1 {
                    // Horizontal: the new byte is the high part, the old byte gives the middle
                    // bits, and the fine 3 bits come from the register's own bits 8-10 (a
                    // hardware quirk; after a normal low-then-high write they're the low
                    // byte's bits). Only the low 10 bits are used for drawing.
                    let h = &mut self.bg[i].hofs;
                    *h = ((v as u16) << 8) | (self.bg_old as u16 & !7) | ((*h >> 8) & 7);
                } else {
                    self.bg[i].vofs = (((v as u16) << 8) | self.bg_old as u16) & 0x3ff;
                }
                self.bg_old = v;
                // $210D/$210E are also the Mode 7 scroll registers, with their own latch.
                if reg == 0x0d { self.m7hofs = Self::m7_13bit(v, self.m7_old); self.m7_old = v; }
                if reg == 0x0e { self.m7vofs = Self::m7_13bit(v, self.m7_old); self.m7_old = v; }
            }
            0x15 => {
                self.vram_step = [1, 32, 128, 128][(v & 3) as usize];
                self.vram_remap = (v >> 2) & 3;
                self.vram_incr_high = v & 0x80 != 0;
            }
            0x16 => {
                self.vram_addr = (self.vram_addr & 0xff00) | v as u16;
                self.vram_latch = self.vram[self.vram_addr_remapped()];
            }
            0x17 => {
                self.vram_addr = (self.vram_addr & 0x00ff) | (v as u16) << 8;
                self.vram_latch = self.vram[self.vram_addr_remapped()];
            }
            0x18 => {
                if self.vram_writable() {
                    let a = self.vram_addr_remapped();
                    self.vram[a] = (self.vram[a] & 0xff00) | v as u16;
                }
                if !self.vram_incr_high { self.vram_addr = self.vram_addr.wrapping_add(self.vram_step); }
            }
            0x19 => {
                if self.vram_writable() {
                    let a = self.vram_addr_remapped();
                    self.vram[a] = (self.vram[a] & 0x00ff) | (v as u16) << 8;
                }
                if self.vram_incr_high { self.vram_addr = self.vram_addr.wrapping_add(self.vram_step); }
            }
            0x1a => {
                self.m7_over = v >> 6;
                self.m7_vflip = v & 2 != 0;
                self.m7_hflip = v & 1 != 0;
            }
            0x1b..=0x1e => {
                let value = ((v as u16) << 8 | self.m7_old as u16) as i16;
                match reg {
                    0x1b => self.m7a = value,
                    0x1c => self.m7b = value,
                    0x1d => self.m7c = value,
                    _ => self.m7d = value,
                }
                self.m7_old = v;
            }
            0x1f => { self.m7x = Self::m7_13bit(v, self.m7_old); self.m7_old = v; }
            0x20 => { self.m7y = Self::m7_13bit(v, self.m7_old); self.m7_old = v; }
            0x21 => {
                self.cg_addr = v;
                self.cg_high = false;
            }
            0x22 => {
                if !self.cg_high {
                    self.cg_latch = v;
                } else {
                    // While drawing, the PPU has CGRAM's address wires busy with the color it's
                    // looking up, so the color lands THERE instead (SNESdev wiki: "Writing to
                    // CGRAM during active-display will write the data to the wrong CGRAM address").
                    let at = if self.drawing_pixels() { self.cg_render } else { self.cg_addr };
                    self.cgram[at as usize] = ((v as u16 & 0x7f) << 8) | self.cg_latch as u16;
                    self.cg_addr = self.cg_addr.wrapping_add(1);
                }
                self.cg_high = !self.cg_high;
            }
            0x23 => { self.win_sel[0] = v & 0xf; self.win_sel[1] = v >> 4; }
            0x24 => { self.win_sel[2] = v & 0xf; self.win_sel[3] = v >> 4; }
            0x25 => { self.win_sel[4] = v & 0xf; self.win_sel[5] = v >> 4; }
            0x26..=0x29 => self.wh[(reg - 0x26) as usize] = v,
            0x2a => for i in 0..4 { self.win_logic[i] = (v >> (i * 2)) & 3; },
            0x2b => { self.win_logic[4] = v & 3; self.win_logic[5] = (v >> 2) & 3; }
            0x2c => self.tm = v & 0x1f,
            0x2d => self.ts = v & 0x1f,
            0x2e => self.tmw = v & 0x1f,
            0x2f => self.tsw = v & 0x1f,
            0x30 => self.cgwsel = v,
            0x31 => self.cgadsub = v,
            0x32 => {
                // Bits 5/6/7 pick which of red/green/blue get the new 5-bit level.
                for c in 0..3 {
                    if v & (0x20 << c) != 0 { self.fixed[c] = v & 0x1f; }
                }
            }
            0x33 => self.setini = v,
            _ => {}
        }
    }

    /// A 13-bit signed Mode 7 number from (new high byte, old low byte).
    fn m7_13bit(hi: u8, lo: u8) -> i16 {
        let v = ((hi as u16) << 8 | lo as u16) & 0x1fff;
        ((v << 3) as i16) >> 3 // copy bit 12 (the sign) into the top 3 bits
    }

    /// Write one byte through the OAM port ($2104).
    fn oam_write(&mut self, v: u8) {
        let a = self.oam_addr;
        if self.using_oam() {
            // The PPU is using OAM for the sprites: the byte goes wherever the PPU is reading
            // (fullsnes: "the OAM address is scattered during drawing period").
            let at = self.oam_render_addr() | (a as usize & 3);
            self.oam[at] = v;
            self.oam_addr = (a + 1) & 0x3ff;
            return;
        }
        if a & 1 == 0 { self.oam_latch = v; }
        if a < 0x200 {
            // The main table only changes in whole words: the even byte waits in the latch
            // until the odd byte arrives, then both are written together.
            if a & 1 == 1 {
                self.oam[(a - 1) as usize] = self.oam_latch;
                self.oam[a as usize] = v;
            }
        } else {
            // The 32-byte extra table is written one byte at a time (and repeats above $21F).
            self.oam[0x200 | (a & 0x1f) as usize] = v;
        }
        self.oam_addr = (a + 1) & 0x3ff;
    }

    /// At the start of vertical blank the OAM address goes back to what the CPU last wrote.
    pub fn reload_oam_addr(&mut self) {
        if !self.force_blank {
            self.oam_addr = self.oam_reload << 1;
        }
    }

    /// The CPU reads a PPU register. None = nobody answers (CPU open bus).
    pub fn read(&mut self, reg: u8) -> Option<u8> {
        let v = match reg {
            // $2134-$2136: the signed product M7A x (last byte written to M7B).
            0x34..=0x36 => {
                let product = self.multiply_result();
                let v = (product >> ((reg - 0x34) * 8)) as u8;
                self.ppu1_mdr = v;
                v
            }
            0x38 => {
                let a = self.oam_addr;
                let v = if self.using_oam() {
                    self.oam[self.oam_render_addr() | (a as usize & 3)]
                } else if a < 0x200 {
                    self.oam[a as usize]
                } else {
                    self.oam[0x200 | (a & 0x1f) as usize]
                };
                self.oam_addr = (a + 1) & 0x3ff;
                self.ppu1_mdr = v;
                v
            }
            0x39 | 0x3a => {
                // Hand out a byte of the prefetch buffer. If this access moves the address,
                // the buffer is refilled from the OLD address first (a hardware quirk).
                let high = reg == 0x3a;
                let v = if high { (self.vram_latch >> 8) as u8 } else { self.vram_latch as u8 };
                if high == self.vram_incr_high {
                    self.vram_latch = self.vram[self.vram_addr_remapped()];
                    self.vram_addr = self.vram_addr.wrapping_add(self.vram_step);
                }
                self.ppu1_mdr = v;
                v
            }
            0x3b => {
                let at = if self.drawing_pixels() { self.cg_render } else { self.cg_addr };
                let color = self.cgram[at as usize];
                let v = if !self.cg_high {
                    color as u8
                } else {
                    self.cg_addr = self.cg_addr.wrapping_add(1);
                    ((color >> 8) as u8 & 0x7f) | (self.ppu2_mdr & 0x80)
                };
                self.cg_high = !self.cg_high;
                self.ppu2_mdr = v;
                v
            }
            0x3c => {
                let v = if !self.h_flip { self.h_latch as u8 } else { ((self.h_latch >> 8) as u8 & 1) | (self.ppu2_mdr & 0xfe) };
                self.h_flip = !self.h_flip;
                self.ppu2_mdr = v;
                v
            }
            0x3d => {
                let v = if !self.v_flip { self.v_latch as u8 } else { ((self.v_latch >> 8) as u8 & 1) | (self.ppu2_mdr & 0xfe) };
                self.v_flip = !self.v_flip;
                self.ppu2_mdr = v;
                v
            }
            0x3e => {
                // STAT77: sprite overflow flags, PPU1 version 1.
                let v = (self.time_over as u8) << 7 | (self.range_over as u8) << 6 | (self.ppu1_mdr & 0x10) | 0x01;
                self.ppu1_mdr = v;
                v
            }
            0x3f => {
                // STAT78: field, "counters latched", 50/60 Hz, PPU2 version 3.
                let v = (self.field as u8) << 7
                    | (self.counters_latched as u8) << 6
                    | (self.ppu2_mdr & 0x20)
                    | (self.pal as u8) << 4
                    | 0x03;
                self.counters_latched = false;
                self.h_flip = false;
                self.v_flip = false;
                self.ppu2_mdr = v;
                v
            }
            // These write-only registers live inside PPU1, so reading them gives PPU1's
            // last byte instead of the CPU's.
            0x04..=0x06 | 0x08..=0x0a | 0x14..=0x16 | 0x18..=0x1a | 0x24..=0x26 | 0x28..=0x2a => self.ppu1_mdr,
            _ => return None,
        };
        Some(v)
    }

    /// $2134-$2136: the multiplier. Normally M7A x (the high byte of M7B). But in Mode 7,
    /// while the picture is being drawn, the PPU uses the same multiplier for the Mode 7
    /// math, and the CPU sees those products instead: two per dot (fullsnes, "M7A/M7B Port
    /// Notes"). The schedule (SCREEN.X counts from -3 at dot 0):
    ///   -3.0: M7A x ORG.X   -2.5: M7D x ORG.Y   -2.0: M7B x ORG.Y   -1.5: M7C x ORG.X
    ///   -1.0: M7B x line    -0.5: M7D x line
    ///   then every pixel X: M7A x X, then M7C x X (all of them divided by 8).
    fn multiply_result(&self) -> i32 {
        let drawing_mode7 = self.mode == 7 && !self.force_blank && !self.vblank;
        if !drawing_mode7 {
            return self.m7a as i32 * ((self.m7b >> 8) as i8) as i32;
        }
        let dot = (self.beam_h / 4).min(339) as i32;
        let second_half = self.beam_h % 4 >= 2;
        let screen_x = dot - 3;
        let (org_x, org_y) = self.mode7_origin();
        let line = if self.bg[0].mosaic { self.mosaic_y } else { self.beam_v } as i32;
        let line = if self.m7_vflip { line ^ 0xff } else { line };
        let (a, b, c, d) = (self.m7a as i32, self.m7b as i32, self.m7c as i32, self.m7d as i32);
        let product = match (screen_x, second_half) {
            (-3, false) => a * org_x,
            (-3, true) => d * org_y,
            (-2, false) => b * org_y,
            (-2, true) => c * org_x,
            (-1, false) => b * line,
            (-1, true) => d * line,
            (x, half) => {
                let x = if self.m7_hflip { (x & 0xff) ^ 0xff } else { x & 0xff };
                if half { c * x } else { a * x }
            }
        };
        product >> 3
    }

    /// Copy the H/V counters into $213C/$213D (from reading $2137 or from WRIO).
    pub fn latch_counters(&mut self, h_dot: u16, v: u16) {
        self.h_latch = h_dot;
        self.v_latch = v;
        self.counters_latched = true;
    }

    // =====================================================================
    // Frame bookkeeping (called by the timing code)
    // =====================================================================

    /// Line 0 of a new frame.
    pub fn start_frame(&mut self) {
        self.field = !self.field;
        if !self.force_blank {
            self.time_over = false;
            self.range_over = false;
        }
        self.mosaic_left = 0;
        self.cur_hires = false;
        self.cur_interlace = self.interlace();
        self.cur_overscan = self.overscan();
    }

    /// The last visible line is done: remember how big this frame's picture is.
    pub fn end_frame(&mut self) {
        self.frame_hires = self.cur_hires;
        self.frame_interlace = self.cur_interlace;
        self.frame_overscan = self.cur_overscan;
    }

    /// The finished picture's size: 256 or 512 wide, 224/239 or 448/478 tall.
    pub fn frame_size(&self) -> (usize, usize) {
        let w = if self.frame_hires { 512 } else { 256 };
        let h = if self.frame_overscan { 239 } else { 224 };
        (w, if self.frame_interlace { h * 2 } else { h })
    }

    /// The finished picture as RGB bytes (3 per pixel), at `frame_size()`.
    pub fn frame_rgb(&self) -> Vec<u8> {
        let (w, h) = self.frame_size();
        let mut out = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                // Lines without hires store each pixel twice, so take every other one.
                let p = self.framebuffer[y * FB_WIDTH + if w == 512 { x } else { x * 2 + 1 }];
                out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
            }
        }
        out
    }

    // =====================================================================
    // Drawing
    // =====================================================================

    /// Draw scanline `y` (1 = the top visible line) all at once.
    pub fn render_line(&mut self, y: u16) {
        self.start_line(y);
        self.finish_line();
    }

    /// The beam reaches the start of line `y` (1 = the top visible line): get ready to draw it.
    pub fn start_line(&mut self, y: u16) {
        // Vertical mosaic: a new block starts every `mosaic_size` lines (from the top).
        if self.mosaic_left == 0 {
            self.mosaic_y = y;
            self.mosaic_left = self.mosaic_size;
        }
        self.mosaic_left -= 1;
        let row = if self.interlace() { (y as usize - 1) * 2 + self.field as usize } else { y as usize - 1 };
        if row >= FB_HEIGHT { return; }
        self.line_y = y;
        self.line_x = 0;
        self.line_row = row as u16;
        self.prev_valid = false;
        // The sprites for this line were found and fetched during the line before.
        self.obj_line.iter_mut().for_each(|p| *p = 0);
        if !self.force_blank { self.render_obj(y); }
    }

    /// Draw the line being drawn up to (not including) pixel `x` (0-256), using the
    /// registers and memory as they are right now.
    pub fn draw_until(&mut self, x: u16) {
        let x = x.min(256);
        if self.line_y == 0 || x <= self.line_x { return; }
        let (from, to) = (self.line_x as usize, x as usize);
        self.line_x = x;
        if self.force_blank {
            let row = self.line_row as usize * FB_WIDTH;
            self.framebuffer[row + from * 2..row + to * 2].iter_mut().for_each(|p| *p = 0);
            self.prev_valid = false;
        } else {
            self.draw_pixels(from, to);
        }
        if let Some(mut tap) = self.tap.take() {
            tap(self, from, to);
            self.tap = Some(tap);
        }
    }

    /// The line being drawn (1 = the top visible line; 0 = none).
    pub fn line_y(&self) -> u16 { self.line_y }

    /// The framebuffer row the line being drawn goes in.
    pub fn line_row(&self) -> usize { self.line_row as usize }

    /// Netplay own view: pixels `from..to` of the line being drawn again, at twice the
    /// size (2x2 output pixels for each pixel): `out[r][x * 2 + c]`. Mode 7 is looked up
    /// again at the in-between positions (half a pixel right, half a line down), so a
    /// turned or squashed Mode 7 picture gets sharper, not blockier; everything else is
    /// the same pixel twice. Only reads the PPU, so it can't change what the game sees.
    /// Call it right after the piece was drawn (the registers are as they were then).
    pub fn draw_piece_2x(&self, from: usize, to: usize, out: &mut [Vec<u32>; 2]) {
        let mode = self.mode as usize;
        let hires_bg = mode == 5 || mode == 6;
        let hires = hires_bg || self.setini & 8 != 0;
        if self.force_blank || hires || self.line_y == 0 {
            // Black, or hires (already 512 wide): the real line, each pixel on both rows.
            let row = self.line_row as usize * FB_WIDTH;
            for r in out.iter_mut() {
                for x in from * 2..to * 2 {
                    r[x] = if self.force_blank { 0 } else { self.framebuffer[row + x] };
                }
            }
            return;
        }
        let y = self.line_y;
        let used = self.tm | self.ts;
        let mut objs = [LayerPx::default(); 256];
        for x in from..to {
            let o = self.obj_line[x];
            if o != 0 {
                let index = o & 0xff;
                objs[x] = LayerPx { cg: index, prio: ((o >> 8) & 3) as u8, opaque: true, math: index >= 192 };
            }
        }
        let order = if mode == 1 && self.bg3_priority { ORDER_MODE1_BG3_TOP } else { ORDER[mode] };
        let fixed = self.fixed[0] as u16 | (self.fixed[1] as u16) << 5 | (self.fixed[2] as u16) << 10;
        let peek = |cg: u16| if cg & DIRECT != 0 { cg & 0x7fff } else { self.cgram[cg as usize & 0xff] };
        let mut bgs = [[LayerPx::default(); FB_WIDTH]; 4];
        if mode != 7 {
            for i in 0..4 {
                let bpp = BG_BPP[mode][i];
                if bpp != 0 && used & (1 << i) != 0 {
                    self.render_bg(i, bpp, y, false, &mut bgs[i], from, to);
                }
            }
        }
        for (half, row) in out.iter_mut().enumerate() {
            if mode == 7 {
                let (bg1, rest) = bgs.split_at_mut(1);
                self.render_mode7_2x(y, half as i32, &mut bg1[0], &mut rest[0], used, from, to);
            }
            for x in from..to {
                let win = self.windows_at(x as u8);
                let main_on = self.tm & !(self.tmw & win);
                let sub_on = self.ts & !(self.tsw & win);
                let math_win = win & 0x20 != 0;
                for c in 0..2 {
                    // Mode 7 layers are kept at 2x across; the others at 1x.
                    let bx = if mode == 7 { x * 2 + c } else { x };
                    let main = Self::pick(order, main_on, &bgs, &objs, bx, x);
                    let sub = Self::pick(order, sub_on, &bgs, &objs, bx, x);
                    let sub_color = if sub.0 == BACKDROP { peek(0) } else { peek(sub.1) };
                    let main_color = if main.0 == BACKDROP { peek(0) } else { peek(main.1) };
                    let color = self.color_math(main.0, main_color, main.2, (sub.0, sub_color), math_win, fixed);
                    row[x * 2 + c] = self.to_rgb(color);
                }
            }
        }
    }

    /// `render_mode7` at twice the size across (`out[x * 2 + c]`), for the top (`half` 0)
    /// or bottom (1) half of the line.
    fn render_mode7_2x(&self, y: u16, half: i32, bg1: &mut [LayerPx; FB_WIDTH], bg2: &mut [LayerPx; FB_WIDTH], used: u8, from: usize, to: usize) {
        let direct = self.cgwsel & 1 != 0;
        let extbg = self.setini & 0x40 != 0;
        for (layer, out) in [(0usize, bg1), (1usize, bg2)] {
            if used & (1 << layer) == 0 || (layer == 1 && !extbg) { continue; }
            let mosaic = self.bg[layer].mosaic;
            let line = if mosaic { self.mosaic_y } else { y };
            let block = if mosaic { self.mosaic_size as usize } else { 1 };
            let (left, step_x, step_y) = self.mode7_line_start(line);
            // Half a line further down the screen moves the map position by half of
            // (B, D) (the other way when flipped). Mosaic blocks stay whole.
            let down = if mosaic { 0 } else if self.m7_vflip { -half } else { half };
            let (b, d) = (self.m7b as i32, self.m7d as i32);
            for x in from..to {
                for c in 0..2 {
                    let bx = (x - x % block) as i32;
                    let sub = if mosaic { 0 } else { c as i32 };
                    // In 1/512ths of a pixel: twice the 1/256ths, plus the half steps.
                    let px = (left.0 + step_x * bx) * 2 + step_x * sub + b * down;
                    let py = (left.1 + step_y * bx) * 2 + step_y * sub + d * down;
                    out[x * 2 + c] = LayerPx::default();
                    let Some(p) = self.mode7_pixel(px >> 9, py >> 9) else { continue };
                    if layer == 0 {
                        if p == 0 { continue; }
                        let cg = if direct { DIRECT | Self::direct_color(p, 0) } else { p as u16 };
                        out[x * 2 + c] = LayerPx { cg, prio: 0, opaque: true, math: false };
                    } else {
                        if p & 0x7f == 0 { continue; }
                        out[x * 2 + c] = LayerPx { cg: (p & 0x7f) as u16, prio: p >> 7, opaque: true, math: false };
                    }
                }
            }
        }
    }

    /// The rest of the line, all at once (the beam reached the right edge).
    pub fn finish_line(&mut self) {
        if self.line_y == 0 { return; }
        self.draw_until(256);
        let row = self.line_row as usize;
        if self.interlace() && !self.cur_interlace {
            // Interlace was switched on partway through: fill the other field's line too.
            self.framebuffer.copy_within(row * FB_WIDTH..(row + 1) * FB_WIDTH, (row ^ 1) * FB_WIDTH);
        }
        self.line_y = 0;
    }

    /// The real color of a layer pixel: look it up in CGRAM (unless it's a direct color).
    /// The PPU remembers which CGRAM entry it looked at (see `cg_render`).
    fn color_of(&mut self, cg: u16) -> u16 {
        if cg & DIRECT != 0 { return cg & 0x7fff; }
        self.cg_render = cg as u8;
        self.cgram[cg as usize & 0xff]
    }

    /// Draw pixels `from..to` of the current line.
    fn draw_pixels(&mut self, from: usize, to: usize) {
        let y = self.line_y;
        let mode = self.mode as usize;
        // True hires (modes 5 and 6) draws the BGs 512 pixels wide. Pseudo-hires ($2133
        // bit 3) shows the sub screen and main screen side by side in half-pixels.
        let hires_bg = mode == 5 || mode == 6;
        let hires = hires_bg || self.setini & 8 != 0;
        if hires { self.cur_hires = true; }
        let used = self.tm | self.ts;

        // 1. Each layer's pixels for this piece of the line.
        let mut bgs = [[LayerPx::default(); FB_WIDTH]; 4];
        if mode == 7 {
            let (bg1, rest) = bgs.split_at_mut(1);
            self.render_mode7(y, &mut bg1[0], &mut rest[0], used, from, to);
        } else {
            for i in 0..4 {
                let bpp = BG_BPP[mode][i];
                if bpp != 0 && used & (1 << i) != 0 {
                    self.render_bg(i, bpp, y, hires_bg, &mut bgs[i], from, to);
                }
            }
        }
        let mut objs = [LayerPx::default(); 256];
        for x in from..to {
            let o = self.obj_line[x];
            if o != 0 {
                let index = o & 0xff;
                objs[x] = LayerPx { cg: index, prio: ((o >> 8) & 3) as u8, opaque: true, math: index >= 192 };
            }
        }

        // 2. Mix them, pixel by pixel.
        let order = if mode == 1 && self.bg3_priority { ORDER_MODE1_BG3_TOP } else { ORDER[mode] };
        let fixed = self.fixed[0] as u16 | (self.fixed[1] as u16) << 5 | (self.fixed[2] as u16) << 10;
        let row = self.line_row as usize * FB_WIDTH;
        for x in from..to {
            let win = self.windows_at(x as u8);
            let main_on = self.tm & !(self.tmw & win);
            let sub_on = self.ts & !(self.tsw & win);
            // In true hires, the main screen gets the odd half-pixels and the sub screen the even ones.
            let (mi, si) = if hires_bg { (x * 2 + 1, x * 2) } else { (x, x) };
            let main = Self::pick(order, main_on, &bgs, &objs, mi, x);
            let sub = Self::pick(order, sub_on, &bgs, &objs, si, x);
            let sub_color = if sub.0 == BACKDROP { self.color_of(0) } else { self.color_of(sub.1) };
            let main_color = if main.0 == BACKDROP { self.color_of(0) } else { self.color_of(main.1) };
            let math_win = win & 0x20 != 0;
            let color = self.color_math(main.0, main_color, main.2, (sub.0, sub_color), math_win, fixed);
            let px = self.to_rgb(color);
            if hires {
                // The sub screen's half-pixel uses color 0 as its backdrop in hires. It gets
                // color math too, but mixed with the main screen pixel just before it (it's
                // half a pixel behind). Worked out from PeterLemon's pseudo-hires test
                // screenshots. The very first one is left alone.
                let mixed = if self.prev_valid && self.math_applies(self.prev_layer, self.prev_obj_math, self.prev_math_win) {
                    self.color_math(self.prev_layer, self.prev_color, self.prev_obj_math, (0, sub_color), self.prev_math_win, fixed)
                } else {
                    sub_color
                };
                self.framebuffer[row + x * 2] = self.to_rgb(mixed);
                self.framebuffer[row + x * 2 + 1] = px;
                (self.prev_valid, self.prev_layer, self.prev_color, self.prev_obj_math, self.prev_math_win) =
                    (true, main.0, main_color, main.2, math_win);
            } else {
                self.framebuffer[row + x * 2] = px;
                self.framebuffer[row + x * 2 + 1] = px;
            }
        }
    }

    /// Find the front-most visible pixel on one screen. Returns (layer, color number, sprite-math-ok).
    fn pick(order: &[(u8, u8)], enabled: u8, bgs: &[[LayerPx; FB_WIDTH]; 4], objs: &[LayerPx; 256], bx: usize, ox: usize) -> (u8, u16, bool) {
        for &(layer, prio) in order {
            if enabled & (1 << layer) == 0 { continue; }
            let p = if layer == OBJ { objs[ox] } else { bgs[layer as usize][bx] };
            if p.opaque && p.prio == prio {
                return (layer, p.cg, p.math);
            }
        }
        (BACKDROP, 0, false)
    }

    /// Which windows cover pixel x: one bit per layer (BG1-4, OBJ, then bit 5 = color math window).
    fn windows_at(&self, x: u8) -> u8 {
        let in1 = self.wh[0] <= x && x <= self.wh[1];
        let in2 = self.wh[2] <= x && x <= self.wh[3];
        let mut bits = 0;
        for i in 0..6 {
            let sel = self.win_sel[i];
            let use1 = sel & 2 != 0;
            let use2 = sel & 8 != 0;
            let a = in1 ^ (sel & 1 != 0); // bit 0/2 = "outside" instead of inside
            let b = in2 ^ (sel & 4 != 0);
            let inside = match (use1, use2) {
                (false, false) => false,
                (true, false) => a,
                (false, true) => b,
                (true, true) => match self.win_logic[i] {
                    0 => a | b,
                    1 => a & b,
                    2 => a ^ b,
                    _ => !(a ^ b),
                },
            };
            if inside { bits |= 1 << i; }
        }
        bits
    }

    /// Is color math switched on for this main screen pixel?
    fn math_applies(&self, layer: u8, obj_math: bool, math_win: bool) -> bool {
        // $2130 bits 4-5: where math is allowed (always / inside window / outside / never).
        let region = match (self.cgwsel >> 4) & 3 {
            0 => true,
            1 => math_win,
            2 => !math_win,
            _ => false,
        };
        // $2131 bits 0-5: which main screen layers get math. Sprites only with palettes 4-7.
        let layer_ok = match layer {
            OBJ => self.cgadsub & 0x10 != 0 && obj_math,
            BACKDROP => self.cgadsub & 0x20 != 0,
            l => self.cgadsub & (1 << l) != 0,
        };
        region && layer_ok
    }

    /// Color math: mix the main screen pixel with the sub screen pixel (or fixed color).
    fn color_math(&self, layer: u8, main: u16, obj_math: bool, sub: (u8, u16), math_win: bool, fixed: u16) -> u16 {
        // $2130 bits 6-7: make the main screen black (never / outside window / inside / always).
        let black = match self.cgwsel >> 6 {
            0 => false,
            1 => !math_win,
            2 => math_win,
            _ => true,
        };
        let main = if black { 0 } else { main };
        if !self.math_applies(layer, obj_math, math_win) { return main; }

        // What to mix with: the sub screen (if $2130 bit 1), else the fixed color.
        // A see-through sub screen shows the fixed color, and then "half" is skipped.
        let (other, sub_clear) = if self.cgwsel & 2 != 0 {
            if sub.0 == BACKDROP { (fixed, true) } else { (sub.1, false) }
        } else {
            (fixed, false)
        };
        let half = self.cgadsub & 0x40 != 0 && !black && !sub_clear;
        let subtract = self.cgadsub & 0x80 != 0;
        let mut result = 0;
        for shift in [0, 5, 10] {
            let a = ((main >> shift) & 31) as i32;
            let b = ((other >> shift) & 31) as i32;
            let mut c = if subtract { (a - b).max(0) } else { a + b };
            if half { c >>= 1; }
            result |= (c.min(31) as u16) << shift;
        }
        result
    }

    /// A 15-bit color to 0x00RRGGBB, with the master brightness applied.
    fn to_rgb(&self, c: u16) -> u32 {
        let expand = |v: u16| -> u32 {
            let v = (v & 31) as u32;
            let v8 = (v << 3) | (v >> 2); // 0-31 -> 0-255
            v8 * (self.brightness as u32 + 1) / 16
        };
        let b = self.brightness;
        if b == 0 { return 0; }
        expand(c) << 16 | expand(c >> 5) << 8 | expand(c >> 10)
    }

    /// "Direct color": a 256-color pixel IS the color (BBGGGRRR), plus 3 extra bits from
    /// the tile's palette number, without looking in CGRAM.
    fn direct_color(index: u8, pal: u8) -> u16 {
        let i = index as u16;
        let p = pal as u16;
        let r = (i & 7) << 2 | (p & 1) << 1;
        let g = ((i >> 3) & 7) << 2 | (p & 2);
        let b = ((i >> 6) & 3) << 3 | (p & 4);
        r | g << 5 | b << 10
    }

    /// The tile map entry for BG `i` at pixel position (px, py) in the layer.
    fn map_entry(&self, i: usize, px: usize, py: usize, tw: usize, th: usize) -> u16 {
        let b = &self.bg[i];
        let tx = (px / tw) & 63;
        let ty = (py / th) & 63;
        // The map is made of 32x32-tile "screens". Size bits say how many there are.
        let mut addr = b.map_base as usize + ((ty & 31) << 5) + (tx & 31);
        if tx & 32 != 0 && b.map_size & 1 != 0 { addr += 0x400; }
        if ty & 32 != 0 && b.map_size & 2 != 0 { addr += if b.map_size & 1 != 0 { 0x800 } else { 0x400 }; }
        self.vram[addr & 0x7fff]
    }

    /// Draw one background (modes 0-6) for line y.
    fn render_bg(&self, i: usize, bpp: u8, y: u16, hires_bg: bool, out: &mut [LayerPx; FB_WIDTH], from: usize, to: usize) {
        let b = self.bg[i];
        let mode = self.mode;
        // (hires BGs have two half-pixels per pixel)
        let per = if hires_bg { 2 } else { 1 };
        // In modes 5/6 every tile is 16 pixels wide (the "8x8" setting means 16x8).
        let tw = if hires_bg || b.big_tiles { 16 } else { 8 };
        let th = if b.big_tiles { 16 } else { 8 };
        let line = if b.mosaic { self.mosaic_y } else { y } as usize;
        // Hires + interlace shows 448 different lines: this field's lines are every other one.
        let ybase = if hires_bg && self.interlace() { line * 2 + self.field as usize } else { line };
        // Mosaic block width. In hires it's counted in half-pixels: fullsnes says
        // "reportedly full pixels", but PeterLemon's MosaicMode5 screenshot shows
        // 16-half-pixel-wide blocks at size 16, so we follow the screenshot.
        let block = if b.mosaic { self.mosaic_size as usize } else { 1 };
        let words_per_tile = bpp as usize * 4;
        let palette_base = if mode == 0 { i * 32 } else { 0 };
        let direct = bpp == 8 && self.cgwsel & 1 != 0;
        // Offset-per-tile modes: BG3's map holds new scroll values for each column of BG1/BG2.
        let opt = matches!(mode, 2 | 4 | 6) && i < 2;

        for x in from * per..to * per {
            let sx = x - x % block;
            let (mut hofs, mut vofs) = (b.hofs as usize & 0x3ff, b.vofs as usize);
            if opt {
                let full_x = if hires_bg { sx / 2 } else { sx };
                let col = (full_x + (hofs & 7)) >> 3;
                if col > 0 { self.offset_per_tile(i, col, &mut hofs, &mut vofs); }
            }
            let px = sx + if hires_bg { hofs * 2 } else { hofs };
            let py = ybase + vofs;
            let entry = self.map_entry(i, px, py, tw, th);
            let mut fx = px % tw;
            let mut fy = py % th;
            if entry & 0x4000 != 0 { fx = tw - 1 - fx; }
            if entry & 0x8000 != 0 { fy = th - 1 - fy; }
            // A 16x16 tile is 4 tiles: N, N+1 on top, N+16, N+17 below.
            let tile = ((entry & 0x3ff) as usize + (fx >> 3) + ((fy >> 3) << 4)) & 0x3ff;
            let addr = b.tile_base as usize + tile * words_per_tile + (fy & 7);
            let bit = 7 - (fx & 7);
            let mut index = 0u8;
            for pair in 0..(bpp as usize / 2) {
                let w = self.vram[(addr + pair * 8) & 0x7fff];
                index |= (((w >> bit) & 1) as u8) << (pair * 2);
                index |= (((w >> (bit + 8)) & 1) as u8) << (pair * 2 + 1);
            }
            if index == 0 { continue; } // color 0 is see-through
            let pal = ((entry >> 10) & 7) as usize;
            let cg = match bpp {
                2 => (palette_base + pal * 4 + index as usize) as u16,
                4 => (pal * 16 + index as usize) as u16,
                _ if direct => DIRECT | Self::direct_color(index, pal as u8),
                _ => index as u16,
            };
            out[x] = LayerPx { cg, prio: ((entry >> 13) & 1) as u8, opaque: true, math: false };
        }
    }

    /// Offset-per-tile: look up BG3's map to get new scroll values for screen column `col`.
    fn offset_per_tile(&self, i: usize, col: usize, hofs: &mut usize, vofs: &mut usize) {
        let b3 = self.bg[2];
        let size = if b3.big_tiles { 16 } else { 8 };
        let px = (col - 1) * 8 + (b3.hofs as usize & 0x3f8);
        let py = b3.vofs as usize & !7;
        let applies = 0x2000 << i; // bit 13 = BG1, bit 14 = BG2
        let set_h = |e: u16, hofs: &mut usize| *hofs = (e as usize & 0x3f8) | (*hofs & 7);
        if self.mode == 4 {
            // Mode 4 has one row: bit 15 says if each value is horizontal or vertical.
            let e = self.map_entry(2, px, py, size, size);
            if e & applies != 0 {
                if e & 0x8000 != 0 { *vofs = (e & 0x3ff) as usize; } else { set_h(e, hofs); }
            }
        } else {
            // Modes 2 and 6: one row of horizontal values, and the next row of vertical ones.
            let eh = self.map_entry(2, px, py, size, size);
            let ev = self.map_entry(2, px, py + 8, size, size);
            if eh & applies != 0 { set_h(eh, hofs); }
            if ev & applies != 0 { *vofs = (ev & 0x3ff) as usize; }
        }
    }

    /// Mode 7: one big 1024x1024 picture that can be turned, stretched and squashed.
    /// BG1 is the picture; BG2 ("EXTBG") is the same picture using bit 7 as a priority bit.
    fn render_mode7(&self, y: u16, bg1: &mut [LayerPx; FB_WIDTH], bg2: &mut [LayerPx; FB_WIDTH], used: u8, from: usize, to: usize) {
        let direct = self.cgwsel & 1 != 0;
        let extbg = self.setini & 0x40 != 0;
        for (layer, out) in [(0usize, bg1), (1usize, bg2)] {
            if used & (1 << layer) == 0 || (layer == 1 && !extbg) { continue; }
            let mosaic = self.bg[layer].mosaic;
            let line = if mosaic { self.mosaic_y } else { y };
            let block = if mosaic { self.mosaic_size as usize } else { 1 };
            let (left, step_x, step_y) = self.mode7_line_start(line);
            for x in from..to {
                // Horizontal mosaic: every pixel of a block shows the block's first pixel.
                let bx = (x - x % block) as i32;
                let pos = (left.0 + step_x * bx, left.1 + step_y * bx);
                let Some(p) = self.mode7_pixel(pos.0 >> 8, pos.1 >> 8) else { continue };
                if layer == 0 {
                    if p == 0 { continue; }
                    let cg = if direct { DIRECT | Self::direct_color(p, 0) } else { p as u16 };
                    out[x] = LayerPx { cg, prio: 0, opaque: true, math: false };
                } else {
                    if p & 0x7f == 0 { continue; }
                    out[x] = LayerPx { cg: (p & 0x7f) as u16, prio: p >> 7, opaque: true, math: false };
                }
            }
        }
    }

    /// The Mode 7 map position (in 1/256ths of a pixel) of the line's left-most pixel,
    /// and how much it moves for each pixel to the right. Done with the same rounding
    /// the hardware uses (it drops the low 6 bits of some of the products).
    fn mode7_line_start(&self, line: u16) -> ((i32, i32), i32, i32) {
        let (a, b, c, d) = (self.m7a as i32, self.m7b as i32, self.m7c as i32, self.m7d as i32);
        let (ox, oy) = self.mode7_origin();
        let sy = if self.m7_vflip { (line as i32) ^ 0xff } else { line as i32 };
        let sx0 = if self.m7_hflip { 0xff } else { 0 };
        let mut vx = ((a * ox) & !0x3f) + ((b * oy) & !0x3f) + ((b * sy) & !0x3f) + ((self.m7x as i32) << 8);
        let mut vy = ((c * ox) & !0x3f) + ((d * oy) & !0x3f) + ((d * sy) & !0x3f) + ((self.m7y as i32) << 8);
        vx += a * sx0;
        vy += c * sx0;
        let (step_x, step_y) = if self.m7_hflip { (-a, -c) } else { (a, c) };
        ((vx, vy), step_x, step_y)
    }

    /// ORG.X and ORG.Y (fullsnes): scroll minus center, squeezed into 10 bits plus a sign.
    fn mode7_origin(&self) -> (i32, i32) {
        let clip = |v: i32| -> i32 {
            let mut o = v & !0x1c00;
            if v < 0 { o |= 0x1c00; }
            o
        };
        (clip(self.m7hofs as i32 - self.m7x as i32), clip(self.m7vofs as i32 - self.m7y as i32))
    }

    /// The 8-bit Mode 7 pixel at map position (px, py). None = see-through (outside the map).
    fn mode7_pixel(&self, px: i32, py: i32) -> Option<u8> {
        let outside = (px | py) & !0x3ff != 0;
        let tile = if outside {
            match self.m7_over {
                2 => return None,
                3 => 0,
                _ => (self.vram[(((py & 0x3ff) >> 3) * 128 + ((px & 0x3ff) >> 3)) as usize] & 0xff) as usize,
            }
        } else {
            (self.vram[((py >> 3) * 128 + (px >> 3)) as usize] & 0xff) as usize
        };
        // Mode 7 tiles are 8x8, one byte per pixel, in the HIGH bytes of VRAM words.
        let addr = tile * 64 + ((py & 7) * 8 + (px & 7)) as usize;
        Some((self.vram[addr] >> 8) as u8)
    }

    /// Sprites for line y. Like the real chip: find up to 32 sprites on the line, then
    /// fetch up to 34 8-pixel slices of them; anything more is dropped and a flag is set.
    fn render_obj(&mut self, y: u16) {
        let sizes = OBJ_SIZES[self.obj_size as usize];
        // Sprites are looked up one line early, so they appear one line lower than BGs.
        let line = (y as i32 - 1) & 0xff;
        let obj_interlace = self.interlace() && self.setini & 2 != 0;
        let first = if self.oam_priority { ((self.oam_reload >> 1) & 0x7f) as usize } else { 0 };

        // Step 1: which sprites touch this line (at most 32).
        let mut found = [0usize; 32];
        let mut count = 0;
        for k in 0..128 {
            let n = (first + k) & 127;
            let (w, h) = self.obj_dims(n, sizes);
            let x = self.obj_x(n);
            let sy = self.oam[n * 4 + 1] as i32;
            let h_on_line = if obj_interlace { h / 2 } else { h };
            if (line - sy) & 0xff >= h_on_line { continue; }
            if !(x > -w && x < 256) && x != -256 { continue; }
            if count == 32 {
                self.range_over = true;
                break;
            }
            found[count] = n;
            count += 1;
        }

        // Step 2: fetch the 8-pixel slices, starting from the LAST sprite found. When 34
        // slices are used up, the first (highest priority) sprites are the ones left out.
        let mut slices = 0;
        'fetch: for &n in found[..count].iter().rev() {
            let (w, h) = self.obj_dims(n, sizes);
            let x = self.obj_x(n);
            let sy = self.oam[n * 4 + 1] as i32;
            let name = self.oam[n * 4 + 2] as u16 | ((self.oam[n * 4 + 3] as u16 & 1) << 8);
            let attr = self.oam[n * 4 + 3];
            let (xflip, yflip) = (attr & 0x40 != 0, attr & 0x80 != 0);
            let prio = (attr >> 4) & 3;
            let pal = (attr >> 1) & 7;
            let mut row = (line - sy) & 0xff;
            if obj_interlace { row = row * 2 + self.field as i32; }
            if yflip {
                if w == h {
                    row = h - 1 - row;
                } else {
                    // The odd flip of the tall sprite sizes (16x32, 32x64): the PPU flips
                    // them as if they were square, so the top and bottom halves are each
                    // flipped upside down but stay where they are.
                    row = (row & !(w - 1)) | (w - 1 - (row & (w - 1)));
                }
            }
            let tiles_wide = w / 8;
            for c in 0..tiles_wide {
                let chunk_x = x + c * 8;
                if chunk_x <= -8 || chunk_x >= 256 { continue; }
                if slices == 34 {
                    self.time_over = true;
                    break 'fetch;
                }
                slices += 1;
                let tc = if xflip { tiles_wide - 1 - c } else { c } as u16;
                let tr = (row >> 3) as u16;
                // Sprite tile numbers wrap inside their 16x16 grid (no carry between rows).
                let lo = ((name & 0x0f) + tc) & 0x0f;
                let hi = (((name >> 4) & 0x0f) + tr) & 0x0f;
                let mut addr = self.obj_base as usize + (((hi << 4) | lo) as usize) * 16 + (row & 7) as usize;
                if name & 0x100 != 0 { addr += ((self.obj_gap + 1) << 12) as usize; }
                let p01 = self.vram[addr & 0x7fff];
                let p23 = self.vram[(addr + 8) & 0x7fff];
                for p in 0..8 {
                    let sx = chunk_x + p;
                    if !(0..256).contains(&sx) { continue; }
                    let bit = if xflip { p } else { 7 - p } as u16;
                    let index = ((p01 >> bit) & 1) | ((p01 >> (bit + 7)) & 2) | (((p23 >> bit) & 1) << 2) | (((p23 >> (bit + 7)) & 2) << 2);
                    if index == 0 { continue; }
                    self.obj_line[sx as usize] = 0x8000 | (prio as u16) << 8 | (128 + pal as u16 * 16 + index);
                }
            }
        }
    }

    /// A sprite's width and height.
    fn obj_dims(&self, n: usize, sizes: [(i32, i32); 2]) -> (i32, i32) {
        let large = (self.oam[0x200 + n / 4] >> ((n % 4) * 2 + 1)) & 1;
        sizes[large as usize]
    }

    /// A sprite's X position: 9 bits, so -256..255.
    fn obj_x(&self, n: usize) -> i32 {
        let hi = (self.oam[0x200 + n / 4] >> ((n % 4) * 2)) & 1;
        let x = self.oam[n * 4] as i32 | (hi as i32) << 8;
        if x >= 256 { x - 512 } else { x }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ppu() -> Ppu { Ppu::new(false) }

    #[test]
    fn vram_port_write_and_read_with_prefetch() {
        let mut p = ppu();
        p.write(0x15, 0x80); // step 1, move on after the high byte
        p.write(0x16, 0x00);
        p.write(0x17, 0x10);
        for i in 0..4u8 {
            p.write(0x18, i);
            p.write(0x19, 0x10 + i);
        }
        assert_eq!(&p.vram[0x1000..0x1004], &[0x1000, 0x1101, 0x1202, 0x1303]);
        // Reading: setting the address fills the buffer. Each read hands out the OLD buffer
        // and refills it from the OLD address, so the first word comes out twice.
        p.write(0x16, 0x00);
        p.write(0x17, 0x10);
        let words: Vec<u8> = (0..6).map(|i| p.read(0x39 + (i & 1)).unwrap()).collect();
        assert_eq!(words, [0x00, 0x10, 0x00, 0x10, 0x01, 0x11]);
    }

    #[test]
    fn vram_writes_blocked_while_drawing() {
        let mut p = ppu();
        p.write(0x00, 0x0f); // forced blank off
        p.vblank = false;
        p.write(0x18, 0x55);
        assert_eq!(p.vram[0], 0);
        p.vblank = true;
        p.write(0x16, 0);
        p.write(0x18, 0x55);
        assert_eq!(p.vram[0], 0x55);
    }

    #[test]
    fn vram_address_remap() {
        let mut p = ppu();
        p.write(0x15, 0x84); // 8-bit remap
        p.write(0x16, 0x21); // YYY=001, xxxxx=00001
        p.write(0x17, 0x00);
        p.write(0x19, 0xab);
        // aaaaaaaaYYYxxxxx -> aaaaaaaaxxxxxYYY: 001_00001 -> 00001_001 = $09
        assert_eq!(p.vram[0x09], 0xab00);
    }

    #[test]
    fn cgram_port() {
        let mut p = ppu();
        p.write(0x21, 5);
        p.write(0x22, 0x34);
        p.write(0x22, 0xff);
        assert_eq!(p.cgram[5], 0x7f34);
        p.write(0x21, 5);
        p.ppu2_mdr = 0;
        assert_eq!(p.read(0x3b), Some(0x34));
        assert_eq!(p.read(0x3b), Some(0x7f));
        assert_eq!(p.cg_addr, 6);
    }

    #[test]
    fn oam_port_word_writes_and_high_table() {
        let mut p = ppu();
        p.write(0x02, 0x00);
        p.write(0x03, 0x00);
        p.write(0x04, 0x11);
        assert_eq!(p.oam[0], 0, "the even byte waits for the odd one");
        p.write(0x04, 0x22);
        assert_eq!(&p.oam[0..2], &[0x11, 0x22]);
        // The high table ($200+) takes single bytes.
        p.write(0x02, 0x00);
        p.write(0x03, 0x01);
        p.write(0x04, 0x99);
        assert_eq!(p.oam[0x200], 0x99);
        // Reading back
        p.write(0x02, 0x00);
        p.write(0x03, 0x00);
        assert_eq!(p.read(0x38), Some(0x11));
        assert_eq!(p.read(0x38), Some(0x22));
    }

    #[test]
    fn scroll_registers_write_twice() {
        let mut p = ppu();
        p.write(0x0d, 0x34);
        p.write(0x0d, 0x02);
        assert_eq!(p.bg[0].hofs & 0x3ff, 0x234);
        assert_eq!(p.m7hofs, 0x234);
        p.write(0x0d, 0x35);
        p.write(0x0d, 0x02);
        assert_eq!(p.bg[0].hofs & 0x3ff, 0x235);
        // Only one write: the fine bits come from the register's old bits 8-10.
        p.write(0x0d, 0x01);
        assert_eq!(p.bg[0].hofs & 0x3ff, 0x100 | 2);
        p.write(0x10, 0xff);
        p.write(0x10, 0x03);
        assert_eq!(p.bg[1].vofs, 0x3ff);
    }

    #[test]
    fn mode7_multiplier() {
        let mut p = ppu();
        p.write(0x1b, 0x00);
        p.write(0x1b, 0x01); // M7A = $0100 = 256
        p.write(0x1c, 0xfe); // last byte to M7B = -2
        let r = p.read(0x34).unwrap() as u32 | (p.read(0x35).unwrap() as u32) << 8 | (p.read(0x36).unwrap() as u32) << 16;
        assert_eq!(r, (-512i32 as u32) & 0xff_ffff);
    }

    #[test]
    fn color_math_add_half_and_clip() {
        let mut p = ppu();
        p.cgadsub = 0x40 | 0x20; // add, half, on the backdrop
        p.cgwsel = 0;
        let fixed = 31;
        let c = p.color_math(BACKDROP, 0x001f, false, (BACKDROP, 0), false, fixed);
        assert_eq!(c, 31, "(31 + 31) / 2 = 31 red");
        p.cgadsub = 0x80 | 0x20; // subtract
        assert_eq!(p.color_math(BACKDROP, 10, false, (BACKDROP, 0), false, 20), 0, "clamps at 0");
    }

    /// Put sprite n at (x, y), tile 0, size small/large, priority 3, palette 0.
    fn set_sprite(p: &mut Ppu, n: usize, x: i32, y: u8, large: bool) {
        p.oam[n * 4] = x as u8;
        p.oam[n * 4 + 1] = y;
        p.oam[n * 4 + 2] = 0;
        p.oam[n * 4 + 3] = 0x30;
        let shift = (n % 4) * 2;
        let hi = &mut p.oam[0x200 + n / 4];
        *hi &= !(3 << shift);
        *hi |= ((x < 0 || x >= 256) as u8) << shift | (large as u8) << (shift + 1);
    }

    /// A PPU with every sprite parked off the bottom of the screen, and tile 0 solid color 1.
    fn sprite_ppu() -> Ppu {
        let mut p = ppu();
        for n in 0..128 { set_sprite(&mut p, n, 0, 240, false); }
        for row in 0..8 { p.vram[row] = 0x00ff; } // plane 0 all set -> color 1
        p.cgram[129] = 0x7fff;
        p
    }

    #[test]
    fn sprites_33_on_a_line_sets_range_over() {
        let mut p = sprite_ppu();
        for n in 0..33 { set_sprite(&mut p, n, (n * 7) as i32, 10, false); }
        p.render_obj(11); // line 11 shows sprite row 0 of Y=10
        assert!(p.range_over);
        assert!(!p.time_over, "33 sprites found, but only 32 x 1 tile fetched");
        // Sprite 32 (the 33rd) was dropped: its last pixel (x = 32*7+7 = 231) is empty.
        let objs = &p.obj_line;
        assert_eq!(objs[231], 0);
        assert_ne!(objs[0], 0);
    }

    #[test]
    fn more_than_34_slices_sets_time_over_and_drops_the_first_sprites() {
        let mut p = sprite_ppu();
        p.write(0x01, 0x00); // 8x8 and 16x16
        // 18 large (16 wide = 2 slices) sprites = 36 slices.
        for n in 0..18 { set_sprite(&mut p, n, (n * 14) as i32, 50, true); }
        p.render_obj(51);
        let objs = &p.obj_line;
        assert!(p.time_over);
        assert!(!p.range_over);
        // Slices are fetched from the last sprite backwards, so sprite 0 lost both slices.
        assert!(objs[0] == 0 && objs[13] == 0, "sprite 0 is dropped");
        assert_ne!(objs[14 * 17], 0, "the last sprite is drawn");
    }

    #[test]
    fn sprite_at_x_minus_256_counts_for_the_limit() {
        let mut p = sprite_ppu();
        set_sprite(&mut p, 0, -256, 10, false);
        for n in 1..33 { set_sprite(&mut p, n, 100, 10, false); }
        p.render_obj(11);
        assert!(p.range_over);
    }

    #[test]
    fn lower_sprite_number_wins_and_priority_rotation() {
        let mut p = sprite_ppu();
        p.cgram[128 + 16 + 1] = 0x001f; // palette 1, color 1: red
        set_sprite(&mut p, 0, 20, 10, false);
        set_sprite(&mut p, 1, 20, 10, false);
        p.oam[1 * 4 + 3] = 0x32; // sprite 1 uses palette 1
        p.render_obj(11);
        let objs = &p.obj_line;
        assert_eq!(objs[20] & 0xff, 129, "sprite 0 (palette 0) is in front");
        // Priority rotation: start from sprite 1 ($2102 = 2 words, $2103 bit 7 = on).
        p.write(0x02, 0x02);
        p.write(0x03, 0x80);
        p.render_obj(11);
        let objs = &p.obj_line;
        assert_eq!(objs[20] & 0xff, 128 + 16 + 1, "now sprite 1 (palette 1) is first, so it's in front");
    }

    /// The tall sprite sizes flip as if they were square: each half flips on its own.
    #[test]
    fn tall_sprites_flip_each_half() {
        let mut p = sprite_ppu();
        p.write(0x01, 0xc0); // size 6: 16x32 small sprites
        for n in 1..128 { set_sprite(&mut p, n, 0, 200, false); } // (32 tall: park them further down)
        // Tile $10 (top half) is color 1, tile $20 (bottom half) is color 2.
        // (Flipped as a square, row 0 shows tile row 1 and row 31 shows tile row 2.)
        for row in 0..8 { p.vram[0x10 * 16 + row] = 0x00ff; p.vram[0x20 * 16 + row] = 0xff00; }
        set_sprite(&mut p, 0, 0, 10, false);
        p.oam[3] = 0x30 | 0x80; // flipped upside down
        p.render_obj(11); // the sprite's row 0
        assert_eq!(p.obj_line[0] & 0xff, 129, "the top half stays on top (a square flip would show the bottom)");
        p.render_obj(11 + 31); // its last row
        assert_eq!(p.obj_line[0] & 0xff, 130, "and the bottom half stays at the bottom");
    }

    /// While drawing, CGRAM writes go to the color the PPU is using, not the CGRAM address.
    #[test]
    fn cgram_writes_while_drawing_go_to_the_color_in_use() {
        let mut p = ppu();
        p.write(0x00, 0x0f);
        p.cg_render = 7;
        p.beam_v = 100;
        p.beam_h = 400;
        p.write(0x21, 0x20);
        p.write(0x22, 0x34);
        p.write(0x22, 0x12);
        assert_eq!(p.cgram[7], 0x1234);
        assert_eq!(p.cgram[0x20], 0);
        // In hblank it goes where it should.
        p.beam_h = 1200;
        p.write(0x22, 0x78);
        p.write(0x22, 0x56);
        assert_eq!(p.cgram[0x21], 0x5678);
    }

    /// While drawing, OAM writes land on the sprite the PPU is checking right now.
    #[test]
    fn oam_writes_while_drawing_go_where_the_ppu_reads() {
        let mut p = ppu();
        p.write(0x00, 0x0f);
        p.write(0x02, 0x00);
        p.beam_v = 100;
        p.beam_h = 40 * 4; // dot 40: sprite 20
        p.write(0x04, 0xab);
        assert_eq!(p.oam[0], 0);
        assert_eq!(p.oam[20 * 4], 0xab);
    }

    /// In Mode 7 the multiplier shows the PPU's own products while it draws.
    #[test]
    fn mode7_multiplier_while_drawing() {
        let mut p = ppu();
        p.write(0x00, 0x0f);
        p.write(0x05, 0x07);
        p.write(0x1b, 0x00); p.write(0x1b, 0x01); // M7A = $0100
        p.write(0x1c, 0x00); p.write(0x1c, 0x02); // M7B = $0200
        p.write(0x1d, 0x00); p.write(0x1d, 0x03); // M7C = $0300
        p.vblank = true;
        let mpy = |p: &mut Ppu| p.read(0x34).unwrap() as i32 | (p.read(0x35).unwrap() as i32) << 8 | (p.read(0x36).unwrap() as i32) << 16;
        assert_eq!(mpy(&mut p), 0x100 * 2, "in vblank: M7A x M7B high byte");
        p.vblank = false;
        p.beam_v = 10;
        p.beam_h = (3 + 40) * 4; // dot 43 = SCREEN.X 40, first half: M7A x 40 / 8
        assert_eq!(mpy(&mut p), 0x100 * 40 / 8);
        p.beam_h = (3 + 40) * 4 + 2; // second half: M7C x 40 / 8
        assert_eq!(mpy(&mut p), 0x300 * 40 / 8);
        p.beam_h = 2 * 4; // dot 2 (SCREEN.X -1.0): M7B x line 10 / 8
        assert_eq!(mpy(&mut p), 0x200 * 10 / 8);
    }

    #[test]
    fn windows_and_logic() {
        let mut p = ppu();
        p.write(0x26, 10); // window 1: 10-20
        p.write(0x27, 20);
        p.write(0x28, 15); // window 2: 15-30
        p.write(0x29, 30);
        p.write(0x23, 0x02); // BG1: window 1 inside
        assert_eq!(p.windows_at(9) & 1, 0);
        assert_eq!(p.windows_at(10) & 1, 1);
        assert_eq!(p.windows_at(20) & 1, 1);
        assert_eq!(p.windows_at(21) & 1, 0);
        p.write(0x23, 0x03); // window 1 outside
        assert_eq!(p.windows_at(9) & 1, 1);
        p.write(0x23, 0x0a); // both windows inside, AND
        p.write(0x2a, 0x01);
        assert_eq!(p.windows_at(12) & 1, 0);
        assert_eq!(p.windows_at(16) & 1, 1);
        p.write(0x2a, 0x02); // XOR
        assert_eq!(p.windows_at(16) & 1, 0);
        assert_eq!(p.windows_at(25) & 1, 1);
        p.write(0x26, 50); // left > right: empty window
        p.write(0x23, 0x02);
        assert_eq!(p.windows_at(50) & 1, 0);
    }

    #[test]
    fn offset_per_tile_changes_columns_but_not_the_first() {
        let mut p = ppu();
        p.write(0x05, 2); // mode 2
        p.write(0x09, 0x10); // BG3 map at word $1000
        // BG3 row 0 = horizontal values, row 1 = vertical values. Column 0 (applies to screen
        // column 1) moves BG1 to scroll x=64; column 1 sets BG1's vertical scroll to 100.
        p.vram[0x1000] = 0x2000 | 64;
        p.vram[0x1000 + 32 + 1] = 0x2000 | 100;
        let (mut h, mut v) = (3, 7);
        p.offset_per_tile(0, 1, &mut h, &mut v);
        assert_eq!((h, v), (64 | 3, 7));
        let (mut h, mut v) = (3, 7);
        p.offset_per_tile(0, 2, &mut h, &mut v);
        assert_eq!((h, v), (3, 100));
        // BG2 isn't affected by entries that only have the BG1 bit.
        let (mut h, mut v) = (3, 7);
        p.offset_per_tile(1, 1, &mut h, &mut v);
        assert_eq!((h, v), (3, 7));
    }

    #[test]
    fn direct_color_bits() {
        // index BBGGGRRR = 11_111_111, palette bgr = 111 -> red/green %11110, blue %11100
        assert_eq!(Ppu::direct_color(0xff, 7), 30 | 30 << 5 | 28 << 10);
        assert_eq!(Ppu::direct_color(0x01, 0), 4);
    }
}

// Save states (src/state.rs): all three memories, every register, and the picture.
impl crate::state::Save for Bg {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, map_base, map_size, tile_base, hofs, vofs, big_tiles, mosaic);
    }
}

impl crate::state::Save for Ppu {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, vram, cgram, oam, force_blank, brightness,
            obj_size, obj_base, obj_gap, oam_reload, oam_addr, oam_priority, oam_latch,
            mode, bg3_priority, mosaic_size, bg_old, m7_old,
            vram_step, vram_remap, vram_incr_high, vram_addr, vram_latch,
            m7_hflip, m7_vflip, m7_over, m7a, m7b, m7c, m7d, m7x, m7y, m7hofs, m7vofs,
            cg_addr, cg_high, cg_latch, win_sel, win_logic, wh, tm, ts, tmw, tsw, cgwsel, cgadsub, fixed,
            setini, ppu1_mdr, ppu2_mdr, h_latch, v_latch, h_flip, v_flip, counters_latched,
            time_over, range_over, field, pal, vblank, mosaic_y, mosaic_left,
            cur_hires, cur_interlace, cur_overscan, frame_hires, frame_interlace, frame_overscan,
            line_y, line_x, line_row, obj_line, prev_valid, prev_layer, prev_color, prev_obj_math, prev_math_win,
            cg_render);
        s.subs("bg", &mut self.bg);
        // The finished picture (so loading shows it right away, and so an interlaced
        // picture's other half is there). Rewind leaves it out to save memory.
        if !s.without_picture { s.val("framebuffer", &mut self.framebuffer); }
    }
}
