# YOLO26 Security Platform

A pure-Rust Security Operations Center (SOC) server, embedded airgap-safe static web console, rule-driven temporal verification and alerting engine, SQLite WAL persistence layer, and native RTSP + ONNX Runtime **YOLO26** vision worker.

> **Design principle:** YOLO26 acts strictly as the visual perception engine. Raw single-frame detections never raise alarms directly — observations pass through multi-object tracking, consecutive-frame temporal verification, proximity-based weapon/person association, polygon zone evaluation, and a priority-ordered AND rule engine before creating security events.

> **No simulator / no demo seeding:** This platform contains **zero** simulator endpoints (`/api/simulator` returns `404`), **zero** `DEMO_MODE`, and **zero** synthetic track, camera, rule, model, or event seeding. A fresh database starts completely empty until operators register cameras/rules/models and live camera workers ingest real observations.

See [DISCLAIMER.md](DISCLAIMER.md) before deploying or running against live infrastructure.

---

## Implemented vs. Reference Architecture

This repository ships both the working pure-Rust SOC platform and a machine-readable target production architecture specification (`spec/yolo26-security-platform.json`, validated by `spec/yolo26-security-platform.schema.json`) rendered in the **Architecture** tab. Because the target spec describes a larger distributed deployment than what is implemented in code, the boundary is documented explicitly below.

### Implemented in this repository (100% pure Rust + zero-dependency static UI)

- **Core Domain, Validation, Security & Engine (`crates/soc-core`)**:
  - Domain models (`Camera`, `CameraSummary`, `WorkerTelemetry`, `Track`, `SecurityEvent`, `Rule`, `RuleCondition`, `ModelVersion`, `SystemLog`, `Webhook`, `WebhookPublic`, `AuditLogEntry`, `SseMessage`, `PruneRequest`, `PruneReport`, `CameraHealthTransition`, `ZonePolygon`, `BBox`, `TrailPoint`, `Detection`, `Evidence`, `Observation`) and strict `deny_unknown_fields` API/ingest DTOs.
  - Constant-time SHA-256 secret verification (`subtle::ConstantTimeEq`) for HTTP Basic Auth (`SOC_PASSWORD` >= 24 chars), Bearer `INGEST_TOKEN` (>= 32 chars, rejects browser `Origin`), normalized `APP_ORIGIN` (HTTPS required in production), `Sec-Fetch-Site`, and `application/json` checks.
  - Outbound alert webhook security primitives: pure-Rust RFC 2104 **HMAC-SHA256** (`hmac_sha256_hex` / `verify_hmac_sha256_hex`, verified against RFC 4231 test vectors 1–7), SSRF IP & URL validation (`is_private_ip` blocking IPv4/IPv6 private, loopback, link-local, metadata, CGNAT, IPv4-mapped `::ffff:127.0.0.1`, NAT64 `64:ff9b::/96` & `64:ff9b:1::/48`, and 6to4 `2002::/16` ranges; `validate_webhook_url` forbidding embedded credentials and non-HTTPS URLs by default), `WebhookPublic` secret redaction (`hasSecret`), and RFC 4180 CSV event export with spreadsheet formula-injection neutralization (`events_to_csv`).
  - Class mapping (`person`, `knife`, `backpack`, `car`/`truck`/`bus`/`motorcycle` → `vehicle`, `firearm`/`gun`/`handgun`/`pistol`/`rifle`/`shotgun` → `firearm`; **never** `scissors` → `knife`) and startup weight validation (`validate_weapon_classes`) rejecting stock COCO weights for firearm monitoring unless `SOC_KNIFE_ONLY=true`.
  - High-throughput temporal verification (`ObservationAccumulator` + thread-safe multi-camera `IngestCoordinator`):
    - **4 consecutive frames** at `confidence >= 0.4` for weapons (`firearm`, `knife`) and **3 consecutive frames** for non-weapon tracks; a single missed frame or low-confidence detection resets `framesConfirmed` to `0` and clears weapon association.
    - Tracks end after `misses > 8` or `> 5s` elapsed; per-camera monotonic `capturedAt` (`±15s` window), sequential `frameId`, busy-camera conflict guard (`409`), automatic accumulator reset ending DB tracks on session/model change or `> 5s` gap, and optional per-camera `WorkerTelemetry` (`inferenceMs`, `fps`, `framesDropped`) updates.
    - Weapon↔person proximity association (`< 0.18` normalized distance with confirmed person `>= 3` frames; disassociation at `> 0.30`), zero-allocation polygon zone evaluation (`restricted > flow > public`), restricted-zone inheritance from an associated person, priority-ordered AND rule evaluation using cached pre-compiled rule conditions (`Arc<[CompiledRule]>` + `CompiledCondition`, zero per-frame JSON reparsing or rule cloning) with immediate atomic rules cache invalidation, `120s` per-`(rule, track)` cooldown, `priority >= 3` track escalation, reusable frame scratch buffers, and single-call `batch_update_tracks` persistence per frame.
