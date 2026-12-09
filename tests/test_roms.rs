//! Runs free test ROMs and compares their pictures with reference screenshots.
//!
//! The ROMs aren't in git. Get them with:
//!     git clone --depth 1 https://github.com/PeterLemon/SNES.git tests/roms/peterlemon
//! Then run:
//!     cargo test --release --test test_roms -- --nocapture
//! Only some ROMs (any part of the path):  MODE7_ROM=HDMA cargo test --release --test test_roms -- --nocapture
//!
//! Each ROM runs for up to `MAX_FRAMES` frames. Every few frames we compare our picture with
//! the screenshot next to the ROM (same name, .png). The SNES has 5 bits per color (0-31)
//! and screenshot tools turn that into 0-255 in slightly different ways (x8, x8.25, x255/31),
//! so colors count as equal when they're within 7: closer than one whole SNES step (8).
//! Our last picture for each ROM is saved in tests/roms/out/.

use mode7::cart::Cart;
use mode7::joypad;
use mode7::png;
use mode7::snes::Snes;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Some demos animate in a loop, so we look at every frame for a while.
const MAX_FRAMES: u64 = 700;

/// ROMs that need hardware we don't have yet (they're listed as SKIP).
const NEEDS_OTHER_HARDWARE: &[(&str, &str)] = &[
    ("/MSU/", "MSU-1 (needs extra data files)"),
    ("/XBandKeyboard/", "XBand keyboard"),
    // These show whatever the tester had steered to with the controller when the
    // screenshot was taken, so we can't know which buttons to press.
    ("/RotZoom/", "screenshot depends on controller input"),
    ("/WindowMultiHDMA/", "screenshot depends on controller input"),
    ("/InterlaceScroll/", "screenshot depends on controller input"),
    ("/MonsterFarmJump/", "screenshot is from gameplay (needs controller input)"),
];

/// What we know about the ROMs that still don't match (printed next to the result).
const NOTES: &[(&str, &str)] = &[
];

/// "Screenshots" that are really the original picture the demo was made from, not a
/// capture of the SNES. That's checked, not just believed: the .png must have more than
/// 256 colors while our picture has no more than 256. These ROMs show a 256-color palette
/// with no color mixing, so a real capture can't have more; the ROM is then skipped.
const NOT_SCREENSHOTS: &[&str] = &["LZ77WRAMGFX.sfc", "InterlaceMoogle.sfc"];

/// Screenshots that were stretched taller after they were taken, so no SNES (or emulator)
/// can match them pixel for pixel. Also checked, not just believed (see `stretch_proof`):
/// every lit line of the screenshot must be one of our lines, in the same order, and
/// somewhere the screenshot must show one of our lines twice in a row where the SNES
/// shows it once. That can't be a real picture: the BG line the PPU draws goes up by
/// exactly 1 every half-line (interlace) with nothing in between, so a line can only
/// appear twice if the font itself has two equal lines there, and then ours would too.
/// InterlaceFont's screenshot: its text is 9 half-lines lower than ours, and its rows
/// 30 and 31 are both our row 21 (then its row 32 is our row 22), and rows 61 and 62 are
/// both our row 51 -- one extra line every ~31, like a picture resized from a bit under
/// 448 lines to 448.
const STRETCHED_SCREENSHOTS: &[&str] = &["InterlaceFont.sfc"];

/// Screenshots that show the screen switched on 2 lines (rows 17-18) before the ROM can
/// switch it on, by rules a real SNES was measured to follow. Checked each run (see
/// `early_screen_proof`). Why it's impossible, for PeterLemon's Super FX 256x192
/// PlotPixel ROMs:
/// - Only two things ever write INIDISP ($2100, screen on/off) once the ROM is running:
///   HDMA channel 1, whose table says "screen off" for the first 19 lines and "on" from
///   line 20 (the bottom of the screen, where the same table turns it off again, matches
///   the screenshot exactly, so the line counting is right); and a general DMA on channel
///   1, which the CPU starts together with channel 0 ($420B = 3, 12288 bytes on channel 0)
///   at line 205 (the 4BPP and 8BPP ROMs do it twice, each time at line 205). Once HDMA
///   is on, the CPU writes $420B nowhere else, and it never writes $2100 itself.
/// - byuu's test_dma tests 3 and 4, with the register values a real SNES left behind
///   written in the test: when HDMA sets up (top of the frame) or runs a line on a
///   channel, it kills a general DMA waiting on that channel, even while another channel
///   is still copying -- the killed channel never copies a byte ($43x2 and $43x5 are left
///   untouched). Our byuu_stp_tests checks that we do the same.
/// - So channel 1's DMA can only copy before channel 1's HDMA runs line 0 (it starts after
///   channel 0's 12288 bytes, which can't finish before then on NTSC: 12288 x 8 = 98304
///   master cycles, more than the 57 lines x 1364 = 77748 left after line 205). Even if it
///   did copy something, line 0's HDMA writes "screen off" after it, and nothing writes
///   INIDISP again before line 19's HDMA. So lines 18 and 19 (rows 17-18) are always off.
/// The check: our run shows channel 1's DMA never copied a byte (its address never moved,
/// over every frame we ran -- so no frame "lines up" differently), and the only pixels
/// that differ from the screenshot are rows 17-18, black in ours and lit in the screenshot.
const EARLY_SCREEN_SCREENSHOTS: &[&str] = &["256x192PlotPixel.sfc"];

