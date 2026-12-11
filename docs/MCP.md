# Concat for AI agents (MCP)

Concat ships an [MCP](https://modelcontextprotocol.io) server inside the app. An agent - Claude Code, Claude Desktop, or any other MCP client - starts it as `concat --mcp` and can then create projects, import media, cut, add titles and captions, keyframe, apply effects, look at frames and export, with the same edit commands the window uses. Nothing extra to install.

## Set it up

Point your client at the Concat binary with the one argument `--mcp`.

| System | Command |
| --- | --- |
| macOS | `/Applications/Concat.app/Contents/MacOS/concat` |
| Windows (installed for you) | `%LOCALAPPDATA%\Programs\Concat\concat.exe` |
| Windows (installed for everyone, or the .msi) | `C:\Program Files\Concat\concat.exe` |
| Linux (.deb, .rpm, Arch) | `/usr/bin/concat` |
| Linux (AppImage) | the `.AppImage` file itself |

**Claude Code:**

```sh
claude mcp add concat -- /Applications/Concat.app/Contents/MacOS/concat --mcp
```

**Claude Desktop** (Settings > Developer > Edit Config, `claude_desktop_config.json`), and most other clients, which take the same shape:

```json
{
  "mcpServers": {
    "concat": {
      "command": "/Applications/Concat.app/Contents/MacOS/concat",
      "args": ["--mcp"]
    }
  }
}
```

On Windows, write the path with doubled backslashes in JSON: `"C:\\Program Files\\Concat\\concat.exe"`.

## How it reaches Concat

`concat --mcp` works one of two ways, and the `concat_version` tool says which (`mcp.mode`):

- **Through the window** (`window`). When Concat is open with **Settings > Automation > Scripts and apps** on, the window writes where its server is, and its token, to `automation.json` in Concat's config folder (readable only by you). The MCP server finds it and goes through the window's server. This is the safer way while you are editing: the agent cannot open the project you have on screen and save over it, and exports take turns with yours.
- **On its own** (`headless`). Otherwise the MCP server runs Concat's engine itself, with no window. Nothing has to be open. Every Concat process locks the project folders it has open (`concat.lock`, let go on close or when the process dies), so a project open in the window is refused here with a note to turn on Automation and use `--mcp window`, and the window refuses a project an agent has open.

Choose explicitly with `--mcp window` (fail rather than run on its own) or `--mcp headless`; the default is `--mcp auto`. To reach a server elsewhere, set `CONCAT_API_ADDRESS` (e.g. `127.0.0.1:7420`) and `CONCAT_API_TOKEN` in the client's `env` for the server.

Either way the agent writes files - projects, exports, frames - only under your home folder. Set `CONCAT_MCP_ROOTS` (a path list, `:`-separated, `;` on Windows) to allow other folders in headless mode.

The agent edits projects of its own; it does not edit the project open in the window while you watch. That ("live mode") is planned in [#337](https://github.com/jub0t/Concat/issues/337).

## What the agent can do

Tools are named for what they do, and their argument schemas are generated from the Concat API's own types, so they carry the same limits and descriptions the engine does.

| Area | Tools |
| --- | --- |
| Projects | `project_list`, `project_create`, `project_open`, `project_save`, `project_close`, `project_set_video` |
| Reading | `timeline_read` (compact: lanes, clips in time order - with each clip's motion, effects and their parameters - media, ids), `project_get` (everything), `project_document` (exactly as a save writes it), `concat_version` |
| Media | `media_probe`, `media_import`, `media_remove`, `media_relink`, `media_set_placeholder`, `media_set_color_range`, `media_set_beats`, `media_filmstrip` (a strip of pictures), `media_peaks` (the loudness outline) |
| Editing | `clip_add`, `clips_add_sequence`, `clip_trim`, `clips_split`, `clips_move`, `clips_move_to_new_lane`, `clips_remove`, `clips_duplicate`, `clips_merge`, `clip_update`, `clip_transform`, `clip_speed`, `clip_speed_curve`, `clip_frame`, `clips_freeze` (the `freezeFrame` command via `edit_apply`), `clips_replace`, `clip_detach_audio`, `clip_reattach_audio`, `track_add`, `track_remove`, `track_set_flag`, `timeline_linkage` |
| Picture | `clip_masks`, `mask_key_set`, `mask_key_clear`, `mask_key_clear_all`, `clip_stabilize`, `clip_cutout` (background removal) and `cutout_stroke_add`, `clip_enhance` (AI restore), `clip_voice` (voice isolation), `timeline_background` |
| Titles, shapes and captions | `title_add`, `shape_add`, `shapes_list` (the Stickers cards and the style each places), `title_style_words` (some words in another colour, weight, size...), `title_clear_word_styles`, `captions_add` (on a caption lane of their own; restyle them all with `edit_apply` and `setCaptionLook`), `font_remove` (`addFont` via `edit_apply`) |
| Animations, keyframes and effects | `animations_list` (every entrance, exit and loop name), `clip_motion` (a clip's in/out/loop animations), `keyframe_set`, `keyframe_clear`, `keyframe_clear_all`, `effects_list` (every effect, filter, audio treatment, transition and generator, with its parameters), `effect_layer_add`, `effect_key_set`, `effect_key_clear`, `effect_keys_clear`, `transition_add` (a transition placed as a clip; `clip_update`'s `transitionIn` puts one on a cut) |
| Timelines | `timeline_add`, `timeline_remove`, `timeline_select`, `timeline_rename`, `timeline_move`, `timeline_set_video` |
| Captions from speech, models and reading aloud | `captions_transcribe` (hear a clip; `job_wait` for its words), `captions_place`, `captions_styles`, `captions_import` (a `.srt`), `captions_list`, `captions_edit`, `captions_cancel`; `models_list`, `models_download`, `models_delete`; `speech_speak` (text to a sound file; `job_wait`, then import and place it), `speech_cancel` |
| Reverse | `clips_reverse` (write the reversed copy; `job_wait`), `clips_use_reversed`, `reverse_cancel` |
| Anything else | `edit_apply` (any edit command - including the few with no dedicated tool, such as `addFont`, `consolidateClips` and `fillSlot` - or a batch of them as one undo step), `edit_undo`, `edit_redo` |
| Templates and cover | `template_list`, `template_instantiate`, `template_save`, `cover_set` |
| Jobs | `job_status`, `job_wait` (any job: export, transcription, reading, reverse, download) |
| Export | `export_start`, `export_status`, `export_wait` (with progress), `export_cancel` |
| Looking | `preview_frame` (the composited frame as an image), `project_cover` (the project's cover as a PNG), `clips_bounds` (where each title and shape is drawn) |

Edits stay in memory until `project_save`, as in the window. Times are seconds; a keyframe's position is a fraction of its clip (0 to 1); sizes and offsets are fractions of the frame.

## Antigravity Go (Android agent harness)

[Antigravity Go](https://github.com/dwicao/antigravity-go) drives this server from a phone agent in two ways, both set up automatically when it finds a `concat` binary (see its `docs/CONCAT.md`): it registers `concat --mcp headless` as a stdio MCP server for its ACP agent and writes the same entry to `mcp_config.json`, and it runs a loopback HTTP bridge (`ConcatMcpServer`) that proxies MCP over HTTP to that same stdio process for its other backends. Writes stay under the roots in `CONCAT_MCP_ROOTS`, which Antigravity Go sets to the device's shared storage and the agent's home, so projects and exports can land in e.g. `/storage/emulated/0/...`.

## Protocol

MCP over stdio, newline-delimited JSON-RPC 2.0. Both protocol eras are served: the `initialize` handshake (2025-11-25, 2025-06-18, 2025-03-26, 2024-11-05) and the per-request `_meta` of 2026-07-28 with `server/discover`. `ping`, `tools/list`, `tools/call`, progress notifications for `export_wait`, and `notifications/cancelled` are supported. Standard output carries only protocol; the server logs to standard error.

For scripts that do not speak MCP, the same API is served as JSON-RPC lines on a socket from Settings > Automation; see [the developer docs](https://concatapp.com/docs).
