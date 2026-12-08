# Mode7

A from-scratch Super Nintendo emulator by Samuel. Part of the same family as
[HVC](https://github.com/SamuelArther/HVC), the NES emulator.

> Status: planned. Work starts after HVC and PSXP.

## The goal

The most accurate SNES emulator out there, built the HVC way: our own code, proven by testing, simple to
use.

Named after the SNES's famous **Mode 7** graphics mode, the rotating and scaling floor used in games like
*F-Zero*, *Super Mario Kart* and *Pilotwings*.

## What has to be built

| Part | What it is |
| --- | --- |
| CPU | Ricoh 5A22 (a 65816), with its DMA and HDMA |
| PPU | Both picture chips: backgrounds, sprites, Mode 7, color math, windows |
| SPC700 + DSP | The separate sound computer and its 8-voice sound chip |
| Cartridges | LoROM, HiROM, and special chips like the Super FX and SA-1 |

## License

Not decided yet.
