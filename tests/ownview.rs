//! Netplay own view (each game is skipped if it isn't in MODE7_GAMES or ~/Games/SNES).
//!
//! Two players race in Super Mario Kart's and Top Gear 3000's split screens, each on
//! "their own PC". Two consoles run the same buttons on both controllers, one after the
//! other: the first shows the normal picture, the second also draws both players' own
//! views. Checks:
//! - both consoles are in exactly the same state (everything a save state has) on
//!   EVERY frame: the own view can't make netplay go out of step;
//! - each own view is twice the size, and shrunk back down it looks like that
//!   player's half of the normal picture (and not like the other player's);
//! - the own views are off when the game isn't split, and on when it is.
//!
//! Top Gear 3000 takes a while to get to its split screen, so the own-view console
//! starts as a copy of the plain one (its save state) a little before the split first
//! comes on, and the two are compared on every frame from there.
//!
//! MODE7_OWNVIEW_OUT=<folder> saves the pictures.
//!
//!     cargo test --release --test ownview -- --nocapture

use mode7::cart::Cart;
use mode7::ownview::{self, Game, PadScript};
use mode7::snes::Snes;
use std::ops::Range;
use std::path::PathBuf;

type Picture = (usize, usize, Vec<u8>);

fn game_path(file: &str) -> Option<PathBuf> {
    let dir = match std::env::var_os("MODE7_GAMES") {
        Some(d) => PathBuf::from(d),
        None => {
            let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
            PathBuf::from(home).join("Games").join("SNES")
        }
    };
    let p = dir.join(file);
    p.exists().then_some(p)
}

/// What one console saw from frame `from` on.
struct Run {
    from: u64,
    hashes: Vec<u64>,
    /// The normal picture at each shot.
    screens: Vec<Picture>,
    /// Each player's own view at each shot (with views).
    views: Vec<Vec<Picture>>,
    /// For each player: on which frames (from `from`) the own view was on.
    on: Vec<Vec<bool>>,
    /// The console's save state just before frame `save_at`.
    saved: Option<Vec<u8>>,
}

/// Run up to (not including) `frames`, from switch-on or from a save state made just
/// before frame `from`.
fn run(rom: &PathBuf, t: &Test, script: &PadScript, from: (u64, Option<&[u8]>), views: bool, save_at: Option<u64>) -> Run {
    let mut snes = Snes::new(Cart::load(rom).unwrap());
    let game = Game::for_snes(&snes).expect("own-view table entry");
    let own: Vec<_> = if views { (0..game.views.len()).map(|p| ownview::attach(&mut snes, game, p)).collect() } else { Vec::new() };
    // (Loading a state keeps whoever watches the PPU: the own views.)
    if let Some(state) = from.1 {
        snes.load_state(state).unwrap();
    }
    let mut r = Run { from: from.0, hashes: Vec::new(), screens: Vec::new(), views: Vec::new(), on: vec![Vec::new(); own.len()], saved: None };
    for f in from.0..t.frames {
        if save_at == Some(f) {
            r.saved = Some(snes.save_state());
        }
        script.apply(f, &mut snes.bus.joy);
        snes.run_frame();
        snes.take_samples();
        r.hashes.push(ownview::state_hash(&mut snes));
        let pics: Vec<Option<Picture>> = own.iter().map(|o| o.lock().unwrap().picture()).collect();
        for (p, pic) in pics.iter().enumerate() {
            r.on[p].push(pic.is_some());
        }
        if t.shots.contains(&f) {
            let (w, h) = snes.bus.ppu.frame_size();
            r.screens.push((w, h, snes.bus.ppu.frame_rgb()));
            if views {
                r.views.push(pics.into_iter().map(|p| p.expect("own view on at a shot")).collect());
            }
        }
    }
    r
}
/// Mean difference (0-255) between an own view shrunk by 2 and rows `top..` of the picture.
fn half_difference(own: &Picture, screen: &Picture, top: usize) -> f64 {
    let (w, h, px) = own;
    let (sw, _, spx) = screen;
    let (mut total, mut n) = (0u64, 0u64);
    for y in 0..h / 2 {
        for x in 0..w / 2 {
            for c in 0..3 {
                let sum: u32 = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().map(|(dx, dy)| px[((2 * y + dy) * w + 2 * x + dx) * 3 + c] as u32).sum();
                let b = spx[((top + y) * sw + x) * 3 + c] as i64;
                total += ((sum / 4) as i64 - b).unsigned_abs();
                n += 1;
            }
        }
    }
    total as f64 / n as f64
}

fn save(dir: &Option<std::ffi::OsString>, name: &str, p: &Picture) {
    if let Some(d) = dir {
        let d = PathBuf::from(d);
        std::fs::create_dir_all(&d).unwrap();
        mode7::png::write_image(&d.join(name), p.0, p.1, &p.2).unwrap();
    }
}

/// Repeated taps: "b@420,b@470,..." (with a "2:" in front for controller 2).
fn taps(button: &str, from: u64, to: u64, every: u64) -> String {
    (from..=to).step_by(every as usize).map(|f| format!("{button}@{f}")).collect::<Vec<_>>().join(",")
}

/// One game's test.
struct Test {
    file: &'static str,
    /// Short name for saved pictures.
    tag: &'static str,
    script: String,
    frames: u64,
    shots: &'static [u64],
    /// The own-view console starts as a copy of the plain one at this frame (0 = both
    /// run from switch-on).
    views_from: u64,
    /// When the own view is on (roughly: each start and end may be up to 30 frames off;
    /// an end of `frames` means "to the end").
    on: &'static [Range<u64>],
}

