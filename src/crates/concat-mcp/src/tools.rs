// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The tools: which API method or edit command each one is, and what an
//! agent is told about it.
//!
//! Every tool is a [`concat_api::Request`] in the end. Most are one method
//! or one edit command as it is, their arguments that request's fields and
//! their schema cut from the API's ([`crate::schema`]); a handful compose,
//! as captions are a batch of titles and waiting on an export is asking its
//! status until it ends, and say so. None decides what an edit means.
//!
//! Names are stable: an agent's instructions and a user's allow-list name
//! them. A tool is added, never renamed; a removed one would be a version
//! bump of this server.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use concat_api::{ApiError, ErrorCode, Request};
use serde_json::{Map, Value, json};

use crate::backend::Backend;
use crate::schema::Schemas;
use crate::summary;

/// The longest preview side handed back when the agent names no size: a
/// frame an agent can look at without a 4K PNG in its context.
const PREVIEW_SIDE: f64 = 1280.0;
/// How often a wait asks how an export stands.
const POLL: Duration = Duration::from_millis(250);
/// How long `export_wait` waits when told nothing, and at most.
const WAIT_DEFAULT: f64 = 60.0;
const WAIT_LONGEST: f64 = 600.0;
/// How many stages an export has, for one progress figure across them.
const STAGES: usize = 5;

/// Where a stage comes in an export, from 0. A job's status names the
/// stage the exporter reports - "rendering" (or "rendering in software",
/// going again after the hardware encoder stopped), "mixing audio",
/// "muxing" - and the API's documentation names them "video", "audio" and "mux"; both
/// are known here, and one this does not know counts as the first.
fn stage_place(stage: &str) -> usize {
    match stage {
        "cutout" => 0,
        "stabilize" => 1,
        "video" | "rendering" | "rendering in software" => 2,
        "audio" | "mixing audio" => 3,
        "mux" | "muxing" => 4,
        _ => 0,
    }
}

/// What a tool does with its arguments.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    /// An API method, its arguments the method's params.
    Method {
        /// The method's name, `area.verb`.
        method: &'static str,
        /// What the reply is shown as.
        reply: Reply,
    },
    /// One edit command on a project: `edit.apply` with the command's
    /// fields as arguments, beside the project's `path`.
    Command {
        /// The command's `op`.
        op: &'static str,
    },
    /// `version`, with how this server reaches Concat added.
    Version,
    /// `project.get`, summarised.
    TimelineRead,
    /// Titles at the given times, as one batch.
    Captions,
    /// `export.status` until the job ends or the time is up.
    ExportWait,
    /// `updateClip` with only a mask.
    Mask,
    /// `updateClip` with only a motion (in, out, loop animations).
    Motion,
    /// The animation names, from the engine's own lists; no request.
    Animations,
    /// `export.status` for any job, until it ends or the time is up.
    JobWait,
    /// `media.peaks` read as silent ranges at/above a threshold.
    Silences,
    /// `preview.frame`, as an image.
    PreviewFrame,
}

/// How a reply is shown to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    /// As the API sent it.
    Raw,
    /// An editor view, as [`summary::view`].
    Summary,
}

/// One tool.
#[derive(Clone, Debug)]
pub struct Tool {
    /// The name an agent calls it by.
    pub name: &'static str,
    /// The name a person is shown.
    pub title: &'static str,
    /// What the agent is told: what it does, its units, its ranges.
    pub description: &'static str,
    /// Changes nothing.
    pub read_only: bool,
    /// May remove or overwrite something.
    pub destructive: bool,
    /// Calling it twice is calling it once.
    pub idempotent: bool,
    /// What it does.
    pub action: Action,
}

const fn method(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    method: &'static str,
    reply: Reply,
) -> Tool {
    Tool {
        name,
        title,
        description,
        read_only: false,
        destructive: false,
        idempotent: false,
        action: Action::Method { method, reply },
    }
}

const fn command(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    op: &'static str,
) -> Tool {
    Tool {
        name,
        title,
        description,
        read_only: false,
        destructive: false,
        idempotent: false,
        action: Action::Command { op },
    }
}

impl Tool {
    const fn reading(mut self) -> Tool {
        self.read_only = true;
        self.idempotent = true;
        self
    }

    const fn destroying(mut self) -> Tool {
        self.destructive = true;
        self
    }

    const fn idempotent(mut self) -> Tool {
        self.idempotent = true;
        self
    }
}