/// Some demos need a button held to reach the screen in their screenshot.
/// (ROM name, controller 1 buttons held the whole time.)
const HOLD_BUTTONS: &[(&str, u16)] = &[
    ("ControllerLatency.sfc", joypad::A), // the screen turns white while a button is held
    ("MosaicMode3.sfc", joypad::R),       // R makes the mosaic bigger
    ("MosaicMode5.sfc", joypad::R),
];

/// Slow ones that need longer than MAX_FRAMES: (part of the path, frames).
const LONG_RUNS: &[(&str, u64)] = &[("/CPUTest/SPC700/", 3000)];

/// Demos that ask you to press the reset button partway through: (ROM name, frame).
const PRESS_RESET: &[(&str, u64)] = &[("CPUMSC.sfc", 30)];

/// ROMs that pass today. If one of these stops matching, the test fails.
const MUST_PASS: &[&str] = &[
    "BANKHiROMFastROM.sfc", "BANKHiROMSlowROM.sfc", "BANKLoROMFastROM.sfc",
    "BANKLoROMSlowROM.sfc", "BANKWRAM.sfc", "CPUADC.sfc",
    "CPUAND.sfc", "CPUASL.sfc", "CPUBIT.sfc",
    "CPUBRA.sfc", "CPUCMP.sfc", "CPUDEC.sfc",
    "CPUEOR.sfc", "CPUINC.sfc", "CPUJMP.sfc",
    "CPULDR.sfc", "CPULSR.sfc", "CPUMOV.sfc",
    "CPUMSC.sfc", "CPUORA.sfc", "CPUPHL.sfc",
    "CPUPSR.sfc", "CPURET.sfc", "CPUROL.sfc",
    "CPUROR.sfc", "CPUSBC.sfc", "CPUSTR.sfc",
    "CPUTRN.sfc", "SPC700ADC.sfc", "SPC700AND.sfc",
    "SPC700DEC.sfc", "SPC700EOR.sfc", "SPC700INC.sfc",
    "SPC700ORA.sfc", "SPC700SBC.sfc", "HelloWorld.sfc",
    "ControllerLatency.sfc", "8x8BG1Map2BPP32x328PAL.sfc", "8x8BG2Map2BPP32x328PAL.sfc",
    "8x8BG3Map2BPP32x328PAL.sfc", "8x8BG4Map2BPP32x328PAL.sfc", "8x8BGMap4BPP32x328PAL.sfc",
    "8x8BGMapTileFlip.sfc", "HiColor1241DLair.sfc", "HiColor3840.sfc",
    "HiColor575Myst.sfc", "GreenSpace.sfc", "HiColor128PerTileRow.sfc",
    "DQ128PerTileRow.sfc", "RGB_24bits_palette_color_test_chart128PerTileRow.sfc", "lenna128PerTileRow.sfc",
    "mandrill128PerTileRow.sfc", "HiColor64PerTileRow.sfc", "DQ64PerTileRow.sfc",
    "RGB_24bits_palette_color_test_chart64PerTileRow.sfc", "lenna64PerTileRow.sfc", "mandrill64PerTileRow.sfc",
    "HiColor64PerTileRowPseudoHiRes.sfc", "RGB_24bits_palette_color_test_chart64PerTileRowHiRes.sfc", "lenna64PerTileRowHiRes.sfc",
    "mandrill64PerTileRowHiRes.sfc", "Mode7HDMA.sfc", "RedSpace9BitHDMA.sfc",
    "RedSpaceHDMA.sfc", "RedSpaceIndirectHDMA.sfc", "WaveHDMA.sfc",
    "InterlaceMystHDMA.sfc", "InterlaceRPG.sfc", "InterlaceSimpsonsHDMA.sfc",
    "StarWars.sfc", "MosaicMode3.sfc", "MosaicMode5.sfc",
    "Rings.sfc", "WindowHDMA.sfc", "PlotLineMode7.sfc",
    "PlotPixelMode7.sfc",
    // Super FX (src/superfx.rs)
    "GSU2BPP256x128FillPoly.sfc", "GSU2BPP256x128PlotLine.sfc", "GSU2BPP256x128PlotPixel.sfc",
    "GSU2BPP256x160FillPoly.sfc", "GSU2BPP256x160PlotLine.sfc", "GSU2BPP256x160PlotPixel.sfc",
    "GSU2BPP256x192FillPoly.sfc", "GSU2BPP256x192PlotLine.sfc", "GSU4BPP256x128FillPoly.sfc",
    "GSU4BPP256x128PlotLine.sfc", "GSU4BPP256x128PlotPixel.sfc", "GSU4BPP256x160FillPoly.sfc",
    "GSU4BPP256x160PlotLine.sfc", "GSU4BPP256x160PlotPixel.sfc", "GSU4BPP256x192FillPoly.sfc",
    "GSU4BPP256x192PlotLine.sfc", "GSU8BPP256x128FillPoly.sfc", "GSU8BPP256x128PlotLine.sfc",
    "GSU8BPP256x128PlotPixel.sfc", "GSU8BPP256x160FillPoly.sfc", "GSU8BPP256x160PlotLine.sfc",
    "GSU8BPP256x160PlotPixel.sfc", "GSU8BPP256x192FillPoly.sfc", "GSU8BPP256x192PlotLine.sfc",
    "GSUADC.sfc", "GSUADD.sfc", "GSUAND.sfc",
    "GSUASR.sfc", "GSUBIC.sfc", "GSUCACHEINJECT.sfc",
    "GSUCMP.sfc", "GSUDEC.sfc", "GSUDIV2.sfc",
    "GSUFMULT.sfc", "GSUHIB.sfc", "GSUIBT.sfc",
    "GSUINC.sfc", "GSUIWT.sfc", "GSULMULT.sfc",
    "GSULOB.sfc", "GSULSR.sfc", "GSUMERGE.sfc",
    "GSUMOVE.sfc", "GSUMOVES.sfc", "GSUMULT.sfc",
    "GSUNOT.sfc", "GSUOR.sfc", "GSUROL.sfc",
    "GSUROR.sfc", "GSUSBC.sfc", "GSUSEX.sfc",
    "GSUSUB.sfc", "GSUSWAP.sfc", "GSUUMULT.sfc",
    "GSUXOR.sfc",
];

