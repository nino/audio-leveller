//! What the audio callback does, with no audio device in sight.
//!
//! Separated from the device so it can be tested by calling it: a real-time
//! callback that can only be exercised by playing sound is a callback nobody
//! checks. Everything here runs on the audio thread, so it allocates nothing,
//! locks nothing, and never blocks — which is also why the state it reads is a
//! set of atomics rather than a mutex.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use leveller_dsp::resample::{Converter, ResampleOptions};

/// One clip's audio, ready to play.
pub struct Clip {
    pub channels: Vec<Vec<f32>>,
    pub sample_rate: u32,
}

impl Clip {
    pub fn len(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// One device frame of every channel, into `into`, which holds one value
    /// per channel.
    ///
    /// With a converter the clip is at another rate, and each value is
    /// computed from the clip's frames around that moment. Without one it is a
    /// plain read, so a clip at the device's rate plays exactly as it was
    /// given; so does a clip whose rate is unknown, at whatever rate the
    /// device runs.
    fn read(&self, frame: usize, converter: Option<&Converter>, into: &mut [f32]) {
        for (value, channel) in into.iter_mut().zip(&self.channels) {
            *value = match converter {
                None => channel.get(frame).copied().unwrap_or(0.0),
                Some(converter) if frame < converter.output_length(channel.len()) => {
                    converter.sample(channel, frame)
                }
                Some(_) => 0.0,
            };
        }
    }
}

/// One output channel of a frame from [`Clip::read`], folding or duplicating
/// as needed.
///
/// A mono clip plays out of both speakers rather than out of the left one,
/// and a stereo clip on a mono device is summed.
fn route(frame: &[f32], out_channel: usize, out_channels: usize) -> f32 {
    match frame.len() {
        0 => 0.0,
        1 => frame[0],
        n if out_channels == 1 => frame.iter().sum::<f32>() / n as f32,
        n => frame[out_channel.min(n - 1)],
    }
}

/// What the main thread tells the audio thread, and what it reads back.
///
/// Every field is an atomic because both threads touch them and the audio one
/// may not wait.
pub struct Shared {
    /// Which clip is playing.
    pub clip: AtomicUsize,
    /// The playhead, in device frames, which a clip at another rate is
    /// converted to.
    pub position: AtomicU64,
    pub playing: AtomicBool,
    pub looping: AtomicBool,
    /// The loop region, in device frames. Equal values mean the whole clip.
    pub region_start: AtomicU64,
    pub region_end: AtomicU64,
    /// Set by the callback when it runs off the end without looping, so the
    /// interface can put the button back.
    pub finished: AtomicBool,
    /// Set by the callback when it has handed the device two whole buffers
    /// of silence after the last audible one, so the device can be closed
    /// without cutting off the fade-out that went before it. Two because a
    /// device asks for a buffer while the one before is still queued to
    /// play: being asked for the first silent one says the fade was taken,
    /// not that it was heard; being asked for the second says the fade has
    /// gone out.
    pub quiet: AtomicBool,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            clip: AtomicUsize::new(0),
            position: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            looping: AtomicBool::new(true),
            region_start: AtomicU64::new(0),
            region_end: AtomicU64::new(0),
            finished: AtomicBool::new(false),
            quiet: AtomicBool::new(true),
        }
    }
}

impl Shared {
    /// The region actually in force: the stored one, or the whole clip.
    fn region(&self, length: u64) -> (u64, u64) {
        let start = self.region_start.load(Ordering::Relaxed).min(length);
        let end = self.region_end.load(Ordering::Relaxed).min(length);
        if end > start {
            (start, end)
        } else {
            (0, length)
        }
    }
}

/// Frames of crossfade when the clip changes under the playhead.
///
/// Four milliseconds at 48 kHz. The point of this player is switching between
/// versions of the same passage mid-word without losing the position, and a
/// hard switch there is a click — which is both unpleasant and, worse, a cue:
/// a listener can hear *that* something changed and start scoring the switch
/// rather than the sound.
const CROSSFADE: usize = 192;

