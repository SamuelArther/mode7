//! Whole-console tests for the cartridge chips, with hand-assembled programs (no game ROMs
//! needed). The Super FX is also tested by PeterLemon's test ROMs (tests/test_roms.rs).

use mode7::cart::Cart;
use mode7::snes::Snes;

/// A 1 MB LoROM cartridge with a header for the given cartridge type ($FFD6), and the
/// SNES code at $00:8000.
fn cartridge(cart_type: u8, pieces: &[(usize, &[u8])]) -> Vec<u8> {
    let mut rom = vec![0u8; 0x10_0000];
    rom[0x7fc0..0x7fd5].copy_from_slice(b"MODE7 CHIP TEST      ");
    rom[0x7fd5] = 0x23;
    rom[0x7fd6] = cart_type;
    rom[0x7fd7] = 0x0a;
    rom[0x7fd8] = 0x03; // 8 KB of save RAM / BW-RAM
    rom[0x7fd9] = 0x01;
    rom[0x7ffc] = 0x00; // reset vector $8000
    rom[0x7ffd] = 0x80;
    rom[0x7fee] = 0x00; // native IRQ vector $8100
    rom[0x7fef] = 0x81;
    for (at, bytes) in pieces {
        rom[*at..*at + bytes.len()].copy_from_slice(bytes);
    }
    rom
}

/// The SNES starts the SA-1; the SA-1 sends a message and an IRQ, and asks the SNES to use
/// its own IRQ vector ($8200 instead of the cartridge's $8100).
#[test]
fn sa1_and_snes_talk() {
    let snes_code: &[u8] = &[
        0x78, 0x18, 0xfb, // SEI ; CLC ; XCE (native mode)
        0xa9, 0x00, 0x8d, 0x03, 0x22, // SA-1 reset vector = $9000
        0xa9, 0x90, 0x8d, 0x04, 0x22,
        0xa9, 0x80, 0x8d, 0x01, 0x22, // SIE: let the SA-1 interrupt the SNES
        0xa9, 0x00, 0x8d, 0x00, 0x22, // CCNT: let go of the SA-1's reset
        0x58, // CLI
        0x80, 0xfe, // BRA *
    ];
    // The cartridge's IRQ handler (shouldn't run) and the SA-1's one.
    let irq_8100: &[u8] = &[0xa9, 0x01, 0x8f, 0x00, 0x00, 0x7e, 0x40]; // LDA #1 ; STA $7E0000 ; RTI
    let irq_8200: &[u8] = &[
        0xad, 0x00, 0x23, 0x8f, 0x01, 0x00, 0x7e, // LDA $2300 ; STA $7E0001
        0xa9, 0x80, 0x8d, 0x02, 0x22, // SIC: clear the IRQ
        0x40, // RTI
    ];
    let sa1_code: &[u8] = &[
        0xa9, 0x00, 0x8d, 0x0e, 0x22, // SIV = $8200
        0xa9, 0x82, 0x8d, 0x0f, 0x22,
        0xa9, 0xc5, 0x8d, 0x09, 0x22, // SCNT: message 5, use SIV, IRQ to the SNES
        0x80, 0xfe,
    ];
    let rom = cartridge(0x35, &[(0, snes_code), (0x100, irq_8100), (0x200, irq_8200), (0x1000, sa1_code)]);
    let cart = Cart::from_bytes(rom).unwrap();
    assert_eq!(cart.chip_name(), Some("SA-1"));
    let mut snes = Snes::new(cart);
    for _ in 0..2000 { snes.step(); }
    assert_eq!(snes.bus.wram[1], 0xc5, "the SA-1's IRQ ran the handler from SIV, which read SFR");
    assert_eq!(snes.bus.wram[0], 0, "the cartridge's own IRQ vector wasn't used");
}

/// The SNES starts a Super FX program and gets the IRQ the chip sends when it stops.
/// While the chip owns the ROM the SNES can't run code from it, so (like real games) the
/// SNES waits in WRAM.
#[test]
fn super_fx_irq_reaches_the_snes() {
    let reset_code: &[u8] = &[0x78, 0x18, 0xfb, 0x5c, 0x00, 0x02, 0x7e]; // SEI ; CLC ; XCE ; JML $7E0200
    let wram_code: &[u8] = &[
        0xa9, 0x01, 0x8d, 0x39, 0x30, // CLSR: 21 MHz
        0xa9, 0x18, 0x8d, 0x3a, 0x30, // SCMR: RON + RAN
        0x9c, 0x34, 0x30, // PBR = 0
        0x58, // CLI
        0xa9, 0x00, 0x8d, 0x1e, 0x30, // R15 = $9000: go
        0xa9, 0x90, 0x8d, 0x1f, 0x30,
        0x80, 0xfe, // BRA *
    ];
    // The IRQ comes after STOP, when the ROM is back, so the cartridge's vector ($8100) works:
    // LDA $3031 (clears the IRQ) ; LDA $3000 ; STA $7E0010 ; STP
    let irq_8100: &[u8] = &[0xad, 0x31, 0x30, 0xad, 0x00, 0x30, 0x8f, 0x10, 0x00, 0x7e, 0xdb];
    let gsu_code: &[u8] = &[0xa0, 0x2a, 0x00, 0x01]; // IBT R0,#$2A ; STOP ; NOP
    let rom = cartridge(0x14, &[(0, reset_code), (0x100, irq_8100), (0x1000, gsu_code)]);
    let cart = Cart::from_bytes(rom).unwrap();
    assert_eq!(cart.chip_name(), Some("Super FX"));
    let mut snes = Snes::new(cart);
    snes.bus.wram[0x200..0x200 + wram_code.len()].copy_from_slice(wram_code);
    for _ in 0..2000 { snes.step(); }
    assert_eq!(snes.bus.wram[0x10], 0x2a, "the IRQ handler ran and read R0");
    assert!(snes.cpu.stopped);
}