/// Every tool, in the order `tools/list` gives them.
pub fn catalogue() -> Vec<Tool> {
    use Reply::{Raw, Summary};
    vec![
        Tool {
            name: "concat_version",
            title: "Concat version",
            description: "What this Concat speaks: the API version, the build, its capabilities, and how this MCP server reaches it (`mcp.mode`: \"window\" when it goes through the open Concat window's server, \"headless\" when it runs the editor engine itself). Call it first if unsure what is available.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Version,
        },
        method(
            "project_list",
            "Recent projects",
            "The projects this machine opened most recently, newest first: each one's folder `path`, name, frame size and rate. A project is a folder; every other project tool names it by that `path`.",
            "project.list",
            Raw,
        )
        .reading(),
        method(
            "project_create",
            "Create a project",
            "Creates a project folder named `name` inside the existing directory `location`, and opens it. `video` sets the frame and rate (1920×1080 at 30 fps when absent). Returns the project summary; its folder is `location/name`, which is the `path` later tools take. Refuses a folder that already holds a project.",
            "project.create",
            Summary,
        ),
        method(
            "project_open",
            "Open a project",
            "Opens a project folder so it can be read and edited. Opening one already open returns it as it stands, unsaved edits included. Refused when the Concat window has that project open. Returns the project summary.",
            "project.open",
            Summary,
        )
        .idempotent(),
        method(
            "project_save",
            "Save a project",
            "Writes an open project's document to its folder; edits are only in memory until this is called. `name` renames the project as it saves.",
            "project.save",
            Raw,
        )
        .idempotent(),
        method(
            "project_close",
            "Close a project",
            "Closes an open project. With `save: true` it is saved first; otherwise unsaved edits are dropped.",
            "project.close",
            Raw,
        )
        .destroying(),
        Tool {
            name: "timeline_read",
            title: "Read the timeline",
            description: "An open project's active timeline as a compact summary: frame size and fps, the lanes (`tracks`, top to bottom, with their ids), every clip in time order with its id, kind, track, start, duration and end in seconds and whatever is not at its default (speed, volume, opacity, transform, effects, keyframed properties, text), and the media bin with each item's id. Read this to learn the ids other tools need.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::TimelineRead,
        },
        method(
            "project_get",
            "Get the whole project",
            "An open project's full state: every timeline, clip field, media item and setting, as the editor holds it. Large; `timeline_read` is usually enough.",
            "project.get",
            Raw,
        )
        .reading(),
        method(
            "project_document",
            "Get the document as saved",
            "An open project's document exactly as a save would write it: the file's own JSON form, every field included. Large; `project_get` (the editor's view) is usually enough.",
            "project.document",
            Raw,
        )
        .reading(),
        method(
            "project_set_video",
            "Set frame size and rate",
            "Sets the active timeline's frame (width, height in pixels) and rate (rateNum/rateDen frames a second, e.g. 30000/1001 for 29.97) as one undoable edit.",
            "project.setVideo",
            Summary,
        ),
        method(
            "media_probe",
            "Probe a media file",
            "Reports what is inside a video, audio or image file - duration in seconds, streams, frame size and rate, codecs - without changing any project.",
            "media.probe",
            Raw,
        )
        .reading(),
        method(
            "media_import",
            "Import media",
            "Adds a file (an absolute path) to an open project's media bin, as dropping it on the window does. The new item's id is the summary's `createdId`; place it on the timeline with `clip_add`. Importing a path already in the bin changes nothing.",
            "media.import",
            Summary,
        )
        .idempotent(),
        method(
            "edit_apply",
            "Apply an edit",
            "Applies any one edit command to an open project, as one undoable step. `command` is an object tagged by `op` - every edit the window can make is one, with the same limits and refusals; the typed tools below are the common ones. `{\"op\": \"batch\", \"commands\": [...]}` applies several commands as one atomic, undoable step: all land or none does, and `createdId` is the last id minted inside. A refusal comes back as the sentence the window would show, with nothing changed. Returns the project summary; a command that creates something puts its id in `createdId`.",
            "edit.apply",
            Summary,
        ),
        method(
            "edit_undo",
            "Undo",
            "Steps an open project's history back one edit (a batch is one edit).",
            "edit.undo",
            Summary,
        ),
        method(
            "edit_redo",
            "Redo",
            "Steps an open project's history forward one edit.",
            "edit.redo",
            Summary,
        ),
        command(
            "clip_add",
            "Place a clip",
            "Places a clip of a media item (`mediaId`, from the bin) on a lane (`trackId`, from `timeline_read`) starting at `start` seconds. Its length is the media's (5 s for a still). `ripple: true` pushes later clips on that lane right instead of overlapping them. The new clip's id is `createdId`.",
            "addClip",
        ),
        command(
            "clips_add_sequence",
            "Place clips end to end",
            "Lays several media items (`mediaIds`, from the bin, in order) end to end starting at `start` seconds, each its media's length (5 s for a still), in one undoable step. With no `trackId` they go on the lowest lane free for the whole run; on a named lane, `ripple: true` makes room as a drop does. `createdId` is the last clip's id; `timeline_read` lists the rest.",
            "addClipsInSequence",
        ),
        command(
            "clip_trim",
            "Trim a clip",
            "Moves one edge of a clip by `delta` seconds of timeline: `edge` \"start\" with a positive delta shortens it from the head (the picture does not slide), \"end\" with a positive delta lengthens it. A clip is never shorter than 1/60 s or longer than its media allows. `ripple: true` closes or opens the gap behind it on that lane, and on the main lane the other lanes follow while the timeline's linkage is on (`timeline_linkage`).",
            "trimClip",
        ),
        command(
            "clips_split",
            "Split clips",
            "Cuts each named clip in two at `time` seconds on the timeline. The first part keeps the id; the second gets a new one. Clips the time does not fall inside are left alone.",
            "splitClips",
        ),
        command(
            "clips_move",
            "Move clips",
            "Moves clips in one undoable step: each to a new `start` (seconds, at least 0) and `trackId`. Unknown ids are skipped.",
            "moveClips",
        ),
        command(
            "clips_move_to_new_lane",
            "Move clips onto a new lane",
            "Moves clips onto a lane made for them, in one undoable step: each to a new `start` (seconds), the lane on top or with `bottom: true` under every other. Its id is `createdId`. A move that lands no clip makes no lane.",
            "moveClipsToNewTrack",
        ),
        command(
            "clips_remove",
            "Delete clips",
            "Deletes clips from the active timeline. `ripple: true` closes the gaps they leave on their lanes, and on the main lane the other lanes follow while the timeline's linkage is on (`timeline_linkage`); false leaves the gaps.",
            "removeClips",
        )
        .destroying(),
        command(
            "clips_duplicate",
            "Duplicate clips",
            "Copies the named clips onto their lanes right after the originals, in one undoable step; the copies get fresh ids (`timeline_read` lists them).",
            "duplicateClips",
        ),
        command(
            "clips_merge",
            "Merge clips",
            "Joins the named clips on one lane into a single clip showing the same stretch of the same file end to end, in one undoable step. Refused when they are not one unbroken run of one file.",
            "mergeClips",
        ),
        command(
            "clip_update",
            "Change a clip",
            "Changes only the fields given in `patch`: volume (gain, 1 is unchanged, may exceed 1), fadeIn/fadeOut (seconds), opacity (0-1), muted, flipH/flipV, blend, crop (fractions off each edge, null to remove), videoEffects and filters (the whole chain: a list of {id, params}; ids from `effects_list`), transitionIn ({id, duration} on the cut into the clip, null to remove), text (a title's style, null to remove), masks (see `clip_masks`), background (the clip's own background, null to follow the timeline's), motion (the clip's in/out/loop animations, see `clip_motion`) and audioStream.",
            "updateClip",
        ),
        Tool {
            name: "clip_masks",
            title: "Mask a clip",
            description: "Sets a clip's masks, top first; an empty list takes them all off. Each is {source: {kind: \"shape\", shape, width, height, roundness}, mode, x, y, rotation, scale, feather, expand, opacity, invert}. `shape` is linear, mirror, circle, rectangle, heart or star; `mode` (add, subtract, intersect, none) is how it joins the masks above it; `x`/`y` move its centre as fractions of the picture's width/height (positive right/down); `width`/`height` and `expand` are fractions of the picture's shorter side; `rotation` in degrees; `feather`, `opacity` and `roundness` 0-1; `invert` keeps the outside. Fields left out take a new circle's. Give an `id` to key it later with `mask_key_set`.",
            read_only: false,
            destructive: false,
            idempotent: true,
            action: Action::Mask,
        },
        command(
            "mask_key_set",
            "Key a mask",
            "Animates one of a clip's masks: puts a key on `number` (x, y, rotation, scale, feather, expand, opacity, width, height, roundness) of the mask `maskId` at `at`, a fraction of the clip's length from 0 to 1, holding `value`. A key already within a hair of `at` is replaced. `ease` as `keyframe_set`'s.",
            "setMaskKey",
        ),
        command(
            "mask_key_clear",
            "Remove a mask keyframe",
            "Removes the key on one number (`number`) of one mask (`maskId`) of a clip at `at` (a fraction of the clip's length), if there is one.",
            "clearMaskKey",
        )
        .destroying(),
        command(
            "mask_key_clear_all",
            "Remove a mask's keyframes",
            "Removes every keyframe on one number (`number`) of one mask (`maskId`) of a clip.",
            "clearMaskKeys",
        )
        .destroying(),
        command(
            "clip_stabilize",
            "Stabilize a clip",
            "Takes the camera's shake out of a video clip, or with `stabilize: null` stops. `smoothness` 0-1 (low keeps pans and removes jitter, high leaves only the slowest moves), `maxZoom` (at least 1) is how far the picture may be enlarged to hide the moving edges, `tripod: true` locks the frame entirely. The shake is measured when the clip is previewed or exported.",
            "setClipStabilize",
        ),
        command(
            "clip_frame",
            "Fit or fill the frame",
            "Sizes a picture to the frame in one step: `framing` \"fit\" shows all of it (bars where the shapes differ), \"fill\" covers the frame and crops the overhang. Where the clip's scale is keyframed, the key goes at `at` (a fraction of the clip, 0-1).",
            "frameClip",
        ),
        command(
            "timeline_background",
            "Set the background",
            "Sets what shows behind pictures that do not cover the frame, on a whole timeline (`timelineId` from `timeline_read`): `{\"kind\": \"none\"}` (black), `{\"kind\": \"blur\", \"amount\": 0-1}` (the clip itself, enlarged and blurred), `{\"kind\": \"color\", \"color\": \"#rrggbb\"}` or `{\"kind\": \"image\", \"mediaId\": ...}`. One clip's own background is `clip_update`'s `background`.",
            "setTimelineBackground",
        ),
        command(
            "timeline_linkage",
            "Link the lanes to the main one",
            "Turns linkage on or off for a timeline (`timelineId` from `timeline_read`, `on`). On - the default - a ripple on the main lane (the lowest one with a picture) moves the other lanes with it: clips after the edit follow, a clip running across it stays, and a title wholly over footage a ripple delete removed goes with it. Off, a ripple moves only its own lane.",
            "setTimelineLinkage",
        ),
        command(
            "clip_transform",
            "Place, scale or rotate a clip",
            "Sets a picture's placement; only the fields given change. scale 0.05-8 (1 fits the frame), offsetX/offsetY as fractions of the frame's width/height from the centre (positive is right/down, within ±3), rotation in degrees, stretchX/stretchY 0.1-10, and 3D placement rotateX/rotateY in degrees (tilt/yaw of the picture plane) with posZ in frame heights (plus toward the viewer, perspective applies).",
            "setClipTransform",
        ),
        Tool {
            name: "clip_motion",
            title: "Animate a clip in, out and in a loop",
            description: "Sets a clip's animations: `motion` is {in: {kind, seconds}, out: {kind, seconds}, loop: {kind, seconds, amount}}, any part left out is taken off, and `motion: null` removes them all. `kind` for in/out is one of fade, slide-left, slide-right, slide-up, slide-down, zoom-in, zoom-out, pop, drop, rise, spin, flip, swing, squash, roll-in, bounce-in, shake-in, expand-in, hinge-in (what `animations_list` returns); a loop's kind is pulse, heartbeat, float, wiggle, sway, jitter, spin, flicker, breathe, kenburns, glitch, shimmer or ticker, a lap taking `seconds` at `amount` (1 as designed). Works on video, stills, titles and shapes alike, and plays under the clip's keyframes. `timeline_read` shows it as the clip's `motion`.",
            read_only: false,
            destructive: false,
            idempotent: true,
            action: Action::Motion,
        },
        command(
            "clip_cutout",
            "Cut out a subject",
            "Removes a clip's background around its subject (background removal), or with `cutout: null` puts the picture back. `cutout` is {mode: \"auto\" (the model only) or \"custom\" (then the strokes), subject: \"auto\", \"person\" or \"object\", feather (how soft the edge is, a share of the picture width), strokes: [{tool, points, radius}...] corrections painted with `cutout_stroke_add`}. The subject is found when the clip is previewed or exported.",
            "setClipCutout",
        ),
        command(
            "cutout_stroke_add",
            "Paint a cutout correction",
            "Adds one correction stroke to a clip's cutout: `stroke` is {tool: \"brush\", \"smartBrush\", \"eraser\" or \"smartEraser\", size (the brush's radius, a share of the picture width), points: [[x, y]...] as fractions of the picture, at (where along the clip, 0-1)}. Strokes only matter with clip_cutout's `mode: \"custom\"`.",
            "addCutoutStroke",
        ),
        command(
            "clip_voice",
            "Isolate a clip's voice",
            "Sets a clip's voice isolation, or with `voice: null` stops: `voice` is {kind: \"speech\" (voice apart from noise) or \"singing\" (vocals apart from music), voice (the voice's gain, 1 unchanged), background (everything else's gain)}. Each part keeps its own level.",
            "setClipVoice",
        ),
        command(
            "clip_speed_curve",
            "Draw a clip's speed",
            "Replaces a clip's constant speed with a drawn curve: `curve` is [{at (0-1 along the clip), speed, slope?}...], or with `curve: null` the curve is taken off and constant speed restored at the clip's own speed. `slope` on every point bends the curve between points. The same stretch of source is kept, so the clip's length can change; `clip_speed` sets one speed throughout.",
            "setClipSpeedCurve",
        ),
        command(
            "clip_enhance",
            "Enhance a clip",
            "Turns a clip's Enhance on or off (`on`): an AI-restored copy of its file (up to 2K), made when the clip is previewed or exported. Off shows the original file again.",
            "setClipEnhanced",
        ),
        command(
            "clip_detach_audio",
            "Detach a clip's sound",
            "Splits a video clip's sound onto a lane of its own, so the picture and sound can be trimmed and moved apart. The sound keeps following the clip's trims until it is moved or trimmed itself.",
            "detachAudio",
        ),
        command(
            "clip_reattach_audio",
            "Reattach a clip's sound",
            "Puts a detached sound lane's clip back onto its picture lane as part of the video clip, undoing `clip_detach_audio`.",
            "reattachAudio",
        ),
        command(
            "clip_speed",
            "Change a clip's speed",
            "Plays a clip faster or slower: `speed` from 0.0625 to 16 (2 is double speed). The same stretch of source is kept, so the clip's length on the timeline changes.",
            "setClipSpeed",
        ),
        command(
            "title_add",
            "Add a title",
            "Places a title (text over the picture) at `start` seconds for `duration` seconds (4 s when absent). `style` sets the words and look - `content`, `fontFamily`, `fontSize` (fraction of frame height, 0.09 by default), `fontWeight` (100-900), `color` (\"#rrggbb\"), `align`, `background`, `strokeWidth`... - and needs only the fields that differ from the default. `offsetY` places it vertically as a fraction of frame height from the centre (positive is down). With no `trackId` and `above: true` it lands on a lane above the picture. The new clip's id is `createdId`. To give some of its words a look of their own afterwards, use `title_style_words`.",
            "addTextClip",
        ),
        command(
            "title_style_words",
            "Style some of a title's words",
            "Gives some of a title's words a look of their own, as dragging over them in the window's Text tab does: the characters `start` to `end` (counted in characters of the title's text, not bytes; `end` is one past the last) wear each field of `patch` - `color` (\"#rrggbb\"), `fontWeight` (100-900), `italic`, `underline`, `strikethrough`, `fontScale` (a multiple of the title's size, 0.1-10) and `strokeColor` - over the title's own look. Fields left out stay as they were on those characters; the rest of the title is untouched and keeps following its style. Typed words carry these looks along. `timeline_read` lists them as the clip's `textRuns`.",
            "styleTextRange",
        ),
        command(
            "title_clear_word_styles",
            "Clear words' own looks",
            "Gives a title's words back to its own look: every look of their own between the characters `start` and `end`, or on all of its words when they are left out.",
            "clearTextStyles",
        ),
        command(
            "shape_add",
            "Add a shape",
            "Places a shape (a figure drawn over the picture) at `start` seconds for `duration` seconds (5 s when absent), named `name`. `style` sets its figure and paint - `kind` (square, circle, triangle, parallelogram, line, arrow, polygon, star, heart), fill and stroke colours and widths, gradient, shadow, corners... - and needs only the fields that differ from the default. Lay a Stickers card exactly as the window does by taking its `style` from `shapes_list`. `clip_motion` animates it like any clip.",
            "addShapeClip",
        ),
        Tool {
            name: "captions_add",
            title: "Add captions",
            description: "Places a run of captions in one undoable step: one title per entry, from `start` to `end` seconds, on a caption lane of their own above the picture (its id is `createdId`; restyle them all at once with `edit_apply` and a `setCaptionLook` command). `style` applies to all of them (its `content` is ignored); without one they look like the window's captions - Hanken Grotesk, weight 600, 0.04 of the frame high. `offsetY` is where they sit, as a fraction of frame height from the centre: 0.35 (the default) is near the bottom, 0 the middle, -0.35 the top.",
            read_only: false,
            destructive: false,
            idempotent: false,
            action: Action::Captions,
        },
        command(
            "keyframe_set",
            "Set a keyframe",
            "Animates a clip: puts a key on `property` (scale, offsetX, offsetY, rotation, rotateX, rotateY, posZ, stretchX, stretchY, opacity, volume; a mask's numbers are `mask_key_set`'s) at `at`, a fraction of the clip's length from 0 (its start) to 1 (its end), holding `value` in the property's own units - the number the inspector shows. A key already within a hair of `at` is replaced. `ease` is how the value is approached: [x1, y1, x2, y2] like a CSS cubic-bezier, linear when absent.",
            "setClipKey",
        ),
        command(
            "keyframe_clear",
            "Remove a keyframe",
            "Removes the key on `property` at `at` (a fraction of the clip's length), if there is one.",
            "clearClipKey",
        )
        .destroying(),
        command(
            "keyframe_clear_all",
            "Remove a property's keyframes",
            "Removes every keyframe on `property` of a clip, leaving the value the inspector shows.",
            "clearClipKeys",
        )
        .destroying(),
        command(
            "effect_layer_add",
            "Add an effect layer",
            "Places an effect or look as a layer over the timeline: from `start` for `duration` seconds (5 s when absent), it treats everything beneath it. `effectId` is a package id from `effects_list`; the layer's opacity (via `clip_update`) is how strongly it applies. To put an effect on one clip instead, set that clip's `videoEffects` with `clip_update`. With `sound: true` and an \"audio\" package it is a sound layer (kind \"soundLayer\"): its chain, in the clip's `filters`, treats the mix of everything audible for its span, its opacity the wet/dry and its fades the ramps.",
            "addLayerClip",
        ),
        command(
            "effect_key_set",
            "Animate an effect parameter",
            "Puts a key on one parameter (`key`, from `effects_list`) of one effect in a clip's chain (`entry`, its index in the clip's videoEffects, from 0) at `at` (a fraction of the clip's length, 0-1), holding `value` in the parameter's own units. Keep the value within the range `effects_list` gives.",
            "setEffectKey",
        ),
        command(
            "effect_key_clear",
            "Remove an effect keyframe",
            "Removes the key on one parameter (`key`) of one effect (`entry`, its index in the clip's videoEffects) at `at` (a fraction of the clip's length, 0-1), if there is one.",
            "clearEffectKey",
        )
        .destroying(),
        command(
            "effect_keys_clear",
            "Remove an effect's keyframes",
            "Removes every keyframe on one parameter (`key`) of one effect (`entry`, its index in the clip's videoEffects).",
            "clearEffectKeys",
        )
        .destroying(),
        command(
            "transition_add",
            "Place a transition",
            "Places a transition as a clip of its own at `start` seconds for `duration` seconds (1 s when absent): across the cut under it, from the outgoing picture into the incoming one; a transition with no cut under it plays over the one shot. `transitionId` is a package id from `effects_list` with `kind: \"transition\"` (dissolves, wipes, zooms, glitches...), `name` its label. A transition on the cut into one clip instead is `clip_update`'s `transitionIn`.",
            "addTransitionClip",
        ),
        command(
            "track_add",
            "Add a lane",
            "Adds a lane to the active timeline: on top, or with `bottom: true` under every other. Its id is `createdId`.",
            "addTrack",
        ),
        command(
            "track_remove",
            "Remove a lane",
            "Removes a lane (`trackId`) and every clip on it from the active timeline, in one undoable step.",
            "removeTrack",
        )
        .destroying(),
        command(
            "track_set_flag",
            "Show, hide, mute or unmute a lane",
            "Sets one lane's `flag` (\"visible\": its pictures are drawn; \"muted\": its sound is silent) to `value`, in one undoable step.",
            "setTrackFlag",
        ),
        command(
            "timeline_add",
            "Add a timeline",
            "Adds a new, empty timeline cut to the project, in one undoable step. Its id is `createdId`. `timeline_read` reads the timeline showing; `timeline_select` switches which one that is.",
            "addTimeline",
        ),
        command(
            "timeline_remove",
            "Remove a timeline",
            "Removes a timeline (`timelineId`) and everything on it from the project, in one undoable step. `edit_undo` brings it back.",
            "removeTimeline",
        )
        .destroying(),
        command(
            "timeline_select",
            "Show a timeline",
            "Makes `timelineId` the timeline showing, so `timeline_read` and the next edits work on it, in one undoable step.",
            "selectTimeline",
        ),
        command(
            "timeline_rename",
            "Rename a timeline",
            "Renames a timeline (`timelineId`) to `name`, in one undoable step.",
            "renameTimeline",
        ),
        command(
            "timeline_move",
            "Reorder the timelines",
            "Moves `timelineId` to position `index` (0-based) among the project's timelines, in one undoable step.",
            "moveTimeline",
        ),
        command(
            "timeline_set_video",
            "Set a timeline's frame and rate",
            "Sets one timeline's (`timelineId`) frame and rate - `video` as `project_set_video`'s - in one undoable step, without changing which timeline shows.",
            "setTimelineVideo",
        ),
        command(
            "media_remove",
            "Remove media from the bin",
            "Takes an item (`mediaId`) out of an open project's bin. Clips showing it keep their place but have nothing to show, so remove or replace them first when that matters.",
            "removeMedia",
        )
        .destroying(),
        command(
            "media_relink",
            "Point media at another file",
            "Points a bin item (`mediaId`) at `newPath`, probed the way an import is: every clip showing it now shows the new file from the same in-point.",
            "updateMediaPath",
        ),
        command(
            "media_set_placeholder",
            "Mark media as a placeholder",
            "Marks a bin item (`mediaId`) a placeholder (`placeholder`), as a template slot before it is filled: it shows as a stand-in until `media_relink` or a fill points it at a real file.",
            "setMediaPlaceholder",
        ),
        command(
            "media_set_color_range",
            "Set a file's colour range",
            "Sets a bin item's (`mediaId`) colour range: \"limited\" (16-235) or \"full\" (0-255), or `range: null` to read it from the file again.",
            "setMediaColorRange",
        ),
        command(
            "media_set_beats",
            "Place beat markers",
            "Sets a media item's (`mediaId`) beat markers: `marks` is \"zoom\" (as many as the zoom has room for), \"every\", \"second\" (every second beat) or \"bar\" (the first of each bar), or `marks: null` to take them off. Beat-synced effects read them.",
            "setMediaBeats",
        ),
        command(
            "font_remove",
            "Remove a font",
            "Takes a font (`family`) out of an open project, in one undoable step. Titles already using it fall back to another face. Add one with `edit_apply` and an `addFont` command {family, path: the font file} - its own file `path` would collide with the project's `path` in a dedicated tool's flat arguments.",
            "removeFont",
        )
        .destroying(),
        command(
            "cover_set",
            "Choose the project cover",
            "Sets what `project_cover` writes: `cover` is {kind: \"frame\", time} (a frame that many seconds in) or {kind: \"picture\", path} (a picture file), or `cover: null` for none (a frame early in the edit is used).",
            "setCover",
        ),
        Tool {
            name: "animations_list",
            title: "List animations",
            description: "Every animation this Concat can play on a clip, so one can be built correctly without guessing names: the entrance/exit moves for `clip_motion`'s `in` and `out` (fade, slides, zooms, pop, drop, rise, spin, flip, swing, squash, roll-in, bounce-in, shake-in, expand-in, hinge-in - each with what it does), the whole-clip loops for its `loop` (pulse, heartbeat, float, wiggle, sway, jitter, spin, flicker, breathe, kenburns, glitch, shimmer, ticker), and the word-by-word caption motions. Transitions are effect packages: `effects_list` with kind \"transition\" lists those, and `transition_add` places one.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Animations,
        },
        method(
            "effects_list",
            "List effects",
            "Every effect package this build has - id, name, kind (\"effect\", \"filter\", \"audio\", \"transition\" or \"generator\"), category and each parameter's key, range, default and unit - so an effect chain, a layer or a transition can be built correctly. `kind` narrows the list.",
            "catalogue.list",
            Raw,
        )
        .reading(),
        method(
            "project_cover",
            "Write the project's cover",
            "Writes the project's cover to `output` as a PNG: the picture or frame set with `edit_apply` and a `setCover` command ({\"kind\":\"frame\",\"time\":s} or {\"kind\":\"picture\",\"path\":file}), or with none a frame early in the edit. `width` and `height` default to the timeline's.",
            "project.cover",
            Raw,
        ),
        method(
            "clips_bounds",
            "Where titles and shapes are drawn",
            "Each title's and shape's painted block in the active timeline, as the renderer measured it: `width` and `height` as fractions of the frame, and `offsetX`/`offsetY`, where the block's centre sits from the clip's position. Sizes are before the clip's scale.",
            "clips.bounds",
            Raw,
        )
        .reading(),
        method(
            "shapes_list",
            "List stickers",
            "Every card on the Stickers page, in order: its `id` and the `style` it places. Lay one with `edit_apply` and an `addShapeClip` command carrying the card's style, so it lands as the editor's own card would.",
            "shapes.list",
            Raw,
        )
        .reading(),
        method(
            "template_list",
            "List templates",
            "The template library: each template's folder, name and the slots (placeholder media ids) a project made from it must fill.",
            "template.list",
            Raw,
        )
        .reading(),
        method(
            "template_instantiate",
            "Make a project from a template",
            "Makes a project from a template - `template` (its folder), `location` and `name` as for `project_create` - with every slot filled by a file (`fills`: [{mediaId, file}]). Opens it and returns its summary.",
            "template.instantiate",
            Summary,
        ),
        method(
            "template_save",
            "Save a project as a template",
            "Packs an open project into a new template bundle named `name` in the template library, so `template_list` lists it and `template_instantiate` can make projects from it later.",
            "template.save",
            Raw,
        ),
        method(
            "export_start",
            "Start an export",
            "Starts rendering an open project's active timeline to `output` (an .mp4 path), as the window's Export does. Returns at once with a `job` id; follow it with `export_wait` or `export_status`. Optional: crf (quality, lower is better, 20 by default), preset (x264 speed, \"medium\"), width/height, rateNum/rateDen, codec (\"h264\", \"hevc\" or \"av1\"), tenBit, colorRange, hdr. One export runs at a time; another is refused as busy.",
            "export.run",
            Raw,
        ),
        method(
            "export_status",
            "Export status",
            "How an export job stands, at once: `state` (\"running\", \"done\", \"cancelled\" or \"failed\"), `stage` (\"cutout\", \"stabilize\", \"rendering\", \"mixing audio\" or \"muxing\"), frames done of total, `fraction` of the stage (0-1), and once done the file and its picture size (`width`, `height`), or the error.",
            "export.status",
            Raw,
        )
        .reading(),
        Tool {
            name: "export_wait",
            title: "Wait for an export",
            description: "Waits for an export job to end, up to `timeoutSeconds` (60 by default, 600 at most), reporting progress as it goes, and returns its status as `export_status` does. If it is still running when the time is up, call it again.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::ExportWait,
        },
        method(
            "export_cancel",
            "Cancel an export",
            "Stops a running export job at its next frame; it then ends as \"cancelled\".",
            "export.cancel",
            Raw,
        )
        .destroying(),
        method(
            "job_status",
            "Any job's status",
            "How any job stands, at once - an export's (`export_start`), a transcription's (`captions_transcribe`), a reading's (`speech_speak`), a reverse's (`clips_reverse`) or a model download's (`models_download`): `state` (\"running\", \"done\", \"cancelled\" or \"failed\"), `stage`, `fraction` (0-1) and, once done, the file it wrote (`output`) or, on failure, the `error`. `job_wait` waits instead of asking.",
            "export.status",
            Raw,
        )
        .reading(),
        Tool {
            name: "job_wait",
            title: "Wait for any job",
            description: "Waits for any job - export, transcription, reading, reverse or model download - to end, up to `timeoutSeconds` (60 by default, 600 at most), reporting progress, and returns its status as `job_status` does. If it is still running when the time is up, call it again. `export_wait` is the same wait with the export's stages spelled out.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::JobWait,
        },
        method(
            "captions_transcribe",
            "Hear a clip",
            "Starts hearing what is said in one clip (`clipId`, a video or sound clip) with a speech model that is installed (`model`, from `models_list`; `language` as a code like \"en\" when known). Returns at once with a `job` id: follow it with `job_wait`, then `captions_place` puts the words on the timeline. Nothing is placed yet, so the words can be corrected first. Needs a downloaded transcriber model (`models_download`). One transcription runs at a time.",
            "captions.transcribe",
            Raw,
        ),
        method(
            "captions_place",
            "Place heard captions",
            "Puts heard words (`segments`: [{start, end, text, words?}] in seconds into the clip's own sound, as `captions_transcribe`'s job gave them on completion) on the timeline as captions over their clip (`clipId`), each a title where it was said, in one undo step. `placement` \"top\", \"middle\" or \"bottom\" (the words' place), `size` \"small\", \"medium\" or \"large\", and `style` a caption style's id from `captions_styles` (\"concat.classic\" when absent) choose how they look.",
            "captions.place",
            Summary,
        ),
        method(
            "captions_styles",
            "List caption styles",
            "Every caption style, built-in ones first and then installed ones: each art's id, name, layout (characters and lines a screen holds, seconds a screen stays up), its look at medium size (font, colour, outline, plate, its words' looks), its motion (how the spoken word comes in) and a card picturing it. `language` names them; `captions_place`'s `style` takes an id from here.",
            "captions.styles",
            Raw,
        )
        .reading(),
        method(
            "captions_import",
            "Import subtitles",
            "Puts a SubRip (`.srt`) file's subtitles (`file`) on the timeline as captions where the file times them, in one undo step, as the window's Import subtitles does. `placement` \"top\", \"middle\" or \"bottom\" and `size` \"small\", \"medium\" or \"large\" choose where and how big.",
            "captions.import",
            Summary,
        ),
        method(
            "captions_list",
            "List captions",
            "Every caption on the caption lanes of the showing timeline, in time order: its id, lane, start and end in seconds, its words (each word's text, the seconds it is said where known, and whether it is a keyword) and the clip it was heard in, if any. `laneId` narrows it to one caption lane.",
            "captions.list",
            Raw,
        )
        .reading(),
        method(
            "captions_edit",
            "Edit captions",
            "Applies a list of caption edits (`edits`) in order as one undo step: {op: \"setText\", id, text} (new words), {op: \"split\", id, atWord} (cut before a word), {op: \"merge\", id} (join with the next), {op: \"shift\", ids, seconds} (move along their lanes), {op: \"setKeyword\", id, word, on}, {op: \"replace\", find, with, matchCase?, wholeWord?, laneId?} (find and replace; the reply's `replaced` counts the places) and {op: \"delete\", ids}. Words are counted from zero as `captions_list` lists them.",
            "captions.edit",
            Summary,
        ),
        method(
            "captions_cancel",
            "Cancel a transcription",
            "Stops the running transcription (`job`, from `captions_transcribe`); it then ends as cancelled. Its partial words are not placed.",
            "captions.cancel",
            Raw,
        )
        .destroying(),
        method(
            "models_list",
            "List speech models",
            "Every speech model on offer - the transcribers that hear speech for captions and the ones that read text aloud - with whether each is downloaded and ready, and the voices the reading models read with (id, name, family). `captions_transcribe`'s `model` and `speech_speak`'s `model`/`voice` come from here.",
            "models.list",
            Raw,
        )
        .reading(),
        method(
            "models_download",
            "Download a speech model",
            "Downloads one model (`kind`: \"transcriber\" or \"speech\"; `id` from `models_list`), as a job: returns at once with a `job` id, follow it with `job_wait`. One download of each kind runs at a time, and a model already downloaded is refused.",
            "models.download",
            Raw,
        ),
        method(
            "models_delete",
            "Delete a speech model",
            "Removes a downloaded model (`kind`: \"transcriber\" or \"speech\"; `id`), unless it is in use by a running job.",
            "models.delete",
            Raw,
        )
        .destroying(),
        method(
            "speech_speak",
            "Read text aloud",
            "Reads `text` aloud into a sound file in the project's folder, as a job: returns at once with a `job` id and follow it with `job_wait`; the finished status's `output` is the file. `model` and `voice` come from `models_list`, `speed` (1.0 the voice's own) sets the rate. Nothing is placed: import the file with `media_import` and place it with `clip_add`. Needs a downloaded speech model.",
            "speech.speak",
            Raw,
        ),
        method(
            "speech_cancel",
            "Cancel a reading",
            "Stops the running reading (`job`, from `speech_speak`); it then ends as cancelled and no file is finished.",
            "speech.cancel",
            Raw,
        )
        .destroying(),
        method(
            "clips_freeze",
            "Freeze a frame in place",
            "Holds the picture a video or image clip (`clipId`) shows at `time` seconds (strictly inside the clip) for `duration` seconds (1 s when absent): the clip is split there, the still laid between its halves, and the rest of its lane moved on by the hold. One undo step; the hold is the clip on that lane starting at `time`. (The `freezeFrame` edit command does the same via `edit_apply`.)",
            "clips.freeze",
            Summary,
        ),
        method(
            "clips_replace",
            "Point a clip at another file",
            "Points a clip (`clipId`) at another file (`file`), probed the way an import is: the clip keeps its place, length, effects and look, and shows the new file from the same in-point (or its start, when the new file is shorter than that). One undo step.",
            "clips.replace",
            Summary,
        ),
        method(
            "clips_reverse",
            "Reverse a clip's span",
            "Writes the span a video or sound clip (`clipId`) shows of its file backwards into the project's cache, as a job: returns at once with a `job` id, follow it with `job_wait`; the finished status's `output` is the reversed copy. The clip is not touched yet: `clips_use_reversed` points it at the copy. The imported file is never changed, and a span written before is found again. One reverse runs at a time.",
            "clips.reverse",
            Raw,
        ),
        method(
            "clips_use_reversed",
            "Use the reversed copy",
            "Points a clip (`clipId`) at the reversed copy `clips_reverse` wrote (`file`, with `sourceStart` the in-point the copy was written from and `covered` the seconds it covers, as the job's status gave them): its in-point at the copy's start, in one undo step. Refused when the clip has moved on its file since the reverse began; ask `clips_reverse` again then.",
            "clips.useReversed",
            Summary,
        ),
        method(
            "reverse_cancel",
            "Cancel a reverse",
            "Stops the running reverse (`job`, from `clips_reverse`); it then ends as cancelled.",
            "reverse.cancel",
            Raw,
        )
        .destroying(),
        method(
            "media_filmstrip",
            "A strip of pictures from a video",
            "A strip of `count` pictures (1-60) from a video file (`file`), side by side at `height` pixels (16-240), evenly across `from`..`to` seconds of it (the whole file when absent): what a clip's body on a timeline is tiled with. Returned as one picture; a tile that will not decode takes its nearest neighbour's.",
            "media.filmstrip",
            Raw,
        )
        .reading(),
        method(
            "media_peaks",
            "A file's loudness outline",
            "The loudness outline of a file's sound (`file`): the lowest and highest sample in each slice, `perSecond` slices a second (1 to the file's own resolution, 20 when absent), for waveform drawing. `stream` picks a sound stream by index (the first when absent); `path` names an open project whose cache keeps the outline.",
            "media.peaks",
            Raw,
        )
        .reading(),
        Tool {
            name: "media_silence_ranges",
            title: "Find a file's silences",
            description: "Where a media file's sound is silent: reads its loudness outline (`media_peaks` underneath) and returns the ranges whose level stays at or below `threshold` (0-1 of full scale, 0.02 when absent) for at least `minSilence` seconds (0.4 when absent), as {start, end} seconds in file time. `file` is a video or audio file; `perSecond` slices a second (20 when absent) and `stream` picks a sound stream. This is the detection half of silence/filler cleanup: split the speech clip at the ranges' boundaries and remove the silent parts with `clips_split` + `clips_remove` (ripple) to tighten pauses.",
            read_only: true,
            destructive: false,
            idempotent: true,
            action: Action::Silences,
        },
        Tool {
            name: "preview_frame",
            title: "Preview a frame",
            description: "Renders the true composited frame at `time` seconds on an open project's timeline and returns it as an image to look at - titles, effects and transforms included. Without `width` and `height` it fits within 1280 pixels; give both for another size (8192 at most). With `output` (a .png path) it is written there instead, replacing any file already at that path.",
            // Not read-only: with `output` it writes a file, over one that
            // is there. A client that trusts the hint to skip asking would
            // let an agent overwrite anything under home.
            read_only: false,
            destructive: true,
            idempotent: true,
            action: Action::PreviewFrame,
        },
    ]
}

