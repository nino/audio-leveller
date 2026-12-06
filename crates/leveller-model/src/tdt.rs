//! Parakeet-style transcription: a FastConformer encoder and a
//! token-and-duration transducer, run on tract.
//!
//! The exports this runs (`istupakov/parakeet-tdt-0.6b-v3-onnx` and
//! FluidVoice's `fluid-speech-pro-onnx`) are two graphs. The encoder turns
//! 128 log-mel features every 10 ms into one 1024-wide vector every 80 ms. The
//! decoder-and-joint graph takes one of those vectors, the last word piece
//! emitted and the prediction network's state, and scores every word piece
//! (plus a blank) and every duration (0 to 4 encoder frames). Greedy decoding
//! emits the best piece and jumps ahead by the best duration, which is what
//! makes these models fast: most of the time it skips frames rather than
//! stepping through each one.
//!
//! ## Features
//!
//! The export leaves out NeMo's preprocessor, so it is here: pre-emphasis,
//! a 25 ms symmetric Hann window every 10 ms zero-padded to 512 points, the
//! power spectrum, a 128-band Slaney mel filterbank, `ln(x + 2⁻²⁴)`, then
//! each band normalised to zero mean and unit (Bessel-corrected) deviation
//! over the window. Checked against the preprocessor graph published beside
//! the Parakeet export: equal to within 1e-3 everywhere but the first and last
//! two frames of a window, which the windows' context throws away.
//!
//! ## Windows
//!
//! Like wav2vec2, the encoder's attention grows with the square of its input,
//! so an hour is run in windows of 30 seconds. They start at pauses (see
//! [`cuts`]), and each is normalised and decoded on its own, which is what the
//! model saw in training: utterances, not hours. A window keeps the words that
//! start before the next cut and runs on past it, so a word across a cut is
//! heard whole by the window it starts in.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use tract_onnx::prelude::*;

use crate::session::ModelError;
use crate::transcriber::{Kind, TranscriberSpec};

pub const SAMPLE_RATE: u32 = 16_000;
const HOP: usize = 160;
const WIN: usize = 400;
const N_FFT: usize = 512;
pub const MELS: usize = 128;
/// Feature frames per encoder frame.
const SUBSAMPLING: usize = 8;
/// Seconds per encoder frame.
pub const FRAME_SEC: f64 = (HOP * SUBSAMPLING) as f64 / SAMPLE_RATE as f64;
const WIDTH: usize = 1024;
const STATE: usize = 640;
const LAYERS: usize = 2;
/// Durations the joint scores, in encoder frames.
const DURATIONS: [usize; 5] = [0, 1, 2, 3, 4];
/// Pieces emitted at one frame before decoding is made to move on, as NeMo
/// does, so a confused joint cannot loop on one frame.
const MOST_PER_FRAME: usize = 10;

/// Feature frames per window, and either side's context: both multiples of
/// the subsampling, so encoder frames line up with feature frames exactly.
const WINDOW: usize = 3000;
/// Frames after the kept part, to finish a word that crosses the cut.
const CONTEXT: usize = 400;
/// Where the kept parts are cut: every `STEP` frames, moved to the quietest
/// moment within `SEARCH` either side. The longest kept part is then
/// `STEP + 2 * SEARCH`, which with the context either side fills a window.
const STEP: usize = 2000;
const SEARCH: usize = 296;
/// Frames of level averaged when looking for the quietest moment: a pause,
/// rather than one quiet frame inside a word.
const QUIET_SPAN: usize = 31;
// The longest kept part and the context after it fit in one window.
const _: () = assert!(STEP + 2 * SEARCH + CONTEXT <= WINDOW);

/// A word as the transducer heard it, with punctuation and capitals as the
/// model wrote them.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    /// Seconds into the recording.
    pub start: f64,
    pub end: f64,
}

pub struct Tdt {
    encoder: Arc<TypedRunnableModel>,
    decoder: Arc<TypedRunnableModel>,
    vocab: Vec<String>,
    /// Markers such as `<|endoftext|>`, which are not words.
    special: Vec<bool>,
    blank: usize,
}

fn load_error(file: &str) -> impl Fn(TractError) -> ModelError + '_ {
    move |source| ModelError::Load {
        file: file.to_string(),
        source,
    }
}

