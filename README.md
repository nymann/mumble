# mumble

A press-to-talk speech-to-text harness for macOS. Replacement for
[`handy`](https://github.com/nymann/handy) — same core (Parakeet V3
via `transcribe-rs`, mic via `cpal`, synthetic typing without
clipboard) but built as a thin ports-and-adapters core so future
versions can layer:

- project-aware vocabulary and context (per active app / project)
- "scratch that" / self-correction cleanup
- speech-quality metrics (pauses, fillers, retries) for self-training
- prompt-rewrite mode

V1 ships only the no-op post-processor. Everything else is a real
adapter.

## Architecture

Ports (`src/ports.rs`):

| Port | V1 adapter |
|---|---|
| `HotkeySource` | `GlobalHotkey` (Carbon `RegisterEventHotKey`; `FifoHotkey` in debug mode) |
| `AudioSource` | `CpalDefaultMic` |
| `Transcriber` | `ParakeetTranscriber` (transcribe-rs, ONNX Int8) |
| `PostProcessor` | `NoOpPostProcessor` |
| `ActiveContextProvider` | `ProjectAwareContext` (wraps `NsWorkspaceContext`) |
| `TextInserter` | `EnigoTyper` |
| `RecordingIndicator` | `CompositeIndicator` of `AudioCueIndicator` + `MenuBarIndicator` |

Wiring lives in `src/main.rs`. The orchestrator
(`src/orchestrator.rs`) is a single press-to-talk loop.

## Running

1. **Parakeet V3 model** on disk. Defaults to the copy `handy`
   downloads at
   `~/Library/Application Support/com.pais.handy/models/parakeet-tdt-0.6b-v3-int8`.
   Override with `MUMBLE_MODEL_DIR`.
2. **macOS permissions.** mumble itself needs TCC grants on the
   built binary (`target/release/mumble`):
   - **Accessibility** — for enigo synthetic typing.
   - **Microphone** — prompted on first run.

   Add the binary explicitly under System Settings → Privacy &
   Security → Accessibility. Grants on the parent terminal alone
   are not enough for `mumble`. (Input Monitoring is no longer
   needed: the hotkey now uses Carbon `RegisterEventHotKey`, not
   a CGEventTap.)
3. **Codesigning.** macOS pins TCC grants to a binary's *designated
   requirement*. The default ad-hoc signature uses the cdhash, which
   changes every build — so every `cargo build` would invalidate the
   grant. To avoid this, every `cargo run` re-signs the binary with
   a stable self-signed cert (`mumble-dev`) via the cargo runner
   wired up in `.cargo/config.toml`. Create the cert once:

   ```sh
   ./scripts/setup-codesign.sh
   ```

   This generates a self-signed `mumble-dev` code-signing identity
   and adds user-domain code-signing trust for it. Once that's done,
   add the binary to Accessibility and the grant sticks across
   rebuilds.

```sh
cargo run --release
```

The default trigger is **Hyper + J** — hold Caps Lock (remapped to
emit ⌃⌥⇧⌘ by a Hyperkey-style tool like [caps](https://github.com/nymann/caps))
then press J. Release J to transcribe and type into the focused
field. The hotkey is registered via Carbon's `RegisterEventHotKey`.

(Q was the original choice, but macOS dispatches its `⌃⌘Q` "Lock
Screen" Symbolic Hotkey before any Carbon hotkey, so any chord
containing `⌃⌘Q` — including Hyper+Q — locks the screen.)

To change the hotkey, edit `TRIGGER_KEY` and the modifier set in
`build_hotkey` in `src/main.rs`.

### Rewrite mode

mumble has two post-processing modes:

- **Direct** (default) — runs the heuristic self-correction cleanup
  ("scratch that", "I meant", etc.) and inserts the transcript as-is.
- **Rewrite** — sends the transcript to Anthropic's Messages API
  (`claude-sonnet-4-6`) to turn rambling dictation into a polished
  prompt before insertion. Useful when dictating prompts to Claude
  Code, ChatGPT, etc.

Toggle at runtime via the **Rewrite mode** item in the menu-bar menu
(checked when active). Set the default at startup with
`MUMBLE_MODE=rewrite|direct` (default `direct`).

Rewrite mode requires `ANTHROPIC_API_KEY` to be set. If the key is
missing or the API call fails, mumble logs a warning and inserts the
original transcript — you're never blocked.

### Project context

mumble looks for a `.mumble.toml` in the frontmost app's working
directory (and walks upward to find one), and attaches the parsed
profile to the `ActiveContext` handed to the post-processor.

Working-dir resolution is best-effort, tried in this order:

1. The focused app's AX `kAXDocumentAttribute` — works for editors
   like Xcode and TextEdit that expose a `file://` URL for the
   current document.
2. `libproc` `PROC_PIDVNODEPATHINFO` on the frontmost app's PID —
   gives the process's cwd. Works for terminals (Ghostty, Terminal,
   iTerm) and most CLI-launched apps.
3. Otherwise: no project, `ctx.project = None`.

Schema:

```toml
name = "mumble"
# Words/phrases to bias the transcript toward (post-processor may use later).
vocabulary = ["rdev", "objc2", "Parakeet", "Carbon"]
# Per-project system-prompt addendum for the Anthropic rewrite adapter.
rewrite_hint = "Code for a Rust + macOS press-to-talk tool."
```

All fields are optional; an empty `.mumble.toml` is valid. For now the
profile is only parsed and carried — the rewrite adapter and a future
vocab-biasing post-processor will start consuming it.

### Debug / headless trigger

When you don't want to go through the hotkey path (e.g. testing the
audio→transcribe→insert pipeline in isolation), set `MUMBLE_FIFO` to
a path and write `press` / `release` lines to it:

```sh
MUMBLE_FIFO=/tmp/mumble.fifo cargo run --release
# in another shell:
echo press   > /tmp/mumble.fifo   # speak now
echo release > /tmp/mumble.fifo   # transcribe + insert
```

## Not yet built (each is one new adapter)

- **Self-correction cleanup** — replace `NoOpPostProcessor` with
  an adapter that detects "scratch that", "I didn't mean that",
  "no wait", etc. and rewrites the transcript.
- **Speech-quality metrics** — add a `MetricsSink` port; surface
  per-segment timestamps from Parakeet to compute pause ratio,
  filler density, restart count over time.
- **Prompt-rewrite mode** — add a mode selector on the
  orchestrator (e.g., a second hotkey). In rewrite mode, the
  `PostProcessor` calls an LLM with the project context to turn
  spoken input into a polished prompt before insertion.

## Why Rust and not Swift / Python

`transcribe-rs` already exposes Parakeet V3 with a clean Rust
API. cpal handles the mic, rdev handles the global hotkey, enigo
wraps `CGEventKeyboardSetUnicodeString` for clipboard-free
typing, and `objc2-app-kit` reaches NSWorkspace for the
frontmost app. Nothing about V1 needs a UI framework.
