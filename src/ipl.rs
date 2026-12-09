//! The SPC700 boot ROM ("IPL"): 64 bytes at $FFC0-$FFFF, Mode7's own.
//!
//! Written clean-room from IPL-SPEC.md (a behavior-only description) and the SPC700
//! instruction set as implemented in src/spc700.rs. Nintendo's boot ROM, other emulators'
//! copies of it and disassemblies of it were never looked at. See CLEANROOM.md.
//!
//! What it does:
//! 1. SP = $EF, then fills $00-$EF with zero (counting X down from $EF).
//! 2. Says "ready": $AA in port 0, $BB in port 1.
//! 3. Waits for the SNES to put $CC in port 0.
//! 4. Command (`cmd`): reads the kick from port 0, the address from ports 2-3 into a pointer
//!    at $00-$01, and the command byte from port 1, then echoes the kick back on port 0.
//!    Command 0 = jump to the address. Anything else = a data block follows.
//! 5. Data block (`wait`): A holds the last value we put on port 0, Y the low byte of the
//!    next byte's index. While port 0 still reads A, nothing new has happened. When it
//!    reads Y, port 1 holds the next byte: store it at [$00]+Y, echo Y, Y += 1 (and when Y
//!    wraps, bump the pointer's high byte, so blocks can be any length). Any other value
//!    is the kick of the next command.
//!
//! The pointer lives at $00-$01, so a block that writes over $00-$01 itself would send its
//! own later bytes somewhere else.
//!
//! The SPC700 starts at the address in $FFFE-$FFFF, which is $FFC0, the first byte here.

/// The program. Each line: address, bytes, instruction, what it's for.
pub static IPL_ROM: [u8; 64] = [
    // ---- set up: stack, then zero $00-$EF ----
    0xcd, 0xef,       // $FFC0  MOV X,#$EF       X = $EF
    0xbd,             // $FFC2  MOV SP,X         stack pointer = $EF (stack at $01EF)
    0xe8, 0x00,       // $FFC3  MOV A,#$00       the fill value
    0xc6,             // $FFC5  MOV (X),A        clear: zero the byte at $00XX
    0x1d,             // $FFC6  DEC X
    0xd0, 0xfc,       // $FFC7  BNE $FFC5        ...down to $01
    0xc6,             // $FFC9  MOV (X),A        X is 0 now: zero $00 too
    // ---- say "ready": $BBAA on ports 0-1 ----
    0x8f, 0xaa, 0xf4, // $FFCA  MOV $F4,#$AA     port 0 = $AA
    0x8f, 0xbb, 0xf5, // $FFCD  MOV $F5,#$BB     port 1 = $BB
    // ---- wait for the first kick ----
    0xe8, 0xcc,       // $FFD0  MOV A,#$CC
    0x2e, 0xf4, 0xfd, // $FFD2  CBNE $F4,$FFD2   loop until port 0 reads $CC
    // ---- cmd: a new command (port 0 holds its kick) ----
    0xf8, 0xf4,       // $FFD5  MOV X,$F4        X = the kick
    0xba, 0xf6,       // $FFD7  MOVW YA,$F6      YA = address from ports 2 (low) and 3 (high)
    0xda, 0x00,       // $FFD9  MOVW $00,YA      ...becomes the pointer at $00-$01
    0xe4, 0xf5,       // $FFDB  MOV A,$F5        A = command byte (sets Z if it's 0)
    0xd8, 0xf4,       // $FFDD  MOV $F4,X        acknowledge: echo the kick (flags untouched)
    0xf0, 0x19,       // $FFDF  BEQ $FFFA        command 0: go run the program
    0x7d,             // $FFE1  MOV A,X          A = last value we echoed (the kick)
    0x8d, 0x00,       // $FFE2  MOV Y,#$00       index of the block's first byte
    // ---- wait: data block loop ----
    0x64, 0xf4,       // $FFE4  CMP A,$F4        port 0 still what we last echoed?
    0xf0, 0xfc,       // $FFE6  BEQ $FFE4        ...then nothing new yet: keep waiting
    0x7e, 0xf4,       // $FFE8  CMP Y,$F4        is it the index we expect next?
    0xd0, 0xe9,       // $FFEA  BNE $FFD5        no: it's the kick of a new command
    0xe4, 0xf5,       // $FFEC  MOV A,$F5        A = the data byte from port 1
    0xd7, 0x00,       // $FFEE  MOV [$00]+Y,A    store it at pointer + Y
    0xcb, 0xf4,       // $FFF0  MOV $F4,Y        acknowledge: echo the index
    0xdd,             // $FFF2  MOV A,Y          A = last value we echoed
    0xfc,             // $FFF3  INC Y            next index
    0xd0, 0xee,       // $FFF4  BNE $FFE4        back to waiting
    0xab, 0x01,       // $FFF6  INC $01          Y wrapped: move the pointer up 256 bytes
    0x2f, 0xea,       // $FFF8  BRA $FFE4        back to waiting
    // ---- run: command 0 ----
    0x5d,             // $FFFA  MOV X,A          X = 0 (A is the zero command byte)
    0x1f, 0x00, 0x00, // $FFFB  JMP [!$0000+X]   jump to the address in the pointer
    // ---- reset vector ----
    0xc0, 0xff,       // $FFFE  start at $FFC0
];

