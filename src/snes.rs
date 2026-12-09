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
        // Hand the interrupt wires over to the CPU, as they were just before the last cycle
        // of the instruction (that's when the real CPU looks at them). Something that
        // happens during the last cycle is seen after the NEXT instruction.
        if self.bus.poll_nmi {
            self.bus.poll_nmi = false;
            self.bus.timing.nmi_request = false;
            self.cpu.nmi_pending = true;
        }
        // Let the cartridge's extra chip (if any) catch up; it can pull the IRQ wire too.
        self.bus.cart.run_chip(self.bus.master_clock);
        self.cpu.irq_line = self.bus.poll_irq || self.bus.cart.chip_irq();
        // Let the sound computer catch up.
        self.bus.apu.run_until(self.bus.master_clock);
    }

    /// The sound made so far: interleaved stereo 16-bit samples (left, right, ...) at 32 kHz.
    /// MSU-1 music, if the game has some, is mixed in.
    pub fn take_samples(&mut self) -> Vec<i16> {
        let mut samples = self.bus.apu.take_samples();
        if let Some(msu) = &mut self.bus.cart.msu1 { msu.mix_into(&mut samples, self.bus.master_clock); }
        samples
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
        if let Some(msu) = &mut self.bus.cart.msu1 { msu.forget_waiting(); }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A cartridge full of NOPs at $8000, with the IRQ vector (emulation mode) at $9000.
    fn nop_snes() -> Snes {
        let mut rom = vec![0xeau8; 0x8000];
        rom[0x7ffc..0x7ffe].copy_from_slice(&[0x00, 0x80]); // reset -> $8000
        rom[0x7ffe..0x8000].copy_from_slice(&[0x00, 0x90]); // IRQ/BRK -> $9000
        rom[0x7fd5] = 0x20;
        Snes::new(Cart::from_bytes(rom).unwrap())
    }

    /// Where the IRQ came back to (the return address it pushed).
    fn irq_return(s: &Snes) -> u16 {
        u16::from_le_bytes([s.bus.wram[0x1fe], s.bus.wram[0x1ff]])
    }

    #[test]
    fn one_more_instruction_runs_after_cli() {
        let mut s = nop_snes();
        s.bus.wram[..0x200].fill(0);
        s.bus.rom_patch(0x8000, 0x58); // CLI
        s.bus.irq_flag = true;
        s.step(); // CLI
        s.step(); // the NOP after it still runs
        assert_eq!(s.cpu.pc, 0x8002);
        s.step(); // now the IRQ
        assert_eq!(s.cpu.pc, 0x9000);
        assert_eq!(irq_return(&s), 0x8002);
    }

    /// The CPU looks at the IRQ wire just before an instruction's last cycle. A NOP is an
    /// 8-cycle opcode read then a 6-cycle idle cycle; starting at h=1000 the idle cycle
    /// starts at 1008. The CPU sees the IRQ 4 cycles after the flag goes up, so a flag at
    /// 1002 (HTIME 247) is in time, and one at 1006 (HTIME 248) waits for the next NOP.
    #[test]
    fn irqs_are_seen_just_before_the_last_cycle() {
        for (htime, taken_after) in [(247u16, 0x8001u16), (248, 0x8002)] {
            let mut s = nop_snes();
            s.cpu.p &= !crate::cpu::FLAG_I;
            s.cpu.irq_blocked = false;
            s.bus.nmitimen = 0x10;
            s.bus.htime = htime; // the IRQ is 14 + HTIME*4 cycles into the line
            s.bus.timing.v = 50;
            s.bus.timing.h = 1000;
            s.bus.irq_flag = false;
            s.cpu.pc = 0x8000;
            while s.cpu.pc != 0x9000 { s.step(); }
            assert_eq!(irq_return(&s), taken_after, "HTIME {htime}");
        }
    }
}
