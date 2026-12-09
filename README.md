# Mode7

A from-scratch Super Nintendo emulator by Samuel. Part of the same family as
[Sprite0](https://github.com/SamuelArther/Sprite0), the NES emulator.

> Status: the foundation is in. The 65816 CPU passes all 5,080,400 SingleStepTests
> (every register, every byte of memory, every bus cycle). Memory map, cartridges, the
> multiply/divide unit and DMA/HDMA are done.
>
> Pictures are in: the PPU draws all 8 background modes (including Mode 7 and hires),
> sprites, windows and color math, one scanline at a time, driven by a master-clock beam
> timer (H/V counters, NMI, IRQs, HDMA, DRAM refresh). 76 of PeterLemon's test ROMs match
> their reference screenshots pixel for pixel, and Super Mario World reaches its title screen.
>
> Sound is in: the SPC700 sound CPU passes all 256,000 SingleStepTests (every bus cycle),
> and the S-DSP plays all 8 voices with echo, step by step in the real chip's order.

## Playing

```
mode7 play game.sfc
```

| Keyboard | Xbox controller | SNES |
| --- | --- | --- |
| arrow keys | d-pad or left stick | d-pad |
| Z / X | A / B | B / A |
| A / S | X / Y | Y / X |
| Q / W | LB / RB (or the triggers) | L / R |
| Enter | Start | Start |
| Right Shift or Backspace | Back | Select |

A second controller plays as player 2. **Esc** quits, **F2** is the reset button, **F11** (or Alt+Enter)
switches fullscreen. Battery saves go in `~/.mode7/saves/<game>.srm`, saved about a second after
the game writes them (and when you quit).

Testing without a window: `mode7 play game.sfc --hidden --frames 600 --dump 300,600 --wav out.wav --stats`,
and `MODE7_PAD=start@400,b@460` presses buttons on those frames.

## Trying it

```
cargo build --release
target/release/mode7 game.sfc                  # show the cartridge header
target/release/mode7 game.sfc -n 1000 --trace  # run 1000 instructions, printing each one
target/release/mode7 game.sfc --frames 300 --dump shot.png   # run 300 frames, save the last picture (.png or .ppm)
target/release/mode7 --spc song.spc --wav song.wav --seconds 30   # play an .spc sound file into a .wav
```

## Testing

```
cargo test --release
```

The CPU test suite ([SingleStepTests/65816](https://github.com/SingleStepTests/65816)) is about
2.6 GB, so it isn't in git. Put its `v1` folder at `tests/data/65816/v1/` and the tests pick it up.

The sound CPU suite ([SingleStepTests/spc700](https://github.com/SingleStepTests/spc700)) is about
100 MB: `git clone --depth 1 https://github.com/SingleStepTests/spc700 tests/data/spc700`.

Free test ROMs with reference screenshots (not in git either):

```
git clone --depth 1 https://github.com/PeterLemon/SNES.git tests/roms/peterlemon
cargo test --release --test test_roms -- --nocapture
```

It prints PASS/FAIL/SKIP for each ROM and saves our pictures in `tests/roms/out/`.

## The goal

The most accurate SNES emulator out there, built the Sprite0 way: our own code, proven by testing, simple to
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
