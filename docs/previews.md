# Native UI previews

Build the development capture feature once, then reuse the binary:

```sh
cargo build -p kiln-app --features preview
./target/debug/kiln preview --scene conversation --theme dark --size 1280x800 --output /tmp/kiln-preview.png
```

Use `cargo run -p kiln-app --features preview -- preview --output /tmp/kiln-preview.png`
after editing UI code to rebuild incrementally. If `CARGO_TARGET_DIR` is set, the
binary lives there instead of `target`. The command prints capture time.

Scenes are `conversation` (sample messages), `empty`, and `home` (several
threads, some settled, with the settled group collapsed), and `readme` (the
README screenshot, with fictional projects); themes are `dark` and
`light`, and `--palette kiln|graphite|sage` picks the palette. The default is a dark conversation at 1280x800. Sizes are logical pixels;
the PNG uses the display scale. Use `preview --help` for options. The output parent
directory must exist.

The command renders the production Workspace with native assets into a headless
window and reads pixels directly from the GPU: Metal on macOS, and wgpu on Linux.
It never opens or presents a window, and does not use screen recording. Platforms
without a headless renderer return an error.

Fixtures are constructed in memory. Capture skips persisted settings and state,
logging setup, agent startup, browser services, project refresh, app discovery,
and spelling initialization. It renders without arbitrary settling delays. To preview another UI state, extend the fixtures in
`crates/kiln-app/src/preview.rs` using domain objects rather than real user state.

For an inline conversation preview, write into the thread's scratch directory and
embed the absolute output path with Markdown image syntax.

## Focused views and crops

`--view workspace|thread|composer|sidebar` renders a production view at the
requested window size. For example:

```sh
./target/debug/kiln preview --view composer --size 960x240 --output /tmp/composer.png
./target/debug/kiln preview --view thread --crop 100,60,800,500 --size 960x640 --output /tmp/detail.png
```

`--crop X,Y,WIDTH,HEIGHT` selects a region in logical pixels, relative to the chosen
view. Crops must fit within the window. PNGs retain native display resolution;
GIFs and videos use logical resolution for smaller files. MP4 dimensions are padded
to even numbers when needed. Composer previews require the conversation scene.
The sidebar retains its production width; use a crop for a tight image.

## Scripts, GIFs and videos

Choose the format through the output extension: `.png`, `.gif`, or `.mp4`.
GIF export is built in and loops forever. MP4 export requires local `ffmpeg` on
PATH with the `libx264` encoder, and produces silent H.264 video suitable for inline
playback. No screen recording or additional visible windows are used.

```sh
./target/debug/kiln preview --view thread --size 960x640 --script docs/examples/preview-demo.json --output /tmp/demo.gif
./target/debug/kiln preview --view thread --size 960x640 --script docs/examples/preview-demo.json --output /tmp/demo.mp4
```

A script is a JSON array. Each step has an `action`, an optional `duration_ms`
(default 500), and optional `frames` (default 1). Actions are:

| Action | Fields | Effect |
| --- | --- | --- |
| `type` | `text` | Replace composer text; multiple frames reveal characters progressively. |
| `submit` | — | Move composer text to a sample user message and clear the input. |
| `reply` | `text` | Add a sample agent message; multiple frames reveal it progressively. |
| `theme` | `theme`: `dark` or `light` | Change the palette. |
| `view` | `view`: one of the view names above | Change the focused view. |
| `panel` | `open`: boolean | Show or hide the changes panel in workspace view. |
| `scroll` | `pixels`: number | Scroll the transcript by logical pixels. |
| `find` | `text`, optional `next` (number) | Find text in the conversation and step to a later occurrence. |
| `usage` | `tab`: `limits`, `activity` or `spend`; optional `hover` (chart column), `confirm` (boolean) | Open the Usage dialog on sample data. |
| `update` | `state`: `available`, `downloading`, `ready` or `failed` | Open General settings with a sample update, also shown in the sidebar. |
| `interrupted` | — | Show a failed turn with a partial reply, held follow-up, and recovery actions. |
| `paused` | — | Show a response paused by closing Kiln, with a Resume button and held follow-up. |
| `providers` | — | Open Providers settings with Claude Code found and Codex missing, and two sample local ACP agents. |
| `acp_options` | — | Move the shown thread to a sample local ACP agent with reasoning, mode and on/off options, and open the model picker with the mode's values shown. |
| `tools` | — | Add three sample tool calls, one failed, before the shown thread's final reply, and open its work. |
| `detail` | `mode`: `full`, `problems`, `messages` or `answers` | Choose how much of the agent's activity the conversation shows. |
| `goal` | `state`: `active`, `paused` or `achieved` | Give the shown thread a goal. |
| `details` | — | Show the thread details card. |
| `terminal` | — | Show a split terminal with sample output in the `readme` scene. |
| `side_chat` | `prompt`, `reply`, optional `stay`, `running` | Open a side chat of the shown thread in its panel with one exchange, as `/side` does. With `stay` the main thread keeps the composer; with `running` the side chat is shown mid-turn. |
| `question` | — | Have a stand-in agent ask sample questions on the shown thread. |
| `pick` | `choice`: option index from zero | Pick an option of the question in front. |
| `approval` | — | Have a stand-in agent ask to run a sample command on the shown thread. |
| `background` | — | Leave two sample commands running in the background of the shown thread, with the turn waiting on them. |
| `commands` | — | Give the shown thread's agent sample commands and skills for the composer's `/` and `$` menus. |
| `paste` | `text` | Paste `text` into the composer as a large paste does: a text attachment. |
| `attach_images` | optional `single` (boolean) | Attach sample images to the draft. Use `submit` to show them in the conversation. |
| `cite` | `text`, optional `comment`, `prefix`, `suffix`, `editing` | Quote `text` from the last agent reply into the composer, with the words around it; `editing` opens its comment editor. `submit` sends the quotes with the message. |
| `follow_quote` | — | Follow the first quote of the last sent message back to its reply, which marks the passage. |
| `menu_down` | — | Choose the next row of the composer's command menu. |
| `clear` | — | Start a fresh agent session in the shown thread, as `/clear` does. |
| `always` | — | Always allow the approval request in front for the rest of the thread. |
| `permissions` | — | Open the shown thread's Permissions menu. |
| `effort` | optional `down` | Open the model picker with the keyboard in its reasoning column, moved `down` rows from the current level. |
| `models` | optional `search`, optional `antigravity` (boolean) | Open the model picker with sample models for OpenCode or Antigravity. |
| `settle` | — | Settle the shown thread. In the `home` scene this returns to the home view. |
| `pin` | — | Pin the shown thread, with its Undo notice. |
| `thread_menu` | — | Open the shown thread's context menu in the sidebar. |
| `image` | optional `menu` (boolean), `notice` | Open a sample image in the lightbox, optionally with its right-click menu or a save notice. |
| `rename` | `text` | Edit the shown thread's title in the sidebar, starting from `text`. |
| `delete` | — | Ask to delete the shown thread, or delete it straight away when it has no messages. |
| `confirm_delete` | — | Answer the delete question with Delete, leaving the Undo notice. |
| `hold` | — | Keep the current frame for its duration. |

```json
[
  {"action":"type", "text":"Hello Kiln", "frames":5, "duration_ms":500},
  {"action":"submit"},
  {"action":"reply", "text":"Ready for review.", "frames":5, "duration_ms":500}
]
```

Animations begin with a 500 ms frame of the scene, then show each step for its
specified duration. Duration must be a positive multiple of `frames * 50` ms.
Only `type` and `reply` allow multiple frames. Scripts are limited to 240 frames,
120 frames per step, and 60 seconds including the initial frame. MP4 runs at 20 fps;
holds reuse pixels rather than redrawing the UI. PNG scripts apply every step and
capture only the final state, which is useful for quick inspection.

These are fixture state sequences, not arbitrary mouse/keyboard automation or
recordings of elapsed native animation time. Submit never starts an agent.
Only the listed actions are available, and scripts cannot run shell commands or
open browsers. Views and replies use the actual production renderers.

One hidden window and its render caches are reused for the entire script. Start
with a small view, moderate size, and few frames; capture time grows with the
number of changed frames. Playback durations are encoded without sleeping.

## Kiln Server view

`--server-script steps.json` drives the desktop workspace against a live server. Set `KILN_STATE_DIR` to a temporary folder: the
desktop's pairing is saved there. Each step is an object with a `step` field:
`pair` (`url`, `code`, optional `cert`), `wait` (`until`: `connected`,
`thread`, `approval`, `secret`, `idle`, `changes`, `unpaired`, `shared_sidebar`,
`draft:…`, `local_draft:…` or `text:…`;
optional `seconds`), `select` (`thread`), `add_project` (`dir`), `new_thread`
(`project`), `send` (`text`), `answer` (`decision`: `allow`, `always` or
`deny`), `secret` (`value`; empty declines), `changes`, `stop`, `forget`,
`local` (open the sample local thread), `server` (reopen the last server thread),
and `capture` (`output`). Steps act through the same methods as the view's buttons.
The run fails when a wait times out or the workspace opens another window.

The `changes` script action opens a sample checkout diff. Set `split: true`
to compare both sides and `wide: true` to show file navigation beside the patch.