/// The menu starts on 2P GAME: both players keep pressing B (Mario Kart GP, 50cc, their
/// drivers, the first cup). The split screen starts at about frame 1055 (the camera flies
/// in to the karts), the race at about 1400. Then both drive, player 1 steering left and
/// player 2 right.
#[test]
fn super_mario_kart_2p_own_views_stay_in_step() {
    two_players(&Test {
        file: "Super Mario Kart (USA).sfc",
        tag: "smk",
        script: format!(
            "b@300,{},{},b@1500-2400,2:b@1500-2400,left@1700-1740,2:right@1800-1840",
            taps("b", 420, 1400, 50),
            taps("2:b", 445, 1400, 50)
        ),
        frames: 2400,
        shots: &[1900, 2399],
        views_from: 0,
        on: &[1055..2400],
    });
}

/// B skips the intro; Championship, 2 PLAYERS (frame 1500): each player has their own
/// half with their own menu (own view on from 1595), and picks RACE; the track page (one
/// picture: off); each player's shop, down to EXIT (on 2252-2930); the race (on from its
/// intro at 3189, GO at about 3650). Then both drive, player 1 steering left and player 2
/// right.
#[test]
fn top_gear_3000_2p_own_views_stay_in_step() {
    let each = "down@1700,down@1760,down@1820,b@1900,b@2200,down@2500,down@2560,down@2620,down@2680,down@2740,down@2800,b@2900,b@3200";
    let p2 = each.split(',').map(|e| format!("2:{e}")).collect::<Vec<_>>().join(",");
    two_players(&Test {
        file: "Top Gear 3000 (USA).sfc",
        tag: "tg3000",
        script: format!(
            "b@800,b@1100,down@1300,down@1360,down@1420,b@1500,{each},{p2},b@3650-4200,2:b@3650-4200,left@3900-3940,2:right@4000-4040"
        ),
        frames: 4200,
        shots: &[3950, 4199],
        views_from: 1450,
        on: &[1595..1911, 2252..2930, 3189..4200],
    });
}

fn two_players(t: &Test) {
    let Some(rom) = game_path(t.file) else {
        eprintln!("skipping: no {}", t.file);
        return;
    };
    let script = PadScript::parse(&t.script).unwrap();
    let time = std::time::Instant::now();
    // One console at a time (quiet mode).
    let plain = run(&rom, t, &script, (0, None), false, (t.views_from > 0).then_some(t.views_from));
    let viewed = run(&rom, t, &script, (t.views_from, plain.saved.as_deref()), true, None);
    eprintln!("{}: both consoles in {:.0?}", t.tag, time.elapsed());

    // 1. Exactly the same state on every frame.
    let skip = (viewed.from - plain.from) as usize;
    if let Some(i) = (0..viewed.hashes.len()).find(|&i| plain.hashes[skip + i] != viewed.hashes[i]) {
        panic!("the console with own views went out of step at frame {}", viewed.from + i as u64);
    }

    // 2. The own views.
    let out = std::env::var_os("MODE7_OWNVIEW_OUT");
    let views = Game::for_snes(&Snes::new(Cart::load(&rom).unwrap())).unwrap().views;
    let mut problems = Vec::new();
    for (k, &f) in t.shots.iter().enumerate() {
        let screen = &plain.screens[k];
        assert_eq!(screen, &viewed.screens[k], "frame {f}: the pictures differ");
        save(&out, &format!("{}_{f}.png", t.tag), screen);
        for (p, &(top, bottom)) in views.iter().enumerate() {
            let own = &viewed.views[k][p];
            save(&out, &format!("{}_{f}_p{}.png", t.tag, p + 1), own);
            if (own.0, own.1) != (screen.0 * 2, (bottom - top) * 2) {
                problems.push(format!("frame {f} player {}: own view is {}x{}", p + 1, own.0, own.1));
                continue;
            }
            let diffs: Vec<f64> = views.iter().map(|&(t, _)| half_difference(own, screen, t)).collect();
            eprintln!("frame {f} player {}: difference to each half {diffs:.1?}", p + 1);
            if diffs[p] >= 10.0 {
                problems.push(format!("frame {f} player {}: own view doesn't match its half ({:.1})", p + 1, diffs[p]));
            }
            for (q, d) in diffs.iter().enumerate() {
                if q != p && *d * 0.75 <= diffs[p] {
                    problems.push(format!("frame {f} player {}: own view looks like player {}'s", p + 1, q + 1));
                }
            }
        }
    }
    // 3. On exactly when the game is split.
    for (p, on) in viewed.on.iter().enumerate() {
        let mut spans: Vec<Range<u64>> = Vec::new();
        for (i, &o) in on.iter().enumerate() {
            let f = viewed.from + i as u64;
            match spans.last_mut() {
                Some(s) if o && s.end == f => s.end = f + 1,
                _ if o => spans.push(f..f + 1),
                _ => {}
            }
        }
        eprintln!("player {}: own view on at frames {spans:?}", p + 1);
        let near = |a: u64, b: u64| a.abs_diff(b) <= 30;
        let fits = spans.len() == t.on.len() && spans.iter().zip(t.on).all(|(s, e)| near(s.start, e.start) && near(s.end, e.end));
        if !fits {
            problems.push(format!("player {}: own view on at frames {spans:?}, expected about {:?}", p + 1, t.on));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
