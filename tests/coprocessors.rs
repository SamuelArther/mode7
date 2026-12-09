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
