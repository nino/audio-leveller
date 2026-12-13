//! The script reader: aligning a narrated recording to the text it was read
//! from, and everything that falls out of knowing that text in advance.
//!
//! Transcription becomes forced alignment, "find the retakes" becomes "find
//! the backward jumps in the alignment path", and "which take is best" becomes
//! a scoring problem with real features. `docs/script-reader-editor/PLAN.md`
//! is the long version.
//!
//! The pipeline, by module:
//!
//! - [`script`]: the pasted text, cut into words, with how each should sound.
//! - [`ctc`]: what the acoustic model heard, read greedily or forced onto a
//!   known text.
//! - [`readings`]: other ways of saying the script (numbers, abbreviations,
//!   contractions), found in what was heard.
//! - [`route`]: which part of the script each heard word was an attempt at,
//!   allowing backward jumps.
//! - [`transcript`]: words from a transcriber other than the aligner, as
//!   heard words.
//! - [`vocabulary`]: the script's rare words, heard as written where the
//!   audio allows.
//! - [`analysis`]: passes, divergences, retake groups and the suggested comp.
//! - [`edit`]: the decisions a person makes, and the edit they describe.
//! - [`render`]: cutting the recording to that edit.
//!
//! No IO and no platform: the model run, the files and the window live
//! elsewhere, so all of this is tested with hand-built inputs.

pub mod analysis;
pub mod ctc;
pub mod edit;
pub mod readings;
pub mod render;
pub mod route;
pub mod script;
#[doc(hidden)]
pub mod synthetic;
pub mod transcript;
pub mod vocabulary;