/// Frames of fade when playback starts, stops, or runs off the end.
///
/// Five milliseconds at 48 kHz. Starting or stopping on a sample that is not
/// zero is a step in the waveform, and a step is a click: going from silence
/// to the middle of a vowel, or cutting it off there, sounds like a tick on
/// top of the speech. Five milliseconds is far too short to hear as a fade on
/// a word's attack or tail, and long enough that the step spreads below
/// anything audible as a click.
const FADE: usize = 240;

/// The gain for a fade `level` of the way in, from 0 to 1: a raised cosine
/// rather than a straight line, so the slope is zero at both ends and the
/// fade itself has no corner to click on.
fn fade_gain(level: f32) -> f32 {
    0.5 - 0.5 * (level * std::f32::consts::PI).cos()
}

/// Everything the audio thread owns.
pub struct Mixer {
    clips: Vec<Clip>,
    /// For each clip at a rate other than the device's, the conversion to it.
    ///
    /// The mixer reads one clip frame per device frame, so a clip at any other
    /// rate read directly plays at the wrong speed and pitch: a 44.1 kHz
    /// recording on a 48 kHz device comes out about a semitone and a half
    /// sharp. Converting as it plays, rather than the whole clip before the
    /// first sound, keeps a click on Play instant however long the clip is.
    /// Opening the device at the clip's rate instead would, on macOS, change
    /// the rate of the whole device under every other app using it, and could
    /// not serve clips of two rates at once.
    ///
    /// One per source rate rather than one per clip, since the clips of a
    /// listening test are usually all at one rate and each filter table is
    /// tens of kilobytes.
    converters: Vec<Converter>,
    /// Which of `converters` each clip plays through, if any.
    converter_of: Vec<Option<usize>>,
    /// Each clip's length in device frames.
    lengths: Vec<usize>,
    /// One frame of the clip playing, and of the one fading out, read once
    /// per frame and then routed to every output: converting is the costly
    /// part, and an interface with many outputs would otherwise convert the
    /// same clip channel once for each of them. Sized here so the audio
    /// thread never allocates.
    next_frame: Vec<f32>,
    old_frame: Vec<f32>,
    shared: Arc<Shared>,
    /// The clip and playhead the last callback ended on, so a change of clip
    /// or a jump of the playhead can be crossfaded.
    last_clip: usize,
    last_position: u64,
    /// What a crossfade fades out of: a clip, and where in it, which moves on
    /// a frame at a time like the playhead.
    old_clip: usize,
    old_position: u64,
    /// How far through a crossfade, in frames.
    fading: usize,
    /// How far faded in, from 0 (silent) to 1, moving towards 1 while
    /// playing and towards 0 after, a step of `1 / FADE` a frame.
    level: f32,
    /// Whole buffers of silence handed out since the last audible one, up to
    /// the two that make it [`Shared::quiet`].
    silent_buffers: u8,
}

impl Mixer {
    /// A mixer for a device running at `rate` frames a second. A clip whose
    /// rate is unknown (zero) plays at the device's rather than not at all.
    pub fn new(clips: Vec<Clip>, shared: Arc<Shared>, rate: u32) -> Self {
        let mut rates: Vec<u32> = Vec::new();
        let mut converters = Vec::new();
        let converter_of: Vec<Option<usize>> = clips
            .iter()
            .map(|clip| {
                let from = clip.sample_rate;
                if rate == 0 || from == 0 || from == rate {
                    return None;
                }
                Some(rates.iter().position(|r| *r == from).unwrap_or_else(|| {
                    rates.push(from);
                    converters.push(Converter::new(from, rate, &ResampleOptions::default()));
                    converters.len() - 1
                }))
            })
            .collect();
        let lengths = clips
            .iter()
            .zip(&converter_of)
            .map(|(clip, converter)| {
                converter.map_or(clip.len(), |c| converters[c].output_length(clip.len()))
            })
            .collect();
        let width = clips.iter().map(|c| c.channels.len()).max().unwrap_or(0);
        Self {
            clips,
            converters,
            converter_of,
            lengths,
            next_frame: vec![0.0; width],
            old_frame: vec![0.0; width],
            shared,
            last_clip: 0,
            last_position: 0,
            old_clip: 0,
            old_position: 0,
            fading: 0,
            level: 0.0,
            silent_buffers: 2,
        }
    }

