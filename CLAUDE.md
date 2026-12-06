# Audio Leveller

A local, Auphonic-style processing chain for spoken-word recordings: drop a
`.wav` on the window and it writes `<name>_processed.wav` and
`<name>_roomtone.wav` next to it. Nothing is uploaded. The README is the long
explanation of every stage; `docs/rust/architecture.md` maps the Rust crates
and the decisions behind them.

## Who decides what

This codebase is built and maintained by Claude. Claude owns the code and the
architecture: how things are structured, named, tested and split up. Within
the part of the tree a task is about, refactor, reorganise, rename and delete
freely when it makes the code better, without asking first. Nino makes the
product decisions: what the app does, how it sounds, what it looks like to a
user, and what ships. When a change would alter any of those, ask Nino; when it
only changes how the code gets there, decide.

Some things look like code but are product, so they stay with Nino:

- **Names people depend on**: the `audio-leveller` and `leveller-eval`
  binaries and their flags, the `_processed.wav` and `_roomtone.wav` output
  names, preset names, parameter keys, and the app bundle and DMG names.
  Renaming internals is yours.
- **Anything that moves the output audio** (`_processed.wav` or
  `_roomtone.wav`), refactors included. It needs Nino's sign-off as well as
  the eval report, and only Nino decides that a movement is intended, which is
  what allows a baseline update.
- **Retiring an app**: when the Tauri apps have reached parity, and so when the
  AppKit apps can be deleted. Until then the AppKit and TypeScript trees keep
  their own rules under "Where the project is".

Owning the code doesn't loosen the rest of this file either: the eval bounds,
bit-identity, the commit style and the pre-PR review all still apply.

## Where the project is

The tree holds several generations of the app. Know which one you are changing.

- **Rust (`crates/`, `apps/`, `xtask/`)** is the current implementation and
  what ships. New DSP and pipeline work goes here.
- **Tauri (`apps/leveller-tauri` + `ui/`)** is replacing the AppKit interface.
  New UI work goes here, not into AppKit. The frontend is React + TypeScript
  built with **Bun** (not Vite, not pnpm). App state stays in Rust:
  `leveller-ui`'s `Model` decides what each input means, and the webview draws
  the `View` it serialises (`crates/leveller-ui/src/view.rs`).
- **AppKit (`apps/audio-leveller`, `apps/listen`, `crates/aqua`)** still builds
  and ships until the Tauri apps reach parity, then gets deleted. Fix bugs
  there only when asked.
- **TypeScript/Electron (`src/`, `test/`, `listen/`, the root `package.json`)**
  is the original implementation. It is no longer released but CI still runs
  its tests and eval. Leave it alone unless the task is about it.
- **`reaper/`** is a standalone Lua ReaScript with its own test.

## Rust layout

Dependencies point strictly downward: `leveller-dsp` depends on nothing in the
workspace, `leveller-ui` has no dependency on AppKit or Tauri, and `aqua` has
none on the pipeline or the stages.

| crate | what it holds |
| ----- | ------------- |
| `leveller-dsp` | the maths: no IO, no platform |
| `leveller-wav` | RIFF/WAVE read and write, byte-exact on a round trip |
| `leveller-pipeline` | `Signal`, the `Stage` trait, the runner, the memoised `Analyzer` |
| `leveller-stages` | the eight stages, `DEFAULT_CHAIN`, the parameter schema, presets |
| `leveller-io` | read a file, run the chain, write the outputs |
| `leveller-model` | DeepFilterNet3 and the Script Reader's speech models (wav2vec2, Parakeet-style transducers) on `tract` (pure Rust, no ONNX Runtime) |
| `leveller-corpus` / `leveller-eval` | synthetic test material, and the evaluation harness |
| `leveller-listen` / `leveller-audio` | listening-test data model, and the gapless player |
| `leveller-ui` | each app as state and messages, with no window |
| `leveller-reader` | the Script Reader's maths: script parsing, forced alignment, retakes, the edit |
| `leveller-reader-ui` | the Script Reader as state and messages, with no window |
| `aqua` | the Aqua look drawn with Core Graphics (macOS only, to be deleted) |

Apps, with their package names (which differ from the directory names):

