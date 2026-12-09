//! The `mode7` command line program.
//!
//!     mode7 <rom.sfc>                 show what's in the cartridge header
//!     mode7 <rom.sfc> -n 1000         ...then run 1000 CPU instructions
//!     mode7 <rom.sfc> -n 1000 --trace ...printing each instruction as it runs
//!     mode7 <rom.sfc> --frames 60 --dump out.png   run 60 frames, save the last picture
//!                                                  (.png or .ppm)

use mode7::cart::Cart;
use mode7::disasm;
use mode7::snes::Snes;
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!("usage: mode7 <rom.sfc|rom.smc> [-n INSTRUCTIONS] [--trace] [--frames N] [--dump out.png|out.ppm]");
    std::process::exit(2);
}

fn main() {
    let mut rom_path = None;
    let mut instructions: u64 = 0;
    let mut trace = false;
    let mut frames: u64 = 0;
    let mut dump: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-n" => instructions = args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage()),
            "--trace" | "-t" => trace = true,
            "--frames" | "-f" => frames = args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage()),
            "--dump" | "-d" => dump = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "-h" | "--help" => usage(),
            _ if rom_path.is_none() => rom_path = Some(PathBuf::from(arg)),
            _ => usage(),
        }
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
    if frames > 0 {
        run_frames(cart, frames, dump);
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
}

/// Run whole frames with no window (handy for checking the picture), then save the last one.
fn run_frames(cart: Cart, frames: u64, dump: Option<PathBuf>) {
    let mut snes = Snes::new(cart);
    let started = std::time::Instant::now();
    for _ in 0..frames {
        snes.run_frame();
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
