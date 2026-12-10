# Workflow Templates

Each subdirectory is a ComfyUI workflow name, matching the part after `imggen.` in the agent capability string.

```
workflows/
  <workflow-name>/
    <task-type>.json          # ComfyUI API-format workflow graph
    <task-type>.params.json   # parameter mapping (payload fields → node inputs)
```

## Namespaced families

Two directory names are reserved as *namespaces* rather than workflow names —
their children map to a different capability prefix:

```
workflows/
  txt2music/<workflow-name>/  → txt2music.<workflow-name>[...]
  img-utils/<utility>/        → img-utils.<utility>[...]
```

`img-utils` holds single-purpose image transforms (depth map, face swap, …). The
utility directory name *is* the capability, and it doubles as the default task
type, so `img-utils/depth/depth.json` registers `img-utils.depth[depth]` and a
client may omit `workflow` from the payload. An agent advertises `img-utils.depth`
only if that directory exists — installing the workflow is what enables the
capability. See [../../docs/img-utils-api.md](../../docs/img-utils-api.md).

## Example

For capability `imggen.wan-2.1-outpaint[txt2img;img2img]`:

```
workflows/
  wan-2.1-outpaint/
    txt2img.json
    txt2img.params.json
    img2img.json
    img2img.params.json
```

## How to export a workflow from ComfyUI

1. Open the workflow in ComfyUI
2. Click the **gear icon** → enable **Dev Mode**
3. Click **Save (API Format)** — this saves the JSON in the format the executor expects
4. Save it here as `<workflow-name>/<task-type>.json`

## Krea 2 Turbo Inpainting

Copy [krea2-turbo-inpainting](krea2-turbo-inpainting/) into the agent's workflows
directory (under `OFFLOAD_WORKFLOWS_DIR` or `~/.offload-agent/workflows`) and
rescan capabilities. In OAI, select **Img2Img** and **krea2-turbo-inpainting**.
Upload a source or select a stored image, then paint the region to regenerate.
The editor uses the source's pixel dimensions. It supports one source per mask.

The workflow uses ComfyUI's built-in nodes and requires
`krea2_turbo_int8_convrot.safetensors` (diffusion model),
`qwen3vl_4b_fp8_scaled.safetensors` (text encoder), and
`qwen_image_vae.safetensors` (VAE). The output is a PNG at source resolution.

## params.json format

Maps normalised payload field names to lists of `[node_id, input_name]` targets in the workflow graph.
Find node IDs in the exported workflow JSON (they are the top-level numeric keys).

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

Supported payload field names: `prompt`, `negative`, `width`, `height`, `seed`,
`length`, `upscale`, `input_image`, `input_mask`, `face_swap`, plus any keys from `secondary_prompts`
(e.g. `"style"`, `"lora_strength"`).

Fields absent from the payload are left at the template's default value.
Unknown payload fields are silently ignored.
