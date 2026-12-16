# BobbyCat for AI agents (MCP)

BobbyCat ships an [MCP](https://modelcontextprotocol.io) server inside the app. An agent - Claude Code, Claude Desktop, or any other MCP client - starts it as `concat --mcp` and can then create projects, import media, cut, add titles and captions, keyframe, apply effects, look at frames and export, with the same edit commands the window uses. Nothing extra to install.

## Set it up

Point your client at the BobbyCat binary with the one argument `--mcp`.

| System | Command |
| --- | --- |
| macOS | `/Applications/BobbyCat.app/Contents/MacOS/concat` |
| Windows (installed for you) | `%LOCALAPPDATA%\Programs\BobbyCat\concat.exe` |
| Windows (installed for everyone, or the .msi) | `C:\Program Files\BobbyCat\concat.exe` |
| Linux (.deb, .rpm, Arch) | `/usr/bin/concat` |
| Linux (AppImage) | the `.AppImage` file itself |

**Claude Code:**

```sh
claude mcp add concat -- /Applications/BobbyCat.app/Contents/MacOS/concat --mcp
```

**Claude Desktop** (Settings > Developer > Edit Config, `claude_desktop_config.json`), and most other clients, which take the same shape:

```json
{
  "mcpServers": {
    "concat": {
      "command": "/Applications/BobbyCat.app/Contents/MacOS/concat",
      "args": ["--mcp"]
    }
  }
}
```

On Windows, write the path with doubled backslashes in JSON: `"C:\\Program Files\\BobbyCat\\concat.exe"`.

## How it reaches BobbyCat

`concat --mcp` works one of two ways, and the `concat_version` tool says which (`mcp.mode`):

- **Through the window** (`window`). When BobbyCat is open with **Settings > Automation > Scripts and apps** on, the window writes where its server is, and its token, to `automation.json` in BobbyCat's config folder (readable only by you). The MCP server finds it and goes through the window's server. This is the safer way while you are editing: the agent cannot open the project you have on screen and save over it, and exports take turns with yours.
- **On its own** (`headless`). Otherwise the MCP server runs BobbyCat's engine itself, with no window. Nothing has to be open. Every BobbyCat process locks the project folders it has open (`concat.lock`, let go on close or when the process dies), so a project open in the window is refused here with a note to turn on Automation and use `--mcp window`, and the window refuses a project an agent has open.

Choose explicitly with `--mcp window` (fail rather than run on its own) or `--mcp headless`; the default is `--mcp auto`. To reach a server elsewhere, set `CONCAT_API_ADDRESS` (e.g. `127.0.0.1:7420`) and `CONCAT_API_TOKEN` in the client's `env` for the server.

Either way the agent writes files - projects, exports, frames - only under your home folder. Set `CONCAT_MCP_ROOTS` (a path list, `:`-separated, `;` on Windows) to allow other folders in headless mode.

Window mode reads unsaved changes in the open editor and shares its undo history. Run `bobbycat.exe --mcp window --schema` to print the tool catalogue without connecting. The standalone `--schema` flag still describes the API contract.

## What the agent can do

Tools are named for what they do, and their argument schemas are generated from the BobbyCat API's own types, so they carry the same limits and descriptions the engine does.

| Area | Tools |
| --- | --- |
| Projects | `project_list`, `project_create`, `project_open`, `project_save`, `project_close`, `project_set_video` |
| Reading | `timeline_read` (compact: lanes, clips in time order, media, ids), `project_get` (everything), `concat_version` |
| Media | `media_probe`, `media_import` |
| Editing | `clip_add`, `clips_add_sequence`, `clip_trim`, `clips_split`, `clips_move`, `clips_remove`, `clip_update`, `clip_transform`, `clip_speed`, `clip_frame`, `track_add`, `timeline_linkage` |
| Picture | `clip_masks`, `mask_key_set`, `clip_stabilize`, `timeline_background` |
| Titles and captions | `title_add`, `title_style_words` (some words in another colour, weight, size...), `title_clear_word_styles`, `captions_add` |
| Keyframes and effects | `keyframe_set`, `keyframe_clear`, `effects_list`, `effect_layer_add`, `effect_key_set` |
| Anything else | `edit_apply` (any edit command, or a batch of them as one undo step), `edit_undo`, `edit_redo` |
| Templates | `template_list`, `template_instantiate` |
| Export | `export_start`, `export_status`, `export_wait` (with progress), `export_cancel` |
| Looking | `preview_frame` (the composited frame as an image) |
| Autoedit | `autoedit_plan`, `autoedit_preview`, `autoedit_apply` |
| Voiceover | `voiceover_translate` |

Edits stay in memory until `project_save`, as in the window. Times are seconds; a keyframe's position is a fraction of its clip (0 to 1); sizes and offsets are fractions of the frame.

## Autoedit and voiceover

With the source timeline active and timed dialogue captions available, call `autoedit_plan` with the project folder, target orientation, genre, minimum preference and maximum in seconds, and number of clips. Use `interview_qa`, `panel_debate`, `monologue_insight`, `irl_stream` or `documentary_narrative`. Check the quoted words against the indicated range. Inspect `autoedit_preview` using the candidate ID and a zero-based frame within that excerpt. The source frame comes back as a PNG at project resolution.

After approval pass the original recipe and selected IDs to `autoedit_apply`. This creates an unsaved cut in the active editor. Use one undo to discard it. Replan if the source has changed. Saving is a separate user decision.

`voiceover_translate` sends caption text to the chosen OpenAI-compatible endpoint. Get permission first. Supply `target_lang` and `endpoint` (base_url and model, optional api_key) and optionally `voice_id`. This version uses the Windows Simplified Chinese voice (target `zh-CN`) and the timeline track with the most titles. Do not put credentials in chat transcripts or saved recipes. The audio files stay local. A single undo removes both translated lanes.

## Protocol

MCP over stdio, newline-delimited JSON-RPC 2.0. Both protocol eras are served: the `initialize` handshake (2025-11-25, 2025-06-18, 2025-03-26, 2024-11-05) and the per-request `_meta` of 2026-07-28 with `server/discover`. `ping`, `tools/list`, `tools/call`, progress notifications for `export_wait`, and `notifications/cancelled` are supported. Standard output carries only protocol; the server logs to standard error.

For scripts that do not speak MCP, the same API is served as JSON-RPC lines on a socket from Settings > Automation; see [the developer docs](https://github.com/bobby663698/bobbycat/tree/main/docs).
