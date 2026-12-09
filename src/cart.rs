//! The game cartridge: loading a ROM file, reading its header, and working out
//! how its chips are wired into the SNES address space.
//!
//! Every SNES game has a small "internal header" near the end of its first bank that
//! tells the console's makers (and us) the game's title, size, and wiring. The trouble is
//! that where that header lives depends on the wiring, which is what we're trying to find
//! out! So we look in every place it could be and score how believable each one looks.
//!
//! The three wirings handled here:
//! - LoROM: the ROM shows up in 32 KB pieces at $8000-$FFFF of each bank. Header at file offset $7FC0.
//! - HiROM: the ROM shows up in full 64 KB banks. Header at $FFC0.
//! - ExHiROM: HiROM stretched past 4 MB (Tales of Phantasia, Star Ocean). Header at $40FFC0.
//!
//! Some cartridges also have an extra chip inside (a "coprocessor") that helps the SNES out.
//! The header's cartridge type byte says which one; see `Chip`.

use std::fmt;
use crate::sa1::{self, Sa1};
use crate::superfx::{self, SuperFx};
use crate::upd7725::Upd7725;
use crate::cx4::Cx4;
use crate::st018::St018;
use crate::msu1::Msu1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MapMode {
    LoRom,
    HiRom,
    ExHiRom,
}

impl MapMode {
    /// Where this wiring's header sits in the ROM file.
    fn header_offset(self) -> usize {
        match self {
            MapMode::LoRom => 0x7fc0,
            MapMode::HiRom => 0xffc0,
            MapMode::ExHiRom => 0x40ffc0,
        }
    }
}

impl fmt::Display for MapMode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            MapMode::LoRom => "LoROM",
            MapMode::HiRom => "HiROM",
            MapMode::ExHiRom => "ExHiROM",
        })
    }
}

/// The internal header, decoded. Offsets are from the start of the header ($xxC0).
#[derive(Clone, Debug)]
pub struct Header {
    /// $C0-$D4: the game's name, 21 characters of plain text.
    pub title: String,
    /// $D5: the wiring byte. Bit 4 = FastROM; low bits = LoROM (0), HiROM (1), ExHiROM (5).
    pub map_byte: u8,
    /// $D6: what's in the cartridge: just ROM, ROM+RAM, ROM+RAM+battery, extra chips...
    pub cart_type: u8,
    /// $D7: ROM size is 1 KB << this.
    pub rom_size_byte: u8,
    /// $D8: save RAM size is 1 KB << this (0 = no save RAM).
    pub sram_size_byte: u8,
    /// $D9: which country the game was made for.
    pub region: u8,
    /// $DB: version number (0 = first release, 1 = "1.1"...).
    pub version: u8,
    /// $DC-$DD: checksum complement (should be checksum XOR $FFFF).
    pub complement: u16,
    /// $DE-$DF: the sum of every byte in the ROM.
    pub checksum: u16,
    /// The emulation-mode reset vector: where the game's code starts.
    pub reset_vector: u16,
}

impl Header {
    fn read(rom: &[u8], at: usize) -> Header {
        let b = |i: usize| *rom.get(at + i).unwrap_or(&0);
        let word = |i: usize| b(i) as u16 | (b(i + 1) as u16) << 8;
        let title: String = (0..21)
            .map(|i| b(i))
            .map(|c| if (0x20..0x7f).contains(&c) { c as char } else { ' ' })
            .collect();
        Header {
            title: title.trim_end().to_string(),
            map_byte: b(0x15),
            cart_type: b(0x16),
            rom_size_byte: b(0x17),
            sram_size_byte: b(0x18),
            region: b(0x19),
            version: b(0x1b),
            complement: word(0x1c),
            checksum: word(0x1e),
            reset_vector: word(0x3c),
        }
    }

    /// True if the game wants FastROM speed (the game still has to turn it on with MEMSEL).
    pub fn fast_rom(&self) -> bool { self.map_byte & 0x10 != 0 }

    /// Size of the save RAM in bytes, as the header says.
    pub fn sram_bytes(&self) -> usize {
        if self.sram_size_byte == 0 || self.sram_size_byte > 0x0c { 0 } else { 1024 << self.sram_size_byte }
    }

    /// The region as words. (Japan and a few others run at 60 Hz NTSC; Europe at 50 Hz PAL.)
    pub fn region_name(&self) -> &'static str {
        match self.region {
            0x00 => "Japan",
            0x01 => "USA / Canada",
            0x02 => "Europe",
            0x03 => "Sweden / Scandinavia",
            0x04 => "Finland",
            0x05 => "Denmark",
            0x06 => "France",
            0x07 => "Netherlands",
            0x08 => "Spain",
            0x09 => "Germany",
            0x0a => "Italy",
            0x0b => "China",
            0x0c => "Indonesia",
            0x0d => "Korea",
            0x0e => "International",
            0x0f => "Canada",
            0x10 => "Brazil",
            0x11 => "Australia",
            _ => "Unknown",
        }
    }

    /// PAL (50 Hz) consoles: Europe and friends.
    pub fn is_pal(&self) -> bool {
        matches!(self.region, 0x02..=0x0a | 0x0c | 0x11)
    }
}