- **SQLite WAL Persistence (`crates/soc-db`)**:
  - Bundled `rusqlite` (`SqliteStore`) tuned with `PRAGMA journal_mode = WAL`, `busy_timeout = 5000`, `foreign_keys = ON`, `synchronous = NORMAL`, `temp_store = MEMORY`, `cache_size = -16000`, `mmap_size = 67108864`, composite indexes, and idempotent schema migrations (including safe `ALTER TABLE` upgrades for `cameras.telemetry`) across `cameras`, `tracks`, `security_events`, `rules`, `model_versions`, `system_logs`, `webhooks`, and `audit_logs`.
  - **SQL-aggregated `get_dashboard`** computing 24h totals, today's UTC count, severity/status breakdowns, 24 UTC hourly histogram buckets, and recent-event `AVG(confidence)` directly in SQL via `soc_core::build_dashboard_from_stats` (zero full 24h row or `evidence` JSON blob reads into Rust), plus single-transaction `batch_update_tracks` and cached prepared statements (`prepare_cached`) across hot ingest read/write paths.
  - `BEGIN IMMEDIATE` transactional guarantees: camera ID uniqueness & historical evidence reservation conflict (`409`), camera deletion ending active/escalated tracks, tri-state event `notes` and webhook `secret` (`null` clears field), atomic active model promotion archiving prior active models, LIKE wildcard escaping, bounded `system_logs` (`> 400` trimmed to newest `350`), transactional stale-camera watchdog (`mark_stale_cameras`), and transactional retention pruning (`prune_old_data` removing aged `ended` tracks, closed `resolved`/`dismissed` events while preserving `open`/`acknowledged`/`escalated` alerts, and aged `audit_logs`).
- **HTTP API, Real-Time SSE, Outbound Webhooks, Audit Log, Evidence Store & Embedded Static Console (`crates/soc-server`, `web/`, `spec/`)**:
  - Axum server with security headers on every response (`X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Permissions-Policy: camera=(), microphone=(), geolocation=()`, strict `CSP` with `script-src 'self'`, `style-src 'self'`, `frame-ancestors 'none'`, `object-src 'none'`, `base-uri 'self'`, plus HSTS in production), precomputed SHA-256 `ETag` / `If-None-Match` (`304 Not Modified`) with zero-copy `Bytes::from_static` asset serving (and dynamic ETags for `SOC_WEB_DIR` disk overrides).
  - **Real-Time SSE Live Stream (`GET /api/stream`)**: Basic Auth protected Server-Sent Events feed (`Cache-Control: no-cache, no-store`, `X-Accel-Buffering: no`, 15s keep-alive, bounded broadcast channel with graceful `lagged` recovery) pushing live `event_created`, `event_updated`, `camera_updated`, `track_batch`, `rule_changed`, `model_changed`, `audit_recorded`, and `system_log_added` notifications.
  - **Outbound Alert Webhooks (`GET/POST /api/webhooks`, `PATCH/DELETE /api/webhooks/{id}`, `POST /api/webhooks/{id}/test`)**: SSRF-safe async dispatcher (bounded concurrency + 1 retry on 5xx/network error) performing syntactic URL validation, DNS resolution with private/loopback/metadata IP rejection, exact resolved `SocketAddr` pinning (`resolve_to_addrs`), redirects disabled (`Policy::none()`), proxy bypass (`no_proxy()`), `SOC_ALLOW_PRIVATE_WEBHOOKS` forced `false` in production, redacted operator responses (`hasSecret`, never returning raw `secret`), and RFC 2104 HMAC-SHA256 signatures (`X-SOC-Signature: sha256=...`).
  - **Operator Audit Trail, Safe Export, Heartbeat Watchdog & Retention Maintenance**: `GET /api/audit` logging the verified HTTP Basic Auth principal across all operator mutations (never client-spoofed headers or secrets/RTSP URLs); `GET /api/events/export` supporting filtered RFC 4180 CSV (formula-injection neutralized) and JSON exports; background 10s camera heartbeat watchdog transitioning stale cameras `online -> degraded -> offline`; and `POST /api/maintenance/prune` (plus optional hourly `SOC_RETENTION_DAYS` task) pruning aged DB rows and safely unlinking validated non-symlink evidence directories.
  - Enforces `64 KiB` body cap on `/api/ingest` and `/api/ingest/cameras`, `5 MiB` cap on JPEG/PNG evidence & camera snapshot uploads, `1 MiB` cap on operator JSON, `streamUrl` redaction (`""`) on all operator routes, magic-byte + symlink/path-traversal checks on local evidence files (`SOC_EVIDENCE_DIR`), blocking SQLite execution offloaded via `tokio::task::spawn_blocking`, and graceful `SIGINT`/`SIGTERM` shutdown.
  - Embeds the standalone airgap-safe static web console (`web/index.html`, `web/styles.css`, `web/app.js`, `web/logo.svg`, zero external CDNs, zero Node.js runtime, XSS-safe DOM/SVG construction without `innerHTML`, optional `SOC_WEB_DIR` override) across all **8 tabs**: **Dashboard** (SSE live status pill with automatic polling fallback & optional Web Audio critical alert chime), **Cameras** (register/delete camera, live worker telemetry `inferenceMs`/`fps`/`framesDropped`, interactive click-to-draw polygon zone editor + quick rectangle fallback), **Events** (filters, pagination, filtered CSV/JSON export, triage actions, notes save/clear, snapshot + detection/zone overlays), **Tracks**, **Rules**, **Models** (register model, promote/shadow/archive with local weights provenance notice), **Audit & Ops** (outbound webhooks CRUD/test, retention prune controls, paginated filterable operator audit log), and **Architecture**, plus keyboard shortcuts (`1`–`8`, `/`, `?`, `Esc`).
