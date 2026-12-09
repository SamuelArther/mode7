# The SPC700 boot ROM: a clean-room rewrite

Mode7's built-in SPC700 boot ROM (the "IPL", `src/ipl.rs`) was written clean-room. This file
says what that means here, how it was done, and how it was checked.

## What the boot ROM does

The sound computer's CPU starts in a 64-byte program mapped at $FFC0-$FFFF. Mode7's version:

1. Sets the stack pointer to $EF and fills RAM $00-$EF with zero.
2. Puts $AA on port 0 and $BB on port 1, so the SNES reads $BBAA and knows the sound CPU is ready.
3. Waits for the SNES to write $CC to port 0.
4. Takes commands: an address in ports 2-3, a command byte in port 1, and a "kick" value in
   port 0, which it echoes back as the acknowledgement. Command 0 jumps to the address.
   Any other command starts a data block at that address.
5. Takes a data block one byte at a time. The SNES puts the byte in port 1 and its index
   (low 8 bits) in port 0. The boot ROM stores it at address + index and echoes the index.
   Blocks can be any length. A port-0 value it has already answered is ignored. Any other
   unexpected value is the kick of the next command.

The program itself, one commented instruction per line, is in `src/ipl.rs`.

## How it was written

Two separate sides:

- **The "dirty" side:** Samuel's main session, which had seen the previous boot ROM, wrote
  `IPL-SPEC.md`. It describes only what the boot ROM must do, as seen from the SNES side and
  in the sound CPU's RAM. It contains no code, no bytes, and no instruction sequence.
- **The clean side:** a fresh agent that had never seen the previous boot ROM wrote
  `src/ipl.rs` from that spec and the SPC700 instruction set. It chose its own layout
  (where the pointer lives, which registers hold what, how the clear loop and the block
  loop are built) and counted the branch offsets by hand.

### References the clean side used

- `IPL-SPEC.md`
- The SPC700 instruction set as Mode7 implements it: `src/spc700.rs` (opcodes, addressing
  modes, cycle counts, flags)
- The rest of the current working tree for how the APU and its ports work (`src/apu.rs`),
  so the tests could drive the real APU

### What the clean side never looked at

- Nintendo's boot ROM, in any form: bytes, hex dumps, disassemblies, or listings
- The git history, diffs, blame, or old versions of `src/apu.rs` or `src/ipl.rs`, and every
  other mode7 checkout
- Any other emulator's source (bsnes, higan, ares, snes9x, Mesen, or others)
- fullsnes's boot ROM section, and every web page about the boot ROM (it never searched the web)
- The internals of test ROMs that check the boot ROM

Any memory of the real ROM from training was deliberately set aside. The program was designed
from the spec.

## How it was verified

- Unit tests in `src/ipl.rs` drive the real APU (`mode7::apu::Apu`) through its ports the way
  the SNES does:
  - `rom_shape`: exactly 64 bytes, ending in $C0 $FF.
  - `ready_signal_and_zeroed_page`: $BBAA on the ports, SP = $EF, $00-$EF all zero (power-on
    RAM isn't), nothing above page 0 written, and it keeps waiting without $CC.
  - `multi_block_upload`: four blocks of 300, 5, 1000 and 1 bytes. The 300-byte block starts
    mid-page, so it crosses both a page boundary and the index wrap. Every byte lands
    exactly, and no other RAM changes except the pointer and the RAM under the ports.
  - `stale_port0_is_ignored`: a non-$CC value before the first kick, the kick still sitting
    on port 0 at the start of a block, and an already-acknowledged index all do nothing,
    even when port 1 changes.
  - `jump_command`: an uploaded program (sent in two blocks) runs after command 0. A program
    already in RAM runs when the very first command is a jump.
- The existing APU tests in `src/apu.rs` (boot to $BBAA, a game-style upload and run).
- The full suite, run strictly with `python tools/verify.py` (every required test ROM, game
  and firmware present, so nothing could skip): 206 passed, 0 failed, 1 ignored (the
  manual tool that makes save-state fixtures, which is never run as a test) across 12 test binaries. That includes the 5 new boot ROM tests,
  blargg's SPC700 tests (as before, the one check that fails is "verify IPL ROM", which
  only Nintendo's own ROM passes), gilyon's SPC test, the games that upload their sound
  drivers through the boot ROM, and the save-state replays.
- No test expectation (state hashes, recorded audio, save states) needed changing.

## History

An earlier version of Mode7's boot ROM was written while the real boot ROM's code was visible,
so it wasn't independent work. A review on 2026-12-09 caught this. That version has been
replaced by this clean-room rewrite, and its git history has been scrubbed. None of its bytes
are reproduced here or anywhere else in the repository.
