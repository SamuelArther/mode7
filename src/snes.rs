//! The whole console wired together: the CPU plus everything on its bus.
//!
//! For now that's the CPU, memory, cartridge, math unit and DMA. The picture chip (PPU)
//! and the sound computer (SPC700 + DSP) plug in here later.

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
    }
}
