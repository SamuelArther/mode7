//! Turns machine code back into readable 65816 assembly, for traces and debugging.

/// The name of every opcode, in order $00-$FF.
pub const MNEMONICS: [&str; 256] = [
    // x0     x1     x2     x3     x4     x5     x6     x7     x8     x9     xA     xB     xC     xD     xE     xF
    "BRK", "ORA", "COP", "ORA", "TSB", "ORA", "ASL", "ORA", "PHP", "ORA", "ASL", "PHD", "TSB", "ORA", "ASL", "ORA", // 0x
    "BPL", "ORA", "ORA", "ORA", "TRB", "ORA", "ASL", "ORA", "CLC", "ORA", "INC", "TCS", "TRB", "ORA", "ASL", "ORA", // 1x
    "JSR", "AND", "JSL", "AND", "BIT", "AND", "ROL", "AND", "PLP", "AND", "ROL", "PLD", "BIT", "AND", "ROL", "AND", // 2x
    "BMI", "AND", "AND", "AND", "BIT", "AND", "ROL", "AND", "SEC", "AND", "DEC", "TSC", "BIT", "AND", "ROL", "AND", // 3x
    "RTI", "EOR", "WDM", "EOR", "MVP", "EOR", "LSR", "EOR", "PHA", "EOR", "LSR", "PHK", "JMP", "EOR", "LSR", "EOR", // 4x
    "BVC", "EOR", "EOR", "EOR", "MVN", "EOR", "LSR", "EOR", "CLI", "EOR", "PHY", "TCD", "JML", "EOR", "LSR", "EOR", // 5x
    "RTS", "ADC", "PER", "ADC", "STZ", "ADC", "ROR", "ADC", "PLA", "ADC", "ROR", "RTL", "JMP", "ADC", "ROR", "ADC", // 6x
    "BVS", "ADC", "ADC", "ADC", "STZ", "ADC", "ROR", "ADC", "SEI", "ADC", "PLY", "TDC", "JMP", "ADC", "ROR", "ADC", // 7x
    "BRA", "STA", "BRL", "STA", "STY", "STA", "STX", "STA", "DEY", "BIT", "TXA", "PHB", "STY", "STA", "STX", "STA", // 8x
    "BCC", "STA", "STA", "STA", "STY", "STA", "STX", "STA", "TYA", "STA", "TXS", "TXY", "STZ", "STA", "STZ", "STA", // 9x
    "LDY", "LDA", "LDX", "LDA", "LDY", "LDA", "LDX", "LDA", "TAY", "LDA", "TAX", "PLB", "LDY", "LDA", "LDX", "LDA", // Ax
    "BCS", "LDA", "LDA", "LDA", "LDY", "LDA", "LDX", "LDA", "CLV", "LDA", "TSX", "TYX", "LDY", "LDA", "LDX", "LDA", // Bx
    "CPY", "CMP", "REP", "CMP", "CPY", "CMP", "DEC", "CMP", "INY", "CMP", "DEX", "WAI", "CPY", "CMP", "DEC", "CMP", // Cx
    "BNE", "CMP", "CMP", "CMP", "PEI", "CMP", "DEC", "CMP", "CLD", "CMP", "PHX", "STP", "JML", "CMP", "DEC", "CMP", // Dx
    "CPX", "SBC", "SEP", "SBC", "CPX", "SBC", "INC", "SBC", "INX", "SBC", "NOP", "XBA", "CPX", "SBC", "INC", "SBC", // Ex
    "BEQ", "SBC", "SBC", "SBC", "PEA", "SBC", "INC", "SBC", "SED", "SBC", "PLX", "XCE", "JSR", "SBC", "INC", "SBC", // Fx
];

/// How an instruction finds its operand.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Implied,       // nothing
    Accumulator,   // A
    ImmediateM,    // #$12 or #$1234, depending on the M flag
    ImmediateX,    // #$12 or #$1234, depending on the X flag
    Immediate8,    // #$12 always (REP, SEP, BRK, COP, WDM)
    Direct,        // $12
    DirectX,       // $12,X
    DirectY,       // $12,Y
    DirectInd,     // ($12)
    DirectXInd,    // ($12,X)
    DirectIndY,    // ($12),Y
    DirectIndLong, // [$12]
    DirectIndLongY,// [$12],Y
    Absolute,      // $1234
    AbsoluteX,     // $1234,X
    AbsoluteY,     // $1234,Y
    AbsoluteInd,   // ($1234)
    AbsoluteXInd,  // ($1234,X)
    AbsoluteIndLong,// [$1234]
    Long,          // $123456
    LongX,         // $123456,X
    Stack,         // $12,S
    StackIndY,     // ($12,S),Y
    Relative,      // branch, 8-bit offset
    RelativeLong,  // branch, 16-bit offset
    BlockMove,     // $12,$34 (MVN/MVP)
}

