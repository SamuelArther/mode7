//! Whole sound-system tests: a little music program for the SPC700 that we write
//! ourselves (so no game files needed). It plays a C major scale, one note every
//! quarter second, timed with timer 0, using a sine-ish BRR sample.
//!
//! We run it two ways:
//! 1. As a .spc file (a snapshot of the sound computer), loaded straight into the APU.
//! 2. Uploaded by a real 65816 program in a tiny test cartridge, through ports
//!    $2140-$2143 and the boot ROM, the way every SNES game does it.
//! Then we listen to the result: each note has to come out at the right pitch.
//!
//! To get the .spc file (to try `mode7 --spc`):
//!     MODE7_WRITE_SPC=scale.spc cargo test --release --test apu

use mode7::apu::Apu;
use mode7::cart::Cart;
use mode7::snes::Snes;
use std::collections::HashMap;

/// A tiny assembler: bytes plus named labels, with jumps filled in at the end.
struct Asm {
    base: u16,
    bytes: Vec<u8>,
    labels: HashMap<&'static str, u16>,
    /// (position in bytes, label, true = 8-bit relative branch / false = 16-bit address)
    fixups: Vec<(usize, &'static str, bool)>,
}

impl Asm {
    fn new(base: u16) -> Asm {
        Asm { base, bytes: Vec::new(), labels: HashMap::new(), fixups: Vec::new() }
    }
    fn here(&self) -> u16 { self.base + self.bytes.len() as u16 }
    fn label(&mut self, name: &'static str) { self.labels.insert(name, self.here()); }
    fn op(&mut self, bytes: &[u8]) { self.bytes.extend_from_slice(bytes); }
    /// An opcode followed by a relative branch to `label`.
    fn branch(&mut self, opcode: &[u8], label: &'static str) {
        self.op(opcode);
        self.fixups.push((self.bytes.len(), label, true));
        self.bytes.push(0);
    }
    /// An opcode followed by the 16-bit address of `label`.
    fn abs(&mut self, opcode: u8, label: &'static str) {
        self.op(&[opcode]);
        self.word(label);
    }
    /// Just the 16-bit address of `label`.
    fn word(&mut self, label: &'static str) {
        self.fixups.push((self.bytes.len(), label, false));
        self.bytes.extend_from_slice(&[0, 0]);
    }
    fn finish(mut self) -> (Vec<u8>, HashMap<&'static str, u16>) {
        for &(at, label, relative) in &self.fixups {
            let target = self.labels[label];
            if relative {
                let from = self.base as i32 + at as i32 + 1;
                let offset = target as i32 - from;
                assert!((-128..=127).contains(&offset), "branch to {label} too far");
                self.bytes[at] = offset as i8 as u8;
            } else {
                self.bytes[at..at + 2].copy_from_slice(&target.to_le_bytes());
            }
        }
        (self.bytes, self.labels)
    }
}

/// The scale: C5 D5 E5 F5 G5 A5 B5 C6.
const NOTES_HZ: [f64; 8] = [523.25, 587.33, 659.26, 698.46, 783.99, 880.0, 987.77, 1046.5];

/// The BRR sample is 16 samples long, so a pitch value P plays at
/// 32000 x (P / $1000) / 16 Hz.
fn pitch_for(hz: f64) -> u16 {
    (hz * 16.0 * 4096.0 / 32000.0).round() as u16
}

fn played_hz(pitch: u16) -> f64 {
    pitch as f64 * 32000.0 / 4096.0 / 16.0
}

/// The sound program, to be loaded at $0200. Returns (bytes, entry point).
fn sound_program(echo: bool) -> (Vec<u8>, u16) {
    let mut a = Asm::new(0x0200);
    // $0200: the sample directory, one entry: start and loop both at the sample.
    a.word("sample");
    a.word("sample");
    // The sample: one 9-byte BRR block that loops forever. Shift 11, filter 0, end+loop.
    // 16 nibbles of a rough sine: 0 3 5 6 7 6 5 3 0 -3 -5 -6 -7 -6 -5 -3.
    a.label("sample");
    a.op(&[0xb3, 0x03, 0x56, 0x76, 0x53, 0x0d, 0xba, 0x9a, 0xbd]);

    a.label("start");
    // Copy (register, value) pairs from the table into the DSP, until register $FF.
    a.op(&[0xcd, 0x00]); //                   MOV X,#0
    a.label("setup");
    a.abs(0xf5, "dsp_table"); //              MOV A,!dsp_table+X
    a.op(&[0x68, 0xff]); //                   CMP A,#$FF
    a.branch(&[0xf0], "setup_done"); //       BEQ setup_done
    a.op(&[0xc4, 0xf2]); //                   MOV $F2,A
    a.op(&[0x3d]); //                         INC X
    a.abs(0xf5, "dsp_table"); //              MOV A,!dsp_table+X
    a.op(&[0xc4, 0xf3]); //                   MOV $F3,A
    a.op(&[0x3d]); //                         INC X
    a.branch(&[0x2f], "setup"); //            BRA setup
    a.label("setup_done");
    // Timer 0: 8000 Hz / 250 = 32 ticks a second.
    a.op(&[0x8f, 250, 0xfa]); //              MOV $FA,#250
    a.op(&[0x8f, 0x01, 0xf1]); //             MOV $F1,#$01  (timer 0 on)
    a.op(&[0x8d, 0x00]); //                   MOV Y,#0      (note number)
    a.label("note");
    a.abs(0xf6, "pitch_lo"); //               MOV A,!pitch_lo+Y
    a.op(&[0x8f, 0x02, 0xf2]); //             MOV $F2,#$02  (V0PITCHL)
    a.op(&[0xc4, 0xf3]); //                   MOV $F3,A
    a.abs(0xf6, "pitch_hi"); //               MOV A,!pitch_hi+Y
    a.op(&[0x8f, 0x03, 0xf2]); //             MOV $F2,#$03  (V0PITCHH)
    a.op(&[0xc4, 0xf3]); //                   MOV $F3,A
    a.op(&[0x8f, 0x4c, 0xf2]); //             MOV $F2,#$4C  (KON)
    a.op(&[0x8f, 0x01, 0xf3]); //             MOV $F3,#$01  (key on voice 0)
    a.op(&[0xcd, 0x08]); //                   MOV X,#8      (8 ticks = 1/4 second)
    a.label("wait");
    a.op(&[0xe4, 0xfd]); //                   MOV A,$FD     (timer 0 output; reading clears it)
    a.branch(&[0xf0], "wait"); //             BEQ wait
    a.op(&[0x1d]); //                         DEC X
    a.branch(&[0xd0], "wait"); //             BNE wait
    a.op(&[0xfc]); //                         INC Y
    a.op(&[0xad, 0x08]); //                   CMP Y,#8
    a.branch(&[0xd0], "note"); //             BNE note
    a.op(&[0x8d, 0x00]); //                   MOV Y,#0
    a.branch(&[0x2f], "note"); //             BRA note

    a.label("dsp_table");
    let echo_vol = if echo { 0x30 } else { 0 };
    a.op(&[
        0x6c, 0x20, //       FLG: no reset, no mute, echo writes off (for now)
        0x5d, 0x02, //       DIR: directory at $0200
        0x04, 0x00, //       V0SRCN: sample 0
        0x00, 0x60, //       V0VOLL
        0x01, 0x60, //       V0VOLR
        0x05, 0xbf, //       V0ADSR1: ADSR on, decay 3, attack 15 (instant)
        0x06, 0x54, //       V0ADSR2: sustain level 2, sustain rate $14
        0x0c, 0x70, //       MVOLL
        0x1c, 0x70, //       MVOLR
        0x2c, echo_vol, //   EVOLL
        0x3c, echo_vol, //   EVOLR
        0x0d, 0x40, //       EFB: echo feedback
        0x0f, 0x7f, //       FIR0 = full, FIR1-7 = 0: a plain delay
        0x1f, 0x00, 0x2f, 0x00, 0x3f, 0x00, 0x4f, 0x00, 0x5f, 0x00, 0x6f, 0x00, 0x7f, 0x00,
        0x6d, 0x80, //       ESA: echo buffer at $8000
        0x7d, 0x03, //       EDL: 6 KB = 96 ms
        0x4d, echo as u8, // EON: voice 0 into the echo
        0x2d, 0x00, //       PMON off
        0x3d, 0x00, //       NON off
        0x5c, 0x00, //       KOFF: nothing
        0x6c, if echo { 0x00 } else { 0x20 }, // FLG: echo writes on if we want echo
        0xff,
    ]);
    a.label("pitch_lo");
    for hz in NOTES_HZ { a.op(&[pitch_for(hz) as u8]); }
    a.label("pitch_hi");
    for hz in NOTES_HZ { a.op(&[(pitch_for(hz) >> 8) as u8]); }
    let (bytes, labels) = a.finish();
    (bytes, labels["start"])
}

/// Build a .spc file holding the sound program, ready to run.
fn make_spc(echo: bool) -> Vec<u8> {
    let (program, entry) = sound_program(echo);
    let mut spc = vec![0u8; 0x10200];
    spc[..33].copy_from_slice(b"SNES-SPC700 Sound File Data v0.30");
    spc[0x21] = 26;
    spc[0x22] = 26;
    spc[0x23] = 26; // has text tags
    spc[0x24] = 30;
    spc[0x25..0x27].copy_from_slice(&entry.to_le_bytes());
    spc[0x2a] = 0x02; // PSW
    spc[0x2b] = 0xef; // SP
    let tag = |spc: &mut Vec<u8>, at: usize, text: &str| spc[at..at + text.len()].copy_from_slice(text.as_bytes());
    tag(&mut spc, 0x2e, "C Major Scale");
    tag(&mut spc, 0x4e, "Mode7 APU test");
    tag(&mut spc, 0xa9, "4");
    tag(&mut spc, 0xb1, "Mode7");
    let ram = &mut spc[0x100..0x10100];
    ram[0x200..0x200 + program.len()].copy_from_slice(&program);
    ram[0xf0] = 0x0a;
    ram[0xf1] = 0x80;
    // DSP registers: everything 0 except FLG (reset state: all off, muted, no echo writes).
    spc[0x10100 + 0x6c] = 0xe0;
    spc
}

/// Count how often the left channel crosses zero, and turn that into a frequency.
fn frequency(samples: &[i16], from_sec: f64, to_sec: f64) -> f64 {
    let left: Vec<i16> = samples.iter().step_by(2).copied().collect();
    let a = (from_sec * 32000.0) as usize;
    let b = (to_sec * 32000.0) as usize;
    let window = &left[a..b];
    let crossings = window.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
    crossings as f64 / 2.0 / (to_sec - from_sec)
}

/// Check that each quarter second plays the next note of the scale.
fn check_scale(samples: &[i16], start: f64) {
    for (i, &hz) in NOTES_HZ.iter().enumerate() {
        let t = start + i as f64 * 0.25;
        let got = frequency(samples, t + 0.03, t + 0.2);
        let want = played_hz(pitch_for(hz));
        assert!((got - want).abs() < 12.0, "note {i}: heard {got:.1} Hz, wanted {want:.1} Hz");
    }
}

#[test]
fn spc_file_plays_a_scale() {
    let spc = make_spc(false);
    if let Ok(path) = std::env::var("MODE7_WRITE_SPC") {
        std::fs::write(&path, make_spc(true)).unwrap();
    }
    let mut apu = Apu::from_spc(&spc).unwrap();
    apu.run_cycles(2_100_000);
    let samples = apu.take_samples();
    assert!(samples.len() >= 2 * 65000);
    check_scale(&samples, 0.0);
    let info = mode7::apu::spc_info(&spc);
    assert_eq!(info.song, "C Major Scale");
    assert_eq!(info.seconds, 4);
}

#[test]
fn echo_comes_back_after_the_delay() {
    // Same song with and without echo. EDL=3 is a 6 KB buffer = 1536 samples = 48 ms.
    // Until the echo first comes back the two must be exactly the same; after it they differ.
    let play = |echo: bool| {
        let mut apu = Apu::from_spc(&make_spc(echo)).unwrap();
        apu.run_cycles(1_024_000 / 4);
        (apu.take_samples(), apu.bus.ram.clone())
    };
    let (dry, _) = play(false);
    let (wet, wet_ram) = play(true);
    let first_difference = dry.iter().zip(&wet).position(|(a, b)| a != b).expect("echo changed nothing") / 2;
    // (Plus the time the program takes to set up and key on: ~30 samples.)
    assert!((1536..1600).contains(&first_difference), "echo first heard at sample {first_difference}");
    // The echo buffer ($8000-$97FF) got written, and nothing past it.
    assert!(wet_ram[0x8000..0x9800].iter().any(|&b| b != 0));
    assert!(wet_ram[0x9800..0xa000].iter().all(|&b| b == 0));
}

/// A tiny LoROM cartridge whose 65816 code uploads the sound program through the boot
/// ROM's protocol (fullsnes "Uploader"), starts it, and then waits forever.
fn make_rom() -> Vec<u8> {
    let (program, entry) = sound_program(false);
    assert!(program.len() < 250);
    let mut a = Asm::new(0x8000);
    a.op(&[0x78]); //                       SEI
    // Wait for the boot ROM's "ready": $AA in port 0, $BB in port 1.
    a.label("wait_aa");
    a.op(&[0xad, 0x40, 0x21]); //           LDA $2140
    a.op(&[0xc9, 0xaa]); //                 CMP #$AA
    a.branch(&[0xd0], "wait_aa"); //        BNE
    a.label("wait_bb");
    a.op(&[0xad, 0x41, 0x21]); //           LDA $2141
    a.op(&[0xc9, 0xbb]); //                 CMP #$BB
    a.branch(&[0xd0], "wait_bb"); //        BNE
    // Where to put the data: $0200. Command 1 = "transfer", kick $CC.
    a.op(&[0xa9, 0x00, 0x8d, 0x42, 0x21]); // LDA #$00 / STA $2142
    a.op(&[0xa9, 0x02, 0x8d, 0x43, 0x21]); // LDA #$02 / STA $2143
    a.op(&[0xa9, 0x01, 0x8d, 0x41, 0x21]); // LDA #$01 / STA $2141
    a.op(&[0xa9, 0xcc, 0x8d, 0x40, 0x21]); // LDA #$CC / STA $2140
    a.label("wait_cc");
    a.op(&[0xcd, 0x40, 0x21]); //           CMP $2140
    a.branch(&[0xd0], "wait_cc"); //        BNE
    // Send each byte: data in port 1, its index in port 0, wait for the echo of the index.
    a.op(&[0xa2, 0x00]); //                 LDX #0
    a.label("send");
    a.abs(0xbd, "data"); //                 LDA data,X
    a.op(&[0x8d, 0x41, 0x21]); //           STA $2141
    a.op(&[0x8a]); //                       TXA
    a.op(&[0x8d, 0x40, 0x21]); //           STA $2140
    a.label("wait_ack");
    a.op(&[0xcd, 0x40, 0x21]); //           CMP $2140
    a.branch(&[0xd0], "wait_ack"); //       BNE
    a.op(&[0xe8]); //                       INX
    a.op(&[0xe0, program.len() as u8]); //  CPX #length
    a.branch(&[0xd0], "send"); //           BNE
    // Start it: address in ports 2-3, command 0, kick = (length + 2) | 1.
    a.op(&[0xa9, entry as u8, 0x8d, 0x42, 0x21]);
    a.op(&[0xa9, (entry >> 8) as u8, 0x8d, 0x43, 0x21]);
    a.op(&[0x9c, 0x41, 0x21]); //           STZ $2141
    a.op(&[0x8a, 0x18, 0x69, 0x02, 0x09, 0x01]); // TXA / CLC / ADC #2 / ORA #1
    a.op(&[0x8d, 0x40, 0x21]); //           STA $2140
    a.label("wait_go");
    a.op(&[0xcd, 0x40, 0x21]); //           CMP $2140
    a.branch(&[0xd0], "wait_go"); //        BNE
    a.label("forever");
    a.op(&[0xad, 0x40, 0x21]); //           LDA $2140  (keep poking the port, like a game might)
    a.branch(&[0x80], "forever"); //        BRA forever
    a.label("data");
    a.op(&program);
    let (code, _) = a.finish();

    let mut rom = vec![0u8; 0x8000];
    rom[..code.len()].copy_from_slice(&code);
    // The cartridge header at $7FC0.
    rom[0x7fc0..0x7fc0 + 21].copy_from_slice(b"MODE7 APU TEST       ");
    rom[0x7fd5] = 0x20; // LoROM
    rom[0x7fd7] = 0x05; // 32 KB
    rom[0x7ffc..0x7ffe].copy_from_slice(&0x8000u16.to_le_bytes()); // reset vector
    let sum = rom.iter().fold(0u16, |s, &b| s.wrapping_add(b as u16));
    let sum = sum.wrapping_add(0x1fe); // count the checksum bytes as $FF $FF $00 $00
    rom[0x7fdc..0x7fde].copy_from_slice(&(!sum).to_le_bytes());
    rom[0x7fde..0x7fe0].copy_from_slice(&sum.to_le_bytes());
    rom
}

#[test]
fn rom_uploads_sound_program_through_ports() {
    let mut snes = Snes::new(Cart::from_bytes(make_rom()).unwrap());
    // Run 2.6 seconds of SNES time.
    let master_per_second = 21_477_273u64;
    while snes.bus.master_clock < master_per_second * 26 / 10 {
        snes.step();
    }
    let samples = snes.take_samples();
    // 2.6 s of 32 kHz stereo.
    let seconds = samples.len() as f64 / 64000.0;
    assert!((2.59..=2.61).contains(&seconds), "{seconds} s of sound");
    // The upload takes a moment; find where the first note starts.
    let left: Vec<i16> = samples.iter().step_by(2).copied().collect();
    let first = left.iter().position(|&s| s.unsigned_abs() > 1000).expect("no sound at all");
    let start = first as f64 / 32000.0;
    assert!(start < 0.2, "sound started late: {start} s");
    check_scale(&samples, start);
}

/// Makes the files tests/save_states.rs keeps forever: our sound test cartridge, and a
/// save state of it from save state version 1, 90 frames in (the music is playing).
/// Only run by hand (`cargo test --release --test apu -- --ignored`), and only if they
/// aren't there yet: once made, the state must never change.
#[test]
#[ignore]
fn make_save_state_fixture() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/states");
    std::fs::create_dir_all(&dir).unwrap();
    let rom_path = dir.join("sound-test.rom");
    let state_path = dir.join("v1.m7s");
    if rom_path.exists() || state_path.exists() {
        println!("already made; not touching them");
        return;
    }
    let rom = make_rom();
    std::fs::write(&rom_path, &rom).unwrap();
    let mut snes = Snes::new(Cart::from_bytes(rom).unwrap());
    for _ in 0..90 { snes.run_frame(); }
    std::fs::write(&state_path, snes.save_state()).unwrap();
}
