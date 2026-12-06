//! The models the script reader can transcribe with, and their files.
//!
//! The reader runs two models, for two different jobs. The *aligner* is always
//! wav2vec2: a character-level CTC model whose per-frame letter probabilities
//! every timing, pin and "is this the written word?" score is computed from.
//! The *transcriber* says which words were heard, and that is the choice here.
//! wav2vec2 can do both, read greedily, and needs nothing more; the larger
//! transducer models (Parakeet and its fine-tunes) hear words far more
//! accurately but give no per-letter probabilities, so they only replace the
//! wav2vec2 reading of *what* was said, never the alignment.
//!
//! Every file is pinned by hash and by the repository revision it was fetched
//! from, as DeepFilterNet3's are, so a file that changes upstream is a
//! refusal rather than a different model.

use std::path::{Path, PathBuf};

use crate::registry::{model_directory, sha256_file};
use crate::wav2vec2::WAV2VEC2;

/// How a transcriber is run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The aligner's own greedy reading.
    Ctc,
    /// A token-and-duration transducer: an encoder graph and a combined
    /// prediction-and-joint graph, with a SentencePiece vocabulary.
    Tdt,
}

/// One file to download.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Download {
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TranscriberSpec {
    /// Stable: saved in the settings file.
    pub id: &'static str,
    pub name: &'static str,
    pub maker: &'static str,
    pub kind: Kind,
    pub directory: &'static str,
    pub files: &'static [Download],
    pub source: &'static str,
    pub licence: &'static str,
    /// One line on what it is good at, for the preferences window.
    pub summary: &'static str,
}

impl TranscriberSpec {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes).sum()
    }

    pub fn directory(&self) -> PathBuf {
        model_directory().join(self.directory)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.directory().join(name)
    }
}

const WAV2VEC2_FILES: [Download; 1] = [Download {
    name: WAV2VEC2.file.name,
    url: WAV2VEC2.url,
    sha256: WAV2VEC2.file.sha256,
    bytes: 377_911_891,
}];

/// The int8 encoder: a quarter of the fp32 one's 2.5 GB. Unlike Fluid Speech
/// Pro's int8 export, which leans on ONNX Runtime's `MatMulNBits`, this one
/// quantises with the standard operators, and tract runs it. The decoder is
/// the fp32 one: its int8 version needs `DynamicQuantizeLSTM`, which tract does
/// not have, and it is small either way.
const PARAKEET_FILES: [Download; 3] = [
    Download {
        name: "encoder-model.int8.onnx",
        url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce/encoder-model.int8.onnx",
        sha256: "6139d2fa7e1b086097b277c7149725edbab89cc7c7ae64b23c741be4055aff09",
        bytes: 652_183_999,
    },
    Download {
        name: "decoder_joint-model.onnx",
        url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce/decoder_joint-model.onnx",
        sha256: "e978ddf6688527182c10fde2eb4b83068421648985ef23f7a86be732be8706c1",
        bytes: 72_520_893,
    },
    Download {
        name: "vocab.txt",
        url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce/vocab.txt",
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
        bytes: 93_939,
    },
];

/// fp32, because its int8 export needs an ONNX Runtime contrib operator that
/// tract does not have. The graph files name their weights' files, so those
/// must keep these names.
const FLUID_PRO_FILES: [Download; 5] = [
    Download {
        name: "encoder-model.onnx",
        url: "https://huggingface.co/FluidVoice-Labs/fluid-speech-pro-onnx/resolve/fa588e9f87f1b9ad0ca2e2d8f7eaf84dc3803581/encoder-model.onnx",
        sha256: "60631ef8cb1df07efe6e1998b56ac0fb2fda870585fefcf4948ace6bbf361b89",
        bytes: 895_723,
    },
    Download {
        name: "encoder-model.onnx.data",
        url: "https://huggingface.co/FluidVoice-Labs/fluid-speech-pro-onnx/resolve/fa588e9f87f1b9ad0ca2e2d8f7eaf84dc3803581/encoder-model.onnx.data",
        sha256: "c350bf36065c3b076429d1dd458c86952d5aed49d8cfba6da803944bc60cf58e",
        bytes: 2_594_971_648,
    },
    Download {
        name: "decoder_joint-model.onnx",
        url: "https://huggingface.co/FluidVoice-Labs/fluid-speech-pro-onnx/resolve/fa588e9f87f1b9ad0ca2e2d8f7eaf84dc3803581/decoder_joint-model.onnx",
        sha256: "8ff04dafa841e65a1ba96fc8e34e782afb5ee317ac5152c9ea4105abae2c0061",
        bytes: 7_806,
    },
    Download {
        name: "decoder_joint-model.onnx.data",
        url: "https://huggingface.co/FluidVoice-Labs/fluid-speech-pro-onnx/resolve/fa588e9f87f1b9ad0ca2e2d8f7eaf84dc3803581/decoder_joint-model.onnx.data",
        sha256: "2e264a39591e1e60ac493bc060659567ebe487f9f24b5fa1955edf86836f41fd",
        bytes: 72_548_352,
    },
    Download {
        name: "vocab.txt",
        url: "https://huggingface.co/FluidVoice-Labs/fluid-speech-pro-onnx/resolve/fa588e9f87f1b9ad0ca2e2d8f7eaf84dc3803581/vocab.txt",
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
        bytes: 93_939,
    },
];

