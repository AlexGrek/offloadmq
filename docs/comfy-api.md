# ImgGen API Contract

Payload contract between clients and agents for `imggen.*` tasks.
The server is transparent to task payloads — it routes tasks by capability string and passes the payload through unchanged.

> Single-purpose transforms (depth map, face swap) live under the sibling `img-utils.*`
> family — same transport and output shape, no prompt. See [img-utils-api.md](img-utils-api.md).

---

## Capability Naming

```
imggen.<workflow-name>[<task-type>;<task-type>;...]
```

| Part | Example | Meaning |
|------|---------|---------|
| `imggen.` | — | Fixed prefix identifying the capability family |
| `<workflow-name>` | `wan-2.1-outpaint` | Exact name of the ComfyUI workflow loaded on the agent |
| `[<task-type>;...]` | `[txt2img;img2img;upscale]` | Extended attributes listing supported task types |

**Agents register with extended attributes:**
```
imggen.wan-2.1-outpaint[txt2img;img2img;outpaint;upscale]
imggen.flux-dev[txt2img;img2img]
imggen.svd[img2video]
```

**Clients submit with base capability only (no brackets):**
```
imggen.wan-2.1-outpaint
```

---

## Client → Agent Payload

Submitted as the `payload` field of `POST /api/task/submit` or `/api/task/submit_blocking`.

```json
{
  "workflow":           "txt2img",
  "prompt":             "a cat sitting on the moon, cinematic lighting",
  "secondary_prompts":  { "negative": "blurry, deformed, low quality" },
  "input_image":        "source.jpg",
  "face_swap":          "reference_face.jpg",
  "resolution":         { "width": 1024, "height": 1024 },
  "length":             48,
  "upscale":            2.0,
  "seed":               42
}
```

### Fields

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `workflow` | string | **Yes** | Task type to perform. Must be one of the task types declared in the agent's extended capability attributes (e.g. `txt2img`, `img2img`, `upscale`). |
| `prompt` | string | **Yes** | Primary text prompt describing the desired output. |
| `secondary_prompts` | object | No | Additional prompt fields. Keys are workflow-defined. Common key: `"negative"` for negative prompt. Agents silently ignore unrecognised keys. |
| `input_image` | string | No | Filename of an image in the linked file bucket. Required for `img2img`, `inpaint`, `outpaint`, `face_swap` workflows. |
| `input_mask` | string | Workflow-dependent | PNG mask filename in the linked file bucket. Required when the workflow maps `input_mask`. White regenerates, black preserves. |
| `face_swap` | string | No | Filename of a reference face image in the linked file bucket. Applied if the workflow supports face replacement. |
| `resolution` | object | No | `{"width": int, "height": int}`. If omitted, the agent uses the workflow's default resolution. |
| `length` | integer | No | Number of frames for video generation workflows (`txt2video`, `img2video`). |
| `upscale` | float | No | Upscale factor (e.g. `2.0` = 2×). Applied if the workflow supports upscaling. Ignored otherwise. |
| `seed` | integer | No | RNG seed for reproducibility. Omit or pass `-1` for a random seed. |

### File references

`input_image`, `input_mask`, and `face_swap` are **filenames within the file bucket** attached to the task. Upload the files to a storage bucket and attach it via `file_bucket` in the task submission:

```json
{
  "apiKey":       "your-client-api-key",
  "capability":   "imggen.wan-2.1-outpaint",
  "timeoutSecs":  300,
  "payload": {
    "workflow":    "img2img",
    "prompt":      "cinematic portrait, dramatic lighting",
    "input_image": "portrait.jpg"
  },
  "file_bucket": ["bucket-uid-containing-portrait-jpg"]
}
```

The agent downloads all bucket files before execution and resolves file references
against the downloaded filenames.

For `imggen.krea2-turbo-inpainting`, submit `workflow: "img2img"` with
`input_image` and `input_mask`. Use a PNG mask with the same pixel dimensions
as the EXIF-oriented source image and at least one painted pixel. Omit
`dataPreparation` to keep both assets aligned at source resolution. The workflow
reads the mask's red channel through `LoadImageMask`, uses it for latent noise,
and composites the decoded generation over the source using the same mask.

### Output bucket

Create a separate empty bucket and pass it as `output_bucket` to have the agent upload result files directly to server storage instead of embedding them as base64:

