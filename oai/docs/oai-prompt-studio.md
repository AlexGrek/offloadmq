# OAI Prompt Studio (`/app/prompt-studio`)

An LLM chat specialised for image-prompt engineering. Each sidebar entry is a studio
session: the system prompt makes the model an artistic image-prompt engineer, the first
message is usually an **example prompt** run through a **message template**, and every
reply can go straight to txt2img.

## How it is built

A studio session **is a chat**: a `chats` row with `kind = 'prompt_studio'`. Everything
the LLM Chat page has — WS `chat` command, streaming progress, `WorkloadContext`, cancel,
the pending-reply reconcile worker, ToolDebug, image attachments — is reused unchanged.

| Layer | File |
|-------|------|
| Page | `frontend/src/pages/PromptStudioPage.tsx` → `<ChatWorkspace kind="prompt_studio" />` |
| Shared chat UI | `frontend/src/components/chat/ChatWorkspace.tsx` (`KIND_CONFIG`; LLM Chat is `kind="chat"`) |
| Setup panel | `frontend/src/components/promptStudio/PromptStudioSetup.tsx` |
| Prompt actions | `frontend/src/components/promptStudio/PromptActions.tsx` + `PromptMixBar.tsx` |
| Helpers | `frontend/src/lib/promptStudio.ts` (`renderTemplate`, `extractPrompt`, buckets, route state) |
| Kind | `backend/src/db/chats.rs` `ChatKind` (`chat` / `prompt_studio`) |
| Migration | `m20261113_000042_prompt_studio` — `chats.kind` (default `chat`) + two prompt-default columns |

### API

- `GET /api/chats?kind=chat|prompt_studio` — default `chat`, so LLM Chat never lists studio
  sessions and vice versa. Unknown kind → 400.
- `POST /api/chats` `{ kind?, system_prompt?, last_model?, title? }` — empty system prompt resolves the
  per-kind default (`prompt_studio_system` for studio). Response carries `kind`.
- Messages, PATCH system prompt / last model and DELETE are kind-agnostic (ownership only).

## UX

- **Session names**: the first messages are all the same template, so first-N-chars titles are
  indistinguishable. The client sends `title` on create: the **example prompt**, else the **message
  template**. (Without a `title` the backend still uses the first 50 chars of the first message.)
  Sidebar rows show two lines (`ChatSidebarLabels.titleLines`).

- **Enter adds a newline**; Ctrl/⌘+Enter or the send button sends (`ChatComposer enterSends={false}`).
- **New session** opens a draft (no row yet). The session is created on the **first send**
  from the setup panel's system prompt; an existing empty session gets its prompt PATCHed if edited.
  The just-created session skips its REST message load so it can't wipe the optimistic first turn.
- **Setup panel** (shown while the session has no messages):
  - *System prompt* — own library bucket `prompt-studio-system`.
  - *Example prompt* (optional) — picks from the txt2img library (`imggen-prompt`, with previews)
    or completed **Describe image** results (`GET /api/describe/jobs`, `includeDescribe`).
  - *Message template* — own library bucket `prompt-studio-user`; `{prompt}` is replaced by the
    example (a template without it gets the example appended after a blank line).
  - *Message box* — the chat composer is rendered **inline** at the end of the form
    (`ChatComposer inline`); the bottom chat bar is hidden until the session has a message. There is
    no preview of the rendered first message — the example and template above already show it. Text
    typed there is appended after a blank line (`composeFirstMessage`); with no example it is the whole
    message. Images attach here too.
  - A template is recorded as a recent in `prompt-studio-user` when it opened a session with an
    example. System prompts are recorded server-side per kind (`ChatKind::system_prompt_bucket`).
