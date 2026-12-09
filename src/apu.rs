//! The whole sound computer ("APU"): the SPC700 CPU, its 64 KB of RAM, the 64-byte boot
//! ROM, its I/O registers at $F0-$FF (timers, the DSP door, the ports to the main CPU),
//! and the S-DSP sound chip.
//!
//! The main SNES CPU and the SPC700 only talk through 4 bytes of "ports": $2140-$2143 on
//! the SNES side, $F4-$F7 on the SPC700 side. Each port is really two one-way latches:
//! what the SNES writes, the SPC700 reads, and the other way around.
//!
//! Clocks: the APU has its own 24.576 MHz crystal. The SPC700 runs one cycle every 24
//! ticks of it (1.024 MHz), and the DSP does one of its 32 steps per SPC700 cycle, so a
//! stereo sample comes out every 32 cycles: 32,000 samples a second.
//! The APU runs on its own, so we let the main CPU get ahead and "catch up" the APU
//! whenever the CPU touches the ports (and once per main CPU instruction).

use crate::dsp::Dsp;
use crate::spc700::{self, Spc700};

/// The real boot ROM from a firmware folder (`spc700.rom`, exactly 64 bytes), if it's
/// there. Mode7 uses it instead of its own whenever it finds one.
pub fn boot_rom_in(dir: &std::path::Path) -> Option<[u8; 64]> {
    let bytes = std::fs::read(dir.join("spc700.rom")).ok()?;
    <[u8; 64]>::try_from(bytes.as_slice()).ok()
}

/// Is this a plausible dump of an SPC700 boot ROM? It must be exactly 64 bytes, and its
/// reset vector (the last 2 bytes, at $FFFE) must point inside the boot ROM itself
/// ($FFC0-$FFFF), since that's where the SPC700 starts at power on.
pub fn check_boot_rom_dump(bytes: &[u8]) -> Result<[u8; 64], String> {
    let rom = <[u8; 64]>::try_from(bytes)
        .map_err(|_| format!("it's {} bytes, and an SPC700 boot ROM is exactly 64", bytes.len()))?;
    let reset = u16::from_le_bytes([rom[62], rom[63]]);
    if reset < 0xffc0 {
        return Err(format!("its reset vector (${reset:04X}) doesn't point into the boot ROM"));
    }
    Ok(rom)
}

/// Keep a copy of a boot ROM dump you gave with `--ipl FILE` as `dir`/spc700.rom (the
/// firmware folder), so it's found from then on with no flag and keeps working even if
/// the original is deleted. It's checked first (`check_boot_rom_dump`); a file that fails
/// is not copied. The original is never moved or changed. Nothing happens if it's already
/// that file or an identical copy is there (Ok(None)). A different spc700.rom already
/// there is kept as spc700.previous.rom. The copy stays on this computer: it's never
/// committed, uploaded, or sent over netplay. Using a dump is opt-in: without one, Mode7
/// uses its own clean-room boot ROM.
pub fn keep_a_copy(original: &std::path::Path, dir: &std::path::Path) -> Result<Option<std::path::PathBuf>, String> {
    let bytes = std::fs::read(original).map_err(|e| format!("can't read {}: {e}", original.display()))?;
    check_boot_rom_dump(&bytes).map_err(|e| format!("{} isn't an SPC700 boot ROM dump: {e}", original.display()))?;
    let copy = dir.join("spc700.rom");
    let same_file = |a: &std::path::Path, b: &std::path::Path| {
        matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
    };
    if same_file(original, &copy) {
        return Ok(None);
    }
    let there = std::fs::read(&copy).ok();
    if there.as_deref() == Some(&bytes[..]) {
        return Ok(None);
    }
    let failed = |e: std::io::Error| format!("can't write {}: {e}", copy.display());
    std::fs::create_dir_all(dir).map_err(failed)?;
    if there.is_some() {
        std::fs::rename(&copy, dir.join("spc700.previous.rom")).map_err(failed)?;
    }
    // Written beside it first, then renamed, so there's never half a boot ROM there.
    let part = dir.join("spc700.rom.part");
    std::fs::write(&part, &bytes).map_err(failed)?;
    std::fs::rename(&part, &copy).map_err(failed)?;
    Ok(Some(copy))
}

// The boot ROM lives in src/ipl.rs (written clean-room from IPL-SPEC.md).
pub use crate::ipl::IPL_ROM;

