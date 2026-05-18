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
- **Rewrite** — sends the transcript to an LLM to turn rambling
  dictation into a polished prompt before insertion. Useful when
  dictating prompts to Claude Code, ChatGPT, etc.

Toggle at runtime via the **Rewrite mode** item in the menu-bar menu
(checked when active). Set the default at startup with
`MUMBLE_MODE=rewrite|direct` (default `direct`).

The rewrite backend is chosen with `MUMBLE_REWRITE_BACKEND`:

| Value | Backend |
|---|---|
| `local` (default) | `mlx_lm.server` running on `127.0.0.1:8080` |
| `anthropic` | Anthropic Messages API (`claude-sonnet-4-6`) |

Unknown values warn and fall back to `local`.

#### Local rewrite (default)

The local backend talks to a local `mlx_lm.server` instance over its
OpenAI-compatible chat-completions endpoint. Default model is
[`mlx-community/Qwen3.5-4B-MLX-4bit`](https://huggingface.co/mlx-community/Qwen3.5-4B-MLX-4bit),
running in non-thinking mode (mumble passes
`chat_template_kwargs.enable_thinking = false` on every request).

Start the server (e.g. in launchd):

```sh
mlx_lm.server --model mlx-community/Qwen3.5-4B-MLX-4bit --host 127.0.0.1 --port 8080
```

Env vars:

| Var | Default |
|---|---|
| `MUMBLE_LOCAL_URL` | `http://127.0.0.1:8080/v1/chat/completions` |
| `MUMBLE_LOCAL_MODEL` | `mlx-community/Qwen3.5-4B-MLX-4bit` |

The local backend requires `mlx_lm.server` to be running. If the
server is down (or the request fails for any other reason), mumble
logs a warning and inserts the original transcript — you're never
blocked, so it's safe to leave rewrite mode toggled on.

#### Cloud rewrite (opt-in)

Set `MUMBLE_REWRITE_BACKEND=anthropic` to send transcripts to
Anthropic's Messages API (`claude-sonnet-4-6`) instead of the local
server. This backend requires `ANTHROPIC_API_KEY` to be set. If the
key is missing or the API call fails, mumble logs a warning and
inserts the original transcript — same fail-soft behavior as the
local backend.

### Assistant mode

A second hotkey, **Hyper + K**, treats the dictation as a request to
fulfill instead of text to polish. Hold Hyper + K, speak your request,
release, and mumble inserts the LLM's response at the cursor.

Example: dictating "write a quick out of office message I'm gone next
week" inserts something like "I'm out of office next week and will
respond to your message when I return."

Internally this hits the same local `mlx_lm.server` backend as Rewrite
mode (same `MUMBLE_LOCAL_URL` / `MUMBLE_LOCAL_MODEL` env vars), but with
a different system prompt and few-shot anchors. mumble also injects a
short context line on every request — today's UTC date, the active app's
bundle id, and the active project's name (if any) — so the model can
ground time-sensitive or context-sensitive requests.

#### Tool use

Assistant mode is a **tool-using loop**: the model can request that
mumble run one of the registered tools, mumble executes it in Rust and
feeds the result back, and the loop continues until the model returns
a final answer with no tool calls (or hits the 5-iteration cap, at
which point assist fails like any other error).

| Tool | What it does |
|---|---|
| `get_weather(location)` | Current weather for a city via wttr.in. |
| `current_time(timezone)` | Current local time in an IANA timezone (`Europe/Copenhagen`, `UTC`, …). |
| `web_fetch(url)` | Fetch an http/https URL; bodies > 64 KB are rejected, output is HTML-stripped and truncated to 4 KB. |
| `read_file(path)` | Read a UTF-8 file, up to 256 KB. Sandboxed to `$HOME`, `$TMPDIR`, and the focused project root — paths outside those roots are rejected. |
| `get_clipboard()` | Read the system clipboard (macOS only, via `pbpaste`). |
| `open_url(url)` | Open an http/https URL in the default browser (macOS only, via `/usr/bin/open`). Other schemes (`file://`, custom handlers) are rejected. |
| `mdfind(query, limit?)` | Spotlight search; returns up to `limit` (default 20, max 100) paths under `$HOME` (macOS only). |
| `calendar_today()` | List today's Calendar.app events via AppleScript (macOS only). First invocation prompts for Calendar access (TCC) on the `mumble` binary — accept it and subsequent calls are silent. |

Adding a new tool: implement the `Tool` trait in
`src/tools/<name>.rs` and register it in `build_tool_registry` in
`src/main.rs`. The trait is three methods (`name`, `definition`,
`execute(args, ctx)`); the registry takes care of dispatch and the
adapter takes care of the request/response loop.

Failure semantics differ from Rewrite mode: there's no useful fallback
for assistant output, so any failure (server down, empty response,
network error, tool loop didn't converge) inserts **nothing** and
plays the macOS "Basso" sound after the normal stop cue, so you know
the press wasn't silent.

The existing Hyper + J behavior (polish / rewrite) is unchanged — the
two hotkeys are independent.

#### Clipboard-aware assistant

The assistant can operate on whatever's on your clipboard via the
`get_clipboard` tool, so you can hand it content without dictating
it. Copy the source, then dictate a request that refers to it:

- copy a paragraph, then **Hyper + K** "summarize this"
- copy an email draft, then **Hyper + K** "rewrite this more formally"
- copy a snippet of English, then **Hyper + K** "translate the
  clipboard to French"

The model recognizes phrases like "this", "the clipboard", "the
text", or "the article" as a cue to fetch the clipboard, then runs
the requested operation on the fetched content. The reply is
inserted at the cursor like any other assistant response.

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
# Per-recording overrides applied while inside this project. Each is
# optional — keys the project doesn't set fall through to the menu
# defaults; keys it does set win for that recording only.
mode = "rewrite"        # "direct" | "rewrite"
start_sound = "Glass"   # any name from the menu's Start sound list
stop_sound  = "Bottle"  # any name from the menu's Stop sound list
```

All fields are optional; an empty `.mumble.toml` is valid. Resolution
rule: for each press, the active project's `mode` / `start_sound` /
`stop_sound` take precedence if present and valid (known mode value,
known sound name). Anything missing or unrecognized falls back to the
global menu toggle / `SoundConfig`. Move outside the project and the
global settings apply again — the override is per-recording, never
written to disk.

### Debug / headless trigger

When you don't want to go through the hotkey path (e.g. testing the
audio→transcribe→insert pipeline in isolation), set `MUMBLE_FIFO` to
a path and write `press` / `release` lines to it:

```sh
MUMBLE_FIFO=/tmp/mumble.fifo cargo run --release
# in another shell:
echo press   > /tmp/mumble.fifo   # speak now (polish path, like Hyper+J)
echo release > /tmp/mumble.fifo   # transcribe + insert
```

Bare `press` / `release` default to the polish path (Hyper+J behavior).
To trigger assistant mode (Hyper+K behavior), use the `:assist` suffix.
The `:polish` aliases exist for symmetry.

```sh
echo press:assist  > /tmp/mumble.fifo   # speak now (assist path)
echo release:assist > /tmp/mumble.fifo  # transcribe + ask LLM + insert
```

### Metrics

After each successful transcription, mumble derives a handful of
speech-quality metrics from Parakeet's per-segment timestamps and
appends one JSON line per recording to
`~/Library/Application Support/mumble/metrics/{YYYY-MM-DD}.jsonl`.
Writes are best-effort: any IO failure logs a warning and is dropped,
never blocking the press-to-talk path.

Per-line schema:

| Field | Meaning |
|---|---|
| `timestamp` | ISO-8601 UTC, recording end. |
| `audio_duration_sec` | Captured audio length (`samples / sample_rate`). |
| `speech_duration_sec` | Sum of segment `(end - start)`. |
| `pause_ratio` | `1 - speech_duration_sec / audio_duration_sec`, clamped to `[0, 1]`. |
| `segment_count` | Number of Parakeet segments. |
| `total_words` | `text.split_whitespace().count()`. |
| `wpm` | `total_words / (speech_duration_sec / 60)`; `null` if speech is ~0. |
| `filler_count` | Occurrences (case-insensitive, word-boundary) of `um`, `uh`, `like`, `you know`, `i mean`, `basically`, `actually`, `literally`, `sort of`, `kind of`. |
| `filler_density` | `filler_count / total_words`; `null` if `total_words == 0`. |
| `restart_count` | Consecutive identical-token pairs after lowercasing + stripping punctuation (e.g., "the the cat" → 1). |
| `app_bundle_id`, `app_name` | Active foreground app at recording time. |

### Metrics: Prometheus + Grafana

In parallel with the JSONL sink, mumble exposes the same per-recording
stats as Prometheus counters/histograms over HTTP. Both sinks run on
every recording; either one can fail (port in use, no `$HOME`) without
affecting the other.

- Endpoint: `http://127.0.0.1:9091/metrics`
- Bind override: `MUMBLE_METRICS_ADDR` (default `127.0.0.1:9091`)

A ready-to-run Prometheus + Grafana stack lives under `observability/`:

```sh
cd observability
podman compose up -d            # or: docker compose up -d
# Grafana:    http://127.0.0.1:3000   (anonymous admin, dashboard pre-loaded)
# Prometheus: http://127.0.0.1:9090
```

See `observability/README.md` for the full walkthrough (volumes,
`host.containers.internal` quirks on older Podman, etc.). The provisioned
Grafana dashboard ("mumble") covers recordings/day, WPM p50/p95, pause
ratio, filler density, and recordings broken out by app.

### Stats dashboard

A second binary, `mumble-stats`, renders the JSONL metrics file
mumble has been writing into an interactive HTML dashboard and opens
it in the default browser.

```sh
cargo run --release --bin mumble-stats        # last 30 days, opens in browser
./target/release/mumble-stats --since 2026-05-01
./target/release/mumble-stats --no-open       # just print the report path
```

Flags (all optional):

| Flag | Default | Meaning |
|---|---|---|
| `--since YYYY-MM-DD` | 30 days before `--until` | First day in the report. |
| `--until YYYY-MM-DD` | Today (UTC) | Last day in the report. |
| `--no-open` | off | Don't spawn `/usr/bin/open`; just print the HTML path on stdout. |

The dashboard shows:

- Summary cards: total recordings, spoken minutes, words, weighted-avg
  WPM, weighted-avg pause ratio, total fillers, total restarts.
- **Daily activity** — recordings per day (bar).
- **Speaking pace** — WPM per day (line).
- **Pause ratio over time** — line; lower is generally better for fluency.
- **Filler density over time** — line; lower is better.
- **Top apps** — recordings grouped by `app_bundle_id`, top 10 (bar).

The HTML is self-contained except for Chart.js, which is loaded from
`cdn.jsdelivr.net`. If you have no metrics yet (no recordings in the
selected range, or the metrics directory hasn't been created), the
dashboard renders a single "no data yet" card instead of empty charts.

## Not yet built (each is one new adapter)

- **Vocab-biasing post-processor** — apply each project's
  `vocabulary` list as token-replacement hints over the raw
  transcript before insertion.

## Why Rust and not Swift / Python

`transcribe-rs` already exposes Parakeet V3 with a clean Rust
API. cpal handles the mic, rdev handles the global hotkey, enigo
wraps `CGEventKeyboardSetUnicodeString` for clipboard-free
typing, and `objc2-app-kit` reaches NSWorkspace for the
frontmost app. Nothing about V1 needs a UI framework.