/// What a tool call came to: MCP content, and whether it is an error the
/// agent should read and correct.
pub struct Outcome {
    /// The content blocks.
    pub content: Vec<Value>,
    /// The same result as JSON, for a client that reads it structured.
    pub structured: Option<Value>,
    /// A tool execution error.
    pub is_error: bool,
}

impl Outcome {
    fn json(value: Value) -> Outcome {
        let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
        Outcome {
            content: vec![json!({ "type": "text", "text": text })],
            structured: value.is_object().then_some(value),
            is_error: false,
        }
    }

    fn error(error: &ApiError) -> Outcome {
        let code = serde_json::to_value(error.code)
            .ok()
            .and_then(|code| code.as_str().map(str::to_owned))
            .unwrap_or_default();
        Outcome {
            content: vec![
                json!({ "type": "text", "text": format!("{} (code: {code})", error.message) }),
            ],
            structured: Some(json!({ "error": { "code": code, "message": error.message } })),
            is_error: true,
        }
    }
}

/// What a call may use besides its arguments.
pub struct Context<'a> {
    /// Where requests go.
    pub backend: &'a mut dyn Backend,
    /// Set when the client cancels the call.
    pub cancelled: &'a AtomicBool,
    /// Reports progress, when the client asked for it: done so far, out
    /// of a total, and a sentence.
    pub progress: Option<&'a dyn Fn(f64, f64, String)>,
}

