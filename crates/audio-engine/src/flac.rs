use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

use flacenc::bitsink::ByteSink;
use flacenc::component::{BitRepr, StreamInfo};
use flacenc::config::Encoder;
use flacenc::encode_fixed_size_frame;
use flacenc::error::{Verified, Verify};
use flacenc::source::{Fill, FrameBuf};

use crate::decode::{AudioError, Frame};

/// Frames per block of the format.
const BLOCK: usize = 4096;
/// Name of the format, and the head of its first and only block of facts.
const HEAD: [u8; 8] = *b"fLaC\x80\0\0\x22";

/// Writes stereo sound without loss at 16 bits.
pub(crate) struct FlacFile {
    file: BufWriter<File>,
    config: Verified<Encoder>,
    info: StreamInfo,
    waiting: Vec<i32>,
    blocks: usize,
    frames: usize,
}

impl FlacFile {
    pub fn create(path: &Path, rate: u32) -> Result<Self, AudioError> {
        let config = Encoder::default()
            .into_verified()
            .map_err(|(_, e)| failed(e))?;
        let mut info = StreamInfo::new(rate as usize, 2, 16).map_err(failed)?;
        info.set_block_sizes(BLOCK, BLOCK).map_err(failed)?;
        let mut file = Self {
            file: BufWriter::new(File::create(path).map_err(failed)?),
            config,
            info,
            waiting: Vec::new(),
            blocks: 0,
            frames: 0,
        };
        file.write_info()?;
        Ok(file)
    }

    pub fn write(&mut self, frames: &[Frame]) -> Result<(), AudioError> {
        let round = |s: &f32| (s * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i32;
        self.waiting.extend(frames.as_flattened().iter().map(round));
        self.frames += frames.len();
        let whole = self.waiting.len() / (2 * BLOCK) * (2 * BLOCK);
        let blocks: Vec<i32> = self.waiting.drain(..whole).collect();
        blocks
            .chunks(2 * BLOCK)
            .try_for_each(|block| self.write_block(block))
    }

    pub fn finish(mut self) -> Result<(), AudioError> {
        let last = std::mem::take(&mut self.waiting);
        if !last.is_empty() {
            self.write_block(&last)?;
        }
        self.info.set_total_samples(self.frames);
        self.file.seek(SeekFrom::Start(0)).map_err(failed)?;
        self.write_info()?;
        let file = self.file.into_inner().map_err(|e| failed(e.into_error()))?;
        file.sync_all().map_err(failed)
    }

    fn write_block(&mut self, samples: &[i32]) -> Result<(), AudioError> {
        let mut buffer = FrameBuf::with_size(2, samples.len() / 2).map_err(failed)?;
        buffer.fill_interleaved(samples).map_err(failed)?;
        let block = encode_fixed_size_frame(&self.config, &buffer, self.blocks, &self.info)
            .map_err(failed)?;
        self.blocks += 1;
        let mut bytes = ByteSink::new();
        block.write(&mut bytes).map_err(failed)?;
        self.file.write_all(bytes.as_slice()).map_err(failed)
    }

    fn write_info(&mut self) -> Result<(), AudioError> {
        let mut bytes = ByteSink::new();
        self.info.write(&mut bytes).map_err(failed)?;
        self.file.write_all(&HEAD).map_err(failed)?;
        self.file.write_all(bytes.as_slice()).map_err(failed)
    }
}

fn failed(error: impl std::fmt::Display) -> AudioError {
    AudioError::Write(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::Source;

    #[test]
    fn file_reads_back_the_same_from_anywhere() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.flac");
        let mut seed = 1u32;
        let frames: Vec<Frame> = (0..100_001)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 16) as f32 / 65_536.0 - 0.5;
                let tone = (i as f32 * 0.03).sin();
                [
                    tone * 0.5 + noise * 0.1,
                    if i < 50_000 { 0.0 } else { -tone },
                ]
            })
            .collect();
        let mut file = FlacFile::create(&path, 44_100).unwrap();
        for part in frames.chunks(12_345) {
            file.write(part).unwrap();
        }
        file.finish().unwrap();
        for start in [0, 1, 4096, 77_777] {
            let start_s = start as f64 / 44_100.0;
            let mut source = Source::open(&path, 44_100, start_s).unwrap();
            assert!((source.duration_s.unwrap() * 44_100.0 - 100_001.0).abs() < 0.01);
            let mut back = Vec::new();
            while source.read(&mut back).unwrap() {}
            assert_eq!(back.len(), frames.len() - start);
            for (a, b) in back.iter().zip(&frames[start..]) {
                assert!((a[0] - b[0]).abs() < 2e-5 && (a[1] - b[1]).abs() < 4e-5);
            }
        }
    }
}
