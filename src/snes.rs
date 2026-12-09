//! The whole console wired together: the CPU plus everything on its bus.
//!
//! The CPU, memory, cartridge, math unit, DMA, the picture chip (PPU) with its timing,
//! and the controllers. The sound computer (SPC700 + DSP) plugs in here too.

use crate::bus::Bus;
use crate::cart::Cart;
use crate::cpu::Cpu;
use crate::state::{Save, State};

pub struct Snes {
    pub cpu: Cpu,
    pub bus: Bus,
    /// After loading a save state: names in it that nothing used (should be none; the
    /// save state tests check).
    pub last_state_unused: Vec<String>,
}

impl Snes {
    /// Plug in a cartridge and press the power button.
    pub fn new(cart: Cart) -> Snes {
        let mut snes = Snes { cpu: Cpu::new(), bus: Bus::new(cart), last_state_unused: Vec::new() };
        snes.cpu.reset(&mut snes.bus);
        snes
    }

    /// Run one CPU instruction (or one interrupt, or one sleeping cycle).
    pub fn step(&mut self) {
        self.cpu.step(&mut self.bus);
        // Hand the interrupt wires over to the CPU. It looks at them before its next
        // instruction. (A real 65816 looks a cycle earlier, near the end of the instruction.)
        if self.bus.timing.nmi_request {
            self.bus.timing.nmi_request = false;
            self.cpu.nmi_pending = true;
        }
        // Let the cartridge's extra chip (if any) catch up; it can pull the IRQ wire too.
        self.bus.cart.run_chip(self.bus.master_clock);
        self.cpu.irq_line = self.bus.irq_flag || self.bus.cart.chip_irq();
        // Let the sound computer catch up.
        self.bus.apu.run_until(self.bus.master_clock);
    }

    /// The sound made so far: interleaved stereo 16-bit samples (left, right, ...) at 32 kHz.
    pub fn take_samples(&mut self) -> Vec<i16> {
        self.bus.apu.take_samples()
    }

    /// Press the reset button. The CPU restarts from the reset vector and the CPU-side I/O
    /// registers go back to their starting values. Memory (WRAM, VRAM...) is kept, like on
    /// a real console. (On real hardware the sound computer resets too; TODO(apu).)
    pub fn reset(&mut self) {
        let b = &mut self.bus;
        b.nmitimen = 0;
        b.wrio = 0xff;
        b.htime = 0x1ff;
        b.vtime = 0x1ff;
        b.fast_rom = false;
        b.hdma_enable = 0;
        b.nmi_flag = false;
        b.irq_flag = false;
        b.timing.nmi_request = false;
        b.ppu.force_blank = true;
        self.cpu.nmi_pending = false;
        self.cpu.irq_line = false;
        self.bus.cart.reset_chip();
        self.cpu.reset(&mut self.bus);
    }

    /// Run until the PPU finishes a picture (the start of vertical blank).
    pub fn run_frame(&mut self) {
        self.bus.timing.frame_ready = false;
        while !self.bus.timing.frame_ready {
            self.step();
        }
    }

    // ---------- save states (src/state.rs) ----------

    /// Make a save state: everything needed to come back to this exact moment.
    pub fn save_state(&mut self) -> Vec<u8> {
        let mut s = State::for_saving();
        // Which game this is for, so it can't be loaded into a different one.
        s.val("game.fingerprint", &mut self.bus.cart.fingerprint());
        s.val("game.title", &mut self.bus.cart.header.title.as_bytes().to_vec());
        self.state(&mut s);
        s.to_bytes()
    }

    /// Go back to the moment a save state was made. If the state is for another game, or
    /// damaged, nothing changes and you get a message saying why.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let mut s = State::from_bytes(data)?;
        if let Some(fp) = s.raw("game.fingerprint")
            && fp != self.bus.cart.fingerprint().to_le_bytes() {
            let title = s.raw("game.title").and_then(|t| t.get(4..)).map(String::from_utf8_lossy).unwrap_or_default();
            return Err(format!("that save state is for a different game ({})", title.trim()));
        }
        s.val("game.fingerprint", &mut 0u64);
        s.val("game.title", &mut Vec::<u8>::new());
        self.put_back(s)
    }

    /// A quick save state for rewind: no picture and no fingerprint (it never leaves memory).
    pub fn snapshot(&mut self) -> Vec<u8> {
        let mut s = State::for_saving();
        s.without_picture = true;
        self.state(&mut s);
        s.to_bytes()
    }

    /// Go back to a `snapshot`.
    pub fn load_snapshot(&mut self, data: &[u8]) -> Result<(), String> {
        let mut s = State::from_bytes(data)?;
        s.without_picture = true;
        self.put_back(s)
    }

    fn put_back(&mut self, mut s: State) -> Result<(), String> {
        // Keep a copy of how things are now, in case the state turns out to be damaged
        // halfway through (then we put this copy back, so you never get a half-loaded mess).
        let before = self.snapshot();
        let picture = self.bus.ppu.framebuffer.clone();
        self.state(&mut s);
        if let Some(bad) = s.broken().first() {
            let msg = format!("that save state is damaged ({bad} doesn't make sense)");
            let mut undo = State::from_bytes(&before).expect("our own snapshot");
            undo.without_picture = true;
            self.state(&mut undo);
            self.bus.ppu.framebuffer = picture;
            return Err(msg);
        }
        // Sound made before the jump would play after it: throw it away.
        self.bus.apu.take_samples();
        self.last_state_unused = s.unused();
        Ok(())
    }
}

impl Save for Snes {
    fn state(&mut self, s: &mut State) {
        s.sub("cpu", &mut self.cpu);
        s.sub("bus", &mut self.bus);
    }
}