/// SPC700 cycles per SNES master clock cycle, as a fraction (top, bottom): the APU's
/// clock over the master clock.
/// The APU has its own crystal. On paper it's 24.576 MHz (= 32000 samples a second), but
/// real consoles run it fast, about 24.607 MHz = 32040 samples a second (measured on lots of
/// real SNESes), so music plays at the same speed against the picture as on hardware.
/// SPC700 clock = 32040 x 32 = 1,025,280 Hz.
/// NTSC master clock: 236.25 MHz / 11. 1,025,280 x 11 / 236,250,000 = 15664 / 328125.
const NTSC_RATIO: (i64, i64) = (15664, 328125);
/// PAL master clock: 21.28137 MHz. 1,025,280 / 21,281,370 = 34176 / 709379.
const PAL_RATIO: (i64, i64) = (34176, 709379);

/// How many extra cycles each wait-state setting in TEST adds to a memory access.
const WAIT_CYCLES: [u8; 4] = [0, 1, 4, 9];

/// One of the 3 timers. Each counts "ticks" from a fixed clock (8 kHz for timers 0 and 1,
/// 64 kHz for timer 2). Every `target` ticks it adds 1 to a 4-bit counter the SPC700
/// can read (reading it sets it back to 0). Music programs use these to keep the beat.
#[derive(Clone, Copy, Default, Debug)]
pub struct Timer {
    pub enabled: bool,
    /// $FA-$FC: count this many ticks per output step (0 means 256).
    pub target: u8,
    /// Ticks counted so far toward the target.
    pub stage2: u8,
    /// $FD-$FF: the 4-bit output counter.
    pub output: u8,
}

impl Timer {
    fn tick(&mut self) {
        if !self.enabled { return; }
        self.stage2 = self.stage2.wrapping_add(1);
        if self.stage2 == self.target {
            self.stage2 = 0;
            self.output = (self.output + 1) & 0x0f;
        }
    }
}

/// Everything on the SPC700's bus. The CPU itself is kept separate (in `Apu`) so it can
/// borrow this while it runs.
pub struct ApuBus {
    /// The 64 KB of sound RAM.
    pub ram: Box<[u8; 0x10000]>,
    pub dsp: Dsp,
    pub timers: [Timer; 3],
    /// $F0 TEST. Normally $0A. Bits: 0 = stop timers, 1 = RAM writes on, 3 = timers on,
    /// 4-5 = RAM wait states, 6-7 = I/O and ROM wait states.
    pub test: u8,
    /// $F1 CONTROL. Bits 0-2 = timers on, bit 7 = boot ROM at $FFC0.
    pub control: u8,
    /// $F2: which DSP register $F3 reads and writes.
    pub dsp_addr: u8,
    /// $F4-$F7 as the SPC700 reads them (written by the SNES CPU).
    pub port_in: [u8; 4],
    /// $F4-$F7 as the SPC700 writes them (read by the SNES CPU at $2140-$2143).
    pub port_out: [u8; 4],
    /// $F8-$F9: two spare I/O pins that aren't connected to anything on the SNES,
    /// so they just remember what was written.
    pub aux: [u8; 2],
    /// SPC700 cycles since power on.
    pub cycles: u64,
    /// What the timers count. Normally 1 per cycle, but a slowed-down access (TEST wait
    /// states) counts 2, 4 or 8 while it takes 2, 5 or 10 cycles of real time. So the
    /// timers run a little slow against real time with the bigger wait settings. (Worked
    /// out from blargg's test_timer_speed measurements on a real SNES: see `access`.)
    pub timer_clock: u64,
    /// The SPC700's P flag (direct page at $01xx) as the current instruction started.
    /// TEST only takes writes while it's clear (SNESdev wiki).
    pub p_flag: bool,
    /// What each timer's clock wire looked like last time (see `update_timer_lines`).
    pub timer_line: [bool; 3],
    /// The SPC700 has locked up: TEST's I/O speed bits were set to 2, which a real SNES
    /// can't run with (blargg's speed_2_freezes2). The sound chip keeps going; only a
    /// reset gets the SPC700 back.
    pub frozen: bool,
    /// The boot ROM in use: our own (`IPL_ROM`), or Nintendo's if you have a copy of it
    /// (see `Apu::use_boot_rom`).
    pub ipl: [u8; 64],
}

