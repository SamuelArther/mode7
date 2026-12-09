//! The `mode7` command line program.
//!
//!     mode7 play <rom.sfc>            play a game in a window (see src/frontend/)
//!     mode7  (or mode7 play)          pick a game from your games folder, then play it
//!     mode7 romdir [folder]           show (or change) where your games are
//!     mode7 <rom.sfc>                 show what's in the cartridge header
//!     mode7 <rom.sfc> -n 1000         ...then run 1000 CPU instructions
//!     mode7 <rom.sfc> -n 1000 --trace ...printing each instruction as it runs
//!     mode7 <rom.sfc> --frames 60 --dump out.png   run 60 frames, save the last picture
//!                                                  (.png or .ppm)
//!     mode7 <rom.sfc> --frames 600 --wav out.wav   ...and save the sound it made
//!     mode7 --spc song.spc --wav out.wav [--seconds 30]   play an .spc sound snapshot
//!     mode7 --ipl spc700.bin [...]    use your own dump of the SPC700 boot ROM (64 bytes):
//!                                     it's copied to the firmware folder once, then used
//!                                     with no flag (without one, Mode7 uses its own)

mod frontend;

use mode7::cart::Cart;
use mode7::disasm;
use mode7::snes::Snes;
use std::path::{Path, PathBuf};

fn usage() -> ! {
    eprintln!("Mode7 {} beta: a from-scratch SNES emulator, part of fROM0", env!("CARGO_PKG_VERSION"));
    eprintln!("© fROM0, Samuel Arther 2026");
    eprintln!();
    eprintln!("usage: mode7 play <rom.sfc|rom.smc>   (play it in a window)");
    eprintln!("       mode7                         (pick a game from your games folder and play it)");
    eprintln!("       mode7 romdir [folder]         (show or change where your games are)");
    eprintln!("       mode7 <rom.sfc|rom.smc> [-n INSTRUCTIONS] [--trace] [--frames N] [--dump out.png|out.ppm] [--wav out.wav]");
    eprintln!("       mode7 --spc song.spc --wav out.wav [--seconds N]");
    eprintln!("       mode7 --ipl FILE [...]              (use your own 64-byte SPC700 boot ROM dump: it's");
    eprintln!("                                         copied to the firmware folder once, then used with no flag)");
    std::process::exit(2);
}

fn main() {
    // `mode7 play game.sfc` opens a window and plays the game; everything else is the
    // command line tools below.
    let mut all: Vec<String> = std::env::args().collect();
    if let Some(i) = all.iter().position(|a| a == "--ipl") {
        let Some(file) = all.get(i + 1).cloned() else { usage() };
        all.drain(i..=i + 1);
        import_boot_rom(Path::new(&file));
        if all.len() == 1 { return; } // just `mode7 --ipl FILE`: only the import
    }
    match all.get(1).map(|s| s.as_str()) {
        Some("play") => return frontend::play(&all[2..]),
        Some("romdir") => return frontend::romdir_command(&all[2..]),
        None => return frontend::play(&[]), // just `mode7`: pick a game and play it
        _ => {}
    }
    let mut rom_path = None;
    let mut instructions: u64 = 0;
    let mut trace = false;
    let mut frames: u64 = 0;
    let mut dump: Option<PathBuf> = None;
    let mut wav: Option<PathBuf> = None;
    let mut spc: Option<PathBuf> = None;
    let mut seconds: Option<f64> = None;
    let mut args = all.into_iter().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-n" => instructions = args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage()),
            "--trace" | "-t" => trace = true,
            "--frames" | "-f" => frames = args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage()),
            "--dump" | "-d" => dump = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--wav" => wav = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--spc" => spc = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--seconds" | "-s" => seconds = Some(args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage())),
            "-h" | "--help" => usage(),
            _ if rom_path.is_none() => rom_path = Some(PathBuf::from(arg)),
            _ => usage(),
        }
    }
    if let Some(spc) = spc {
        play_spc(&spc, seconds, wav);
        return;
    }
    let Some(rom_path) = rom_path else { usage() };

    let cart = match Cart::load(&rom_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    print_header(&cart);
    for w in &cart.warnings { eprintln!("warning: {w}"); }
    if frames > 0 {
        run_frames(cart, frames, dump, wav);
        return;
    }
    if instructions == 0 { return; }

    let mut snes = Snes::new(cart);
    println!();
    for _ in 0..instructions {
        if trace { println!("{}", trace_line(&snes)); }
        snes.step();
    }
    let cpu = &snes.cpu;
    println!(
        "ran {instructions} instructions, {} master cycles ({:.3} ms of SNES time). now at {:02X}:{:04X}{}",
        snes.bus.master_clock,
        snes.bus.master_clock as f64 / 21_477.272,
        cpu.pbr, cpu.pc,
        if cpu.stopped { " (stopped)" } else if cpu.waiting { " (waiting for an interrupt)" } else { "" },
    );
    if let Some(path) = wav { save_wav(&path, &snes.take_samples()); }
}

