# Capability details

After an agent pushes its capability list (`/private/agent/info/update`), it also pushes one JSON
document per capability (`POST /private/agent/capabilities/details`). Clients read them with
`POST /api/capabilities/details` (see [tasks-api.md](tasks-api.md#get-capability-details)).
The documents tell a client which parameters a capability takes and what their defaults are. For
example, OAI shows a ComfyUI workflow's steps and CFG as placeholders and hides knobs the workflow
doesn't map.

**The OffloadMQ server never parses or validates a document.** It stores what the agent sent and
returns it. Everything below is a convention between agents and clients.

## Document

```json
{
  "fields": {
    "model_family":  {"type": "text",   "value": "SDXL"},
    "vram_gb":       {"type": "number", "value": 12},
    "txt2img.steps": {"type": "input",
                      "input": {"kind": "numericBounded", "min": 1, "max": 150},
                      "default": 30, "description": "Workflow default"},
    "voice":         {"type": "input",
                      "input": {"kind": "choices", "variants": ["default", "alice"]},
                      "default": "default"},
    "comfy":         {"type": "structural", "value": {"anything": ["goes"]}}
  }
}
```

`fields` maps a parameter name to a field. A field's `type` is one of:

| `type` | Meaning |
| --- | --- |
| `text` | Informational string in `value` |
| `number` | Informational number in `value` |
| `structural` | Any JSON in `value`, for clients that know its shape |
| `input` | A task payload parameter, described by `input` |

An `input` field has `input.kind`, plus optional `default` and free-text `description`:

| `kind` | Extra keys | Value |
| --- | --- | --- |
| `numeric` | | any number |
| `numericBounded` | `min`, `max` | number in the inclusive range |
| `string` | | string |
| `choices` | `variants` | one of the listed values (booleans use `[true, false]`) |
| `stringList` | | array of strings |
| `map` | | object |

A parameter that depends on the task type is named `<task_type>.<name>`, e.g. `img2img.denoise`.
One `imggen.<workflow>` capability covers several task types. Clients look up
`<task_type>.<name>` first, then `<name>`.

## What agent_v2 publishes

`offloadmq_agent/capability_details.py`:

| Capability | Fields |
| --- | --- |
| `imggen.*`, `txt2music.*`, `img-utils.*` | `<task_type>.<param>` for every param in the workflow's `.params.json` that targets a literal number in the graph. The default is the graph value. `steps`/`cfg`/`denoise`/`temperature` are `numericBounded`. Params the workflow doesn't map are left out. |
| `tts.fishaudios2` | `voice` (saved voices) plus every generation option from `GENERATION_OPTIONS` in `exec/fishaudios2.py` |
| `tts.kokoro` | `voice` (choices from the capability brackets) |

A producer error skips that capability and does not block the push. An older server (404) is
logged and ignored.
