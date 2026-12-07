# quietcord: the whole plan

This file is the handoff: what quietcord must be, the rules of work, what is done, and everything left, in order.
Details of past decisions live in [ARCHITECTURE.md](ARCHITECTURE.md); measurements in [BENCHMARKS.md](BENCHMARKS.md).

> **Account risk.** Third-party clients that log in with a user token break Discord's Terms of Service.
> Accounts can be flagged or banned. Test with an account you can afford to lose.

## 1. The goal

A native Windows 10/11 x64 Discord client in Rust with the lowest possible CPU, RAM, GPU and battery use,
covering the official client's core features.

| Hard requirement | Target |
|---|---|
| Idle, 5 servers loaded | < 60 MB working set, ~0 % CPU |
| Idle wakeups | Gateway heartbeat only (~1 per 41 s); no UI timers, never poll |
| In a video call | < 150 MB working set |
| Minimized to tray | ≤ 30 MB (renderer torn down) |
| Distribution | One static `.exe`, no installer, no VC++ redistributable |
| Stack | No Electron, WebView or JavaScript. Event-driven everywhere |

Release profile: `opt-level=3`, `lto="fat"`, `codegen-units=1`, `panic="abort"`, `strip`, `+crt-static`.

Crates: `model`, `gateway`, `rest`, `app`, `ui` (exist); `voice` (M5), `media` (M6) are created when their
milestone starts. `cache` (SQLite) was planned for M3 and deliberately skipped (see ARCHITECTURE.md, Messaging).

## 2. Rules of work (apply to every milestone)

1. **Benchmark after every milestone** with `bench\bench.ps1` (repeatable), record the rows in `BENCHMARKS.md`.
   **A regression blocks the next milestone.** CI gate: each row may not exceed the previous milestone by more
   than ~10 %, nothing above 60 MB idle, idle context switches ≤ 5/s.
2. **Keep ARCHITECTURE.md current**: each milestone gets a section with its decisions, shortcuts and deferred list;
   anything taken from community docs goes into "Known unverified items".
3. **Tests**: unit tests for logic, integration tests against local fakes (`fake_gateway` example, stub HTTP).
   UI layout is checked headlessly with `cargo run -p ui --example snapshot -- out.ppm`.
4. **Dependencies**: up to ~1 MB compiled on judgment, each one listed with its size in the milestone report;
   bigger needs the owner's OK.
5. **CI** (`.github/workflows/ci.yml`): Linux tests on every push; the Windows benchmark (release build, fake
   gateway, two idle runs, screenshot, gate) runs on manual dispatch only. Don't push while a dispatched
   benchmark is running (the dispatch cancels concurrent runs).
6. Commit and push to `main` as work lands.

## 3. Done

| Milestone | What | Idle WS (no channel / channel open) |
|---|---|---|
| M1 | Gateway (zlib-stream, IDENTIFY/RESUME, heartbeat, zombie detection, backoff), QR + token login, DPAPI token store, REST with rate-limit buckets | 6.6 MB (console) |
| M2 | Slint UI (software renderer, chosen by a measured bake-off vs Win32+D2D): server rail, channels, DMs, permissions, unread/mention badges | 28.5 |
| M3 | Messages: history + older pages, send (exactly once via nonce), edit, delete, reactions (👍 toggle), replies, typing, coalesced acks, markdown subset, safe links | 28.8 / 31.0 |
| M4 | Lazy member list (op 37, sparse model), presence dots, own status (op 3), profile card | 28.9 / 31.9 |
| Catch-up | Avatars, image thumbnails (fetched without token, WIC decode, 8 MB cache), file upload (picker, chip, multipart) | 29.1 / 34.4 |

All of it is tested only against the fake gateway. **Nothing has run against real Discord yet.**

## 4. Next: verify on a real account (needs the Windows PC)

Do this before M5: everything after builds on these shapes.

Setup: Rust via rustup with the MSVC toolchain; Visual Studio Build Tools with "Desktop development with C++".
Then `cargo build --release` and `cargo test --workspace`.

```powershell
target\release\quietcord.exe qr          # log in by scanning with the phone app (or `login` to paste a token)
$env:QUIETCORD_DUMP_READY = "ready.json"; target\release\quietcord.exe console   # capture a real READY
target\release\quietcord.exe             # the window
```

Checklist (ARCHITECTURE.md section 8 has the full table):

- [ ] Refresh build number / versions in `crates/model/src/props.rs` from the current official client.
- [ ] READY: guilds, channels, `read_state`, `user_guild_settings`, `merged_members`, `presences`, `sessions`,
      `capabilities`. Replace the synthetic fixtures in `crates/gateway/tests/fixtures` with a scrubbed real dump.
- [ ] Visible channels match the official client (permission algorithm).
- [ ] Unread badges clear on read (`ack` body `{"token":null}`).
- [ ] Message shapes: create/update/delete, reactions, typing, replies, embeds, attachments.
- [ ] Member list: op 37 shape, SYNC/INSERT/UPDATE/DELETE/INVALIDATE, scrolling a big server.
- [ ] Presence dots on DMs and in the member list; status change sticks for the session.
- [ ] Profile card bio/pronouns (`GET /users/{id}/profile`).
- [ ] Sending a file (direct multipart may be refused for users; fallback is `POST /channels/{id}/attachments`
      then upload to the returned URL, then send with `uploaded_filename`).