fn run_error(graph: &'static str) -> impl Fn(TractError) -> ModelError {
    move |source| ModelError::Run { graph, source }
}

impl Tdt {
    /// Load and optimise both graphs. Tens of seconds for the int8 encoder;
    /// do it once per analysis.
    pub fn load(spec: &TranscriberSpec) -> Result<Self, ModelError> {
        if spec.kind != Kind::Tdt {
            return Err(ModelError::Weights(format!("{} is not a transducer", spec.name)));
        }
        let encoder_file = spec
            .files
            .iter()
            .find(|f| f.name.starts_with("encoder") && f.name.ends_with(".onnx"))
            .map(|f| f.name)
            .ok_or_else(|| ModelError::Weights(format!("{} has no encoder", spec.name)))?;
        let decoder_file = spec
            .files
            .iter()
            .find(|f| f.name.starts_with("decoder_joint") && f.name.ends_with(".onnx"))
            .map(|f| f.name)
            .ok_or_else(|| ModelError::Weights(format!("{} has no decoder", spec.name)))?;
        let vocab_file = spec.files.iter().find(|f| f.name == "vocab.txt").map(|f| f.name).ok_or_else(|| ModelError::Weights(format!("{} has no vocabulary", spec.name)))?;
        let vocab = read_vocab(&spec.path(vocab_file))?;
        let blank = vocab.len() - 1;
        let special = vocab.iter().map(|p| p.starts_with('<') && p.ends_with('>')).collect();
        let encoder = Self::encoder(&spec.path(encoder_file)).map_err(load_error(encoder_file))?;
        let decoder = Self::decoder(&spec.path(decoder_file)).map_err(load_error(decoder_file))?;
        Ok(Self {
            encoder,
            decoder,
            vocab,
            special,
            blank,
        })
    }

    fn encoder(path: &Path) -> TractResult<Arc<TypedRunnableModel>> {
        // As with wav2vec2: the export's symbolic shape annotations refuse
        // to unify with a concrete window, and tract infers the same shapes
        // without them.
        tract_onnx::onnx()
            .with_ignore_value_info(true)
            .with_ignore_output_shapes(true)
            .model_for_path(path)?
            .with_input_fact(0, f32::fact([1, MELS, WINDOW]).into())?
            .with_input_fact(1, i64::fact([1]).into())?
            .into_optimized()?
            .into_runnable()
    }

    fn decoder(path: &Path) -> TractResult<Arc<TypedRunnableModel>> {
        tract_onnx::onnx()
            .with_ignore_value_info(true)
            .with_ignore_output_shapes(true)
            .model_for_path(path)?
            .with_input_fact(0, f32::fact([1, WIDTH, 1]).into())?
            .with_input_fact(1, i32::fact([1, 1]).into())?
            .with_input_fact(2, i32::fact([1]).into())?
            .with_input_fact(3, f32::fact([LAYERS, 1, STATE]).into())?
            .with_input_fact(4, f32::fact([LAYERS, 1, STATE]).into())?
            .into_optimized()?
            .into_runnable()
    }

