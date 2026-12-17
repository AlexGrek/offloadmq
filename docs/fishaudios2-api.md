# Fish Audio S2 Pro on Windows

`tts.fishaudios2` runs the native s2.cpp engine on the Windows x64 agent.
It produces a mono 44.1 kHz WAV and returns it through the existing OffloadMQ
TTS result contract. Select it in OAI Text-to-Speech to use its generation
controls and clone from a reference clip.

## Install on Windows

1. For **CUDA** or **Vulkan**, install the GPU vendor's current Windows
   driver. **CPU** works without a GPU driver.
2. Open **Fish Audio S2** in the agent UI. Choose the backend and quantization,
   review the [Fish Audio Research License](https://huggingface.co/fishaudio/s2-pro/blob/main/LICENSE.md),
   accept it, and save the settings. Click **Install** and watch the log.
3. The agent sets up its build tools and selected backend SDK as needed. If
   the machine lacks Visual Studio 2022 C++ tools, Windows may ask for
   administrator approval to install them. The agent then builds a pinned
   s2.cpp revision, verifies its model downloads and synthesizes a test line.
   A successful check and rescan makes the capability available. Commercial
   use requires a separate Fish Audio license.

The runtime and model files are under `%LOCALAPPDATA%\OffloadMQ\fishaudios2`.
The installation is per Windows user. It uses the existing Windows agent
installer and installs Fish Audio on demand.

| Quantization | Model download | Upstream VRAM guidance |
| --- | ---: | --- |
| `q8_0` | 5.24 GiB | At least 10 GB available for full offload |
| `q6_k` | 4.21 GiB | 8–9 GB available |
| `q4_k_m` | 3.32 GiB | About 7.2 GB full offload. Fewer GPU layers or a CPU codec reduce VRAM use. |

VRAM guidance is approximate and comes from the
[s2.cpp README](https://github.com/rodrigomatta/s2.cpp#choosing-a-model).
Q8 and CUDA are the defaults. When sharing a GPU with another model runner,
select a smaller quantization or use partial offload if free VRAM is tight.
**GPU layers** is `0` for automatic full offload and `1`–`36` for
an explicit layer count. **GPU index** is zero-based for the chosen backend.
The agent runs one Fish Audio synthesis at a time and releases the model when
the process exits. Doctor checks the model checksums and tries a short synthesis.

The same operations are available in PowerShell.

```powershell
omq fishaudios2 config --backend cuda --quantization q8_0
omq fishaudios2 install --accept-license
omq fishaudios2 status
omq fishaudios2 doctor
omq fishaudios2 doctor --fix
omq fishaudios2 uninstall --yes
```

Refresh capabilities or restart the running agent after CLI changes. The agent
UI requests a capability refresh automatically. Uninstall removes agent-managed build tools, binaries and
model downloads and preserves user-created voice profiles.

## Task contract

Submit a regular OffloadMQ task with capability `tts.fishaudios2`.

```json
{
  "capability": "tts.fishaudios2",
  "payload": {
    "model": "fishaudios2",
    "voice": "default",
    "input": "[whisper] Can you hear me? [nervous laughter] This wasn't supposed to happen. [angry] Turn it off. NOW!",
    "temperature": 0.65,
    "top_p": 0.85,
    "max_tokens": 512,
    "trim_silence": true
  }
}
```

`input` accepts up to 6,000 Unicode characters and passes bracketed delivery cues
directly to the model. A string payload is also accepted. `model` is the client-facing ID.
The agent settings choose the local GGUF. `voice` defaults to `default`, which
lets the model choose its own timbre. For a reusable voice, place a compatible
`.s2voice` profile in the runtime's `voices` directory. Use a lowercase ID made
of letters, digits, underscores or hyphens. The capability advertises those IDs
as voice choices. Provision the same profile IDs on every agent advertising
the capability when clients need a named voice, since MQ routes by base capability.

For per-task voice cloning, upload a WAV or MP3 file to an input bucket, attach
that bucket as `file_bucket` using the standard task API, and pass the staged
relative filename as `payload.reference_audio` and its transcript as
`payload.reference_text`. Keep `voice` omitted or set to `default`. Use a clean,
short recording from a speaker you have permission to clone. The maximum
reference file size is 16 MiB. The transcript can contain up to 2,000 Unicode
characters. OAI stages the clip in an input bucket when you use **Clone from a
reference clip**. See the [OAI TTS API](../oai/docs/tts.md#fish-audio-s2-pro).

### Generation options

These optional fields go directly inside the OffloadMQ `payload`. Omitted or
null fields use the runtime defaults.

| Field | Range or type | Default | Effect |
| --- | --- | --- | --- |
| `max_tokens` | Integer 1–1024 | 1024 | Cap on generated audio tokens |
| `min_tokens_before_end` | Integer 0–`max_tokens` | 0 | Suppress the stop token until this many audio tokens |
| `temperature` | Number 0–10 | 0.8 | Sampling temperature. Zero uses greedy sampling |
| `top_p` | Number 0–1 | 0.8 | Nucleus sampling threshold |
| `top_k` | Integer 0–2147483647 | 30 | Limit sampling candidates. Zero disables the top-k limit |
| `threads` | Integer 0–256 | 0 | CPU threads. Zero selects automatically |
| `codec_context_frames` | Integer 0–1024 | Auto | History included in each codec decode. Lower values can reduce memory use |
| `stream_decode_stride` | Integer 0–1024 | 0 | Codec decode cadence in frames. Zero selects 16 for file synthesis |
| `stream_file` | Boolean | false | Decode incrementally into the WAV. The task returns the finalized file |
| `trim_silence` | Boolean | false | Trim trailing silence |
| `normalize` | Boolean | false | Peak-normalize the WAV |
| `dynamic_normalize` | Boolean | false | Apply dynamic loudness normalization |

`stream_file` requires all three post-processing switches to be off. Split long
scripts into shorter sections for complete delivery. The Windows agent's
installed backend, codec placement, GGUF, GPU index and layer count apply to
all tasks on that agent. The flags come from the
[pinned native synthesis CLI](https://github.com/rodrigomatta/s2.cpp/blob/2c33261938da1a41d713768b1b391b4d368d7d2c/README.md#all-options).

A successful result has `content_type: "audio/wav"` and
`audio_data_base64` containing the finalized PCM16 WAV. The agent terminates
the native process when the job is cancelled or its `runtimeSecs` expires.

Agent management endpoints are under `/api/fishaudios2`. Use `GET /status`
for capability readiness, settings and job logs. `POST /settings` updates
settings. `POST /install`, `/repair`, and `/uninstall` start background jobs.
`POST /cancel` cancels a running job and `POST /doctor` returns a checklist.