    pub fn clips(&self) -> &[Clip] {
        &self.clips
    }

    /// Device frames in the longest clip, which is what the playhead runs over.
    pub fn length(&self) -> usize {
        self.lengths.iter().copied().max().unwrap_or(0)
    }

    /// Fill one buffer of interleaved output.
    ///
    /// The whole player is here: one shared playhead across every clip, so
    /// switching mid-word keeps the position exactly, which is the only way to
    /// hear a small difference.
    pub fn fill(&mut self, out: &mut [f32], out_channels: usize) {
        out.fill(0.0);
        let length = self.length() as u64;
        let playing = self.shared.playing.load(Ordering::Relaxed);
        // Nothing to play, or stopped and already faded out: silence, and the
        // device may close.
        if length == 0 && playing {
            // Nothing to play runs off the end at once, so whoever is waiting
            // for the end hears about it rather than showing Playing for good.
            self.shared.playing.store(false, Ordering::Relaxed);
            self.shared.finished.store(true, Ordering::Relaxed);
        }
        if out_channels == 0 || length == 0 || (!playing && self.level == 0.0) {
            self.silent_buffers = self.silent_buffers.saturating_add(1).min(2);
            if self.silent_buffers == 2 {
                self.shared.quiet.store(true, Ordering::Relaxed);
            }
            return;
        }
        self.silent_buffers = 0;
        self.shared.quiet.store(false, Ordering::Relaxed);

        let wanted = self
            .shared
            .clip
            .load(Ordering::Relaxed)
            .min(self.clips.len() - 1);
        let (region_start, region_end) = self.shared.region(length);
        let sent = self.shared.position.load(Ordering::Relaxed);
        let mut position = sent.clamp(region_start, region_end);
        let looping = self.shared.looping.load(Ordering::Relaxed);

        // A new clip, or a playhead that is not where the last buffer left it
        // (a seek, or a region that moved under it), while something is
        // audible: fade out of what was playing rather than jump. From
        // silence there is nothing to fade out of, and the fade-in covers it.
        if self.level > 0.0 && (wanted != self.last_clip || position != self.last_position) {
            self.old_clip = self.last_clip;
            self.old_position = self.last_position;
            self.fading = CROSSFADE;
        }

        let step = 1.0 / FADE as f32;
        for frame in out.chunks_exact_mut(out_channels) {
            if position >= region_end {
                if looping {
                    // Back to the start is a jump like any seek, so it is
                    // crossfaded too: out of what follows the region, into
                    // its start.
                    self.old_clip = wanted;
                    self.old_position = position;
                    self.fading = CROSSFADE;
                    position = region_start;
                } else {
                    // Only a run off the end is finished: a pause whose
                    // fade-out happened to reach the end is still a pause,
                    // and Play should carry on from it rather than start over.
                    if playing {
                        self.shared.playing.store(false, Ordering::Relaxed);
                        self.shared.finished.store(true, Ordering::Relaxed);
                    }
                    // The taper below has already brought it to silence.
                    self.level = 0.0;
                    self.fading = 0;
                    break;
                }
            }

            self.level = if playing {
                (self.level + step).min(1.0)
            } else {
                (self.level - step).max(0.0)
            };
            if self.level == 0.0 {
                // Faded out: the rest of the buffer is silence, and the
                // playhead stays where the sound stopped. A crossfade cut
                // short here has nothing left to fade.
                self.fading = 0;
                break;
            }
            let mut gain = fade_gain(self.level);
            // Running off the end is a stop too, so it tapers to silence over
            // the last frames rather than cutting off wherever the clip
            // happens to end. So does a clip that ends before the timeline
            // does, or before a loop goes round, since the crossfade at the
            // loop would have nothing after the end to fade out of. A loop
            // region inside the clip has, and is left to the crossfade.
            let clip_end = self.lengths[wanted] as u64;
            if !looping || region_end >= clip_end {
                let left = region_end.min(clip_end).saturating_sub(position) as f32 / FADE as f32;
                gain = gain.min(fade_gain(left.min(1.0)));
            }

            let at = position as usize;
            // A crossfade only while one is running; otherwise this is a plain
            // read from one clip.
            let mix = if self.fading > 0 {
                let t = 1.0 - self.fading as f32 / CROSSFADE as f32;
                self.fading -= 1;
                Some(t)
            } else {
                None
            };

            let next = &mut self.next_frame[..self.clips[wanted].channels.len()];
            let converter = self.converter_of[wanted].map(|c| &self.converters[c]);
            self.clips[wanted].read(at, converter, next);
            let old = &mut self.old_frame[..self.clips[self.old_clip].channels.len()];
            if mix.is_some() {
                let converter = self.converter_of[self.old_clip].map(|c| &self.converters[c]);
                self.clips[self.old_clip].read(self.old_position as usize, converter, old);
                self.old_position += 1;
            }

            for (channel, sample) in frame.iter_mut().enumerate() {
                let next = route(next, channel, out_channels);
                let mixed = match mix {
                    None => next,
                    Some(t) => {
                        let old = route(old, channel, out_channels);
                        // Equal-power, so the sum holds its level through the
                        // crossfade rather than dipping in the middle.
                        let angle = t * std::f32::consts::FRAC_PI_2;
                        old * angle.cos() + next * angle.sin()
                    }
                };
                *sample = mixed * gain;
            }

            position += 1;
        }

        self.last_clip = wanted;
        self.last_position = position;
        // Only if nobody moved the playhead while this buffer was being
        // made: a seek that landed meanwhile wins, and the next buffer
        // crossfades to it.
        let _ = self.shared.position.compare_exchange(
            sent,
            position,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(value: f32, len: usize) -> Clip {
        Clip {
            channels: vec![vec![value; len]],
            sample_rate: 48_000,
        }
    }

    /// A clip whose samples are their own index, so where the playhead was is
    /// readable straight off the output.
    fn ramp(len: usize) -> Clip {
        Clip {
            channels: vec![(0..len).map(|i| i as f32).collect()],
            sample_rate: 48_000,
        }
    }

    fn mixer(clips: Vec<Clip>) -> (Mixer, Arc<Shared>) {
        let shared = Arc::new(Shared::default());
        (Mixer::new(clips, shared.clone(), 48_000), shared)
    }

    /// Put a mixer in the middle of playing, faded all the way in and with
    /// the playhead and clip it is set to taken as where it already was, so
    /// a test reads exact samples rather than the fade-in from silence or a
    /// crossfade from frame zero.
    fn already_playing(mixer: &mut Mixer, shared: &Shared) {
        shared.playing.store(true, Ordering::Relaxed);
        mixer.level = 1.0;
        mixer.last_position = shared.position.load(Ordering::Relaxed);
        mixer.last_clip = shared.clip.load(Ordering::Relaxed).min(mixer.clips.len().saturating_sub(1));
    }

    #[test]
    fn nothing_comes_out_until_it_is_playing() {
        let (mut mixer, _shared) = mixer(vec![clip(0.5, 100)]);
        let mut out = vec![9.0f32; 16];
        mixer.fill(&mut out, 1);
        assert!(out.iter().all(|s| *s == 0.0), "silence, and cleared");
    }

    #[test]
    fn playing_reads_the_clip_and_advances_the_playhead() {
        let (mut mixer, shared) = mixer(vec![ramp(10_000)]);

        let mut out = vec![0.0f32; 8];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        assert_eq!(out, vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
        assert_eq!(shared.position.load(Ordering::Relaxed), 8);

        mixer.fill(&mut out, 1);
        assert_eq!(out[0], 8.0, "it carried on where it left off");
    }

    #[test]
    fn switching_clips_keeps_the_position() {
        // The whole point of the player: the same moment, a different version.
        let (mut mixer, shared) = mixer(vec![ramp(1_000), ramp(1_000)]);

        let mut out = vec![0.0f32; 500];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        let position = shared.position.load(Ordering::Relaxed);

        shared.clip.store(1, Ordering::Relaxed);
        mixer.fill(&mut out, 1);
        assert_eq!(
            shared.position.load(Ordering::Relaxed),
            position + 500,
            "the playhead should not have jumped"
        );
    }

    #[test]
    fn a_switch_is_crossfaded_rather_than_cut() {
        // A hard switch is a click, and a click is a cue: a listener hears
        // *that* something changed and starts scoring the switch.
        let (mut mixer, shared) = mixer(vec![clip(1.0, 10_000), clip(-1.0, 10_000)]);

        let mut out = vec![0.0f32; 64];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        assert!(out.iter().all(|s| (*s - 1.0).abs() < 1e-6));

        shared.clip.store(1, Ordering::Relaxed);
        let mut faded = vec![0.0f32; CROSSFADE + 64];
        mixer.fill(&mut faded, 1);

        // No sample-to-sample jump anywhere near the size of the switch itself.
        let worst = faded
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < 0.05, "a step of {worst} in a 2.0 switch");
        // And it did get all the way to the new clip.
        assert!((faded.last().unwrap() - -1.0).abs() < 1e-6);
    }

    #[test]
    fn a_crossfade_holds_its_level_through_the_middle() {
        // Equal-power, not linear: two uncorrelated clips crossfaded linearly
        // dip by 3 dB halfway, which is audible as a hole.
        let (mut mixer, shared) = mixer(vec![clip(1.0, 10_000), clip(1.0, 10_000)]);
        let mut out = vec![0.0f32; 32];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);

        shared.clip.store(1, Ordering::Relaxed);
        let mut faded = vec![0.0f32; CROSSFADE];
        mixer.fill(&mut faded, 1);
        // Identical clips: equal-power crossfading gives up to +3 dB in the
        // middle, and what matters is that it never *dips*.
        let quietest = faded.iter().copied().fold(f32::MAX, f32::min);
        assert!(quietest >= 0.99, "the crossfade dipped to {quietest}");
    }

    #[test]
    fn a_loop_region_repeats_rather_than_running_on() {
        let (mut mixer, shared) = mixer(vec![ramp(1_000)]);
        shared.region_start.store(100, Ordering::Relaxed);
        shared.region_end.store(110, Ordering::Relaxed);
        shared.position.store(100, Ordering::Relaxed);

        let mut out = vec![0.0f32; 25];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        // Ten frames of region, two and a half times round.
        assert_eq!(
            &out[..10],
            &(100..110).map(|i| i as f32).collect::<Vec<_>>()[..]
        );
        assert_eq!(shared.position.load(Ordering::Relaxed), 105, "back round to the middle");
        assert!(shared.playing.load(Ordering::Relaxed));
    }

    #[test]
    fn without_looping_it_stops_at_the_end_and_says_so() {
        let (mut mixer, shared) = mixer(vec![ramp(10)]);
        shared.looping.store(false, Ordering::Relaxed);

        let mut out = vec![0.0f32; 20];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        assert!(out[9] > 0.0 && out[9] < 9.0, "tapered into the end, not cut");
        assert!(out[10..].iter().all(|s| *s == 0.0), "and nothing after the end");
        assert!(!shared.playing.load(Ordering::Relaxed));
        assert!(shared.finished.load(Ordering::Relaxed));
    }

    #[test]
    fn a_mono_clip_plays_out_of_both_speakers() {
        let (mut mixer, shared) = mixer(vec![clip(0.5, 10_000)]);
        let mut out = vec![0.0f32; 8];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 2);
        assert!(out.iter().all(|s| (*s - 0.5).abs() < 1e-6), "{out:?}");
    }

