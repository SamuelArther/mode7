//! Smoke tests with real games: each one is played (no window, no sound) with a script of
//! button presses that gets it into actual gameplay, and then we check that:
//!   * the CPU didn't crash and the picture keeps changing,
//!   * the picture has real detail in it (lots of colors),
//!   * the sound isn't silent and isn't full of clipping or clicks,
//!   * plus a check or two special to the game (like Mode 7 really being used).
//!
//! The games are Samuel's own cartridges, dumped to files. They're never copied into this
//! repository: the tests look in MODE7_GAMES, or else ~/Games/SNES, and skip any game
//! that isn't there. Games with a DSP chip also need its firmware in ~/.mode7/firmware.
//!
//! The button scripts use the same words as MODE7_PAD, so you can watch one yourself:
//!     MODE7_PAD="start@300,..." mode7 play "Super Mario World (USA).sfc"
//!
//!     cargo test --release --test games -- --nocapture

use mode7::cart::{Cart, Chip};
use mode7::joypad;
use mode7::snes::Snes;
use std::collections::HashSet;
use std::path::PathBuf;

fn games_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MODE7_GAMES") { return d.into(); }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
    PathBuf::from(home).join("Games").join("SNES")
}

/// "start@300, b@400-410, right@500-900" -> which buttons are held on each frame.
struct Script(Vec<(u16, u64, u64)>);

impl Script {
    fn parse(s: &str) -> Script {
        Script(s.split(',').map(|part| {
            let (name, when) = part.trim().split_once('@').expect("button@frame");
            let button = match name {
                "b" => joypad::B, "y" => joypad::Y, "select" => joypad::SELECT, "start" => joypad::START,
                "up" => joypad::UP, "down" => joypad::DOWN, "left" => joypad::LEFT, "right" => joypad::RIGHT,
                "a" => joypad::A, "x" => joypad::X, "l" => joypad::L, "r" => joypad::R,
                _ => panic!("unknown button {name}"),
            };
            // a single frame number means a short tap (6 frames), like a person would
            let (from, to) = match when.split_once('-') {
                Some((a, b)) => (a.parse().unwrap(), b.parse().unwrap()),
                None => { let f: u64 = when.parse().unwrap(); (f, f + 5) }
            };
            (button, from, to)
        }).collect())
    }
    fn held(&self, frame: u64) -> u16 {
        self.0.iter().filter(|&&(_, a, b)| (a..=b).contains(&frame)).fold(0, |acc, &(btn, _, _)| acc | btn)
    }
}

/// What happened while a game played.
struct Run {
    snes: Snes,
    /// how many different pictures there were in the gameplay part
    different_frames: usize,
    /// background modes the PPU was in during the gameplay part
    modes: HashSet<u8>,
    /// the most colors in one picture during the gameplay part
    most_colors: usize,
    samples: Vec<i16>,
}

fn colors(snes: &Snes) -> usize {
    let mut seen: Vec<u32> = snes.bus.ppu.frame_rgb().chunks(3)
        .map(|c| u32::from_be_bytes([0, c[0], c[1], c[2]])).collect();
    seen.sort_unstable();
    seen.dedup();
    seen.len()
}

/// Play `file` for `frames` frames with `script`. "Gameplay" is from `play_from` on.
fn play(file: &str, script: &str, play_from: u64, frames: u64) -> Option<Run> {
    let path = games_dir().join(file);
    if !path.exists() {
        println!("no {file} in {}, skipping", games_dir().display());
        return None;
    }
    let cart = match Cart::load(&path) {
        Ok(c) => c,
        Err(e) => { println!("{file}: {e} - skipping"); return None; }
    };
    let script = Script::parse(script);
    let mut snes = Snes::new(cart);
    let mut hashes = HashSet::new();
    let mut modes = HashSet::new();
    let mut most_colors = 0;
    let mut samples = Vec::new();
    for frame in 1..=frames {
        snes.bus.joy.buttons[0] = script.held(frame);
        snes.run_frame();
        let s = snes.take_samples();
        if frame >= play_from {
            samples.extend_from_slice(&s);
            modes.insert(snes.bus.ppu.mode);
            let rgb = snes.bus.ppu.frame_rgb();
            hashes.insert(rgb.iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3)));
            if frame % 30 == 0 { most_colors = most_colors.max(colors(&snes)); }
        }
    }
    Some(Run { snes, different_frames: hashes.len(), modes, most_colors, samples })
}

