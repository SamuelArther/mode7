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

/// Interlaced MSU-1 videos whose screenshot is lit on lines 1-11, where the ROM holds the
/// screen off. Their HDMA table (channel 2, writing INIDISP $2100 once per line) starts
/// "12 lines: screen off", and HDMA starts that table again at the top of every frame. The
/// CPU never writes $2100 once HDMA is on, and the general DMAs only write $2118 (VRAM) and
/// $2122 (colors), so nothing can turn those lines on. With the screen off a real SNES
/// shows black, but the screenshots show stars (VIDEO) or a white picture (Bad Apple)
/// there, so they came from an older build of the demo. (Also: VIDEO's screenshot is our
/// frame 1645 moved 8 pixels to the right, even though the ROM sets the scroll to 0.) The check (see `blank_top_proof`): the ROM really has that HDMA table
/// on channel 2 aimed at $2100, every frame we drew with it on was black there, and the
/// screenshot has lit pixels there.
const BLANK_TOP_SCREENSHOTS: &[&str] = &[
    "VIDEO15FPS16ColInterlace.sfc", "Touhou-BadApple!15FPS16ColInterlace.sfc", "Touhou-BadApple!30FPS4ColInterlace.sfc",
];

/// Demos with no screenshot that scroll their picture across the screen forever. The
/// picture they're made from is in GFX/BG.png next to them (its colors are all whole SNES
/// colors, x8), so each frame we cut out the part BG1's scroll registers point at and
/// compare with that instead. From the first frame that matches (after the fade in), every
/// frame must match.
const SCROLLED_ART: &[&str] = &[
    "8x8BGMap8BPP32x32.sfc", "8x8BGMap8BPP32x64.sfc", "8x8BGMap8BPP64x32.sfc", "8x8BGMap8BPP64x64.sfc",
];

/// MSU-1 videos whose screenshot isn't any frame of the video in the ROM's .msu file:
/// (ROM name, the tile map file the ROM uses). Checked each run straight from the data
/// file, without the emulator (see `msu_video_proof`). These videos are 1528 frames of
/// 256x224 pictures: 896 tiles of 4-bit pixels (28672 bytes), then the colors, one after
/// another in the .msu file; the ROM copies each into VRAM and CGRAM and shows the tiles
/// in the order of its fixed tile map. Whatever colors end up in CGRAM (even ones put in
/// the wrong place by writes during the picture), every pixel drawn from the same tile
/// pixel value and palette shows the same color. In each screenshot that's broken by
/// thousands of pixels for every frame of the file, so they were taken from a different
/// version of the video (zoomed in, the shading is cut up differently).
const MSU_VIDEO_NOT_IN_FILE: &[(&str, &str)] = &[
    ("VIDEO15FPS16Col.sfc", "TileMap256x224.asm"),
    ("VIDEO15FPS16Col8Pal.sfc", "TileMap8PAL256x224.asm"),
    ("VIDEO15FPS15Col8Pal.sfc", "TileMap8PAL256x224.asm"),
];

/// Some demos need a button held to reach the screen in their screenshot.
/// (ROM name, controller 1 buttons held the whole time.)
const HOLD_BUTTONS: &[(&str, u16)] = &[
    ("ControllerLatency.sfc", joypad::A), // the screen turns white while a button is held
    ("MosaicMode3.sfc", joypad::R),       // R makes the mosaic bigger
    ("MosaicMode5.sfc", joypad::R),
    // The arrows scroll the picture, and stop at 0 and 255. The screenshot is scrolled all
    // the way right and down (found by comparing every scroll position with the picture
    // in GFX/BG.png: only 255,255 matches).
    ("WindowMultiHDMA.sfc", joypad::DOWN | joypad::RIGHT),
];