impl ApuBus {
    fn ipl_enabled(&self) -> bool {
        self.control & 0x80 != 0
    }
    fn ram_writable(&self) -> bool {
        self.test & 0x02 != 0
    }
    fn timers_running(&self) -> bool {
        self.test & 0x09 == 0x08
    }

    /// One SPC700 cycle passes: the DSP does one of its 32 steps, and the timers tick
    /// on the steps fullsnes's timing chart shows (T1 and T17).
    fn cycle(&mut self) {
        let writable = self.ram_writable();
        self.dsp.clock(&mut self.ram, writable);
        self.cycles += 1;
    }

    /// One count of the timers' clock (normally that's one cycle).
    fn timer_clock_tick(&mut self) {
        self.timer_clock += 1;
        self.update_timer_lines();
    }

    /// Each timer listens to a clock wire that goes on and off: 8 kHz for timers 0 and 1
    /// (on for 64 counts, off for 64), 64 kHz for timer 2 (on 8, off 8). TEST's two timer
    /// bits work like a switch on that wire, and the timer counts each time the wire
    /// it sees goes from on to off. So stopping the timers with TEST bit 0 while the
    /// clock happens to be on looks just like a clock tick: blargg's test_timer_stop2
    /// flips bit 0 quickly and gets extra counts on a real SNES.
    fn update_timer_lines(&mut self) {
        let c = self.timer_clock;
        let running = self.timers_running();
        let clock_on = [(c + 126) % 128 >= 64, (c + 126) % 128 >= 64, (c + 14) % 16 >= 8];
        for i in 0..3 {
            let line = clock_on[i] && running;
            if self.timer_line[i] && !line {
                self.timers[i].tick();
            }
            self.timer_line[i] = line;
        }
    }

    /// Spend the cycles for one access, including any wait states TEST asks for.
    ///
    /// The timers count 1, 2, 4 or 8 for an access with wait setting 0-3, while it takes
    /// 1, 2, 5 or 10 cycles. blargg measured a loop of 2 RAM-speed cycles and 1 I/O-speed
    /// cycle on a real SNES: against the timers it cost 3, 5, 9, 17 with the RAM setting
    /// at 0-3, and 3, 4, 6, 10 with the I/O setting at 0-3, which is exactly 2x(1,2,4,8)
    /// + 1x(1,2,4,8).
    fn access(&mut self, io_or_rom: bool) {
        let waits = if io_or_rom { self.test >> 6 } else { (self.test >> 4) & 3 };
        for _ in 0..1 + WAIT_CYCLES[waits as usize] {
            self.cycle();
        }
        for _ in 0..1u8 << waits {
            self.timer_clock_tick();
        }
    }

    fn is_io_or_rom(&self, addr: u16) -> bool {
        (0xf0..=0xff).contains(&addr) || (addr >= 0xffc0 && self.ipl_enabled())
    }

    /// Read without any side effects (for debuggers and tests).
    pub fn peek(&self, addr: u16) -> u8 {
        if addr >= 0xffc0 && self.ipl_enabled() { return self.ipl[(addr - 0xffc0) as usize]; }
        match addr {
            0xf2 => self.dsp_addr,
            0xf3 => self.dsp.read(self.dsp_addr),
            0xf4..=0xf7 => self.port_in[(addr - 0xf4) as usize],
            0xf8 | 0xf9 => self.aux[(addr - 0xf8) as usize],
            0xfd..=0xff => self.timers[(addr - 0xfd) as usize].output,
            0xf0 | 0xf1 | 0xfa..=0xfc => 0, // write-only registers read as 0
            _ => self.ram[addr as usize],
        }
    }

