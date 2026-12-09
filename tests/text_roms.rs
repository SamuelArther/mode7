//! Test ROMs that check themselves and write the answer on the screen as text.
//!
//! We read the words straight out of the picture chip's tile map (these ROMs use a font
//! where tile number = letter), so there's no screenshot to compare.
//!
//! The ROMs aren't in git. Get them with:
//!     git clone --depth 1 https://github.com/akatsuki105/snes-test-roms tests/roms/higan
//!       (a copy of higan's collection: blargg's SPC tests, Sour's tests and lots more)
//!     gh release download v1.4 -R gilyon/snes-tests -D tests/roms/gilyon/release
//!       (then unzip snes-tests.zip in that folder)
//! Then:  cargo test --release --test text_roms -- --nocapture
//! A ROM that isn't there is skipped.

use mode7::cart::Cart;
use mode7::snes::Snes;
use std::path::{Path, PathBuf};

fn rom(path: &str) -> Option<PathBuf> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/roms").join(path);
    if p.exists() { Some(p) } else {
        eprintln!("{path} isn't there, skipping (see the top of tests/text_roms.rs)");
        None
    }
}

/// The text on BG1's 32x32 tile map, one string per row.
fn screen_text(snes: &Snes) -> Vec<String> {
    let ppu = &snes.bus.ppu;
    let base = ppu.bg[0].map_base as usize;
    (0..32).map(|row| {
        (0..32).map(|col| {
            let tile = ppu.vram[(base + row * 32 + col) & 0x7fff] & 0x3ff;
            match tile {
                0x20..=0x7e => tile as u8 as char,
                // some fonts start at tile 0 = space
                0x01..=0x5e => (tile as u8 + 0x20) as char,
                _ => ' ',
            }
        }).collect::<String>().trim_end().to_string()
    }).collect()
}

/// Run until the screen says one of `done` (or `max_frames` go by). Returns the screen.
fn run_until(path: &Path, done: &[&str], max_frames: u64) -> Vec<String> {
    let mut snes = Snes::new(Cart::load(path).unwrap());
    let mut text = Vec::new();
    for frame in 1..=max_frames {
        snes.run_frame();
        if frame % 60 == 0 || frame == max_frames {
            text = screen_text(&snes);
            if text.iter().any(|l| done.iter().any(|d| l.contains(d))) { break; }
        }
    }
    text
}

fn show(text: &[String]) -> String {
    text.iter().filter(|l| !l.is_empty()).cloned().collect::<Vec<_>>().join("\n")
}

/// blargg's SPC700 + DSP tests: each prints "PASSED TESTS" at the end, or the name of the
/// test that failed. (They print to a scrolling screen, so the order can look jumbled.)
#[test]
fn blargg_spc_tests() {
    let names = [
        ("spc_smp", 4000),
        ("spc_timer", 3000),
        ("spc_mem_access_times", 3000),
        ("spc_dsp6", 20000), // runs ~2 minutes of SNES time
    ];
    // (each one on its own thread, since spc_dsp6 is slow)
    std::thread::scope(|s| {
        for (name, frames) in names {
            s.spawn(move || {
                let Some(path) = rom(&format!("higan/blargg-spc-6/{name}.sfc")) else { return };
                let text = run_until(&path, &["PASSED", "FAILED", "Failed"], frames);
                let all = show(&text);
                println!("{name}: {}", if all.contains("PASSED") { "passed" } else { "FAILED" });
                assert!(all.contains("PASSED") && !all.contains("FAILED"), "{name}:\n{all}");
            });
        }
    });
}

/// gilyon's tests: every 65816 instruction in every addressing mode (cputest), and every
/// SPC700 instruction (spctest). They say "Success" or "Failed" plus the test number.
#[test]
fn gilyon_cpu_and_spc_tests() {
    for name in ["cputest/cputest-basic.sfc", "cputest/cputest-full.sfc", "spctest/spctest.sfc"] {
        let Some(path) = rom(&format!("gilyon/release/{name}")) else { continue };
        let text = run_until(&path, &["Success", "Failed"], 6000);
        let all = show(&text);
        println!("{name}: {}", text.iter().find(|l| l.contains("Running")).cloned().unwrap_or_default());
        assert!(all.contains("Success"), "{name}:\n{all}");
    }
}

/// Sour's dma_irq_test: how many instructions run after a DMA before an IRQ or NMI that
/// came during the DMA. The expected numbers are from its README (measured on a real SNES).
/// (The ROM only shows the low byte, so "never" shows as $00FF rather than the README's $FFFF.)
#[test]
fn sour_dma_irq_test() {
    let Some(path) = rom("higan/Sour/SnesTests/dma_irq_test/dma_irq_test.sfc") else { return };
    let expected = [
        ("IRQ - INC A", "$0002"),
        ("IRQ - LDA IMM8", "$0002"),
        ("IRQ - LDA16+INC", "$0001"),
        ("IRQ - INC+LDA16", "$0002"),
        ("IRQ - CLI+INC", "$0001"),
        ("IRQ - SEI+INC", "$00FF"),
        ("IRQ - SEI+CLI+INC", "$0001"),
        ("NMI - INC A", "$0002"),
        ("NMI - LDA IMM16", "$0001"),
        ("NMI - CLI+INC", "$0001"),
        ("W16:IRQ - INC A", "$0001"),
        ("W16:IRQ - LDA IMM8", "$0001"),
        ("W16:IRQ - LDA16+INC", "$0001"),
        ("W16:IRQ - INC+LDA16", "$0001"),
        ("W16:IRQ - CLI+INC", "$0001"),
        ("W16:IRQ - SEI+INC", "$00FF"),
        ("W16:NMI - INC A", "$0001"),
        ("W16:NMI - LDA IMM16", "$0001"),
        ("W16:NMI - CLI+INC", "$0000"),
    ];
    let text = run_until(&path, &["W16:NMI - CLI+INC"], 300);
    let mut wrong = Vec::new();
    for (name, want) in expected {
        // each line is "  NAME      $XXXX"
        let got = text.iter()
            .filter_map(|l| l.trim().rsplit_once(' '))
            .find(|(label, _)| label.trim() == name)
            .map_or("(missing)", |(_, value)| value);
        if got != want { wrong.push(format!("{name}: got {got}, want {want}")); }
    }
    assert!(wrong.is_empty(), "{wrong:#?}\n{}", show(&text));
}
