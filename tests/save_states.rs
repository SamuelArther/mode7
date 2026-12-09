//! Save state tests: a state has to bring back EVERYTHING, so that the game plays on
//! exactly the same way, pixel for pixel and sample for sample.
//!
//! How: run a game, make a save state, and keep running while writing down every picture
//! and every sound sample. Then start a second console, mess it up by running it a bit
//! (so anything a state forgets would be wrong), load the state into it, run it the same
//! way, and check that every picture and every sample is exactly the same.
//!
//! The games: our own sound test cartridge (always here), PeterLemon's test ROMs (if
//! they're in tests/roms/peterlemon), and Super Mario World if you have it (set
//! MODE7_GAMES to the folder; it defaults to ~/Games/SNES). Game ROMs are never copied
//! into this repository.

use mode7::cart::Cart;
use mode7::joypad;
use mode7::snes::Snes;
use std::path::{Path, PathBuf};

/// A fingerprint of a picture (FNV-1a over every pixel).
fn picture_hash(snes: &Snes) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &p in &snes.bus.ppu.framebuffer {
        h = (h ^ p as u64).wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// Run `frames` frames, pressing what `pad(frame)` says, and write down every picture and sample.
fn record(snes: &mut Snes, frames: u64, pad: &dyn Fn(u64) -> u16) -> (Vec<u64>, Vec<i16>) {
    let mut pictures = Vec::new();
    let mut sound = Vec::new();
    for f in 0..frames {
        snes.bus.joy.buttons[0] = pad(f);
        snes.run_frame();
        pictures.push(picture_hash(snes));
        sound.extend(snes.take_samples());
    }
    (pictures, sound)
}

/// The whole test for one game: warm up, save, record; then a second console loads and
/// must play back exactly the same. `extra_steps` stops partway through a frame first
/// (a state can be made at any moment, not just between frames).
/// `must_move`: the game should animate or make sound while we watch (still pictures
/// prove less, since a forgotten value might not show).
fn check_replay(name: &str, make: &dyn Fn() -> Snes, warm: u64, extra_steps: u32, frames: u64, pad: &dyn Fn(u64) -> u16, must_move: bool) {
    let mut a = make();
    for f in 0..warm {
        a.bus.joy.buttons[0] = pad(f);
        a.run_frame();
    }
    for _ in 0..extra_steps { a.step(); }
    a.take_samples();
    let state = a.save_state();
    let (pictures, sound) = record(&mut a, frames, &|f| pad(warm + f));

    let mut b = make();
    // Put the second console somewhere else entirely first.
    for _ in 0..3 { b.run_frame(); }
    b.load_state(&state).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(b.last_state_unused.is_empty(), "{name}: values nobody used: {:?}", b.last_state_unused);
    assert!(b.save_state() == state, "{name}: saving right after loading should make the very same state");
    let (pictures_b, sound_b) = record(&mut b, frames, &|f| pad(warm + f));

    if let Some(f) = (0..pictures.len()).find(|&i| pictures[i] != pictures_b[i]) {
        panic!("{name}: the picture is different {} frames after loading", f + 1);
    }
    assert_eq!(sound.len(), sound_b.len(), "{name}: a different amount of sound");
    if let Some(i) = (0..sound.len()).find(|&i| sound[i] != sound_b[i]) {
        panic!("{name}: sound sample {i} of {} is different after loading", sound.len());
    }
    assert!(!must_move || pictures.windows(2).any(|w| w[0] != w[1]) || sound.iter().any(|&s| s != 0),
        "{name}: nothing moved or made a sound, so this test didn't prove much");
    println!("{name}: {frames} frames and {} samples replayed exactly ({} KB state)", sound.len() / 2, state.len() / 1024);
}

fn root() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf() }

fn load_rom(path: &Path) -> Option<Vec<u8>> { std::fs::read(path).ok() }

/// Our own sound test cartridge (made by tests/apu.rs, kept in tests/states/).
fn sound_rom() -> Vec<u8> {
    load_rom(&root().join("tests/states/sound-test.rom")).expect("tests/states/sound-test.rom is missing")
}

#[test]
fn sound_test_rom_replays_exactly() {
    let rom = sound_rom();
    let make = || Snes::new(Cart::from_bytes(rom.clone()).unwrap());
    // Save while it's still uploading the sound program, and again while the music plays.
    check_replay("sound test (uploading)", &make, 2, 1234, 60, &|_| 0, true);
    check_replay("sound test (playing)", &make, 70, 777, 120, &|_| 0, true);
}