```json
{
  "apiKey":        "your-client-api-key",
  "capability":    "imggen.wan-2.1-outpaint",
  "timeoutSecs":   300,
  "output_bucket": "empty-bucket-uid-for-results",
  "payload": {
    "workflow": "txt2img",
    "prompt":   "a cat sitting on the moon"
  }
}
```

When `output_bucket` is set, the agent uploads each generated file and includes `file_uid` / `bucket_uid` in the output instead of `data_base64`. Download results via `GET /api/storage/bucket/{bucket_uid}/file/{file_uid}`.

If `output_bucket` is omitted, the agent falls back to embedding files as base64 in the task output (suitable for small images, not recommended for video).

### Pre-processing input images (`dataPreparation`)

The optional top-level `dataPreparation` field rescales or transcodes input bucket files before the agent runs the ComfyUI workflow. Useful for normalising `input_image` to the workflow's expected resolution:

```json
{
  "apiKey":        "your-client-api-key",
  "capability":    "imggen.wan-2.1-outpaint",
  "file_bucket":   ["input-bucket-uid"],
  "output_bucket": "output-bucket-uid",
  "dataPreparation": {
    "*": "scale/768x768"
  },
  "payload": {
    "workflow":    "img2img",
    "prompt":      "turn this into an oil painting",
    "input_image": "source.jpg",
    "resolution":  { "width": 768, "height": 768 }
  }
}
```

| Key (glob mask) | Value (action) | Effect |
|----------------|---------------|--------|
| `"*"` | `"scale/WxH"` | Resize all files to fit within W×H (LANCZOS, in-place) |
| `"*"` | `"scale/max[px=N,mp=N]"` | Resize so every supplied constraint is satisfied: `px` = max per side, `mp` = max megapixels total. Any non-empty subset is valid (e.g. `scale/max[px=1920]`). |
| `"*.png"` | `"transcode/jpeg[quality=85]"` | Convert PNG files to JPEG before processing |

Only the first matching mask is applied per file. `dataPreparation` runs after all bucket downloads and before the executor. Omit or send `{}` to skip.

### Forward compatibility

Clients may include fields not listed here; agents must silently ignore unknown fields. This allows clients to be written against a newer contract than the agent implements.

---

## Agent → Client Output

Returned in the `output` field of task status polls.

The output format depends on whether `output_bucket` was provided at submission time.

### Image output — with output_bucket (recommended)

When `output_bucket` is set, each image entry contains server file references instead of base64 data. Download files via `GET /api/storage/bucket/{bucket_uid}/file/{file_uid}`.

```json
{
  "workflow":      "txt2img",
  "image_count":   1,
  "output_bucket": "550e8400-e29b-41d4-a716-446655440000",
  "images": [
    {
      "filename":     "ComfyUI_00001_.png",
      "content_type": "image/png",
      "file_uid":     "a1b2c3d4-e5f6-47g8-h9i0-j1k2l3m4n5o6",
      "bucket_uid":   "550e8400-e29b-41d4-a716-446655440000"
    }
  ],
  "prompt_id": "6f3a21bc-...",
  "seed":      1234567890
}
```

### Image output — without output_bucket (base64 fallback)

When no `output_bucket` is set, images are embedded as base64 in the task output JSON. Not recommended for video or multiple large images.

```json
{
  "workflow":     "txt2img",
  "image_count":  1,
  "images": [
    {
      "filename":     "ComfyUI_00001_.png",
      "content_type": "image/png",
      "data_base64":  "<base64-encoded image bytes>"
    }
  ],
  "prompt_id": "6f3a21bc-...",
  "seed":      1234567890
}
```

### Video output — with output_bucket

```json
{
  "workflow":      "txt2video",
  "frame_count":   48,
  "output_bucket": "550e8400-e29b-41d4-a716-446655440000",
  "video": {
    "filename":     "ComfyUI_00001_.mp4",
    "content_type": "video/mp4",
    "file_uid":     "b2c3d4e5-f6a7-58h9-i0j1-k2l3m4n5o6p7",
    "bucket_uid":   "550e8400-e29b-41d4-a716-446655440000"
  },
  "prompt_id": "6f3a21bc-...",
  "seed":      1234567890
}
```

