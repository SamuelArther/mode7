//! Saving sound as a .wav file (the simplest common sound file: a small header, then
//! the raw 16-bit samples).

use std::io::Write;
use std::path::Path;

/// Write interleaved 16-bit samples (for stereo: left, right, left, right...) to a .wav file.
pub fn write_wav(path: &Path, samples: &[i16], channels: u16, sample_rate: u32) -> std::io::Result<()> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    // "fmt " chunk: what kind of sound this is.
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // 1 = plain uncompressed samples
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * channels as u32 * 2).to_le_bytes()); // bytes per second
    out.extend_from_slice(&(channels * 2).to_le_bytes()); // bytes per sample frame
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    // "data" chunk: the samples themselves.
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::File::create(path)?.write_all(&out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn header_layout() {
        let path = std::env::temp_dir().join("mode7_wav_test.wav");
        super::write_wav(&path, &[1, -1, 2, -2], 2, 32000).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(bytes.len(), 44 + 8);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 44);
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 32000);
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 8);
        assert_eq!(&bytes[44..46], &[1, 0]);
        assert_eq!(&bytes[46..48], &[0xff, 0xff]);
    }
}