    /// The words in 16 kHz mono audio. `progress` is called with the fraction
    /// done as windows finish, from worker threads.
    pub fn transcribe(&self, samples: &[f32], progress: &(dyn Fn(f64) + Sync)) -> Result<Vec<Word>, ModelError> {
        let features = log_mel(samples);
        let frames = features.len() / MELS;
        let cuts = cuts(&features, frames);
        let windows = cuts.len() - 1;
        let next = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        // Fewer workers than wav2vec2: each holds a 600M-parameter encoder's
        // activations for 30 seconds.
        let workers = std::thread::available_parallelism().map_or(1, |n| (n.get() / 4).clamp(1, 3)).min(windows);
        type Output = Result<Vec<(usize, Vec<Word>)>, ModelError>;
        let results: Vec<Output> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    scope.spawn(|| {
                        let mut mine = Vec::new();
                        loop {
                            let k = next.fetch_add(1, Ordering::Relaxed);
                            if k >= windows {
                                return Ok(mine);
                            }
                            mine.push((k, self.window_words(&features, frames, cuts[k], cuts[k + 1])?));
                            let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                            progress(finished as f64 / windows as f64);
                        }
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("a transcriber worker")).collect()
        });
        let mut by_window = Vec::new();
        for result in results {
            by_window.extend(result?);
        }
        by_window.sort_by_key(|(k, _)| *k);
        Ok(by_window.into_iter().flat_map(|(_, words)| words).collect())
    }

    /// The words that start in `from..to`, in feature frames, decoded from
    /// that stretch and its context with a fresh prediction network.
    ///
    /// Each window is decoded on its own, not the joined encoder frames in one
    /// pass. One pass carried the network's state across a minute and more
    /// of text, longer than any utterance it was trained on, and on the
    /// LibriSpeech check it ended a sentence early and then heard nothing for
    /// the rest of the window. Decoded from its own start, the window's left
    /// context warms the network up before the part that is kept.
    fn window_words(&self, features: &[f32], frames: usize, from: usize, to: usize) -> Result<Vec<Word>, ModelError> {
        // From the cut itself, not from some context before it: the cut is a
        // pause, and a window started anywhere else, even a second earlier in
        // the middle of a word, can hear nothing at all (on the LibriSpeech
        // check, so did the reference runtime). The context is on the right,
        // where it finishes the words that cross the next cut.
        let start = from;
        let real = (start + WINDOW).min(frames) - start;
        let encoded = self.window(features, start, real)?;
        let encoded = &encoded[..real.div_ceil(SUBSAMPLING).min(encoded.len() / WIDTH) * WIDTH];
        let offset = start as f64 * HOP as f64 / f64::from(SAMPLE_RATE);
        let seconds = |f: usize| f as f64 * HOP as f64 / f64::from(SAMPLE_RATE);
        let to = seconds(to);
        let mut words = words(&self.decode(encoded)?, &self.vocab);
        for w in &mut words {
            w.start += offset;
            w.end += offset;
        }
        words.retain(|w| w.start < to - 1e-9);
        Ok(words)
    }

    /// One window's encoder frames, `[frame][WIDTH]`.
    fn window(&self, features: &[f32], start: usize, real: usize) -> Result<Vec<f32>, ModelError> {
        let end = start + real;
        // Band-major, as the encoder takes it, normalised over the real
        // frames; the padding stays zero and is masked by the length input.
        let mut input = vec![0.0f32; MELS * WINDOW];
        for m in 0..MELS {
            let band: Vec<f32> = (start..end).map(|t| features[t * MELS + m]).collect();
            let n = band.len() as f64;
            let mean = band.iter().map(|&v| f64::from(v)).sum::<f64>() / n.max(1.0);
            let var = band.iter().map(|&v| (f64::from(v) - mean).powi(2)).sum::<f64>() / (n - 1.0).max(1.0);
            let scale = 1.0 / (var.sqrt() + 1e-5);
            for (i, v) in band.iter().enumerate() {
                input[m * WINDOW + i] = ((f64::from(*v) - mean) * scale) as f32;
            }
        }
        let error = run_error("parakeet encoder");
        let signal = Tensor::from_shape(&[1, MELS, WINDOW], &input).map_err(&error)?;
        let length = tensor1(&[real as i64]);
        let outputs = self.encoder.run(tvec![signal.into(), length.into()]).map_err(&error)?;
        let encoded = outputs[0].to_plain_array_view::<f32>().map_err(&error)?;
        let shape = encoded.shape().to_vec();
        if shape.len() != 3 || shape[1] != WIDTH {
            return Err(ModelError::Shape {
                graph: "parakeet encoder",
                index: 0,
                got: shape,
                want: vec![1, WIDTH, WINDOW / SUBSAMPLING],
            });
        }
        // `[1][WIDTH][frames]` to `[frames][WIDTH]`.
        let t = shape[2];
        let mut rows = vec![0.0f32; t * WIDTH];
        for (i, v) in encoded.iter().enumerate() {
            let (c, f) = (i / t, i % t);
            rows[f * WIDTH + c] = *v;
        }
        Ok(rows)
    }

    /// Greedy token-and-duration decoding: the pieces emitted and the encoder
    /// frame each was emitted at, with how many frames it was given.
    fn decode(&self, encoded: &[f32]) -> Result<Vec<(usize, usize, usize)>, ModelError> {
        let error = run_error("parakeet decoder");
        let frames = encoded.len() / WIDTH;
        let vocab = self.vocab.len();
        let mut state: [Tensor; 2] = [
            Tensor::zero::<f32>(&[LAYERS, 1, STATE]).map_err(&error)?,
            Tensor::zero::<f32>(&[LAYERS, 1, STATE]).map_err(&error)?,
        ];
        let mut last = self.blank as i32;
        let mut pieces = Vec::new();
        let mut t = 0;
        let mut here = 0;
        while t < frames {
            let frame = Tensor::from_shape(&[1, WIDTH, 1], &encoded[t * WIDTH..(t + 1) * WIDTH]).map_err(&error)?;
            let outputs = self
                .decoder
                .run(tvec![
                    frame.into(),
                    tensor2(&[[last]]).into(),
                    tensor1(&[1i32]).into(),
                    state[0].clone().into(),
                    state[1].clone().into(),
                ])
                .map_err(&error)?;
            let scores = outputs[0].to_plain_array_view::<f32>().map_err(&error)?;
            let scores: Vec<f32> = scores.iter().copied().collect();
            if scores.len() != vocab + DURATIONS.len() {
                return Err(ModelError::Shape {
                    graph: "parakeet decoder",
                    index: 0,
                    got: vec![scores.len()],
                    want: vec![vocab + DURATIONS.len()],
                });
            }
            let mut piece = argmax(&scores[..vocab]);
            if self.special[piece] {
                // An end-of-text or no-speech marker. Fed back to the
                // prediction network, it ends the transcript there: the model
                // learned that nothing follows one. An hour is not one
                // utterance, so it is read as a blank and decoding goes on.
                piece = self.blank;
            }
            let duration = DURATIONS[argmax(&scores[vocab..])];
            if piece != self.blank {
                pieces.push((piece, t, duration.max(1)));
                last = piece as i32;
                state = [outputs[2].clone().into_tensor(), outputs[3].clone().into_tensor()];
                here += 1;
            }
            // A blank that claims no time would never move, and nor would a
            // piece repeated past the limit.
            let step = if duration > 0 {
                duration
            } else if piece == self.blank || here >= MOST_PER_FRAME {
                1
            } else {
                0
            };
            if step > 0 {
                here = 0;
                t += step;
            }
        }
        Ok(pieces)
    }
}

