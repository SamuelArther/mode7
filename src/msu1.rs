//! The MSU-1: a made-up "chip" (designed by byuu in 2010, built for real into flash carts
//! like the SD2SNES/FXPAK) that lets a SNES game read a big data file and play CD-quality
//! music. Romhacks and homebrew use it for full-motion video and new soundtracks.
//!
//! A game that uses it comes with extra files next to the ROM:
//! - `game.msu`: the data file (any size, up to 4 GB). The SNES reads it one byte at a
//!   time through $2001, usually with DMA.
//! - `game-0.pcm`, `game-1.pcm`, ...: the music tracks. Each one is "MSU1", then a 4-byte
//!   loop point (counted in samples), then 44,100 Hz stereo 16-bit samples (left first).
//!
//! Its registers, at $2000-$2007 of banks $00-$3F and $80-$BF (written from the public
//! MSU-1 spec):
//! - read  $2000: status. Bit 7 data busy, 6 audio busy, 5 repeating, 4 playing,
//!   3 track missing, bits 0-2 the revision (1).
//! - read  $2001: the next byte of the data file.
//! - read  $2002-$2007: "S-MSU1", so a game can tell the MSU-1 is there.
//! - write $2000-$2003: where to read the data file from (lowest byte first); writing $2003
//!   jumps there.
//! - write $2004-$2005: which track to play (lowest byte first); writing $2005 picks it
//!   (and stops whatever was playing).
//! - write $2006: volume, 0 = silent to 255 = full.
//! - write $2007: bit 0 play, bit 1 repeat (go back to the loop point at the end).
//!
//! On a flash cart jumping around the SD card takes a moment (the busy bits). Here the
//! files are right there, so the busy bits are never set: games wait for them to clear,
//! and they already are.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The status register's revision number.
const REVISION: u8 = 1;
/// How many music samples a second (each one left + right).
const MUSIC_HZ: u64 = 44_100;
/// Most music samples kept waiting to be heard (2 seconds' worth), in case nobody is
/// listening (like the tests): the oldest ones are thrown away.
const MAX_WAITING: usize = 2 * MUSIC_HZ as usize * 2;

/// A file read a piece at a time, so a 4 GB video doesn't have to fit in memory.
struct BigFile {
    file: Option<File>,
    len: u64,
    /// The piece we read last, and where in the file it starts.
    piece: Vec<u8>,
    piece_at: u64,
}

impl BigFile {
    const PIECE: usize = 64 * 1024;

    fn open(path: &Path) -> BigFile {
        let file = File::open(path).ok();
        let len = file.as_ref().and_then(|f| f.metadata().ok()).map_or(0, |m| m.len());
        BigFile { file, len, piece: Vec::new(), piece_at: 0 }
    }

    /// The byte at `at` (0 past the end, like the real thing).
    fn byte(&mut self, at: u64) -> u8 {
        if at >= self.len { return 0; }
        if at < self.piece_at || at >= self.piece_at + self.piece.len() as u64 {
            let Some(file) = &mut self.file else { return 0 };
            self.piece_at = at;
            self.piece.resize(Self::PIECE, 0);
            let n = file.seek(SeekFrom::Start(at)).and_then(|_| read_fully(file, &mut self.piece)).unwrap_or(0);
            self.piece.truncate(n);
            if n == 0 { return 0; }
        }
        self.piece[(at - self.piece_at) as usize]
    }

    fn word(&mut self, at: u64) -> i16 { i16::from_le_bytes([self.byte(at), self.byte(at + 1)]) }
}

/// `base` with `ending` stuck on ("game" + ".msu" = "game.msu").
fn with_ending(base: &Path, ending: &str) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(ending);
    PathBuf::from(name)
}