    fn write_io(&mut self, addr: u16, value: u8) {
        match addr {
            0xf0 if !self.p_flag => {
                self.test = value;
                if value >> 6 == 2 { self.frozen = true; }
                self.update_timer_lines();
            }
            0xf0 => {}
            0xf1 => {
                for (i, t) in self.timers.iter_mut().enumerate() {
                    let on = value & (1 << i) != 0;
                    // Turning a timer on starts it fresh.
                    if on && !t.enabled {
                        t.stage2 = 0;
                        t.output = 0;
                    }
                    t.enabled = on;
                }
                // Bits 4 and 5 clear the ports the SNES wrote (0-1 and 2-3).
                if value & 0x10 != 0 { self.port_in[0] = 0; self.port_in[1] = 0; }
                if value & 0x20 != 0 { self.port_in[2] = 0; self.port_in[3] = 0; }
                self.control = value;
            }
            0xf2 => self.dsp_addr = value,
            0xf3 => self.dsp.write(self.dsp_addr, value),
            0xf4..=0xf7 => self.port_out[(addr - 0xf4) as usize] = value,
            0xf8 | 0xf9 => self.aux[(addr - 0xf8) as usize] = value,
            0xfa..=0xfc => self.timers[(addr - 0xfa) as usize].target = value,
            _ => {} // $FD-$FF are read-only
        }
    }
}

impl spc700::Bus for ApuBus {
    fn read(&mut self, addr: u16) -> u8 {
        self.access(self.is_io_or_rom(addr));
        let v = self.peek(addr);
        // Reading a timer's output counter sets it back to 0.
        if (0xfd..=0xff).contains(&addr) {
            self.timers[(addr - 0xfd) as usize].output = 0;
        }
        v
    }
    fn write(&mut self, addr: u16, value: u8) {
        self.access(self.is_io_or_rom(addr));
        if (0xf0..=0xff).contains(&addr) {
            self.write_io(addr, value);
        }
        // Writes always land in RAM too (even under the boot ROM and the I/O registers),
        // unless TEST has turned RAM writes off.
        if self.ram_writable() {
            self.ram[addr as usize] = value;
        }
    }
    fn idle(&mut self) {
        // Cycles that don't touch memory run at the I/O-and-ROM speed (TEST bits 6-7).
        // blargg's test_timer_speed shows it: its loop's 3 idle cycles slow down with
        // the I/O setting, not the RAM one.
        self.access(true);
    }
}

pub struct Apu {
    pub cpu: Spc700,
    pub bus: ApuBus,
    /// The last SNES master clock we caught up to, and how many SPC700 cycles we're
    /// owed (in 1/118125ths of a cycle; it goes negative when an instruction overshoots).
    synced_master: u64,
    credit: i64,
    /// SPC700 cycles per master clock cycle (NTSC or PAL).
    ratio: (i64, i64),
}

impl Default for Apu {
    fn default() -> Self { Self::new() }
}

impl Apu {
    /// Power on.
    pub fn new() -> Apu {
        // At power-on the RAM holds a pattern of 32 bytes of $00 then 32 of $FF
        // (fullsnes; it depends on the RAM chips, but this is the common one).
        let mut ram = Box::new([0u8; 0x10000]);
        for (i, b) in ram.iter_mut().enumerate() {
            *b = if i & 0x20 == 0 { 0x00 } else { 0xff };
        }
        let mut apu = Apu {
            cpu: Spc700::new(),
            bus: ApuBus {
                ram,
                dsp: Dsp::new(),
                timers: [Timer::default(); 3],
                test: 0x0a,
                control: 0xb0,
                dsp_addr: 0,
                port_in: [0; 4],
                port_out: [0; 4],
                aux: [0; 2],
                cycles: 0,
                timer_clock: 0,
                p_flag: false,
                timer_line: [false; 3],
                frozen: false,
                ipl: IPL_ROM,
            },
            synced_master: 0,
            credit: 0,
            ratio: NTSC_RATIO,
        };
        apu.cpu.reset(&mut apu.bus);
        apu
    }

    /// Which boot ROM is in use right now.
    pub fn boot_rom(&self) -> &[u8; 64] { &self.bus.ipl }

    /// Use a different 64-byte boot ROM (a copy of the real one, from the firmware folder)
    /// and start again from power on.
    pub fn use_boot_rom(&mut self, rom: [u8; 64]) {
        self.bus.ipl = rom;
        self.cpu.reset(&mut self.bus);
    }

    /// A PAL console's main clock is a bit slower, but the APU's own crystal is the same,
    /// so the APU gets a few more cycles per main clock cycle.
    pub fn set_pal(&mut self, pal: bool) {
        self.ratio = if pal { PAL_RATIO } else { NTSC_RATIO };
    }

    /// Run the SPC700 for one instruction.
    pub fn step(&mut self) {
        self.cpu_step();
    }