- **Native RTSP/HTTPS (HLS & MJPEG) + YOLO26 ONNX Vision Worker (`crates/soc-worker`)**:
  - Spawns isolated per-camera worker threads for registered cameras (`1..=SOC_MAX_CAMERAS`) supporting LAN/VMS `rtsp://`/`rtsps://` streams as well as authorized SSRF-checked `https://` HLS (`.m3u8`) and MJPEG (`multipart/x-mixed-replace`) camera feeds (plus loopback `http://` in non-production dev/test when `SOC_ALLOW_PRIVATE_HTTP_STREAMS=true`).
  - Real `ffmpeg` subprocess capture with a bounded 1-frame latest-wins slot tracking real `frames_dropped`, stop-responsive 2s reconnect loop, and clean child kill+reap:
    - `rtsp://` / `rtsps://`: `-rtsp_transport tcp -timeout 5000000 -f rawvideo -pix_fmt rgb24 pipe:1`.
    - `https://` / `http://` (HLS & MJPEG): pre-spawn DNS resolution via `ToSocketAddrs` refusing to launch if any resolved IP matches `is_private_ip` (preventing DNS-rebinding SSRF to internal networks or `169.254.169.254`), `-protocol_whitelist https,tcp,tls,crypto` (or `http,https,tcp,tls,crypto` in dev/test HTTP mode — **never** `file`, preventing malicious `.m3u8` playlists from reading local files), `-rw_timeout 5000000`, `-reconnect_on_network_error 1 -reconnect_delay_max 5`, and `-max_redirects 0` (blocking 3xx redirect SSRF).
  - Native ONNX Runtime C API execution loaded dynamically via `libloading` (`libonnxruntime.so.1.23` / `ORT_DYLIB_PATH`) with `ORT_ENABLE_ALL` graph optimization, configurable `SOC_INTRA_THREADS` / `SOC_INTER_THREADS` / `SOC_DEVICE` (`cpu`, `cuda[:id]`, `tensorrt[:id]` with graceful CPU fallback on CPU-only hosts) and optional zero-copy `SOC_IO_BINDING`, SHA-256 weight digest provenance (`sha256:...`), Ultralytics ONNX `names` metadata parsing (+ optional `--class-names` JSON fallback), reusable `LetterboxScratch` with cached bilinear X/Y lookup tables (zero per-frame NCHW reallocations), early-filtered decoding for both **YOLO26 end-to-end NMS-free `[1, N, 6]`** and classic **`[1, 4+C, N]` + in-place class-aware IoU NMS**, and a per-camera ByteTrack two-stage IoU + constant-velocity tracker with exact Hungarian assignment.
  - Posts tracked observations and live pipeline telemetry (`inferenceMs`, `fps`, `framesDropped`) to `POST /api/ingest` (skipping frames with `> 64` observations; terminating immediately on HTTP `401`/`403`), and offloads JPEG encoding + HTTP uploads (`POST /api/ingest/evidence/{event_id}` and `POST /api/ingest/cameras/{camera_id}/snapshot`) to a non-blocking bounded background uploader with event priority, a 3-frame pre-event frame ring, and bounded drain on shutdown.

