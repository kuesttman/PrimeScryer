# Lifecycle rule heads and actions

A rule says what to do only through these rule names; anything else is your
own helper. A rule must define at least one head (`RULE_ACTION_REQUIRED`).
Valued heads such as `add_tags := ["stale"] if {…}` take plain literals.

## Heads

The suffix sets the level. A rule is evaluated at every level its heads use:
title heads once per title, `_season` heads once per season (specials
included), `_episode` heads once per episode.

| Title head | Season head | Episode head | Value | Does |
| --- | --- | --- | --- | --- |
| `unmonitor` | `unmonitor_season` | `unmonitor_episode` | yes | Stop monitoring the subject and what is under it. |
| `monitor` | `monitor_season` | `monitor_episode` | yes | Monitor the subject. |
| `delete_files` | `delete_season_files` | `delete_episode_files` | yes | Unmonitor, then delete the subject's files. **Deletes.** |
| `delete_title` | | | yes | Delete the title and its files. **Deletes.** |
| `fetch_subtitles` | `fetch_season_subtitles` | `fetch_episode_subtitles` | yes | Search for subtitles. |
| `notify` | `notify_season` | `notify_episode` | text, at most 500 bytes | Send a notification naming the rule and subject. |
| `search` | | | yes | Search for the title. |
| `set_quality_profile` | | | quality profile name | Change the title's quality profile. |
| `add_tags`, `remove_tags` | | | tag list | Add or remove tags; a tag must be defined. |
| `move_to_library` | | | library name | Move the title into another library of the same facet. |
| `move_to_root` | | | root folder path | Move the title to another root folder of its library. |
| `transcode_keep` | `transcode_season_keep` | `transcode_episode_keep` | transcode profile name | Queue a transcode of the subject's files; the original stays. |
| `transcode_replace` | `transcode_season_replace` | `transcode_episode_replace` | transcode profile name | Queue a transcode of the subject's files; the original goes to the recycle bin once the transcode is placed. **Deletes.** |
| `mark_file_tags` | | `mark_file_tags_episode` | set of file checks | Reconcile file tags owned by this rule. |

File tag heads use `contains`. Each check names a live file of the evaluated
subject. Use a literal `tag_code`, `measure`, and string `threshold`:

```rego
mark_file_tags contains {
  "file_id": file.id,
  "tag_code": "LOW_QUALITY",
  "measure": "video_bitrate_kbps",
  "threshold": "2500",
} if {
  some file in input.facts.files
}
```

For episodes use `mark_file_tags_episode` and `input.episode.facts.files`.
`video_height` (pixels) and `video_bitrate_kbps` match strictly below a
positive threshold. `video_resolution` matches strictly below a resolution
class. Use one of `480`, `576`, `720`, `1080`, `1440`, `2160` or `4320`.
Scryer derives the class from the analyzed width and height using its usual
quality classification. For example, a 1920×800 video is 1080p.
`video_codec` matches when the analyzed codec differs
from the expected codec, using canonical names for comparison and evidence.
`video_codec_allowlist` matches when the analyzed codec is outside the
comma-separated allowlist, for example `"H.264,H.265,AV1"`.
`container_allowlist` matches when the published analysis reports a container
outside a comma-separated list of canonical codes, for example `"MKV,MP4"`.
Matroska maps to MKV and MOV to MP4. Missing or unsupported analysis, unknown
containers, stream links, playlists and disc images are indeterminate, even
when the analyzer reports a filename extension. This rule only marks files.
`audio_codec_allowlist` takes a list such as
`"PRIMARY:AAC,AC3,EAC3,FLAC,MP3,OPUS"`. Use `ANY:` instead of `PRIMARY:` to include
secondary tracks. Missing analysis and unidentified codecs do not trigger
a mark. DDP and EAC3 Atmos count as EAC3. These actions only tag files.

The three allowlist measures (container, video codec and audio codec) also
accept the threshold `"LIBRARY_RULES"`. Scryer then compares each file with
what its library accepts (`libraryRules`), including the audio tracks to
check, and records that list as the evidence's `threshold`. The Legacy format template pairs it with
`LEGACY_CONTAINER`, the Video codec template with `UNSUPPORTED_VIDEO_CODEC`
and the Audio codec template with `UNSUPPORTED_AUDIO_CODEC`. Saving library
rules evaluates nothing: tags change at the rule's next evaluation. A rule
that spells out its own list, including one saved from an older template,
ignores the library rules. To make it follow them, replace the list with
`"LIBRARY_RULES"` and save.

`missing_medium` matches the subject's existing files when none of its
versions fit the inclusive resolution class range and optional inclusive
video bitrate range. Both resolution bounds must be known classes. Write
the threshold as `"1080:1080"` for resolution alone or
`"1080:1080,3000:5000"` to also require 3–5 Mbps. Use all of the subject's
files when emitting checks for this measure. A version that could fit based
on incomplete analysis makes the result indeterminate unless another
version is known to fit. For movie and episode rules, gate the title head on
`input.subject.facet == "movie"` so a show's episodes are checked separately.

An unobserved required measure is indeterminate. Computed tags such as
`EPISODE_SEGMENTS` are refused. A source can declare up to 16 file tag
`contains` rules and return up to 500 checks per subject. Preview omits
checks from excluded subjects.

