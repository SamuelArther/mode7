//! Netplay "own view": in a split-screen game, each player sees only their own part
//! of the screen, blown up to fill the screen and drawn again at twice the resolution
//! (Mode 7 really gets the extra detail; it isn't just stretched. Other backgrounds and
//! sprites have no finer detail to show, so they come out twice as big.)
//!
//! The game itself is NEVER changed. Every player's console runs exactly the same
//! program with exactly the same buttons, so they all stay the same (`state_hash`
//! checks it). The own view only watches: the PPU hands it every piece of every line
//! it draws (`Ppu::tap`, read only), and it draws that piece again at 2x with
//! `Ppu::draw_piece_2x` into its own picture.
//!
//! Which part of the screen is whose, and how to tell that the game is split right now,
//! comes from a small table of games (`GAMES`).

use crate::joypad;
use crate::ppu::Ppu;
use crate::snes::Snes;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Scripted buttons for several controllers
// ---------------------------------------------------------------------------

/// Buttons held on each frame, for each controller: "b@300,2:b@400-420,up@500".
/// "2:" in front means controller 2 (default 1). One frame number is a short tap
/// (6 frames, like a person); "a-b" holds from frame a to frame b.
#[derive(Clone, Debug, Default)]
pub struct PadScript(Vec<(usize, u16, u64, u64)>);

impl PadScript {
    pub fn parse(s: &str) -> Result<PadScript, String> {
        let mut out = Vec::new();
        for item in s.split(',').map(str::trim).filter(|i| !i.is_empty()) {
            let bad = || format!("can't understand \"{item}\" (try b@300 or 2:a@400-420)");
            let (port, rest) = match item.split_once(':') {
                Some((p, r)) => (p.parse::<usize>().map_err(|_| bad())?, r),
                None => (1, item),
            };
            if !(1..=4).contains(&port) {
                return Err(bad());
            }
            let (name, when) = rest.split_once('@').ok_or_else(bad)?;
            let button = match name {
                "b" => joypad::B, "y" => joypad::Y, "select" => joypad::SELECT, "start" => joypad::START,
                "up" => joypad::UP, "down" => joypad::DOWN, "left" => joypad::LEFT, "right" => joypad::RIGHT,
                "a" => joypad::A, "x" => joypad::X, "l" => joypad::L, "r" => joypad::R,
                _ => return Err(bad()),
            };
            let (from, to) = match when.split_once('-') {
                Some((a, b)) => (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?),
                None => {
                    let f: u64 = when.parse().map_err(|_| bad())?;
                    (f, f + 5)
                }
            };
            out.push((port - 1, button, from, to));
        }
        Ok(PadScript(out))
    }

    /// Set every controller's buttons for this frame.
    pub fn apply(&self, frame: u64, joy: &mut joypad::Joypads) {
        let mut held = [0u16; 4];
        for &(port, button, from, to) in &self.0 {
            if (from..=to).contains(&frame) {
                held[port] |= button;
            }
        }
        joy.buttons = held;
    }
}

// ---------------------------------------------------------------------------
// Checking that consoles stay the same
// ---------------------------------------------------------------------------

/// A hash of everything in the console (CPU, memory, PPU, sound, cartridge chips:
/// everything a save state has, except the finished picture). Two consoles with the
/// same hash are in the same state.
pub fn state_hash(snes: &mut Snes) -> u64 {
    snes.snapshot().iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

// ---------------------------------------------------------------------------
// Games
// ---------------------------------------------------------------------------

/// One split-screen game.
pub struct Game {
    pub name: &'static str,
    /// The title in the cartridge header (how the game is recognized).
    pub title: &'static str,
    /// Each player's view: picture rows `top..bottom` (0 = the top visible line),
    /// player 1 first. The whole width is always theirs.
    pub views: &'static [(usize, usize)],
    /// Is the game split right now? Judged from the last picture.
    pub split: fn(&Frame) -> bool,
}

/// The last picture, as a game's split rule sees it.
pub struct Frame<'a> {
    /// The BG mode of each row (`None` = not drawn, or forced blank).
    pub modes: &'a [Option<u8>],
    big: &'a [u32],
}

