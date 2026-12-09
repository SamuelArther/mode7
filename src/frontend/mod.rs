//! The playable frontend: a window to see the game, speakers to hear it, a keyboard or
//! controller to play it, and the clock that keeps it all running at real SNES speed.
//!
//! This file doesn't know anything about Windows (or macOS, or Linux). It does the parts
//! that are the same everywhere:
//!   - running the console one TV frame at a time
//!   - getting the finished picture out of the PPU, and working out its shape on a TV
//!   - deciding WHEN to run each frame (pacing)
//!   - turning the sound chip's 32 kHz sound into what the speakers want, keeping the
//!     sound queue at a steady level
//!   - turning keyboard keys / controller buttons into SNES buttons
//!   - battery saves (the cartridge's save RAM, kept in a file)
//!
//! Everything that needs the operating system goes through the small `Platform` trait
//! below. win32.rs is the Windows version of it. A macOS one (AppKit + CoreAudio) or a
//! Linux one (Wayland/X11 + PipeWire) only has to fill in the same few functions.
//!
//! (The design, and a lot of the code, comes from PSXP's frontend, the PS1 emulator.)

#[cfg(windows)]
mod win32;
mod picker;
pub use picker::romdir_command;

use mode7::cart::Cart;
use mode7::joypad as snes_pad;
use mode7::ppu::{Ppu, FB_WIDTH};
use mode7::snes::Snes;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// ======================================================================================
// Numbers about the real console
// ======================================================================================

/// The NTSC master clock: 21.477272 MHz (6 times the TV color signal, 315/88 MHz).
const NTSC_MASTER: f64 = 315.0 / 88.0 * 6_000_000.0;
/// An NTSC frame is 262 lines of 1364 master cycles, minus 4 cycles on every other frame
/// (one short line keeps the picture in step with the TV): 357,366 cycles on average.
/// That's about 60.0988 frames a second (not quite 60!).
pub const NTSC_FPS: f64 = NTSC_MASTER / (262.0 * 1364.0 - 2.0);
/// PAL (Europe): a 21.28137 MHz master clock and 312 lines of 1364: about 50.007 frames a second.
pub const PAL_FPS: f64 = 21_281_370.0 / (312.0 * 1364.0);
/// The sound chip (DSP) makes one stereo sample every 32 of its clock ticks. On paper
/// that's 32,000 a second, but the sound board has its own crystal, and on real consoles
/// it runs a little fast: about 32,040 a second. We go by the real number.
pub const DSP_RATE: f64 = 32_040.0;
/// How much sound we try to keep waiting in the queue (60 ms). Less = lower delay but
/// more risk of crackles; more = safer but you hear things a bit late.
const AUDIO_TARGET_SECS: f64 = 0.06;
/// SNES pixels are a little wider than they are tall: 8 wide for every 7 tall.
const PIXEL_ASPECT: f32 = 8.0 / 7.0;

/// How the picture is shaped in the window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Aspect {
    /// Like a real SNES on a TV: each pixel 8 wide for every 7 tall, so the whole picture
    /// comes out about 4:3. (`--aspect 4:3`, the normal one)
    Tv,
    /// Square pixels: 256x224 shown exactly as stored, a bit narrower. (`--aspect native`)
    Native,
}

impl Aspect {
    fn parse(s: &str) -> Result<Aspect, String> {
        match s.to_ascii_lowercase().as_str() {
            "4:3" | "tv" => Ok(Aspect::Tv),
            "native" | "1:1" | "square" => Ok(Aspect::Native),
            _ => Err(format!("--aspect is 4:3 or native, not \"{s}\"")),
        }
    }
    fn flipped(self) -> Aspect {
        match self { Aspect::Tv => Aspect::Native, Aspect::Native => Aspect::Tv }
    }
    /// How wide one (normal, not hires) SNES pixel looks compared to its height.
    fn pixel_width(self) -> f32 {
        match self { Aspect::Tv => PIXEL_ASPECT, Aspect::Native => 1.0 }
    }
    fn describe(self) -> &'static str {
        match self { Aspect::Tv => "4:3 (like a TV)", Aspect::Native => "native (square pixels)" }
    }
}

// ======================================================================================
// What a platform (an OS backend) has to provide
// ======================================================================================

/// One picture, ready to show: `width * height` pixels, each 0x00RRGGBB.
/// `aspect` is how wide the picture should LOOK compared to its height, which isn't the
/// same as width/height, because SNES pixels aren't square.
pub struct Frame {
    pub pixels: Vec<u32>,
    pub width: usize,
    pub height: usize,
    pub aspect: f32,
}

/// Something that can put a Frame on screen. Right now that's plain GDI (StretchDIBits);
/// later a Direct3D/Vulkan/Metal renderer can implement this same trait and take over.
pub trait Presenter {
    fn present(&mut self, frame: &Frame);
}

/// Keys the frontend cares about, named the same on every OS.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up, Down, Left, Right,
    Enter, Escape, Backspace, Space, Tab, RShift,
    /// F1..F12
    F(u8),
    /// letters A-Z and digits 0-9 (always uppercase)
    Char(char),
}

/// Things that happened since we last asked.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    /// the window's close button (or Alt+F4)
    Quit,
    /// a key went down (auto-repeat already filtered out). `alt` = Alt was held.
    KeyDown { key: Key, alt: bool },
}

