//! The microphone thread: it does what the model says the microphone should
//! be doing ([`Microphone`]), writes takes, and sends the meter.
//!
//! One thread owns the device and the take being written, for the same reason
//! the audio thread owns the player: the stream is not `Send` everywhere, and
//! only one place should know whether anything is being recorded.

use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use leveller_io::takes::{Matched, TakeWriter};
use leveller_reader_ui::{Microphone, Msg, Taken};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::{REPAINT_INTERVAL, publish};

/// A microphone that has given exact zeros for this long is one the system
/// keeps the app from hearing.
const SILENT: Duration = Duration::from_millis(1500);
/// How long until a microphone that failed, or gives nothing, is opened
/// again: one may have been plugged in, or allowed in the meantime, and a
/// stream opened before it was allowed can stay silent after.
const RETRY: Duration = Duration::from_secs(3);

/// What the sheet's meter shows, sent apart from the view because it moves
/// twenty times a second.
#[derive(Clone, Copy, Serialize)]
struct Meter {
    /// The loudest sample since the last one, 1 being full scale.
    peak: f32,
    /// How long the take is, while one is recorded.
    seconds: Option<f64>,
}

pub fn thread(app: AppHandle, commands: Receiver<Microphone>) {
    let mut ears = Ears { app, source: None, tried: None, take: None, heard: Vec::new(), sound_at: Instant::now(), silent: false };
    let mut on = false;
    loop {
        // Closed, there is nothing to do until the model wants it again.
        let command = if on { commands.recv_timeout(REPAINT_INTERVAL) } else { commands.recv().map_err(|_| RecvTimeoutError::Disconnected) };
        match command {
            Ok(Microphone::Off) => {
                on = false;
                ears.close();
            }
            Ok(Microphone::Listening) => {
                on = true;
                ears.discard();
                // Said again for a sheet that has only just opened.
                ears.source = None;
                ears.open();
            }
            Ok(Microphone::Recording(recording)) => ears.record(&recording),
            Ok(Microphone::Finishing) => {
                // Not when it is another try at a take that is over.
                if ears.source.is_some() {
                    ears.listen();
                }
                ears.finish(None);
            }
            Ok(Microphone::Keeping) => {
                on = false;
                ears.source = None;
            }
            Err(RecvTimeoutError::Timeout) => ears.listen(),
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// What is being recorded.
struct Recording {
    file: TakeWriter,
    awake: Option<Awake>,
    /// Why it ended, when nobody ended it.
    cut_short: Option<String>,
}

/// Keeps the screen on for as long as it is held: a session is minutes of
/// reading from it with nobody touching the computer.
struct Awake {
    #[cfg(target_os = "macos")]
    caffeinate: Option<std::process::Child>,
}

impl Awake {
    fn new() -> Self {
        Self {
            // Ended with the app too, should it crash in the middle of one.
            #[cfg(target_os = "macos")]
            caffeinate: std::process::Command::new("/usr/bin/caffeinate").args(["-d", "-w", &std::process::id().to_string()]).spawn().ok(),
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(mut child) = self.caffeinate.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct Ears {
    app: AppHandle,
    source: Option<Source>,
    /// When opening it was last tried.
    tried: Option<Instant>,
    take: Option<Recording>,
    heard: Vec<f32>,
    /// When something other than an exact zero was last heard.
    sound_at: Instant,
    silent: bool,
}

impl Ears {
    fn open(&mut self) {
        self.tried = Some(Instant::now());
        self.sound_at = Instant::now();
        let opened = Source::open();
        let said = opened.as_ref().map(Source::name).map_err(Clone::clone);
        self.source = opened.ok();
        publish(&self.app, Msg::Microphone(said));
        if self.silent {
            // Still so until it is heard: the message should not blink.
            publish(&self.app, Msg::MicrophoneSilent(true));
        }
    }

    fn close(&mut self) {
        self.discard();
        self.source = None;
        self.silent = false;
    }

    fn discard(&mut self) {
        if let Some(take) = self.take.take() {
            take.file.discard();
        }
    }

    fn record(&mut self, recording: &Path) {
        let Some(source) = &mut self.source else {
            publish(&self.app, Msg::Taken(Err("the microphone went away".into())));
            return;
        };
        // What was heard before is not in the take.
        source.start();
        match TakeWriter::create(recording, source.channels(), source.sample_rate()) {
            Ok(file) => self.take = Some(Recording { file, awake: Some(Awake::new()), cut_short: None }),
            Err(e) => publish(&self.app, Msg::Taken(Err(e.to_string()))),
        }
    }

    /// Take what was heard since the last time.
    fn listen(&mut self) {
        let retry = self.tried.is_none_or(|at| at.elapsed() > RETRY);
        let Some(source) = &self.source else {
            if retry {
                self.open();
            }
            return;
        };
        self.heard.clear();
        source.drain(&mut self.heard);
        let failure = source.failure();
        let peak = self.heard.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        if peak > 0.0 {
            self.sound_at = Instant::now();
        }
        let silent = self.sound_at.elapsed() > SILENT;
        if silent != self.silent && (silent || peak > 0.0) {
            self.silent = silent;
            publish(&self.app, Msg::MicrophoneSilent(silent));
        }
        let mut stopped = failure;
        if let Some(take) = &mut self.take
            && let Err(e) = take.file.append(&self.heard)
        {
            stopped = Some(e.to_string());
        }
        let seconds = self.take.as_ref().map(|take| take.file.seconds());
        let _ = self.app.emit("microphone", Meter { peak, seconds });
        if stopped.is_some() {
            self.source = None;
            if self.take.is_some() {
                self.finish(stopped);
            } else {
                // Another microphone became the default, say: listen to that.
                self.open();
            }
        } else if self.silent && self.take.is_none() && retry {
            self.source = None;
            self.open();
        }
    }

    /// End the take, if one is being recorded, and hand it over.
    fn finish(&mut self, cut_short: Option<String>) {
        let Some(take) = &mut self.take else { return };
        take.awake = None;
        // Why it ended is still so when only the second try can write it.
        take.cut_short = take.cut_short.take().or(cut_short);
        match take.file.finish() {
            Ok((file, seconds)) => {
                let cut_short = self.take.take().and_then(|take| take.cut_short);
                // Where that cannot be told, all of it as it is.
                let (spoken, level) = crate::heard_in(&self.app, &file).unwrap_or(((0.0, seconds), Matched::default()));
                publish(&self.app, Msg::Taken(Ok(Taken { file, seconds, spoken, level, cut_short })));
            }
            Err(e) => publish(&self.app, Msg::Unwritten(e.to_string())),
        }
    }
}

/// Where the sound comes from.
enum Source {
    Device(leveller_audio::Microphone),
    #[cfg(debug_assertions)]
    File(FromFile),
}

impl Source {
    fn open() -> Result<Self, String> {
        #[cfg(debug_assertions)]
        if let Some(path) = std::env::var_os("SCRIPT_READER_INPUT") {
            return FromFile::open(Path::new(&path)).map(Self::File);
        }
        leveller_audio::Microphone::open().map(Self::Device).map_err(|e| {
            let text = e.to_string();
            let mut letters = text.chars();
            // It is shown as a sentence of its own.
            letters.next().map_or(String::new(), |first| format!("{}{}.", first.to_uppercase(), letters.as_str()))
        })
    }

    fn name(&self) -> String {
        match self {
            Self::Device(m) => m.name().to_string(),
            #[cfg(debug_assertions)]
            Self::File(_) => "A file".into(),
        }
    }

    fn sample_rate(&self) -> u32 {
        match self {
            Self::Device(m) => m.sample_rate(),
            #[cfg(debug_assertions)]
            Self::File(f) => f.audio.signal.sample_rate(),
        }
    }

    fn channels(&self) -> usize {
        match self {
            Self::Device(m) => m.channels(),
            #[cfg(debug_assertions)]
            Self::File(_) => 1,
        }
    }

    /// Forget what was heard until now.
    fn start(&mut self) {
        match self {
            Self::Device(m) => m.drain(&mut Vec::new()),
            #[cfg(debug_assertions)]
            Self::File(f) => (f.since, f.given) = (Instant::now(), std::cell::Cell::new(0)),
        }
    }

    fn drain(&self, into: &mut Vec<f32>) {
        match self {
            Self::Device(m) => m.drain(into),
            #[cfg(debug_assertions)]
            Self::File(f) => f.drain(into),
        }
    }

    fn failure(&self) -> Option<String> {
        match self {
            Self::Device(m) => m.failure(),
            #[cfg(debug_assertions)]
            Self::File(_) => None,
        }
    }
}

/// A recording played in as if it were spoken, from the moment Record is
/// pressed: how the whole path from the sheet to the comp is tried without a
/// person, or the permission to hear one. Only in a debug build, and only
/// when `SCRIPT_READER_INPUT` names the file.
#[cfg(debug_assertions)]
struct FromFile {
    audio: leveller_wav::Audio,
    since: Instant,
    given: std::cell::Cell<usize>,
}

#[cfg(debug_assertions)]
impl FromFile {
    fn open(path: &Path) -> Result<Self, String> {
        let audio = leveller_io::reader::read_recording(path).map_err(|e| e.to_string())?;
        Ok(Self { audio, since: Instant::now(), given: std::cell::Cell::new(0) })
    }

    fn drain(&self, into: &mut Vec<f32>) {
        let samples = self.audio.signal.channel(0);
        let due = (self.since.elapsed().as_secs_f64() * f64::from(self.audio.signal.sample_rate())) as usize;
        // Past its end, the faint noise of a room.
        into.extend((self.given.get()..due).map(|i| samples.get(i).copied().unwrap_or(1e-5)));
        self.given.set(due);
    }
}