/// How believable it is that a real header lives at this spot. Higher = more believable.
fn score_header(rom: &[u8], mode: MapMode) -> i32 {
    let at = mode.header_offset();
    if rom.len() < at + 0x40 { return i32::MIN; }
    let h = Header::read(rom, at);
    let mut score = 0;

    // The checksum and its complement always add up to $FFFF in a real header.
    if h.checksum.wrapping_add(h.complement) == 0xffff { score += 4; }
    if h.checksum == checksum(rom) { score += 4; }

    // The wiring byte should agree with where we found the header.
    let wiring = h.map_byte & 0x0f;
    let agrees = match mode {
        MapMode::LoRom => matches!(wiring, 0x0 | 0x2 | 0x3),
        MapMode::HiRom => wiring == 0x1 || wiring == 0xa,
        MapMode::ExHiRom => wiring == 0x5,
    };
    if agrees { score += 3; }
    if h.map_byte & 0xe0 == 0x20 { score += 1; }

    // The game must start somewhere in the ROM half of bank 0 ($8000-$FFFF).
    if h.reset_vector < 0x8000 { score -= 8; } else { score += 2; }

    // Look at the first instruction the game would run. Real games usually start
    // with SEI, CLC, SEP, REP, a jump... and never with BRK or a $FF byte.
    let first_op = mode_rom_offset(mode, rom.len(), 0x00, h.reset_vector).and_then(|o| rom.get(o)).copied();
    match first_op {
        Some(0x78 | 0x18 | 0x38 | 0xc2 | 0xe2 | 0x4c | 0x5c | 0x9c | 0xa9 | 0xad | 0x20 | 0x22 | 0xfb) => score += 2,
        Some(0x00 | 0x02 | 0xdb | 0x42 | 0xff) => score -= 4,
        _ => {}
    }

    // Sensible sizes and a readable title.
    if (0x07..=0x0d).contains(&h.rom_size_byte) { score += 1; }
    if h.sram_size_byte <= 0x08 { score += 1; }
    let title_bytes = &rom[at..at + 21];
    if title_bytes.iter().all(|&c| (0x20..0x7f).contains(&c)) { score += 1; }
    score
}

/// Add up every byte of the ROM the way the header's checksum does. If the ROM isn't a
/// power-of-two size (like 3 MB = 2 MB + 1 MB chips), the smaller leftover part gets
/// counted over again to fill out the size, just like it mirrors on real hardware.
pub fn checksum(rom: &[u8]) -> u16 {
    if rom.is_empty() { return 0; }
    let full = rom.len().next_power_of_two();
    let mut sum: u32 = 0;
    for i in 0..full {
        sum = sum.wrapping_add(rom[mirror(i, rom.len())] as u32);
    }
    sum as u16
}

/// Real cartridges are built from power-of-two sized chips. If a ROM is, say, 3 MB
/// (a 2 MB chip and a 1 MB chip), then reads past the end of the smaller chip
/// wrap around ("mirror") inside that chip. This turns any offset into a real one.
pub fn mirror(offset: usize, size: usize) -> usize {
    if size == 0 { return 0; }
    let mut offset = offset;
    let mut size = size;
    let mut base = 0;
    loop {
        let span = size.next_power_of_two();
        offset %= span;
        if size == span || offset < span / 2 {
            return base + offset;
        }
        // We're past the first (bigger) chip: move on to the next chip.
        offset -= span / 2;
        base += span / 2;
        size -= span / 2;
    }
}

/// Where a CPU address lands in the ROM file for a given wiring (None = not ROM).
/// Used for the header check before the cart is fully built.
fn mode_rom_offset(mode: MapMode, rom_len: usize, bank: u8, addr: u16) -> Option<usize> {
    let bank = bank as usize;
    let addr = addr as usize;
    let raw = match mode {
        MapMode::LoRom => {
            // banks $40-$7D and $C0-$FF also show ROM at $0000-$7FFF on big LoROM games,
            // except $70-$7D, $F0-$FF where save RAM lives.
            if addr >= 0x8000 || (bank & 0x7f >= 0x40 && bank & 0x7f < 0x70) {
                ((bank & 0x7f) << 15) | (addr & 0x7fff)
            } else {
                return None;
            }
        }
        MapMode::HiRom => {
            if addr >= 0x8000 || bank & 0x7f >= 0x40 {
                ((bank & 0x3f) << 16) | addr
            } else {
                return None;
            }
        }
        MapMode::ExHiRom => {
            if addr >= 0x8000 || bank & 0x7f >= 0x40 {
                // Banks $80-$FF are the first 4 MB; banks $00-$7D are the rest.
                let upper = if bank & 0x80 != 0 { 0 } else { 0x40_0000 };
                upper | ((bank & 0x3f) << 16) | addr
            } else {
                return None;
            }
        }
    };
    Some(mirror(raw, rom_len))
}