    /// One SPC700 instruction (or, if it has locked up, one cycle of nothing).
    fn cpu_step(&mut self) {
        if self.bus.frozen {
            self.bus.cycle();
            self.bus.timer_clock_tick();
            return;
        }
        self.bus.p_flag = self.cpu.psw & crate::spc700::FLAG_P != 0;
        self.cpu.step(&mut self.bus);
    }

    /// Run until at least this many SPC700 cycles have gone by since power on.
    pub fn run_cycles(&mut self, until: u64) {
        while self.bus.cycles < until {
            self.cpu_step();
        }
    }

    /// Catch up to the SNES's master clock.
    pub fn run_until(&mut self, master_clock: u64) {
        let delta = master_clock.saturating_sub(self.synced_master);
        self.synced_master = master_clock;
        self.credit += delta as i64 * self.ratio.0;
        while self.credit > 0 {
            let before = self.bus.cycles;
            self.cpu_step();
            self.credit -= (self.bus.cycles - before) as i64 * self.ratio.1;
        }
    }

    /// The SNES CPU reads $2140-$2143.
    pub fn read_port(&self, port: usize) -> u8 {
        self.bus.port_out[port & 3]
    }

    /// The SNES CPU writes $2140-$2143.
    pub fn write_port(&mut self, port: usize, value: u8) {
        self.bus.port_in[port & 3] = value;
    }

    /// Hand over the sound made so far: interleaved stereo (left, right, ...) 16-bit
    /// samples at 32,000 Hz.
    pub fn take_samples(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.bus.dsp.output)
    }

    /// Load a .spc file: a snapshot of the whole sound computer in the middle of playing
    /// a song (the format is freely documented: the "SPC File Format" v0.30).
    pub fn from_spc(data: &[u8]) -> Result<Apu, String> {
        if data.len() < 0x10180 || !data.starts_with(b"SNES-SPC700 Sound File Data") {
            return Err("not an SPC file (wrong header or too short)".into());
        }
        let mut apu = Apu::new();
        apu.bus.ram.copy_from_slice(&data[0x100..0x10100]);
        // The 64 bytes of RAM hidden under the boot ROM are stored separately.
        if data.len() >= 0x10200 {
            apu.bus.ram[0xffc0..].copy_from_slice(&data[0x101c0..0x10200]);
        }
        let mut regs = [0u8; 128];
        regs.copy_from_slice(&data[0x10100..0x10180]);
        apu.bus.dsp.load_regs(&regs);

        // The I/O registers come from the RAM copy at $F0-$FF.
        let ram = apu.bus.ram.clone();
        apu.bus.test = 0x0a;
        apu.bus.write_io(0xf1, ram[0xf1] & 0x87); // timers + ROM switch, but don't clear the ports
        apu.bus.dsp_addr = ram[0xf2];
        apu.bus.port_in.copy_from_slice(&ram[0xf4..0xf8]);
        apu.bus.aux.copy_from_slice(&ram[0xf8..0xfa]);
        for i in 0..3 {
            apu.bus.timers[i].target = ram[0xfa + i];
            apu.bus.timers[i].output = ram[0xfd + i] & 0x0f;
        }

        apu.cpu = Spc700::new();
        apu.cpu.pc = u16::from_le_bytes([data[0x25], data[0x26]]);
        apu.cpu.a = data[0x27];
        apu.cpu.x = data[0x28];
        apu.cpu.y = data[0x29];
        apu.cpu.psw = data[0x2a];
        apu.cpu.sp = data[0x2b];
        Ok(apu)
    }
}

/// The text tags (ID666) at the start of a .spc file, if it has them.
pub struct SpcInfo {
    pub song: String,
    pub game: String,
    pub artist: String,
    /// How long the song should play, in seconds (0 if the file doesn't say).
    pub seconds: u32,
}

