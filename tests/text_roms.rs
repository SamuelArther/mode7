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

/// The text on every background's 32x32 tile map (BG1 first), one string per row. Some
/// ROMs write their text on BG2; the other maps then just give a few rows of junk.
fn screen_text(snes: &Snes) -> Vec<String> {
    let mut bases: Vec<usize> = Vec::new();
    for bg in &snes.bus.ppu.bg {
        if !bases.contains(&(bg.map_base as usize)) { bases.push(bg.map_base as usize); }
    }
    bases.into_iter().flat_map(|base| map_text(snes, base)).collect()
}

fn map_text(snes: &Snes, base: usize) -> Vec<String> {
    let ppu = &snes.bus.ppu;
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
    run_more(&mut snes, done, max_frames)
}

fn run_more(snes: &mut Snes, done: &[&str], max_frames: u64) -> Vec<String> {
    let mut text = Vec::new();
    for frame in 1..=max_frames {
        snes.run_frame();
        if frame % 60 == 0 || frame == max_frames {
            text = screen_text(snes);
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
                if name == "spc_smp" && !all.contains("PASSED") && ipl_check_is_the_only_failure(&text) {
                    println!("spc_smp: passed (all but the boot ROM check, see ipl_check_is_the_only_failure)");
                    return;
                }
                println!("{name}: {}", if all.contains("PASSED") { "passed" } else { "FAILED" });
                assert!(all.contains("PASSED") && !all.contains("FAILED"), "{name}:\n{all}");
            });
        }
    });
}