/// A controller, in "positions" rather than brand names: SOUTH is the bottom face button
/// (Xbox A), EAST the right one, and so on. The bits happen to match XInput's layout so
/// the Windows backend can pass them straight through.
#[derive(Clone, Copy, Default, Debug)]
pub struct Gamepad {
    pub buttons: u32,
    pub lx: i16, pub ly: i16, // left stick, up = positive
    pub lt: u8, pub rt: u8,   // triggers, 0-255
}
pub mod gp {
    pub const UP: u32 = 0x0001;
    pub const DOWN: u32 = 0x0002;
    pub const LEFT: u32 = 0x0004;
    pub const RIGHT: u32 = 0x0008;
    pub const START: u32 = 0x0010;
    pub const BACK: u32 = 0x0020;
    pub const L_BUMPER: u32 = 0x0100;
    pub const R_BUMPER: u32 = 0x0200;
    pub const SOUTH: u32 = 0x1000;
    pub const EAST: u32 = 0x2000;
    pub const WEST: u32 = 0x4000;
    pub const NORTH: u32 = 0x8000;
}

/// Everything the frontend needs from the operating system. Small on purpose, so a new OS
/// is a day's work, not a rewrite.
pub trait Platform {
    /// Handle whatever the OS sent us (close button, key presses...).
    fn poll(&mut self, events: &mut Vec<Event>);
    /// Show a picture.
    fn present(&mut self, frame: &Frame);
    /// Wait for the screen's next refresh. Returns false if this OS/screen can't do that
    /// right now (then we pace with the clock instead).
    fn wait_vsync(&mut self) -> bool;
    /// How many times a second the screen the window is on refreshes, if the OS says.
    fn refresh_rate(&mut self) -> Option<f64>;
    fn toggle_fullscreen(&mut self);
    fn set_title(&mut self, title: &str);
    /// Is our window the one the player is using? (We ignore input when it isn't, so
    /// keys pressed in another program don't move things in the game.)
    fn focused(&self) -> bool;
    /// Is this key held down right now?
    fn key_held(&self, key: Key) -> bool;
    /// Connected controllers.
    fn gamepads(&mut self, out: &mut Vec<Gamepad>);
    /// How many samples a second the speakers play, or None if there's no sound device.
    fn audio_rate(&self) -> Option<u32>;
    /// Stereo sample PAIRS still waiting to be played, or None if there's no sound device.
    fn audio_queued(&mut self) -> Option<usize>;
    /// Queue interleaved stereo samples (L, R, L, R...) at `audio_rate`.
    fn audio_write(&mut self, samples: &[i16]);
}

// ======================================================================================
// Input mapping
// ======================================================================================

/// Keyboard: arrows = d-pad. The four face buttons sit in a little square on the left
/// hand, laid out like the SNES controller's diamond:
///     A = Y   S = X
///     Z = B   X = A
/// Q/W = L/R, Enter = Start, Right Shift or Backspace = Select.
const KEYMAP: &[(Key, u16)] = &[
    (Key::Up, snes_pad::UP), (Key::Down, snes_pad::DOWN), (Key::Left, snes_pad::LEFT), (Key::Right, snes_pad::RIGHT),
    (Key::Char('Z'), snes_pad::B), (Key::Char('X'), snes_pad::A), (Key::Char('A'), snes_pad::Y), (Key::Char('S'), snes_pad::X),
    (Key::Char('Q'), snes_pad::L), (Key::Char('W'), snes_pad::R),
    (Key::Enter, snes_pad::START), (Key::RShift, snes_pad::SELECT), (Key::Backspace, snes_pad::SELECT),
];

/// Controller: by position, not by letter. The SNES's bottom button is B, but an Xbox
/// pad's bottom button says "A", so Xbox A = SNES B, Xbox B = SNES A, and so on. That way
/// your thumb is in the same place it would be on a real SNES pad.
const PADMAP: &[(u32, u16)] = &[
    (gp::SOUTH, snes_pad::B), (gp::EAST, snes_pad::A), (gp::WEST, snes_pad::Y), (gp::NORTH, snes_pad::X),
    (gp::L_BUMPER, snes_pad::L), (gp::R_BUMPER, snes_pad::R), (gp::START, snes_pad::START), (gp::BACK, snes_pad::SELECT),
    (gp::UP, snes_pad::UP), (gp::DOWN, snes_pad::DOWN), (gp::LEFT, snes_pad::LEFT), (gp::RIGHT, snes_pad::RIGHT),
];

/// How far a stick has to be pushed (out of 32767) to count as pressing the d-pad.
const STICK_DEADZONE: i16 = 16_000;

/// Read the keyboard + controllers and work out what each SNES controller port is holding.
/// Port 1 gets the keyboard and the first controller; port 2 gets the second controller.
fn read_input(p: &mut dyn Platform, pads: &mut Vec<Gamepad>) -> [u16; 2] {
    let mut out = [0u16; 2];
    pads.clear();
    if !p.focused() { return out; } // the player is in another program
    for &(k, b) in KEYMAP { if p.key_held(k) { out[0] |= b; } }
    p.gamepads(pads);
    for (i, pad) in pads.iter().take(2).enumerate() {
        for &(g, b) in PADMAP { if pad.buttons & g != 0 { out[i] |= b; } }
        // the triggers work as L and R too, and the left stick works as the d-pad
        if pad.lt > 64 { out[i] |= snes_pad::L; }
        if pad.rt > 64 { out[i] |= snes_pad::R; }
        if pad.lx < -STICK_DEADZONE { out[i] |= snes_pad::LEFT; }
        if pad.lx > STICK_DEADZONE { out[i] |= snes_pad::RIGHT; }
        if pad.ly > STICK_DEADZONE { out[i] |= snes_pad::UP; }
        if pad.ly < -STICK_DEADZONE { out[i] |= snes_pad::DOWN; }
    }
    out.map(no_opposites)
}

