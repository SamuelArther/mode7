# Mode7

A from-scratch Super Nintendo emulator by Samuel. Part of the same family as
[Sprite0](https://github.com/SamuelArther/Sprite0), the NES emulator.

> Status: the foundation is in. The 65816 CPU passes all 5,080,400 SingleStepTests
> (every register, every byte of memory, every bus cycle). Memory map, cartridges, the
> multiply/divide unit and DMA/HDMA are done.
>
> Pictures are in: the PPU draws all 8 background modes (including Mode 7 and hires),
> sprites, windows and color math, one scanline at a time, driven by a master-clock beam
> timer (H/V counters, NMI, IRQs, HDMA, DRAM refresh). 131 of PeterLemon's test ROMs match
> their reference screenshots pixel for pixel, and Super Mario World reaches its title screen.
>
> Sound is in: the SPC700 sound CPU passes all 256,000 SingleStepTests (every bus cycle),
> and the S-DSP plays all 8 voices with echo, step by step in the real chip's order.
>
> Cartridge chips are in: the Super FX (55 of PeterLemon's 58 Super FX test ROMs match their
> screenshots), the DSP-1/2/3/4, the SA-1, Seta's ST010/ST011 and ST018 (an ARM CPU), and
> Capcom's CX4 (the chips with built-in programs need your own firmware files).

## Playing

```
mode7 play game.sfc
mode7                          # no game named: pick one from a list of your games
mode7 romdir D:\Games\SNES      # where that list comes from (just `mode7 romdir` shows it)
```

The games folder starts out as `~/Games/SNES` and is kept in `~/.mode7/config.json`. In the list, type a
game's number to play it, or part of its name to search.

| Keyboard | Xbox controller | SNES |
| --- | --- | --- |
| arrow keys | d-pad or left stick | d-pad |
| Z / X | A / B | B / A |
| A / S | X / Y | Y / X |
| Q / W | LB / RB (or the triggers) | L / R |
| Enter | Start | Start |
| Right Shift or Backspace | Back | Select |

A second controller plays as player 2. **Esc** quits, **F2** is the reset button, **F11** (or Alt+Enter)
switches fullscreen, and **F3** flips the picture's shape (below). Battery saves go in `~/.mode7/saves/<game>.srm`, saved about a second after
the game writes them (and when you quit).

**Picture shape.** A real SNES draws pixels a little wider than they are tall (8:7), so on a TV
the 256x224 picture comes out 4:3. That's how Mode7 shows it unless you say `--aspect native`,
which shows square pixels instead (256x224 exactly as stored, a bit narrower). **F3** flips between
the two while you play. Hires and interlaced pictures (512 wide, 448 tall) keep the same shape in
both, and saved pictures (`--dump`, `MODE7_DUMP_DIR`) are always the raw pixels.

**F5** makes a save state (a snapshot of the exact moment, kept in `~/.mode7/states/<game>.m7s`,
one per game) and **F9** jumps back to it. A state has everything in it: both CPUs, the picture
chip, the sound chip, and the cartridge's extra chip. The promise: a save state made by any Mode7
version keeps loading in every later version.

Hold **R** to rewind (up to 10 seconds back) and **Tab** to fast-forward (4 times as fast, no sound).

Testing without a window: `mode7 play game.sfc --hidden --frames 600 --dump 300,600 --wav out.wav --stats`,
and `MODE7_PAD=start@400,b@460` presses buttons on those frames. `MODE7_KEYS=f5@500,f9@900` presses
Mode7's own keys the same way (`tab@300-400` holds Tab for those frames).

## Cartridge chips

Some games have an extra chip inside the cartridge. Mode7 finds out which one from the game's header.

| Chip | What it is | Games |
| --- | --- | --- |
| Super FX (GSU-1/GSU-2) | A fast 3D/graphics computer that draws into cartridge RAM | Star Fox, Stunt Race FX, Vortex, Dirt Trax FX, Doom, Yoshi's Island, Winter Gold |
| DSP-1 | A math chip (3D rotation and projection) | Pilotwings, Super Mario Kart, Suzuka 8 Hours, Ballz 3D, Super Air Diver, and about 12 more |
| DSP-2 / DSP-3 / DSP-4 | The same chip with other programs | Dungeon Master / SD Gundam GX / Top Gear 3000 |
| SA-1 | A second 65816 CPU, 3 times faster than the SNES's own | Super Mario RPG, Kirby Super Star, Kirby's Dream Land 3, PGA Tour 96, Marvelous, and about 30 more (mostly Japan-only) |
| ST010 / ST011 | Seta's bigger version of the DSP chip, with battery-backed RAM inside | F1 Race of Champions II / Hayazashi Nidan Morita Shogi |
| ST018 | A 21 MHz ARM CPU (an older cousin of the Game Boy Advance's) that plays shogi | Hayazashi Nidan Morita Shogi 2 |
| CX4 | Capcom's math chip that draws wireframes and turns sprites | Mega Man X2, Mega Man X3 |

The DSP, ST010/ST011, ST018 and CX4 chips run a program (or use tables) built into them at the factory.
Those belong to Nintendo, Seta and Capcom, so they aren't included. If you have copies, put them in
`~/.mode7/firmware/` (or the folder in `MODE7_FIRMWARE_DIR`): `dsp1b.rom` (most DSP-1 games), `dsp1.rom`
(Pilotwings), `dsp2.rom`, `dsp3.rom`, `dsp4.rom`, `st010.rom`, `st011.rom`, `st018.rom`, `cx4.rom`. For the
DSP and ST010/ST011, a copy stuck onto the end of the game file also works. Without it, the game won't start
and Mode7 says which file is missing.

The sound computer's tiny 64-byte start-up program (the IPL) is built in: Mode7 has its own, written from
scratch. If you put the real one in the firmware folder as `spc700.rom`, Mode7 uses that instead.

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

More test ROMs check themselves and write the answer on the screen (`tests/text_roms.rs`; where to get
them is at the top of that file), and `tests/undisbeliever.rs` runs undisbeliever's timing tests.

### Scoreboard

| Tests | Result |
| --- | --- |
| 65816 CPU, SingleStepTests | all 5,080,400 pass (registers, memory and every bus cycle) |
| SPC700 sound CPU, SingleStepTests | all 256,000 pass |
| PeterLemon's test ROMs (pictures) | 131 match pixel for pixel, 3 don't, 30 can't be compared (no screenshot, the screenshot needs controller input or MSU-1 files, or it isn't a real SNES picture: the original art, or stretched after it was taken) |
| blargg's SPC700/DSP tests | all pass but one check: the built-in IPL isn't Nintendo's, so "verify IPL ROM" fails (it passes with the real `spc700.rom`) |
| blargg's CPU/timer ROMs (exec_io, timers, mul/div timing, ADC/SBC...) | all pass |
| gilyon's cputest-basic, cputest-full, spctest | all pass |
| Sour's dma_irq_test | matches real hardware |
| byuu's snestest (DMA, HDMA, IRQ, NMI, VRAM), test_dmavalid, test_hdmadisable, test_mdrhdma, test_mul, test_hdmatiming, test_hdmasync | all pass |
| undisbeliever's timing tests | all pass |
| Overload's cx4test | all 7 pass |
| ST010 / ST011 / ST018 firmware | multiply, RAM self tests, and the ST018's own ROM checksums all come out right |

Still to fix: the 3 Super FX pictures above, where the screen comes on 2 lines early in the screenshot
(a DMA into the screen-brightness register on line 17, right next to HDMA).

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
| Cartridges | LoROM, HiROM, and special chips: Super FX, DSP-1/2/3/4, SA-1, ST010/ST011, ST018, CX4 |

## License

Not decided yet.