/// Button presses to reach the screen in the screenshot: (ROM name, [(frame, the buttons
/// held from that frame on)]). Found by reading each demo's source to see what the buttons
/// change, then trying every value they can reach.
const BUTTON_SCRIPTS: &[(&str, &[(u64, u16)])] = &[
    // The arrows scroll the star pattern one step a frame (wrapping). Trying every scroll
    // from 0 to 31 both ways, the screenshot is 14 steps down and 0 across (the pattern
    // repeats every 16 steps down and 8 across, so 30 down, 8 across... match too). Hold
    // Down for 14 frames.
    ("InterlaceScroll.sfc", &[(100, joypad::DOWN), (114, 0)]),
    // R turns the picture one step (of 256 in a circle), A zooms (the size number goes up
    // by 1), and the arrows move it one pixel. Searching every turn and size near what the
    // screenshot looks like, then the position: it's 48 turns, size $174 (116 steps up from
    // $100) and 670 right, 672 down. Hold all four, letting go of each when it's done.
    ("RotZoom.sfc", &[
        (10, joypad::R | joypad::A | joypad::RIGHT | joypad::DOWN), (58, joypad::A | joypad::RIGHT | joypad::DOWN),
        (126, joypad::RIGHT | joypad::DOWN), (680, joypad::DOWN), (682, 0),
    ]),
    // The game: Start on the title screen, Start on the course screen (Easy), Left to go
    // from Roocho to Golem and Start, then the stage. In the stage Up moves forward one step
    // a frame; the screenshot is 84 steps in, still in line with the start (Left/Right off).
    ("MonsterFarmJump.sfc", &[
        (800, joypad::START), (805, 0), (1000, joypad::START), (1005, 0),
        (1150, joypad::LEFT), (1153, 0), (1200, joypad::START), (1205, 0),
        (1301, joypad::UP), (1385, 0),
    ]),
];

/// Text typed on an X-Band keyboard plugged into port 2 (src/joypad.rs), to reach the
/// screen in the screenshot: (ROM name, frame typing starts, text). '\n' is the Enter key.
/// XBandKeyboard's screenshot shows the classic "quick brown fox" typing test: each line
/// in lower case and upper case, then every number and symbol key without and with shift.
/// The cursor starts on the line under the title, and the typed lines start one line
/// lower, so the tester pressed Enter first.
const KEYBOARD_TYPING: &[(&str, u64, &str)] = &[(
    "XBandKeyboard.sfc",
    60,
    "\nthe quick brown fox jumps\nover the lazy dog\n\nTHE QUICK BROWN FOX JUMPS\nOVER THE LAZY DOG\n\n\
     1234567890-=\n!@#$%^&*()_+\n\n`[];'\\,./\n~{}:\"|<>?\n\n",
)];

/// The X-Band keyboard's scancode for a character, and whether it needs shift (from the
/// scancode table in fullsnes).
fn xband_scancode(c: char) -> (u8, bool) {
    const KEYS: &[(char, char, u8)] = &[
        ('`', '~', 0x0e), ('1', '!', 0x16), ('2', '@', 0x1e), ('3', '#', 0x26), ('4', '$', 0x25),
        ('5', '%', 0x2e), ('6', '^', 0x36), ('7', '&', 0x3d), ('8', '*', 0x3e), ('9', '(', 0x46),
        ('0', ')', 0x45), ('-', '_', 0x4e), ('=', '+', 0x55), ('q', 'Q', 0x15), ('w', 'W', 0x1d),
        ('e', 'E', 0x24), ('r', 'R', 0x2d), ('t', 'T', 0x2c), ('y', 'Y', 0x35), ('u', 'U', 0x3c),
        ('i', 'I', 0x43), ('o', 'O', 0x44), ('p', 'P', 0x4d), ('[', '{', 0x54), (']', '}', 0x5b),
        ('\\', '|', 0x5d), ('a', 'A', 0x1c), ('s', 'S', 0x1b), ('d', 'D', 0x23), ('f', 'F', 0x2b),
        ('g', 'G', 0x34), ('h', 'H', 0x33), ('j', 'J', 0x3b), ('k', 'K', 0x42), ('l', 'L', 0x4b),
        (';', ':', 0x4c), ('\'', '"', 0x52), ('z', 'Z', 0x1a), ('x', 'X', 0x22), ('c', 'C', 0x21),
        ('v', 'V', 0x2a), ('b', 'B', 0x32), ('n', 'N', 0x31), ('m', 'M', 0x3a), (',', '<', 0x41),
        ('.', '>', 0x49), ('/', '?', 0x4a), (' ', ' ', 0x29), ('\n', '\n', 0x5a),
    ];
    let &(plain, _, code) = KEYS.iter().find(|k| k.0 == c || k.1 == c).unwrap_or_else(|| panic!("no X-Band key for {c:?}"));
    (code, plain != c)
}