/// An extra chip inside the cartridge.
pub enum Chip {
    None,
    /// The Super FX / GSU (Star Fox, Stunt Race FX, Vortex, Dirt Trax FX, Doom,
    /// Yoshi's Island, Winter Gold). Its RAM is the cartridge's `sram`.
    SuperFx(Box<SuperFx>),
    /// A DSP-1/2/3/4 (Pilotwings, Super Mario Kart, Dungeon Master, SD Gundam GX, Top Gear
    /// 3000...): a NEC uPD77C25 running Nintendo's firmware, and where its ports sit.
    Dsp(Box<Upd7725>, DspPorts),
    /// Seta's ST010 (F1 Race of Champions) or ST011 (Hayazashi Nidan Morita Shogi): a NEC
    /// uPD96050 running Seta's firmware. Its ports are at $60-$67:0000/0001 and its 4 KB
    /// of battery-backed RAM at $68-$6F:0000-0FFF. The cartridge's `sram` is a copy of that
    /// RAM for the battery save (see `sync_battery`).
    St01x(Box<Upd7725>),
    /// Capcom's CX4 (Mega Man X2 and X3). Its registers and RAM are at $6000-$7FFF.
    Cx4(Box<Cx4>),
    /// Seta's ST018 (Hayazashi Nidan Morita Shogi 2): an ARM CPU. Its ports are at $3800-$3804.
    St018(Box<St018>),
    /// The SA-1 (Super Mario RPG, Kirby Super Star, Kirby's Dream Land 3, PGA Tour 96,
    /// Marvelous...): a second, faster 65816. Its BW-RAM is the cartridge's `sram`.
    Sa1(Box<Sa1>),
}

/// How long one SNES CPU access to the cartridge lasts (slow ROM speed), in master clocks.
/// While it's going on, the SA-1 has to wait if it wants the same memory.
const SNES_ACCESS: u64 = 8;

/// Where the DSP's two ports (DR = data, SR = status) show up for the SNES.
#[derive(Clone, Copy, Debug)]
pub struct DspPorts {
    /// Banks (bank & $7F) from `first_bank` to `last_bank`...
    first_bank: u8,
    last_bank: u8,
    /// ...addresses from `first_addr` to `last_addr`.
    first_addr: u16,
    last_addr: u16,
    /// The address bit that picks SR instead of DR.
    status_bit: u16,
}

impl DspPorts {
    /// Some(true) = SR, Some(false) = DR, None = not the DSP.
    fn port(&self, bank: u8, addr: u16) -> Option<bool> {
        let b = bank & 0x7f;
        if b < self.first_bank || b > self.last_bank || addr < self.first_addr || addr > self.last_addr {
            return None;
        }
        Some(addr & self.status_bit != 0)
    }
}

/// Where the DSP firmware files live: $MODE7_FIRMWARE_DIR, or ~/.mode7/firmware.
pub fn firmware_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("MODE7_FIRMWARE_DIR") { return dir.into(); }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default();
    std::path::PathBuf::from(home).join(".mode7").join("firmware")
}

/// Which firmware files a DSP game can use, best first. The header doesn't say which DSP
/// a game has, so the few games with the rarer ones are known by their titles.
fn dsp_firmware_names(title: &str) -> &'static [&'static str] {
    let t = title.to_uppercase();
    if t.contains("DUNGEON MASTER") {
        &["dsp2.rom"]
    } else if t.contains("TOP GEAR 3000") || t.contains("PLANETS CHAMP") {
        &["dsp4.rom"]
    } else if t.starts_with("SD") && t.ends_with("GX") {
        &["dsp3.rom"] // SD Gundam GX (the middle of its title is in Japanese letters)
    } else if t.contains("PILOTWINGS") {
        &["dsp1.rom", "dsp1b.rom"] // made with the first DSP-1 (and its known glitch)
    } else {
        &["dsp1b.rom", "dsp1.rom"]
    }
}

/// Which chip the header asks for. The cartridge type byte ($FFD6) has the chip in its top
/// 4 bits when the bottom 4 bits are 3 or more ($x3-$xA = "ROM + chip + ...").
fn chip_kind(header: &Header) -> Option<&'static str> {
    if header.cart_type & 0x0f < 3 { return None; }
    match header.cart_type >> 4 {
        0x0 if header.cart_type <= 0x06 => Some("DSP"),
        0x1 => Some("Super FX"),
        0x3 => Some("SA-1"),
        _ => None,
    }
}

pub struct Cart {
    pub rom: Vec<u8>,
    /// Battery-backed save RAM (empty if the game has none). For a Super FX game this is
    /// the Game Pak RAM the chip draws into.
    pub sram: Vec<u8>,
    pub map: MapMode,
    pub header: Header,
    /// True if the file had a 512-byte "copier header" in front (we throw it away).
    pub had_copier_header: bool,
    /// The extra chip, if there is one.
    pub chip: Chip,
    /// Things the player should know about how the cartridge was loaded (like "using the
    /// wrong DSP firmware because the right one is missing"). The frontend prints them.
    pub warnings: Vec<String>,
    /// The MSU-1 (src/msu1.rs), if the game came with its data file. It can sit next to
    /// any other chip.
    pub msu1: Option<Box<Msu1>>,
}

