//! undisbeliever's snes-test-roms (https://github.com/undisbeliever/snes-test-roms).
//!
//! These come as source code, so they have to be built first with the bass assembler:
//!     git clone --recursive https://github.com/undisbeliever/snes-test-roms tests/roms/undisbeliever
//!     bash tests/scripts/build-undisbeliever.sh
//! The built ROMs land in tests/roms/undisbeliever/bin/. If they aren't there, these tests
//! are skipped.
//!
//! Most of these ROMs are experiments made for checking a real SNES by eye, so they don't
//! say "pass" or "fail". What we can check:
//!   * every one starts up and draws something without the CPU crashing (`all_of_them_start`)
//!   * a few have an answer we know from the hardware (the other tests below)

use mode7::cart::Cart;
use mode7::snes::Snes;
use std::path::{Path, PathBuf};

fn bin_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/roms/undisbeliever/bin")
}

fn find_roms(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            find_roms(&p, out);
        } else if p.extension().is_some_and(|e| e == "sfc") {
            out.push(p);
        }
    }
}

fn boot(name: &str) -> Option<Snes> {
    let path = bin_dir().join(name);
    if !path.exists() {
        eprintln!("{name} isn't built, skipping (see the top of tests/undisbeliever.rs)");
        return None;
    }
    Some(Snes::new(Cart::load(&path).unwrap()))
}

/// How many different colors are on the screen.
fn colors(snes: &Snes) -> usize {
    let rgb = snes.bus.ppu.frame_rgb();
    let mut seen: Vec<[u8; 3]> = rgb.chunks(3).map(|c| [c[0], c[1], c[2]]).collect();
    seen.sort();
    seen.dedup();
    seen.len()
}

/// ROMs that leave the screen one plain color on purpose.
const PLAIN_ON_PURPOSE: &[&str] = &[
    "inidisp_brightness_0.sfc", // shows a picture with the brightness turned all the way down
    "ipl-speed-test.sfc",       // only times the sound chip's start-up code
    "vram-mid-scanline-test.sfc", // all white means it worked (see below)
    "setini-early-read-mode7ex.sfc", // all light green means it worked (see below)
    // Keeps switching the screen off (and on, for a moment too short to draw anything).
    // A real SNES sometimes shows glitches here; that's what it's for.
    "inidisp-hammer-8f0f.sfc",
];

#[test]
fn all_of_them_start() {
    let mut roms = Vec::new();
    find_roms(&bin_dir(), &mut roms);
    if roms.is_empty() {
        eprintln!("undisbeliever's test ROMs aren't built, skipping (see the top of this file)");
        return;
    }
    let mut problems = Vec::new();
    for rom in &roms {
        let name = rom.strip_prefix(bin_dir()).unwrap().to_string_lossy().replace('\\', "/");
        let mut snes = Snes::new(Cart::load(rom).unwrap());
        // (some pictures move around and are sometimes off the screen, so look a few times)
        let mut n = 0;
        for frame in 1..=240 {
            snes.run_frame();
            if frame % 30 == 0 { n = n.max(colors(&snes)); }
        }
        let plain_ok = PLAIN_ON_PURPOSE.iter().any(|p| name.ends_with(p));
        let status = if snes.cpu.stopped {
            "CPU STOPPED"
        } else if n < 2 && !plain_ok {
            "NOTHING DRAWN"
        } else {
            "ok"
        };
        println!("{status:14} {name} ({n} colors)");
        if status != "ok" { problems.push(format!("{name}: {status}")); }
    }
    println!("{} of {} start up and draw", roms.len() - problems.len(), roms.len());
    assert!(problems.is_empty(), "{problems:#?}");
}

/// VRAM can't be written while the screen is being drawn: those writes are thrown away.
/// The test turns the screen white if they were ignored and draws red tiles if they got in.
#[test]
fn vram_writes_while_drawing_are_ignored() {
    let Some(mut snes) = boot("hardware-tests/vram-mid-scanline-test.sfc") else { return };
    for _ in 0..120 { snes.run_frame(); }
    let rgb = snes.bus.ppu.frame_rgb();
    let red = rgb.chunks(3).filter(|c| c[0] > 0x80 && c[1] < 0x40 && c[2] < 0x40).count();
    let white = rgb.chunks(3).filter(|c| c.iter().all(|&v| v > 0xc0)).count();
    assert_eq!(red, 0, "VRAM writes during drawing got through");
    assert!(white > rgb.len() / 3 / 2, "the screen should be white");
}

/// Writing $2133 (SETINI) while drawing: the PPU must use the new value, read at the right
/// moment. Only a light green screen (no red or blue dots) means it did.
#[test]
fn setini_is_read_at_the_right_time() {
    let Some(mut snes) = boot("hardware-glitch-tests/setini-early-read-mode7ex.sfc") else { return };
    for _ in 0..60 { snes.run_frame(); }
    assert_eq!(colors(&snes), 1, "dots on the screen");
    let rgb = snes.bus.ppu.frame_rgb();
    assert!(rgb[1] > rgb[0] && rgb[1] > rgb[2], "should be green: {:?}", &rgb[..3]);
}