/// Where the kept parts begin and end, in feature frames: `0`, the cuts, and
/// `frames`. Each cut is at the quietest moment near where it would fall.
///
/// Cutting at a pause rather than every so many seconds matters more for this
/// model than for wav2vec2. A transducer decoded from the middle of a sentence
/// can stay silent for its first few words, context or not: on the LibriSpeech
/// check, a window starting 1.3 s into a sentence lost "used to flash his
/// teeth". Started in a pause, as its training utterances were, it does not.
fn cuts(features: &[f32], frames: usize) -> Vec<usize> {
    let level: Vec<f32> = (0..frames).map(|t| features[t * MELS..(t + 1) * MELS].iter().sum::<f32>()).collect();
    let quiet = |t: usize| {
        let (lo, hi) = (t.saturating_sub(QUIET_SPAN / 2), (t + QUIET_SPAN / 2 + 1).min(frames));
        level[lo..hi].iter().sum::<f32>() / (hi - lo) as f32
    };
    let mut cuts = vec![0];
    loop {
        let last = *cuts.last().expect("starts with 0");
        if frames <= last + STEP + SEARCH {
            break;
        }
        let candidates = (last + STEP - SEARCH..=last + STEP + SEARCH).step_by(SUBSAMPLING);
        let cut = candidates
            .min_by(|&a, &b| quiet(a).total_cmp(&quiet(b)))
            .expect("a non-empty range");
        cuts.push(cut);
    }
    cuts.push(frames);
    cuts
}

fn argmax(v: &[f32]) -> usize {
    v.iter()
        .enumerate()
        .fold((0, f32::NEG_INFINITY), |best, (k, &x)| if x > best.1 { (k, x) } else { best })
        .0
}