/// PeterLemon's test ROMs that cover different parts: HDMA, Mode 7, interlace, hires,
/// the SPC700, and the Super FX.
#[test]
fn test_roms_replay_exactly() {
    let dir = root().join("tests/roms/peterlemon");
    let roms = [
        "PPU/HDMA/Mode7HDMA/Mode7HDMA.sfc",
        "PPU/HDMA/WaveHDMA/WaveHDMA.sfc",
        "PPU/Rings/Rings.sfc",
        "PPU/Interlace/InterlaceRPG/InterlaceRPG.sfc",
        "PPU/Mosaic/Mode5/MosaicMode5.sfc",
        "CPUTest/SPC700/ADC/SPC700ADC.sfc",
        "CHIP/GSU/4BPP/FillPoly/256x128/GSU4BPP256x128FillPoly.sfc",
        "CHIP/GSU/8BPP/PlotLine/256x160/GSU8BPP256x160PlotLine.sfc",
    ];
    let mut ran = 0;
    for rel in roms {
        let path = dir.join(rel);
        let Some(rom) = load_rom(&path) else {
            println!("skipping {rel} (not downloaded)");
            continue;
        };
        let make = || Snes::new(Cart::from_bytes(rom.clone()).unwrap());
        check_replay(rel, &make, 40, 4321, 60, &|f| if rel.contains("Mosaic") && f % 50 < 25 { joypad::R } else { 0 }, false);
        ran += 1;
    }
    println!("{ran} test ROMs replayed");
}

/// Where Samuel's game files are (never copied into this repository).
fn games_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MODE7_GAMES") { return d.into(); }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
    PathBuf::from(home).join("Games").join("SNES")
}

/// Super Mario World: through the title screen and into the first level, then save while
/// Mario runs and jumps, and check the next 10 seconds.
#[test]
fn super_mario_world_replays_exactly() {
    let Some(rom) = load_rom(&games_dir().join("Super Mario World (USA).sfc")) else {
        println!("no Super Mario World in {}, skipping", games_dir().display());
        return;
    };
    let make = || Snes::new(Cart::from_bytes(rom.clone()).unwrap());
    // Start on the title screen, pick the first file, walk onto Yoshi's Island 1, and run
    // right with B to jump now and then.
    let pad = |f: u64| -> u16 {
        match f {
            300..=305 | 400..=405 | 500..=505 | 600..=605 | 700..=705 => joypad::START,
            900..=905 | 1000..=1005 => joypad::B,
            1200.. => joypad::RIGHT | joypad::Y | if f % 60 < 20 { joypad::B } else { 0 },
            _ => 0,
        }
    };
    check_replay("Super Mario World", &make, 1400, 5000, 600, &pad, true);
}

/// THE PROMISE (src/state.rs): a state from version 1 loads forever. tests/states/v1.m7s
/// was made by Mode7's first save state version with our sound test cartridge (see
/// `make_save_state_fixture` in tests/apu.rs). It must load with every value used, and the
/// music must keep playing.
#[test]
fn version_1_state_still_loads() {
    let state = std::fs::read(root().join("tests/states/v1.m7s")).expect("tests/states/v1.m7s is missing");
    let mut snes = Snes::new(Cart::from_bytes(sound_rom()).unwrap());
    snes.load_state(&state).expect("the version 1 state should always load");
    assert!(snes.last_state_unused.is_empty(), "values in the old state that nothing uses (rename without a migration?): {:?}", snes.last_state_unused);
    // It was saved 90 frames in, with the sound program uploaded and playing.
    assert_eq!(snes.bus.timing.frames, 90);
    for _ in 0..30 { snes.run_frame(); }
    let sound = snes.take_samples();
    assert!(sound.iter().any(|s| s.unsigned_abs() > 1000), "the music should still be playing");
}

#[test]
fn refuses_a_state_from_another_game() {
    let mut a = Snes::new(Cart::from_bytes(sound_rom()).unwrap());
    a.run_frame();
    let state = a.save_state();
    let mut rom = sound_rom();
    rom[0x10] ^= 0xff; // a different "game"
    let mut b = Snes::new(Cart::from_bytes(rom).unwrap());
    let err = b.load_state(&state).unwrap_err();
    assert!(err.contains("different game"), "{err}");
    // A damaged state changes nothing.
    let mut c = Snes::new(Cart::from_bytes(sound_rom()).unwrap());
    let pc = c.cpu.pc;
    assert!(c.load_state(&state[..state.len() / 2]).is_err());
    assert_eq!(c.cpu.pc, pc);
}

#[test]
fn the_xband_keyboard_is_saved_and_loaded() {
    // Scancodes typed but not read yet are part of the state (they change what the game reads).
    let mut a = Snes::new(Cart::from_bytes(sound_rom()).unwrap());
    a.run_frame();
    let mut kb = joypad::XbandKeyboard::new();
    kb.type_codes(&[0x1c, 0x32]);
    a.bus.joy.xband_keyboard = Some(kb);
    let saved = a.save_state();
    let mut b = Snes::new(Cart::from_bytes(sound_rom()).unwrap());
    b.bus.joy.xband_keyboard = Some(joypad::XbandKeyboard::new());
    b.load_state(&saved).unwrap();
    assert_eq!(b.bus.joy.xband_keyboard.as_ref().unwrap().queue, [0x1c, 0x32]);
    assert!(b.save_state() == saved, "the loaded console saves the same state back");
}