/// spc_smp's last test, "verify IPL ROM", is the one allowed exception, and here's why
/// it can't pass with our own boot ROM:
///
/// - The test reads the 64 bytes at $FFC0-$FFFF and compares them with a copy of
///   Nintendo's boot ROM stored inside the test (it prints our bytes when they differ).
///   It doesn't check what the program *does*, only that it's those exact bytes.
/// - Nintendo's boot ROM is Nintendo's code, so Mode7 can't include it. Our boot ROM
///   (src/apu.rs) was written from scratch from the documented upload protocol and does
///   the same job (every other test in spc_smp, and every game, loads through it). Any
///   program that isn't a byte-for-byte copy fails this check, by design. Passing it would
///   mean copying Nintendo's code.
/// - So it's allowed only when: there's no real spc700.rom in the firmware folder (with
///   one, Mode7 uses it, see `apu::boot_rom_in`, and the whole test must pass), it's the one
///   and only failure, it's the last test (so every other test ran and passed), and the
///   bytes it printed are exactly our boot ROM.
fn ipl_check_is_the_only_failure(text: &[String]) -> bool {
    let firmware = mode7::cart::firmware_dir().join("spc700.rom");
    if firmware.exists() { return false; }
    let at = |s: &str| text.iter().position(|l| l.contains(s));
    let (Some(check), Some(failed)) = (at("CPU/verify IPL ROM"), at("Failed")) else { return false };
    let printed: Vec<u8> = text[check + 1..failed].join(" ").split_whitespace()
        .filter_map(|h| u8::from_str_radix(h, 16).ok().filter(|_| h.len() == 2)).collect();
    let only_one = text.iter().filter(|l| l.contains("Failed")).count() == 1;
    let last = text[failed].trim() == "Failed 02" && text.iter().skip(failed + 1).all(|l| !l.contains("/verify"));
    only_one && last && printed == mode7::apu::IPL_ROM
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

/// ROMs that print "Passed" or "Failed" when they're done: blargg's 2010 tests of the
/// sound chip's I/O and timers, the multiply/divide unit and 8/16-bit ADC/SBC, and his
/// TSC test. (Some print a table of numbers above the verdict; they check those
/// numbers themselves against what a real SNES gave.)
#[test]
fn blargg_passed_failed_roms() {
    let roms = [
        ("blargg_2010-03-14/exec_io_tests/1-test_exec_from_io.smc", 600),
        ("blargg_2010-03-14/exec_io_tests/2-test_single_instr.smc", 600),
        ("blargg_2010-03-14/exec_io_tests/3-test_write_disable.smc", 600),
        ("blargg_2010-03-14/exec_io_tests/4-test_ram_disable.smc", 600),
        ("blargg_2010-03-14/test_ram_disable_ipl.smc", 600),
        ("blargg_2010-03-14/test_timer_stop.smc", 600),
        ("blargg_2010-03-14/test_timer_stop2.smc", 600),
        ("blargg_2010-03-14/speed_2_freezes2.smc", 600),
        ("muldiv_tests/mul_behavior.smc", 600),
        ("muldiv_tests/mul_timing.smc", 600),
        ("muldiv_tests/div_behavior.smc", 600),
        ("muldiv_tests/div_timing.smc", 600),
        ("snes_mul_div_timing/div_timing.smc", 600),
        // snes_mul_div_timing/mul_timing.smc is NOT here, on purpose. It's an early build of
        // muldiv_tests/mul_timing.smc (above, passes), and its expected checksum can't come
        // from this ROM on any SNES:
        // - The checksum covers the hidden B half of the accumulator: the ROM does
        //   `ldx $16 / txa / xba` at $00:88BC and the checksum needs B = 0 there.
        // - But the ROM's own newline routine at $82AA always leaves B = $08 (`ora #$0800`),
        //   and nothing clears B between the two.
        // - Every multiply/divide result it prints matches the real SNES numbers (checked by
        //   brute force against the final build's table), so only the checksum disagrees.
        // So the checksum was recorded from a different build of the test.
        ("snes_adc_sbc/test_adc.smc", 1500),
        ("snes_adc_sbc/test_sbc.smc", 1500),
        ("snes_adc_sbc/test_adc_16.smc", 1200),
        ("snes_adc_sbc/test_sbc_16.smc", 1200),
        ("test_adc_sbc/test_adc.smc", 1500),
        ("test_adc_sbc/test_sbc.smc", 1500),
        ("snes_test_tsc.smc", 600),
    ];
    let mut failed = Vec::new();
    for (name, frames) in roms {
        let Some(path) = rom(&format!("higan/jonasquinn-test-roms/{name}")) else { continue };
        let text = run_until(&path, &["Passed", "Failed"], frames);
        let all = show(&text);
        let ok = all.contains("Passed") && !all.contains("Failed");
        println!("{name}: {}", if ok { "passed" } else { "FAILED" });
        if !ok { failed.push(format!("{name}:\n{all}")); }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
}

/// blargg's timer_at_power_reset: it measures the sound timers once from power on, then
/// asks you to press reset and measures again.
#[test]
fn blargg_timer_at_power_reset() {
    let Some(path) = rom("higan/jonasquinn-test-roms/blargg_2010-03-14/timer_at_power_reset.smc") else { return };
    let mut snes = Snes::new(Cart::load(&path).unwrap());
    let text = run_more(&mut snes, &["Press reset"], 600);
    assert!(show(&text).contains("Press reset"), "{}", show(&text));
    snes.reset();
    let text = run_more(&mut snes, &["Passed", "Failed"], 600);
    let all = show(&text);
    assert!(all.contains("Passed") && !all.contains("Failed"), "{all}");
}

/// blargg's timer speed tests print how many times each sound timer ticked in a fixed
/// time, for each speed setting. His notes.txt has the counts from a real SNES. Counting
/// ticks in a window can land either side of a tick on hardware too, so +-1 is allowed.
/// test_timer_speed_2 runs the same window 8 times shorter, so it's compared with
/// the real counts / 8.
#[test]
fn blargg_timer_speed() {
    let real = [("0A", 2731.0), ("1A", 1639.0), ("2A", 910.0), ("3A", 482.0), ("4A", 2049.0), ("5A", 1366.0),
        ("6A", 819.0), ("7A", 455.0), ("CA", 819.0), ("DA", 683.0), ("EA", 512.0)];
    for (name, scale) in [("test_timer_speed", 1.0), ("test_timer_speed2", 1.0), ("test_timer_speed3", 1.0), ("test_timer_speed_2", 8.0)] {
        let Some(path) = rom(&format!("higan/jonasquinn-test-roms/blargg_2010-03-14/{name}.smc")) else { continue };
        let text = run_until(&path, &["EA "], 600);
        for (setting, count) in real {
            let got: Option<f64> = text.iter()
                .find_map(|l| l.trim().strip_prefix(&format!("{setting} ")).and_then(|n| n.trim().parse().ok()));
            let want = count / scale;
            assert!(got.is_some_and(|g| (g - want).abs() <= 1.0), "{name} {setting}: got {got:?}, real SNES {want}\n{}", show(&text));
        }
        println!("{name}: all counts within 1 of a real SNES");
    }
}

/// byuu's hardware tests that end with STP: a blue screen (color 0 = $7C00) means every
/// check passed, red ($001F) means one failed.
#[test]
fn byuu_stp_tests() {
    let roms = [
        "snestest_082506/test_dma.smc", "snestest_082506/test_hdma.smc", "snestest_082506/test_irq.smc",
        "snestest_082506/test_nmi.smc", "snestest_082506/test_vram.smc", "test_dmavalid_v01/test_dmavalid.smc",
        "test_hdmadisable/test_hdmadisable.smc", "test_mdrhdma/test_dma.smc", "test_mdrhdma/test_dmasync.smc",
        "test_mdrhdma/test_hdma.smc", "test_mul/test_mul.sfc", "test_hdma/test_hdmatiming.smc",
        // (test_hdmasync runs 512 HDMA tests, one per frame, so it needs about 1030 frames.)
        "test_hdmasync/test_hdmasync.smc",
    ];
    let mut failed = Vec::new();
    for name in roms {
        let Some(path) = rom(&format!("higan/jonasquinn-test-roms/{name}")) else { continue };
        let mut snes = Snes::new(Cart::load(&path).unwrap());
        for _ in 0..1200 {
            if snes.cpu.stopped { break; }
            snes.run_frame();
        }
        let color0 = snes.bus.ppu.cgram[0];
        let ok = snes.cpu.stopped && color0 == 0x7c00;
        println!("{name}: {}", if ok { "passed" } else { "FAILED" });
        if !ok { failed.push(format!("{name}: stopped={} color 0 = ${color0:04X}", snes.cpu.stopped)); }
        // test_mul also leaves its results in save RAM, and its .srm is from a real SNES.
        if name.starts_with("test_mul/") {
            let real = std::fs::read(path.with_extension("srm")).unwrap();
            assert_eq!(&snes.bus.cart.sram[..real.len()], &real[..], "test_mul save RAM differs from the real SNES");
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// Overload's cx4test: the CX4's RAM, its copy at $7000 and its registers at $7F40-$7FFF
/// (which bits stick, which are copies). Each of its 7 lines says PASS or FAIL. Needs
/// cx4.rom in ~/.mode7/firmware (the chip's built-in tables), like the games do.
#[test]
fn cx4_test() {
    let Some(path) = rom("higan/jonasquinn-test-roms/cx4test/cx4test.sfc") else { return };
    if !mode7::cart::firmware_dir().join("cx4.rom").exists() {
        eprintln!("cx4.rom isn't in the firmware folder, skipping");
        return;
    }
    let text = run_until(&path, &["never"], 120);
    let all = show(&text);
    assert_eq!(all.matches("PASS").count(), 7, "{all}");
    assert!(!all.contains("FAIL"), "{all}");
}