/// `--ipl FILE`: check a boot ROM dump and keep a copy in the firmware folder, where
/// every console made after this finds it (see `mode7::apu::keep_a_copy`).
fn import_boot_rom(file: &Path) {
    let dir = mode7::cart::firmware_dir();
    match mode7::apu::keep_a_copy(file, &dir) {
        Ok(Some(copy)) => {
            eprintln!("Saved your boot ROM to {}, so it keeps working even if you delete the original", copy.display())
        }
        Ok(None) => eprintln!("Your boot ROM is already saved at {}", dir.join("spc700.rom").display()),
        Err(e) => {
            eprintln!("{e}. Not copied.");
            std::process::exit(1);
        }
    }
}

/// Run whole frames with no window (handy for checking the picture), then save the last one.
fn run_frames(cart: Cart, frames: u64, dump: Option<PathBuf>, wav: Option<PathBuf>) {
    let mut snes = Snes::new(cart);
    let started = std::time::Instant::now();
    // MODE7_DUMP_DIR=folder saves every frame as frame_00000.png ... (for making videos)
    let every = std::env::var_os("MODE7_DUMP_DIR").map(PathBuf::from);
    for n in 0..frames {
        snes.run_frame();
        if let Some(dir) = &every {
            let (w, h) = snes.bus.ppu.frame_size();
            let _ = mode7::png::write_image(&dir.join(format!("frame_{n:05}.png")), w, h, &snes.bus.ppu.frame_rgb());
        }
    }
    let secs = started.elapsed().as_secs_f64();
    println!(
        "
ran {frames} frames in {secs:.2} s ({:.1} frames per second). now at {:02X}:{:04X}",
        frames as f64 / secs, snes.cpu.pbr, snes.cpu.pc,
    );
    if let Some(path) = dump {
        let (w, h) = snes.bus.ppu.frame_size();
        let rgb = snes.bus.ppu.frame_rgb();
        match mode7::png::write_image(&path, w, h, &rgb) {
            Ok(()) => println!("saved the last frame ({w}x{h}) to {}", path.display()),
            Err(e) => {
                eprintln!("couldn't save {}: {e}", path.display());
                std::process::exit(1);
            }
        }
    }
    if let Some(path) = wav { save_wav(&path, &snes.take_samples()); }
}

/// Save stereo 32 kHz sound from the DSP as a .wav file.
fn save_wav(path: &std::path::Path, samples: &[i16]) {
    match mode7::wav::write_wav(path, samples, 2, 32000) {
        Ok(()) => println!("saved {:.2} s of sound to {}", samples.len() as f64 / 64000.0, path.display()),
        Err(e) => {
            eprintln!("couldn't save {}: {e}", path.display());
            std::process::exit(1);
        }
    }
}