fn find_roms(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            // Only PeterLemon's ROMs come with screenshots. The other collections have their
            // own test files: tests/undisbeliever.rs and tests/text_roms.rs.
            if p.file_name().is_some_and(|n| ["out", "undisbeliever", "higan", "gilyon"].iter().any(|x| n == *x)) { continue; }
            find_roms(&p, out);
        } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("sfc")) {
            out.push(p);
        }
    }
}

/// The screenshot for a ROM: a .png in the same folder with the same name (any capitals).
fn reference_for(rom: &Path) -> Option<PathBuf> {
    let stem = rom.file_stem()?.to_string_lossy().to_lowercase();
    let dir = rom.parent()?;
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"))
            && p.file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase() == stem)
    })
}

/// How many pixels differ (by more than the rounding of 5-bit colors).
/// If one picture is exactly 2x wider or taller (some tools save 256x224 hires-capable
/// screens as 512x448), the smaller one is stretched to match. Otherwise the shared part
/// is compared and the rest counts as different.
fn count_differences(ours: &png::Image, reference: &png::Image) -> (usize, usize) {
    // Some screenshots have one extra line at the top (the line before the picture).
    if reference.height == ours.height + 1 && reference.width == ours.width {
        let cropped = png::Image {
            width: reference.width,
            height: ours.height,
            rgb: reference.rgb[reference.width * 3..].to_vec(),
        };
        return count_differences(ours, &cropped);
    }
    let w = ours.width.max(reference.width);
    let h = ours.height.max(reference.height);
    let fits = |img: &png::Image| w % img.width == 0 && h % img.height == 0;
    let stretch = fits(ours) && fits(reference);
    fn pixel(img: &png::Image, x: usize, y: usize, stretch: bool, w: usize, h: usize) -> Option<&[u8]> {
        let (x, y) = if stretch { (x * img.width / w, y * img.height / h) } else { (x, y) };
        if x >= img.width || y >= img.height { return None; }
        Some(&img.rgb[(y * img.width + x) * 3..][..3])
    }
    let total = w * h;
    let mut same = 0;
    for y in 0..h {
        for x in 0..w {
            let (Some(a), Some(b)) = (pixel(ours, x, y, stretch, w, h), pixel(reference, x, y, stretch, w, h)) else { continue };
            if a.iter().zip(b).all(|(&p, &q)| p.abs_diff(q) <= 7) { same += 1; }
        }
    }
    (total - same, total)
}

