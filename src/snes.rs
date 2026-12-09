//! The whole console wired together: the CPU plus everything on its bus.
//!
//! The CPU, memory, cartridge, math unit, DMA, the picture chip (PPU) with its timing,
//! and the controllers. The sound computer (SPC700 + DSP) plugs in here too.

use crate::bus::Bus;
use crate::cart::Cart;
use crate::cpu::Cpu;

pub struct Snes {
    pub cpu: Cpu,
    pub bus: Bus,
}

impl Snes {
    /// Plug in a cartridge and press the power button.
    pub fn new(cart: Cart) -> Snes {
        let mut snes = Snes { cpu: Cpu::new(), bus: Bus::new(cart) };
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
}