/// The tools with their schemas, made once.
pub struct Toolbox {
    tools: Vec<(Tool, Value)>,
    schemas: Schemas,
}

impl Toolbox {
    /// Every tool in [`catalogue`], with the schema the API gives it.
    /// Panics on a tool whose method or command the API does not have: a
    /// test builds this, so the panic is a failed build, not a user's.
    pub fn new() -> Toolbox {
        let schemas = Schemas::generate();
        let tools = catalogue()
            .into_iter()
            .map(|tool| {
                let schema = input_schema(&schemas, &tool)
                    .unwrap_or_else(|| panic!("the API has nothing for the {} tool", tool.name));
                (tool, schema)
            })
            .collect();
        Toolbox { tools, schemas }
    }

    /// `tools/list`'s list.
    pub fn list(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|(tool, schema)| {
                json!({
                    "name": tool.name,
                    "title": tool.title,
                    "description": tool.description,
                    "inputSchema": schema,
                    "annotations": {
                        "title": tool.title,
                        "readOnlyHint": tool.read_only,
                        "destructiveHint": tool.destructive,
                        "idempotentHint": tool.idempotent,
                        "openWorldHint": false,
                    },
                })
            })
            .collect()
    }

    /// The tool called `name`, with its schema.
    pub fn find(&self, name: &str) -> Option<&(Tool, Value)> {
        self.tools.iter().find(|(tool, _)| tool.name == name)
    }

    /// The schemas tools are cut from.
    pub fn schemas(&self) -> &Schemas {
        &self.schemas
    }

    /// Runs the tool `name`; `None` when there is no such tool.
    pub fn call(&self, name: &str, arguments: Value, context: Context<'_>) -> Option<Outcome> {
        let (tool, _) = self.find(name)?;
        let arguments = match arguments {
            Value::Null => Value::Object(Map::new()),
            other => other,
        };
        Some(match run(tool, arguments, context) {
            Ok(outcome) => outcome,
            Err(error) => Outcome::error(&error),
        })
    }
}

