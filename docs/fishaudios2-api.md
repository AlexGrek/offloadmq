# Fish Audio S2 Pro on Windows

`tts.fishaudios2` runs the native s2.cpp engine on the Windows x64 agent.
It produces a mono 44.1 kHz WAV and returns it through the existing OffloadMQ
TTS result contract. OAI can pick it from its existing TTS model list.

## Install on Windows

1. Install Git for Windows, CMake 3.31 or newer, and Visual Studio 2022 Build
   Tools with **Desktop development with C++** and a Windows SDK.
2. For **CUDA**, install the NVIDIA driver and CUDA Toolkit with Visual Studio
   integration. Use CUDA 12.8 or newer for RTX 50-series. For **Vulkan**, install
   the GPU's Vulkan-capable driver and LunarG's Vulkan SDK with `glslc`. **CPU**
   uses the C++ toolchain alone. Restart the agent after installing system tools
   so it sees the updated environment.
3. Open **Fish Audio S2** in the agent UI. Choose the backend and quantization,
   review the [Fish Audio Research License](https://huggingface.co/fishaudio/s2-pro/blob/main/LICENSE.md),
   accept it, and save the settings. Click **Install** and watch the log.
4. The installer fetches a pinned s2.cpp revision and its GGML submodule,
   builds the Windows executable, downloads and verifies the model and tokenizer,
   then synthesizes a test line. The agent advertises the capability after a
   successful check and rescan. Commercial use requires a separate Fish Audio
   license.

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
UI requests a capability refresh automatically. Uninstall removes binaries and
model downloads and preserves user-created voice profiles.

## Task contract

Submit a regular OffloadMQ task with capability `tts.fishaudios2`.

```json
{
  "capability": "tts.fishaudios2",
  "payload": {
    "model": "fishaudios2",
    "voice": "default",
    "input": "[whisper] Can you hear me? [nervous laughter] This wasn't supposed to happen. [angry] Turn it off. NOW!"
  }
}
```

`input` accepts Unicode text and passes bracketed delivery cues directly to the
model. A string payload is also accepted. `model` is the client-facing ID.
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
reference file size is 16 MiB. OAI's existing TTS form can send saved voice IDs.
Submit per-task references through the OffloadMQ task API.

An optional `max_tokens` (1–1024, default 1024) caps the number of generated
audio tokens. Split long scripts into short sections for complete delivery.
A successful result has `content_type: "audio/wav"` and
`audio_data_base64` containing the finalized PCM16 WAV. The agent terminates
the native process when the job is cancelled or its `runtimeSecs` expires.

Agent management endpoints are under `/api/fishaudios2`. Use `GET /status`
for capability readiness, settings and job logs. `POST /settings` updates
settings. `POST /install`, `/repair`, and `/uninstall` start background jobs.
`POST /cancel` cancels a running job and `POST /doctor` returns a checklist.