/// What the keyboard sends while `text` is typed, one key going down or up per frame
/// (the demo reads the keyboard once a frame and only looks at the first code).
fn typing_events(text: &str) -> Vec<Vec<u8>> {
    const SHIFT: u8 = 0x12;
    let mut frames = Vec::new();
    for c in text.chars() {
        let (code, shift) = xband_scancode(c);
        if shift { frames.push(vec![SHIFT]); }
        frames.push(vec![code]);
        frames.push(vec![0xf0, code]);
        if shift { frames.push(vec![0xf0, SHIFT]); }
    }
    frames
}

/// Slow ones that need longer than MAX_FRAMES: (part of the path, frames).
const LONG_RUNS: &[(&str, u64)] = &[("/CPUTest/SPC700/", 3000), ("MonsterFarmJump.sfc", 1400), ("VIDEO15FPS15Col16Pal.sfc", 1800), ("RotZoom.sfc", 800)];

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
    // Steered with the controller or keyboard, MSU-1, and the .bmp screenshot
    "RotZoom.sfc", "WindowMultiHDMA.sfc", "InterlaceScroll.sfc", "MonsterFarmJump.sfc",
    "XBandKeyboard.sfc", "VIDEO15FPS15Col16Pal.sfc", "Perspective.sfc",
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
/// One "screenshot" (Mode7/Perspective) is really a Windows .bmp picture with a .png name.
/// This reads the plain kind: 24 bits a pixel, no squashing, rows stored bottom row first,
/// each row padded to a multiple of 4 bytes, colors in blue, green, red order.
fn read_bmp(path: &Path) -> Option<png::Image> {
    let b = std::fs::read(path).ok()?;
    let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    if b.len() < 54 || &b[..2] != b"BM" || u16::from_le_bytes([b[28], b[29]]) != 24 || u32_at(30) != 0 { return None; }
    let (start, width, height) = (u32_at(10) as usize, u32_at(18) as usize, u32_at(22) as i32);
    let (rows, top_down) = (height.unsigned_abs() as usize, height < 0);
    let stride = (width * 3 + 3) & !3;
    if b.len() < start + stride * rows { return None; }
    let mut rgb = Vec::with_capacity(width * rows * 3);
    for y in 0..rows {
        let row = if top_down { y } else { rows - 1 - y };
        for px in b[start + row * stride..][..width * 3].chunks(3) { rgb.extend_from_slice(&[px[2], px[1], px[0]]); }
    }
    Some(png::Image { width, height: rows, rgb })
}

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

/// The check for `BLANK_TOP_SCREENSHOTS`: `ours_lit_top` says if any frame we drew with
/// HDMA channel 2 on had a lit pixel in rows 0-21 (lines 1-11, two rows each when interlaced).
fn blank_top_proof(rom: &Path, reference: &png::Image, ours_lit_top: Option<bool>, hdma_to_inidisp: bool) -> Option<String> {
    if ours_lit_top != Some(false) || !hdma_to_inidisp || reference.height != 448 { return None; }
    // The table's first two entries: 12 lines with $80 (screen off), then 20 lines with $0F.
    let bytes = std::fs::read(rom).ok()?;
    if !bytes.windows(4).any(|w| w == [12, 0x80, 20, 0x0f]) { return None; }
    let lit = (0..22).map(|y| image_row(reference, y).chunks(3).filter(|p| p.iter().any(|&c| c > 7)).count()).sum::<usize>();
    (lit > 0).then(|| format!("the screenshot has {lit} lit pixels on lines 1-11, where this ROM's HDMA table keeps the screen off \
                               every frame (and nothing else writes $2100), so it's from an older build of the demo"))
}