impl Default for Toolbox {
    fn default() -> Self {
        Toolbox::new()
    }
}

/// The schema a tool's arguments follow.
fn input_schema(schemas: &Schemas, tool: &Tool) -> Option<Value> {
    match tool.action {
        Action::Method { method, .. } => schemas.method(method),
        Action::Command { op } => schemas.command(op),
        Action::Version => schemas.method("version"),
        Action::TimelineRead => schemas.method("project.get"),
        Action::ExportWait | Action::JobWait => {
            let mut schema = schemas.method("export.status")?;
            schema["properties"]["timeoutSeconds"] = json!({
                "type": "number",
                "minimum": 0,
                "maximum": WAIT_LONGEST,
                "default": WAIT_DEFAULT,
                "description": "How long to wait, in seconds.",
            });
            Some(schema)
        }
        Action::PreviewFrame => schemas.method("preview.frame"),
        Action::Animations => Some(json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        })),
        Action::Silences => Some(json!({
            "type": "object",
            "properties": {
                "file": { "type": "string", "description": "The video or audio file to listen to." },
                "threshold": { "type": "number", "minimum": 0.0, "maximum": 1.0, "default": 0.02,
                    "description": "At or below this fraction of full scale a slice counts as silent." },
                "minSilence": { "type": "number", "minimum": 0.0, "default": 0.4,
                    "description": "Shortest silence kept, in seconds." },
                "perSecond": { "type": "number", "minimum": 1.0, "default": 20,
                    "description": "Loudness slices a second, as media_peaks." },
                "stream": { "type": "integer", "minimum": 0,
                    "description": "Which of its sound streams, by index; the first when absent." },
            },
            "required": ["file"],
        })),
        Action::Mask => patch_schema(
            schemas,
            "masks",
            "The masks, top first; empty takes them all off.",
        ),
        Action::Motion => patch_schema(
            schemas,
            "motion",
            "The clip's entrance (`in`), exit (`out`) and loop animations; null takes them all off.",
        ),
        Action::Captions => {
            let path = schemas
                .method("project.get")?
                .pointer("/properties/path")?
                .clone();
            let mut style = schemas.def("TextStyle")?;
            style["description"] = json!(
                "The look every caption shares, as a title's style; only the fields that differ from the default are needed. Its content is replaced by each caption's text."
            );
            Some(json!({
                "type": "object",
                "properties": {
                    "path": path,
                    "captions": {
                        "type": "array",
                        "minItems": 1,
                        "description": "The captions, each shown from start to end.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "start": { "type": "number", "minimum": 0, "description": "When it appears, in seconds on the timeline." },
                                "end": { "type": "number", "minimum": 0, "description": "When it goes, in seconds on the timeline; after start." },
                                "text": { "type": "string", "description": "The words. A newline breaks the line." },
                            },
                            "required": ["start", "end", "text"],
                        },
                    },
                    "style": style,
                    "offsetY": {
                        "type": "number",
                        "default": 0.35,
                        "minimum": -3,
                        "maximum": 3,
                        "description": "Vertical placement as a fraction of frame height from the centre, positive down.",
                    },
                },
                "required": ["path", "captions"],
            }))
        }
    }
}

/// The schema of `updateClip` narrowed to one patch field (`masks`,
/// `motion`), with `path` and `clipId` beside it.
fn patch_schema(schemas: &Schemas, field: &str, description: &str) -> Option<Value> {
    let update = schemas.command("updateClip")?;
    let mut property = update
        .pointer(&format!("/properties/patch/properties/{field}"))?
        .clone();
    property["description"] = json!(description);
    Some(json!({
        "type": "object",
        "properties": {
            "path": update.pointer("/properties/path")?.clone(),
            "clipId": update.pointer("/properties/clipId")?.clone(),
            field: property,
        },
        "required": ["path", "clipId", field],
    }))
}

/// A request from a method's arguments.
fn request(method: &str, mut arguments: Value) -> Result<Request, ApiError> {
    let Some(fields) = arguments.as_object_mut() else {
        return Err(ApiError::invalid("the arguments are an object"));
    };
    fields.insert("method".to_owned(), json!(method));
    serde_json::from_value(arguments)
        .map_err(|error| ApiError::invalid(format!("invalid arguments: {error}")))
}

/// `edit.apply` of one command, from the command's arguments and the
/// project's `path` beside them.
fn edit(op: &str, mut arguments: Value) -> Result<Request, ApiError> {
    let Some(fields) = arguments.as_object_mut() else {
        return Err(ApiError::invalid("the arguments are an object"));
    };
    let path = fields
        .remove("path")
        .ok_or_else(|| ApiError::invalid("invalid arguments: missing field `path`"))?;
    fields.insert("op".to_owned(), json!(op));
    request("edit.apply", json!({ "path": path, "command": arguments }))
}

fn run(tool: &Tool, arguments: Value, context: Context<'_>) -> Result<Outcome, ApiError> {
    let backend = context.backend;
    match tool.action {
        Action::Method { method, reply } => {
            let result = backend.call(request(method, arguments)?)?;
            Ok(Outcome::json(match reply {
                Reply::Raw => result,
                Reply::Summary => summary::view(&result),
            }))
        }
        Action::Command { op } => {
            let result = backend.call(edit(op, arguments)?)?;
            Ok(Outcome::json(summary::view(&result)))
        }
        Action::Version => {
            let mut result = backend.call(request("version", arguments)?)?;
            result["mcp"] = backend.describe();
            Ok(Outcome::json(result))
        }
        Action::TimelineRead => {
            let result = backend.call(request("project.get", arguments)?)?;
            Ok(Outcome::json(summary::view(&result)))
        }
        Action::Captions => {
            let result = backend.call(captions(arguments)?)?;
            Ok(Outcome::json(summary::view(&result)))
        }
        Action::ExportWait => export_wait(arguments, backend, context.cancelled, context.progress),
        Action::JobWait => job_wait(arguments, backend, context.cancelled, context.progress),
        Action::Silences => silences(arguments, backend),
        Action::PreviewFrame => preview(arguments, backend),
        Action::Animations => Ok(Outcome::json(animations())),
        Action::Mask => {
            let result = backend.call(mask(arguments)?)?;
            Ok(Outcome::json(summary::view(&result)))
        }
        Action::Motion => {
            let result = backend.call(motion(arguments)?)?;
            Ok(Outcome::json(summary::view(&result)))
        }
    }
}

/// Every animation name the engine plays, read from its own lists so
/// this cannot drift from what a clip can do: the entrance/exit moves
/// and the whole-clip loops, with the word motions captions use.
fn animations() -> Value {
    use concat_core::motion::{Cycle, Move};
    json!({
        "inOut": Move::ALL.iter().map(|kind| kind.name()).collect::<Vec<_>>(),
        "loops": Cycle::ALL.iter().map(|kind| kind.name()).collect::<Vec<_>>(),
        "wordMotions": ["pop", "bounce", "rise", "fade"],
        "note": "Set a clip's with clip_motion: {in: {kind, seconds}, out: {kind, seconds}, loop: {kind, seconds, amount}}. Transitions are effect packages (effects_list with kind \"transition\"), placed with transition_add or as a clip's transitionIn.",
    })
}

/// `clip_masks`: a clip patch with only its masks.
fn mask(arguments: Value) -> Result<Request, ApiError> {
    patch_only(arguments, "masks")
}

/// `clip_motion`: a clip patch with only its motion.
fn motion(arguments: Value) -> Result<Request, ApiError> {
    patch_only(arguments, "motion")
}