/// The checks every game gets.
fn check_common(name: &str, r: &Run, min_frames: usize, min_colors: usize) {
    assert!(!r.snes.cpu.stopped, "{name}: the CPU stopped");
    assert!(r.different_frames >= min_frames, "{name}: only {} different pictures", r.different_frames);
    assert!(r.most_colors >= min_colors, "{name}: at most {} colors on screen", r.most_colors);

    // Sound: loud enough to be music, hardly ever pinned at the very top (clipping), and
    // no clicks (a jump of more than 3/4 of the whole range from one sample to the next,
    // on the same side).
    let peak = r.samples.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0);
    let clipped = r.samples.iter().filter(|&&s| s == i16::MAX || s == i16::MIN).count();
    let clicks = r.samples.chunks(2).collect::<Vec<_>>().windows(2)
        .filter(|w| (0..2).any(|c| (w[0][c] as i32 - w[1][c] as i32).abs() > 49_000))
        .count();
    let secs = r.samples.len() as f64 / 64_000.0;
    println!("{name}: {} different pictures, up to {} colors, modes {:?}, sound peak {peak}, {clipped} clipped, {clicks} clicks in {secs:.0} s",
        r.different_frames, r.most_colors, r.modes);
    assert!(peak > 1500, "{name}: the sound is (almost) silent: peak {peak}");
    assert!((clipped as f64) < r.samples.len() as f64 * 0.001, "{name}: {clipped} clipped samples");
    assert!(clicks < 5, "{name}: {clicks} clicks in the sound");
}

/// The DSP chip's data RAM (to see that the game really uses it).
fn dsp_ram(snes: &Snes) -> Vec<u16> {
    match &snes.bus.cart.chip {
        Chip::Dsp(dsp, _) => dsp.ram.to_vec(),
        _ => panic!("no DSP chip"),
    }
}

/// Repeated taps: "b@420,b@470,..." from `from` to `to`, every `every` frames.
fn taps(button: &str, from: u64, to: u64, every: u64) -> String {
    (from..=to).step_by(every as usize).map(|f| format!("{button}@{f}")).collect::<Vec<_>>().join(",")
}

/// Title screen, file A, the intro message, out of Yoshi's House (jumping so the message
/// block doesn't open again), left on the map to Yoshi's Island 1, then run right and jump.
#[test]
fn super_mario_world() {
    let script = "start@300,start@400,start@500,start@600,start@700,b@900,b@1000,b@1100,b@1200,b@1300,\
                  b@1700,b@1800,b@1900,b@2000,b@2100,b@2200,b@2300,right@1700-2400,left@2700,b@2850,\
                  right@3100-4000,y@3100-4000,b@3200-3220,b@3400-3420,b@3600-3620,b@3800-3820";
    let Some(r) = play("Super Mario World (USA).sfc", script, 3100, 4000) else { return };
    check_common("Super Mario World", &r, 300, 40);
    assert!(r.modes.contains(&1), "the level is drawn in mode 1");
}

/// All-Stars: title, the game picker, file A of Super Mario Bros., then into World 1-1.
#[test]
fn super_mario_all_stars() {
    let script = "start@400,start@500,start@600,start@700,start@800,start@1250,right@1450-2400,y@1450-2400,b@1500-1520,b@1700-1720,b@1900-1920";
    let Some(r) = play("Super Mario All-Stars + Super Mario World (USA).sfc", script, 1500, 2400) else { return };
    check_common("Super Mario All-Stars", &r, 300, 30);
}