/// The check for `MSU_VIDEO_NOT_IN_FILE`: Some(why) if no frame of the video in the .msu
/// file can be the screenshot.
fn msu_video_proof(rom: &Path, reference: &png::Image, tile_map: &str) -> Option<String> {
    const TILE_BYTES: usize = 896 * 32;
    let data = std::fs::read(rom.with_extension("msu")).ok()?;
    let map_text = std::fs::read_to_string(rom.parent()?.join(tile_map)).ok()?;
    let map: Vec<u16> = map_text.split('$').skip(1)
        .filter_map(|t| u16::from_str_radix(&t[..t.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(t.len())], 16).ok())
        .collect();
    if map.len() != 896 || (reference.width, reference.height) != (256, 224) { return None; }
    // The colors after each picture: 16 per palette the map uses.
    let palettes = map.iter().map(|m| (m >> 10) & 7).max()? as usize + 1;
    let frame_bytes = TILE_BYTES + palettes * 32;
    if data.len() % frame_bytes != 0 { return None; }
    let frames = data.len() / frame_bytes;
    // Give each screenshot color a small number.
    let mut ids = std::collections::HashMap::new();
    let shot: Vec<u8> = reference.rgb.chunks(3).map(|c| { let n = ids.len(); *ids.entry(c).or_insert(n) as u8 }).collect();
    if ids.len() > 256 { return None; }
    // Screen line y shows picture line y (the ROM scrolls its map to line up); allow a
    // couple of lines either way. Skip the top and bottom, which the ROM blanks.
    let mut best = (usize::MAX, 0);
    let mut counts = vec![0u32; 128 * 256];
    for f in 0..frames {
        let tiles = &data[f * frame_bytes..f * frame_bytes + TILE_BYTES];
        for shift in -2i32..=2 {
            counts.fill(0);
            for y in 8..200usize {
                let py = (y as i32 + shift) as usize;
                for x in 0..256usize {
                    let m = map[py / 8 * 32 + x / 8];
                    let t = &tiles[(m & 0x3ff) as usize * 32..][..32];
                    let (row, bit) = (py % 8, 7 - x % 8);
                    let planes = [t[row * 2], t[row * 2 + 1], t[16 + row * 2], t[16 + row * 2 + 1]];
                    let value = planes.iter().enumerate().fold(0, |v, (i, p)| v | ((p >> bit) & 1) << i) as usize;
                    // Pixel value 0 is see-through: the backdrop, color 0.
                    let slot = if value == 0 { 0 } else { ((m >> 10) & 7) as usize * 16 + value };
                    counts[slot * 256 + shot[y * 256 + x] as usize] += 1;
                }
            }
            let broken: u32 = counts.chunks(256).map(|c| c.iter().sum::<u32>() - c.iter().max().unwrap()).sum();
            best = best.min((broken as usize, f));
        }
    }
    (best.0 > 0).then(|| format!(
        "no frame of the {frames}-frame video in the .msu file can be the screenshot, whatever colors CGRAM holds: \
         the closest (frame {}) still has {} pixels where one tile color would have to show two screen colors",
        best.1, best.0))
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
    if SCROLLED_ART.iter().any(|n| name.ends_with(n)) { return run_scrolled_art(rom, name); }
    let Some(ref_path) = reference_for(rom) else {
        // (The ones left are music demos: they only make sound, and don't check anything
        // themselves, so there's no picture or answer to compare.)
        return Outcome { name, status: "SKIP", detail: "no reference screenshot (a music demo that doesn't check itself)".into() };
    };
    let reference = match png::read_png(&ref_path).or_else(|e| read_bmp(&ref_path).ok_or(e)) {
        Ok(img) => img,
        Err(e) => return Outcome { name, status: "FAIL", detail: format!("can't read the screenshot: {e}") },
    };
    let cart = match Cart::load(rom) {
        Ok(c) => c,
        Err(e) => return Outcome { name, status: "FAIL", detail: format!("can't load: {e}") },
    };
    let mut snes = Snes::new(cart);
    let hold = HOLD_BUTTONS.iter().find(|(n, _)| name.ends_with(n)).map_or(0, |&(_, b)| b);
    snes.bus.joy.buttons[0] = hold;
    let typing = KEYBOARD_TYPING.iter().find(|(n, ..)| name.ends_with(n)).map(|&(_, start, text)| (start, typing_events(text)));
    if typing.is_some() { snes.bus.joy.xband_keyboard = Some(joypad::XbandKeyboard::new()); }
    let script: &[(u64, u16)] = BUTTON_SCRIPTS.iter().find(|(n, _)| name.ends_with(n)).map_or(&[], |(_, s)| s);
    let reset_at = PRESS_RESET.iter().find(|(n, _)| name.ends_with(n)).map(|&(_, f)| f);
    let mut best = (usize::MAX, 1, 0);
    // (For EARLY_SCREEN_SCREENSHOTS: did channel 1's general DMA ever move its address?)
    let watch_ch1 = EARLY_SCREEN_SCREENSHOTS.iter().any(|n| name.ends_with(n));
    let (mut ch1_addr, mut ch1_moved) = (None, false);
    // (For BLANK_TOP_SCREENSHOTS: was any frame drawn with HDMA channel 2 on lit at the top?)
    let watch_top = BLANK_TOP_SCREENSHOTS.iter().any(|n| name.ends_with(n));
    let (mut top_lit, mut hdma_to_inidisp) = (None, true);
    let mut last_image = None;
    let max_frames = LONG_RUNS.iter().find(|(p, _)| slashed.contains(p)).map_or(MAX_FRAMES, |&(_, f)| f);
    for frame in 1..=max_frames {
        if reset_at == Some(frame) { snes.reset(); }
        if let Some(&(_, b)) = script.iter().find(|(f, _)| *f == frame) { snes.bus.joy.buttons[0] = b; }
        if let Some((start, events)) = &typing
            && let Some(codes) = frame.checked_sub(*start).and_then(|i| events.get(i as usize))
            && let Some(kb) = &mut snes.bus.joy.xband_keyboard {
            kb.type_codes(codes);
        }
        snes.run_frame();
        if watch_ch1 && snes.bus.hdma_enable & 2 != 0 {
            let a = snes.bus.dma[1].a_addr;
            if *ch1_addr.get_or_insert(a) != a { ch1_moved = true; }
        }
        let (w, h) = snes.bus.ppu.frame_size();
        let img = png::Image { width: w, height: h, rgb: snes.bus.ppu.frame_rgb() };
        if watch_top && snes.bus.hdma_enable & 4 != 0 {
            hdma_to_inidisp &= snes.bus.dma[2].b_addr == 0;
            let lit = (0..22).any(|y| image_row(&img, y).iter().any(|&c| c != 0));
            *top_lit.get_or_insert(false) |= lit;
        }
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
    } else if let Some(why) = MSU_VIDEO_NOT_IN_FILE.iter().find(|(n, _)| name.ends_with(n)).and_then(|(_, map)| msu_video_proof(rom, &reference, map)) {
        Outcome { name, status: "SKIP", detail: why }
    } else if let Some(why) = watch_top.then(|| blank_top_proof(rom, &reference, top_lit, hdma_to_inidisp)).flatten() {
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

/// See `SCROLLED_ART`.
fn run_scrolled_art(rom: &Path, name: String) -> Outcome {
    let art = match png::read_png(&rom.parent().unwrap().join("GFX/BG.png")) {
        Ok(img) => img,
        Err(e) => return Outcome { name, status: "FAIL", detail: format!("can't read GFX/BG.png: {e}") },
    };
    let mut snes = Snes::new(Cart::load(rom).unwrap());
    let (mut first, mut matched) = (None, 0);
    for frame in 1..=MAX_FRAMES {
        snes.run_frame();
        let (w, h) = snes.bus.ppu.frame_size();
        let ours = png::Image { width: w, height: h, rgb: snes.bus.ppu.frame_rgb() };
        // The scroll the frame was drawn with (the demo changes it during vertical blank,
        // after this). The first line on screen is BG line 1 + the vertical scroll.
        let (sx, sy) = ((snes.bus.ppu.bg[0].hofs & 0x3ff) as usize, (snes.bus.ppu.bg[0].vofs & 0x3ff) as usize + 1);
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let at = ((y + sy) % art.height * art.width + (x + sx) % art.width) * 3;
                rgb.extend_from_slice(&art.rgb[at..at + 3]);
            }
        }
        let expected = png::Image { width: w, height: h, rgb };
        let (diff, _) = count_differences(&ours, &expected);
        if diff == 0 {
            first.get_or_insert(frame);
            matched += 1;
        } else if let Some(f) = first {
            return Outcome { name, status: "FAIL", detail: format!("matched GFX/BG.png from frame {f}, then {diff} pixels differ at frame {frame}") };
        }
    }
    match first {
        Some(f) => Outcome { name, status: "PASS", detail: format!("every frame from {f} on ({matched}) matches GFX/BG.png at its scroll") },
        None => Outcome { name, status: "FAIL", detail: "never matched GFX/BG.png at its scroll".into() },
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
    // Every ROM must match (a SKIP is only for a screenshot proven wrong, or no screenshot).
    let failed: Vec<&str> = results.iter().filter(|r| r.status == "FAIL").map(|r| r.name.as_str()).collect();
    assert!(failed.is_empty(), "these don't match: {failed:?}");
}
