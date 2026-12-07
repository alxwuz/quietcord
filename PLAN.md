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
| Live check (PC, 2026-12-07) | Real READY parsing fixed (bare-array `read_state`/`user_guild_settings`), acks, profile card, reactions per emoji, server icons, embeds as cards, system messages, channels under hidden categories, drawn icons, `QUIETCORD_TRACE`, batched sidebar refreshes | real account, 10 servers: ~33 MB WS, ~10 MB private, ~0 % CPU, 0.4 ctx/s |

| M5 (voice) | Voice gateway v8, UDP + AES-256-GCM transport, DAVE v1 (`davey`, verified against official clients), WASAPI audio + Opus (`rusty-opus`), voice channels and DM calls (start/ring/join), mute/deafen, speaking line | real: idle 44.1 MB WS / 9.5 MB private, ~0 % CPU, 0.4 ctx/s; in call 45.5 MB / 10.6 MB, 1.3 % CPU |

CI rows use the fake gateway; the last rows are a real account on a home PC (see BENCHMARKS.md, not comparable with CI).

**Closed:** M5's higher idle working set is shared pages from the larger image, not the client's memory
(private working set unchanged; same-day +7 %, BENCHMARKS.md "M5 idle re-check"). Compare builds on the same day
and report private working set too. Optional: stop the render stream while nobody talks (removes ~100
wake-ups/s in calls).

## 4. Real-account verification (needs the Windows PC)

Mostly done on 2026-12-07 (ARCHITECTURE.md section 8, "Verified live"): QR login, READY, acks, op 37 member
list, presence, profile, multipart upload, media proxy + WebP (Windows 11), messages and reactions.

Setup on a PC: Rust via rustup with the MSVC toolchain; Visual Studio Build Tools with "Desktop development
with C++". Then `cargo build --release` and `cargo test --workspace`.

```powershell
target\release\quietcord.exe qr          # log in by scanning with the phone app (or `login` to paste a token)
$env:QUIETCORD_TRACE = "trace"; target\release\quietcord.exe console   # save scrubbed first payloads per event/route
target\release\quietcord.exe             # the window
```

Still open:

- [x] `CLIENT_VERSION` (1.0.9271, updater manifest) and `CLIENT_BUILD_NUMBER` (686755, web bundles) refreshed
  2026-12-07; sources are in `props.rs`.
- [ ] `NATIVE_BUILD_NUMBER`, `ELECTRON_VERSION`, `CHROME_VERSION`: still old guesses; need a PC with the official
  desktop client installed (read its user agent / super properties).
- [x] Read-only channels: the composer is disabled with the official wording and no typing is sent
  (`Store::can_send`, same permission code as visibility).
- [ ] Visible channels match the official client in every server (channels under hidden categories fixed;
  a per-server side-by-side comparison is still to do).
- [x] `MESSAGE_UPDATE` (full message object) and `TYPING_START` (DMs: only `channel_id`/`user_id`/`timestamp`,
  no `member`; name now taken from the DM's recipients) verified from traces.
- [ ] Long scroll-back sessions: watch for scroll drift.
- [ ] WebP thumbnails on Windows 10.

## 5. M5: Voice (with DAVE end-to-end encryption) — done 2026-12-07

Built and verified live (see section 3 and ARCHITECTURE.md, "Voice and DAVE"). Not done within M5: device
switching/reopen when a headset is unplugged (the audio thread stops; the call stays up), input/output device
choice and input sensitivity (M9), others in a voice channel listed in the sidebar, own speaking indicator,
`IAcousticEchoCancellationControl` reference selection. The text below is the original plan.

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

## Order from here (owner, 2026-12-07)

Camera is low priority; screen sharing matters. So: **UI overhaul (9b) now**, then **M7 screen sharing**, which
builds the video pipeline M6 planned (hardware H.264 encode/decode, display tiles; the M6 RTP and signalling work
is done) with screen capture as its source, then camera (M6's remaining part: mostly a different capture source),
then M8, M9.

**Update (owner, 2026-12-07):** the UI overhaul paused after three passes (message grouping and day separators;
drawn icons, channel rows, header, composer, user panel; voice channels listing their members). Core features
first: **M7 screen sharing now**, then M8, M9; the overhaul's remaining items resume after that.

## 9b. UI overhaul (owner request, 2026-12-07: "make the UI much better")

A visual-quality pass over everything built so far, measured like any milestone (idle must not regress:
software renderer, no animations that tick while idle, hover states only on input).
- Message list: grouping of consecutive messages by author (one avatar + name per group, compact follow-ups),
  hover timestamps, day separators, proper reply previews, embeds and attachments aligned to the text column.
- Spacing and type scale: one consistent spacing grid, font sizes and weights; truncation everywhere.
- Server rail: icon pills with selected/hover morph, unread pips, mention badges, separators, DM button.
- Channel list: category collapse, voice channels listing who is in them (with speaking rings), selected/unread
  states; DM list with avatars and presence.
- Composer: rounded input, attachment chips, reply/edit banners, emoji/attach buttons with drawn icons.
- Voice panel and user panel: avatar, status, mute/deafen/settings with drawn icons; connected-call card.
- Member list and profile card: banners/accent colours, role colours, cleaner sections.
- Icons: one drawn icon set (no font glyphs), consistent sizes and colours.
Also fix: Reply is offered on system messages (Discord refuses it: "Cannot reply to a system message").

## 10. Backlog (deferred, tracked)

Messaging: emoji picker (button only toggles 👍), custom emoji and sticker images, message search and jump,
mention autocomplete, spoiler reveal, read-only channel composer state, capping scroll-back memory.
Members: non-friend DM presence, member search, gradient role colours, mutual servers/friends on the card.
Images: DM-list avatars, animated avatars/GIFs (first frame only now), drag-and-drop and paste of
files, several files per message, upload progress, retrying failed images.
Login: QR code drawn in the window (now in the terminal).
Infra: thread count noted in M4 (7 vs 5) resolved itself in the catch-up run (6); keep an eye on it.