/// How many different colors a picture has.
/// The proof for `STRETCHED_SCREENSHOTS`, if there is one: a sentence saying where.
fn image_row(img: &png::Image, y: usize) -> &[u8] {
    &img.rgb[y * img.width * 3..(y + 1) * img.width * 3]
}

fn stretch_proof(reference: &png::Image, ours: &png::Image) -> Option<String> {
    if reference.width != ours.width { return None; }
    let row = image_row;
    let blank = |r: &[u8]| r.iter().all(|&b| b == 0);
    let find = |r: &[u8], from: usize| (from..ours.height).find(|&i| row(ours, i) == r);
    // Every lit line of the screenshot is one of ours, and they go down in order.
    let mut at = Vec::new();
    let mut last = 0;
    for y in 0..reference.height {
        let r = row(reference, y);
        if blank(r) { at.push(None); continue; }
        last = find(r, last)?;
        at.push(Some(last));
    }
    // One of our lines shown twice, followed by our next line.
    (0..reference.height.saturating_sub(2)).find_map(|y| {
        let (r0, r1, r2) = (row(reference, y), row(reference, y + 1), row(reference, y + 2));
        if blank(r0) || r0 != r1 { return None; }
        let i = at[y]?;
        (i + 1 < ours.height && row(ours, i + 1) != r0 && row(ours, i + 1) == r2).then(|| format!(
            "the screenshot was stretched: its rows {y} and {} are both our row {i}, then its row {} is our row {}",
            y + 1, y + 2, i + 1))
    })
}

/// The check for `EARLY_SCREEN_SCREENSHOTS`.
fn early_screen_proof(reference: &png::Image, ours: &png::Image, ch1_dma_moved: bool) -> Option<String> {
    if ch1_dma_moved || (reference.width, reference.height) != (ours.width, ours.height) { return None; }
    for y in 0..reference.height {
        let (r, o) = (image_row(reference, y), image_row(ours, y));
        if (17..=18).contains(&y) {
            if !o.iter().all(|&b| b == 0) || r.iter().all(|&b| b == 0) { return None; }
        } else if r != o {
            return None;
        }
    }
    Some("the screenshot has rows 17-18 lit, which a real SNES can't show here: channel 1's DMA \
          never copied a byte (killed by HDMA on channel 1, byuu's test_dma), so nothing turns \
          the screen on before line 20; every other pixel matches".into())
}

fn color_count(img: &png::Image) -> usize {
    img.rgb.chunks(3).collect::<std::collections::HashSet<_>>().len()
}

struct Outcome {
    name: String,
    status: &'static str,
    detail: String,
}

