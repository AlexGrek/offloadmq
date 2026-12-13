# oai CLI

Command-line client for OAI. Talks to the same HTTP API as the web frontend, using the same JWT bearer auth.

## Build

```bash
cd oai/cli
go build -o oai .
```

Or with [Task](https://taskfile.dev): `task build` (optimized: static, stripped, `-trimpath`),
`task install-mac` (build + install to `$(go env GOPATH)/bin`, i.e. `~/go/bin/oai`), `task clean`.

## Usage

```bash
# Log in (prompts for whatever is missing; default server is https://oai.alexgr.space)
./oai login
./oai login -server http://localhost:3001 -login root

# Non-interactive login
OAI_PASSWORD=000000 ./oai login -server http://localhost:3001 -login root

# Check the stored session
./oai whoami

# List imggen.* capabilities and whether an agent is online for them
./oai image capabilities

# Generate images (txt2img). Capability defaults to the first online one and is printed.
./oai image generate "a red bicycle" -o bike.jpg
./oai image generate "a cat" -capability imggen.flux-schnell -width 1024 -height 1024 -seed 42 -o cat.jpg
./oai image generate "four variations of a lighthouse" -n 4 -o lighthouse.jpg
./oai image generate "quiet scripting mode" --progress=false -o quiet.jpg
./oai image generate "urgent banner" --high-priority -o banner.jpg   # admin only
./oai image generate "a red scarf" -input photo.jpg -o edited.jpg           # img2img
./oai image generate "a red scarf" -input photo.jpg -mask mask.png -o inpainted.jpg   # inpainting

# Submit without waiting. stdout is exactly the job ID, ready for a script.
job_id=$(./oai image generate "a red bicycle" -capability imggen.flux-schnell --no-wait)
./oai image job "$job_id"       # read the last stored state
./oai image poll "$job_id"      # refresh it from OffloadMQ once
./oai image download "$job_id" -o bike.jpg

# Image job history (the Images page sidebar)
./oai image jobs                        # the 50 newest jobs
./oai image jobs -status failed -ids    # bare IDs, for scripts
./oai image retry <job-id> -o again.jpg # resubmit a finished job with its stored settings
./oai image cancel $(./oai image jobs -active -ids)
./oai image delete <job-id> [job-id ...]  # also removes the job's images

# Prompt history and starred prompts (the web UI's Saved Prompts drawer)
./oai image prompts recent                     # last 50 prompts you generated with
./oai image prompts starred -q castle -all     # search every favorite
./oai image prompts star "a {color} lighthouse at dusk"
./oai image prompts star -id 363426941451112448      # star a recent entry
./oai image prompts show 363426941451112448          # full text, bare on stdout
./oai image generate "$(./oai image prompts show 363426941451112448)" -o reuse.jpg
./oai image generate "a paper crane" --star -o crane.jpg   # generate and star
./oai image prompts edit 363426941451112448 "a {color} lighthouse at dawn"
./oai image prompts preview 363426941451112448 -o thumb.jpg
./oai image prompts unstar "a {color} lighthouse at dawn"
./oai image prompts delete 363426941451112448
./oai image prompts starred -negative          # negative-prompt library

# Custom prompt placeholders (the web UI's Prompt Placeholders page)
./oai image placeholders list
./oai image placeholders create .cinematic "cinematic lighting" "film grain" "anamorphic lens flare"
./oai image placeholders add .cinematic "35mm, shallow depth of field"
./oai image placeholders remove .cinematic "film grain"
./oai image placeholders edit .cinematic        # one variant per line in $VISUAL / $EDITOR
./oai image placeholders show .cinematic > variants.txt   # bare, one per line
./oai image placeholders set .cinematic - < variants.txt  # replace all (creates if missing)
./oai image placeholders rename .cinematic .film
./oai image placeholders expand "a {color} fox, {.film}" -n 4   # preview, nothing generated
./oai image placeholders delete .film

# Describe an image with a vision LLM (description on stdout, progress on stderr)
./oai image describe-capabilities
./oai image describe cat.jpg
./oai image describe cat.jpg -prompt "What breed is this?" -capability llm.qwen3-vl:8b -o desc.txt
./oai image describe cat.jpg dog.jpg bird.png -o description.txt

# Image Tools: one image in, one image out (the web UI's /app/img-utils)
./oai img-utils tools                   # what is online, and which flags each tool takes
./oai upscale photo.jpg                 # SeedVR2, x2 -> photo_upscale.jpg
./oai upscale a.jpg b.jpg -scale 2 -o big.png
./oai img-utils run depth photo.jpg     # depth map -> photo_depth.<ext>
./oai img-utils run face_swap target.jpg -source face.jpg
./oai img-utils run resize photo.jpg -width 800 -format webp
./oai img-utils jobs -active
./oai bgremove models                   # background-remover models online
./oai bgremove run photo.jpg            # cut-out -> photo_cutout.png (-crop, -background '#fff', -model ...)

# NSFW detection with NudeNet (tunable confidence threshold)
./oai nude availability
./oai nude scan photo.jpg
./oai nude scan a.jpg b.jpg -threshold 0.4 -o results.json
./oai nude jobs
./oai nude job <job-id>
./oai nude cancel <job-id>
./oai nude retry <job-id>
./oai nude delete <job-id>
```

`image describe` accepts one or more image paths and creates a separate job for each image. Results stay in input order and multi-image stdout is labeled with each path. Flags: `-prompt` (default: a detailed one-paragraph description prompt, see `defaultDescribePrompt` in `describe.go`), `-capability` (default: first online vision LLM, printed to stderr), `-o` (also write the text to a file; multiple inputs use `<name>_2.txt`, `<name>_3.txt`, ...), `--progress=false`, `-t` / `-timeout` (default `5m`; also accepted as `--timeout`). Each image is uploaded first, so anything the backend can decode (JPEG, PNG, ...) works. If a model fails server-side (`job failed: vision task failed`), pick another with `-capability`.

`image generate` creates one separate job per requested image. Use `-n 4` (or `-count 4`) to request four images, up to 10; outputs are saved as `<name>.jpg`, `<name>_2.jpg`, and so on (if a job returns several images, they get `<name>_<job>_<image>.jpg` suffixes so batches never overwrite each other). With `-n > 1`, a non-zero `-seed` is incremented per image (`seed`, `seed+1`, …) so the results differ but stay reproducible. Other flags: `-o` (default `output.jpg`), `-capability`, `-negative`, `-width` / `-height` (default 1024), `-seed` (0 = random), `-workflow` (default `txt2img`), `--progress=false`, `--history=false` (to not record in web UI history), `--star` (also add the prompt template to your starred prompts — see [Prompt library](#prompt-library-history-and-starred-prompts)), `--high-priority` (queue every job ahead of regular ones — OffloadMQ priority 2; **admin accounts only**, others get a 403; `image retry` replays the stored choice), `-t` / `-timeout` (default `5m`; also accepted as `--timeout`), `-prompt` (alternative to the positional argument), `-input FILE` (img2img source; implies `-workflow img2img`, and width/height default to the file's size) and `-mask FILE` (**inpainting**: a PNG the same size as `-input`, white = regenerate, black = keep, grey = partial blend — the same grayscale mask the web UI's mask editor writes). `-mask` runs on `imggen.krea2-turbo-inpainting` (auto-selected when online), at the source's original resolution, so `-width`/`-height` must be omitted or match. Flags may come before or after the prompt.

Pass `--no-wait` to submit detached work and return immediately. For one job, stdout contains exactly its bare job ID; for `-n` batches, it contains one bare ID per line. Status messages, capability auto-selection, and placeholder expansion go to stderr in this mode, so command substitution stays safe. `-o` cannot be combined with `--no-wait`, because no result has been downloaded yet. Use `image job <id>` to read the last stored state, `image poll <id>` to ask the backend to refresh that job once, and `image download <id> -o image.jpg` after it reaches `completed`. Download saves each output image, adding `_2`, `_3`, and so on when needed.

### Prompt placeholders

`image generate` expands `{token}` placeholders in the prompt the same way the web UI does, once per job. Named placeholders avoid repeats across a batch until their pool is exhausted:

- `{color}` `{animal}` `{adjective}` `{country}` `{language}` `{name}` — random words. The web UI draws them from unique-names-generator; the CLI uses [gofakeit](https://github.com/brianvoe/gofakeit), so the word pools differ. `{starwars}` has no Go equivalent: it is sent literally (with a warning).
- `{item}`, `{.cinematic}`, … — your **custom placeholders**, loaded from the same server-side definitions as the web UI (`GET /api/prompt-placeholders`; manage them with [`image placeholders`](#managing-custom-placeholders) or in the web app). A random variant is picked per job, and variants may contain further placeholders (depth-capped). If they cannot be loaded, the CLI warns and sends those tokens literally.
- `{color:1}` shares the first `{color}` value in either order. Each additional bare `{color}` draws again. `{color:2}` draws a separate value and reuses it at every `{color:2}` in the prompt. Custom placeholders support the same syntax.
- `{a|b|c}` — inline choices: pick one literal option independently per occurrence and per job (repeats allowed). Options preserve case and internal spacing; surrounding whitespace is trimmed. Empty options are allowed (`{hat|}`). Choices also work inside custom placeholder variants; alternatives do not contain nested braces.
- `{random}` — any other placeholder (built-in except `{starwars}`, `{?}`, or one of your custom ones), picked at random and expanded as that.
- `{?}` — random two-word name, expanded by the server; the CLI leaves it alone.

Tokens are case-insensitive and unknown ones are left untouched. The expanded prompt is printed before each job, and the raw template is sent as `prompt_template` so Retry, "Edit original" and saved-prompt previews in the web UI see it. `oai image job` prints it as `Original:` when it differs from the prompt.

Each job is polled every 5s, like the web UI. A failed poll caused by a network error or a gateway/overload response (502, 503, 504, 408, 429) is retried on the next tick, with a notice on stderr; the CLI gives up only after 3 such failures in a row. Any other error (auth, unknown job, a backend 500) fails immediately. `-timeout` also bounds an in-flight poll request. If `-timeout` expires for a job, it keeps running on the server; only the CLI stops waiting for it.

For example: `oai image generate "a {red|blue|green} bird" -n 4` or preview with
`oai image placeholders expand "a {red|blue|green} bird" -n 4`.

Preview numbered references with two draws per prompt. The coat and hat share a
color, and the gloves and scarf share a second color.

```sh
oai image placeholders expand 'A {color} coat, a {color:1} hat, {color:2} gloves, and a {color:2} scarf' -n 2
```

### Managing custom placeholders

`image placeholders` manages the same per-user definitions as the web UI's Prompt Placeholders page (`/api/prompt-placeholders`). A placeholder has a name (letters, digits, `.`, `-`, `_`; up to 64 characters; unique case-insensitively; not one of the built-in names above or `?`) and one or more variants. Everywhere a name is expected you may write it with or without braces (`.cinematic` or `{.cinematic}`, case-insensitive) or pass the placeholder's ID. Validation happens on the server, so its messages (`reserved placeholder name`, `already have a placeholder named …`) come through as-is.

| Command | What it does |
|---------|--------------|
| `list [-full] [-json]` | Table of name, ID, variant count and the first variant; `-full` prints every variant |
| `show <name> [-json]` | Print the variants, one per line, bare on stdout |
| `create <name> "v1" "v2" …` | Create a placeholder; fails if the name exists |
| `set <name> "v1" …` | Replace every variant, creating the placeholder if missing (idempotent, for scripts) |
| `add <name> "v" …` | Append variants; ones already present are skipped |
| `remove <name> "v" …` | Remove variants by exact text; refuses to remove the last one (use `delete`) |
| `rename <name> <new-name>` | Rename; prompts that already use the old `{name}` are not rewritten |
| `edit <name>` | Open the variants in `$VISUAL` / `$EDITOR` (default `vi`), one per line; blank lines are ignored. A new name is created on save; an empty file or a non-zero editor exit saves nothing |
| `delete <name> [name …]` | Delete placeholders |
| `expand "prompt" [-n N]` | Print N expansions of a prompt with the same expander as `generate` (no repeats until a pool runs out; `{?}` stays literal). Nothing is generated |

For `create`, `set`, `add` and `remove`, a lone `-` reads the variants from stdin, one per line — the format `show` prints, so `show NAME > f`, edit `f`, `set NAME - < f` round-trips.

### Prompt library: history and starred prompts

`image prompts` manages the same saved prompts as the web UI's Images page (the Saved Prompts drawer with its **Recent** and **Starred** tabs). Each user has two image libraries: **prompts** (`imggen-prompt`, the default) and **negative prompts** (`imggen-negative`, select with `-negative`). Each library has two lists:

- **Recent** — prompt history, managed by the server: the 50 most recently used unique prompts, newest first. `image generate` records the prompt (and the `-negative` text) here once per invocation, not once per `-n` job, unless you pass `--history=false`. Placeholders are stored unexpanded (`a {color} kite`).
- **Starred** — favorites you add explicitly; unlimited, newest-edited first, editable and deletable. Starring text that is already a favorite doesn't duplicate it; it just moves it to the top.

An entry may also have a **preview**: a thumbnail of the latest image generated from that exact text. The web UI shows it on the card; `PREVIEW yes` in the CLI table.

| Command | What it does | Web UI equivalent |
|---|---|---|
| `image prompts recent` | List prompt history | Recent tab |
| `image prompts starred` | List favorites | Starred tab |
| `image prompts show <id>` | Print one entry's full text, bare on stdout (`-json` for metadata) | Click a card to use it |
| `image prompts star "text"` | Add text to favorites (`-` reads stdin, for multi-line prompts) | "Add current prompt" star button |
| `image prompts star -id <id>` | Star an existing entry (typically a recent), in that entry's library | Star icon on a recent card |
| `image prompts unstar "text"` | Remove the favorite whose text matches exactly | Delete on a starred card |
| `image prompts edit <id> "new text"` | Replace an entry's text (`-` reads stdin); the preview carries over | Edit on a starred card |
| `image prompts delete <id> [id …]` | Delete entries, recent or starred | Delete button |
| `image prompts record "text"` | Push text onto the recent list without generating anything | — (done automatically on Generate) |
| `image prompts preview <id> [-o preview.jpg]` | Save the entry's preview thumbnail (JPEG) | Card thumbnail |
| `image generate … --star` | Star the prompt template once the job(s) are submitted | — |

Flags for `recent` / `starred`: `-negative` (negative-prompt library), `-q TEXT` (case-insensitive substring search across the whole list, done on the server), `-limit N` (page size; server default 40, max 100), `-cursor C` (next page — the CLI prints the cursor on stderr when there are more), `-all` (fetch every page), `-full` (print whole prompts instead of one truncated line per entry), `-json` (raw `{items, next_cursor}`). The table's `WHEN` column is the last use for recents and the last edit for favorites, as in the web UI.

`star`, `unstar` and `record` take `-negative` to target the negative-prompt library. Commands that take an `<id>` (`show`, `edit`, `delete`, `preview`, `star -id`) work in both libraries without `-negative`, because entry IDs are unique. There is no "unstar by ID" command: deleting a starred entry unstars it. Starring a recent entry copies it into the favorites and leaves the recent entry where it is.

`show` prints just the text, so a saved prompt can drive a generation: `oai image generate "$(oai image prompts show <id>)"`. Placeholders in it are expanded as usual.

### Image job history

These mirror the Images page's history sidebar and pair with `image job` / `poll` / `download`:

- `image jobs` — the 50 newest image jobs: ID, status, workflow, capability, submit time, output count, prompt. `-status failed,canceled` filters by status, `-active` keeps only unfinished jobs, `-ids` prints bare IDs (for `$(…)`), `-json` prints the raw list.
- `image cancel <id> [id …]` — request cancellation. It is asynchronous: the job reports `cancelRequested` and turns `canceled` shortly after.
- `image retry <id>` — resubmit a `completed`, `failed` or `canceled` job with its stored prompt and settings. That creates a new job; the command waits and saves it like `generate` (`-o`, `-t`, `--progress=false`), or with `--no-wait` prints only the new ID.
- `image delete <id> [id …]` — remove jobs from history **together with their stored images**.

Multi-ID commands keep going past a failing ID and report every failure at the end. An empty ID (for example from an empty `$(…)`) is rejected.

### Background remover (`bgremove`)

`bgremove run <image> [image …]` removes the background from each image (the web UI's Background Remover). `-model` picks a model (`bgremove models` lists what is online), `-format png|webp|jpeg`, `-background transparent|#RRGGBB`, `-crop` / `-padding N` trim to the subject, `-refine=false` keeps raw edge colours, `-hard-edges` sets a hard alpha cut-off. Output defaults to `<input>_cutout.<ext>`. `jobs`, `job`, `poll`, `cancel`, `retry`, `delete` and `download` mirror the `img-utils` equivalents; `--no-wait` prints bare job IDs.

### Image Tools (`img-utils`, `upscale`)

`img-utils` runs the web UI's Image Tools: one-shot transforms with one image in, one image out, and no prompt. Two families share it: ComfyUI tools (`img-utils.*` — `depth`, `face_swap`, `upscale`, whichever workflows your agents have installed) and the built-in `basic_resize`. `img-utils tools` lists what is online right now, one row per tool, with the flags it takes.

`img-utils run <tool> <image> [image …]` uploads each image, starts one job per image, waits, and saves the output. `<tool>` is an operation (`upscale`, `depth`, `face_swap` / `face-swap`, `resize`), a pack, or a capability. The first online match is used (`-capability` pins one), and the command fails without uploading anything when no online agent offers it. By default the output is saved as `<input>_<tool>.<ext>` in the current directory, with the extension taken from the stored output. `-o` sets the name, and several inputs get `_2`, `_3`, … suffixes. Progress and `Job:` lines go to stderr; stdout gets only `Saved <path> (WxH)` lines, or with `--no-wait` only bare job IDs (in that mode, `-o` is rejected).

`oai upscale <image> …` is a shortcut for `img-utils run upscale`: it picks the first online upscale tool, or fails if there is none.

Per-tool flags (a flag that doesn't apply to the chosen tool is an error):

| Tool | Flags |
|------|-------|
| `upscale` | `-scale 1..3` — SeedVR2 multiplier (fractions like `1.5` allowed), default `2` (same as the web UI). Upscale outputs are not capped at 1920 px |
| `face_swap` | `-source FACE_IMAGE` (required) — the face to put into each input |
| `resize` | `-scale F` (max 4) or `-width` / `-height`; `-mode fit\|exact\|cover` (default `fit`; `exact` / `cover` need both sides), `-method` (a filter from `img-utils tools`), `-format png\|jpeg\|webp\|bmp\|tiff`, `-quality 1..100`, `-allow-upscale`. Validated by the server; dimensions cap at 1920 |
| ComfyUI tools | `-opt key=value` (repeatable) — extra workflow knobs, forwarded verbatim as `secondary_prompts`; numbers and `true` / `false` stay typed |

Common flags: `-capability`, `-o`, `--no-wait`, `--progress=false`, `-t` / `-timeout` (default `5m`; SeedVR2 on a large image can need more).

Job management mirrors the Image Tools history sidebar: `img-utils jobs` (`-status`, `-active`, `-ids`, `-json`), `img-utils job <id>` (stored state, including options and the input/output images) / `img-utils poll <id>` (one forced refresh), `img-utils download <id> [-o file]` (completed jobs only, never polls; default name `<tool>_<job-id>.<ext>`), `img-utils cancel <id> …`, `img-utils retry <id>` (**failed or canceled** jobs only; it replays the stored images and options, then waits and saves, or `--no-wait` prints the new ID), and `img-utils delete <id> …` (removes the job and its output image; the input upload stays).

### 3D worlds (`world`)

`world generate` turns a picture into a Gaussian-splat world (the web UI's `/app/worlds`). Each argument is an image file (uploaded first) or the ID of an image already in your library, e.g. from `image job <id>`; each one becomes its own job. The command waits and saves the scene as `<input>_world.ply` (`world_<job-id>.ply` for an image ID), or `-o name.ply`.

`world models` lists the online generators, the ones you use most first. Without `-model` the server picks the most used one that fits the picture and the options:

| `-model` | What it does |
|---|---|
| `sharp` | Apple SHARP: solid, real-world scale, perspective pictures only |
| `splat` | Lotus depth: fast; the only one that takes a 2:1 360° panorama |
| `pano360` | Paints any picture out to a full 360° world (about 80 s on the GPU) |
| `mirror` | Experimental WorldMirror 2.0: only used when named. `-cleanup` applies its sky/edge filters. Not licensed in the EU, UK or South Korea |

| Option | Applies to | Meaning |
|---|---|---|
| `-mode auto\|perspective\|pano` | splat (`sharp` and `pano360` are always perspective) | Projection |
| `-fov 20..150` | all | Horizontal field of view of the picture, in degrees |
| `-max-width 256..2048` | splat, pano360 | Splat budget: 1024 (default) suits a Quest, 2048 is full detail |
| `-lean 0..1` | splat, pano360 | Head movement in metres covered by the background layer (default 0.25) |
| `-near`, `-far` | splat, pano360 | Depth range in metres (default 1.2 and 50) |
| `-prompt TEXT` | pano360 | What surrounds the picture (default: the prompt that generated it) |
| `-pitch -60..60` | pano360 | Camera tilt; negative = looking down |
| `-seed N` | pano360 | Seed for the painted surroundings |

An option the chosen generator would ignore is rejected by the server. `-share` also prints a viewer link for each finished world. `--no-wait` prints bare job IDs (`-o` and `-share` are rejected with it).

Job management: `world jobs` (`-status`, `-active`, `-ids`, `-json`), `world job <id>` / `world poll <id>`, `world download <id> [-o file.ply] [-preview file.png]` (completed jobs only, never polls), `world share <id>` (prints a login-free viewer URL with an Enter VR button; it expires, by default after 24 h; `-json` also gives the scene and preview URLs), `world cancel <id> …`, `world retry <id>` (**failed or canceled** jobs only) and `world delete <id> …` (finished jobs; removes the scene and kills shared links, keeps the input picture).

```bash
oai world generate temple.jpg -share
oai world generate 7312345678901 -model pano360 -pitch -15 -prompt "a quiet shrine courtyard"
```

### Nude detector (NudeNet)

`nude scan` uploads one or more images and runs NSFW detection (`onnx.nudenet`) with a tunable confidence threshold, mirroring the web UI's Nude Detector page — one job per image. Flags: `-threshold` (default `0.25`, must be `0.05`-`0.95`, same range as the UI slider), `-json` (print the raw result JSON instead of a label/confidence summary), `-o` (also save the raw JSON result; multiple inputs get `_2`, `_3`, ... suffixes), `--progress=false`, `-t` / `-timeout` (default `5m`).

Other `nude` subcommands manage jobs directly, matching the web UI's history sidebar actions:

- `nude availability` — whether an `onnx.nudenet` agent is online, plus any active runners
- `nude jobs` — table of your nude-detect jobs
- `nude job <id>` / `nude poll <id>` — job details (add `-json` for the raw response); `poll` re-checks the server, `job` just fetches the stored state
- `nude cancel <id>` — cancel a running job
- `nude retry <id>` — resubmit a failed/canceled job (reuses its original image and threshold) and wait for the new result
- `nude delete <id>` — delete a job's history entry

### LangGraph (`langgraph`)

Runs Python LangGraph programs on a runner that has the LLM runtime enabled — the same
backend as the web UI's `/app/langgraph` ([docs/oai-langgraph.md](../../docs/oai-langgraph.md)).
Python runs with the runner account's permissions; nothing runs on OAI itself.

```bash
oai langgraph capabilities                  # online llm-runtime.<model> capabilities
oai langgraph run "Say hi"                  # the default program (dummy tool), answer on stdout
oai langgraph run "Plan a trip" -model qwen3:8b -role critic=gemma3:12b -allowed-tools none
oai langgraph init app && oai langgraph run -dir app -system-file sys.md -file report.md -o out/
id=$(oai langgraph run "x" --no-wait)       # bare job id on stdout
oai langgraph job|poll "$id" [-json]; oai langgraph download "$id" -o out/
oai langgraph jobs -active; oai langgraph retry|cancel|delete <id>
```

`-dir` supplies `main.py`/`tools.py`/`pyproject.toml` (missing files use the built-in
defaults, which `init` writes out); `-main`/`-tools`/`-pyproject` override single files.
Prompts may use `{tools}` — the default `main.py` expands it to the tools left after
`-allowed-tools` (`all`, `none`, or names). The answer is the only thing on stdout; job id,
stderr and structured `data` go to stderr. Declared output files (`-file`, repeatable;
`-data-file` defaults to `result.json`) are saved with `-o DIR`.

### Personas

Characters with face images, a look, a system prompt and model preferences — see
[docs/personas.md](../docs/personas.md). A persona is named by id or (case-insensitive) name.

```bash
oai persona create -name Mira -look "copper hair, freckles" \
  -system "You are {p_name}. You look like {p_look}." -face mira1.jpg -face mira2.jpg
oai persona show Mira                       # faces, rendered prompt, models it resolves to
oai persona models                          # choices for -llm/-txt2img/-img2img/-faceswap/-upscaler
oai persona update Mira -llm llm.qwen3:8b -upscaler auto
oai persona face add|remove|primary Mira …  # images to upload / face image ids

oai persona photo Mira "{p_look}, portrait of {p_name} in a cafe" -o mira.jpg -n 2
oai persona photo Mira "{p_name} reading" -input room.jpg -no-upscale      # img2img
oai persona photo Mira -from beach.jpg -o mira-beach.jpg                    # face swap an existing photo, no generation
id=$(oai persona photo Mira "quick" -no-faceswap --no-wait)                # bare id on stdout
oai persona photo-poll "$id"; oai persona photo-download "$id" -o q.jpg
oai persona photos Mira; oai persona photo-retry|photo-cancel|photo-delete <id>
oai persona photo-reface <id> <face-image-id>   # same photo, another face (no regeneration)

oai persona chat Mira "hi!"                 # reply on stdout; reuses the latest chat
oai persona chat Mira "start over" -new     # or -chat <id>, -model llm.X
oai persona chats Mira; oai persona history <chat-id> -limit 10
```

The default photo chain is txt2img → face swap (primary face, or `-face ID`) → upscale ×2 (`-scale`).
Prompts are expanded server-side (persona tokens, then placeholders) and recorded in the
shared txt2img prompt history.

## Progress UI

Live progress is enabled by default for `image generate` and `image describe`. On a terminal, the CLI renders a responsive Unicode spinner/bar with color, the current status and stage, queue time, estimated time remaining, and percentage. Image generation uses the same heuristic as the web UI: progress begins when an agent starts executing, divides elapsed time by `typical_runtime_seconds`, caps at 99% until completion, and switches to `finishing…` after the estimate is exceeded.

Use `--progress=false` to disable the live bar. The `--profress` spelling is also accepted as an alias. Redirected output and `TERM=dumb` automatically fall back to plain stage lines; `NO_COLOR` keeps the live bar but removes color.

## Config

Stored in `~/.oai-cli.json` (mode `0600`): `server`, `token`, `login`. The token is a bearer JWT — treat the file as a credential.