#[cfg(test)]
mod tests {
    use super::IPL_ROM;
    use crate::apu::Apu;

    /// Run the SPC700 until the SNES side reads `value` on `port`.
    fn wait_for(apu: &mut Apu, port: usize, value: u8) {
        for _ in 0..200_000 {
            if apu.read_port(port) == value { return; }
            apu.step();
        }
        panic!("port {port} never became {value:02X} (it's {:02X})", apu.read_port(port));
    }

    /// The SNES writes a port, then a couple of SPC700 instructions go by before its next
    /// write (so the order the SNES writes things in matters, like on hardware).
    fn write(apu: &mut Apu, port: usize, value: u8) {
        apu.write_port(port, value);
        apu.step();
        apu.step();
    }

    /// Run `n` instructions and make sure the SNES-side ports didn't change.
    fn stays_put(apu: &mut Apu, n: usize) {
        let before: Vec<u8> = (0..4).map(|p| apu.read_port(p)).collect();
        for _ in 0..n { apu.step(); }
        let after: Vec<u8> = (0..4).map(|p| apu.read_port(p)).collect();
        assert_eq!(before, after, "the boot ROM answered when it should have kept waiting");
    }

    fn boot() -> Apu {
        let mut apu = Apu::new();
        wait_for(&mut apu, 0, 0xaa);
        wait_for(&mut apu, 1, 0xbb);
        apu
    }

    /// Send one command and wait for its acknowledgement.
    fn command(apu: &mut Apu, kick: u8, addr: u16, cmd: u8) {
        write(apu, 2, addr as u8);
        write(apu, 3, (addr >> 8) as u8);
        write(apu, 1, cmd);
        write(apu, 0, kick);
        wait_for(apu, 0, kick);
    }

    /// Upload one block the way a game does. Returns the kick for the next command:
    /// nonzero and at least 2 past the last index.
    fn send_block(apu: &mut Apu, kick: u8, addr: u16, data: &[u8]) -> u8 {
        command(apu, kick, addr, 1);
        for (i, &b) in data.iter().enumerate() {
            write(apu, 1, b);
            write(apu, 0, i as u8);
            wait_for(apu, 0, i as u8);
        }
        let next = (data.len() as u8).wrapping_add(1);
        if next == 0 { 2 } else { next }
    }