fn run_one(rom: &Path, root: &Path, out_dir: &Path) -> Outcome {
    let name = rom.strip_prefix(root).unwrap_or(rom).to_string_lossy().replace('\\', "/");
    let slashed = format!("/{name}");
    for (pattern, why) in NEEDS_OTHER_HARDWARE {
        if slashed.contains(pattern) {
            return Outcome { name, status: "SKIP", detail: why.to_string() };
        }
    }
    let Some(ref_path) = reference_for(rom) else {
        return Outcome { name, status: "SKIP", detail: "no reference screenshot".into() };
    };
    let reference = match png::read_png(&ref_path) {
        Ok(img) => img,
        Err(e) => return Outcome { name, status: "SKIP", detail: format!("can't read the screenshot: {e}") },
    };
    let cart = match Cart::load(rom) {
        Ok(c) => c,
        Err(e) => return Outcome { name, status: "FAIL", detail: format!("can't load: {e}") },
    };
    let mut snes = Snes::new(cart);
    let hold = HOLD_BUTTONS.iter().find(|(n, _)| name.ends_with(n)).map_or(0, |&(_, b)| b);
    snes.bus.joy.buttons[0] = hold;
    let reset_at = PRESS_RESET.iter().find(|(n, _)| name.ends_with(n)).map(|&(_, f)| f);
    let mut best = (usize::MAX, 1, 0);
    // (For EARLY_SCREEN_SCREENSHOTS: did channel 1's general DMA ever move its address?)
    let watch_ch1 = EARLY_SCREEN_SCREENSHOTS.iter().any(|n| name.ends_with(n));
    let (mut ch1_addr, mut ch1_moved) = (None, false);
    let mut last_image = None;
    let max_frames = LONG_RUNS.iter().find(|(p, _)| slashed.contains(p)).map_or(MAX_FRAMES, |&(_, f)| f);
    for frame in 1..=max_frames {
        if reset_at == Some(frame) { snes.reset(); }
        snes.run_frame();
        if watch_ch1 && snes.bus.hdma_enable & 2 != 0 {
            let a = snes.bus.dma[1].a_addr;
            if *ch1_addr.get_or_insert(a) != a { ch1_moved = true; }
        }
        let (w, h) = snes.bus.ppu.frame_size();
        let img = png::Image { width: w, height: h, rgb: snes.bus.ppu.frame_rgb() };
        let (diff, total) = count_differences(&img, &reference);
        if diff < best.0 { best = (diff, total, frame); }
        last_image = Some(img);
        if diff == 0 { break; }
    }
    let img = last_image.unwrap();
    let file = name.rsplit('/').next().unwrap_or(&name).replace(".sfc", ".png");
    png::write_png(&out_dir.join(file), img.width, img.height, &img.rgb).ok();
    let (diff, total, frame) = best;
    if diff == 0 {
        Outcome { name, status: "PASS", detail: format!("matches at frame {frame}") }
    } else if NOT_SCREENSHOTS.iter().any(|n| name.ends_with(n)) && color_count(&reference) > 256 && color_count(&img) <= 256 {
        let why = format!("the .png has {} colors but this ROM's picture has {} (it shows its 256-color palette with no color mixing), so the .png is the original art, not a screenshot", color_count(&reference), color_count(&img));
        Outcome { name, status: "SKIP", detail: why }
    } else if let Some(why) = watch_ch1.then(|| early_screen_proof(&reference, &img, ch1_moved)).flatten() {
        Outcome { name, status: "SKIP", detail: why }
    } else if let Some(why) = STRETCHED_SCREENSHOTS.iter().any(|n| name.ends_with(n)).then(|| stretch_proof(&reference, &img)).flatten() {
        Outcome { name, status: "SKIP", detail: why }
    } else {
        let note = NOTES.iter().find(|(n, _)| name.ends_with(n)).map_or(String::new(), |(_, why)| format!(" [{why}]"));
        let size_note = if (img.width, img.height) != (reference.width, reference.height) {
            format!(" (ours {}x{}, screenshot {}x{})", img.width, img.height, reference.width, reference.height)
        } else {
            String::new()
        };
        Outcome {
            name,
            status: "FAIL",
            detail: format!("{diff} of {total} pixels differ ({:.2}%) at best, frame {frame}{size_note}{note}", diff as f64 * 100.0 / total as f64),
        }
    }
}

#[test]
fn test_roms() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/roms");
    let mut roms = Vec::new();
    find_roms(&root, &mut roms);
    if let Ok(filter) = std::env::var("MODE7_ROM") {
        roms.retain(|r| r.to_string_lossy().replace('\\', "/").contains(&filter));
    }
    if roms.is_empty() {
        eprintln!("no test ROMs in tests/roms/ (see the top of tests/test_roms.rs), skipping");
        return;
    }
    let out_dir = root.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();

    // Run the ROMs on all the CPU cores at once.
    let queue = Mutex::new(roms.clone());
    let results = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let Some(rom) = queue.lock().unwrap().pop() else { break };
                let outcome = run_one(&rom, &root, &out_dir);
                results.lock().unwrap().push(outcome);
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| a.name.cmp(&b.name));

    let count = |s: &str| results.iter().filter(|r| r.status == s).count();
    for r in &results {
        println!("{:4}  {:70} {}", r.status, r.name, r.detail);
    }
    println!("\n{} passed, {} failed, {} skipped", count("PASS"), count("FAIL"), count("SKIP"));

    let broken: Vec<&str> = MUST_PASS
        .iter()
        .copied()
        .filter(|m| results.iter().any(|r| r.name.ends_with(m) && r.status != "PASS"))
        .collect();
    assert!(broken.is_empty(), "these used to pass: {broken:?}");
}