pub const WAV2VEC2_READING: TranscriberSpec = TranscriberSpec {
    id: "wav2vec2-base-960h",
    name: "wav2vec2 Base",
    maker: "Meta",
    kind: Kind::Ctc,
    directory: WAV2VEC2.directory,
    files: &WAV2VEC2_FILES,
    source: WAV2VEC2.source,
    licence: WAV2VEC2.licence,
    summary: "The aligner's own reading. Hears ums and false starts; spells unfamiliar words the English way.",
};

pub const PARAKEET_V3: TranscriberSpec = TranscriberSpec {
    id: "parakeet-tdt-0.6b-v3",
    name: "Parakeet TDT 0.6B v3",
    maker: "NVIDIA",
    kind: Kind::Tdt,
    directory: "parakeet-tdt-0.6b-v3-int8",
    files: &PARAKEET_FILES,
    source: "https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3",
    licence: "CC-BY-4.0",
    summary: "Far fewer wrong words, 25 European languages. Tends to leave out ums.",
};

pub const FLUID_SPEECH_PRO: TranscriberSpec = TranscriberSpec {
    id: "fluid-speech-pro",
    name: "Fluid Speech Pro",
    maker: "FluidVoice",
    kind: Kind::Tdt,
    directory: "fluid-speech-pro",
    files: &FLUID_PRO_FILES,
    source: "https://huggingface.co/FluidVoice-Labs/fluid-speech-pro",
    licence: "CC-BY-4.0",
    summary: "Parakeet v3 fine-tuned by FluidVoice: the most accurate open model under 1B.",
};

pub const TRANSCRIBERS: [TranscriberSpec; 3] = [WAV2VEC2_READING, PARAKEET_V3, FLUID_SPEECH_PRO];

pub fn transcriber(id: &str) -> Option<&'static TranscriberSpec> {
    TRANSCRIBERS.iter().find(|t| t.id == id)
}

/// Every file present at its pinned size. Hashing gigabytes takes longer than
/// a window can wait to draw a list, so the hash is checked once, by
/// [`verify_file`] when the download finishes, and the size stands in for it
/// after that.
pub fn installed(spec: &TranscriberSpec) -> bool {
    spec.files
        .iter()
        .all(|f| std::fs::metadata(spec.path(f.name)).is_ok_and(|m| m.len() == f.bytes))
}

/// Whether a downloaded file is the one pinned.
pub fn verify_file(file: &Download, path: &Path) -> Result<(), String> {
    let digest = sha256_file(path).map_err(|e| format!("{}: {e}", file.name))?;
    if digest != file.sha256 {
        return Err(format!("{} is not the file expected (checksum {}…)", file.name, &digest[..16]));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_is_pinned_and_ids_are_unique() {
        for t in &TRANSCRIBERS {
            assert!(!t.files.is_empty());
            for f in t.files {
                assert_eq!(f.sha256.len(), 64, "{}", f.name);
                assert!(f.bytes > 0);
                assert!(f.url.starts_with("https://"));
            }
            assert_eq!(TRANSCRIBERS.iter().filter(|u| u.id == t.id).count(), 1);
            assert_eq!(transcriber(t.id).map(|u| u.id), Some(t.id));
        }
    }

    #[test]
    fn the_aligner_is_also_a_transcriber() {
        assert_eq!(WAV2VEC2_READING.files[0].sha256, WAV2VEC2.file.sha256);
        assert_eq!(WAV2VEC2_READING.kind, Kind::Ctc);
    }
}