/// A real d-pad can't press opposite directions at once, and some games break if you do
/// (Link walks through walls in Zelda), so if both are held, neither counts.
fn no_opposites(mut b: u16) -> u16 {
    use snes_pad::{DOWN, LEFT, RIGHT, UP};
    if b & (LEFT | RIGHT) == LEFT | RIGHT { b &= !(LEFT | RIGHT); }
    if b & (UP | DOWN) == UP | DOWN { b &= !(UP | DOWN); }
    b
}

/// Pretend button presses for testing without a person: MODE7_PAD="start@600,a@700-760"
/// holds Start on frame 600 (for a few frames) and A from frame 700 to 760.
/// Put "2:" in front of a button for controller 2 ("2:start@600").
struct PadScript {
    /// (port, buttons, first frame, last frame)
    presses: Vec<(usize, u16, u64, u64)>,
}

/// How many frames a scripted press with no end frame is held for (a quick tap).
const TAP_FRAMES: u64 = 6;

impl PadScript {
    fn parse(s: &str) -> Result<PadScript, String> {
        let mut presses = Vec::new();
        for item in s.split(',').map(str::trim).filter(|x| !x.is_empty()) {
            let bad = || format!("MODE7_PAD: can't understand \"{item}\" (try start@600 or a@700-760)");
            let (name, when) = item.split_once('@').ok_or_else(bad)?;
            let (port, name) = match name.split_once(':') {
                Some(("2", n)) => (1, n),
                Some(("1", n)) => (0, n),
                Some(_) => return Err(bad()),
                None => (0, name),
            };
            let button = match name.to_ascii_lowercase().as_str() {
                "b" => snes_pad::B, "y" => snes_pad::Y, "select" => snes_pad::SELECT, "start" => snes_pad::START,
                "up" => snes_pad::UP, "down" => snes_pad::DOWN, "left" => snes_pad::LEFT, "right" => snes_pad::RIGHT,
                "a" => snes_pad::A, "x" => snes_pad::X, "l" => snes_pad::L, "r" => snes_pad::R,
                _ => return Err(bad()),
            };
            let (first, last) = match when.split_once('-') {
                Some((a, b)) => (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?),
                None => { let a: u64 = when.parse().map_err(|_| bad())?; (a, a + TAP_FRAMES - 1) }
            };
            presses.push((port, button, first, last));
        }
        Ok(PadScript { presses })
    }

    /// The scripted buttons held on frame `n` (counting from 1).
    fn held(&self, n: u64) -> [u16; 2] {
        let mut out = [0u16; 2];
        for &(port, b, first, last) in &self.presses {
            if (first..=last).contains(&n) { out[port] |= b; }
        }
        out
    }
}

/// Pretend presses of the emulator's own keys, for testing without a person:
/// MODE7_KEYS="f5@100,f9@200,tab@300-400" presses F5 on frame 100, F9 on frame 200, and
/// holds Tab from frame 300 to 400. The frame numbers count frames the game has run (and
/// rewind steps, so "r@500-550" rewinds 50 steps and then lets go).
struct KeyScript {
    /// (key, first frame, last frame)
    presses: Vec<(Key, u64, u64)>,
    /// how many presses have been sent already (they're in frame order)
    sent: usize,
}

impl KeyScript {
    fn parse(s: &str) -> Result<KeyScript, String> {
        let mut presses = Vec::new();
        for item in s.split(',').map(str::trim).filter(|x| !x.is_empty()) {
            let bad = || format!("MODE7_KEYS: can't understand \"{item}\" (try f5@100 or tab@300-400)");
            let (name, when) = item.split_once('@').ok_or_else(bad)?;
            let name = name.to_ascii_lowercase();
            let key = match name.as_str() {
                "tab" => Key::Tab,
                "backspace" => Key::Backspace,
                "esc" | "escape" => Key::Escape,
                n if n.len() == 1 && n.chars().all(|c| c.is_ascii_alphanumeric()) => Key::Char(n.chars().next().unwrap().to_ascii_uppercase()),
                n => match n.strip_prefix('f').and_then(|d| d.parse::<u8>().ok()) {
                    Some(d) if (1..=12).contains(&d) => Key::F(d),
                    _ => return Err(bad()),
                },
            };
            let (first, last) = match when.split_once('-') {
                Some((a, b)) => (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?),
                None => { let a: u64 = when.parse().map_err(|_| bad())?; (a, a) }
            };
            presses.push((key, first, last));
        }
        presses.sort_by_key(|p| p.1);
        Ok(KeyScript { presses, sent: 0 })
    }

    /// Key presses due by frame `n` that haven't been sent yet.
    fn due(&mut self, n: u64, out: &mut Vec<Event>) {
        while let Some(&(key, first, _)) = self.presses.get(self.sent) {
            if first > n { break; }
            out.push(Event::KeyDown { key, alt: false });
            self.sent += 1;
        }
    }

    /// Is this key held on frame `n`?
    fn held(&self, key: Key, n: u64) -> bool {
        self.presses.iter().any(|&(k, first, last)| k == key && (first..=last).contains(&n))
    }
}

// ======================================================================================
// The picture
// ======================================================================================