### Video output — without output_bucket (base64 fallback)

```json
{
  "workflow":    "txt2video",
  "frame_count": 48,
  "video": {
    "filename":     "ComfyUI_00001_.mp4",
    "content_type": "video/mp4",
    "data_base64":  "<base64-encoded video bytes>"
  },
  "prompt_id": "6f3a21bc-...",
  "seed":      1234567890
}
```

### Error output

```json
{
  "error":         "Workflow 'txt2video' is not supported by this agent",
  "response_text": "..."
}
```

---

## Standard Task Types

| `workflow` value | Description | Required input fields | Output key |
|------------------|-------------|----------------------|------------|
| `txt2img` | Text-to-image | `prompt` | `images` |
| `img2img` | Image-to-image | `prompt`, `input_image` | `images` |
| `inpaint` | Fill masked region | `prompt`, `input_image` | `images` |
| `outpaint` | Extend image beyond borders | `prompt`, `input_image`, `resolution` | `images` |
| `upscale` | Increase resolution | `input_image`, `upscale` | `images` |
| `face_swap` | Replace face | `input_image`, `face_swap` | `images` |
| `txt2video` | Text-to-video | `prompt`, `length` | `video` |
| `img2video` | Image-to-video | `input_image`, `length` | `video` |

Not all agents support all task types. The agent's extended capability attributes declare what it supports. If a client submits a `workflow` value not listed in the agent's extended attributes, the agent reports a failure.

---

## Agent Configuration

| Config key (`~/.offloadmq-agent.json`) | Default | Description |
|----------------------------|---------|-------------|
| `comfyui_url` | `http://127.0.0.1:8188` | Base URL of the ComfyUI HTTP API |

Example `~/.offloadmq-agent.json`:
```json
{
  "comfyui_url": "http://192.168.1.50:8188"
}
```

---

## Agent Implementation Notes

### Resolving the ComfyUI workflow name

The ComfyUI workflow name is the part of the capability string after `imggen.`:

```
imggen.wan-2.1-outpaint  →  ComfyUI workflow: "wan-2.1-outpaint"
imggen.flux-dev           →  ComfyUI workflow: "flux-dev"
```

### Workflow templates

Agents maintain a local directory of ComfyUI API-format workflow templates and a sidecar parameter-mapping file for each task type:

```
workflows/
  wan-2.1-outpaint/
    txt2img.json          # ComfyUI API-format workflow graph
    txt2img.params.json   # maps payload fields → node inputs
    img2img.json
    img2img.params.json
  flux-dev/
    txt2img.json
    txt2img.params.json
```

### Parameter mapping (`.params.json`)

Each `.params.json` file maps normalised payload field names to one or more `[node_id, input_name]` pairs in the workflow graph:

```json
{
  "prompt":      [["6",  "text"]],
  "negative":    [["7",  "text"]],
  "width":       [["5",  "width"]],
  "height":      [["5",  "height"]],
  "seed":        [["3",  "seed"]],
  "input_image": [["10", "image"]],
  "upscale":     [["14", "upscale_factor"]]
}
```

`negative` is sourced from `secondary_prompts.negative`. The agent stages
`input_image`, `input_mask`, and `face_swap` through ComfyUI's `/upload/image`
endpoint and injects the returned filenames.

Fields absent from the payload are left at the workflow template's default values. Unknown payload fields are ignored.

---

## Exporting / Importing Workflows

A workflow (every task type, with its configured node mapping / `.params.json`) travels as one
JSON bundle (`format: "offloadmq-comfy-workflow"`, `version: 1`):

```json
{"format": "offloadmq-comfy-workflow", "version": 1, "name": "my-sdxl", "namespace": "",
 "task_types": {"txt2img": {"graph": {...}, "params": {"prompt": [["6", "text"]]}}}}
```

`params` is `null` for a task type with no mapping. Import validates the whole bundle before
writing, refuses to replace existing task types unless overwriting, and a `null` mapping removes
any stale `.params.json`. Namespace must be blank (imggen), `img-utils` or `txt2music`.

- **GUI** (ComfyUI page): **Export** per workflow downloads `<name>.omqwf.json`; **Import bundle**
  lets you rename / re-namespace and tick *overwrite*. REST: `GET /api/comfy/workflows/export`,
  `POST /api/comfy/workflows/import`.