/// Super Mario Kart: its menu starts on "2P GAME", so go up to 1P, pick Mario Kart GP and
/// keep pressing B through the menus, then drive (B = gas) with the race in Mode 7 and the
/// DSP-1 working out where the karts are.
#[test]
fn super_mario_kart_race() {
    let script = format!("b@300,up@360,{},up@1500-3000,b@1500-3000", taps("b", 420, 1400, 50));
    let path = "Super Mario Kart (USA).sfc";
    let Some(start) = play(path, "b@1", 1, 1) else { return };
    let ram_before = dsp_ram(&start.snes);
    let Some(r) = play(path, &script, 1800, 3000) else { return };
    check_common("Super Mario Kart", &r, 600, 60);
    assert!(r.modes.contains(&7), "the race track is Mode 7: {:?}", r.modes);
    assert_ne!(dsp_ram(&r.snes), ram_before, "the DSP-1 was never used");
}

/// Top Gear 3000: Championship, 1 Player Full, Race, past the track page and the shop
/// (down to EXIT), then the race. The DSP-4 draws the road.
#[test]
fn top_gear_3000_race() {
    let script = "a@300,start@2600,b@3200,down@3400,b@3500,down@3700,down@3760,down@3820,b@3900,b@4200,\
                  down@4500,down@4560,down@4620,down@4680,down@4740,down@4800,b@4900,b@5200,b@5500,b@5800,b@6100-7200";
    let path = "Top Gear 3000 (USA).sfc";
    let Some(start) = play(path, "a@1", 1, 1) else { return };
    let ram_before = dsp_ram(&start.snes);
    let Some(r) = play(path, script, 5700, 7200) else { return };
    check_common("Top Gear 3000", &r, 600, 40);
    assert_ne!(dsp_ram(&r.snes), ram_before, "the DSP-4 was never used");
}

/// Dungeon Master: past the title and the castle door into the 3D dungeon (the DSP-2
/// helps draw it).
#[test]
fn dungeon_master_dungeon() {
    let script = taps("start", 300, 2000, 200);
    let path = "Dungeon Master (USA).sfc";
    let Some(start) = play(path, "a@1", 1, 1) else { return };
    let ram_before = dsp_ram(&start.snes);
    let Some(r) = play(path, &script, 1100, 2400) else { return };
    check_common("Dungeon Master", &r, 10, 12); // (the stone walls are mostly grays)
    assert_ne!(dsp_ram(&r.snes), ram_before, "the DSP-2 was never used");
}

/// Pilotwings needs the DSP-1's firmware. Without it, mode7 must say clearly what's
/// missing and where to put it; with only the later DSP-1B firmware, it runs and warns.
/// (Runs the mode7 program itself with its own firmware folder, so other tests aren't
/// affected.)
#[test]
fn pilotwings_firmware_messages() {
    let rom = games_dir().join("Pilotwings (USA).sfc");
    if !rom.exists() { println!("no Pilotwings, skipping"); return; }
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("firmware-test");
    let (empty, only_1b) = (tmp.join("empty"), tmp.join("only-dsp1b"));
    for d in [&empty, &only_1b] { std::fs::create_dir_all(d).unwrap(); }
    let real = mode7::cart::firmware_dir().join("dsp1b.rom");
    let run = |dir: &PathBuf| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_mode7"))
            .arg(&rom).env("MODE7_FIRMWARE_DIR", dir).env("MODE7_HIDDEN", "1")
            .output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr))
    };
    let (ok, text) = run(&empty);
    println!("no firmware: {}", text.trim());
    assert!(!ok, "it should refuse to start");
    assert!(text.contains("dsp1.rom") && text.contains("firmware"), "{text}");

    if !real.exists() { println!("no dsp1b.rom to try the stand-in with"); return; }
    std::fs::copy(&real, only_1b.join("dsp1b.rom")).unwrap();
    let (ok, text) = run(&only_1b);
    println!("only dsp1b: {}", text.lines().filter(|l| l.contains("warning")).collect::<Vec<_>>().join(" "));
    assert!(ok, "{text}");
    assert!(text.contains("dsp1b.rom is standing in"), "{text}");
    std::fs::remove_dir_all(&tmp).ok();
}
