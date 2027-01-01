# PFA 2.0 — Route migration map

**Links to Python files** refer to the 0.5 source, which was removed after commit `1dc46ea`.

Companion to the [Rust server design](2027-01-01-pfa-2-0-design.md). This inventory covers the seven Flask blueprints at `90262e3`. Each row represents a declared route. Combined GET and POST routes need separate fixtures. Implicit HEAD and OPTIONS and static file serving require independent checks.

The third column names the shared operation behind each adapter. Multiple adapters may call one operation with different inputs and serializers. Preserve legacy methods, paths, parameter names, payload types, status codes and headers unless a row explicitly changes them. Use the linked 0.5 handler as the test reference. The final column describes the intended Rust behavior, with the old handler serving as a baseline.

**Scope** — Keep 0.5 screens and interactions for retained features. Apply the [approved removals](2027-01-01-pfa-2-0-design.md#approved-removals). The inventory includes retired operations so their retirement can be tested. Shared operations describe Rust backend reuse. Mobile redesign concepts and one-time photo overrides are deferred.

## Device requests

| Method | Path and current source | Proposed operation | Acceptance check |
|---|---|---|---|
| GET | [`/api/settings`](../../../routes/frame_client.py#L28) | `Schedule.read` | Return minutes and the same settings fields. Never move the cursor. |
| POST | [`/api/diagnostic`](../../../routes/frame_client.py#L96) | `Devices.report` | Merge telemetry without clearing operator settings. |
| GET | [`/api/discovered_frames`](../../../routes/frame_client.py#L145) | `Discovery.list` | Retain the discovered-frame list shape. |
| POST | [`/api/register_frame`](../../../routes/frame_client.py#L151) | `Devices.register` | Repeat a registration without cloning a frame or playlist. |
| GET | [`/api/current_photo`](../../../routes/frame_client.py#L259) | `Playback.offer` | Deprecated. Cycle eligible stills with the shared selector and serve JPEG. Use the welcome screen if none remain. |
| GET | [`/api/next_photo`](../../../routes/frame_client.py#L354) | `Playback.offer` | Validate both packed formats, JPEG, RGB565, empty and retry cases. |
| GET | [`/api/server-time`](../../../routes/frame_client.py#L395) | `Schedule.clock` | Preserve timezone and time representations. |

## Frames and viewer

| Method | Path and current source | Proposed operation | Acceptance check |
|---|---|---|---|
| GET | [`/frame/<frame_id>`](../../../routes/frames.py#L29) | `Viewer.show` | Keep still-image viewing and polling. Drop video controls and the unmatched `peek_next` request. Read snapshots without advancing playback. |
| GET / POST | [`/manage_frames`](../../../routes/frames.py#L61) | `Frames.manage` | List from one view model. Creation calls the same frame initializer as registration. |
| GET / POST | [`/frames/<frame_id>/playlist`](../../../routes/frames.py#L179) | `Playlists.edit` | Keep the existing frame editor and share backend validation. Replace contents in one explicit transaction. |
| GET / POST | [`/frames/<frame_id>/settings`](../../../routes/frames.py#L221) | `Frames.settings` | Share validation with API saves. No change to absent render parameters. |
| GET | [`/frames/<frame_id>/preview`](../../../routes/frames.py#L353) | `Render.preview` | Keep legacy preview clients working. Zero playback writes. |
| GET | [`/api/frames/list`](../../../routes/frames.py#L405) | `Frames.list` | Reuse the same projection for frame selectors. |
| PUT | [`/api/frames/<frame_id>`](../../../routes/frames.py#L421) | `Frames.update` | One command for names, settings and related validation. |
| PUT | [`/api/frames/<frame_id>/playlist`](../../../routes/frames.py#L462) | `Playlists.assign` | Apply by reference. Do not rotate or copy the source. |
| DELETE | [`/api/frames/<frame_id>/delete`](../../../routes/frames.py#L505) | `Frames.delete` | Remove frame-owned state without deleting other frames' content. |
| POST | [`/api/frames/<frame_id>/import-settings`](../../../routes/frames.py#L551) | `Frames.import` | Copy compatible settings only. Never copy cursor or device identity. |
| POST | [`/api/frames/<frame_id>/force_update`](../../../routes/frames.py#L596) | `Frames.force` | Preserve current behavior. Explicit packed resend has its own endpoint. |
| POST | [`/api/frames/<frame_id>/toggle_shuffle`](../../../routes/frames.py#L621) | `Frames.shuffle` | Invalidate only that frame's pending shuffle cycle. |
| POST | [`/api/frames/<frame_id>/clear_playlist`](../../../routes/frames.py#L633) | `Playlists.detach` | Isolate clear-on-frame from a shared album. Explicit shared clears use the playlist route. |
| POST | [`/api/frames/reorder`](../../../routes/frames.py#L648) | `Frames.reorder` | Persist frame presentation order separately from media order. |
| GET | [`/api/frame/<frame_id>`](../../../routes/frames.py#L667) | `Playback.snapshot` | Resolve current and next in one consistent read. |
| GET | [`/api/frame/<frame_id>/next`](../../../routes/frames.py#L719) | `Playback.command` | Advance a virtual frame or queue a physical target once. |
| GET | [`/api/frame/<frame_id>/prev`](../../../routes/frames.py#L801) | `Playback.command` | Select previous using the same command path. |
| GET | [`/api/frame/<frame_id>/status`](../../../routes/frames.py#L879) | `Playback.snapshot` | Make status read-only. Timers now own automatic transitions. |
| GET | [`/api/discovery/status`](../../../routes/frames.py#L901) | `Discovery.status` | Diagnose current IPv4 addresses and service state. |
| POST | [`/api/restart_discovery`](../../../routes/frames.py#L918) | `Discovery.restart` | Replace the existing registration once. Avoid duplicate advertisements. |

## Integrations

| Method | Path and current source | Proposed operation | Acceptance check |
|---|---|---|---|
| GET | [`/integrations`](../../../routes/integrations.py#L17) | `Integrations.show` | Keep MQTT settings with secrets masked. Remove Google Photos, Pixabay, legacy Immich and SMB controls and scripts. Keep the Immich plugin. |
| POST | [`/api/integrations/mqtt/settings`](../../../routes/integrations.py#L37) | `Mqtt.configure` | Persist settings and reconnect once after validation. |
| POST | [`/api/integrations/mqtt/test`](../../../routes/integrations.py#L91) | `Mqtt.probe` | Use a bounded connection test with no state change. |
| GET | [`/api/network/locations`](../../../routes/integrations.py#L166) | `Retired` | Return 410. Never read or modify location data. |
| POST | [`/api/network/locations`](../../../routes/integrations.py#L176) | `Retired` | Return 410. Never read or modify location data. |
| PUT | [`/api/network/locations/<location_id>`](../../../routes/integrations.py#L195) | `Retired` | Return 410. Never read or modify location data. |
| DELETE | [`/api/network/locations/<location_id>`](../../../routes/integrations.py#L212) | `Retired` | Return 410. Never read or modify location data. |

## Library and uploads

Apply the still-image policy to every ingest path and plugin. Reject video before writing files or rows. Use HTTP 415 for JSON clients and normal validation feedback on form posts. Exclude legacy video records from gallery, playlist and MQTT choices. Return 404 on direct reads of retired media, including thumbnails. Preserve hidden records and files during edits and cleanup.


| Method | Path and current source | Proposed operation | Acceptance check |
|---|---|---|---|
| GET / POST | [`/upload`](../../../routes/photos.py#L29) | `Library.ingest` | Preserve existing gallery and filters on GET. Preserve multipart, redirects and JSON on POST. |
| GET | [`/photos/<filename>`](../../../routes/photos.py#L351) | `Media.read` | Resolve an existing still-image alias or published revision. |
| GET | [`/photos/thumbnails/<filename>`](../../../routes/photos.py#L358) | `Media.read` | Resolve a thumbnail using the same safe path rules. |
| DELETE | [`/photos/<int:photo_id>/delete`](../../../routes/photos.py#L367) | `Library.delete` | Use one delete operation for both routes. Preserve response shape. |
| POST | [`/photos/<photo_id>/edit`](../../../routes/photos.py#L410) | `Library.edit` | Publish a new revision and invalidate all dependent renders. |
| POST | [`/api/gallery/add`](../../../routes/photos.py#L509) | `Library.ingest` | Use the same validation and publication as upload. |
| POST | [`/api/playlist/add`](../../../routes/photos.py#L574) | `Playlists.add` | Edit the shared album and queue the entry on the named frame only. |
| GET | [`/api/photos`](../../../routes/photos.py#L646) | `Library.list` | Preserve the unpaged response shape and order. |
| GET | [`/api/photos/<int:photo_id>`](../../../routes/photos.py#L657) | `Library.get` | Expose database identity independent of packed-image token. |
| POST | [`/api/photos/<int:photo_id>/regenerate`](../../../routes/photos.py#L675) | `Library.regenerate` | Refresh derived variants without advancing a frame. |
| DELETE | [`/api/photos/<int:photo_id>`](../../../routes/photos.py#L737) | `Library.delete` | Apply the same cleanup and ownership checks as the gallery. |

## Playlists

| Method | Path and current source | Proposed operation | Acceptance check |
|---|---|---|---|
| GET | [`/playlists`](../../../routes/playlists.py#L18) | `Playlists.list` | Render from the shared playlist query. |
| GET | [`/playlists/<int:playlist_id>/edit`](../../../routes/playlists.py#L26) | `Playlists.edit` | Keep the custom playlist editor and share backend validation. |
| GET | [`/api/custom-playlists`](../../../routes/playlists.py#L58) | `Playlists.list` | Serve the same metadata as JSON. |
| POST | [`/api/custom-playlists`](../../../routes/playlists.py#L74) | `Playlists.create` | Share initializer with frame creation. |
| PUT | [`/api/custom-playlists/<int:playlist_id>`](../../../routes/playlists.py#L107) | `Playlists.update` | Validate name and edited attributes once. |
| DELETE | [`/api/custom-playlists/<int:playlist_id>`](../../../routes/playlists.py#L140) | `Playlists.delete` | Preserve in-use checks and explicit force-detach semantics. |
| POST | [`/api/custom-playlists/<int:playlist_id>/entries`](../../../routes/playlists.py#L180) | `Playlists.add` | Commit ordered additions and one playlist revision. |
| DELETE | [`/api/custom-playlists/<int:playlist_id>/entries`](../../../routes/playlists.py#L261) | `Playlists.clear` | Clear shared contents explicitly and reset affected cursors. |
| DELETE | [`/api/custom-playlists/<int:playlist_id>/entries/<int:entry_id>`](../../../routes/playlists.py#L278) | `Playlists.remove` | Delete one entry, including when a photo appears twice. |
| POST | [`/api/custom-playlists/<int:playlist_id>/entries/reorder`](../../../routes/playlists.py#L308) | `Playlists.reorder` | Validate visible membership, preserve entry IDs and hidden video memberships and commit one revision. |
| POST | [`/api/frames/<frame_id>/apply-playlist/<int:playlist_id>`](../../../routes/playlists.py#L348) | `Playlists.assign` | Reuse the same assignment command as frame settings and MQTT. |

## Plugins

| Method | Path and current source | Proposed operation | Acceptance check |
|---|---|---|---|
| GET | [`/plugins`](../../../routes/plugins.py#L68) | `Plugins.show` | Native plugin management without browser installation prompts. |
| GET | [`/api/plugins/available`](../../../routes/plugins.py#L77) | `Plugins.catalog` | Return schemas and defaults for ten compiled modules. |
| POST | [`/api/plugins/reload`](../../../routes/plugins.py#L83) | `Plugins.catalog` | Refresh metadata. Loading new code requires a new binary. |
| GET | [`/api/plugins/instances`](../../../routes/plugins.py#L95) | `Plugins.list` | Mask secrets and identify unported third-party entries. |
| POST | [`/api/plugins/instances`](../../../routes/plugins.py#L102) | `Plugins.create` | Validate schema, allocate one owned photo and schedule once. |
| GET | [`/api/plugins/instances/<int:instance_id>`](../../../routes/plugins.py#L179) | `Plugins.get` | Return masked configuration and the latest published preview. |
| PUT | [`/api/plugins/instances/<int:instance_id>`](../../../routes/plugins.py#L186) | `Plugins.update` | Preserve masked secrets and invalidate outdated jobs. |
| DELETE | [`/api/plugins/instances/<int:instance_id>`](../../../routes/plugins.py#L220) | `Plugins.delete` | Unschedule and clean references to the owned asset atomically. |
| POST | [`/api/plugins/instances/<int:instance_id>/enable`](../../../routes/plugins.py#L266) | `Plugins.setEnabled` | Register exactly one schedule. |
| POST | [`/api/plugins/instances/<int:instance_id>/disable`](../../../routes/plugins.py#L276) | `Plugins.setEnabled` | Cancel pending jobs and reject late publication. |
| POST | [`/api/plugins/instances/<int:instance_id>/run`](../../../routes/plugins.py#L290) | `Plugins.run` | Submit a bounded manual job and return promptly. |
| GET | [`/api/plugins/instances/<int:instance_id>/history`](../../../routes/plugins.py#L302) | `Plugins.history` | Preserve run status, timestamps and safe error details. |
| GET | [`/api/plugins/playwright-status`](../../../routes/plugins.py#L332) | `Plugins.runtime` | Return 200 with native runtime and installation unnecessary. |
| POST | [`/api/plugins/install-playwright`](../../../routes/plugins.py#L338) | `Plugins.retired` | Return 410 with a machine-readable retirement reason. Run no installer. |
| GET | [`/api/plugins/install-playwright/status`](../../../routes/plugins.py#L378) | `Plugins.retired` | Return 410 with the same retirement reason. |

## System

| Method | Path and current source | Proposed operation | Acceptance check |
|---|---|---|---|
| GET | [`/`](../../../routes/system.py#L110) | `Web.home` | Preserve landing redirect. |
| GET | [`/info`](../../../routes/system.py#L116) | `System.info` | Use stored aggregates and bounded operational statistics. |
| POST | [`/api/server/settings`](../../../routes/system.py#L187) | `System.configure` | Validate, publish settings once and reconfigure affected tasks. |
| GET | [`/api/server/logs`](../../../routes/system.py#L243) | `Logs.tail` | Preserve level filters, byte limits and bounded reads. |
| GET | [`/api/server/logs/download`](../../../routes/system.py#L265) | `Logs.download` | Stream only the configured log file. |

## Server management and health endpoints

These are server-side administration and diagnostic contracts. The existing web UI and ESP32 clients do not depend on them. No mobile-specific endpoints are required.

| Method | Path | Purpose |
|---|---|---|
| POST | `/api/frames/{frame_id}/render-preview` | Render a photo and draft settings to PNG for inspection without changing device state. |
| PUT | `/api/frames/{frame_id}/render-settings` | Save with revision validation and optional next-wake selection of a playlist member. Reject stale revisions with 409 and invalid settings with 422. |
| POST | `/api/frames/{frame_id}/resend` | Queue the current eligible entry on token-enabled frames only. Return 202 for the next wake. |
| GET | `/health/live` | Process liveness. |
| GET | `/health/ready` | Readiness without leaking operational secrets. |