impl Frame<'_> {
    /// The color (0x00RRGGBB) at (x, row) of the normal 256-wide picture.
    pub fn pixel(&self, x: usize, row: usize) -> u32 {
        self.big[row * 2 * W + x * 2]
    }
}

/// Super Mario Kart, 2 players: player 1 on top (rows 0-106), player 2 below (rows
/// 112-218; the game blanks 107-113 and 219-223). Each half has a strip of background
/// (Mode 0: the hills and the sky) above the track (Mode 7). With 1 player the bottom
/// half is the map, which is Mode 7 all the way down.
fn smk_split(f: &Frame) -> bool {
    let rows = f.modes;
    SMK_VIEWS.iter().all(|&(top, bottom)| {
        let half = &rows[top..bottom];
        // Somewhere in the top quarter of the half it's not Mode 7 (the horizon),
        // and the bottom quarter is all Mode 7 (the track).
        let q = (bottom - top) / 4;
        half[..q].iter().any(|m| matches!(m, Some(m) if *m != 7)) && half[half.len() - q..].iter().all(|m| *m == Some(7))
    })
}
const SMK_VIEWS: &[(usize, usize)] = &[(0, 107), (112, 219)];

/// Top Gear 3000, 2 players (Championship, 2 PLAYERS): player 1 on top (rows 0-107),
/// player 2 below (rows 116-223); the game blanks the rows between (108-114 in the
/// race, 108-115 on the setup and shop screens, where each player has their own menus,
/// so the own view is on there too). The whole picture is Mode 1. VS Mode splits the
/// same rows, but into four quarters (four cars, a black bar down the middle): that
/// isn't two players' halves, so the own view stays off.
fn tg3000_split(f: &Frame) -> bool {
    let m = f.modes;
    let drawn = |rows: std::ops::Range<usize>| m[rows].iter().all(Option::is_some);
    // Down the middle of the top half: a picture, not VS Mode's black bar.
    let middle = (10..100).flat_map(|row| (120..136).map(move |x| (x, row))).filter(|&(x, row)| f.pixel(x, row) != 0).count();
    drawn(0..108) && m[108..115].iter().all(Option::is_none) && drawn(116..224) && middle > 16 * 90 / 4
}

pub const GAMES: &[Game] = &[
    Game { name: "Super Mario Kart", title: "SUPER MARIO KART", views: SMK_VIEWS, split: smk_split },
    Game { name: "Top Gear 3000", title: "TOP GEAR 3000", views: &[(0, 108), (116, 224)], split: tg3000_split },
];

impl Game {
    /// The game in this console, if it's one we know.
    pub fn for_snes(snes: &Snes) -> Option<&'static Game> {
        let title = snes.bus.cart.header.title.trim();
        GAMES.iter().find(|g| g.title == title)
    }
}

// ---------------------------------------------------------------------------
// The own view
// ---------------------------------------------------------------------------

const W: usize = 512;
const ROWS: usize = 240;

/// One player's own view: watches the PPU and keeps a 2x copy of the picture.
pub struct OwnView {
    pub game: &'static Game,
    pub player: usize,
    /// The 2x picture (512 wide, 2 rows for each picture row), 0x00RRGGBB.
    big: Vec<u32>,
    /// The BG mode of each row drawn so far in this picture.
    modes: Vec<Option<u8>>,
    last_row: usize,
    /// Scratch rows for `draw_piece_2x`.
    piece: [Vec<u32>; 2],
}

/// Start watching `snes` for `player` (0-based). Several own views can watch the same
/// console (each is added to the PPU's tap).
pub fn attach(snes: &mut Snes, game: &'static Game, player: usize) -> Arc<Mutex<OwnView>> {
    let view = Arc::new(Mutex::new(OwnView {
        game,
        player,
        big: vec![0; W * ROWS * 2],
        modes: vec![None; ROWS],
        last_row: 0,
        piece: [vec![0; W], vec![0; W]],
    }));
    let v = view.clone();
    let mut before = snes.bus.ppu.tap.take();
    snes.bus.ppu.tap = Some(Box::new(move |ppu: &Ppu, from: usize, to: usize| {
        if let Some(t) = before.as_mut() {
            t(ppu, from, to);
        }
        v.lock().unwrap().watch(ppu, from, to);
    }));
    view
}