/// The addressing mode of each opcode.
pub fn mode_of(opcode: u8) -> Mode {
    use Mode::*;
    match opcode {
        0x00 | 0x02 | 0x42 | 0xc2 | 0xe2 => Immediate8,
        0x0a | 0x1a | 0x2a | 0x3a | 0x4a | 0x6a => Accumulator,
        0x20 | 0x4c => Absolute,
        0x22 | 0x5c => Long,
        0x6c => AbsoluteInd,
        0x7c | 0xfc => AbsoluteXInd,
        0xdc => AbsoluteIndLong,
        0x44 | 0x54 => BlockMove,
        0x82 => RelativeLong,
        0x62 => RelativeLong, // PER
        0xf4 => Absolute,     // PEA
        0xd4 => DirectInd,    // PEI
        0xa0 | 0xa2 | 0xc0 | 0xe0 => ImmediateX,
        0x89 => ImmediateM,
        op if op & 0x1f == 0x10 => Relative,
        0x80 => Relative,
        0x14 => Direct,   // TRB dp
        0x1c => Absolute, // TRB abs
        0x96 | 0xb6 => DirectY,
        0xbe => AbsoluteY,
        // group one (ORA AND EOR ADC STA LDA CMP SBC): the low 5 bits pick the mode
        op if op & 0x03 == 0x01 || matches!(op & 0x1f, 0x03 | 0x07 | 0x0f | 0x12 | 0x13 | 0x17 | 0x1f) => {
            match op & 0x1f {
                0x01 => DirectXInd, 0x03 => Stack, 0x05 => Direct, 0x07 => DirectIndLong,
                0x09 => ImmediateM, 0x0d => Absolute, 0x0f => Long, 0x11 => DirectIndY,
                0x12 => DirectInd, 0x13 => StackIndY, 0x15 => DirectX, 0x17 => DirectIndLongY,
                0x19 => AbsoluteY, 0x1d => AbsoluteX, _ => LongX,
            }
        }
        // the rest follow the same column pattern
        op => match op & 0x1f {
            0x04 | 0x05 | 0x06 => Direct,
            0x0c | 0x0d | 0x0e => Absolute,
            0x14 | 0x15 | 0x16 => DirectX,
            0x1c | 0x1d | 0x1e => AbsoluteX,
            _ => Implied,
        },
    }
}

/// How many bytes an instruction takes, given the M and X flags.
pub fn length(opcode: u8, m8: bool, x8: bool) -> usize {
    use Mode::*;
    match mode_of(opcode) {
        Implied | Accumulator => 1,
        ImmediateM => if m8 { 2 } else { 3 },
        ImmediateX => if x8 { 2 } else { 3 },
        Immediate8 | Direct | DirectX | DirectY | DirectInd | DirectXInd | DirectIndY
        | DirectIndLong | DirectIndLongY | Stack | StackIndY | Relative => 2,
        Absolute | AbsoluteX | AbsoluteY | AbsoluteInd | AbsoluteXInd | AbsoluteIndLong
        | RelativeLong | BlockMove => 3,
        Long | LongX => 4,
    }
}

/// Write out one instruction as text. `bytes` holds the instruction's bytes (opcode first),
/// `pc` is where it sits in its bank (needed to show where branches go).
pub fn disassemble(bytes: &[u8], pc: u16, m8: bool, x8: bool) -> String {
    use Mode::*;
    let op = bytes[0];
    let b = |i: usize| *bytes.get(i).unwrap_or(&0) as u32;
    let w = b(1) | b(2) << 8;
    let l = w | b(3) << 16;
    let name = MNEMONICS[op as usize];
    let len = length(op, m8, x8) as u16;
    let operand = match mode_of(op) {
        Implied => String::new(),
        Accumulator => "A".into(),
        ImmediateM | ImmediateX => if len == 3 { format!("#${w:04X}") } else { format!("#${:02X}", b(1)) },
        Immediate8 => format!("#${:02X}", b(1)),
        Direct => format!("${:02X}", b(1)),
        DirectX => format!("${:02X},X", b(1)),
        DirectY => format!("${:02X},Y", b(1)),
        DirectInd => format!("(${:02X})", b(1)),
        DirectXInd => format!("(${:02X},X)", b(1)),
        DirectIndY => format!("(${:02X}),Y", b(1)),
        DirectIndLong => format!("[${:02X}]", b(1)),
        DirectIndLongY => format!("[${:02X}],Y", b(1)),
        Absolute => format!("${w:04X}"),
        AbsoluteX => format!("${w:04X},X"),
        AbsoluteY => format!("${w:04X},Y"),
        AbsoluteInd => format!("(${w:04X})"),
        AbsoluteXInd => format!("(${w:04X},X)"),
        AbsoluteIndLong => format!("[${w:04X}]"),
        Long => format!("${l:06X}"),
        LongX => format!("${l:06X},X"),
        Stack => format!("${:02X},S", b(1)),
        StackIndY => format!("(${:02X},S),Y", b(1)),
        Relative => format!("${:04X}", pc.wrapping_add(2).wrapping_add(b(1) as i8 as i16 as u16)),
        RelativeLong => format!("${:04X}", pc.wrapping_add(3).wrapping_add(w as u16)),
        BlockMove => format!("${:02X},${:02X}", b(2), b(1)),
    };
    if operand.is_empty() { name.to_string() } else { format!("{name} {operand}") }
}