- **Images** can be attached on any turn (upload, library, paste). Documents are not offered.
- Every finished message (reply **and** the user's own message) and the setup panel's example
  prompt get four actions (`components/promptStudio/PromptActions.tsx`). The prompt is
  `extractPrompt(content)`: the body of a single fenced code block, otherwise the whole text, minus
  one pair of wrapping quotes.
  - **Generate** (Zap) — the shared quick txt2img dialog (`components/imggen/QuickGenerateDialog.tsx`,
    also used by Describe Image): model, size preset, count; jobs show up in Progress and the user
    stays in the studio. The prompt field is **not** auto-focused (size/model are the usual next step).
  - **Edit** (Highlighter) — the smart **prompt editor** (below).
  - **Mix** (Shuffle) — inline sentence mixing right outside the editor. Opens the prompt picker
    (`SavedPromptsDrawer` with `includeDescribe`: Starred, Recent, and **Describe image** tabs)
    and reveals `PromptMixBar` below the action row (position: Start, Middle, End, First half,
    Second half; **Replace sentences** or **Add sentences**). On the setup example prompt, mixing
    updates the textarea directly with an **Undo mix** button; on transcript messages, it shows a
    **Mixed prompt** preview with **Undo**, **Reset**, and **Copy**, and Generate / Edit / Use /
    further Mix actions all operate on the mixed prompt.
  - **Use** (ImagePlus) — `/app/images` with `ImggenRouteState.usePrompt` (switches to txt2img).
- **"Good, now create another one"** quick reply appears above the composer after each reply.

## Prompt editor

`components/promptStudio/PromptEditor.tsx` — a full-screen dialog; splitting/editing helpers are
pure functions in `lib/promptSegments.ts` (`splitSegments`, `replaceSegment`, `removeSegment`,
`appendSegment`). The prompt text is the single source of truth; segments are re-derived from it.

- The prompt is laid out as **sentences** or **phrases** (sentences + `,` `;` `:`), toggle persisted
  in `oai_prompt_editor_mode`. A terminator only splits when whitespace follows (`f/1.8`, `8.5mm`
  stay whole); line breaks always split and survive edits.
- Hover highlights a segment; click selects it (others dim) and shows **Edit / Delete**. Clicking a
  selected segment edits it in place (Enter saves, Esc cancels, empty deletes). **Add sentence**
  appends one with the punctuation the mode expects. Deleting a sentence-closing phrase repairs the
  dangling comma (`a, b, c. Next` − `c.` → `a, b. Next`).
- **Add prompt to mix** opens the Image Generation library on the Starred tab, with Recent and
  **Describe image** (completed vision descriptions with input thumbnails) also available. Pick
  Start, Middle, End, First half, or Second half in `PromptMixBar`. **Replace sentences** swaps
  matching sentences one for one, keeping any current sentences that have no match and skipping
  extra sentences from the selected prompt. **Add sentences** keeps the current prompt and
  interleaves the two regions, starting with the current prompt's first sentence in that region.
  Middle takes the earlier center sentence for an even count, and the first half gets the extra
  sentence for an odd count. A single-sentence prompt contributes that sentence in any position.
  Each action is one undo step and uses sentence boundaries in either editor display mode.
- Keyboard: ←/→ select, Enter edit, Delete/Backspace delete (selection moves on), Esc deselect then
  close, Ctrl/⌘+Z / Shift+Z undo/redo, Ctrl/⌘+Enter generate. **Plain text** mode edits the whole
  prompt in a textarea (one undo step). Reset restores the original prompt.
- Side panel: size presets (Square/Landscape/Portrait with aspect thumbnails, last pick persisted in
  `oai_prompt_editor_size`), model, count and **Generate now** — starts txt2img jobs
  (`components/imggen/useQuickTxt2Img.ts`, shared with the quick dialog) and keeps the editor open.
  **Open in Image Generation** hands the edited prompt to txt2img; **Copy**; for the example prompt,
  **Use as example** writes the edit back to the setup panel (re-rendering the composer).

## Entry points from other apps

`navigate('/app/prompt-studio', { state: { examplePrompt } })` (`PromptStudioRouteState`) opens a
new draft session with that example and the default template.

- Image Generation: **Prompt studio** on the Prompt label row (`imggen-prompt-studio-open`) —
  passes the raw prompt textarea (placeholders intact).
- Describe Image: **Prompt studio** in the result header (`describe-prompt-studio-open`) — passes
  the description.

## Queue and background processing

Studio turns are persisted OffloadMQ jobs. By default they wait for an agent without
a queue deadline. The execution budget starts at pickup and defaults to 15 minutes.
Timing settings can set explicit limits for future turns.

The socket reports live progress while the page is open. The background worker
reconciles pending replies after navigation, disconnection, or an OAI restart.
Reopening a session restores the reply from history, including Stop while the job
is pending. Attachment availability is subject to the OffloadMQ bucket TTL.

## Placeholders

The default system prompt tells the model to keep `{color}`, `{place}`… from the example prompt
verbatim. Generate / Generate now (`useQuickTxt2Img`) expand built-in and custom placeholders per
job like Image Generation does (distinct values across a batch) and keep the raw text as
`prompt_template`; Use hands the raw prompt to Image Generation, which expands on submit.

## Defaults

`default_prompts.json` → `prompt_studio_system`, `prompt_studio_template`; overridable per user
in Settings → Default prompts (`user_prompt_defaults.prompt_studio_system|template`). The browser
remembers the last studio system prompt for 24 h (`oai_prompt_studio_system_prompt:{userId}`),
separately from Chat's.

## Tests

- itest `oai/itests/tests/test_chats.py::TestPromptStudioChats`
- mocked e2e `oai/e2e/tests/prompt-studio.spec.ts`; defaults round trip in `prompt-defaults.spec.ts`
- Rust: `db::chats::tests`, `db::prompt_defaults::tests`

## data-testid

```
prompt-studio-page, prompt-studio-setup, prompt-studio-system, prompt-studio-system-reset,
prompt-studio-example, prompt-studio-template, prompt-studio-template-reset,
prompt-studio-{generate,edit,mix,use-as-prompt,mixed-prompt} (replies),
prompt-studio-mix-{bar,position,apply,insert,change,cancel,undo,reset,copy},
prompt-studio-user-{…} (user messages),
prompt-studio-example-{…} (example field), prompt-studio-generate-{dialog,prompt,model,size-WxH,submit},
prompt-studio-another,
prompt-tab-describe, prompt-describe-{job_id},
prompt-editor, prompt-editor-{segment-N,segment-toolbar,segment-edit,segment-delete,segment-input,
segment-save,add,mix-add,mix-bar,mix-position,mix-apply,mix-insert,mix-cancel,mode-sentence,mode-phrase,raw,undo,redo,reset,close,size-WxH,model,count,generate,
notice,use,copy,apply,stats},
imggen-prompt-studio-open, describe-prompt-studio-open
(+ shared chat ids: chat-input, send-btn, new-chat-btn, chat-item-{id}, …)
```