### Reference-only in `spec/yolo26-security-platform.json` (not implemented in code)

- **Distributed Infrastructure**: Persistence uses local **SQLite (WAL)** and local filesystem evidence storage (`SOC_EVIDENCE_DIR`) rather than PostgreSQL, Redis, or S3/object storage. Real-time push uses unidirectional **Server-Sent Events (`GET /api/stream`)** with REST polling fallback rather than bidirectional WebSockets. Per-camera ingest accumulators live in `soc-server` process memory, so run a single `soc-server` process per database.
- **Live Video & MP4 Clip Recording**: Live RTSP/HLS/WebRTC video playback in the browser and `pre_event.mp4` / `event.mp4` / `post_event.mp4` clip recording are not implemented (only real captured JPEG event snapshots, detection metadata JSON, and periodic JPEG camera thumbnails).
- **Cross-Camera Tracking / ReID**: Tracks are strictly per-camera.
- **Multi-User Auth / RBAC**: Operator access uses one configured HTTP Basic Auth credential (`SOC_USERNAME` / `SOC_PASSWORD`).
- **Automated Model Weight Rollout**: Registering or promoting a model in the **Models** tab updates registry metadata and provenance only; `soc-worker` loads the local ONNX weights configured by `SOC_MODEL_PATH`.
- **Native Third-Party Connectors**: Generic HMAC-signed outbound HTTP webhooks are implemented, but native SMS, email, VMS, SIEM, and physical access-control connectors are not wired.

---

## Prerequisites

- **Rust toolchain**: `rustc` and `cargo` (workspace uses Rust Edition 2021; SQLite is bundled via `rusqlite`).
- **For `soc-worker` (live RTSP / HTTPS HLS & MJPEG + YOLO26 ONNX inference)**:
  - `ffmpeg` on `PATH` (for RTSP/RTSPS and HTTPS HLS/MJPEG video decoding).
  - Native **ONNX Runtime** shared library (`libonnxruntime.so.1.23` / `libonnxruntime.so`, or explicit `ORT_DYLIB_PATH`).
  - Local trusted YOLO26 `.onnx` weights containing a `knife` class and at least one firearm class (`firearm`, `gun`, `handgun`, `pistol`, `rifle`, `shotgun`), unless running with `SOC_KNIFE_ONLY=true`.