/// `vocab.txt` is one `piece index` pair a line, in index order, the blank
/// last.
fn read_vocab(path: &Path) -> Result<Vec<String>, ModelError> {
    let text = std::fs::read_to_string(path).map_err(|e| ModelError::Weights(format!("{}: {e}", path.display())))?;
    let vocab: Vec<String> = text
        .lines()
        .map(|line| line.rsplit_once(' ').map_or(line, |(piece, _)| piece).to_string())
        .collect();
    if vocab.len() < 2 {
        return Err(ModelError::Weights(format!("{} is not a vocabulary", path.display())));
    }
    Ok(vocab)
}

/// Pieces joined into words at SentencePiece's word marker. A word starts
/// where its first piece was emitted and ends where its last piece's duration
/// runs out.
fn words(pieces: &[(usize, usize, usize)], vocab: &[String]) -> Vec<Word> {
    let mut words: Vec<Word> = Vec::new();
    for &(piece, frame, duration) in pieces {
        let text = &vocab[piece];
        if text.starts_with('<') && text.ends_with('>') {
            continue;
        }
        let start = frame as f64 * FRAME_SEC;
        let end = (frame + duration) as f64 * FRAME_SEC;
        match text.strip_prefix('▁') {
            Some(rest) => words.push(Word {
                text: rest.to_string(),
                start,
                end,
            }),
            None => match words.last_mut() {
                Some(word) => {
                    word.text.push_str(text);
                    word.end = end;
                }
                None => words.push(Word {
                    text: text.to_string(),
                    start,
                    end,
                }),
            },
        }
    }
    words.retain(|w| !w.text.is_empty());
    words
}

/// Unnormalised log-mel features, row-major `[frame][MELS]`, one frame every
/// 10 ms with the first centred on the first sample.
pub fn log_mel(samples: &[f32]) -> Vec<f32> {
    let frames = samples.len() / HOP + 1;
    let mut emphasised = Vec::with_capacity(samples.len());
    let mut previous = 0.0f32;
    for (i, &s) in samples.iter().enumerate() {
        emphasised.push(if i == 0 { s } else { s - 0.97 * previous });
        previous = s;
    }
    // A symmetric window, as `torch.hann_window(periodic=False)`, centred in
    // the FFT frame.
    let mut window = vec![0.0f32; N_FFT];
    let offset = (N_FFT - WIN) / 2;
    for i in 0..WIN {
        window[offset + i] = (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (WIN - 1) as f64).cos()) as f32;
    }
    let bank = mel_filterbank();
    let fft = FftPlanner::<f32>::new().plan_fft_forward(N_FFT);
    let bins = N_FFT / 2 + 1;
    let mut out = vec![0.0f32; frames * MELS];
    let mut buffer = vec![Complex::new(0.0f32, 0.0); N_FFT];
    let mut power = vec![0.0f32; bins];
    let half = (N_FFT / 2) as isize;
    for f in 0..frames {
        let centre = (f * HOP) as isize;
        for (i, slot) in buffer.iter_mut().enumerate() {
            let at = centre - half + i as isize;
            let s = if at >= 0 && (at as usize) < emphasised.len() { emphasised[at as usize] } else { 0.0 };
            *slot = Complex::new(s * window[i], 0.0);
        }
        fft.process(&mut buffer);
        for (p, c) in power.iter_mut().zip(&buffer) {
            *p = c.norm_sqr();
        }
        for m in 0..MELS {
            let energy: f32 = bank[m * bins..(m + 1) * bins].iter().zip(&power).map(|(w, p)| w * p).sum();
            out[f * MELS + m] = (energy + 2f32.powi(-24)).ln();
        }
    }
    out
}

/// Slaney's mel scale: linear below 1 kHz, logarithmic above.
fn hz_to_mel(hz: f64) -> f64 {
    let (f_sp, min_log_hz) = (200.0 / 3.0, 1000.0);
    let min_log_mel = min_log_hz / f_sp;
    let step = (6.4f64).ln() / 27.0;
    if hz >= min_log_hz { min_log_mel + (hz / min_log_hz).ln() / step } else { hz / f_sp }
}