/// Play an .spc file (a snapshot of the sound computer) for a while, and save what it plays.
fn play_spc(path: &std::path::Path, seconds: Option<f64>, wav: Option<PathBuf>) {
    let data = std::fs::read(path).unwrap_or_else(|e| {
        eprintln!("couldn't read {}: {e}", path.display());
        std::process::exit(1);
    });
    let mut apu = mode7::apu::Apu::from_spc(&data).unwrap_or_else(|e| {
        eprintln!("{}: {e}", path.display());
        std::process::exit(1);
    });
    let info = mode7::apu::spc_info(&data);
    for (label, text) in [("song", &info.song), ("game", &info.game), ("artist", &info.artist)] {
        if !text.is_empty() { println!("{label}:{}{text}", " ".repeat(8 - label.len())); }
    }
    // Play as long as asked, or as long as the file says, or 30 seconds.
    let seconds = seconds.unwrap_or(if info.seconds > 0 { info.seconds as f64 } else { 30.0 });
    let started = std::time::Instant::now();
    apu.run_cycles((seconds * 1_024_000.0) as u64);
    let samples = apu.take_samples();
    println!(
        "played {seconds} s in {:.2} s. SPC700 at ${:04X}{}",
        started.elapsed().as_secs_f64(), apu.cpu.pc, if apu.cpu.halted { " (halted)" } else { "" },
    );
    let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    println!("loudest sample: {peak} of 32768");
    if let Some(path) = wav { save_wav(&path, &samples); }
}

fn print_header(cart: &Cart) {
    let h = &cart.header;
    let kb = |bytes: usize| bytes / 1024;
    println!("title:     {}", h.title);
    println!("map mode:  {} (header byte ${:02X}){}", cart.map, h.map_byte, if h.fast_rom() { ", FastROM" } else { "" });
    println!("cart type: ${:02X}", h.cart_type);
    println!(
        "ROM:       {} KB in the file, header says {} KB{}",
        kb(cart.rom.len()),
        if h.rom_size_byte < 16 { 1usize << h.rom_size_byte } else { 0 },
        if cart.had_copier_header { " (512-byte copier header removed)" } else { "" },
    );
    println!("save RAM:  {} KB", kb(h.sram_bytes()));
    println!("region:    {} (${:02X}, {})", h.region_name(), h.region, if h.is_pal() { "PAL 50 Hz" } else { "NTSC 60 Hz" });
    println!("version:   1.{}", h.version);
    println!(
        "checksum:  ${:04X} (complement ${:04X}) {}",
        h.checksum, h.complement,
        if cart.checksum_ok() { "OK" } else { "DOESN'T MATCH the ROM" },
    );
    println!("reset:     $00:{:04X}", h.reset_vector);
}

/// One line of trace: where we are, the instruction, then all the registers.
fn trace_line(snes: &Snes) -> String {
    let cpu = &snes.cpu;
    let at = cpu.pc_addr();
    let peek = |i: u32| snes.bus.peek((at & 0xff_0000) | ((at + i) & 0xffff));
    let opcode = peek(0);
    let len = disasm::length(opcode, cpu.m8(), cpu.x8());
    let bytes: Vec<u8> = (0..len as u32).map(peek).collect();
    let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02X}")).collect();
    let flags: String = "NVMXDIZC"
        .chars()
        .enumerate()
        .map(|(i, c)| if cpu.p & (0x80 >> i) != 0 { c } else { c.to_ascii_lowercase() })
        .collect();
    format!(
        "{:02X}:{:04X}  {:<12} {:<16} A:{:04X} X:{:04X} Y:{:04X} S:{:04X} D:{:04X} DB:{:02X} P:{} {} cyc:{}",
        cpu.pbr, cpu.pc, hex.join(" "),
        disasm::disassemble(&bytes, cpu.pc, cpu.m8(), cpu.x8()),
        cpu.a, cpu.x, cpu.y, cpu.s, cpu.d, cpu.dbr, flags,
        if cpu.e { "E" } else { "N" },
        snes.bus.master_clock,
    )
}
