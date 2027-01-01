//! The microphone: what it hears, handed from the audio thread to whoever
//! writes it down.
//!
//! As with the mixer, the part with behaviour has no device in it. The audio
//! callback may not wait or allocate, so it puts samples in a [`Ring`] of
//! fixed size and the recording thread takes them out at its own pace.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};

#[derive(Debug, thiserror::Error)]
pub enum MicrophoneError {
    #[error("no microphone is connected")]
    NoDevice,
    #[error("the microphone gives a kind of audio this cannot record ({0})")]
    Format(SampleFormat),
    #[error("the microphone would not start: {0}")]
    Device(#[from] cpal::Error),
}

/// How much the ring holds: long enough to sit out a disk that stalls.
const RING_SEC: usize = 10;

/// Samples on their way from one thread to one other, with no locks.
struct Ring {
    /// The bits of each `f32`.
    samples: Box<[AtomicU32]>,
    /// How many have ever been put in and taken out.
    written: AtomicUsize,
    read: AtomicUsize,
    /// Set when there was no room: a recording with a hole in it must not
    /// pass for a whole one.
    overflowed: AtomicBool,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            samples: (0..capacity.max(1)).map(|_| AtomicU32::new(0)).collect(),
            written: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            overflowed: AtomicBool::new(false),
        }
    }

    /// Put a buffer in whole, or not at all: part of one would leave the
    /// channels of everything after it out of step.
    fn push(&self, samples: impl ExactSizeIterator<Item = f32>) {
        let written = self.written.load(Ordering::Relaxed);
        let waiting = written - self.read.load(Ordering::Acquire);
        let count = samples.len();
        if waiting + count > self.samples.len() {
            self.overflowed.store(true, Ordering::Relaxed);
            return;
        }
        for (k, sample) in samples.enumerate() {
            self.samples[(written + k) % self.samples.len()].store(sample.to_bits(), Ordering::Relaxed);
        }
        // Released after the samples, so the reader never sees the count
        // without them.
        self.written.store(written + count, Ordering::Release);
    }

    fn drain(&self, into: &mut Vec<f32>) {
        let read = self.read.load(Ordering::Relaxed);
        let written = self.written.load(Ordering::Acquire);
        into.extend((read..written).map(|k| f32::from_bits(self.samples[k % self.samples.len()].load(Ordering::Relaxed))));
        self.read.store(written, Ordering::Release);
    }
}

/// The default microphone, listening from when it is opened until dropped.
pub struct Microphone {
    name: String,
    sample_rate: u32,
    channels: usize,
    ring: Arc<Ring>,
    failure: Arc<Mutex<Option<String>>>,
    // Held to keep the stream alive; dropping it closes the device.
    _stream: cpal::Stream,
}

impl Microphone {
    pub fn open() -> Result<Self, MicrophoneError> {
        let device = cpal::default_host().default_input_device().ok_or(MicrophoneError::NoDevice)?;
        let name = device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "Microphone".into());
        let config = device.default_input_config()?;
        let (sample_rate, channels) = (config.sample_rate(), usize::from(config.channels()));
        let ring = Arc::new(Ring::new(sample_rate as usize * channels * RING_SEC));
        let failure = Arc::new(Mutex::new(None));
        let (r, f) = (ring.clone(), failure.clone());
        let stream = match config.sample_format() {
            SampleFormat::F32 => listen::<f32>(&device, config.into(), r, f),
            SampleFormat::I16 => listen::<i16>(&device, config.into(), r, f),
            SampleFormat::I32 => listen::<i32>(&device, config.into(), r, f),
            other => return Err(MicrophoneError::Format(other)),
        }?;
        stream.play()?;
        Ok(Self { name, sample_rate, channels, ring, failure, _stream: stream })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Add what was heard since the last time to `into`, the channels
    /// interleaved.
    pub fn drain(&self, into: &mut Vec<f32>) {
        self.ring.drain(into);
    }

    /// Why what was heard is no longer whole, if it is not: the microphone
    /// went away, or nobody took its samples in time.
    pub fn failure(&self) -> Option<String> {
        if self.ring.overflowed.load(Ordering::Relaxed) {
            return Some("the computer could not keep up with the microphone".into());
        }
        self.failure.lock().ok()?.clone()
    }
}

fn listen<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    ring: Arc<Ring>,
    failure: Arc<Mutex<Option<String>>>,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    device.build_input_stream(
        config,
        move |data: &[T], _: &_| ring.push(data.iter().map(|s| f32::from_sample_(*s))),
        move |error: cpal::Error| match error.kind() {
            // The stream goes on after these.
            ErrorKind::Xrun | ErrorKind::RealtimeDenied => eprintln!("microphone: {error}"),
            // Another device took over, which may run at another rate: what
            // it gives cannot go on the end of what this one gave.
            _ => {
                if let Ok(mut failure) = failure.lock() {
                    failure.get_or_insert(error.to_string());
                }
            }
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drained(ring: &Ring) -> Vec<f32> {
        let mut out = Vec::new();
        ring.drain(&mut out);
        out
    }

    #[test]
    fn samples_come_out_as_they_went_in_round_the_end_of_the_ring() {
        let ring = Ring::new(5);
        for k in 0..20 {
            let block = [k as f32, k as f32 + 0.5, -1.0];
            ring.push(block.into_iter());
            assert_eq!(drained(&ring), block);
        }
        assert!(drained(&ring).is_empty());
        assert!(!ring.overflowed.load(Ordering::Relaxed));
    }

    #[test]
    fn a_buffer_with_no_room_is_left_out_whole_and_said() {
        let ring = Ring::new(5);
        ring.push([1.0, 2.0, 3.0, 4.0].into_iter());
        ring.push([5.0, 6.0].into_iter());
        assert!(ring.overflowed.load(Ordering::Relaxed));
        assert_eq!(drained(&ring), [1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn two_threads_lose_nothing_between_them() {
        let ring = Arc::new(Ring::new(1 << 16));
        let writer = ring.clone();
        let count = 50_000;
        let thread = std::thread::spawn(move || {
            for k in (0..count).step_by(10) {
                writer.push((k..k + 10).map(|x| x as f32).collect::<Vec<_>>().into_iter());
            }
        });
        let mut out = Vec::new();
        while out.len() < count {
            ring.drain(&mut out);
        }
        thread.join().unwrap();
        assert!(out.iter().enumerate().all(|(k, x)| *x == k as f32));
    }
}