fn mel_to_hz(mel: f64) -> f64 {
    let (f_sp, min_log_hz) = (200.0 / 3.0, 1000.0);
    let min_log_mel = min_log_hz / f_sp;
    let step = (6.4f64).ln() / 27.0;
    if mel >= min_log_mel { min_log_hz * ((mel - min_log_mel) * step).exp() } else { mel * f_sp }
}

/// `librosa.filters.mel(sr=16000, n_fft=512, n_mels=128, norm="slaney")`,
/// row-major `[mel][bin]`.
fn mel_filterbank() -> Vec<f32> {
    let bins = N_FFT / 2 + 1;
    let top = hz_to_mel(f64::from(SAMPLE_RATE) / 2.0);
    let points: Vec<f64> = (0..MELS + 2).map(|k| mel_to_hz(top * k as f64 / (MELS + 1) as f64)).collect();
    let mut bank = vec![0.0f32; MELS * bins];
    for m in 0..MELS {
        let (lo, mid, hi) = (points[m], points[m + 1], points[m + 2]);
        let norm = 2.0 / (hi - lo);
        for b in 0..bins {
            let hz = b as f64 * f64::from(SAMPLE_RATE) / N_FFT as f64;
            let rising = (hz - lo) / (mid - lo);
            let falling = (hi - hz) / (hi - mid);
            bank[m * bins + b] = (rising.min(falling).max(0.0) * norm) as f32;
        }
    }
    bank
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_line_up_with_encoder_frames() {
        for v in [WINDOW, CONTEXT, STEP, SEARCH] {
            assert_eq!(v % SUBSAMPLING, 0);
        }
    }

    #[test]
    fn cuts_fall_in_the_pauses() {
        // Loud everywhere but a pause near each place a cut is due.
        let frames = 7000;
        let mut features = vec![0.0f32; frames * MELS];
        for t in 0..frames {
            let pause = (2100..2130).contains(&t) || (3950..3990).contains(&t);
            let v = if pause { -10.0 } else { 0.0 };
            features[t * MELS..(t + 1) * MELS].fill(v);
        }
        let cuts = cuts(&features, frames);
        assert_eq!(cuts.len(), 5, "{cuts:?}");
        assert!((2100..2130).contains(&cuts[1]), "{cuts:?}");
        assert!((3950..3990).contains(&cuts[2]), "{cuts:?}");
        assert_eq!(*cuts.last().unwrap(), frames);
        for pair in cuts.windows(2) {
            assert!(pair[1] - pair[0] <= STEP + 2 * SEARCH);
        }
    }

    #[test]
    fn the_mel_scale_round_trips_and_the_bank_covers_the_spectrum() {
        for hz in [0.0, 440.0, 1000.0, 4000.0, 8000.0] {
            assert!((mel_to_hz(hz_to_mel(hz)) - hz).abs() < 1e-6);
        }
        let bank = mel_filterbank();
        let bins = N_FFT / 2 + 1;
        for m in 0..MELS {
            assert!(bank[m * bins..(m + 1) * bins].iter().any(|w| *w > 0.0), "band {m} is empty");
        }
    }

    #[test]
    fn a_tone_lights_the_band_it_is_in() {
        let samples: Vec<f32> = (0..16_000).map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 16_000.0).sin() * 0.5).collect();
        let features = log_mel(&samples);
        assert_eq!(features.len() / MELS, 16_000 / HOP + 1);
        let row = &features[50 * MELS..51 * MELS];
        let loudest = argmax(row);
        let band_hz = mel_to_hz(hz_to_mel(8000.0) * (loudest + 1) as f64 / (MELS + 1) as f64);
        assert!((band_hz - 1000.0).abs() < 60.0, "loudest band at {band_hz} Hz");
    }

    #[test]
    fn pieces_join_into_words_at_the_marker() {
        let vocab: Vec<String> = ["<unk>", "▁Ke", "er", "thi", "▁said", ".", "<blk>"].iter().map(|s| s.to_string()).collect();
        let pieces = [(1, 10, 1), (2, 11, 1), (3, 12, 2), (4, 20, 3), (5, 23, 1)];
        let w = words(&pieces, &vocab);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].text, "Keerthi");
        assert!((w[0].start - 0.8).abs() < 1e-9 && (w[0].end - 1.12).abs() < 1e-9);
        assert_eq!(w[1].text, "said.");
    }
}
