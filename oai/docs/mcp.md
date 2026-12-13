# OAI MCP server

OAI exposes its image generation as a remote [MCP](https://modelcontextprotocol.io) server, so
Claude can generate images, manage jobs, and use the prompt library from any Claude app,
including the **mobile app**. It covers the same ground as `oai image …` in the Go CLI
(`oai/cli/`).

- **Endpoint:** `https://oai.alexgr.space/mcp` (Streamable HTTP, stateless)
- **Auth:** OAuth 2.1 with Dynamic Client Registration and PKCE; users sign in with their OAI
  login and password
- **Code:** `backend/src/mcp/` (transport + tools), `backend/src/services/oauth.rs` +
  `routes/oauth.rs` + `db/oauth.rs` (authorization server), `services/prompt_expansion.rs`
  (server-side `{placeholder}` expansion)

## Connecting

**Claude (web, desktop, mobile):** on claude.ai open *Settings → Connectors → Add custom
connector*, enter `https://oai.alexgr.space/mcp`, and leave the OAuth client ID/secret empty.
Claude registers itself and opens the OAI sign-in page; sign in and press **Allow**. Connectors
sync to the desktop and mobile apps, so after this the tools are available on the phone too.

**Claude Code:**

```bash
claude mcp add --transport http oai https://oai.alexgr.space/mcp
# then /mcp inside Claude Code to sign in
```

**Scripts / testing:** `/mcp` also accepts a regular OAI user JWT, the one `oai login` stores:

```bash
curl -s https://oai.alexgr.space/mcp \
  -H "Authorization: Bearer $(jq -r .token ~/.oai-cli.json)" \
  -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

**MCP Inspector:** `npx @modelcontextprotocol/inspector`, then use transport "Streamable HTTP"
and URL `…/mcp`. CORS on `/mcp` and the OAuth endpoints allows any origin.

## Tools

| Tool | CLI equivalent | Notes |
|------|----------------|-------|
| `list_image_models` | `oai image capabilities` | Online/offline status, tags (txt2img, img2img…), recent usage |
| `generate_images` | `oai image generate` | `prompt`, `negative_prompt`, `model`, `workflow`, `input_image_id` (img2img), `mask_regions` / `invert_mask` / `mask_png_base64` (inpainting — see below), `width`/`height` (original resolution), `upscale_factor` (optional 1–3), `upscale_model` (optional img-utils capability), `seed` (job N uses seed+N), `count` ≤10, `save_to_history`, `star_prompt`, `wait_seconds` |
| `get_image_job` | `oai image job` / `poll` / `download` | Forces a reconcile; optional `wait_seconds`; returns previews and links |
| `list_image_jobs` | `oai image jobs` | `status` (comma list), `active_only`, `limit` ≤50 |
| `cancel_image_jobs` | `oai image cancel` | Several IDs; continues past failures |
| `retry_image_job` | `oai image retry` | New job with identical settings, waits like generate |
| `delete_image_jobs` | `oai image delete` | Also deletes the stored images |
| `list_image_tools` | `oai img-utils tools` | Online Image Tools (upscale, depth, face_swap, resize) and the options each takes |
| `upscale_image` | `oai upscale` | `image_id`/`image_ids` (≤10, one job each), `scale` 1–3 (**default 2**, same as the web UI), `capability`, `wait_seconds` |
| `run_image_tool` | `oai img-utils run` | `tool` (upscale\|depth\|face_swap\|resize), `image_id`/`image_ids`, `source_image_id` (face_swap), `scale`, resize `width`/`height`/`mode`/`method`/`format`/`quality`/`allow_upscale`, `options` (ComfyUI, as-is) |
| `get_image_tool_job` | `oai img-utils job` / `poll` / `download` | Forces a reconcile; optional `wait_seconds`; returns a preview and link of the result |
| `list_image_tool_jobs` | `oai img-utils jobs` | `status` (comma list), `active_only`, `limit` ≤50 |
| `cancel_image_tool_jobs` | `oai img-utils cancel` | Several IDs; continues past failures |
| `retry_image_tool_job` | `oai img-utils retry` | **Failed or canceled** jobs only; new job, waits like `run_image_tool` |
| `delete_image_tool_jobs` | `oai img-utils delete` | Removes the result image; the input stays |
| `view_image` | — | One image at up to 1024 px, so Claude can actually look at it |
| `list_saved_prompts` | `oai image prompts recent\|starred` | `kind`, `negative`, `query`, `limit`, `cursor` |
| `get_saved_prompt` | `oai image prompts show` + `preview` | Full text plus the preview image |
| `star_prompt` | `oai image prompts star` / `unstar` | `text` or `entry_id`; `starred:false` unstars (exact text) |
| `edit_saved_prompt` / `delete_saved_prompts` | `oai image prompts edit` / `delete` | |
| `list_placeholders` | `oai image placeholders list` | Custom placeholders plus the built-ins |
| `save_placeholder` | `create` / `set` / `add` / `remove` / `rename` | Create if missing; `variants` (replace), `add_variants`, `remove_variants`, `rename_to` |
| `delete_placeholders` | `oai image placeholders delete` | By name or ID |
| `list_personas` | `oai persona list` | Personas with face count and model preferences ([personas.md](personas.md)) |
| `get_persona` | `oai persona show` | Faces (previews), rendered system prompt, the model each slot resolves to |
| `create_persona` / `update_persona` | `oai persona create` / `update` | `name`, `look`, `system_prompt`, `face_image_ids`, `*_model` (`"auto"` clears); update is partial; persona by id or name |
| `delete_persona` | `oai persona delete` | Also deletes its chats and photo runs; images stay |
| `set_persona_faces` | `oai persona face add\|remove\|primary` | Library image ids, primary first (MCP cannot upload) |
| `list_persona_models` | `oai persona models` | Choices per slot |
| `generate_persona_photos` | `oai persona photo` | txt2img → face swap → upscale ×2 by default; `face_swap`/`upscale` false skip a step; `workflow: "existing"` + `input_image_id` face-swaps a library photo (no generation, no prompt); `{p_name}`/`{p_look}`/`{p_system}` tokens; `count` ≤24; waits like `generate_images` |
| `get_persona_photo` / `list_persona_photos` | `oai persona photo-job` / `photos` | Steps, final image, optional `wait_seconds` |
| `cancel_persona_photos` / `retry_persona_photo` / `delete_persona_photos` | `oai persona photo-cancel` / `photo-retry` / `photo-delete` | Delete removes intermediates too |
| `reface_persona_photo` | `oai persona photo-reface` | Same photo with another persona face; reuses the base image, no regeneration |
| `persona_chat` | `oai persona chat` | Sends and waits for the reply; latest chat unless `chat_id` / `new_chat` |
| `list_persona_chats` / `get_persona_chat` | `oai persona chats` / `history` | |
| `expand_prompt` | `oai image placeholders expand` | Same expander as `generate_images`; resolves `{?}` (unless `resolve_names:false`); reports unknown tokens |
| `model_choice_guide` | — | Static, no arguments. Returns the benchmark-based guide for choosing between `imggen.krea2_turbo_no_refine` (default) and `imggen.krea2_turbo_qwen` (Refine). Source: `backend/src/mcp/tools/model_choice_guide.md`, compiled into the binary with `include_str!` |

The CLI and this table should stay in step: a new `oai image` / `oai persona` feature gets a tool here too.

`generate_images` can generate and upscale in one call, like Hallucinate. For example:

```json
{"prompt":"A moonlit forest", "width":1024, "height":768, "upscale_factor":2}
```

This generates at 1024×768, then sends that original output directly to an online
upscaler for a 2048×1536 result. `model` optionally selects the generation model;
`upscale_model` optionally pins an `img-utils.*` capability from `list_image_tools`.
Without a pin, the first online upscaler is selected before generation is submitted.
An unavailable upscaler or invalid factor fails before submitting any images.
Only `txt2img` and `img2img` support this option.

### Inpainting

`generate_images` with `input_image_id` plus a mask regenerates only the masked part, on
`imggen.krea2-turbo-inpainting` (auto-selected when online) at the input's original size
(no `upscale_factor`, no different `width`/`height`). Give the mask as either
`mask_regions` — up to 64 `rect`/`ellipse` shapes in 0..1 image fractions
(`x`,`y`,`width`,`height`, optional `feather`, `strength`, `erase`; `invert_mask` flips
inside/outside) rendered server-side by `services/inpaint_mask.rs` — or
`mask_png_base64`, a grayscale PNG of exactly the input's pixel size (white = regenerate,
grey = partial). The mask is uploaded once as an `inpaint_mask` file and shared by the
batch. CLI equivalent: `oai image generate -input src.jpg -mask mask.png`.

Both stages share one persistent image job ID: `get_image_job`, cancellation, deletion,
and retry work as usual, and the background worker continues after MCP's wait expires.
The job stays unfinished until the upscaled image is stored; previews and signed links
refer to that final image at its full enlarged resolution. Structured results include
`upscale` (resolved capability, workflow, scale) and `stage` (current task capability),
while `width`/`height` remain the original requested generation resolution.
Omit `upscale_factor` for normal single-stage generation. `upscale_model` requires a factor.

Image Tools take an `image_id` that already exists in the account (a `generate_images` result, a web upload, an earlier tool's result) — MCP has no file upload. A tool that isn't online fails before anything is submitted.

### Waiting and results

- Claude's hosted apps give a tool call **240 s**. `wait_seconds` defaults to 150 for
  generate/retry and 0 for `get_image_job`, with a maximum of 200.
- A job that is still running when the wait ends is **not** an error. The result tells Claude
  to call `get_image_job` with the job ID. `wait_seconds: 0` is the CLI's `--no-wait`.
- Polling every 5 s goes through `image_jobs::poll_job`, the same forced reconcile as
  `POST /api/images/jobs/{id}/poll`. The background `image_pipeline_worker` keeps going
  regardless.
- Images come back two ways:
  - **Inline previews.** The stored 384 px thumbnails are sent as MCP `image` content,
    re-encoded at 256 px if needed. They share a budget of about 110k base64 characters per
    result, because Claude caps a whole tool result at about 150k characters. Images that
    don't fit are listed by link only.
  - **Signed links** to the full-resolution file:
    `/mcp/files/{image_id}?u=&exp=&sig=`, an HMAC-SHA256 over id, owner and expiry, keyed
    from `JWT_SECRET`. They are valid for `MCP_FILE_LINK_TTL_HOURS` (default 24), so no user
    JWT ever appears in a transcript.

### Placeholders (`{substitutions}`)

The MCP substitutes exactly as the image generation page does. `services/prompt_expansion.rs`
is a port of `frontend/src/lib/promptPlaceholders.ts`, and
`matches_the_web_ui_expander_on_edge_cases` pins outputs produced by the web UI's own code
under Node.

- **Built-ins:** `{color} {animal} {adjective} {country} {language} {name} {starwars}`, using
  the web UI's word lists with their original casing. `backend/scripts/gen-placeholder-dicts.mjs`
  copies `unique-names-generator` into `backend/src/services/placeholder_dicts/`.
- `{a|b|c}` — inline choices: pick one literal option independently per occurrence and per job (repeats allowed). Options preserve case and internal spacing; surrounding whitespace is trimmed. Empty options are allowed (`{hat|}`). Choices also work inside custom placeholder variants; alternatives do not contain nested braces.
- **Custom placeholders.** Names are matched case-insensitively. A variant may contain more
  placeholders, which are expanded up to 5 levels deep; that limit also stops cycles.
- **Numbered references.** `{color:1}` and the first `{color}` share one value in either order.
  Each additional bare `{color}` draws again. `{color:2}` draws a separate value and reuses it
  at every `{color:2}`. References also work with custom placeholders and reset for each prompt.
- **`{random}`** becomes another placeholder picked at random — a built-in, `{?}`, or one of
  the user's non-empty custom placeholders — and expands as that one. `random` is reserved.
- **`{?}`** becomes a random two-word name at job creation (`image_job_names`), as everywhere
  else. Each occurrence draws a name, including inside a reused custom variant.
- **Named placeholders avoid repeats.** One expander per call means a batch (`count`) avoids repeats until a
  word list or variant list runs out.
- **Unknown `{tokens}`.** A typo or deleted placeholder is left in the prompt, like the web
  UI does, but `generate_images` and `expand_prompt` warn about it and list it in
  `unknown_placeholders`. Hitting the nesting limit is reported too.
- **Prompts in results.** Each job shows the final prompt the model received. The raw text is
  kept as `prompt_template`, which is also stored for saved-prompt previews.
  `generate_images(prompt=<prompt_template>)` regenerates with fresh values, like
  "Edit prompt"; `retry_image_job` replays the exact same prompt.
- **History and starring** store the unexpanded template, as the web UI does.
- **`expand_prompt`** resolves `{?}` by default, so the preview is the prompt a job would
  actually get. Pass `resolve_names: false` to keep it literal.

Pass this template as the `prompt` argument to `expand_prompt` or `generate_images`.

```json
{"prompt": "A {color} coat, a {color:1} hat, {color:2} gloves, and a {color:2} scarf"}
```

One possible result is “A red coat, a red hat, blue gloves, and a blue scarf.”

Not covered: the web UI's "recent placeholders" chips live only in browser localStorage, so
MCP use doesn't add to them.

## OAuth

| Endpoint | Purpose |
|----------|---------|
| `GET /.well-known/oauth-protected-resource[/mcp]` | RFC 9728; `resource` = `{base}/mcp` |
| `GET /.well-known/oauth-authorization-server` | RFC 8414 metadata |
| `POST /oauth/register` | RFC 7591 DCR. Public clients only; redirect URIs must be `https` or loopback `http` |
| `GET /oauth/authorize` | Server-rendered sign-in and consent page; shows the client name and redirect host |
| `POST /oauth/authorize` | Form submit; per-IP rate limited (bcrypt). Returns a 303 to the redirect with `code`, `state`, `iss` |
| `POST /oauth/token` | Form-encoded. `authorization_code` (S256 PKCE required) and `refresh_token` |
| `POST /oauth/revoke` | RFC 7009. Revoking a refresh token ends the whole connection |

- **Tokens** are opaque. Only their SHA-256 is stored, in `oauth_tokens`. Access tokens last
  1 h; refresh tokens last 30 d and **rotate** on every use. A rotated token reused more than
  2 minutes later revokes the whole grant, which counts as theft. Codes last 5 minutes and are
  single-use.
- **Redirect matching** is exact, except that loopback `http` URIs ignore the port, because
  Claude Code uses an ephemeral port. Unknown clients and mismatched redirects get an error
  page and are never redirected.
- **No per-IP limit** applies to `/oauth/token`, `/oauth/register` or `/mcp`. All of Claude's
  traffic comes from Anthropic's shared egress range (`160.79.104.0/21`).
- **Changing the password** (`POST /api/auth/change_password`) revokes every MCP connection
  the user has.
- **Cleanup:** `jobs/oauth_cleanup_worker.rs` runs hourly (`OAUTH_CLEANUP_TICK_SECS`). It
  deletes expired codes, tokens and grants that have been dead for 7 days, and DCR clients
  that never completed a sign-in within 24 h.

## Protocol details

- **Dual-era server.** Legacy clients open with `initialize` (`2024-11-05` … `2025-11-25`; an
  unknown version gets `2025-11-25`). Modern `2026-07-28` clients carry the version in
  `_meta["io.modelcontextprotocol/protocolVersion"]` and may call `server/discover`.
- **Modern requests are validated.** An unsupported version gets 400 / `-32022`.
  `MCP-Protocol-Version`, `Mcp-Method` or `Mcp-Name` headers that disagree with the body get
  400 / `-32020`. An unknown method gets 404 / `-32601`.
- **Stateless.** There is no `Mcp-Session-Id`, so the server survives pod restarts. `GET` and
  `DELETE /mcp` answer 405. Notifications get 202.
- **Origin header.** Requests with an `Origin` are rejected with 403 unless it is the server
  itself, `claude.ai`/`claude.com`, loopback, or listed in `CORS_ALLOWED_ORIGINS`. Claude's
  backend sends no `Origin`.
- **Errors.** A tool failure comes back as an `isError: true` result with a readable
  message; only an unknown tool name is a JSON-RPC error.

## Configuration

| Variable | Default | Meaning |
|----------|---------|---------|
| `PUBLIC_BASE_URL` | from `X-Forwarded-Proto`/`-Host` or `Host` | OAuth issuer and `{base}/mcp` resource. Helm sets `https://<ingress.host>` |
| `MCP_FILE_LINK_TTL_HOURS` | `24` | Lifetime of signed image links |
| `OAUTH_CLEANUP_TICK_SECS` | `3600` | OAuth cleanup interval |

## Testing

- **Unit tests:** `cd oai/backend && cargo test`. Covers PKCE, redirect matching, the
  dispatcher, version negotiation, the expander, and the image budget.
- **Integration:** `oai/itests/tests/test_mcp.py`. Covers discovery, DCR, consent, tokens,
  rotation, revocation, the protocol, and the agent-free tools.
- **Generation end to end** needs an online `imggen.*` agent. Locally, run OffloadMQ with
  `HOST`/`PORT` set to spare values, point OAI's admin settings at it, and attach any agent
  that uploads its output to `data.output_bucket` and resolves with
  `{"images":[{"file_uid","filename"}]}`.