/// Copy the PPU's finished picture into `f`.
///
/// It's 256 pixels wide, or 512 when the game used "hires" on any line (then the normal
/// lines are just stretched to match). It's 224 lines tall, or 239 in the PPU's "overscan"
/// mode, and double that (448/478) when the game uses interlace. We show all of it: SNES
/// games don't hide junk at the edges like some NES games do.
///
/// The pixels are always copied as they are; `aspect` only changes the shape the window
/// draws them in.
pub fn display_frame(ppu: &Ppu, f: &mut Frame, aspect: Aspect) {
    let (w, h) = ppu.frame_size();
    f.width = w;
    f.height = h;
    f.pixels.clear();
    f.pixels.reserve(w * h);
    for y in 0..h {
        let row = &ppu.framebuffer[y * FB_WIDTH..][..FB_WIDTH];
        if w == FB_WIDTH {
            f.pixels.extend_from_slice(row);
        } else {
            // The PPU stores normal-width lines with each pixel twice; take one of each pair.
            f.pixels.extend(row.iter().skip(1).step_by(2));
        }
    }
    // How wide it LOOKS: 256 SNES pixels (8:7 each on a TV, square in native), next to how
    // many lines there are. Hires pixels are half as wide and interlaced lines half as
    // tall, so a 512x448 picture has the same shape as a 256x224 one.
    let width = if ppu.frame_hires { w / 2 } else { w } as f32 * aspect.pixel_width();
    let lines = if ppu.frame_interlace { h / 2 } else { h } as f32;
    f.aspect = width / lines;
}

/// Save a Frame as a PNG picture.
fn save_png(path: &Path, f: &Frame) -> std::io::Result<()> {
    let rgb: Vec<u8> = f.pixels.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
    mode7::png::write_png(path, f.width, f.height, &rgb)
}

// ======================================================================================
// Battery saves: the cartridge's save RAM, kept as a file in ~/.mode7/saves
// ======================================================================================

/// Many SNES cartridges have a little RAM chip with a watch battery, so your save file
/// stays when the power is off. We keep that RAM in a .srm file (the usual name for it:
/// other emulators can open ours, and ours can open theirs).
///
/// Games write a save as lots of small pieces, so we wait until the game has stopped
/// writing for about a second before saving, then save the whole thing at once.
struct SramSaver {
    /// the .srm file (None = this game has no save RAM)
    path: Option<PathBuf>,
    /// what's in the file right now
    on_disk: Vec<u8>,
    /// what the save RAM looked like last frame, to spot the game writing to it
    last_seen: Vec<u8>,
    /// when the game last changed the save RAM
    last_change: Option<Instant>,
}

/// Where battery saves go: ~/.mode7/saves, or MODE7_SAVE_DIR if that's set (for testing).
fn save_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MODE7_SAVE_DIR").filter(|d| !d.is_empty()) { return d.into(); }
    mode7_home().join("saves")
}

impl SramSaver {
    /// Set up saving for this game and load its save file into the cartridge, if there is one.
    fn new(rom_path: &Path, cart: &mut Cart) -> SramSaver {
        // The header's cartridge type says if there's a battery. Without one (Star Fox's
        // Super FX work RAM, say) the RAM forgets everything at power off, so there's
        // nothing to save.
        let battery = matches!(cart.header.cart_type & 0x0f, 0x02 | 0x05 | 0x06);
        if cart.sram.is_empty() || !battery {
            return SramSaver { path: None, on_disk: Vec::new(), last_seen: Vec::new(), last_change: None };
        }
        let name = rom_path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "game".into());
        let path = save_dir().join(format!("{name}.srm"));
        match std::fs::read(&path) {
            Ok(data) => {
                // A save from another emulator can be a different size: copy what fits.
                let n = data.len().min(cart.sram.len());
                cart.sram[..n].copy_from_slice(&data[..n]);
                println!("[mode7] loaded the battery save {}", path.display());
            }
            Err(_) => println!("[mode7] no battery save yet (it will go in {})", path.display()),
        }
        cart.load_battery(); // (chips that keep their battery RAM inside themselves)
        SramSaver { path: Some(path), on_disk: cart.sram.clone(), last_seen: cart.sram.clone(), last_change: None }
    }

    /// Call once a frame. Saves when the game has written something new and then left the
    /// save RAM alone for a second. `force` = save right now if anything is new (quitting).
    fn update(&mut self, sram: &[u8], force: bool) {
        let Some(path) = &self.path else { return };
        if sram != &self.last_seen[..] {
            self.last_seen.copy_from_slice(sram);
            self.last_change = Some(Instant::now());
        }
        if sram == &self.on_disk[..] { return; }
        let settled = self.last_change.is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
        if !(settled || force) { return; }
        match write_file_safely(path, sram) {
            Ok(()) => {
                self.on_disk.copy_from_slice(sram);
                println!("[mode7] saved the battery save to {}", path.display());
            }
            Err(e) => {
                eprintln!("[mode7] couldn't save {}: {e}", path.display());
                // don't try again every single frame
                self.on_disk.copy_from_slice(sram);
            }
        }
    }
}

/// Write a file without ever leaving a half-written one behind: write a temporary file
/// next to it first, then swap it in. If the power goes out in the middle, the old save
/// is still there.
fn write_file_safely(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

// ======================================================================================
// Save states: F5 saves the exact moment, F9 jumps back to it (src/state.rs)
// ======================================================================================

/// Where save states go: ~/.mode7/states, or MODE7_STATE_DIR if that's set (for testing).
/// One per game: `<game>.m7s`.
fn state_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MODE7_STATE_DIR").filter(|d| !d.is_empty()) { return d.into(); }
    mode7_home().join("states")
}

/// ~/.mode7, where Mode7 keeps everything it saves.
fn mode7_home() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_else(|| ".".into());
    PathBuf::from(home).join(".mode7")
}

/// F5: save the state to the game's file.
fn save_state_file(snes: &mut Snes, path: &Path) {
    let data = snes.save_state();
    match write_file_safely(path, &data) {
        Ok(()) => println!("[mode7] saved state ({} KB) to {}", data.len() / 1024, path.display()),
        Err(e) => eprintln!("[mode7] couldn't save the state to {}: {e}", path.display()),
    }
}

