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
    // The first line of text matches the screenshot exactly 9 half-lines lower, but the
    // screenshot's text lines are also 1 half-line further apart than ours.
    ("InterlaceFont.sfc", "screenshot text is 9 half-lines lower and its lines are spaced 1 half-line wider"),
    // The CPU code DMAs the picture on channels 0 AND 1 while channel 1 is also the HDMA
    // channel. The screenshot shows the screen switched on 2 lines early: on the real SNES
    // channel 0's DMA ended just before line 17's HDMA, so channel 1's DMA wrote a few bytes
    // to INIDISP first. Ours ends about 100 master cycles later (HDMA-during-DMA timing).
    ("256x192PlotPixel.sfc", "rows 17-18: DMA-with-HDMA timing on line 17 is about 100 cycles late"),
];

/// "Screenshots" that are really the original picture the demo was made from, not a
/// capture of the SNES. That's checked, not just believed: the .png must have more than
/// 256 colors while our picture has no more than 256. These ROMs show a 256-color palette
/// with no color mixing, so a real capture can't have more; the ROM is then skipped.
const NOT_SCREENSHOTS: &[&str] = &["LZ77WRAMGFX.sfc", "InterlaceMoogle.sfc"];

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
    let mut last_image = None;
    let max_frames = LONG_RUNS.iter().find(|(p, _)| slashed.contains(p)).map_or(MAX_FRAMES, |&(_, f)| f);
    for frame in 1..=max_frames {
        if reset_at == Some(frame) { snes.reset(); }
        snes.run_frame();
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
