//! wav2vec2-base-960h: what a recording says, as letters every 20 ms.
//!
//! The script reader's acoustic model. A character-level CTC model trained on
//! LibriSpeech, which is read audiobooks, so it matches narration well; its
//! weights are Apache-2.0. The plan (`docs/script-reader-editor/PLAN.md`)
//! weighs it against Whisper, Vosk, Apple's recogniser and the Montreal Forced
//! Aligner; the short version is that only a CTC model gives frame-accurate
//! timings *and* keeps the disfluencies the reader is looking for, where
//! Whisper tidies them away.
//!
//! Like DeepFilterNet3 it runs on tract, so nothing native ships with the app,
//! and like it the weights are never bundled: `cargo xtask fetch-model
//! wav2vec2-base-960h` downloads and verifies them.
//!
//! ## Windows
//!
//! Self-attention grows with the square of the input, so an hour of audio is
//! run in 30-second windows. Each window carries 1.5 s of context either side
//! of the part that is kept, because frames near a window's edge have too
//! little context to be trusted, and the kept parts tile the recording
//! exactly. Every window has the same length (the last is padded with
//! silence), which lets tract optimise the graph for one concrete shape.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tract_onnx::prelude::*;

use crate::registry::{ModelFile, model_directory, verify_checksum};
use crate::session::ModelError;

/// A single-file model, and where it comes from.
#[derive(Clone, Copy, Debug)]
pub struct AcousticSpec {
    pub id: &'static str,
    pub directory: &'static str,
    pub file: ModelFile,
    pub url: &'static str,
    pub source: &'static str,
    pub licence: &'static str,
    /// Approximate download size, for the message that offers it.
    pub megabytes: u32,
}

/// The fp32 ONNX export. The quantised exports beside it are a quarter of
/// the size, but they lean on integer-matmul operators whose support in tract
/// has not been checked, and a model that quietly runs differently from the
/// one the thresholds were reasoned about is worse than a larger download.
pub const WAV2VEC2: AcousticSpec = AcousticSpec {
    id: "wav2vec2-base-960h",
    directory: "wav2vec2-base-960h",
    file: ModelFile {
        name: "model.onnx",
        sha256: "00b7cc69516c1ab63c429e63a2b543e4d42bb77441ec5b98ee935de175b00de1",
    },
    url: "https://huggingface.co/onnx-community/wav2vec2-base-960h-ONNX/resolve/main/onnx/model.onnx",
    source: "https://huggingface.co/facebook/wav2vec2-base-960h",
    licence: "Apache-2.0",
    megabytes: 378,
};

pub const SAMPLE_RATE: u32 = 16_000;
/// Samples per output frame: the convolutional front end's total stride.
pub const FRAME_SAMPLES: usize = 320;
pub const FRAME_SEC: f64 = FRAME_SAMPLES as f64 / SAMPLE_RATE as f64;
pub const SYMBOLS: usize = 32;

const WINDOW: usize = 30 * SAMPLE_RATE as usize;
const CONTEXT: usize = 75 * FRAME_SAMPLES;
const KEEP: usize = WINDOW - 2 * CONTEXT;

/// One worker's windows: their indices and their log-probabilities.
type WorkerOutput = Result<Vec<(usize, Vec<f32>)>, ModelError>;

pub fn model_path(spec: &AcousticSpec) -> PathBuf {
    model_directory().join(spec.directory).join(spec.file.name)
}

/// Whether the weights are present and are the ones pinned. Reads and hashes
/// the whole file, so call it once, not per window.
pub fn verify(spec: &AcousticSpec) -> Result<(), String> {
    verify_checksum(&spec.file, &model_path(spec)).map_err(|reason| format!("{}: {reason}", spec.id))
}

/// Present on disk, without hashing: cheap enough for a window to ask on
/// every repaint whether to offer the download.
pub fn installed(spec: &AcousticSpec) -> bool {
    model_path(spec).is_file()
}

pub struct Wav2Vec2 {
    plan: Arc<TypedRunnableModel>,
}

impl Wav2Vec2 {
    /// Load, verify and optimise the graph. Several seconds; do it once.
    pub fn load() -> Result<Self, ModelError> {
        let spec = &WAV2VEC2;
        verify(spec).map_err(ModelError::Weights)?;
        let path = model_path(spec);
        let build = || -> TractResult<Arc<TypedRunnableModel>> {
            // The export annotates its intermediate tensors with symbolic
            // `batch_size` and `sequence_length` dimensions, which refuse to
            // unify with the concrete window this runs at. Those annotations
            // are hints, not constraints; tract infers the same shapes
            // without them.
            tract_onnx::onnx()
                .with_ignore_value_info(true)
                .with_ignore_output_shapes(true)
                .model_for_path(&path)?
                .with_input_fact(0, f32::fact([1, WINDOW]).into())?
                .into_optimized()?
                .into_runnable()
        };
        let plan = build().map_err(|source| ModelError::Load {
            file: spec.file.name.to_string(),
            source,
        })?;
        Ok(Self { plan })
    }