/// F9: load the game's state file (if there is one).
fn load_state_file(snes: &mut Snes, path: &Path) {
    match std::fs::read(path) {
        Ok(data) => match snes.load_state(&data) {
            Ok(()) => println!("[mode7] loaded state from {}", path.display()),
            Err(e) => eprintln!("[mode7] couldn't load {}: {e}", path.display()),
        },
        Err(_) => println!("[mode7] no saved state yet for this game (press F5 to make one)"),
    }
}

// ======================================================================================
// Sound: change the rate, and keep the queue steady
// ======================================================================================

/// The SNES makes sound at about 32,040 samples a second, but the speakers want 48,000
/// (or 44,100), so every sound has to be "stretched" to the new rate (resampled).
///
/// On top of that, the game makes sound at its own speed and the speakers play it at
/// theirs, and the two never match perfectly (especially when one game frame is shown
/// per screen refresh on a 60 Hz screen). So we stretch or squeeze the sound by an extra
/// hair, too little to hear, to keep about 60 ms waiting in the queue: never empty
/// (crackles) and never piling up (delay).
struct AudioSync {
    /// output samples per SNES sample, before the steering: e.g. 48000 / 32040
    base: f64,
    /// how many samples we want waiting
    target: f64,
    pos: f64,       // where we are between input samples
    prev: [f32; 2], // the last input sample, for blending into the next batch
    drift: f64,     // slow correction that learns the long-term speed difference
    buf: Vec<i16>,
}

impl AudioSync {
    fn new(out_rate: u32) -> Self {
        AudioSync {
            base: out_rate as f64 / DSP_RATE,
            target: out_rate as f64 * AUDIO_TARGET_SECS,
            pos: -1.0, prev: [0.0; 2], drift: 0.0, buf: Vec::new(),
        }
    }

    /// Decide how much to stretch, based on how full the queue is.
    fn ratio(&mut self, queued: usize) -> f64 {
        let err = ((self.target - queued as f64) / self.target).clamp(-1.0, 1.0);
        self.drift = (self.drift + err * 0.0002).clamp(-0.02, 0.02);
        self.base * (1.0 + err * 0.005 + self.drift)
    }

    /// Stretch `input` (stereo) by `ratio` (output samples per input sample), blending
    /// between neighboring samples.
    fn resample(&mut self, input: &[i16], ratio: f64) -> &[i16] {
        self.buf.clear();
        let n = input.len() / 2;
        if n == 0 { return &self.buf; }
        let step = 1.0 / ratio;
        let at = |i: isize, ch: usize, prev: &[f32; 2]| if i < 0 { prev[ch] } else { input[i as usize * 2 + ch] as f32 };
        let mut p = self.pos;
        while p < (n - 1) as f64 {
            let i = p.floor() as isize;
            let t = (p - i as f64) as f32;
            for ch in 0..2 {
                let (a, b) = (at(i, ch, &self.prev), at(i + 1, ch, &self.prev));
                self.buf.push((a + (b - a) * t).round() as i16);
            }
            p += step;
        }
        self.pos = p - n as f64;
        self.prev = [input[(n - 1) * 2] as f32, input[(n - 1) * 2 + 1] as f32];
        &self.buf
    }
}

// ======================================================================================
// Options
// ======================================================================================

struct Options {
    rom: Option<PathBuf>,
    /// keep the window invisible (testing / headless). Also means no speakers.
    hidden: bool,
    /// stop after this many frames
    frames: Option<u64>,
    /// save these frame numbers as pictures
    dump: Vec<u64>,
    dump_dir: PathBuf,
    /// save all the sound (as the SNES made it, 32 kHz) to this .wav file
    wav: Option<PathBuf>,
    /// run as fast as possible (for measuring speed)
    uncapped: bool,
    mute: bool,
    /// print the speed every second
    stats: bool,
    /// the picture's shape (F3 flips it while playing)
    aspect: Aspect,
}

fn env_on(name: &str) -> bool { std::env::var(name).map(|v| !v.is_empty() && v != "0").unwrap_or(false) }

impl Options {
    /// Settings come from flags (`--hidden`), and a few also from environment variables
    /// with the same names (`MODE7_HIDDEN=1`), whichever is easier.
    fn parse(args: &[String]) -> Result<Options, String> {
        let mut o = Options {
            rom: None,
            hidden: env_on("MODE7_HIDDEN"),
            frames: std::env::var("MODE7_FRAMES").ok().and_then(|v| v.parse().ok()),
            dump: Vec::new(),
            dump_dir: ".".into(),
            wav: None,
            uncapped: env_on("MODE7_UNCAPPED"),
            mute: env_on("MODE7_MUTE"),
            stats: env_on("MODE7_STATS"),
            aspect: Aspect::Tv,
        };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
            match a.as_str() {
                "--hidden" => o.hidden = true,
                "--uncapped" => o.uncapped = true,
                "--mute" => o.mute = true,
                "--stats" => o.stats = true,
                "--frames" => o.frames = Some(val()?.parse().map_err(|_| "--frames needs a number")?),
                "--dump" => o.dump = val()?.split(',').filter_map(|x| x.trim().parse().ok()).collect(),
                "--dump-dir" => o.dump_dir = val()?.into(),
                "--wav" => o.wav = Some(val()?.into()),
                "--aspect" => o.aspect = Aspect::parse(&val()?)?,
                s if s.starts_with("--") => return Err(format!("unknown option {s}")),
                s if o.rom.is_none() => o.rom = Some(s.into()),
                s => return Err(format!("only one game at a time (what's \"{s}\"?)")),
            }
        }
        Ok(o)
    }
}