/// `updateClip` with only the one patch `field` (`masks`, `motion`):
/// the tool's arguments are the project's `path`, the `clipId` and
/// that field's value.
fn patch_only(mut arguments: Value, field: &str) -> Result<Request, ApiError> {
    let invalid = |why: &str| ApiError::invalid(format!("invalid arguments: {why}"));
    let fields = arguments
        .as_object_mut()
        .ok_or_else(|| invalid("the arguments are an object"))?;
    let path = fields
        .remove("path")
        .ok_or_else(|| invalid("missing field `path`"))?;
    let clip = fields
        .remove("clipId")
        .ok_or_else(|| invalid("missing field `clipId`"))?;
    let value = fields
        .remove(field)
        .ok_or_else(|| invalid(&format!("missing field `{field}`")))?;
    if let Some(unknown) = fields.keys().next() {
        return Err(invalid(&format!("unknown field `{unknown}`")));
    }
    edit(
        "updateClip",
        json!({ "path": path, "clipId": clip, "patch": { field: value } }),
    )
}

/// `media_silence_ranges`: `media.peaks` read as silent ranges. The
/// peaks request is the tool's arguments minus `threshold` and
/// `minSilence`, which are this tool's own reading of the outline.
fn silences(arguments: Value, backend: &mut dyn Backend) -> Result<Outcome, ApiError> {
    let (request, threshold, min_silence) = silences_request(arguments)?;
    let peaks = backend.call(request)?;
    let number = |key: &str| peaks.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let per_second = {
        let v = number("perSecond");
        if v > 0.0 { v } else { 20.0 }
    };
    let slice = |key: &str| -> Vec<f64> {
        peaks
            .get(key)
            .and_then(Value::as_array)
            .map(|values| values.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect())
            .unwrap_or_default()
    };
    let ranges = silence_ranges(
        &slice("min"),
        &slice("max"),
        per_second,
        threshold,
        min_silence,
    );
    let round3 = |v: f64| (v * 1000.0).round() / 1000.0;
    Ok(Outcome::json(json!({
        "ranges": ranges
            .iter()
            .map(|(a, b)| json!({ "start": round3(*a), "end": round3(*b) }))
            .collect::<Vec<_>>(),
        "threshold": threshold,
        "minSilence": min_silence,
        "perSecond": per_second,
    })))
}

/// A silences call split into the peaks request and its own knobs.
fn silences_request(mut arguments: Value) -> Result<(Request, f64, f64), ApiError> {
    let invalid = |why: &str| ApiError::invalid(format!("invalid arguments: {why}"));
    let fields = arguments
        .as_object_mut()
        .ok_or_else(|| invalid("the arguments are an object"))?;
    let number =
        |fields: &mut Map<String, Value>, key: &str, default: f64| -> Result<f64, ApiError> {
            match fields.remove(key) {
                None | Some(Value::Null) => Ok(default),
                Some(value) => value
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| invalid(&format!("`{key}` is a number"))),
            }
        };
    let threshold = number(fields, "threshold", 0.02)?;
    if !(0.0..=1.0).contains(&threshold) {
        return Err(invalid("`threshold` is between 0 and 1"));
    }
    let min_silence = number(fields, "minSilence", 0.4)?;
    if min_silence < 0.0 {
        return Err(invalid("`minSilence` is not negative"));
    }
    Ok((request("media.peaks", arguments)?, threshold, min_silence))
}

/// Silent ranges in seconds from a loudness outline: a slice is
/// silent when neither edge reaches `threshold` of full scale, and a
/// run shorter than `min_silence` is a breath, not a silence.
fn silence_ranges(
    mins: &[f64],
    maxs: &[f64],
    per_second: f64,
    threshold: f64,
    min_silence: f64,
) -> Vec<(f64, f64)> {
    if per_second.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return Vec::new();
    }
    let n = mins.len().min(maxs.len());
    let mut ranges = Vec::new();
    let mut start: Option<usize> = None;
    for i in 0..=n {
        let silent = i < n && mins[i].abs().max(maxs[i].abs()) <= threshold;
        match (start, silent) {
            (None, true) => start = Some(i),
            (Some(begin), false) => {
                let seconds = (i - begin) as f64 / per_second;
                if seconds >= min_silence {
                    ranges.push((begin as f64 / per_second, i as f64 / per_second));
                }
                start = None;
            }
            _ => {}
        }
    }
    ranges
}

/// `captions_add`: one `placeCaptions`, on a caption lane of their own.
fn captions(mut arguments: Value) -> Result<Request, ApiError> {
    let invalid = |why: &str| ApiError::invalid(format!("invalid arguments: {why}"));
    let fields = arguments
        .as_object_mut()
        .ok_or_else(|| invalid("the arguments are an object"))?;
    let path = fields
        .remove("path")
        .ok_or_else(|| invalid("missing field `path`"))?;
    let captions = match fields.remove("captions") {
        Some(Value::Array(captions)) if !captions.is_empty() => captions,
        _ => return Err(invalid("`captions` is a list of {start, end, text}")),
    };
    let offset = match fields.remove("offsetY") {
        None | Some(Value::Null) => 0.35,
        Some(value) => value
            .as_f64()
            .ok_or_else(|| invalid("`offsetY` is a number"))?,
    };
    let style = match fields.remove("style") {
        None | Some(Value::Null) => json!({
            "fontFamily": "Hanken Grotesk",
            "fontSize": 0.04,
            "fontWeight": 600,
        }),
        // Some words' looks are about one title's words, not every
        // caption's, so a style's runs do not carry over.
        Some(Value::Object(mut style)) => {
            style.remove("runs");
            Value::Object(style)
        }
        Some(_) => return Err(invalid("`style` is an object")),
    };
    if let Some(unknown) = fields.keys().next() {
        return Err(invalid(&format!("unknown field `{unknown}`")));
    }
    let mut cues = Vec::with_capacity(captions.len());
    for (index, caption) in captions.iter().enumerate() {
        let number = |key: &str| caption.get(key).and_then(Value::as_f64);
        let (Some(start), Some(end), Some(text)) = (
            number("start"),
            number("end"),
            caption.get("text").and_then(Value::as_str),
        ) else {
            return Err(invalid(&format!(
                "caption {index} needs a start, an end and a text"
            )));
        };
        if !(start >= 0.0 && end > start) {
            return Err(invalid(&format!(
                "caption {index} ends at {end} s, not after its start at {start} s"
            )));
        }
        cues.push(json!({ "start": start, "duration": end - start, "text": text }));
    }
    let mut style = style;
    style["content"] = json!("");
    request(
        "edit.apply",
        json!({
            "path": path,
            "command": {
                "op": "placeCaptions",
                "trackId": null,
                "look": { "style": style, "offsetY": offset },
                "cues": cues,
            },
        }),
    )
}

