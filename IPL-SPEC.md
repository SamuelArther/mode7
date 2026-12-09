# SPC700 boot ROM: behavior spec (for a clean-room rewrite)

This describes only what the boot ROM must DO, as seen from outside (the SNES CPU side and
the SPC700's RAM). It deliberately contains no code from the real boot ROM. Write your own
program from this description and public SPC700 instruction-set documentation.

## Where it lives
- 64 bytes mapped at $FFC0-$FFFF of the SPC700's address space while the boot ROM is enabled
  (control register $F1 bit 7, on at power-up). Reads of $FFC0-$FFFF return these bytes.
- The SPC700 starts at the address stored little-endian in $FFFE-$FFFF, so the last two bytes
  must be $C0, $FF (start at $FFC0). That leaves 62 bytes for the program.
- The four communication ports: the SPC700 reads what the SNES CPU wrote at $F4-$F7 (port 0-3)
  and writes values the SNES CPU reads back at $F4-$F7. Reading and writing the same port go to
  different latches.

## What it must do
1. **Set up:** stack pointer = $EF (stack at $01EF). Fill RAM $0000-$00EF with zero.
2. **Announce ready:** write $AA to port 0 and $BB to port 1. (The SNES waits to read $BBAA
   from ports 0-1.)
3. **Wait for the first kick:** loop until port 0 reads $CC.
4. **Handle a command.** Each command is: address in port 2 (low byte) and port 3 (high byte),
   a command byte in port 1, and the "kick" value in port 0. On a command:
   - read the address and the command byte;
   - write the kick value back to port 0 (this is the acknowledgement the SNES waits for);
   - if the command byte is **zero**: jump to the address (execution continues there; the boot
     ROM is finished).
   - if it's **nonzero**: a data block follows, to be stored starting at the address.
5. **Receive a data block.** Byte counter starts at 0. For each byte the SNES writes the data
   byte to port 1, then the counter's low 8 bits to port 0, then waits until it reads that same
   counter value back from port 0.
   - When port 0 changes to the expected counter value: read port 1, store it at
     (address + counter), write the counter value to port 0, counter += 1.
   - Blocks can be longer than 256 bytes (the counter's low byte wraps; the address must keep
     going up correctly).
   - When port 0 changes to a value that is NOT the expected counter value, that's the start of
     the next command (the SNES writes a value at least 2 higher than the last index, nonzero):
     go to step 4 with that value as the kick.
   - While port 0 still holds the value we last acknowledged, keep waiting (it's not new).
6. The SNES may send any number of blocks, then a zero command to start the uploaded program.

## Things to check
- The full mode7 test suite (`cargo test --release`), especially APU/SPC tests, .spc loading,
  save states, and games booting their sound driver.
- A game's sound driver upload, many bytes and several blocks, lands byte-exact in RAM.
- Size: exactly 64 bytes, $C0 $FF at the end.
- Some test expectations may have been recorded with the previous boot ROM (cycle-exact audio
  or state hashes). If one fails only because the new ROM takes a different number of cycles,
  do NOT just regenerate it: prove the difference is only boot-ROM timing (e.g. it also differs
  the same way with Nintendo's real ROM loaded, or the uploaded data and the post-boot state
  match), write that proof in the test, then update it.