/// Rewind keeps a save state every this many frames...
const REWIND_EVERY: u64 = 4;
/// ...and this many of them (10 seconds of an NTSC game).
const REWIND_KEEP: usize = 150;
/// Holding Tab runs this many frames for each one.
const FAST_FORWARD: u64 = 4;

const USAGE: &str = "usage: mode7 play <rom.sfc> [--hidden] [--frames N] [--dump N,N,...] [--dump-dir DIR] [--wav FILE] [--stats] [--uncapped] [--mute] [--aspect 4:3|native]";

// ======================================================================================
// mode7 play <rom>
// ======================================================================================

pub fn play(args: &[String]) {
    let o = match Options::parse(args) {
        Ok(o) => o,
        Err(e) => { eprintln!("{e}\n{USAGE}"); std::process::exit(2); }
    };
    // No game named: show the menu of games in the games folder.
    let Some(rom) = o.rom.clone().or_else(picker::pick_game) else { std::process::exit(2) };
    let mut cart = match Cart::load(&rom) {
        Ok(c) => c,
        Err(e) => { eprintln!("{e}"); std::process::exit(1); }
    };
    let script = match std::env::var("MODE7_PAD") {
        Ok(s) => match PadScript::parse(&s) {
            Ok(p) => Some(p),
            Err(e) => { eprintln!("{e}"); std::process::exit(2); }
        },
        Err(_) => None,
    };
    let keys = match std::env::var("MODE7_KEYS") {
        Ok(s) => match KeyScript::parse(&s) {
            Ok(k) => Some(k),
            Err(e) => { eprintln!("{e}"); std::process::exit(2); }
        },
        Err(_) => None,
    };
    for w in &cart.warnings { eprintln!("[mode7] warning: {w}"); }
    let saver = SramSaver::new(&rom, &mut cart);
    let name = rom.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let title = format!("Mode7 {} beta - {name}", env!("CARGO_PKG_VERSION"));
    println!("[mode7] {} ({}, {})", cart.header.title, cart.map, if cart.header.is_pal() { "PAL 50 Hz" } else { "NTSC 60 Hz" });

    let mut p = match new_platform(&title, o.hidden, o.aspect) {
        Ok(p) => p,
        Err(e) => { eprintln!("couldn't open a window: {e}"); std::process::exit(1); }
    };
    let state_path = state_dir().join(format!("{name}.m7s"));
    run(&mut *p, Snes::new(cart), saver, Scripts { pad: script, keys }, &o, &title, &state_path);
}

#[cfg(windows)]
fn new_platform(title: &str, hidden: bool, aspect: Aspect) -> Result<Box<dyn Platform>, String> {
    // the window starts out the shape of a normal 256x224 picture
    Ok(Box::new(win32::Win32::new(title, hidden, 256.0 * aspect.pixel_width() / 224.0)?))
}
#[cfg(not(windows))]
fn new_platform(_title: &str, _hidden: bool, _aspect: Aspect) -> Result<Box<dyn Platform>, String> {
    Err("there's no window/sound backend for this OS yet (macOS and Linux are planned)".into())
}

/// The pretend controller and keyboard (for testing without a person).
struct Scripts {
    pad: Option<PadScript>,
    keys: Option<KeyScript>,
}