impl Cart {
    /// Build a cartridge from the bytes of a .sfc or .smc file.
    pub fn from_bytes(mut data: Vec<u8>) -> Result<Cart, String> {
        // Old copier devices added 512 bytes of their own in front. Real ROMs are a
        // whole number of kilobytes, so a leftover 512 means the junk is there.
        let had_copier_header = data.len() % 1024 == 512;
        if had_copier_header { data.drain(..512); }
        if data.len() < 0x8000 {
            return Err(format!("too small to be a SNES game ({} bytes)", data.len()));
        }

        let mut best = MapMode::LoRom;
        let mut best_score = i32::MIN;
        for mode in [MapMode::LoRom, MapMode::HiRom, MapMode::ExHiRom] {
            // ExHiROM only makes sense for games bigger than 4 MB.
            if mode == MapMode::ExHiRom && data.len() <= 0x40_0000 { continue; }
            let s = score_header(&data, mode);
            if s > best_score {
                best_score = s;
                best = mode;
            }
        }
        let header = Header::read(&data, best.header_offset());
        let mut sram = vec![0xff; header.sram_bytes()];
        let mut chip = Chip::None;
        let mut warnings = Vec::new();
        if chip_kind(&header) == Some("Super FX") && best == MapMode::LoRom {
            // The RAM size is in the "extended header" just before the normal one ($FFBD).
            // Star Fox doesn't have one; it has 32 KB.
            let ext = data[best.header_offset() - 3];
            let bytes = if (1..=7).contains(&ext) { 1024 << ext } else { 0x8000 };
            sram = vec![0; bytes];
            // Games bigger than 1 MB use the GSU-2 (version 4); the rest the first chips.
            let version = if data.len() > 0x10_0000 { 4 } else { 1 };
            chip = Chip::SuperFx(Box::new(SuperFx::new(version)));
        }
        if chip_kind(&header) == Some("DSP") {
            // Ideally the 8 KB firmware is stuck onto the end of the game's file.
            let appended = data.len() % 0x8000 == 0x2000;
            let firmware = if appended {
                data.split_off(data.len() - 0x2000)
            } else {
                let names = dsp_firmware_names(&header.title);
                let dir = firmware_dir();
                let found = names.iter().find_map(|n| std::fs::read(dir.join(n)).ok().map(|f| (*n, f)));
                let Some((name, firmware)) = found else {
                    return Err(format!(
                        "this game uses a DSP chip, and the chip's program (firmware) isn't included with Mode7 \
                         because it belongs to Nintendo. Put a copy of {} in {}",
                        names[0],
                        dir.display()
                    ));
                };
                if name != names[0] {
                    // A stand-in from the same chip family works, but not exactly like the
                    // real chip (Pilotwings' DSP-1 rounds differently from the DSP-1B).
                    warnings.push(format!(
                        "this game was made with {} but it isn't in {}, so {name} is standing in (it may act a little differently)",
                        names[0],
                        dir.display()
                    ));
                }
                firmware
            };
            let mut dsp = Upd7725::from_firmware(&firmware)?;
            if header.is_pal() { dsp.master_hz = 21_281_370; }
            let ports = match best {
                MapMode::LoRom if data.len() > 0x10_0000 => DspPorts {
                    first_bank: 0x60, last_bank: 0x6f, first_addr: 0x0000, last_addr: 0x7fff, status_bit: 0x4000,
                },
                MapMode::LoRom => DspPorts {
                    // With save RAM (DSP-2, DSP-3) the ports start at bank $20.
                    first_bank: if sram.is_empty() { 0x30 } else { 0x20 },
                    last_bank: 0x3f, first_addr: 0x8000, last_addr: 0xffff, status_bit: 0x4000,
                },
                _ => DspPorts {
                    first_bank: 0x00, last_bank: 0x1f, first_addr: 0x6000, last_addr: 0x7fff, status_bit: 0x1000,
                },
            };
            chip = Chip::Dsp(Box::new(dsp), ports);
        }
        if header.cart_type >> 4 == 0xf && best == MapMode::LoRom && data.get(best.header_offset() - 1) == Some(&0x01) {
            // ST010 or ST011 (the "sub type" byte $FFBF = 1). Only one game has each; the
            // shogi game has the ST011.
            let t = header.title.to_uppercase();
            let names: &[&str] = if t.contains("SHOGI") || t.contains("MORITA") { &["st011.rom"] } else { &["st010.rom"] };
            let appended = data.len() % 0x8000 == 0xd000;
            let firmware = if appended {
                data.split_off(data.len() - 0xd000)
            } else {
                let dir = firmware_dir();
                std::fs::read(dir.join(names[0])).map_err(|_| format!(
                    "this game uses Seta's {} chip, and the chip's program (firmware) isn't included with Mode7 \
                     because it belongs to Seta. Put a copy of {} in {}",
                    if names[0] == "st011.rom" { "ST011" } else { "ST010" }, names[0], dir.display()))?
            };
            let mut st = Upd7725::from_firmware(&firmware)?;
            if !st.wide { return Err(format!("{} should be 53248 bytes (a uPD96050 program)", names[0])); }
            // ST010: 22 MHz crystal divided by 2. ST011: 15 MHz (fullsnes).
            st.clock_hz = if names[0] == "st011.rom" { 15_000_000 } else { 11_000_000 };
            if header.is_pal() { st.master_hz = 21_281_370; }
            sram = vec![0; 0x1000];
            chip = Chip::St01x(Box::new(st));
        }
        if header.cart_type >> 4 == 0xf && best == MapMode::LoRom && data.get(best.header_offset() - 1) == Some(&0x10) {
            // The CX4 (the "sub type" byte $FFBF = $10). Its data ROM is a firmware file.
            let dir = firmware_dir();
            let rom = std::fs::read(dir.join("cx4.rom")).map_err(|_| format!(
                "this game uses Capcom's CX4 chip, and the chip's built-in tables (firmware) aren't included with \
                 Mode7 because they belong to Capcom. Put a copy of cx4.rom in {}", dir.display()))?;
            let mut cx4 = Cx4::new(&rom)?;
            if header.is_pal() { cx4.master_hz = 21_281_370; }
            chip = Chip::Cx4(Box::new(cx4));
        }
        if header.cart_type >> 4 == 0xf && best == MapMode::LoRom && data.get(best.header_offset() - 1) == Some(&0x02) {
            // The ST018 (the "sub type" byte $FFBF = 2). Its programs are a firmware file.
            let dir = firmware_dir();
            let firmware = std::fs::read(dir.join("st018.rom")).map_err(|_| format!(
                "this game uses Seta's ST018 chip, and the chip's program (firmware) isn't included with Mode7 \
                 because it belongs to Seta. Put a copy of st018.rom in {}", dir.display()))?;
            let mut st = St018::new(&firmware)?;
            if header.is_pal() { st.master_hz = 21_281_370; }
            chip = Chip::St018(Box::new(st));
        }
        if chip_kind(&header) == Some("SA-1") && best == MapMode::LoRom {
            chip = Chip::Sa1(Box::new(Sa1::new(header.is_pal())));
        }
        Ok(Cart { rom: data, sram, map: best, header, had_copier_header, chip, warnings, msu1: None })
    }