Each `fileTags` group identifies the file with `fileId`, `titleId`,
`fileName` (base name) and `subjectIds` (included evaluated items, such as
episodes sharing the file). A tag's `evidence` lists its distinct checks
with `measure`, `measuredValue` and `threshold`. Its final status is
`MARKED` if any check marks it, otherwise `INDETERMINATE` if any check
has an unknown value, and `CLEAR` if all checks are clear.
Resolution evidence shows the measured dimensions and class, for example
`1920x800 (1080p)`. For a medium version range with a bitrate limit,
the evidence also includes the measured bitrate when available.

An enabled rule applies its tags when it fires with reversible actions
unpaused. Any matching episode keeps the tag on a shared file. An unknown
or failed decision preserves the existing tag unless another decision
marks it. A full, successful pass also withdraws tags from files the rule no
longer reaches, including operator exclusions. Disabling or deleting the
rule, reducing its library scope, or editing out a tag queues withdrawal of
the rule's own tags. An instance-disabled facet pauses application and
withdrawal until it is enabled again.

A transcode head always names its choice: a bare `transcode` head is refused
(`RULE_TRANSCODE_CHOICE_REQUIRED`). A file the profile already made at its
current revision, or one with an open transcode job of that profile, is not
queued again. A Remux profile copies Blu-ray discs only: no media file gets
a job under it, so `transcode_replace` naming one never recycles anything.

Names in `set_quality_profile`, `move_to_library`, `move_to_root` and the
transcode heads are checked when saving: `LIFECYCLE_QUALITY_PROFILE_NOT_FOUND`,
`LIFECYCLE_MOVE_LIBRARY_NOT_FOUND`, `LIFECYCLE_MOVE_LIBRARY_FACET_MISMATCH`,
`LIFECYCLE_MOVE_ROOT_NOT_FOUND`, `LIFECYCLE_TRANSCODE_PROFILE_NOT_FOUND`. A
transcode profile name must match exactly.

`reasons contains "code" if {…}` adds stable reason codes to a match; they
show on previews and candidates.

## Conflicts

One rule cannot apply these together to a title and any part of it:

- a `monitor*` head with an `unmonitor*`, `delete*` or `delete_title` head;
- `move_to_library` with `move_to_root` or any delete;
- `move_to_root` with any delete;
- a `transcode*_keep` head with a `transcode*_replace` head
  (`RULE_TRANSCODE_KEEP_AND_REPLACE` when both sit at one level).

A candidate caught in such a pair is held (`actions_conflict`, and
`actionsConflict` on the candidate names the other side) and runs nothing.
A transcode is also held with `actions_conflict` when the file's quality
profile, or another rule's open job, already transcodes it with the same
profile and the other keep or replace choice. A delete or move decided for
the same subject replaces its transcode: the transcode is dropped.

## Order and sequences

Decided heads run in this order: add tags, remove tags, set quality profile,
monitor, search, fetch subtitles, move to library, move to root, transcode,
unmonitor, delete files, delete title, notify.

When a candidate opens, its decided heads are fixed as an ordered step
sequence (`UNMONITOR`, `DELETE_FILES`, `CHANGE_QUALITY_PROFILE`, `SEARCH`,
`ADD_TAGS`, `REMOVE_TAGS`, `DELETE_TITLE_AND_FILES`, `MONITOR`,
`FETCH_SUBTITLES`, `MOVE_TO_LIBRARY`, `MOVE_TO_ROOT`, `TRANSCODE_KEEP`,
`TRANSCODE_REPLACE`). A `DELETE_FILES` step
always follows an `UNMONITOR` step for the same subject. At execution the
rule is evaluated again; a subject that no longer matches, or now decides
different actions, is held rather than acted on with stale steps.

## Grace, schedule, cap

- `graceDays` (0 to 3650, default 0): a subject must match continuously this
  long before its actions are due. It belongs to the revision. A subject that
  stops matching cancels its candidate; matching again starts a new clock.
- `schedule`: when the rule evaluates and then acts. Omitted means every 8
  hours. Kinds: `MANUAL`, `INTERVAL` (`everySeconds`, at least 60), `DAILY`
  and `WEEKLY` (`timeLocal` `HH:MM`, `days`), `CRON` (`expression`), in host
  local time.
- `maxTitlesPerRun`: the most titles acted on in one run; the rest wait for
  the next run. Required for a rule that deletes
  (`LIFECYCLE_RULE_MAX_TITLES_PER_RUN_REQUIRED`), and it cannot be cleared on
  one.

## States and gates

- Rule `state`: `DISABLED` (stored, never evaluated; every new rule),
  `DRY_RUN` (evaluates and records candidates, never acts), `ENABLED`
  (acts on due candidates).
- Enabling a rule that deletes needs a confirmation of the reviewed revision,
  library scope and current candidate count. The operator does that in the
  web UI.
- Editing the source or scope of an enabled rule that deletes drops it to
  `DRY_RUN` (`editedSinceEnabled: true`) until it is enabled again.
- Instance gates: `enabled` (rules are evaluated and candidates shown at all)
  and `actionsPaused` (no rule acts). A fresh instance has lifecycle off and
  actions paused. Nothing acts unless lifecycle is on, actions are not
  paused, and the rule is `ENABLED`.