    #[test]
    fn a_stereo_clip_on_a_mono_device_is_summed() {
        let stereo = Clip {
            channels: vec![vec![1.0; 10_000], vec![0.0; 10_000]],
            sample_rate: 48_000,
        };
        let (mut mixer, shared) = mixer(vec![stereo]);
        let mut out = vec![0.0f32; 8];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        assert!(out.iter().all(|s| (*s - 0.5).abs() < 1e-6), "{out:?}");
    }

    #[test]
    fn clips_of_different_lengths_share_one_timeline() {
        // The shorter clip runs out and goes quiet rather than looping early or
        // reading past its end, and tapers into its end rather than stopping
        // dead there.
        let (mut mixer, shared) = mixer(vec![clip(1.0, 1_000), clip(1.0, 10_000)]);
        shared.clip.store(0, Ordering::Relaxed);

        let mut out = vec![0.0f32; 2_000];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        assert_eq!(out[5], 1.0);
        assert!(worst_step(&out) < 0.02, "a step of {}", worst_step(&out));
        assert!(out[1_000..].iter().all(|s| *s == 0.0), "past the short clip's end");
        assert_eq!(
            shared.position.load(Ordering::Relaxed),
            2_000,
            "but time went on"
        );
    }

    #[test]
    fn a_clip_index_out_of_range_plays_the_last_one_rather_than_panicking() {
        let (mut mixer, shared) = mixer(vec![clip(0.25, 10_000)]);
        shared.clip.store(99, Ordering::Relaxed);
        let mut out = vec![0.0f32; 8];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        assert!(out.iter().all(|s| (*s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn nothing_at_all_is_handled() {
        let mut out = vec![1.0f32; 8];

        let (mut empty, shared) = mixer(Vec::new());
        shared.playing.store(true, Ordering::Relaxed);
        empty.fill(&mut out, 2);
        assert!(out.iter().all(|s| *s == 0.0));

        out.fill(1.0);
        let (mut silent, shared) = mixer(vec![clip(1.0, 0)]);
        shared.playing.store(true, Ordering::Relaxed);
        silent.fill(&mut out, 2);
        assert!(out.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn a_backwards_region_is_read_as_the_whole_clip() {
        let (mut mixer, shared) = mixer(vec![ramp(100)]);
        shared.region_start.store(80, Ordering::Relaxed);
        shared.region_end.store(20, Ordering::Relaxed);

        let mut out = vec![0.0f32; 8];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        assert_eq!(out[0], 0.0, "it should start at the beginning");
    }

    /// Upward crossings of zero per second of output, which for a sine is its
    /// frequency.
    fn frequency(samples: &[f32], rate: u32) -> f64 {
        let crossings = samples
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        crossings as f64 * f64::from(rate) / samples.len() as f64
    }

    fn sine(tone: f64, rate: u32, frames: usize) -> Clip {
        Clip {
            channels: vec![
                (0..frames)
                    .map(|i| {
                        (2.0 * std::f64::consts::PI * tone * i as f64 / f64::from(rate)).sin()
                            as f32
                    })
                    .collect(),
            ],
            sample_rate: rate,
        }
    }

    #[test]
    fn a_clip_at_another_rate_plays_at_its_own_pitch() {
        // A 44.1 kHz recording on a 48 kHz device: read frame for frame, a
        // 1 kHz tone comes out at 1088 Hz, which is what was heard as the
        // recording sounding pitched up.
        let tone = 1_000.0;
        let (mut mixer, shared) = mixer(vec![sine(tone, 44_100, 44_100)]);
        assert_eq!(mixer.length(), 48_000, "one second stays one second");

        let mut out = vec![0.0f32; 24_000];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        let heard = frequency(&out, 48_000);
        assert!(
            (heard - tone).abs() < 5.0,
            "a {tone} Hz tone played at {heard} Hz"
        );
    }

    #[test]
    fn converting_as_it_plays_gives_what_converting_up_front_does() {
        // The callback converts a buffer at a time, and a seek or a buffer
        // boundary must not change a sample.
        let clip = sine(440.0, 44_100, 4_410);
        let whole = leveller_dsp::resample::resample(&clip.channels, 44_100, 48_000);
        let (mut mixer, shared) = mixer(vec![clip]);
        shared.looping.store(false, Ordering::Relaxed);
        shared.position.store(1_000, Ordering::Relaxed);

        let mut out = vec![0.0f32; 512];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        assert_eq!(&out[..], &whole[0][1_000..1_512]);
    }

    #[test]
    fn a_clip_at_the_device_rate_plays_sample_for_sample() {
        // No filtering when there is nothing to convert: what plays is the
        // file.
        let clip = sine(440.0, 48_000, 2_000);
        let samples = clip.channels[0][..1_000].to_vec();
        let (mut mixer, shared) = mixer(vec![clip]);
        let mut out = vec![0.0f32; 1_000];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        assert_eq!(out, samples);
    }

    #[test]
    fn a_clip_of_unknown_rate_plays_at_the_device_rate() {
        // The converter panics on a zero rate, and a panic on the way to the
        // audio thread would take the app with it.
        let unknown = Clip {
            channels: vec![vec![0.5; 1_000]],
            sample_rate: 0,
        };
        let (mut mixer, shared) = mixer(vec![unknown]);
        assert_eq!(mixer.length(), 1_000);
        let mut out = vec![0.0f32; 4];
        already_playing(&mut mixer, &shared);
        mixer.fill(&mut out, 1);
        assert_eq!(out, vec![0.5; 4]);
    }

    /// The largest step between neighbouring samples, which is what a click
    /// is.
    fn worst_step(samples: &[f32]) -> f32 {
        samples.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max)
    }

    #[test]
    fn starting_fades_in_rather_than_stepping_out_of_silence() {
        // A full-scale clip started cold: without a fade the first sample is
        // a step from silence to 1.0, which is the click.
        let (mut mixer, shared) = mixer(vec![clip(1.0, 10_000)]);
        shared.playing.store(true, Ordering::Relaxed);
        let mut out = vec![0.0f32; FADE + 64];
        mixer.fill(&mut out, 1);
        assert!(out[0] < 0.01, "it started at {}", out[0]);
        assert!(worst_step(&out) < 0.02, "a step of {}", worst_step(&out));
        assert!((out.last().unwrap() - 1.0).abs() < 1e-6, "and got all the way in");
    }

    #[test]
    fn pausing_fades_out_and_then_says_the_device_may_close() {
        let (mut mixer, shared) = mixer(vec![clip(1.0, 10_000)]);
        already_playing(&mut mixer, &shared);
        let mut out = vec![0.0f32; 64];
        mixer.fill(&mut out, 1);
        assert!(!shared.quiet.load(Ordering::Relaxed));

        shared.playing.store(false, Ordering::Relaxed);
        let mut faded = vec![0.0f32; FADE + 64];
        mixer.fill(&mut faded, 1);
        assert!((faded[0] - 1.0).abs() < 0.01, "it was cut at once to {}", faded[0]);
        assert!(worst_step(&faded) < 0.02, "a step of {}", worst_step(&faded));
        assert!(faded[FADE + 1..].iter().all(|s| *s == 0.0), "and then silence");
        // The buffer with the fade in it may not have reached the speaker
        // when the next is asked for, so closing then could cut it off: only
        // the second silent one after it says so.
        assert!(!shared.quiet.load(Ordering::Relaxed));
        mixer.fill(&mut out, 1);
        assert!(!shared.quiet.load(Ordering::Relaxed));
        mixer.fill(&mut out, 1);
        assert!(shared.quiet.load(Ordering::Relaxed));
    }

    #[test]
    fn the_playhead_stops_where_the_fade_out_ended() {
        let (mut mixer, shared) = mixer(vec![ramp(10_000)]);
        already_playing(&mut mixer, &shared);
        let mut out = vec![0.0f32; 100];
        mixer.fill(&mut out, 1);
        shared.playing.store(false, Ordering::Relaxed);
        mixer.fill(&mut out, 1);
        mixer.fill(&mut out, 1);
        mixer.fill(&mut out, 1);
        let stopped = shared.position.load(Ordering::Relaxed);
        assert!((100..=101 + FADE as u64).contains(&stopped), "it stopped at {stopped}");
        mixer.fill(&mut out, 1);
        assert_eq!(shared.position.load(Ordering::Relaxed), stopped, "and stays there");
    }

    #[test]
    fn a_seek_while_playing_is_crossfaded_rather_than_jumped() {
        // The first half at +1, the second at -1: a jump from one to the
        // other is a step of 2.
        let halves = Clip {
            channels: vec![(0..10_000).map(|i| if i < 5_000 { 1.0 } else { -1.0 }).collect()],
            sample_rate: 48_000,
        };
        let (mut mixer, shared) = mixer(vec![halves]);
        already_playing(&mut mixer, &shared);
        let mut out = vec![0.0f32; 64];
        mixer.fill(&mut out, 1);

        shared.position.store(7_000, Ordering::Relaxed);
        let mut faded = vec![0.0f32; CROSSFADE + 64];
        mixer.fill(&mut faded, 1);
        assert!(worst_step(&faded) < 0.05, "a step of {}", worst_step(&faded));
        assert!((faded.last().unwrap() - -1.0).abs() < 1e-6, "and it got there");
        assert_eq!(
            shared.position.load(Ordering::Relaxed),
            7_000 + faded.len() as u64,
            "playing on from where it was sent"
        );
    }

    #[test]
    fn running_off_the_end_tapers_rather_than_cutting() {
        let (mut mixer, shared) = mixer(vec![clip(1.0, 1_000)]);
        shared.looping.store(false, Ordering::Relaxed);
        shared.position.store(500, Ordering::Relaxed);
        already_playing(&mut mixer, &shared);
        let mut out = vec![0.0f32; 1_000];
        mixer.fill(&mut out, 1);
        assert!(worst_step(&out) < 0.02, "a step of {}", worst_step(&out));
        assert!(shared.finished.load(Ordering::Relaxed));
    }

    #[test]
    fn a_loop_round_is_crossfaded_rather_than_jumped() {
        // A region from the +1 half into the -1 half: each time round, the
        // end of the region is a step of 2 from its start.
        let halves = Clip {
            channels: vec![(0..10_000).map(|i| if i < 5_000 { 1.0 } else { -1.0 }).collect()],
            sample_rate: 48_000,
        };
        let (mut mixer, shared) = mixer(vec![halves]);
        shared.region_start.store(4_000, Ordering::Relaxed);
        shared.region_end.store(6_000, Ordering::Relaxed);
        shared.position.store(5_500, Ordering::Relaxed);
        already_playing(&mut mixer, &shared);
        let mut out = vec![0.0f32; 1_000];
        mixer.fill(&mut out, 1);
        assert!(worst_step(&out) < 0.05, "a step of {}", worst_step(&out));
    }

    #[test]
    fn a_pause_that_fades_into_the_end_is_not_a_finish() {
        // Play after a pause carries on; after a finish it starts over. A
        // pause in the last few milliseconds is still a pause.
        let (mut mixer, shared) = mixer(vec![clip(1.0, 1_000)]);
        shared.looping.store(false, Ordering::Relaxed);
        shared.position.store(900, Ordering::Relaxed);
        already_playing(&mut mixer, &shared);
        shared.playing.store(false, Ordering::Relaxed);
        let mut out = vec![0.0f32; 512];
        mixer.fill(&mut out, 1);
        assert!(!shared.finished.load(Ordering::Relaxed));
    }

    #[test]
    fn looping_the_whole_clip_tapers_into_the_end() {
        // Nothing follows the clip's end for the loop crossfade to fade out
        // of, so the end tapers instead of stepping from its last sample to
        // silence.
        let (mut mixer, shared) = mixer(vec![clip(1.0, 1_000)]);
        shared.position.store(500, Ordering::Relaxed);
        already_playing(&mut mixer, &shared);
        let mut out = vec![0.0f32; 1_000];
        mixer.fill(&mut out, 1);
        assert!(worst_step(&out) < 0.05, "a step of {}", worst_step(&out));
        assert!(shared.playing.load(Ordering::Relaxed), "and it went round");
    }

    #[test]
    fn playing_nothing_finishes_at_once() {
        let (mut mixer, shared) = mixer(vec![clip(1.0, 0)]);
        shared.playing.store(true, Ordering::Relaxed);
        let mut out = vec![0.0f32; 8];
        mixer.fill(&mut out, 1);
        assert!(!shared.playing.load(Ordering::Relaxed));
        assert!(shared.finished.load(Ordering::Relaxed));
    }
}