pub fn spc_info(data: &[u8]) -> SpcInfo {
    let text = |start: usize, len: usize| -> String {
        let bytes = data.get(start..start + len).unwrap_or(&[]);
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).trim().to_string()
    };
    let has_tags = data.get(0x23) == Some(&26);
    if !has_tags {
        return SpcInfo { song: String::new(), game: String::new(), artist: String::new(), seconds: 0 };
    }
    SpcInfo {
        song: text(0x2e, 32),
        game: text(0x4e, 32),
        artist: text(0xb1, 32),
        seconds: text(0xa9, 3).parse().unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spc700::Bus as _;

    /// Put a little program in RAM at $0200 and point the CPU at it.
    fn apu_with_program(code: &[u8]) -> Apu {
        let mut apu = Apu::new();
        apu.bus.ram[0x200..0x200 + code.len()].copy_from_slice(code);
        apu.cpu.pc = 0x200;
        apu
    }

    /// A real spc700.rom in the firmware folder is found and used instead of ours; a file
    /// of the wrong size is ignored.
    #[test]
    fn real_boot_rom_is_used_when_present() {
        let dir = std::env::temp_dir().join(format!("mode7-ipl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(boot_rom_in(&dir), None, "no file: our own");
        std::fs::write(dir.join("spc700.rom"), [0x12; 63]).unwrap();
        assert_eq!(boot_rom_in(&dir), None, "wrong size: ignored");
        // A stand-in "real" ROM: it jumps straight to itself (bra $FFC0).
        let mut real = [0u8; 64];
        real[0] = 0x2f;
        real[1] = 0xfe;
        real[62] = 0xc0;
        real[63] = 0xff;
        std::fs::write(dir.join("spc700.rom"), real).unwrap();
        let found = boot_rom_in(&dir).expect("found");
        let mut apu = Apu::new();
        apu.use_boot_rom(found);
        assert_eq!(apu.boot_rom(), &real);
        apu.run_cycles(1000);
        assert_eq!(apu.cpu.pc, 0xffc0, "it runs the file's program");
        assert_ne!(apu.read_port(0), 0xaa, "not ours (ours says hello with $AA)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `--ipl FILE`: a dump is checked, copied into the firmware folder once (doing it
    /// again changes nothing), found from then on, and the original stays. A wrong-size
    /// file, or one whose reset vector points outside the boot ROM, is refused and not
    /// copied. (A made-up 64-byte file stands in for a real dump.)
    #[test]
    fn a_boot_rom_dump_you_give_is_kept() {
        let root = std::env::temp_dir().join(format!("mode7-ipl-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let firmware = root.join("firmware");
        let original = root.join("my dump.bin");
        std::fs::create_dir_all(&root).unwrap();
        let mut dump = [0u8; 64];
        dump[0] = 0x2f; // bra $FFC0
        dump[1] = 0xfe;
        dump[62] = 0xc0;
        dump[63] = 0xff;
        std::fs::write(&original, dump).unwrap();

        let copy = keep_a_copy(&original, &firmware).unwrap().expect("copied the first time");
        assert_eq!(copy, firmware.join("spc700.rom"));
        assert_eq!(std::fs::read(&copy).unwrap(), dump);
        assert!(original.exists(), "the original is never moved");
        assert_eq!(boot_rom_in(&firmware), Some(dump), "found from then on with no flag");
        assert_eq!(keep_a_copy(&original, &firmware).unwrap(), None, "already there: nothing to do");
        assert_eq!(keep_a_copy(&copy, &firmware).unwrap(), None, "the copy itself: nothing to do");
        assert!(!firmware.join("spc700.previous.rom").exists());

        // A different dump replaces it; the old one is kept beside it.
        let mut other = dump;
        other[2] = 0x5a;
        let other_path = root.join("other.bin");
        std::fs::write(&other_path, other).unwrap();
        assert!(keep_a_copy(&other_path, &firmware).unwrap().is_some());
        assert_eq!(std::fs::read(&copy).unwrap(), other);
        assert_eq!(std::fs::read(firmware.join("spc700.previous.rom")).unwrap(), dump);

        // Wrong files are refused and nothing is copied.
        let short = root.join("short.bin");
        std::fs::write(&short, [0u8; 63]).unwrap();
        assert!(keep_a_copy(&short, &firmware).is_err(), "63 bytes");
        let long = root.join("long.bin");
        std::fs::write(&long, [0u8; 65]).unwrap();
        assert!(keep_a_copy(&long, &firmware).is_err(), "65 bytes");
        let mut bad_vector = dump;
        bad_vector[63] = 0x80;
        let bad = root.join("bad.bin");
        std::fs::write(&bad, bad_vector).unwrap();
        assert!(keep_a_copy(&bad, &firmware).is_err(), "reset vector outside the boot ROM");
        assert_eq!(std::fs::read(&copy).unwrap(), other, "a refused file changes nothing");
        assert!(keep_a_copy(&root.join("not there.bin"), &firmware).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn boots_into_the_ipl_rom() {
        let mut apu = Apu::new();
        assert_eq!(apu.cpu.pc, 0xffc0);
        // After the boot ROM clears page 0 it says hello: $AA in port 0, $BB in port 1.
        apu.run_cycles(20_000);
        assert_eq!(apu.read_port(0), 0xaa);
        assert_eq!(apu.read_port(1), 0xbb);
        assert_eq!(apu.cpu.sp, 0xef);
    }

    /// Upload a program through the ports exactly the way a game does, using the boot
    /// ROM's protocol, then let it run.
    #[test]
    fn ipl_upload_protocol() {
        let mut apu = Apu::new();
        let wait_for = |apu: &mut Apu, port: usize, value: u8| {
            for _ in 0..100_000 {
                if apu.read_port(port) == value { return; }
                apu.step();
            }
            panic!("port {port} never became {value:02X}");
        };
        wait_for(&mut apu, 0, 0xaa);
        // Program: MOV A,#$42 ; MOV $F5,A ; BRA -2 (loops on the BRA). Address $0300.
        let program = [0xe8, 0x42, 0xc4, 0xf5, 0x2f, 0xfe];
        apu.write_port(2, 0x00);
        apu.write_port(3, 0x03);
        apu.write_port(1, 0x01);
        apu.write_port(0, 0xcc);
        wait_for(&mut apu, 0, 0xcc);
        for (i, &b) in program.iter().enumerate() {
            apu.write_port(1, b);
            apu.write_port(0, i as u8);
            wait_for(&mut apu, 0, i as u8);
        }
        // Now "jump to $0300": command 0, kick = last index + 2.
        apu.write_port(2, 0x00);
        apu.write_port(3, 0x03);
        apu.write_port(1, 0x00);
        // fullsnes's uploader: kick = (last index + 1 + 2) OR 1.
        let kick = (program.len() as u8 + 2) | 1;
        apu.write_port(0, kick);
        wait_for(&mut apu, 0, kick);
        assert_eq!(&apu.bus.ram[0x300..0x306], &program);
        wait_for(&mut apu, 1, 0x42);
    }

    #[test]
    fn ipl_rom_can_be_switched_off() {
        let mut apu = Apu::new();
        apu.bus.ram[0xffc0] = 0x12;
        assert_eq!(apu.bus.peek(0xffc0), IPL_ROM[0], "the boot ROM is on at power up");
        apu.bus.write(0xf1, 0x00);
        assert_eq!(apu.bus.peek(0xffc0), 0x12, "and the RAM under it shows when it's off");
        apu.bus.write(0xffc1, 0x34);
        apu.bus.write(0xf1, 0x80);
        assert_eq!(apu.bus.peek(0xffc1), 0xef);
        assert_eq!(apu.bus.ram[0xffc1], 0x34, "writes go to the RAM even when the ROM is showing");
    }

    #[test]
    fn port_clear_bits() {
        let mut apu = Apu::new();
        for p in 0..4 { apu.write_port(p, 0x10 + p as u8); }
        apu.bus.write(0xf1, 0x10);
        assert_eq!(apu.bus.port_in, [0, 0, 0x12, 0x13]);
        apu.bus.write(0xf1, 0x20);
        assert_eq!(apu.bus.port_in, [0, 0, 0, 0]);
    }

    #[test]
    fn timer_rates() {
        let mut apu = apu_with_program(&[0x2f, 0xfe]); // BRA to itself forever
        apu.bus.write(0xfa, 0); // timer 0: every 256 ticks of 8 kHz
        apu.bus.write(0xfb, 4); // timer 1: every 4 ticks of 8 kHz = 2 kHz
        apu.bus.write(0xfc, 100); // timer 2: every 100 ticks of 64 kHz = 640 Hz
        apu.bus.write(0xf1, 0x07);
        let start = apu.bus.cycles;
        apu.run_cycles(start + 1_024_000 / 100); // 10 ms
        // 10 ms: timer 0 = 80 ticks (no output yet), timer 1 = 20 outputs (wraps at 16
        // -> 4), timer 2 = 640 ticks = 6 outputs.
        assert_eq!(apu.bus.timers[0].output, 0);
        assert!((80..=81).contains(&apu.bus.timers[0].stage2)); // (+1 if the last instruction ran over)
        assert_eq!(apu.bus.timers[1].output, 4);
        assert_eq!(apu.bus.timers[2].output, 6);
        // Reading the output clears it.
        assert_eq!(apu.bus.read(0xfe), 4);
        assert_eq!(apu.bus.read(0xfe), 0);
    }

    #[test]
    fn timer_restarts_when_turned_on() {
        let mut apu = apu_with_program(&[0x2f, 0xfe]);
        apu.bus.write(0xfc, 1);
        apu.bus.write(0xf1, 0x04);
        apu.run_cycles(apu.bus.cycles + 16 * 5);
        assert_eq!(apu.bus.timers[2].output, 5);
        apu.bus.write(0xf1, 0x04); // already on: nothing changes
        assert_eq!(apu.bus.timers[2].output, 5);
        apu.bus.write(0xf1, 0x00);
        apu.bus.write(0xf1, 0x04); // off then on: back to 0
        assert_eq!(apu.bus.timers[2].output, 0);
    }

    #[test]
    fn timers_stop_with_test_register() {
        let mut apu = apu_with_program(&[0x2f, 0xfe]);
        apu.bus.write(0xfc, 1);
        apu.bus.write(0xf1, 0x04);
        apu.bus.write(0xf0, 0x0b); // bit 0: timers don't work
        apu.run_cycles(apu.bus.cycles + 16 * 5);
        assert_eq!(apu.bus.timers[2].output, 0);
    }

    #[test]
    fn dsp_registers_through_f2_f3() {
        let mut apu = Apu::new();
        apu.bus.write(0xf2, 0x0c);
        apu.bus.write(0xf3, 0x7f);
        assert_eq!(apu.bus.dsp.regs[0x0c], 0x7f);
        assert_eq!(apu.bus.read(0xf3), 0x7f);
        // $80-$FF read the same registers but can't write them.
        apu.bus.write(0xf2, 0x8c);
        assert_eq!(apu.bus.read(0xf3), 0x7f);
        apu.bus.write(0xf3, 0x00);
        assert_eq!(apu.bus.dsp.regs[0x0c], 0x7f);
    }

    #[test]
    fn ram_write_protect() {
        let mut apu = Apu::new();
        apu.bus.write(0x1234, 0x55);
        apu.bus.write(0xf0, 0x08); // RAM writes off
        apu.bus.write(0x1234, 0x66);
        assert_eq!(apu.bus.ram[0x1234], 0x55);
    }

    #[test]
    fn wait_states_slow_down_accesses() {
        let mut apu = Apu::new();
        let start = apu.bus.cycles;
        apu.bus.read(0x1234);
        assert_eq!(apu.bus.cycles - start, 1);
        apu.bus.write(0xf0, 0x0a | 0x20); // RAM wait setting 2 = 4 extra cycles
        let start = apu.bus.cycles;
        apu.bus.read(0x1234);
        assert_eq!(apu.bus.cycles - start, 5);
        let start = apu.bus.cycles;
        apu.bus.read(0x00f4); // I/O still normal speed
        assert_eq!(apu.bus.cycles - start, 1);
    }

    #[test]
    fn catches_up_with_master_clock() {
        let mut apu = apu_with_program(&[0x2f, 0xfe]);
        let start = apu.bus.cycles;
        // One second of SNES time (NTSC master clock) is 1,025,280 SPC700 cycles (real APU crystal).
        apu.run_until(21_477_273);
        let ran = apu.bus.cycles - start;
        assert!((1_025_270..=1_025_290).contains(&ran), "ran {ran}");
        // ...and makes 32,040 stereo samples.
        let samples = apu.take_samples();
        assert!((32_030 * 2..=32_050 * 2).contains(&samples.len()), "{}", samples.len());
    }
}

// Save states (src/state.rs): the whole sound computer.
impl crate::state::Save for Timer {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, enabled, target, stage2, output);
    }
}

impl crate::state::Save for ApuBus {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, ram, test, control, dsp_addr, port_in, port_out, aux, cycles, timer_clock, p_flag, timer_line, frozen);
        s.subs("timer", &mut self.timers);
        s.sub("dsp", &mut self.dsp);
    }
}

impl crate::state::Save for Apu {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, synced_master, credit, ratio);
        s.sub("cpu", &mut self.cpu);
        s.sub("bus", &mut self.bus);
    }
}