- **CLI**: `omq comfy list`, `omq comfy export <[ns.]name> [-o FILE|-]`,
  `omq comfy import FILE [--name N] [--namespace NS] [--overwrite]`. A running agent picks the
  workflow up on its next rescan.
- **Remote** (no access to the agent's disk): `slavemode.comfy-export` / `slavemode.comfy-import`
  ([slavemode-capabilities.md](slavemode-capabilities.md)), or `omqcli agent <id> comfy export|import`.

## Examples

### txt2img with output_bucket

```python
import requests, time

BASE  = "http://localhost:3069"
KEY   = "client_secret_key_123"
hdrs  = {"X-API-Key": KEY}

# 1. Create output bucket
out_bucket = requests.post(f"{BASE}/api/storage/bucket/create", headers=hdrs).json()
out_bucket_uid = out_bucket["bucket_uid"]

# 2. Submit task
resp = requests.post(f"{BASE}/api/task/submit", json={
    "apiKey":        KEY,
    "capability":    "imggen.wan-2.1-outpaint",
    "urgent":        False,
    "output_bucket": out_bucket_uid,
    "payload": {
        "workflow": "txt2img",
        "prompt":   "a wolf howling at the moon, oil painting",
        "secondary_prompts": {"negative": "blurry, cartoon"},
        "resolution": {"width": 1024, "height": 1024},
        "seed": 42,
    },
})
task_id = resp.json()["id"]

# 3. Poll until done
while True:
    r = requests.post(
        f"{BASE}/api/task/poll/{task_id['cap']}/{task_id['id']}",
        json={"apiKey": KEY},
    )
    data = r.json()
    if data["status"] == "completed":
        for img in data["output"]["images"]:
            r = requests.get(
                f"{BASE}/api/storage/bucket/{img['bucket_uid']}/file/{img['file_uid']}",
                headers=hdrs,
            )
            with open(img["filename"], "wb") as f:
                f.write(r.content)
            print(f"Saved {img['filename']} ({len(r.content)} bytes)")
        break
    if data["status"] == "failed":
        print("Failed:", data["output"])
        break
    time.sleep(2)
```

### img2img with input bucket and output bucket

```python
import requests

BASE = "http://localhost:3069"
KEY  = "client_secret_key_123"
hdrs = {"X-API-Key": KEY}

# 1. Create input bucket and upload source image
in_bucket_uid = requests.post(f"{BASE}/api/storage/bucket/create", headers=hdrs).json()["bucket_uid"]
with open("source.jpg", "rb") as f:
    requests.post(
        f"{BASE}/api/storage/bucket/{in_bucket_uid}/upload",
        headers=hdrs,
        files={"file": ("source.jpg", f, "image/jpeg")},
    )

# 2. Create output bucket for results
out_bucket_uid = requests.post(f"{BASE}/api/storage/bucket/create", headers=hdrs).json()["bucket_uid"]

# 3. Submit task (rescale input to match output resolution before processing)
resp = requests.post(f"{BASE}/api/task/submit", json={
    "apiKey":        KEY,
    "capability":    "imggen.wan-2.1-outpaint",
    "urgent":        False,
    "file_bucket":   [in_bucket_uid],
    "output_bucket": out_bucket_uid,
    "dataPreparation": {"*": "scale/768x768"},
    "payload": {
        "workflow":    "img2img",
        "prompt":      "turn this into an oil painting",
        "input_image": "source.jpg",
        "resolution":  {"width": 768, "height": 768},
    },
})
print(resp.json())
```

### upscale

```python
requests.post(f"{BASE}/api/task/submit", json={
    "apiKey":      KEY,
    "capability":  "imggen.wan-2.1-outpaint",
    "file_bucket": [bucket_uid],
    "payload": {
        "workflow":    "upscale",
        "prompt":      "",
        "input_image": "low_res.jpg",
        "upscale":     4.0,
    },
})
```

### img2video

```python
requests.post(f"{BASE}/api/task/submit", json={
    "apiKey":      KEY,
    "capability":  "imggen.svd",
    "file_bucket": [bucket_uid],
    "payload": {
        "workflow":    "img2video",
        "prompt":      "gentle camera pan, smooth motion",
        "input_image": "scene.jpg",
        "length":      25,
    },
})
```