    /// Log-probabilities over the alphabet for every frame of 16 kHz mono
    /// audio, row-major `[frame][symbol]`. `progress` is called with the
    /// fraction done as windows finish, from worker threads.
    pub fn emissions(&self, samples: &[f32], progress: &(dyn Fn(f64) + Sync)) -> Result<Vec<f32>, ModelError> {
        let frames = samples.len().div_ceil(FRAME_SAMPLES);
        let windows = samples.len().div_ceil(KEEP).max(1);
        let mut out = vec![0.0f32; frames * SYMBOLS];
        let next = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        // Inference dominates and each window is independent, so windows run
        // in parallel. Not on every core: each one holds the attention
        // matrices of twelve layers.
        let workers = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 6)).min(windows);
        let results: Vec<WorkerOutput> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    scope.spawn(|| {
                        let mut mine = Vec::new();
                        loop {
                            let k = next.fetch_add(1, Ordering::Relaxed);
                            if k >= windows {
                                return Ok(mine);
                            }
                            mine.push((k, self.window(samples, k)?));
                            let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                            progress(finished as f64 / windows as f64);
                        }
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("a model worker")).collect()
        });
        for result in results {
            for (k, logp) in result? {
                let keep_from = k * KEEP;
                let window_start = keep_from.saturating_sub(CONTEXT);
                let first = (keep_from - window_start) / FRAME_SAMPLES;
                let global = keep_from / FRAME_SAMPLES;
                let count = (KEEP / FRAME_SAMPLES).min(frames.saturating_sub(global));
                let rows = logp.len() / SYMBOLS;
                for f in 0..count {
                    let src = (first + f).min(rows.saturating_sub(1));
                    out[(global + f) * SYMBOLS..(global + f + 1) * SYMBOLS]
                        .copy_from_slice(&logp[src * SYMBOLS..(src + 1) * SYMBOLS]);
                }
            }
        }
        Ok(out)
    }

    /// One window, normalised the way the model was trained (zero mean, unit
    /// variance over the real samples), padded, run and log-softmaxed.
    fn window(&self, samples: &[f32], k: usize) -> Result<Vec<f32>, ModelError> {
        let keep_from = k * KEEP;
        let start = keep_from.saturating_sub(CONTEXT);
        let end = (start + WINDOW).min(samples.len());
        let real = &samples[start..end];
        let n = real.len().max(1) as f64;
        let mean = real.iter().map(|&s| f64::from(s)).sum::<f64>() / n;
        let var = real.iter().map(|&s| (f64::from(s) - mean).powi(2)).sum::<f64>() / n;
        let scale = 1.0 / (var + 1e-7).sqrt();
        let mut input = vec![0.0f32; WINDOW];
        for (dst, &s) in input.iter_mut().zip(real) {
            *dst = ((f64::from(s) - mean) * scale) as f32;
        }
        let tensor = Tensor::from_shape(&[1, WINDOW], &input).map_err(|source| ModelError::Run {
            graph: "wav2vec2",
            source,
        })?;
        let outputs = self.plan.run(tvec![tensor.into()]).map_err(|source| ModelError::Run {
            graph: "wav2vec2",
            source,
        })?;
        let logits = outputs[0].to_plain_array_view::<f32>().map_err(|source| ModelError::Run {
            graph: "wav2vec2",
            source,
        })?;
        let shape = logits.shape().to_vec();
        if shape.len() != 3 || shape[2] != SYMBOLS {
            return Err(ModelError::Shape {
                graph: "wav2vec2",
                index: 0,
                got: shape,
                want: vec![1, WINDOW / FRAME_SAMPLES, SYMBOLS],
            });
        }
        let mut flat: Vec<f32> = logits.iter().copied().collect();
        for row in flat.chunks_mut(SYMBOLS) {
            log_softmax(row);
        }
        Ok(flat)
    }
}

fn log_softmax(row: &mut [f32]) {
    let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let sum: f32 = row.iter().map(|v| (v - max).exp()).sum();
    let log_sum = max + sum.ln();
    for v in row {
        *v -= log_sum;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_tile_the_recording_on_frame_boundaries() {
        assert_eq!(KEEP % FRAME_SAMPLES, 0);
        assert_eq!(CONTEXT % FRAME_SAMPLES, 0);
        assert_eq!(WINDOW % FRAME_SAMPLES, 0);
    }

    #[test]
    fn log_softmax_rows_sum_to_one() {
        let mut row = [1.0f32, 2.0, 3.0, -4.0];
        log_softmax(&mut row);
        let total: f32 = row.iter().map(|v| v.exp()).sum();
        assert!((total - 1.0).abs() < 1e-5);
        assert!(row.iter().all(|v| *v <= 0.0));
    }

    /// Skipped, loudly, without the weights: a run with none of them must
    /// not be mistaken for a run that checked something.
    #[test]
    fn silence_is_heard_as_blanks() {
        if let Err(reason) = verify(&WAV2VEC2) {
            eprintln!("skipping: {reason}");
            return;
        }
        let model = Wav2Vec2::load().expect("verified weights should load");
        let samples = vec![0.0f32; SAMPLE_RATE as usize * 2];
        let logp = model.emissions(&samples, &|_| {}).expect("a run");
        assert_eq!(logp.len(), samples.len() / FRAME_SAMPLES * SYMBOLS);
        let blank_wins = logp
            .chunks(SYMBOLS)
            .filter(|row| row.iter().enumerate().all(|(k, v)| k == 0 || *v <= row[0]))
            .count();
        assert!(blank_wins * 10 >= (logp.len() / SYMBOLS) * 9, "silence should decode to blanks");
    }
}