impl OwnView {
    fn watch(&mut self, ppu: &Ppu, from: usize, to: usize) {
        let row = ppu.line_row();
        if ppu.frame_interlace || row >= ROWS {
            return; // interlace: not done (no split-screen game uses it)
        }
        if row < self.last_row {
            self.modes.iter_mut().for_each(|m| *m = None); // a new picture
        }
        self.last_row = row;
        if !ppu.force_blank && from == 0 {
            self.modes[row] = Some(ppu.mode);
        }
        ppu.draw_piece_2x(from, to, &mut self.piece);
        for (r, line) in self.piece.iter().enumerate() {
            let at = (row * 2 + r) * W;
            self.big[at + from * 2..at + to * 2].copy_from_slice(&line[from * 2..to * 2]);
        }
    }

    /// Is the game split right now (judging by the last picture)?
    pub fn split(&self) -> bool {
        (self.game.split)(&Frame { modes: &self.modes, big: &self.big })
    }

    /// This player's own view of the last picture (width, height, RGB bytes), or None
    /// when the game isn't split (then show the normal picture).
    pub fn picture(&self) -> Option<(usize, usize, Vec<u8>)> {
        if !self.split() {
            return None;
        }
        let &(top, bottom) = self.game.views.get(self.player)?;
        let mut out = Vec::with_capacity(W * (bottom - top) * 2 * 3);
        for &p in &self.big[top * 2 * W..bottom * 2 * W] {
            out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
        Some((W, (bottom - top) * 2, out))
    }

    /// The BG mode of each row of the last picture (for finding a game's split).
    pub fn modes(&self) -> &[Option<u8>] {
        &self.modes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_script_ports() {
        let s = PadScript::parse("b@10,2:a@12-14,up@20").unwrap();
        let mut j = joypad::Joypads::new();
        s.apply(10, &mut j);
        assert_eq!(j.buttons, [joypad::B, 0, 0, 0]);
        s.apply(13, &mut j);
        assert_eq!(j.buttons, [joypad::B, joypad::A, 0, 0]);
        s.apply(15, &mut j); // a tap is 6 frames: 10-15
        assert_eq!(j.buttons, [joypad::B, 0, 0, 0]);
        s.apply(16, &mut j);
        assert_eq!(j.buttons, [0, 0, 0, 0]);
        assert!(PadScript::parse("5:b@1").is_err());
        assert!(PadScript::parse("q@1").is_err());
    }

    #[test]
    fn smk_split_rule() {
        let big = vec![0; W * ROWS * 2];
        let split = |rows: &[Option<u8>]| smk_split(&Frame { modes: rows, big: &big });
        let mut rows = vec![Some(7u8); 224];
        assert!(!split(&rows), "all Mode 7 (1 player: the map below)");
        for r in 0..20 {
            rows[r] = Some(1);
        }
        assert!(!split(&rows), "a horizon on top only");
        for r in 112..132 {
            rows[r] = Some(1);
        }
        assert!(split(&rows), "a horizon above each half");
    }

    #[test]
    fn tg3000_split_rule() {
        let mut big = vec![0x404040u32; W * ROWS * 2];
        let mut rows = vec![Some(1u8); 224];
        let split = |rows: &[Option<u8>], big: &[u32]| tg3000_split(&Frame { modes: rows, big });
        assert!(!split(&rows, &big), "one picture (the title, the track page)");
        for r in 108..115 {
            rows[r] = None;
        }
        assert!(split(&rows, &big), "two halves (the race)");
        rows[115] = None;
        assert!(split(&rows, &big), "two halves (the setup and the shop)");
        for row in 0..ROWS * 2 {
            big[row * W + 240..row * W + 272].fill(0);
        }
        assert!(!split(&rows, &big), "four quarters (VS Mode)");
        let none = vec![None; 224];
        assert!(!split(&none, &big), "nothing drawn");
    }
}