/// The main loop.
///
/// Pacing (when to run the next frame):
///   - On a screen that refreshes at the game's speed (~60 Hz for NTSC games, ~50 Hz for
///     PAL ones) we run exactly one SNES frame per screen refresh. Motion is perfectly
///     smooth; the tiny speed difference (60.0 vs 60.0988) is soaked up by the sound.
///   - On any other screen (like a 165 Hz laptop) we run frames by the real SNES clock
///     and show each new one at the next refresh.
fn run(p: &mut dyn Platform, mut snes: Snes, mut saver: SramSaver, mut scripts: Scripts, o: &Options, title: &str, state_path: &Path) {
    let fps = if snes.bus.timing.pal { PAL_FPS } else { NTSC_FPS };
    let frame_secs = 1.0 / fps;
    let mut frame = Frame { pixels: Vec::new(), width: 0, height: 0, aspect: 4.0 / 3.0 };
    let mut aspect = o.aspect;
    let mut events = Vec::new();
    let mut pads = Vec::new();
    let mut audio = p.audio_rate().map(AudioSync::new);
    let mut wav: Vec<i16> = Vec::new();
    let mut made_samples = 0usize; // sound the SNES made, in stereo pairs (for the summary)
    if let Some(rate) = p.audio_rate() {
        // a little silence up front so the speakers never start out empty
        p.audio_write(&vec![0i16; (rate as f64 * AUDIO_TARGET_SECS) as usize * 2]);
    }

    // time between screen refreshes: what the OS says, or else measured (smoothed)
    let mut refresh = p.refresh_rate().map_or(1.0 / 60.0, |hz| 1.0 / hz);
    let mut os_refresh = p.refresh_rate().is_some();
    let mut slow_frames = 0u64; // times we fell so far behind that we skipped ahead
    let mut last_vsync = Instant::now();
    let mut clock_start = Instant::now();
    let mut by_clock: u64 = 0;
    let start = Instant::now();
    let (mut emulated, mut shown, mut locked_frames) = (0u64, 0u64, 0u64);
    let mut title_timer = Instant::now();
    let mut title_frames = 0u64;
    let (mut busy, mut worst) = (Duration::ZERO, Duration::ZERO); // time spent emulating (for --stats)
    let mut busy_total = Duration::ZERO;
    // Rewind: a save state every REWIND_EVERY frames, the newest at the back.
    let mut rewind: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    // MODE7_KEYS counts frames run plus rewind steps (so a scripted R gets let go).
    let mut rewound = 0u64;

    'main: loop {
        events.clear();
        p.poll(&mut events);
        if let Some(k) = &mut scripts.keys { k.due(emulated + rewound + 1, &mut events); }
        for e in &events {
            match *e {
                Event::Quit | Event::KeyDown { key: Key::Escape, .. } => break 'main,
                Event::KeyDown { key: Key::F(11), .. } | Event::KeyDown { key: Key::Enter, alt: true } => p.toggle_fullscreen(),
                Event::KeyDown { key: Key::F(2), .. } => {
                    snes.bus.cart.sync_battery();
                    saver.update(&snes.bus.cart.sram, true); // don't lose a save that's still waiting
                    snes.reset();
                    println!("[mode7] reset");
                }
                Event::KeyDown { key: Key::F(3), .. } => {
                    aspect = aspect.flipped();
                    println!("[mode7] picture shape: {}", aspect.describe());
                    if frame.width > 0 {
                        display_frame(&snes.bus.ppu, &mut frame, aspect);
                        p.present(&frame);
                    }
                }
                Event::KeyDown { key: Key::F(5), .. } => save_state_file(&mut snes, state_path),
                Event::KeyDown { key: Key::F(9), .. } => load_state_file(&mut snes, state_path),
                _ => {}
            }
        }

        // R = rewind, Tab = fast-forward (while held)
        let focused = p.focused();
        let holding = |k: Key, p: &dyn Platform| (focused && p.key_held(k)) || scripts.keys.as_ref().is_some_and(|s| s.held(k, emulated + rewound + 1));
        let rewinding = holding(Key::Char('R'), p);
        let fast = !rewinding && holding(Key::Tab, p);

        // how many frames to run this time around
        let locked = !o.uncapped && (refresh - frame_secs).abs() < 0.0004;
        let due = if rewinding {
            clock_start = Instant::now(); by_clock = 0;
            0
        } else if o.uncapped { 1 } else if locked {
            clock_start = Instant::now(); by_clock = 0;
            1
        } else {
            let want = (clock_start.elapsed().as_secs_f64() * fps) as u64;
            if want > by_clock + 3 { by_clock = want - 1; slow_frames += 1; } // fell way behind (window dragged?): don't fast-forward
            let n = want - by_clock.min(want);
            by_clock += n;
            n
        };
        let due = if fast { due.max(1) * FAST_FORWARD } else { due };

        for _ in 0..due {
            let mut held = read_input(p, &mut pads);
            if let Some(s) = &scripts.pad {
                for (h, s) in held.iter_mut().zip(s.held(emulated + 1)) { *h = no_opposites(*h | s); }
            }
            snes.bus.joy.buttons[..2].copy_from_slice(&held);

            let t = Instant::now();
            snes.run_frame();
            let took = t.elapsed();
            busy += took;
            busy_total += took;
            worst = worst.max(took);
            emulated += 1;
            if locked { locked_frames += 1; }

            // the sound the SNES made during this frame
            let samples = snes.take_samples();
            made_samples += samples.len() / 2;
            if o.wav.is_some() { wav.extend_from_slice(&samples); }
            if fast { // (no sound while fast-forwarding: it would pile up)
            } else if let (Some(a), Some(q)) = (&mut audio, p.audio_queued()) {
                let r = a.ratio(q);
                let out = a.resample(&samples, r);
                if o.mute { p.audio_write(&vec![0; out.len()]); } else { p.audio_write(out); }
            }

            if o.dump.contains(&emulated) {
                display_frame(&snes.bus.ppu, &mut frame, aspect);
                let path = o.dump_dir.join(format!("frame_{emulated:05}.png"));
                match save_png(&path, &frame) {
                    Ok(()) => println!("[mode7] saved frame {emulated} ({}x{}) to {}", frame.width, frame.height, path.display()),
                    Err(e) => eprintln!("[mode7] couldn't save {}: {e}", path.display()),
                }
            }
            if o.frames.is_some_and(|n| emulated >= n) { break 'main; }
            if emulated % REWIND_EVERY == 0 {
                rewind.push_back(snes.save_state());
                if rewind.len() > REWIND_KEEP { rewind.pop_front(); }
            }
        }

        if rewinding { rewound += 1; }
        if rewinding && let Some(state) = rewind.pop_back() {
            // Go back one step, and run one frame from there to draw its picture.
            if snes.load_state(&state).is_ok() {
                snes.run_frame();
                snes.take_samples();
                display_frame(&snes.bus.ppu, &mut frame, aspect);
                p.present(&frame);
                shown += 1;
            }
        }

        snes.bus.cart.sync_battery();
        saver.update(&snes.bus.cart.sram, false);
        if due > 0 {
            display_frame(&snes.bus.ppu, &mut frame, aspect);
            p.present(&frame);
            shown += 1;
        }

        title_frames += due;
        if title_timer.elapsed() >= Duration::from_secs(1) {
            let secs = title_timer.elapsed().as_secs_f64();
            let now_fps = title_frames as f64 / secs;
            p.set_title(&format!("{title}  ({now_fps:.1} fps)"));
            if o.stats {
                let pct = busy.as_secs_f64() / secs * 100.0;
                println!("[mode7] frame {emulated}: {now_fps:.1} fps, emulating {pct:.0}% of the time, slowest frame {:.1} ms", worst.as_secs_f64() * 1000.0);
            }
            (busy, worst) = (Duration::ZERO, Duration::ZERO);
            // the window may have moved to another screen
            if let Some(hz) = p.refresh_rate() { refresh = 1.0 / hz; os_refresh = true; }
            title_timer = Instant::now();
            title_frames = 0;
        }

        if o.uncapped { continue; }
        if p.wait_vsync() {
            let now = Instant::now();
            let gap = (now - last_vsync).as_secs_f64();
            last_vsync = now;
            if gap < 0.001 { std::thread::sleep(Duration::from_millis(2)); } // minimized: no refresh to wait for
            else if !os_refresh { refresh = refresh * 0.95 + gap.min(0.05) * 0.05; }
        } else {
            // no vsync available: sleep until the next frame is due
            refresh = 0.0;
            os_refresh = false;
            let next = (by_clock + 1) as f64 / fps;
            let wait = next - clock_start.elapsed().as_secs_f64();
            if wait > 0.0 { std::thread::sleep(Duration::from_secs_f64(wait.min(0.05))); }
        }
    }

    snes.bus.cart.sync_battery();
    saver.update(&snes.bus.cart.sram, true); // save anything still waiting before we go
    let secs = start.elapsed().as_secs_f64();
    println!(
        "[mode7] {emulated} frames in {secs:.2}s = {:.2} fps (real SNES: {fps:.4}), {shown} shown, emulating {:.0}% of the time, screen refresh {:.1} Hz, {}",
        emulated as f64 / secs,
        busy_total.as_secs_f64() / secs * 100.0,
        if refresh > 0.0 { 1.0 / refresh } else { 0.0 },
        if o.uncapped { "uncapped" } else if locked_frames * 2 > emulated { "vsync-locked" } else { "clock-paced" },
    );
    println!(
        "[mode7] sound: {made_samples} samples = {:.3}s of SNES time ({emulated} frames = {:.3}s)",
        made_samples as f64 / 32_000.0, emulated as f64 / fps,
    );
    if slow_frames > 0 { println!("[mode7] fell behind real time {slow_frames} times (skipped ahead instead of fast-forwarding)"); }
    match p.audio_rate() {
        Some(rate) => println!("[mode7] speakers: {rate} Hz"),
        None => println!("[mode7] no sound device opened{}", if o.hidden { " (hidden mode)" } else { "" }),
    }
    if let Some(path) = &o.wav {
        match mode7::wav::write_wav(path, &wav, 2, 32_000) {
            Ok(()) => println!("[mode7] saved {:.2}s of sound to {}", wav.len() as f64 / 64_000.0, path.display()),
            Err(e) => eprintln!("[mode7] couldn't save {}: {e}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both shapes, with and without hires (512 wide) and interlace (448 tall): doubling the
    /// pixels mustn't change the shape.
    #[test]
    fn picture_shapes() {
        let mut ppu = Ppu::new(false);
        let mut f = Frame { pixels: Vec::new(), width: 0, height: 0, aspect: 0.0 };
        for (hires, interlace) in [(false, false), (true, false), (false, true), (true, true)] {
            ppu.frame_hires = hires;
            ppu.frame_interlace = interlace;
            display_frame(&ppu, &mut f, Aspect::Tv);
            assert!((f.aspect - 256.0 * 8.0 / 7.0 / 224.0).abs() < 1e-4, "TV {hires} {interlace}: {}", f.aspect);
            assert_eq!((f.width, f.height), (if hires { 512 } else { 256 }, if interlace { 448 } else { 224 }));
            display_frame(&ppu, &mut f, Aspect::Native);
            assert!((f.aspect - 256.0 / 224.0).abs() < 1e-4, "native {hires} {interlace}: {}", f.aspect);
        }
        assert_eq!(Aspect::parse("4:3"), Ok(Aspect::Tv));
        assert_eq!(Aspect::parse("native"), Ok(Aspect::Native));
        assert!(Aspect::parse("16:9").is_err());
    }

    #[test]
    fn frame_rates() {
        assert!((NTSC_FPS - 60.0988).abs() < 0.0001, "{NTSC_FPS}");
        assert!((PAL_FPS - 50.007).abs() < 0.001, "{PAL_FPS}");
    }

    #[test]
    fn pad_script() {
        let s = PadScript::parse("start@600, a@700-710, 2:left@5").unwrap();
        assert_eq!(s.held(599), [0, 0]);
        assert_eq!(s.held(600), [snes_pad::START, 0]);
        assert_eq!(s.held(600 + TAP_FRAMES), [0, 0]);
        assert_eq!(s.held(710), [snes_pad::A, 0]);
        assert_eq!(s.held(5), [0, snes_pad::LEFT]);
        assert!(PadScript::parse("jump@5").is_err());
    }

    #[test]
    fn key_script() {
        let mut k = KeyScript::parse("f9@200, f5@100, tab@300-310").unwrap();
        let mut ev = Vec::new();
        k.due(99, &mut ev);
        assert!(ev.is_empty());
        k.due(150, &mut ev);
        assert_eq!(ev, vec![Event::KeyDown { key: Key::F(5), alt: false }]);
        k.due(150, &mut ev);
        assert_eq!(ev.len(), 1, "each press is sent once");
        assert!(k.held(Key::Tab, 305) && !k.held(Key::Tab, 311));
        assert!(KeyScript::parse("f13@5").is_err());
    }

    #[test]
    fn resampler_makes_the_right_amount() {
        // 1 second of SNES sound at 48 kHz with an exactly-full queue (no steering)
        let mut a = AudioSync::new(48_000);
        let target = a.target as usize;
        let input = vec![0i16; 32_040 * 2];
        let mut out = 0;
        for chunk in input.chunks(534 * 2) {
            let r = a.ratio(target);
            out += a.resample(chunk, r).len() / 2;
        }
        assert!((out as i64 - 48_000).abs() < 10, "{out}");
    }

    #[test]
    fn no_opposite_directions() {
        use snes_pad::*;
        assert_eq!(no_opposites(LEFT | RIGHT | A), A);
        assert_eq!(no_opposites(UP | DOWN | LEFT), LEFT);
    }
}