/// Read until `buf` is full or the file ends. How many bytes were read.
fn read_fully(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

pub struct Msu1 {
    /// The ROM's path without ".sfc": the files are this + ".msu" and this + "-N.pcm".
    base: PathBuf,
    data: BigFile,
    music: Option<BigFile>,
    /// Which track `music` is (so a save state knows whether to open another one).
    music_track: Option<u16>,
    master_hz: u64,

    /// Where the next $2001 read comes from in the data file.
    data_at: u64,
    /// The new spot written to $2000-$2002, waiting for $2003.
    seek_to: u32,
    /// The track number written to $2004, waiting for $2005.
    track: u16,
    volume: u8,
    playing: bool,
    repeat: bool,
    track_missing: bool,
    /// Where in the .pcm file the next sample is (bytes).
    music_at: u64,
    /// How many music samples have been made since power on (the clock the music runs on).
    samples_made: u64,
    /// Music made but not heard yet: left, right, left, right...
    waiting: Vec<i16>,
}

impl Msu1 {
    /// An MSU-1 whose files are `base` + ".msu" and `base` + "-N.pcm".
    pub fn new(base: PathBuf, pal: bool) -> Msu1 {
        let data = BigFile::open(&with_ending(&base, ".msu"));
        Msu1 {
            base,
            data,
            music: None,
            music_track: None,
            master_hz: if pal { 21_281_370 } else { 21_477_273 },
            data_at: 0,
            seek_to: 0,
            track: 0,
            volume: 0,
            playing: false,
            repeat: false,
            track_missing: false,
            music_at: 8,
            samples_made: 0,
            waiting: Vec::new(),
        }
    }

    /// The MSU-1 for a ROM file, if its data file (same name, ".msu") is next to it.
    pub fn for_rom(rom: &Path, pal: bool) -> Option<Msu1> {
        let base = rom.with_extension("");
        with_ending(&base, ".msu").is_file().then(|| Msu1::new(base, pal))
    }

    /// Is this address one of ours? ($2000-$2007 in banks $00-$3F and $80-$BF.)
    pub fn owns(bank: u8, addr: u16) -> bool { bank & 0x40 == 0 && (0x2000..=0x2007).contains(&addr) }

    pub fn read(&mut self, addr: u16, now: u64) -> u8 {
        self.make_music_until(now);
        match addr & 7 {
            0 => (self.repeat as u8) << 5 | (self.playing as u8) << 4 | (self.track_missing as u8) << 3 | REVISION,
            1 => {
                let b = self.data.byte(self.data_at);
                self.data_at += 1;
                b
            }
            n => b"S-MSU1"[n as usize - 2],
        }
    }

    pub fn write(&mut self, addr: u16, value: u8, now: u64) {
        self.make_music_until(now);
        match addr & 7 {
            n @ 0..=3 => {
                let shift = n * 8;
                self.seek_to = self.seek_to & !(0xff << shift) | (value as u32) << shift;
                if n == 3 { self.data_at = self.seek_to as u64; }
            }
            4 => self.track = self.track & 0xff00 | value as u16,
            5 => {
                self.track = self.track & 0x00ff | (value as u16) << 8;
                self.playing = false;
                self.repeat = false;
                self.open_track();
                self.music_at = 8;
            }
            6 => self.volume = value,
            _ => {
                if self.track_missing { return; }
                self.playing = value & 1 != 0;
                self.repeat = value & 2 != 0;
            }
        }
    }

    /// Open the .pcm file for `track`. A file that's missing or doesn't start with
    /// "MSU1" sets the "track missing" bit (so the game can play its own music instead).
    fn open_track(&mut self) {
        let path = with_ending(&self.base, &format!("-{}.pcm", self.track));
        let mut file = BigFile::open(&path);
        let header: Vec<u8> = (0..4).map(|i| file.byte(i)).collect();
        self.track_missing = header != b"MSU1";
        self.music = (!self.track_missing).then_some(file);
        self.music_track = Some(self.track);
    }

    /// Play the music up to master clock `now`.
    fn make_music_until(&mut self, now: u64) {
        let due = (now as u128 * MUSIC_HZ as u128 / self.master_hz as u128) as u64;
        while self.samples_made < due {
            self.samples_made += 1;
            let (l, r) = self.next_sample();
            self.waiting.push(l);
            self.waiting.push(r);
        }
        if self.waiting.len() > MAX_WAITING {
            let extra = self.waiting.len() - MAX_WAITING;
            self.waiting.drain(..extra);
        }
    }

    fn next_sample(&mut self) -> (i16, i16) {
        let Some(music) = self.music.as_mut().filter(|_| self.playing) else { return (0, 0) };
        if self.music_at + 4 > music.len {
            if !self.repeat {
                self.playing = false;
                return (0, 0);
            }
            let loop_point = u32::from_le_bytes([music.byte(4), music.byte(5), music.byte(6), music.byte(7)]) as u64;
            self.music_at = 8 + loop_point * 4;
            if self.music_at + 4 > music.len { self.music_at = 8; }
        }
        let l = music.word(self.music_at);
        let r = music.word(self.music_at + 2);
        self.music_at += 4;
        let v = self.volume as i32;
        ((l as i32 * v / 255) as i16, (r as i32 * v / 255) as i16)
    }

    /// Add the music made up to `now` into the SNES's own sound (`out`: left, right, ... at
    /// the sound chip's rate), stretching it to fit, since the two run at different rates.
    pub fn mix_into(&mut self, out: &mut [i16], now: u64) {
        self.make_music_until(now);
        let have = self.waiting.len() / 2;
        let want = out.len() / 2;
        if have == 0 || want == 0 {
            self.waiting.clear();
            return;
        }
        for i in 0..want {
            let from = (i * have / want).min(have - 1);
            for side in 0..2 {
                let mixed = out[i * 2 + side] as i32 + self.waiting[from * 2 + side] as i32;
                out[i * 2 + side] = mixed.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            }
        }
        self.waiting.clear();
    }

    /// Throw away music made but not heard (after loading a save state).
    pub fn forget_waiting(&mut self) { self.waiting.clear(); }
}

impl crate::state::Save for Msu1 {
    fn state(&mut self, s: &mut crate::state::State) {
        crate::save_fields!(s, self, data_at, seek_to, track, volume, playing, repeat, track_missing, music_at, samples_made);
        // After loading a state, the track it was playing may not be the one open now.
        let open = self.music_track;
        let mut playing_track = open.unwrap_or(u16::MAX) as u32 | (open.is_none() as u32) << 16;
        s.val("open_track", &mut playing_track);
        let wanted = (playing_track >> 16 == 0).then_some(playing_track as u16);
        if wanted != open {
            match wanted {
                Some(t) => {
                    let (track, missing) = (self.track, self.track_missing);
                    self.track = t;
                    self.open_track();
                    (self.track, self.track_missing) = (track, missing);
                }
                None => (self.music, self.music_track) = (None, None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data file and one track in a fresh folder.
    fn setup(name: &str) -> Msu1 {
        let dir = std::env::temp_dir().join(format!("mode7-msu1-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("game");
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 7) as u8).collect();
        std::fs::write(base.with_extension("msu"), &data).unwrap();
        let mut pcm = b"MSU1".to_vec();
        pcm.extend(2u32.to_le_bytes()); // loop back to sample 2
        for i in 0..4i16 { pcm.extend((i * 100).to_le_bytes()); pcm.extend((-i * 100).to_le_bytes()); }
        std::fs::write(with_ending(&base, "-0.pcm"), &pcm).unwrap();
        Msu1::for_rom(&base.with_extension("sfc"), false).unwrap()
    }

    #[test]
    fn id_seek_and_read() {
        let mut m = setup("seek");
        let id: Vec<u8> = (0x2002..=0x2007).map(|a| m.read(a, 0)).collect();
        assert_eq!(id, b"S-MSU1");
        assert_eq!(m.read(0x2000, 0), REVISION);
        // Seek to 70000 = $011170: nothing happens until $2003 is written.
        for (a, v) in [(0x2000, 0x70), (0x2001, 0x11), (0x2002, 0x01)] { m.write(a, v, 0); }
        assert_eq!(m.read(0x2001, 0), 0);
        m.write(0x2003, 0, 0);
        assert_eq!(m.read(0x2001, 0), (70_000u32 * 7) as u8);
        assert_eq!(m.read(0x2001, 0), (70_001u32 * 7) as u8);
    }

    #[test]
    fn tracks_play_loop_and_go_missing() {
        let mut m = setup("music");
        m.write(0x2004, 0, 0);
        m.write(0x2005, 0, 0);
        m.write(0x2006, 255, 0);
        m.write(0x2007, 3, 0); // play + repeat
        assert_eq!(m.read(0x2000, 0) & 0x38, 0x30, "playing and repeating, not missing");
        let got: Vec<i16> = (0..7).map(|_| m.next_sample().0).collect();
        // 4 samples, then back to the loop point (sample 2) again and again.
        assert_eq!(got, [0, 100, 200, 300, 200, 300, 200]);
        // Without repeat it stops at the end.
        m.write(0x2007, 1, 0);
        while m.next_sample() != (0, 0) {}
        assert_eq!(m.read(0x2000, 0) & 0x10, 0);
        // Track 5 doesn't exist.
        m.write(0x2004, 5, 0);
        m.write(0x2005, 0, 0);
        m.write(0x2007, 1, 0);
        assert_eq!(m.read(0x2000, 0) & 0x18, 0x08, "missing, so not playing");
    }

    #[test]
    fn music_follows_the_clock() {
        let mut m = setup("clock");
        m.write(0x2005, 0, 0);
        m.write(0x2006, 255, 0);
        m.write(0x2007, 3, 0);
        // A second of master clock = 44100 music samples, squeezed into 32000 SNES ones.
        let mut out = vec![0i16; 64_000];
        m.mix_into(&mut out, 21_477_273);
        assert_eq!(m.samples_made, 44_100);
        assert_eq!(out[2], 100, "the second music sample, stretched");
    }
}