- [ ] Thumbnails load (media proxy `width`/`height`), WebP on Windows 10.
- [ ] Scrolling feel, hover bar, composer keys (Enter, Shift+Enter, Esc, Up) with real data.
- [ ] Real benchmark: `bench\bench.ps1` idle with the real account, rows added to BENCHMARKS.md.

## 5. M5: Voice (with DAVE end-to-end encryption)

The largest milestone. New crate `voice`.

Research first (record findings in ARCHITECTURE.md, "Voice and DAVE"):
- DAVE status: is it mandatory for all non-stage voice now, which protocol version.
- Transport encryption modes: `aead_aes256_gcm_rtpsize` / `aead_xchacha20_poly1305_rtpsize` (older modes are gone).
- DAVE implementation: Discord's `libdave` (C++, static link, needs MLS + crypto deps) vs a Rust MLS crate
  (`openmls`) plus our own DAVE framing. Compare by binary size, memory and maintenance; ask if over ~1 MB.
- Opus: libopus built from C (static) vs a Rust port. Echo cancellation: Windows' built-in communications
  processing (capture in `AudioCategory_Communications` mode) before considering WebRTC's APM.

Build:
1. Voice gateway (v8): op 0 IDENTIFY with session/token from the main gateway's `VOICE_STATE_UPDATE` /
   `VOICE_SERVER_UPDATE`, heartbeat, resume, SELECT_PROTOCOL, SESSION_DESCRIPTION.
2. UDP: IP discovery, RTP packets, transport AEAD, keepalive.
3. DAVE: MLS group join/commit/welcome over the voice gateway's DAVE opcodes; per-sender frame encryption.
4. Audio: WASAPI shared mode, **event-driven** capture and render on dedicated threads with MMCSS "Pro Audio";
   Opus 48 kHz 20 ms frames; small jitter buffer; voice activity detection so silence sends nothing.
5. UI: voice channels clickable to join; connected panel (leave, mute, deafen); speaking indicators;
   input/output device choice can wait for M9.
6. Threads exist only during a call (created on join, joined on leave). Idle cost after leaving must return to baseline.

Benchmark: idle (unchanged), in an audio call (new row; budget is part of the 150 MB call target:
audio + Opus + AEC ≈ 8 MB, DAVE/MLS ≈ 2 MB). Fake voice server for CI.

## 6. M6: Camera

New crate `media`.
- Capture with Media Foundation (`IMFSourceReader`), encode with the hardware H.264 MFT (fallback software),
  decode with MF + DXVA. Codecs Discord negotiates: H.264, VP8, VP9, AV1; start with H.264.
- Frames should stay on the GPU. **Open decision:** the Slint software renderer can't show GPU frames without a
  CPU copy; options are a child D3D11 swap-chain window per video tile, or CPU copies at display size. Measure both.
- Video RTP packetization, simulcast/quality requests, DAVE frame encryption for video.
- Benchmark: in a video call, < 150 MB working set.

## 7. M7: Screen share (Go Live)

- Capture with Windows.Graphics.Capture (window or monitor), GPU frames into the M6 encoder.
- Go Live uses its own stream connection (stream create/server update events, separate voice-style server).
- Optional system/app audio via process loopback capture.
- Watching others' streams reuses the M6 decoder.

## 8. M8: Notifications and tray

- Tray icon (`Shell_NotifyIcon`): show/hide, status, quit. Close-to-tray tears down the renderer: target ≤ 30 MB.
- Notifications for mentions and DMs, honouring `user_guild_settings` (muted servers/channels, @everyone
  suppression). Windows toasts need an AppUserModelID (and a Start-menu shortcut for unpackaged apps); fallback
  is a tray balloon.
- Taskbar overlay badge for unread mentions; flash the window on mention.
- Must add no idle wakeups.

## 9. M9: Settings, themes, keybinds

- Settings window: account, voice devices, notifications, appearance, keybinds.
- Light/dark themes (all colours already live in the `Theme` global in `crates/ui/ui/app.slint`).
- Keybinds: in-window shortcuts, plus global push-to-talk and mute (needs key-up: Raw Input with
  `RIDEV_INPUTSINK`, not `RegisterHotKey`).
- Persist the chosen status and other settings Discord stores in protobuf settings
  (`PATCH /users/@me/settings-proto/1`).
- Local config file next to the token in `%APPDATA%\quietcord`.
- Decide here whether search/offline history justifies the SQLite `cache` crate.

## 10. Backlog (deferred, tracked)

Messaging: emoji picker (button only toggles 👍), custom emoji and sticker images, message search and jump,
mention autocomplete, spoiler reveal, read-only channel composer state, capping scroll-back memory.
Members: non-friend DM presence, member search, gradient role colours, mutual servers/friends on the card.
Images: DM-list avatars, server icons, animated avatars/GIFs (first frame only now), drag-and-drop and paste of
files, several files per message, upload progress, retrying failed images.
Login: QR code drawn in the window (now in the terminal).
Infra: thread count noted in M4 (7 vs 5) resolved itself in the catch-up run (6); keep an eye on it.
