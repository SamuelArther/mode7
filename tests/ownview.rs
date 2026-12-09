//! Netplay own view (skipped if the game isn't in MODE7_GAMES or ~/Games/SNES).
//!
//! Two players race in Super Mario Kart's split screen, each on "their own PC". Two
//! consoles run the same buttons on both controllers, one after the other: the first
//! shows the normal picture, the second also draws both players' own views. Checks:
//! - both consoles are in exactly the same state (everything a save state has) on
//!   EVERY frame: the own view can't make netplay go out of step;
//! - each own view is twice the size, and shrunk back down it looks like that
//!   player's half of the normal picture (and not like the other player's);
//! - the own views are off in the menus, come on when the race starts, and stay on.
//!
//! MODE7_OWNVIEW_OUT=<folder> saves the pictures.
//!
//!     cargo test --release --test ownview -- --nocapture

use mode7::cart::Cart;
use mode7::ownview::{self, Game, PadScript};
use mode7::snes::Snes;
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

/// What one console saw.
struct Run {
    hashes: Vec<u64>,
    /// The normal picture at each shot.
    screens: Vec<Picture>,
    /// Each player's own view at each shot (with views).
    views: Vec<Vec<Picture>>,
    /// For each player: on which frames the own view was on.
    on: Vec<Vec<bool>>,
}

fn run(rom: &PathBuf, script: &PadScript, frames: u64, shots: &[u64], views: bool) -> Run {
    let mut snes = Snes::new(Cart::load(rom).unwrap());
    let game = Game::for_snes(&snes).expect("own-view table entry");
    let own: Vec<_> = if views { (0..game.views.len()).map(|p| ownview::attach(&mut snes, game, p)).collect() } else { Vec::new() };
    let mut r = Run { hashes: Vec::new(), screens: Vec::new(), views: Vec::new(), on: vec![Vec::new(); own.len()] };
    for f in 0..frames {
        script.apply(f, &mut snes.bus.joy);
        snes.run_frame();
        snes.take_samples();
        r.hashes.push(ownview::state_hash(&mut snes));
        let pics: Vec<Option<Picture>> = own.iter().map(|o| o.lock().unwrap().picture()).collect();
        for (p, pic) in pics.iter().enumerate() {
            r.on[p].push(pic.is_some());
        }
        if shots.contains(&f) {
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

/// The menu starts on 2P GAME: both players keep pressing B (Mario Kart GP, 50cc, their
/// drivers, the first cup). The split screen starts at about frame 1055 (the camera flies
/// in to the karts), the race at about 1400. Then both drive, player 1 steering left and
/// player 2 right.
#[test]
fn super_mario_kart_2p_own_views_stay_in_step() {
    let Some(rom) = game_path("Super Mario Kart (USA).sfc") else {
        eprintln!("skipping: no Super Mario Kart (USA).sfc");
        return;
    };
    let script = format!(
        "b@300,{},{},b@1500-2400,2:b@1500-2400,left@1700-1740,2:right@1800-1840",
        taps("b", 420, 1400, 50),
        taps("2:b", 445, 1400, 50)
    );
    let script = PadScript::parse(&script).unwrap();
    let (frames, shots) = (2400u64, [1900u64, 2399]);
    // One console at a time (quiet mode).
    let plain = run(&rom, &script, frames, &shots, false);
    let viewed = run(&rom, &script, frames, &shots, true);

    // 1. Exactly the same state on every frame.
    if let Some(f) = (0..frames as usize).find(|&f| plain.hashes[f] != viewed.hashes[f]) {
        panic!("the console with own views went out of step at frame {f}");
    }

    // 2. The own views.
    let out = std::env::var_os("MODE7_OWNVIEW_OUT");
    let views = Game::for_snes(&Snes::new(Cart::load(&rom).unwrap())).unwrap().views;
    let mut problems = Vec::new();
    for (k, &f) in shots.iter().enumerate() {
        let screen = &plain.screens[k];
        assert_eq!(screen, &viewed.screens[k], "frame {f}: the pictures differ");
        save(&out, &format!("smk_{f}.png"), screen);
        for (p, &(top, bottom)) in views.iter().enumerate() {
            let own = &viewed.views[k][p];
            save(&out, &format!("smk_{f}_p{}.png", p + 1), own);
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
    for (p, on) in viewed.on.iter().enumerate() {
        let first = on.iter().position(|&o| o).expect("own view never came on");
        eprintln!("player {}: own view on from frame {first}", p + 1);
        if !(1000..1150).contains(&first) {
            problems.push(format!("player {}: own view came on at frame {first}", p + 1));
        }
        if let Some(off) = on[first..].iter().position(|&o| !o) {
            problems.push(format!("player {}: own view went off at frame {}", p + 1, first + off));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