    /// The name of the extra chip, or None.
    pub fn chip_name(&self) -> Option<&'static str> {
        match self.chip {
            Chip::None => None,
            Chip::SuperFx(_) => Some("Super FX"),
            Chip::Dsp(..) => Some("DSP"),
            Chip::St01x(ref st) => Some(if st.clock_hz == 15_000_000 { "ST011" } else { "ST010" }),
            Chip::Cx4(_) => Some("CX4"),
            Chip::St018(_) => Some("ST018"),
            Chip::Sa1(_) => Some("SA-1"),
        }
    }

    pub fn load(path: &std::path::Path) -> Result<Cart, String> {
        let data = std::fs::read(path).map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
        let mut cart = Cart::from_bytes(data)?;
        cart.msu1 = Msu1::for_rom(path, cart.header.is_pal()).map(Box::new);
        Ok(cart)
    }

    /// Does the checksum in the header match the ROM? (A mismatch can mean a bad dump or a hack.)
    pub fn checksum_ok(&self) -> bool { checksum(&self.rom) == self.header.checksum }

    /// Where a CPU address lands in the ROM (None = not ROM).
    pub fn rom_offset(&self, bank: u8, addr: u16) -> Option<usize> {
        mode_rom_offset(self.map, self.rom.len(), bank, addr)
    }

    /// Where a CPU address lands in save RAM (None = not save RAM).
    pub fn sram_offset(&self, bank: u8, addr: u16) -> Option<usize> {
        if self.sram.is_empty() { return None; }
        let b = bank as usize & 0x7f;
        let a = addr as usize;
        let raw = match self.map {
            // LoROM: banks $70-$7D (and $F0-$FF) at $0000-$7FFF
            MapMode::LoRom => {
                if (0x70..0x7e).contains(&b) && a < 0x8000 { ((b & 0x0f) << 15) | a } else { return None; }
            }
            // HiROM / ExHiROM: banks $20-$3F (and $A0-$BF) at $6000-$7FFF, 8 KB per bank
            MapMode::HiRom | MapMode::ExHiRom => {
                if (0x20..0x40).contains(&b) && (0x6000..0x8000).contains(&a) {
                    ((b & 0x1f) << 13) | (a - 0x6000)
                } else {
                    return None;
                }
            }
        };
        Some(mirror(raw, self.sram.len()))
    }

    /// The CPU reads from the cartridge. None = nothing answered (open bus).
    pub fn read(&self, bank: u8, addr: u16) -> Option<u8> {
        if let Some(o) = self.sram_offset(bank, addr) { return Some(self.sram[o]); }
        self.rom_offset(bank, addr).map(|o| self.rom[o])
    }

    /// The CPU writes to the cartridge. Only save RAM can be written.
    pub fn write(&mut self, bank: u8, addr: u16, value: u8) {
        if let Some(o) = self.sram_offset(bank, addr) { self.sram[o] = value; }
    }

    // ---------- the cartridge as the running console sees it (chips included) ----------

    /// Let the extra chip run until master clock `now`.
    pub fn run_chip(&mut self, now: u64) {
        match &mut self.chip {
            Chip::None => {}
            Chip::SuperFx(fx) => fx.run_until(&mut superfx::Mem { rom: &self.rom, ram: &mut self.sram }, now),
            Chip::Dsp(dsp, _) => dsp.run_until(now),
            Chip::St01x(st) => st.run_until(now),
            Chip::Cx4(cx4) => cx4.run_until(&self.rom, now),
            Chip::St018(st) => st.run_until(now),
            Chip::Sa1(sa1) => sa1.run_until(&self.rom, &mut self.sram, now),
        }
    }

    /// For chips that keep the battery-backed RAM inside themselves (ST010/ST011): copy it
    /// into `sram` so it can be saved. Cheap when nothing changed.
    pub fn sync_battery(&mut self) {
        if let Chip::St01x(st) = &mut self.chip && st.ram_changed {
            st.ram_changed = false;
            for (i, w) in st.big_ram.iter().enumerate() {
                self.sram[i * 2] = *w as u8;
                self.sram[i * 2 + 1] = (*w >> 8) as u8;
            }
        }
    }

    /// The other way: after a battery save was loaded into `sram`, give it to the chip.
    pub fn load_battery(&mut self) {
        if let Chip::St01x(st) = &mut self.chip {
            for (i, w) in st.big_ram.iter_mut().enumerate() {
                *w = self.sram[i * 2] as u16 | (self.sram[i * 2 + 1] as u16) << 8;
            }
            st.ram_changed = false;
        }
    }

    /// Is the extra chip pulling the SNES's IRQ wire?
    pub fn chip_irq(&self) -> bool {
        match &self.chip {
            Chip::None => false,
            Chip::SuperFx(fx) => fx.irq_line(),
            Chip::Dsp(..) | Chip::St01x(_) | Chip::Cx4(_) | Chip::St018(_) => false,
            Chip::Sa1(sa1) => sa1.snes_irq(),
        }
    }

    /// The reset button resets the extra chip too.
    pub fn reset_chip(&mut self) {
        match &mut self.chip {
            Chip::None => {}
            Chip::SuperFx(fx) => fx.reset(),
            Chip::Dsp(dsp, _) => dsp.reset(),
            Chip::St01x(st) => st.reset(),
            Chip::Cx4(cx4) => cx4.reset(),
            Chip::St018(st) => st.reset(),
            Chip::Sa1(sa1) => sa1.reset(),
        }
    }

    /// The SNES CPU reads an interrupt vector: some chips hand it a different one.
    pub fn vector_override(&self, addr: u32) -> Option<u8> {
        match &self.chip {
            Chip::Sa1(sa1) if addr >> 16 == 0 => sa1.snes_vector(addr as u16),
            Chip::Cx4(cx4) if addr >> 16 == 0 => cx4.vector_override(addr as u16),
            _ => None,
        }
    }

    /// The SA-1 runs until the SNES's access starts; then that part of the cartridge is
    /// busy (for the SA-1) until the access ends.
    fn sa1_meets_snes(&mut self, bank: u8, addr: u16, now: u64) {
        let Chip::Sa1(sa1) = &mut self.chip else { return };
        sa1.run_until(&self.rom, &mut self.sram, now.saturating_sub(SNES_ACCESS));
        let region = Sa1::snes_region(bank, addr);
        if matches!(region, sa1::Region::Rom | sa1::Region::Bwram | sa1::Region::Iram) {
            sa1.io.snes_busy = (region, now);
        }
    }

    /// The CPU (or DMA) reads from the cartridge at master clock `now`. Addresses
    /// $2000-$5FFF of the system banks come here too, for chips that put registers there.
    pub fn cpu_read(&mut self, bank: u8, addr: u16, now: u64) -> Option<u8> {
        if let Some(msu) = &mut self.msu1 && Msu1::owns(bank, addr) { return Some(msu.read(addr, now)); }
        if matches!(self.chip, Chip::None) { return self.read(bank, addr); }
        if matches!(self.chip, Chip::Sa1(_)) {
            self.sa1_meets_snes(bank, addr, now);
        } else {
            self.run_chip(now);
        }
        match &mut self.chip {
            Chip::None => None,
            Chip::Sa1(sa1) => sa1.snes_read(&self.rom, &self.sram, bank, addr),
            Chip::SuperFx(fx) => {
                let b = bank & 0x7f;
                let ram_at = |offset: usize, ram: &[u8]| ram.get(mirror(offset, ram.len())).copied();
                let rom_at = |offset: usize, fx: &SuperFx, rom: &[u8]| {
                    // While the chip owns the ROM, the SNES sees stand-in numbers instead.
                    Some(if fx.snes_has_rom() { rom[mirror(offset, rom.len())] } else { SuperFx::rom_stand_in(addr) })
                };
                match (b, addr) {
                    (0x00..=0x3f, 0x3000..=0x34ff) => fx.snes_read(addr),
                    (0x00..=0x3f, 0x6000..=0x7fff) if fx.snes_has_ram() => ram_at(addr as usize - 0x6000, &self.sram),
                    (0x00..=0x3f, 0x8000..=0xffff) => rom_at((b as usize) << 15 | (addr as usize & 0x7fff), fx, &self.rom),
                    (0x40..=0x5f, _) => rom_at(((b as usize) & 0x1f) << 16 | addr as usize, fx, &self.rom),
                    (0x70..=0x71, _) if fx.snes_has_ram() => ram_at(((b as usize) & 1) << 16 | addr as usize, &self.sram),
                    _ => None,
                }
            }
            Chip::Dsp(dsp, ports) => match ports.port(bank, addr) {
                Some(status) => Some(dsp.snes_read(status)),
                None => self.read(bank, addr),
            },
            Chip::St01x(st) => match (bank & 0x7f, addr) {
                (0x60..=0x67, 0x0000..=0x0fff) => Some(st.snes_read(addr & 1 != 0)),
                (0x68..=0x6f, 0x0000..=0x0fff) => Some(st.snes_read_ram(addr)),
                (0x60..=0x7f, 0x0000..=0x7fff) => None,
                _ => self.rom_offset(bank, addr).map(|o| self.rom[o]),
            },
            Chip::Cx4(cx4) => match (bank & 0x7f, addr) {
                (0x00..=0x3f, 0x6000..=0x7fff) => Some(cx4.snes_read(addr)),
                _ => self.read(bank, addr),
            },
            Chip::St018(st) => match (bank & 0x7f, addr) {
                (0x00..=0x3f, 0x3800..=0x38ff) => st.snes_read(addr),
                _ => self.read(bank, addr),
            },
        }
    }

    /// The CPU (or DMA) writes to the cartridge at master clock `now`.
    pub fn cpu_write(&mut self, bank: u8, addr: u16, value: u8, now: u64) {
        if let Some(msu) = &mut self.msu1 && Msu1::owns(bank, addr) { return msu.write(addr, value, now); }
        if matches!(self.chip, Chip::None) { return self.write(bank, addr, value); }
        if matches!(self.chip, Chip::Sa1(_)) {
            self.sa1_meets_snes(bank, addr, now);
        } else {
            self.run_chip(now);
        }
        match &mut self.chip {
            Chip::None => {}
            Chip::Sa1(sa1) => sa1.snes_write(&self.rom, &mut self.sram, bank, addr, value),
            Chip::SuperFx(fx) => {
                let b = bank & 0x7f;
                let ram_len = self.sram.len();
                let ram_slot = match (b, addr) {
                    (0x00..=0x3f, 0x3000..=0x34ff) => {
                        fx.snes_write(&superfx::Mem { rom: &self.rom, ram: &mut [] }, addr, value);
                        None
                    }
                    (0x00..=0x3f, 0x6000..=0x7fff) => Some(addr as usize - 0x6000),
                    (0x70..=0x71, _) => Some(((b as usize) & 1) << 16 | addr as usize),
                    _ => None,
                };
                if let Some(offset) = ram_slot
                    && fx.snes_has_ram() && ram_len > 0 {
                    self.sram[mirror(offset, ram_len)] = value;
                }
            }
            Chip::Dsp(dsp, ports) => match ports.port(bank, addr) {
                Some(status) => dsp.snes_write(status, value),
                None => self.write(bank, addr, value),
            },
            Chip::St01x(st) => match (bank & 0x7f, addr) {
                (0x60..=0x67, 0x0000..=0x0fff) => st.snes_write(addr & 1 != 0, value),
                (0x68..=0x6f, 0x0000..=0x0fff) => st.snes_write_ram(addr, value),
                _ => {}
            },
            Chip::Cx4(cx4) => match (bank & 0x7f, addr) {
                (0x00..=0x3f, 0x6000..=0x7fff) => cx4.snes_write(&self.rom, addr, value),
                _ => self.write(bank, addr, value),
            },
            Chip::St018(st) => match (bank & 0x7f, addr) {
                (0x00..=0x3f, 0x3800..=0x38ff) => st.snes_write(addr, value),
                _ => self.write(bank, addr, value),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Make a fake ROM with a believable header for the given wiring.
    fn fake_rom(size: usize, mode: MapMode) -> Vec<u8> {
        let mut rom = vec![0u8; size];
        let at = mode.header_offset();
        rom[at..at + 21].copy_from_slice(b"MODE7 TEST CART      ");
        rom[at + 0x15] = match mode { MapMode::LoRom => 0x20, MapMode::HiRom => 0x21, MapMode::ExHiRom => 0x25 };
        rom[at + 0x17] = 0x0c;
        rom[at + 0x18] = 0x03; // 8 KB of save RAM
        rom[at + 0x19] = 0x01;
        // Reset vector $8000, and put SEI there (the reset vector is in bank 0).
        rom[at + 0x3c] = 0x00;
        rom[at + 0x3d] = 0x80;
        let start = mode_rom_offset(mode, size, 0, 0x8000).unwrap();
        rom[start] = 0x78;
        // The checksum bytes themselves get counted too. A checksum and its complement
        // always add up to $1FE, so put in a placeholder pair that adds up the same first.
        rom[at + 0x1c..at + 0x20].copy_from_slice(&[0xff, 0xff, 0x00, 0x00]);
        let sum = checksum(&rom);
        rom[at + 0x1c] = !sum as u8;
        rom[at + 0x1d] = (!sum >> 8) as u8;
        rom[at + 0x1e] = sum as u8;
        rom[at + 0x1f] = (sum >> 8) as u8;
        rom
    }

    #[test]
    fn detects_each_map_mode() {
        for (size, mode) in [(0x10_0000, MapMode::LoRom), (0x20_0000, MapMode::HiRom), (0x60_0000, MapMode::ExHiRom)] {
            let cart = Cart::from_bytes(fake_rom(size, mode)).unwrap();
            assert_eq!(cart.map, mode);
            assert_eq!(cart.header.title, "MODE7 TEST CART");
            assert_eq!(cart.sram.len(), 8192);
            assert!(cart.checksum_ok(), "{mode}");
        }
    }

    #[test]
    fn strips_copier_header() {
        let mut data = vec![0xaa; 512];
        data.extend(fake_rom(0x8_0000, MapMode::LoRom));
        let cart = Cart::from_bytes(data).unwrap();
        assert!(cart.had_copier_header);
        assert_eq!(cart.rom.len(), 0x8_0000);
        assert_eq!(cart.map, MapMode::LoRom);
    }

    #[test]
    fn mirroring_of_odd_sizes() {
        // 3 MB = 2 MB chip + 1 MB chip. The 4th MB repeats the 1 MB chip.
        let size = 0x30_0000;
        assert_eq!(mirror(0x10_0000, size), 0x10_0000);
        assert_eq!(mirror(0x28_0000, size), 0x28_0000);
        assert_eq!(mirror(0x38_0000, size), 0x28_0000);
        assert_eq!(mirror(0x40_0000, size), 0);
        // power-of-two sizes just wrap
        assert_eq!(mirror(0x9_0000, 0x8_0000), 0x1_0000);
    }

    /// A DSP-1 game with its firmware stuck on the end: the chip is found, and its ports
    /// show up at $30-$3F:8000 (DR) and $C000 (SR) for a 1 MB LoROM game.
    #[test]
    fn dsp_cart_with_appended_firmware() {
        let mut data = fake_rom(0x10_0000, MapMode::LoRom);
        data[0x7fc0 + 0x16] = 0x03; // ROM + DSP
        data[0x7fc0 + 0x18] = 0x00; // no save RAM
        // Firmware: "LD $0400 -> SR" (8-bit DR, newest layout), then "LD $00A5 -> DR",
        // then loop forever.
        let mut firmware = vec![0u8; 0x2000];
        let ops: [u32; 3] = [0xc0_0000 | 0x0400 << 6 | 7, 0xc0_0000 | 0x00a5 << 6 | 6, 0x80_0000 | 0x100 << 13 | 2 << 2];
        for (i, op) in ops.iter().enumerate() {
            firmware[i * 3..i * 3 + 3].copy_from_slice(&op.to_le_bytes()[..3]);
        }
        data.extend(firmware);
        let mut cart = Cart::from_bytes(data).unwrap();
        assert_eq!(cart.chip_name(), Some("DSP"));
        assert_eq!(cart.rom.len(), 0x10_0000, "the firmware isn't part of the game ROM");
        let sr = cart.cpu_read(0xb0, 0xc000, 100);
        assert_eq!(sr, Some(0x84), "RQM + 8-bit mode");
        assert_eq!(cart.cpu_read(0x30, 0x8000, 100), Some(0xa5));
        assert_eq!(cart.cpu_read(0x30, 0xc000, 100), Some(0x04), "reading DR lowered RQM");
        // Other banks are still plain ROM.
        assert_eq!(cart.cpu_read(0x00, 0x8000, 100), Some(cart.rom[0]));
    }

    #[test]
    fn dsp_cart_without_firmware_explains_why() {
        let mut data = fake_rom(0x10_0000, MapMode::LoRom);
        data[0x7fc0 + 0x16] = 0x03;
        // Point the firmware folder somewhere empty. (Changing the environment is "unsafe" because
        // other threads might read it at the same moment; no other test uses this variable.)
        let empty = std::env::temp_dir().join("mode7-no-firmware-here");
        unsafe { std::env::set_var("MODE7_FIRMWARE_DIR", &empty); }
        let err = Cart::from_bytes(data).err().unwrap();
        assert!(err.contains("dsp1b.rom"), "{err}");
    }

    #[test]
    fn lorom_and_hirom_addresses() {
        let lo = Cart::from_bytes(fake_rom(0x20_0000, MapMode::LoRom)).unwrap();
        assert_eq!(lo.rom_offset(0x00, 0x8000), Some(0));
        assert_eq!(lo.rom_offset(0x01, 0x8000), Some(0x8000));
        assert_eq!(lo.rom_offset(0x80, 0xffff), Some(0x7fff));
        assert_eq!(lo.rom_offset(0x00, 0x7fff), None);
        assert_eq!(lo.sram_offset(0x70, 0x0000), Some(0));
        assert_eq!(lo.sram_offset(0x70, 0x2000), Some(0)); // 8 KB mirrors

        let hi = Cart::from_bytes(fake_rom(0x20_0000, MapMode::HiRom)).unwrap();
        assert_eq!(hi.rom_offset(0xc0, 0x0000), Some(0));
        assert_eq!(hi.rom_offset(0x00, 0x8000), Some(0x8000));
        assert_eq!(hi.rom_offset(0x41, 0x1234), Some(0x1_1234));
        assert_eq!(hi.sram_offset(0x20, 0x6000), Some(0));
        assert_eq!(hi.sram_offset(0x00, 0x6000), None);
    }
}

// Save states (src/state.rs): the save RAM and the extra chip (not the ROM: it never changes).
impl crate::state::Save for Cart {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, sram);
        match &mut self.chip {
            Chip::None => {}
            Chip::SuperFx(c) => s.sub("superfx", &mut **c),
            Chip::Dsp(c, _) => s.sub("dsp", &mut **c),
            Chip::St01x(c) => s.sub("st01x", &mut **c),
            Chip::Cx4(c) => s.sub("cx4", &mut **c),
            Chip::St018(c) => s.sub("st018", &mut **c),
            Chip::Sa1(c) => s.sub("sa1", &mut **c),
        }
        if let Some(msu) = &mut self.msu1 { s.sub("msu1", &mut **msu); }
    }
}

impl Cart {
    /// A fingerprint of the ROM, so a save state can't be loaded into the wrong game.
    /// (FNV-1a: mix in each byte, multiply by a big prime.)
    pub fn fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in &self.rom {
            h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
        h
    }
}