    /// Bytes that look random enough to catch a misplaced or repeated byte.
    fn pattern(len: usize, seed: u32) -> Vec<u8> {
        let mut x = seed;
        (0..len).map(|_| { x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345); (x >> 16) as u8 }).collect()
    }

    #[test]
    fn rom_shape() {
        assert_eq!(IPL_ROM.len(), 64);
        assert_eq!(&IPL_ROM[62..], &[0xc0, 0xff], "reset vector points at $FFC0");
    }

    /// After power on: SP = $EF, $00-$EF all zero (the power-on RAM has $FF in half of
    /// them), $BBAA on the ports, and nothing else in RAM touched.
    #[test]
    fn ready_signal_and_zeroed_page() {
        let fresh = Apu::new();
        assert!(fresh.bus.ram[..0xf0].iter().any(|&b| b != 0), "power-on RAM isn't all zero to begin with");
        let mut apu = boot();
        assert_eq!(apu.read_port(0), 0xaa);
        assert_eq!(apu.read_port(1), 0xbb);
        assert_eq!(apu.cpu.sp, 0xef);
        assert!(apu.bus.ram[..0xf0].iter().all(|&b| b == 0), "$00-$EF are zero");
        assert_eq!(&apu.bus.ram[0x100..], &fresh.bus.ram[0x100..], "nothing above page 0 is written");
        // And it sits there waiting for $CC.
        stays_put(&mut apu, 2_000);
    }

    /// Several blocks, one of them over 256 bytes and starting mid-page (so both the
    /// pointer + Y carry and the index wrap are crossed), land byte-exact, and nothing
    /// else in RAM changes.
    #[test]
    fn multi_block_upload() {
        let mut apu = boot();
        let blocks: [(u16, Vec<u8>); 4] = [
            (0x04f0, pattern(300, 1)),
            (0x1234, pattern(5, 2)),
            (0x2000, pattern(1000, 3)),
            (0x0300, pattern(1, 4)),
        ];
        let mut expected = apu.bus.ram.clone();
        let mut kick = 0xcc;
        for (addr, data) in &blocks {
            kick = send_block(&mut apu, kick, *addr, data);
            let a = *addr as usize;
            expected[a..a + data.len()].copy_from_slice(data);
        }
        for (addr, data) in &blocks {
            let a = *addr as usize;
            assert_eq!(&apu.bus.ram[a..a + data.len()], &data[..], "block at ${addr:04X}");
        }
        // The only other changes: the pointer at $00-$01, and the RAM under the ports
        // ($F4-$F7: writes to I/O registers land in the RAM beneath them too).
        for i in [0x00, 0x01, 0xf4, 0xf5, 0xf6, 0xf7] {
            expected[i] = apu.bus.ram[i];
        }
        let diff: Vec<usize> = (0..0x10000).filter(|&i| apu.bus.ram[i] != expected[i]).collect();
        assert!(diff.is_empty(), "only the blocks (and the pointer) changed, not {diff:04X?}");
    }

    /// Port 0 holding a value the boot ROM has already seen (or isn't waiting for) does
    /// nothing, no matter how long it sits there or what port 1 says.
    #[test]
    fn stale_port0_is_ignored() {
        let mut apu = boot();
        // Before the first kick: anything but $CC is ignored.
        write(&mut apu, 0, 0x55);
        stays_put(&mut apu, 2_000);
        assert_eq!(apu.read_port(0), 0xaa);

        // Start a block at $0800. The kick is still on port 0: no byte comes in.
        command(&mut apu, 0xcc, 0x0800, 1);
        let before = apu.bus.ram.clone();
        write(&mut apu, 1, 0x11);
        stays_put(&mut apu, 2_000);
        assert!(apu.bus.ram[..] == before[..], "the kick isn't a data byte");

        // Byte 0 goes in.
        write(&mut apu, 1, 0x22);
        write(&mut apu, 0, 0x00);
        wait_for(&mut apu, 0, 0x00);
        assert_eq!(apu.bus.ram[0x800], 0x22);

        // Port 0 still says 0, port 1 changes: the old index isn't a new byte.
        let before = apu.bus.ram.clone();
        write(&mut apu, 1, 0x33);
        stays_put(&mut apu, 2_000);
        assert!(apu.bus.ram[..] == before[..], "an index already acknowledged is not stored again");

        // Byte 1 goes in, at $0801, and the block carries on normally.
        write(&mut apu, 1, 0x44);
        write(&mut apu, 0, 0x01);
        wait_for(&mut apu, 0, 0x01);
        assert_eq!(&apu.bus.ram[0x800..0x803], &[0x22, 0x44, before[0x802]]);
    }

    /// Command 0 jumps to the address, both after uploading a program and straight away
    /// to code that was already in RAM.
    #[test]
    fn jump_command() {
        // MOV A,#$5A ; MOV $F6,A ; MOV $F7,#$A5 ; BRA itself
        let program = [0xe8, 0x5a, 0xc4, 0xf6, 0x8f, 0xa5, 0xf7, 0x2f, 0xfe];

        // Upload it in two blocks, then jump.
        let mut apu = boot();
        let kick = send_block(&mut apu, 0xcc, 0x0600, &program[..4]);
        let kick = send_block(&mut apu, kick, 0x0604, &program[4..]);
        command(&mut apu, kick, 0x0600, 0);
        wait_for(&mut apu, 2, 0x5a);
        wait_for(&mut apu, 3, 0xa5);
        assert_eq!(apu.cpu.pc, 0x0607, "running the uploaded program's last loop");
        assert_eq!(apu.bus.ram[0x00], 0x00);
        assert_eq!(apu.bus.ram[0x01], 0x06);

        // The very first command can be the jump.
        let mut apu = boot();
        apu.bus.ram[0x7000..0x7000 + program.len()].copy_from_slice(&program);
        command(&mut apu, 0xcc, 0x7000, 0);
        wait_for(&mut apu, 2, 0x5a);
        wait_for(&mut apu, 3, 0xa5);
        assert_eq!(apu.cpu.pc, 0x7007);
        assert_eq!(apu.cpu.sp, 0xef, "the boot ROM doesn't use the stack");
    }
}