| directory | package | what it is |
| --------- | ------- | ---------- |
| `apps/leveller-cli` | `leveller-cli` | two binaries: `audio-leveller` (the CLI) and `leveller-eval` |
| `apps/leveller-tauri` | `audio-leveller-tauri` | the Tauri leveller window |
| `apps/reader-tauri` | `script-reader-tauri` | the Tauri Script Reader window (`ui/script-reader`) |
| `apps/audio-leveller` | `audio-leveller-app` | the AppKit leveller window |
| `apps/listen` | `listen-app` | the AppKit listening-test app |
| `xtask` | `xtask` | bundling, signing, the DMG, fetching weights and fixtures |

The chain order in `DEFAULT_CHAIN` is deliberate (declick → denoise → dereverb
→ eq → dyneq → expand → compress → level); the module docs in
`crates/leveller-stages/src/lib.rs` give the reasons. Don't reorder it without
a reason that beats those.

## Commands

| area | checks |
| ---- | ------ |
| Rust | `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` |
| Tauri frontend | `bun install`, `bun run typecheck`, `bun test`, all from `ui/` |
| Node pipeline | `pnpm install`, `pnpm typecheck`, `pnpm test` |
| REAPER | `lua reaper/test_dsp.lua` |

The full Rust workspace only builds on macOS: the AppKit crates need it, and on
Linux the Tauri crate needs GTK and `leveller-audio` needs ALSA. On a Linux
machine (including cloud agent sessions) run the checks on everything else:

```bash
cargo clippy --workspace --all-targets \
  --exclude audio-leveller-app --exclude listen-app --exclude aqua \
  --exclude audio-leveller-tauri --exclude script-reader-tauri --exclude leveller-audio -- -D warnings
cargo test --workspace \
  --exclude audio-leveller-app --exclude listen-app --exclude aqua \
  --exclude audio-leveller-tauri --exclude script-reader-tauri --exclude leveller-audio
```

CI runs the whole workspace on macOS, so it still catches what that skips.
`audio-leveller-tauri` embeds `ui/dist` at compile time, so on macOS run
`bun install && bun run build` in `ui/` before any workspace-wide Rust check.

Other commands:

```bash
cargo run --release --bin audio-leveller -- <file.wav>        # process a file and print what each stage decided
cargo run --release --bin leveller-eval -- --baseline eval/baseline.json   # the evaluation corpus
cargo xtask fetch-model       # DeepFilterNet3 weights into ~/.audio-leveller/models
cargo xtask fetch-fixtures    # pinned real recordings into eval/fixtures
cd ui && bun run tauri dev    # the Tauri window with hot reload
```

Dev builds compile dependencies at `opt-level = 2` because the DSP is unusably
slow otherwise; run the eval in `--release`.

## The evaluation harness

`leveller-eval` runs a seeded synthetic corpus and fails when a bound breaks.
Each case states bounds *with reasons*, not snapshots of current output. When a
change moves the audio:

- Run the eval against `eval/baseline.json` and report what moved in the PR.
- Only update the baseline (`--save-baseline eval/baseline.json`) when Nino
  has agreed the movement is intended, and say so in the PR.
- Never loosen a bound to make a run pass. If a bound is wrong, change it and
  its stated reason together.
- Cases that need model weights or fixtures report as **skipped**, not passed.
  Don't treat a skip as a pass.

`eval/fixtures/` and `eval/references/` are git-ignored apart from their
READMEs and the manifest; never commit recordings.

## Conventions

- **Commit messages** are one plain sentence in the imperative, sentence case,
  no prefix, no trailing full stop: "Port the dynamic EQ", "Ask the model
  backend about the fixture's rate, not a hard-coded one".
- **Comments and docs explain why**, in full sentences: the decision, the
  alternative that was rejected, and what would break. Match the existing tone
  of module docs. Don't add comments that restate the code.
- **Stages decline when they have nothing to do** and say so in their report.
  A new stage needs that decision, a report, and eval cases with bounds.
- **DSP stays testable without a disk or a device.** Keep IO in `leveller-io`
  and platform code in the apps.
- **Bit-identity**: a fully bypassed chain must return the input
  byte-for-byte. Don't resample or re-encode on a path that doesn't need it.

## Pull requests

Before creating any pull request, or marking a draft ready for review, follow
the `pre-pr` skill (`.claude/skills/pre-pr/SKILL.md`): run the checks for the
code you touched, run `/code-review` on the branch diff, and fix what it finds.