/// `export_wait`: the job's status once it has ended, or when the time is
/// up, with progress reported on the way.
fn export_wait(
    mut arguments: Value,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<Outcome, ApiError> {
    let timeout = match arguments
        .as_object_mut()
        .and_then(|fields| fields.remove("timeoutSeconds"))
    {
        None | Some(Value::Null) => WAIT_DEFAULT,
        Some(value) => value
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .ok_or_else(|| {
                ApiError::invalid("invalid arguments: `timeoutSeconds` is a number of seconds")
            })?
            .min(WAIT_LONGEST),
    };
    let status = request("export.status", arguments)?;
    let until = Instant::now() + Duration::from_secs_f64(timeout);
    let mut reported = -1.0_f64;
    loop {
        let mut current = backend.call(status.clone())?;
        let running = current["state"] == "running";
        if let Some(progress) = progress {
            let stage = current["stage"].as_str().unwrap_or_default();
            let place = stage_place(stage) as f64;
            let fraction = current["fraction"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
            let overall = if running {
                ((place + fraction) / STAGES as f64 * 100.0).min(99.9)
            } else {
                100.0
            };
            // A progress value must rise; a stage that starts over at 0
            // says nothing new until it passes where the last one was.
            if overall > reported {
                reported = overall;
                let frames = match (current["frame"].as_i64(), current["total"].as_i64()) {
                    (Some(frame), Some(total)) if total > 0 => format!(" {frame}/{total}"),
                    _ => String::new(),
                };
                let state = current["state"].as_str().unwrap_or_default();
                progress(
                    (overall * 10.0).round() / 10.0,
                    100.0,
                    format!("{state} {stage}{frames}").trim().to_owned(),
                );
            }
        }
        if !running {
            return Ok(Outcome::json(current));
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err(ApiError::new(
                ErrorCode::Cancelled,
                "stopped waiting; the export goes on",
            ));
        }
        if Instant::now() >= until {
            current["note"] = json!("still running: call export_wait again, or export_status");
            return Ok(Outcome::json(current));
        }
        std::thread::sleep(POLL);
    }
}

/// `job_wait`: any job's status once it has ended, or when the time is
/// up, with progress reported on the way. The job book behind
/// `export.status` remembers every job kind's state and fraction, so
/// one poll serves exports, transcriptions, readings, reverses and
/// downloads alike; only the export's stages are spelled out, and
/// `export_wait` says those.
fn job_wait(
    mut arguments: Value,
    backend: &mut dyn Backend,
    cancelled: &AtomicBool,
    progress: Option<&dyn Fn(f64, f64, String)>,
) -> Result<Outcome, ApiError> {
    let timeout = match arguments
        .as_object_mut()
        .and_then(|fields| fields.remove("timeoutSeconds"))
    {
        None | Some(Value::Null) => WAIT_DEFAULT,
        Some(value) => value
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .ok_or_else(|| {
                ApiError::invalid("invalid arguments: `timeoutSeconds` is a number of seconds")
            })?
            .min(WAIT_LONGEST),
    };
    let status = request("export.status", arguments)?;
    let until = Instant::now() + Duration::from_secs_f64(timeout);
    let mut reported = -1.0_f64;
    loop {
        let mut current = backend.call(status.clone())?;
        let running = current["state"] == "running";
        if let Some(progress) = progress {
            let fraction = current["fraction"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
            let overall = if running {
                (fraction * 100.0).min(99.9)
            } else {
                100.0
            };
            if overall > reported {
                reported = overall;
                let stage = current["stage"].as_str().unwrap_or_default();
                let state = current["state"].as_str().unwrap_or_default();
                progress(
                    (overall * 10.0).round() / 10.0,
                    100.0,
                    format!("{state} {stage}").trim().to_owned(),
                );
            }
        }
        if !running {
            return Ok(Outcome::json(current));
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err(ApiError::new(
                ErrorCode::Cancelled,
                "stopped waiting; the job goes on",
            ));
        }
        if Instant::now() >= until {
            current["note"] = json!("still running: call job_wait again, or job_status");
            return Ok(Outcome::json(current));
        }
        std::thread::sleep(POLL);
    }
}

/// `preview_frame`: the picture as an image, or the file written.
fn preview(mut arguments: Value, backend: &mut dyn Backend) -> Result<Outcome, ApiError> {
    let wants_file = arguments
        .get("output")
        .is_some_and(|output| !output.is_null());
    let sized = ["width", "height"]
        .iter()
        .all(|key| arguments.get(*key).is_some_and(|value| !value.is_null()));
    if !wants_file && !sized {
        // The timeline's own frame, fitted within PREVIEW_SIDE.
        let path = arguments.get("path").cloned().unwrap_or(Value::Null);
        let view = backend.call(request("project.get", json!({ "path": path }))?)?;
        let width = view
            .pointer("/settings/width")
            .and_then(Value::as_f64)
            .unwrap_or(1920.0);
        let height = view
            .pointer("/settings/height")
            .and_then(Value::as_f64)
            .unwrap_or(1080.0);
        let scale = (PREVIEW_SIDE / width.max(height)).min(1.0);
        if let Some(fields) = arguments.as_object_mut() {
            fields.insert(
                "width".to_owned(),
                json!(((width * scale).round() as u32).max(1)),
            );
            fields.insert(
                "height".to_owned(),
                json!(((height * scale).round() as u32).max(1)),
            );
        }
    }
    let time = arguments.get("time").cloned().unwrap_or(Value::Null);
    let result = backend.call(request("preview.frame", arguments)?)?;
    let Some(png) = result.get("png").and_then(Value::as_str) else {
        return Ok(Outcome::json(result));
    };
    Ok(Outcome {
        content: vec![
            json!({ "type": "image", "data": png, "mimeType": "image/png" }),
            json!({
                "type": "text",
                "text": format!("The frame at {time} s, {}×{}.", result["width"], result["height"]),
            }),
        ],
        structured: Some(
            json!({ "width": result["width"], "height": result["height"], "time": time }),
        ),
        is_error: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::check;

    /// One call each tool may take, as an agent would write it.
    fn samples() -> Vec<(&'static str, Value)> {
        vec![
            ("concat_version", json!({})),
            ("project_list", json!({})),
            (
                "project_create",
                json!({ "location": "/tmp", "name": "Cut", "video": { "width": 1080, "height": 1920, "rateNum": 30, "rateDen": 1 } }),
            ),
            ("project_open", json!({ "path": "/tmp/Cut" })),
            ("project_save", json!({ "path": "/tmp/Cut" })),
            ("project_close", json!({ "path": "/tmp/Cut", "save": true })),
            ("timeline_read", json!({ "path": "/tmp/Cut" })),
            ("project_get", json!({ "path": "/tmp/Cut" })),
            (
                "project_set_video",
                json!({ "path": "/tmp/Cut", "video": { "width": 1920, "height": 1080, "rateNum": 30000, "rateDen": 1001 } }),
            ),
            ("media_probe", json!({ "path": "/tmp/a.mp4" })),
            (
                "media_import",
                json!({ "path": "/tmp/Cut", "file": "/tmp/a.mp4" }),
            ),
            (
                "edit_apply",
                json!({ "path": "/tmp/Cut", "command": { "op": "addTrack" } }),
            ),
            ("edit_undo", json!({ "path": "/tmp/Cut" })),
            ("edit_redo", json!({ "path": "/tmp/Cut" })),
            (
                "clip_add",
                json!({ "path": "/tmp/Cut", "mediaId": "m1", "trackId": "t1", "start": 2.5 }),
            ),
            (
                "clip_trim",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "edge": "end", "delta": -1.0, "ripple": true }),
            ),
            (
                "clips_split",
                json!({ "path": "/tmp/Cut", "clipIds": ["c1"], "time": 3.0 }),
            ),
            (
                "clips_move",
                json!({ "path": "/tmp/Cut", "moves": [{ "clipId": "c1", "start": 0.0, "trackId": "t2" }] }),
            ),
            (
                "clips_move_to_new_lane",
                json!({ "path": "/tmp/Cut", "moves": [{ "clipId": "c1", "start": 2.0 }], "bottom": true }),
            ),
            (
                "clips_remove",
                json!({ "path": "/tmp/Cut", "clipIds": ["c1"], "ripple": false }),
            ),
            (
                "clip_update",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "patch": { "volume": 0.5, "crop": null, "transitionIn": { "id": "cross-fade", "duration": 0.5 }, "videoEffects": [{ "id": "concat.warm", "params": { "amount": 0.4 } }] } }),
            ),
            (
                "clip_transform",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "scale": 1.2, "rotation": 15.0 }),
            ),
            (
                "clip_speed",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "speed": 0.5 }),
            ),
            (
                "title_add",
                json!({ "path": "/tmp/Cut", "start": 1.0, "duration": 3.0, "above": true, "style": { "content": "Hello", "fontSize": 0.08, "align": "left" }, "offsetY": -0.3 }),
            ),
            (
                "title_style_words",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "start": 0, "end": 4, "patch": { "color": "#ffd400", "fontWeight": 800 } }),
            ),
            (
                "title_clear_word_styles",
                json!({ "path": "/tmp/Cut", "clipId": "c1" }),
            ),
            (
                "captions_add",
                json!({ "path": "/tmp/Cut", "captions": [{ "start": 0.0, "end": 1.5, "text": "Hi" }], "style": { "color": "#ffff00" }, "offsetY": 0.3 }),
            ),
            (
                "keyframe_set",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "property": "scale", "at": 0.0, "value": 1.0, "ease": [0.42, 0.0, 0.58, 1.0] }),
            ),
            (
                "keyframe_clear",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "property": "opacity", "at": 1.0 }),
            ),
            (
                "effect_layer_add",
                json!({ "path": "/tmp/Cut", "start": 0.0, "duration": 2.0, "effectId": "concat.warm", "name": "Warm", "trackId": null }),
            ),
            (
                "effect_key_set",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "entry": 0, "key": "amount", "at": 0.5, "value": 0.8 }),
            ),
            ("track_add", json!({ "path": "/tmp/Cut", "bottom": false })),
            (
                "clips_add_sequence",
                json!({ "path": "/tmp/Cut", "mediaIds": ["m1", "m2"], "start": 0.0 }),
            ),
            (
                "clip_masks",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "masks": [{ "id": "heart", "source": { "kind": "shape", "shape": "heart", "width": 0.5, "height": 0.5 }, "mode": "add", "feather": 0.1, "invert": true }] }),
            ),
            (
                "mask_key_set",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "maskId": "heart", "number": "feather", "at": 0.5, "value": 0.3 }),
            ),
            (
                "clip_stabilize",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "stabilize": { "smoothness": 0.7, "maxZoom": 1.2, "tripod": false } }),
            ),
            (
                "clip_frame",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "framing": "fill" }),
            ),
            (
                "timeline_background",
                json!({ "path": "/tmp/Cut", "timelineId": "tl1", "background": { "kind": "blur", "amount": 0.5 } }),
            ),
            (
                "timeline_linkage",
                json!({ "path": "/tmp/Cut", "timelineId": "tl1", "on": false }),
            ),
            ("effects_list", json!({ "kind": "transition" })),
            ("template_list", json!({})),
            ("shapes_list", json!({})),
            ("clips_bounds", json!({ "path": "/tmp/Cut" })),
            (
                "project_cover",
                json!({ "path": "/tmp/Cut", "output": "/tmp/cover.png", "width": 270, "height": 480 }),
            ),
            (
                "template_instantiate",
                json!({ "template": "/t", "location": "/tmp", "name": "From", "fills": [{ "mediaId": "m1", "file": "/tmp/a.mp4" }] }),
            ),
            (
                "export_start",
                json!({ "path": "/tmp/Cut", "output": "/tmp/cut.mp4", "crf": 23, "codec": "h264" }),
            ),
            ("export_status", json!({ "job": "j1" })),
            ("export_wait", json!({ "job": "j1", "timeoutSeconds": 5 })),
            ("export_cancel", json!({ "job": "j1" })),
            (
                "preview_frame",
                json!({ "path": "/tmp/Cut", "time": 1.5, "width": 320, "height": 180 }),
            ),
            (
                "clip_motion",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "motion": { "in": { "kind": "pop", "seconds": 0.4 }, "out": { "kind": "fade", "seconds": 0.3 }, "loop": { "kind": "pulse", "seconds": 2.0, "amount": 1.0 } } }),
            ),
            (
                "clip_cutout",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "cutout": { "mode": "auto", "subject": "person", "feather": 0.02, "strokes": [] } }),
            ),
            (
                "cutout_stroke_add",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "stroke": { "tool": "smartBrush", "size": 0.05, "points": [[0.5, 0.5], [0.6, 0.5]] } }),
            ),
            (
                "clip_voice",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "voice": { "kind": "speech", "voice": 1.2, "background": 0.3 } }),
            ),
            (
                "clip_speed_curve",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "curve": [{ "at": 0.0, "speed": 0.5 }, { "at": 1.0, "speed": 2.0 }], "ripple": false }),
            ),
            (
                "clip_enhance",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "on": true }),
            ),
            (
                "clip_detach_audio",
                json!({ "path": "/tmp/Cut", "clipId": "c1" }),
            ),
            (
                "clip_reattach_audio",
                json!({ "path": "/tmp/Cut", "clipId": "c1" }),
            ),
            (
                "clips_duplicate",
                json!({ "path": "/tmp/Cut", "clipIds": ["c1"] }),
            ),
            (
                "clips_merge",
                json!({ "path": "/tmp/Cut", "clipIds": ["c1", "c2"] }),
            ),
            (
                "shape_add",
                json!({ "path": "/tmp/Cut", "start": 1.0, "duration": 3.0, "name": "Star", "above": true }),
            ),
            (
                "keyframe_clear_all",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "property": "scale" }),
            ),
            (
                "effect_key_clear",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "entry": 0, "key": "amount", "at": 0.5 }),
            ),
            (
                "effect_keys_clear",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "entry": 0, "key": "amount" }),
            ),
            (
                "transition_add",
                json!({ "path": "/tmp/Cut", "start": 2.0, "transitionId": "concat.dissolve", "name": "Dissolve", "duration": 0.8 }),
            ),
            (
                "mask_key_clear",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "maskId": "heart", "number": "feather", "at": 0.5 }),
            ),
            (
                "mask_key_clear_all",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "maskId": "heart", "number": "feather" }),
            ),
            (
                "track_remove",
                json!({ "path": "/tmp/Cut", "trackId": "t1" }),
            ),
            (
                "track_set_flag",
                json!({ "path": "/tmp/Cut", "trackId": "t1", "flag": "visible", "value": false }),
            ),
            ("timeline_add", json!({ "path": "/tmp/Cut" })),
            (
                "timeline_remove",
                json!({ "path": "/tmp/Cut", "timelineId": "tl9" }),
            ),
            (
                "timeline_select",
                json!({ "path": "/tmp/Cut", "timelineId": "tl1" }),
            ),
            (
                "timeline_rename",
                json!({ "path": "/tmp/Cut", "timelineId": "tl1", "name": "Main cut" }),
            ),
            (
                "timeline_move",
                json!({ "path": "/tmp/Cut", "timelineId": "tl1", "index": 0 }),
            ),
            (
                "timeline_set_video",
                json!({ "path": "/tmp/Cut", "timelineId": "tl1", "video": { "width": 1080, "height": 1920, "rateNum": 30, "rateDen": 1 } }),
            ),
            (
                "media_remove",
                json!({ "path": "/tmp/Cut", "mediaId": "m1" }),
            ),
            (
                "media_relink",
                json!({ "path": "/tmp/Cut", "mediaId": "m1", "newPath": "/tmp/b.mp4" }),
            ),
            (
                "media_set_placeholder",
                json!({ "path": "/tmp/Cut", "mediaId": "m1", "placeholder": true }),
            ),
            (
                "media_set_color_range",
                json!({ "path": "/tmp/Cut", "mediaId": "m1", "range": "limited" }),
            ),
            (
                "media_set_beats",
                json!({ "path": "/tmp/Cut", "mediaId": "m1", "marks": "every" }),
            ),
            (
                "font_remove",
                json!({ "path": "/tmp/Cut", "family": "Inter" }),
            ),
            (
                "cover_set",
                json!({ "path": "/tmp/Cut", "cover": { "kind": "frame", "time": 1.0 } }),
            ),
            ("animations_list", json!({})),
            ("project_document", json!({ "path": "/tmp/Cut" })),
            (
                "template_save",
                json!({ "path": "/tmp/Cut", "name": "Favourite cut" }),
            ),
            ("job_status", json!({ "job": "j1" })),
            ("job_wait", json!({ "job": "j1", "timeoutSeconds": 5 })),
            (
                "captions_transcribe",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "model": "whisper-small", "language": "en" }),
            ),
            (
                "captions_place",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "segments": [{ "start": 0.0, "end": 1.0, "text": "Hi" }], "placement": "bottom", "size": "medium", "style": "concat.classic" }),
            ),
            ("captions_styles", json!({ "language": "en" })),
            (
                "captions_import",
                json!({ "path": "/tmp/Cut", "file": "/tmp/a.srt", "placement": "bottom", "size": "small" }),
            ),
            ("captions_list", json!({ "path": "/tmp/Cut" })),
            (
                "captions_edit",
                json!({ "path": "/tmp/Cut", "edits": [{ "op": "setText", "id": "c1", "text": "New words" }, { "op": "replace", "find": "a", "with": "b" }] }),
            ),
            ("captions_cancel", json!({ "job": "j1" })),
            ("models_list", json!({})),
            (
                "models_download",
                json!({ "kind": "transcriber", "id": "whisper-small" }),
            ),
            (
                "models_delete",
                json!({ "kind": "transcriber", "id": "whisper-small" }),
            ),
            (
                "speech_speak",
                json!({ "path": "/tmp/Cut", "text": "Hello", "model": "chatterbox", "voice": 1, "speed": 1.0 }),
            ),
            ("speech_cancel", json!({ "job": "j1" })),
            (
                "clips_freeze",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "time": 2.0, "duration": 1.0 }),
            ),
            (
                "clips_replace",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "file": "/tmp/b.mp4" }),
            ),
            (
                "clips_reverse",
                json!({ "path": "/tmp/Cut", "clipId": "c1" }),
            ),
            (
                "clips_use_reversed",
                json!({ "path": "/tmp/Cut", "clipId": "c1", "file": "/tmp/r.mp4", "sourceStart": 1.0, "covered": 2.0 }),
            ),
            ("reverse_cancel", json!({ "job": "j1" })),
            (
                "media_filmstrip",
                json!({ "file": "/tmp/a.mp4", "count": 8, "height": 90 }),
            ),
            (
                "media_peaks",
                json!({ "file": "/tmp/a.mp4", "perSecond": 20 }),
            ),
            (
                "media_silence_ranges",
                json!({ "file": "/tmp/a.mp3", "threshold": 0.02, "minSilence": 0.4, "perSecond": 20 }),
            ),
        ]
    }

    #[test]
    fn every_tool_has_a_schema_and_a_sample_and_names_are_unique() {
        let toolbox = Toolbox::new();
        let listed = toolbox.list();
        let samples = samples();
        assert_eq!(listed.len(), samples.len(), "a sample for every tool");
        let mut names: Vec<&str> = listed
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), listed.len(), "unique names");
        for tool in &listed {
            let name = tool["name"].as_str().expect("named");
            assert!(
                name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "{name}"
            );
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            assert!(
                tool["description"]
                    .as_str()
                    .is_some_and(|text| text.len() > 40),
                "{name}"
            );
        }
    }

    /// The round trip: what each tool's schema accepts is what its Rust
    /// type reads, and what the Rust type writes the schema accepts.
    #[test]
    fn every_sample_fits_its_schema_and_reads_as_its_request() {
        let toolbox = Toolbox::new();
        for (name, sample) in samples() {
            let (tool, schema) = toolbox.find(name).unwrap_or_else(|| panic!("no {name}"));
            check(schema, &sample, schema, name).unwrap_or_else(|why| panic!("{why}"));
            // `animations_list` sends no request: its names are checked
            // against the engine in the e2e test instead.
            if matches!(tool.action, Action::Animations) {
                continue;
            }
            let built = match tool.action {
                Action::Method { method, .. } => request(method, sample.clone()),
                Action::Command { op } => edit(op, sample.clone()),
                Action::Version => request("version", sample.clone()),
                Action::TimelineRead => request("project.get", sample.clone()),
                Action::Captions => captions(sample.clone()),
                Action::ExportWait | Action::JobWait => {
                    let mut sample = sample.clone();
                    sample
                        .as_object_mut()
                        .map(|fields| fields.remove("timeoutSeconds"));
                    request("export.status", sample)
                }
                Action::PreviewFrame => request("preview.frame", sample.clone()),
                Action::Mask => mask(sample.clone()),
                Action::Motion => motion(sample.clone()),
                Action::Silences => silences_request(sample.clone()).map(|(built, _, _)| built),
                Action::Animations => unreachable!("skipped above"),
            };
            let built = built.unwrap_or_else(|error| panic!("{name}: {error}"));
            // Back again: the request as the API writes it fits the API's
            // own schema for requests.
            let written = serde_json::to_value(&built).expect("writes");
            let root = concat_api::request_schema();
            check(&root, &written, &root, name).unwrap_or_else(|why| panic!("{why}"));
        }
    }

    /// A backend whose export reports the statuses it is given, in order,
    /// the last for ever.
    struct Statuses(std::collections::VecDeque<Value>);

    impl Backend for Statuses {
        fn call(&mut self, _request: Request) -> Result<Value, ApiError> {
            let status = if self.0.len() > 1 {
                self.0.pop_front()
            } else {
                self.0.front().cloned()
            };
            Ok(status.expect("a status"))
        }

        fn describe(&self) -> Value {
            json!({ "mode": "test" })
        }
    }

    /// An export that mixes sound and muxes it reports the stages the
    /// exporter names - "rendering", "mixing audio", "muxing" - and the
    /// wait's progress climbs through them to the end.
    #[test]
    fn export_wait_progress_follows_the_stages_the_exporter_reports() {
        let running = |stage: &str, frame: i64, total: i64| {
            json!({ "state": "running", "stage": stage, "frame": frame, "total": total,
                    "fraction": if total > 0 { frame as f64 / total as f64 } else { 0.0 } })
        };
        let mut backend = Statuses(
            [
                running("rendering", 50, 100),
                running("mixing audio", 0, 100),
                running("muxing", 100, 100),
                json!({ "state": "done", "stage": "muxing", "frame": 100, "total": 100, "fraction": 1.0 }),
            ]
            .into(),
        );
        let seen = std::cell::RefCell::new(Vec::new());
        let report =
            |progress: f64, total: f64, _: String| seen.borrow_mut().push((progress, total));
        let cancelled = AtomicBool::new(false);
        let outcome = export_wait(
            json!({ "job": "j1" }),
            &mut backend,
            &cancelled,
            Some(&report),
        )
        .expect("waits");
        assert!(!outcome.is_error);
        assert_eq!(
            *seen.borrow(),
            vec![(50.0, 100.0), (60.0, 100.0), (99.9, 100.0), (100.0, 100.0)]
        );
    }

    /// Silences: runs at/under the threshold long enough count, breaths do not.
    #[test]
    fn silence_ranges_find_pauses_and_skip_breaths() {
        // 10 slices a second: loud, loud, silent x4, loud, silent x2, loud.
        let loud: (f64, f64) = (0.5, -0.5);
        let quiet: (f64, f64) = (0.01, -0.01);
        let seq = [
            loud, loud, quiet, quiet, quiet, quiet, loud, quiet, quiet, loud,
        ];
        let maxs: Vec<f64> = seq.iter().map(|&(_, mx)| mx.abs()).collect();
        let mins: Vec<f64> = seq.iter().map(|&(mn, _)| -mn).collect();
        let ranges = silence_ranges(&mins, &maxs, 10.0, 0.02, 0.3);
        assert_eq!(ranges, vec![(0.2, 0.6)], "{ranges:?}");
        // Above the threshold nothing is silent.
        assert!(silence_ranges(&mins, &maxs, 10.0, 0.001, 0.1).is_empty());

        // Through the tool: peaks in, ranges out.
        let mut backend = Statuses(
            [json!({
                "min": mins,
                "max": maxs,
                "perSecond": 10,
            })]
            .into(),
        );
        let outcome = silences(
            json!({ "file": "/tmp/a.mp3", "threshold": 0.02, "minSilence": 0.3, "perSecond": 10 }),
            &mut backend,
        )
        .expect("silences")
        .structured
        .expect("structured");
        assert_eq!(outcome["ranges"], json!([{ "start": 0.2, "end": 0.6 }]));
        assert_eq!(outcome["perSecond"], 10.0);
    }

    #[test]
    fn a_wrong_argument_is_refused_by_the_schema_and_by_the_type_alike() {
        let toolbox = Toolbox::new();
        let (_, schema) = toolbox.find("clip_speed").expect("a tool");
        let wrong = json!({ "path": "/p", "clipId": "c1", "speed": "fast" });
        assert!(check(schema, &wrong, schema, "clip_speed").is_err());
        let error = edit("setClipSpeed", wrong).expect_err("refused");
        assert_eq!(error.code, ErrorCode::Invalid);
        let missing = request("project.open", json!({}));
        assert!(missing.expect_err("refused").message.contains("path"));
        assert!(
            captions(json!({ "path": "/p", "captions": [{ "start": 2, "end": 1, "text": "x" }] }))
                .is_err()
        );
    }
}