/// A LoROM cartridge for one of the "custom" chips: cartridge type $Fx and the sub type
/// at $FFBF (1 = ST010/ST011, 2 = ST018, $10 = CX4).
fn custom_cart(cart_type: u8, sub_type: u8, title: &[u8; 21]) -> Option<Cart> {
    let mut rom = cartridge(cart_type, &[]);
    rom[0x7fc0..0x7fd5].copy_from_slice(title);
    rom[0x7fd5] = 0x30;
    rom[0x7fbf] = sub_type;
    match Cart::from_bytes(rom) {
        Ok(c) => Some(c),
        Err(e) if e.contains("firmware") => {
            eprintln!("skipping: {e}");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

/// The ST010 (F1 Race of Champions II) running Seta's firmware. The SNES writes a command
/// number to RAM $0020 and sets bit 7 of $0021; the chip clears it when it's done.
/// Command 6 multiplies $0000 by $0002 into $0010-$0013 (the chip's multiplier always
/// doubles, and the firmware passes that on).
#[test]
fn st010_multiplies_and_keeps_its_ram() {
    let Some(mut cart) = custom_cart(0xf6, 0x01, b"F1 ROC II            ") else { return };
    assert_eq!(cart.chip_name(), Some("ST010"));
    let mut now = 2_000_000;
    cart.run_chip(now);
    // At power-on the firmware hands the SNES a 16-bit number (DR) and waits for it to be read.
    assert_eq!(cart.cpu_read(0x60, 0x0001, now), Some(0x80), "SR: RQM, a number is waiting");
    cart.cpu_read(0x60, 0x0000, now);
    cart.cpu_read(0x60, 0x0000, now);
    for (a, b, product) in [(3i16, 5i16, 30i32), (-2, 3, -12), (0x1234, 0x5678, 0x1234 * 0x5678 * 2)] {
        for (at, v) in [(0x0000, a as u16), (0x0002, b as u16), (0x0020, 0x8006)] {
            cart.cpu_write(0x68, at, v as u8, now);
            cart.cpu_write(0x68, at + 1, (v >> 8) as u8, now);
        }
        let mut done = false;
        for _ in 0..100 {
            now += 1000;
            if cart.cpu_read(0x68, 0x0021, now).unwrap() & 0x80 == 0 { done = true; break; }
        }
        assert!(done, "the command finished");
        let r: Vec<u8> = (0x10..0x14).map(|at| cart.cpu_read(0x68, at, now).unwrap()).collect();
        assert_eq!(i32::from_le_bytes(r.try_into().unwrap()), product, "{a} x {b} (x 2)");
    }
    // Its RAM is the battery save.
    cart.cpu_write(0x68, 0x0800, 0x77, now);
    cart.sync_battery();
    assert_eq!(cart.sram[0x800], 0x77);
}

/// The ST018 (Hayazashi Nidan Morita Shogi 2) running Seta's firmware on our ARM CPU: its
/// two self tests pass, and it adds up its own 128 KB program and 32 KB of tables (as
/// 32-bit numbers) and sends the sums back byte by byte, low byte first.
#[test]
fn st018_self_tests_and_checksums() {
    let Some(mut cart) = custom_cart(0xf5, 0x02, b"MORITA SHOGI 2       ") else { return };
    assert_eq!(cart.chip_name(), Some("ST018"));
    let firmware = std::fs::read(mode7::cart::firmware_dir().join("st018.rom")).unwrap();
    let sum = |bytes: &[u8]| bytes.chunks(4).fold(0u32, |s, w| s.wrapping_add(u32::from_le_bytes(w.try_into().unwrap())));
    let mut now = 0u64;
    let mut ask = |cart: &mut Cart, command: u8, answer_bytes: usize| -> Vec<u8> {
        cart.cpu_write(0, 0x3802, command, now);
        let mut answer = Vec::new();
        for _ in 0..20_000 {
            now += 2000;
            if cart.cpu_read(0, 0x3804, now).unwrap() & 1 != 0 {
                answer.push(cart.cpu_read(0, 0x3800, now).unwrap());
                if answer.len() == answer_bytes { break; }
            }
        }
        answer
    };
    assert_eq!(ask(&mut cart, 0xf1, 1), [0], "self test 1 (it fills the RAM)");
    assert_eq!(ask(&mut cart, 0xf2, 1), [0], "self test 2 (the RAM still holds what test 1 wrote)");
    assert_eq!(ask(&mut cart, 0xf5, 4), sum(&firmware[..0x20000]).to_le_bytes(), "program checksum");
    assert_eq!(ask(&mut cart, 0xf6, 4), sum(&firmware[0x20000..]).to_le_bytes(), "table checksum");
}

/// The ST011 (Hayazashi Nidan Morita Shogi) running Seta's firmware: at power-on it switches
/// its data port to 8 bits and waits for a command byte. Command $F1 is its RAM self test:
/// it fills all 2048 numbers of RAM, checks them, and answers 0 (or $FF and where it broke).
/// (Its shogi commands aren't documented anywhere, so this is what we can check without the game.)
#[test]
fn st011_ram_self_test() {
    let Some(mut cart) = custom_cart(0xf6, 0x01, b"MORITA SHOGI         ") else { return };
    assert_eq!(cart.chip_name(), Some("ST011"));
    let mut now = 2_000_000;
    cart.run_chip(now);
    assert_eq!(cart.cpu_read(0x60, 0x0001, now), Some(0xc4), "SR: waiting, 8-bit port");
    cart.cpu_write(0x60, 0x0000, 0xf1, now);
    assert_eq!(cart.cpu_read(0x60, 0x0001, now).unwrap() & 0x80, 0, "busy");
    let mut answer = None;
    for _ in 0..100 {
        now += 10_000;
        if cart.cpu_read(0x60, 0x0001, now).unwrap() & 0x80 != 0 {
            answer = cart.cpu_read(0x60, 0x0000, now);
            break;
        }
    }
    assert_eq!(answer, Some(0x00), "the RAM self test passed");
}

/// The MSU-1 (src/msu1.rs): a little program reads the data file through $2001, reads the
/// "S-MSU1" sign, and starts track 0 at full volume. The bytes land in WRAM and the
/// track's samples come out mixed into the SNES's sound.
#[test]
fn msu1_data_and_music() {
    let dir = std::env::temp_dir().join(format!("mode7-msu1-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let code: &[u8] = &[
        0x78, 0x18, 0xfb, // SEI ; CLC ; XCE
        0xa9, 0x05, 0x8d, 0x00, 0x20, // seek to 5: $2000 = 5
        0x9c, 0x01, 0x20, 0x9c, 0x02, 0x20, 0x9c, 0x03, 0x20, // $2001-$2003 = 0 (go)
        0xad, 0x01, 0x20, 0x8d, 0x00, 0x01, // LDA $2001 ; STA $0100
        0xad, 0x01, 0x20, 0x8d, 0x01, 0x01, // LDA $2001 ; STA $0101
        0xad, 0x02, 0x20, 0x8d, 0x10, 0x01, // the sign: $2002 -> $0110
        0xad, 0x07, 0x20, 0x8d, 0x11, 0x01, // $2007 -> $0111
        0x9c, 0x04, 0x20, 0x9c, 0x05, 0x20, // track 0
        0xa9, 0xff, 0x8d, 0x06, 0x20, // full volume
        0xa9, 0x03, 0x8d, 0x07, 0x20, // play + repeat
        0x80, 0xfe, // BRA *
    ];
    let rom = cartridge(0x00, &[(0, code)]);
    std::fs::write(dir.join("msu.sfc"), &rom).unwrap();
    std::fs::write(dir.join("msu.msu"), (0..64u8).map(|i| i * 3).collect::<Vec<u8>>()).unwrap();
    let mut pcm = b"MSU1".to_vec();
    pcm.extend(0u32.to_le_bytes());
    for _ in 0..1000 { pcm.extend(1000i16.to_le_bytes()); pcm.extend((-1000i16).to_le_bytes()); }
    std::fs::write(dir.join("msu-0.pcm"), &pcm).unwrap();

    let mut snes = Snes::new(Cart::load(&dir.join("msu.sfc")).unwrap());
    for _ in 0..10 { snes.run_frame(); }
    let wram = &snes.bus.wram;
    assert_eq!((wram[0x100], wram[0x101]), (15, 18), "data file bytes 5 and 6");
    assert_eq!((wram[0x110], wram[0x111]), (b'S', b'1'));
    let sound = snes.take_samples();
    assert!(sound.len() > 1000);
    // The console's own sound chip is silent here, so it's all MSU-1 music.
    let tail = &sound[sound.len() - 200..];
    assert!(tail.chunks(2).all(|lr| lr == [1000, -1000]), "{:?}", &tail[..8]);
    std::fs::remove_dir_all(&dir).ok();
}