- **Reverse proxy** (optional, for production TLS): [Caddy](https://caddyserver.com/).

---

## Configuration

Copy `.env.example` to `.env` and export or load the variables before launching `soc-server` and `soc-worker`:

```bash
cp .env.example .env
```

### `soc-server` Environment Variables

| Variable | Required | Default | Notes |
| --- | --- | --- | --- |
| `SOC_HOST` / `HOSTNAME` | No | `127.0.0.1` | Bind address (`SOC_HOST` takes precedence; keep loopback behind Caddy). |
| `SOC_PORT` / `PORT` | No | `3000` | Listen port (`SOC_PORT` takes precedence). |
| `SOC_DB_PATH` / `DATABASE_URL` | No | `./data/soc.db` | SQLite database file path (`SOC_DB_PATH` takes precedence; optional `file:` / `file://` prefix and query string are stripped; parent directories are created automatically). |
| `SOC_EVIDENCE_DIR` | No | `./data/evidence` | Directory for captured JPEG event snapshots, `detections.json`, and camera thumbnails. |
| `SOC_WEB_DIR` | No | *(embedded)* | Optional directory overriding the static `web/` assets embedded into the binary. |
| `SOC_ENV` / `NODE_ENV` | No | `development` | Set to `production` to require an `https://` `APP_ORIGIN` and enable `Strict-Transport-Security: max-age=31536000`. |
| `SOC_USERNAME` | Yes | `operator` | HTTP Basic Auth username for the SOC console and operator APIs. |
| `SOC_PASSWORD` | Yes | *(empty)* | HTTP Basic Auth password (**minimum 24 characters**, otherwise requests return HTTP `503`). |
| `APP_ORIGIN` | Prod only | *(empty)* | Exact browser origin for CSRF checks on mutations (e.g. `https://soc.example.com`). Required and **must use `https://`** in production; optional in development. |
| `SOC_DOMAIN` | Caddy only | *(empty)* | Public hostname used by `Caddyfile`. |
| `INGEST_TOKEN` | For ingest | *(empty)* | Shared Bearer token for `/api/ingest*` and `soc-worker` (**minimum 32 characters**, otherwise ingest returns HTTP `503`). |
| `SOC_CAMERA_DEGRADED_SECS` | No | `30` | Seconds without a heartbeat before an `online` camera transitions to `degraded` (`>= 1`). |
| `SOC_CAMERA_OFFLINE_SECS` | No | `90` | Seconds without a heartbeat before a camera transitions to `offline` (`>= SOC_CAMERA_DEGRADED_SECS`). |
| `SOC_RETENTION_DAYS` | No | *(disabled)* | Optional automatic hourly retention pruning window (`1..=3650` days) deleting aged `ended` tracks, closed (`resolved`/`dismissed`) events + evidence dirs, and audit logs. |
| `SOC_ALLOW_PRIVATE_WEBHOOKS` | No | `false` | Allows loopback/private webhook destinations in non-production dev/test **only**; ignored and forced `false` in production. |
| `SOC_ALLOW_PRIVATE_HTTP_STREAMS` | No | `false` | Allows private/loopback HTTP(S) camera stream URLs (`http://127.0.0.1/...`, `https://127.0.0.1/...`) in non-production dev/test **only**; ignored and forced `false` in production. |

### `soc-worker` Environment Variables & CLI Flags

Every worker option can be passed via environment variable or CLI flag (`soc-worker --help`):

| Env Variable | CLI Flag | Default | Notes |
| --- | --- | --- | --- |
| `SOC_API_BASE` | `--api-base` | `http://127.0.0.1:3000` | Base URL of `soc-server`. Non-loopback hosts **must use `https://`** and cannot contain credentials, query strings, or fragments. |
| `INGEST_TOKEN` | `--ingest-token` | *(empty)* | Machine ingest Bearer token (**minimum 32 characters**). |
| `SOC_MODEL_PATH` | `--model-path` | *(required)* | Local path to trusted YOLO26 `.onnx` weights file. |
| `SOC_KNIFE_ONLY` | `--knife-only` | `false` | Permit weights without firearm classes (knife monitoring only). |
| `SOC_CAMERA_IDS` | `--camera-ids` | *(empty)* | Optional comma-separated subset of registered camera IDs (e.g. `CAM-001,CAM-002`). |
| `SOC_MAX_CAMERAS` | `--max-cameras` | `4` | Maximum concurrent camera workers (`1..=32`). |
| `SOC_CONF` | `--conf` | `0.4` | Minimum detection confidence (`0.4..=1.0`). |
| `SOC_POLL_SECONDS` | `--poll-seconds` | `0.25` | Interval between processed frames per camera (`0.0..=2.0` seconds). |
| `SOC_DEVICE` | `--device` | `cpu` | Target inference execution provider (`cpu`, `cuda`, `cuda:<id>`, `tensorrt`, `tensorrt:<id>`). Logs a warning and falls back to CPU if the requested provider is unavailable. |
| `SOC_INTRA_THREADS` | `--intra-threads` | `1` | ONNX Runtime intra-op thread count per camera session (`1..=64`). |
| `SOC_INTER_THREADS` | `--inter-threads` | `1` | ONNX Runtime inter-op thread count per camera session (`1..=16`). |
| `SOC_IO_BINDING` | `--io-binding` | `false` | Enable zero-copy pre-allocated ONNX Runtime I/O tensor binding when supported by the model. |
| `ORT_DYLIB_PATH` | `--ort-dylib-path` | *(auto-detect)* | Explicit path to `libonnxruntime.so` (searches `libonnxruntime.so.1.23`, `1.23.2`, and system paths by default). |
| `SOC_CLASS_NAMES_PATH` | `--class-names` | *(none)* | Optional fallback JSON class names file (array or object map) if the ONNX model omits `names` metadata. |
| `SOC_CAPTURE_WIDTH` | `--capture-width` | `640` | FFmpeg scaled capture width (`64..=3840`). |
| `SOC_CAPTURE_HEIGHT` | `--capture-height` | `480` | FFmpeg scaled capture height (`64..=2160`). |
| `SOC_SNAPSHOT_INTERVAL_SECONDS` | `--snapshot-interval-seconds` | `30` | Interval between periodic live camera JPEG thumbnail uploads (`5..=3600` seconds). |
| `SOC_ALLOW_PRIVATE_HTTP_STREAMS` | `--allow-private-http-streams` | `false` | Allow private/loopback HTTP(S) camera streams (dev/test **only**; default `false` enforces strict SSRF IP/DNS blocking and requires `https://` for HTTP camera feeds). |

---

## Build & Run

### 1. Build Release Binaries

```bash
cargo build --release --workspace
```

This produces two standalone native binaries:
- `target/release/soc-server` (HTTP API, SQLite WAL engine, and embedded static UI)
- `target/release/soc-worker` (multi-camera FFmpeg RTSP + ONNX Runtime YOLO26 + ByteTrack worker)

### 2. Run `soc-server` (and Optional Caddy TLS Proxy)

```bash
set -a
source .env
set +a

./target/release/soc-server
```

Open `http://127.0.0.1:3000` (or `https://$SOC_DOMAIN` behind Caddy) and authenticate with `SOC_USERNAME` / `SOC_PASSWORD`.

For production TLS termination (with unbuffered SSE streaming via `flush_interval -1` on `/api/stream` and route-aware body limits: `64KB` for ingest JSON, `5MB` for JPEG/PNG evidence uploads, `1MB` for operator routes):

```bash
caddy run --config Caddyfile
```

### 3. Register Cameras & Rules, Then Start `soc-worker`

1. Register an RTSP camera via the machine ingest endpoint (or via the **Cameras** tab in the console):

```bash
curl -X POST http://127.0.0.1:3000/api/ingest/cameras \
  -H "Authorization: Bearer $INGEST_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "cameraId": "CAM-001",
    "name": "Main Entrance",
    "location": "Lobby",
    "streamUrl": "rtsp://camera.local:554/stream1",
    "resolution": "1920x1080",
    "fps": 25,
    "modelTier": "yolo26n-edge"
  }'
```

2. Create detection rules in the **Rules** tab (or via `POST /api/rules`) and optionally define restricted-zone polygons on the camera in the **Cameras** tab. Because the database starts empty, no rules exist until you create them.

3. Launch `soc-worker` with your local YOLO26 ONNX model:

```bash
./target/release/soc-worker \
  --api-base "$SOC_API_BASE" \
  --model-path /path/to/weapon-yolo26.onnx \
  --camera-ids CAM-001
```

---

## API Reference

All operator endpoints and static UI routes require HTTP Basic Auth (`SOC_USERNAME` / `SOC_PASSWORD`). All non-`GET`/`HEAD`/`OPTIONS` operator requests also require a matching `Origin` header, non-`cross-site` `Sec-Fetch-Site`, and `Content-Type: application/json` (except `DELETE`).

### Static Console & Spec (Basic Auth, `ETag` / `If-None-Match` `304`)

- `GET /`, `GET /styles.css`, `GET /app.js`, `GET /logo.svg`
- `GET /spec/yolo26-security-platform.schema.json`

### Operator API (Basic Auth)

| Method & Path | Description |
| --- | --- |
| `GET /api/health` | Service liveness check (`{ "ok": true, "service": "yolo26-soc-server" }`). |
| `GET /api/dashboard` | SQL-aggregated camera health & telemetry, active/escalated track count & list, 24h event metrics & UTC hourly histogram, recent/open alerts, bounded system logs, and active model summary. |
| `GET /api/stream` | Real-time Server-Sent Events (SSE) stream (`Cache-Control: no-cache, no-store`, `X-Accel-Buffering: no`, 15s keep-alive) pushing `event_created`, `event_updated`, `camera_updated`, `track_batch`, `rule_changed`, `model_changed`, `audit_recorded`, `system_log_added`, and `lagged` notices. |
| `GET /api/cameras` | List registered cameras (`streamUrl` is redacted to `""`, includes optional live `telemetry`). |
| `POST /api/cameras` | Register a camera (`id`, `name`, optional `location`, SSRF-checked `streamUrl` accepting `rtsp://`, `rtsps://`, or `https://` HLS/MJPEG, `resolution`, `fps`, `orientation`, `modelTier`, `zones`, `calibration`, `edgeDevice`, `snapshot`). Rejects duplicate IDs or IDs reserved by historical events/tracks (`409`). |
| `GET /api/cameras/{id}` | Camera details (`streamUrl` redacted), active/escalated tracks, and 10 most recent events. |
| `PATCH /api/cameras/{id}` | Update `name`, `location`, `status`, `modelTier`, `zones`, `fps`, or `resolution`. |
| `DELETE /api/cameras/{id}` | Delete a camera, mark its active/escalated tracks `ended`, and evict its in-memory ingest accumulator. |
| `GET /api/events` | Paginated events (`limit` 1–200, `offset` 0–100000) filtered by `severity`, `status` (including `actionable` for `open`+`escalated`), `cameraId`, `type`, and `q` (case-insensitive summary substring). |
| `GET /api/events/export` | Export filtered events (up to 5,000 rows, same filters as `GET /api/events`) as RFC 4180 CSV with spreadsheet formula-injection neutralization (`format=csv`, default) or JSON (`format=json`). |
| `GET /api/events/{id}` | Event detail, associated camera summary (with `zones`), and up to 6 related events on the same camera. |
| `PATCH /api/events/{id}` | Update `status` and/or `notes` (`null` clears notes). Records `acknowledgedBy` (from authenticated Basic Auth principal) and `acknowledgedAt` on `acknowledged` or `resolved`. |
| `GET /api/evidence/{event_id}/{filename}` | Retrieve persisted event evidence artifacts (`snapshot.jpg`, `snapshot.png`, `detections.json`) with strict filename validation and symlink/traversal rejection. |
| `GET /api/evidence/cameras/{filename}` | Retrieve persisted live camera thumbnail JPEGs/PNGs. |
| `GET /api/tracks` | Paginated tracks (`limit`, `offset`) filtered by `status` (`active`, `escalated`, `ended`, `all`), `cameraId`, `objectType`. |
| `GET /api/tracks/{id}` | Track detail and up to 8 related camera events around the track's lifetime. |
| `GET /api/rules` | List rules ordered by `priority DESC, name ASC`. |
| `POST /api/rules` | Create a rule with 1–32 AND conditions (`objectType`, `confidence`, `framesConfirmed`, `associatedPerson`, `zoneType`, `zoneName`, `zoneDwellSeconds`, `afterHours`) and `priority` 1–3. Immediately invalidates ingest rule caches. |
| `PATCH /api/rules/{id}` | Update rule fields or toggle `enabled`. Immediately invalidates ingest rule caches. |
| `DELETE /api/rules/{id}` | Delete a rule. Immediately invalidates ingest rule caches. |
| `GET /api/models` | List model registry versions (newest trained first) and export pipeline stages. |
| `POST /api/models` | Register a model version (`id`, `variant`, `tier`, `formats`, optional `status`, `metrics`, `trainedAt`, `datasetSize`, `notes`). Setting `status: "active"` atomically archives any previously active model. |
| `PATCH /api/models/{id}` | Update model `status` (`active`, `shadow`, `archived`, `training`). Setting `active` atomically archives any previously active model. |
| `GET /api/webhooks` | List configured outbound alert webhooks as `WebhookPublic` (`hasSecret`, `eventTypes`, `lastStatus`, `lastError`, `lastTriggered`, `deliveryCount`, `failureCount`; signing secrets are never returned). |
| `POST /api/webhooks` | Create an outbound alert webhook (`name`, SSRF-validated `url`, optional `enabled`, `minSeverity`, `eventTypes`, `secret`). |
| `PATCH /api/webhooks/{id}` | Update webhook settings, `eventTypes`, or rotate/clear (`null`) the HMAC signing `secret`. |
| `DELETE /api/webhooks/{id}` | Delete an outbound alert webhook. |
| `POST /api/webhooks/{id}/test` | Send a signed (if configured) `webhook_test` connectivity probe through the SSRF-safe DNS-pinned dispatcher and record delivery outcome (`{ ok, statusCode, error }`). |
| `GET /api/audit` | Paginated operator audit trail (`limit`, `offset`, `resourceType`, `actor`) recording authenticated actor mutations across cameras, events, rules, models, webhooks, and maintenance pruning. |
| `POST /api/maintenance/prune` | Prune aged `ended` tracks, closed (`resolved`/`dismissed`) events + validated non-symlink evidence directories, and `audit_logs` older than `retentionDays` (`1..=3650`), returning `PruneReport`. |
| `GET /api/architecture` | Returns `spec/yolo26-security-platform.json` (supports `ETag` / `304 Not Modified`). |

### Machine Ingest API (Bearer `INGEST_TOKEN`, rejects browser `Origin`)

| Method & Path | Description |
| --- | --- |
| `GET /api/ingest/cameras` | Lists registered cameras **including raw `streamUrl`** for `soc-worker` (`404` if none are registered). |
| `POST /api/ingest/cameras` | Upsert a camera with an `rtsp://`, `rtsps://`, or SSRF-checked `https://` (HLS/MJPEG) `streamUrl` (plus loopback `http://` when `SOC_ALLOW_PRIVATE_HTTP_STREAMS=true` in non-production; max `64 KiB` body). |
| `POST /api/ingest` | Ingest a single frame's tracked `observations` (`<= 64` unique `trackId`s, max `64 KiB` body, `capturedAt` within `±15s`, `sha256:` model hash) plus optional `telemetry` (`inferenceMs`, `fps`, `framesDropped`). Runs temporal verification, weapon↔person association, zone evaluation, rule evaluation, SSE broadcast, and async webhook dispatch. |
| `POST /api/ingest/evidence/{event_id}` | Upload a real JPEG/PNG snapshot (max `5 MiB`, magic-byte verified) for an existing event; writes `snapshot.{jpg|png}` and `detections.json` under `SOC_EVIDENCE_DIR` and links `/api/evidence/{event_id}/snapshot.{jpg|png}` onto the event. |
| `POST /api/ingest/cameras/{id}/snapshot` | Upload a live JPEG/PNG thumbnail (max `5 MiB`, magic-byte verified) for a registered camera and updates `camera.snapshot`. |

---

## Testing & Verification

```bash
# Run all unit, SQLite, HTTP server, ONNX Runtime, and FFmpeg tests across the workspace
cargo test --workspace

# Offline test run (when crates are cached locally)
cargo test --workspace --offline

# Lint all workspace crates with warnings denied
cargo clippy --workspace --no-deps --all-targets -- -D warnings

# Verify static console JS syntax and spec JSON files
node --check web/app.js
```

---

## Project Layout

```text
Cargo.toml                          # Rust workspace root (soc-core, soc-db, soc-server, soc-worker)
Caddyfile                           # Reverse-proxy template with TLS, unbuffered SSE (/api/stream), and per-route body limits (64KB / 5MB / 1MB)
.env.example                        # Server & worker environment variable template
crates/
  soc-core/                         # Pure-Rust domain types, validation, SHA-256 auth/CSRF, RFC 2104 HMAC/SSRF webhooks, CSV export, compiled rule engine & Store traits
  soc-db/                           # Tuned SQLite WAL implementation of EngineStore & SocStore (SQL-aggregated dashboard, batched track updates, webhooks, audit logs, watchdog & pruning)
  soc-server/                       # Axum HTTP server, security middleware, ETag/304 static UI, SSE stream, SSRF-safe webhooks, audit trail, export, watchdog/pruning & evidence store
  soc-worker/                       # FFmpeg RTSP capture, native libonnxruntime FFI (ORT_ENABLE_ALL, EP fallback, IO binding), LetterboxScratch, YOLO26 decoding, ByteTrack & async uploader
web/
  index.html                        # Standalone airgap-safe SOC console shell (embedded into soc-server)
  styles.css                        # Dark SOC theme and component styles
  app.js                            # Vanilla ES2020+ UI for all 8 tabs (SSE live mode, interactive polygon editor, shortcuts, zero innerHTML, zero external CDNs)
  logo.svg                          # Console favicon/logo
spec/
  yolo26-security-platform.json         # Reference production architecture specification
  yolo26-security-platform.schema.json  # JSON schema for the architecture specification
```

---

## License / Changelog

- Release history is tracked in [CHANGELOG.md](CHANGELOG.md) via Release Please.
- Usage terms and warranty disclaimer are in [DISCLAIMER.md](DISCLAIMER.md).
