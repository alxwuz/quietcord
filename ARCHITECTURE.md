# quietcord architecture

A native Windows 10/11 x64 Discord client. The overriding goal is the lowest
possible CPU, RAM, GPU and battery use while supporting the official client's
core features. Every choice below is justified against that goal.

> **Account risk.** Third-party clients that log in with a user token are against
> Discord's Terms of Service. Accounts can be flagged or banned; use one you can
> afford to lose.

## 1. Targets and how they are checked

| Scenario | Target | Checked by |
|---|---|---|
| Idle, 5 servers loaded | < 60 MB working set, ~0 % CPU | `bench/bench.ps1` |
| Idle wakeups | Gateway heartbeat only (1 per ~41 s), no UI timers | `bench/bench.ps1` (context switches/s) |
| In a video call | < 150 MB working set | `bench/bench.ps1` (from milestone 6) |
| Distribution | One static `.exe`, no installer, no VC++ redistributable | `+crt-static`, release profile |

Results go in `BENCHMARKS.md` after every milestone. A regression blocks the next milestone.

## 2. Decisions

| Area | Choice | Why (cost to the budget) |
|---|---|---|
| Async runtime | tokio **current-thread** | **Deviation** from "multi-thread, 2 workers". The network side is one socket and occasional REST calls; it never needs parallelism. A current-thread runtime has no idle worker threads, no work-stealing and no cross-thread wakeups. Real-time media runs on dedicated OS threads (section 5), not on tokio. Revisit only if a profile shows the reactor thread saturated. |
| TLS | rustls + **ring**, OS certificate verifier (`rustls-platform-verifier`) | No OpenSSL, no aws-lc C/CMake/NASM build. The platform verifier uses Windows CryptoAPI, so no root store is bundled in the binary or loaded into RAM. One `ClientConfig` is shared by gateway and REST. *Trade-off:* rustls marks the ring provider deprecated because it has no post-quantum key exchange (X25519MLKEM768). Move to aws-lc-rs once it builds on Windows without an extra toolchain. |
| WebSocket | tokio-tungstenite (`__rustls-tls` feature, our own connector) | Avoids the `rustls-native-certs` / `webpki-roots` features, which would load or embed a second root store. |
| HTTP | reqwest (rustls, no provider, `json`) | Required by the stack. One pooled connection with a 30 s idle timeout, so no socket is held open while quiet. ~460 KB of code; if that matters later, hyper alone would do. |
| Transport compression | `zlib-stream` via flate2/miniz_oxide | Pure Rust, ~40 KB. zstd-stream would mean the C zstd library (~1 MB). At idle the gateway sends one ACK per ~41 s, so zstd's faster decoding cannot show up in idle CPU. READY is the only big message; its buffer is released afterwards (`inflate.rs`, 64 KB cap kept). |
| JSON | serde_json, two-step borrowed parse | The envelope is parsed with `d` as a borrowed `&RawValue` (no tree, no copy). Only handled events are deserialized into structs; unknown fields are skipped with `IgnoredAny`. simd-json needs a mutable copy of every message and more code, for a gain that only matters at bot scale. |
| Intents | **none sent** | Intents exist only for bot accounts; a user IDENTIFY with `intents` is anomalous. The equivalent lever for users is the `capabilities` bitfield: we set `DEDUPE_USER_OBJECTS`, which shrinks READY by listing each user once. |
| Login | Token paste or **QR code** (remote auth v2) | Email/password triggers hCaptcha, which needs a browser, which the constraints forbid. QR login is the official desktop flow: no password, MFA prompt or captcha. The QR code is drawn in the terminal now and in the UI later. |
| Token storage | DPAPI (`CryptProtectData`) in `%APPDATA%\quietcord\token.bin` | The token is a full account credential. DPAPI binds it to the Windows user with no key management on our side. |
| UI | **Slint 1.19, winit backend, software renderer** (see "UI decision" below) | Measured against raw Win32 + Direct2D/DirectWrite: half the private memory and a tenth of the idle wakeups, with IME and accessibility included. Costs a ~9.6 MB `.exe` (size is not a budget item). The femtovg/OpenGL renderer is deliberately not compiled in. |

### Dependency policy (standing decision)

The original rule was "ask before adding anything over ~500 KB". The owner has
since delegated this: add dependencies up to ~1 MB compiled on judgment, and
list each one (with its size) in that milestone's report. Anything larger needs
asking. QR login's RSA libraries (~600 KB) are approved and stay.

## UI decision (milestone 2)

Two prototypes rendered the same scene: 10,000 messages (author line + wrapped body, Segoe UI 14),
a text-shaping line (color emoji with skin tone, flag, Japanese, Arabic RTL, combining accent),
a self-scrolling test, and a worker thread posting one new message every 10 s through the real
wake path. Measured on a GitHub `windows-latest` runner (no GPU: Direct2D used its software
rasterizer, Slint its software renderer), so **every number is provisional** until re-run on real hardware.

| | Slint (software) | Win32 + Direct2D/DirectWrite + RichEdit |
|---|---|---|
| Idle private memory | 8.5 - 10.8 MB | 19.0 - 20.8 MB |
| Idle working set | 27 - 30 MB | 41 - 46 MB |
| Idle context switches/s | 0.4 | 3.0 - 6.0 |
| Idle CPU | 0.0 % | 0.0 - 0.05 % |
| Frames painted while idle | not measurable (Slint exposes no hook with the software renderer) | 0 (5 total, all at startup) |
| CPU while self-scrolling | 9.7 % | 11.4 % |
| `.exe` size | 9.6 MB | 0.25 MB |
| Text shaping | emoji + skin tone, CJK, Arabic RTL, combining mark correct; flag shows as "JP" | identical (Windows draws flags as letters in Segoe UI) |
| IME, clipboard, screen reader | included (winit + Slint accessibility) | RichEdit gives IME/clipboard; the list would need a hand-written UI Automation provider |

Pass/fail criteria were: idle working set, idle context switches (composer focused and unfocused),
idle frames, scroll CPU, `.exe` delta, shaping, IME and accessibility. **They were written down after
the first measurement run, not before** (the advisor asked for the reverse order); the numbers above
come from the second run, after fixing two bugs in my own prototype code (a layout recompute per
message that cost the Win32 build 1 % idle CPU, and a hidden window in screenshots).

Slint wins on the criteria that matter at idle. Open risks, to re-check on real hardware:
1. Software rendering means scrolling costs CPU (about 10 % of one core during continuous scrolling on the runner); a GPU Direct2D path would offload it. Idle is unaffected.
2. The 9.6 MB binary is dominated by Slint and its font stack.
3. Milestone 8 needs the renderer's memory released when hidden to tray; Slint's behaviour here is untested.
4. No idle frame counter for Slint; idle is inferred from 0 % CPU and 0.4 ctx/s.

## 3. Crates

| Crate | Status | Responsibility |
|---|---|---|
| `model` | milestone 1 | Wire types: envelope, opcodes, close-code policy, client properties. No I/O. |
| `gateway` | milestone 1, 4 | Main gateway (connect, IDENTIFY/RESUME, heartbeat, zombie detection, backoff), zlib-stream, QR remote auth. Outgoing commands (op 3 presence, op 37 subscriptions) queue until the session is established. |
| `rest` | milestone 1, 3 | HTTP client with client headers, per-route rate-limit buckets + global limit (`limiter.rs`), message endpoints (history, send, edit, delete, typing, ack, react). |
| `app` | milestone 1-3 | Binary: CLI, token store, the state store (`store.rs`), the state task's logic (`session.rs`), store -> UI rows (`view.rs`), message markdown (`markdown.rs`), local time (`clock.rs`), safe link opening (`open.rs`). |
| `cache` | milestone 3 | SQLite (rusqlite) for messages, plus a capped in-memory LRU. **Skipped in milestone 2 on purpose:** READY resends all guild/channel metadata on every connect, so caching it would add a dependency and ~6 MB for no startup gain. |
| `ui` | milestone 2-4 | Slint window: server rail, channel list, DM home, badges, message list, composer, member list, user panel + status menu, profile card. Owns no state; takes `Update`s, emits `Intent`s. `examples/snapshot.rs` renders it headlessly (software renderer) for layout checks without a display. |
| `voice` | milestone 5 | Voice gateway, UDP, encryption, DAVE, Opus, WASAPI. |
| `media` | milestone 6 | Media Foundation encode/decode, camera, Windows.Graphics.Capture. |

Crates are created when their milestone starts, not before.

## 4. Data flow and ownership

```
gateway task ──Event(raw JSON)──▶ state task (owns ALL client state) ──Diff──▶ UI thread
     ▲                                  │   ▲                                   │
     └──────── commands ────────────────┘   └────────── user intents ───────────┘
                                         rest calls (spawned on the same runtime)
```

* One task owns the state. Everything else talks to it through bounded `mpsc`
  channels. No `Arc<Mutex<_>>` around shared state.
* The gateway forwards each dispatch as `(name, Box<RawValue>)`. The state task
  parses only what it handles; everything else is dropped without parsing.
* Backpressure: channels are bounded (64). A stalled consumer stalls the gateway
  reader, which also stalls heartbeats, so the state task must never block. Slow
  work (SQLite writes, image decoding) goes to its own thread.

## 5. Threads (planned end state)

| Thread | Priority | Wakes when |
|---|---|---|
| UI (main) | normal | Window messages, diffs from the state task |
| tokio current-thread | normal | Socket data, heartbeat timer |
| SQLite writer | below normal | Batched writes from the state task |
| Image decode | idle | A visible image needs decoding (decoded at display size) |
| Audio capture and render | MMCSS "Pro Audio" | WASAPI event (shared mode, event-driven) |
| Video encode and decode | MMCSS "Playback"/"Capture" | Media Foundation async callbacks |

Threads that exist only during a call are created on join and joined on leave.

## 6. Resource budget

Idle, 5 servers, window visible:

| Component | Working set |
|---|---|
| Process baseline (image, CRT, runtime) | 5 MB |
| TLS, sockets, inflate buffers (READY spike released) | 2 MB |
| State store (guilds, channels, roles, read states, members seen) | 8 MB |
| SQLite (page cache capped at 4 MB) | 6 MB |
| Image and emoji RAM cache (LRU, hard cap) | 10 MB |
| UI renderer (device, swap chain, glyph atlas) | 20 MB |
| Headroom | 9 MB |
| **Total** | **≤ 60 MB** |

Minimized to tray: the renderer is torn down, so the target is ≤ 30 MB.

Video call, added on top of idle:

| Component | Working set |
|---|---|
| Audio: WASAPI buffers, Opus, AEC/NS/AGC | 8 MB |
| DAVE / MLS state | 2 MB |
| Video encode and decode (frames stay on GPU; CPU-side staging only) | 50 MB |
| Headroom | 30 MB |
| **Total** | **≤ 150 MB** |

**Milestone 1 (console):** ≤ 12 MB working set idle, CPU ≈ 0, wakeups only for heartbeats.

## Messaging (milestone 3)

* **One channel in memory.** The store holds the *open* channel's messages only (live growth is capped at 300;
  scrolling back through history is not capped yet). Opening a channel drops the previous
  window; reopening re-fetches 50 messages. No SQLite yet: a fetch of 50 messages is one request, and a
  cache adds a dependency and ~1 MB+ for a gain only offline use would show. Revisit in M9 if search/offline is wanted.
* **Sending** shows the message at once as *sending* with a client nonce. The gateway's `MESSAGE_CREATE`
  (carries the nonce) and the REST reply race; whichever arrives first replaces the local row, the other is
  a no-op, so the message appears exactly once (unit- and integration-tested both orders). A failure keeps the
  row, marked *failed*, until the user removes it.
* **No inline awaits.** REST calls are spawned tasks; results return to the state task over a channel
  (`session::Done`). The state task never blocks on the network, so heartbeats/gateway reads are never stalled by a slow REST call.
* **Typing** is one `sleep_until(earliest expiry)` in the state loop; no timers per user, no polling. Outgoing
  typing is throttled to once per 8 s per channel.
* **Rendering.** Message text is converted to the markdown subset Slint's `StyledText` supports
  (`markdown.rs`): all literal punctuation is escaped, so message content can never inject markup, and masked
  links (`[text](url)`) are shown as `text (url)` and are not clickable. Only plain `http(s)` URLs are clickable;
  `open.rs` re-checks the scheme before `ShellExecuteW`. Unsupported syntax (headings, quotes) is approximated
  with prefixes. If `StyledText` rejects the markdown, the plain text is shown instead.
* **Lists** are Slint's virtualized `ListView`: only visible rows exist as widgets, and row heights are variable.
  The view sticks to the bottom only if it was at the bottom when a message arrived; loading older history
  keeps the former first row in view.
* **Wake-ups.** Everything the state loop waits for is a deadline (`Session::deadline`: the earliest typing expiry or the
  coalesced ack, at most one `ack` call per 2 s). The composer is focused only after the user clicks a channel, never programmatically:
  a focused `TextInput` arms the platform's caret-blink timer (~2 wake-ups/s, measured in the headless harness), so the
  idle benchmark runs unfocused and any focused-composer cost is recorded as its own row.
* **Times** are converted to local time with `SystemTimeToTzSpecificLocalTime` (UTC off Windows).

Deferred inside milestone 3 (tracked, not forgotten): emoji picker (the reaction button toggles 👍), custom-emoji and
sticker images, message search/jump, mention autocomplete, spoiler reveal, read-only channel composer state
(a 403 is shown as a notice), per-row keyboard actions (Up arrow edits the last own message).

## Members, presence, profiles (milestone 4)

* **Member list = Discord's lazy list.** Opening a guild channel sends op 37 (`GUILD_SUBSCRIPTIONS_BULK`) for that
  channel with row ranges; the server answers with `GUILD_MEMBER_LIST_UPDATE` (SYNC / INSERT / UPDATE / DELETE /
  INVALIDATE by row index). Ranges are `[0,99]` plus the 100-row chunk in view and the next one, re-sent only when
  the chunk changes (`session::member_ranges`). Nothing is fetched per member.
* **Sparse rows.** The store keeps only received rows (`BTreeMap<index, item>`) and the list length (from the
  groups). The UI uses a custom Slint `Model` over the same sparse map, so a 100 000-member server costs the
  ~300 rows Discord sends, not 100 000 placeholders; unknown rows render as grey bars. If ops do not add up to
  the groups' total, the UI is resynced wholesale instead of drifting.
* **Presence.** Friends' presence comes from READY `presences` and READY_SUPPLEMENTAL `merged_presences.friends`,
  then `PRESENCE_UPDATE`; it drives the dots on one-to-one DMs. Guild presence comes inside the member list
  (and `PRESENCE_UPDATE` with a `guild_id` for listed members). No presence is stored for anyone else.
* **Own status.** Read from READY `sessions`; changed with op 3. This sets the session's status only; Discord saves
  the preferred status in the protobuf settings, which we do not write yet (shortcut).
* **Profile card.** Opens at once from what the member list holds (name, roles, status, activity); bio and pronouns
  follow from one `GET /users/{id}/profile` per click. The rows are fixed-height (40 px) so the scroll position
  maps to a row index without measuring.

Deferred: the DM list's own lazy presence for non-friends,
member search, role colours from gradient roles, mutual servers/friends on the card, persistent status (settings proto).

## Images and uploads (catch-up after milestone 4)

* **Only what is on screen.** A row asks for its images (avatar, one thumbnail) when it is created or
  recycled and its image is still empty; Slint's `ListView` creates rows only for the visible part, so
  scrolling 300 messages fetches what is looked at, once. Each URL is requested once per session.
* **Server-sized copies.** Avatars come from the CDN at `?size=64` (128 on the profile card); thumbnails from
  the media proxy with `width`/`height` at twice the display size (≤ 320×240 logical). Only media-proxy URLs
  are fetched: an embed's original image URL is a third-party host that would learn the user's IP.
* **No token off-site.** Media is fetched by `Rest::media`, which never sends `Authorization`, and is capped at
  8 MB per image.
* **Decode with WIC** (Windows Imaging Component, part of Windows) on tokio's blocking pool, scaled to the exact
  physical pixel size the row shows, then handed to the UI as RGBA. No codec crates in the binary; the
  `windows` crate was already compiled for the accessibility layer, so this adds features, not a dependency.
  At most 4 images download/decode at once.
* **Memory.** Decoded images are cached in the UI (8 MB budget, oldest evicted). Rows on screen hold their
  own references, so the cache bounds only what is kept for rows coming back into view. Thumbnail sizes come
  from the message metadata, so rows do not jump when an image arrives.
* **Uploads.** The composer's `+` opens the system file dialog (`GetOpenFileNameW`); the file shows as a chip
  and goes out with the next message as `multipart/form-data` (`payload_json` + `files[0]`). Local limit
  25 MB; Discord enforces the account's real limit (413 is shown as "too large for your account").

* **Embeds** (added 2026-12-07) render as cards: colour bar, author (or provider), title (a link when it has an
  http(s) url), description and field values through the same safe markdown as messages, footer. Image-only
  embeds make no card; their image is the row's one thumbnail, as before.
* **Server icons** (added 2026-12-07) use the same path: the rail asks for `icons/{id}/{hash}.png?size=96`
  when a button is created; initials show until it arrives.
* **Reactions** are chips that toggle that exact emoji (`Emoji::api_key`: unicode, or `name:id`).
  Custom emoji show as `:name:`; there is no emoji picker (the bar's button adds 👍).
* **Profile card** also opens from a message author (avatar or name); for someone not in the loaded
  member list it shows the author object and, for friends, their presence.

Deferred: DM-list avatars, custom-emoji/sticker images, an emoji picker, animated avatars/GIFs (first frame only),
drag-and-drop and paste of files, more than one file per message, upload progress.

## 7. Protocol notes

Sources: the official Discord developer docs (bot gateway) plus community
reverse-engineering for user-account specifics (marked *unofficial*).

### Main gateway

* URL `wss://gateway.discord.gg/?v=9&encoding=json&compress=zlib-stream`. v9
  matches the official client.
* Lifecycle: HELLO (op 10, `heartbeat_interval`), then IDENTIFY (op 2) or
  RESUME (op 6 with `session_id` and last `seq`). READY carries `session_id` and
  `resume_gateway_url`; resumes must go to that URL.
* Heartbeat: the first beat at `interval × random[0,1)`, then every interval,
  with `d` = last seq. If no ACK (op 11) arrives before the next beat, the
  connection is a zombie: drop it and resume. A server op 1 is answered at once.
* Op 7 RECONNECT: resume immediately. Op 9 INVALID_SESSION: `d = true` means
  resume; otherwise wait a random 1–5 s and identify again.
* Close codes: 4004 and 4010–4014 are fatal (no reconnect; 4004 clears the
  stored token). 4007 and 4009 mean identify again. Anything else means resume.
* Backoff: the first retry after a healthy session is immediate. Each
  connection that fails before READY/RESUMED doubles the delay (1, 2, 4 … 60 s,
  with 50–100 % jitter).
* *Unofficial:* user IDENTIFY sends `capabilities`, `properties` (desktop
  client fingerprint), `presence`, `compress: false` and `client_state`, and no
  `intents`.
* zlib-stream: one inflate context for the connection; a message is complete
  when the buffer ends with `00 00 FF FF`, and may span several frames.

### Remote auth (QR login), *unofficial*

`wss://remote-auth-gateway.discord.gg/?v=2`, which needs `Origin: https://discord.com`
and a User-Agent. Steps:

1. Server `hello`; client `init` with a base64 SPKI RSA-2048 public key.
2. Server `nonce_proof` (RSA-OAEP-SHA256-encrypted nonce); client replies with base64url(SHA-256(nonce)).
3. Server `pending_remote_init` with a fingerprint; the QR code is `https://discord.com/ra/<fingerprint>`.
4. Server `pending_ticket`: an encrypted `id:discriminator:avatar:username`.
5. Server `pending_login` with a ticket; client calls `POST /api/v9/users/@me/remote-auth/login {ticket}`, receives `encrypted_token`, and decrypts it with the private key.

Heartbeat: `{"op":"heartbeat"}` every interval. `cancel` means the user declined on the phone.

### REST

* Base `https://discord.com/api/v9`. Headers: the desktop User-Agent,
  `X-Super-Properties` (base64 of the same properties as IDENTIFY) and
  `X-Discord-Locale`.
* 429: wait `retry_after` from the body (falling back to the header, capped at
  60 s) and retry up to 3 times. Since milestone 3 every request first takes a slot from
  `limiter.rs`: route key = method + path with minor ids replaced (major ids channel/guild/webhook
  kept), buckets shared by `X-RateLimit-Bucket` hash, `Remaining`/`Reset-After` honoured, global 429 respected.
* A captcha response (`captcha_key` in the body) surfaces as `Error::Captcha`;
  we never try to solve one.

### Voice and DAVE (M5 research, 2026-12-07)

Sources: Discord developer docs, voice connections + opcodes pages; the DAVE protocol spec
(github.com/discord/dave-protocol, `protocol.md`, revision 1.1.4) and daveprotocol.com; the `davey` and
`rusty-opus` repositories and docs. Items marked *(impl)* come from implementations, not the spec: verify
against libdave or a capture before relying on them.

**Status.** DAVE is **required**: since early March 2026 every DM, group DM, voice channel and Go Live call
needs a DAVE-capable client; the voice gateway closes with **4017 "E2EE/DAVE protocol required"** otherwise.
(Press reports say Stage channels are exempt; the developer docs do not mention Stage.) Voice therefore
cannot ship without DAVE: there is no useful "transport-only first" step.

**Verified live (2026-12-07, DM call with two other people on official clients).** Voice gateway v8
identify/Ready, UDP IP discovery behind a home router, `aead_aes256_gcm_rtpsize`, DAVE v1 with `davey`: our
key package (op 26) accepted; we committed the initial group from the external sender's proposals
(op 27 → our op 28 → op 29 transition 0); a third member's add went through a staged transition
(op 29 tid 1 → our op 23 → op 22); both participants' audio decrypted (transport + DAVE). Privacy code
generated. `POST /channels/{id}/call/ring` returns 204. Also seen: ops 15 (media sink wants), 18 and 20
(not documented; ignored), empty RTP payloads between frames (skipped). A voice-channel join with nobody
else connected gets the external sender but no proposals (no group until someone joins), as expected.

**Voice gateway (v8).** `wss://<endpoint>?v=8` (endpoint from `VOICE_SERVER_UPDATE`, no scheme; omitting
`v` or < 4 is rejected). Flow: main gateway op 4 → wait for **both** `VOICE_STATE_UPDATE` (session_id) and
`VOICE_SERVER_UPDATE` (token, endpoint; never cache) → op 0 Identify `{server_id, user_id, session_id, token,
max_dave_protocol_version: 1}` → op 8 Hello (`heartbeat_interval`) → op 2 Ready (`ssrc, ip, port, modes`) →
UDP IP discovery (74-byte packet: type 0x1/0x2, length 70, ssrc, 64-byte address, port; big-endian) →
op 1 Select Protocol (once per session, else 4006) → op 4 Session Description (`mode`, 32-byte
`secret_key`, `dave_protocol_version`) → op 5 Speaking (required before audio). v8 heartbeats carry
`seq_ack` (last `seq` received; -1 if none); op 7 Resume carries `seq_ack`; resume keeps the selected
protocol. Close codes 4014/4021/4022 mean do not reconnect.

**Transport encryption.** `aead_aes256_gcm_rtpsize` (preferred) and `aead_xchacha20_poly1305_rtpsize`
(required: always offered); everything else is gone since 2024-11-18. A 32-bit incrementing counter is
appended after the ciphertext and stripped before decrypting; the RTP header up to and including CSRCs and
the extension preamble stays clear (SRTP rules, RFC 3711 3.1). *(impl)* AES-GCM nonce = the 4-byte counter
then 8 zero bytes; AAD = that clear header. **Choice: AES-256-GCM through `ring`**, already compiled for
TLS, so transport crypto adds no dependency. XChaCha20 is only needed if a server ever stops offering AES.
RTP: `0x80`, payload type `0x78`, seq/timestamp/ssrc big-endian; Opus 48 kHz stereo 20 ms; send five
silence frames `F8 FF FE` before stopping.

**DAVE (protocol version 1).** MLS (RFC 9420) ciphersuite 2, `DHKEMP256_AES128GCM_SHA256_P256`, basic
credentials whose identity is the 8-byte big-endian user id; the voice gateway is the MLS external sender
(op 25). Opcodes: 11 clients connect, 13 client disconnect, 21 prepare transition, 22 execute transition,
23 ready for transition, 24 prepare epoch (epoch 1 = new group), 25 external sender*, 26 key package*,
27 proposals*, 28 commit+welcome*, 29 announce commit*, 30 welcome*, 31 invalid commit/welcome
(* binary: `[seq u16 BE (server→client only)] opcode u8 payload`). Keys switch only on op 22 (or at once
for transition id 0); old keys kept 10 s. Media frames: AES-128-GCM per sender, base secret
`MLS-Exporter("Discord Secure Frames v0", sender id LE, 16)`, ratchet per RFC 9420 9.1; frame =
ciphertext ‖ 8-byte truncated tag ‖ ULEB128 nonce ‖ ULEB128 clear ranges (none for Opus) ‖ 1-byte
supplemental size ‖ `FA FA`; generation = top byte of the 32-bit nonce. Opus is fully encrypted; the
silence frame `F8 FF FE` passes through. Downgrade to version 0 (passthrough) happens when a
non-DAVE client joins; verification codes come from the epoch authenticator / pairwise scrypt fingerprint.

**DAVE implementation: `davey` (proposed).** Rust, MIT, by Snazzah; 0.2.0 (2026-11-02), active (fixes on
2026-12-02), ~29k downloads/month, backs the npm/PyPI bindings, tracks libdave closely ("parity with libdave"
in release notes). Built on openmls 0.8 with **pure RustCrypto** (`openmls_rust_crypto`); its only C option
(aws-lc) is off by default. API maps 1:1 onto the opcodes above (`DaveSession::new / set_external_sender /
create_key_package / process_proposals / process_welcome / process_commit / prepare_transition /
execute_transition / encrypt_opus / decrypt / voice_privacy_code`). Risks: young, thin docs, master ahead of
the release (pin a version). Alternative, `libdave` (Discord's C++, MIT): authoritative, but a C++ build with
its own MLS and crypto stack (an OpenSSL/BoringSSL-class dependency), against the "no C toolchain beyond MSVC
CRT, no OpenSSL" choice made for TLS. Writing DAVE on bare openmls ourselves is the third option: most code,
most risk, same dependency tree as `davey`.

**Opus: `rusty-opus` (proposed).** Pure Rust (BSD-3-Clause), encoder and decoder (SILK/CELT/hybrid),
**zero dependencies**, runtime-dispatched SIMD, decoder bit-exact on the RFC 6716/8251 vectors, encoder
interoperable with libopus (author-reported PEAQ parity except low-rate VoIP mixed content). f32 PCM API;
bitrate, FEC, DTX, complexity as fields. 1.2.1 (2026-11-23). Alternative: libopus (C, reference quality)
via a prebuilt static `opus.lib`, avoiding CMake at build time but adding a C artifact to the build.

**Echo cancellation: Windows' own.** Open the capture stream in `AudioCategory_Communications`; on Windows 11
22540+ `IAcousticEchoCancellationControl` sets the reference render endpoint. No dependency; works only where
the OS knows the render path (not reliably for USB/Bluetooth headsets, which rarely need it). Noise
suppression and AGC: the same communications processing where the driver offers it; WebRTC APM only if
measured need.

**Binary size (measured 2026-12-07).** A throwaway crate with quietcord's release profile (fat LTO, one
codegen unit, `panic=abort`, strip, static CRT), calling each library's real API so nothing is dropped:

| Build | `.exe` bytes | Added |
|---|---|---|
| baseline | 216,576 | |
| + `rusty-opus` 1.2 (encode, decode, PLC) | 1,085,440 | +849 KiB |
| + `davey` 0.2 (session, key package, proposals/welcome/commit, encrypt/decrypt, privacy code) | 1,931,776 | +1.64 MiB |

Inside quietcord the cost will be somewhat lower (SHA-2, `rand` and RSA-era primitives are already compiled).
`rusty-opus` is under the ~1 MB judgment line; `davey` is over it and needs the owner's OK. Memory per call
is not measured yet (expected small: one MLS group, one ratchet per sender).

Order of work once the dependencies are approved: voice gateway + UDP + transport crypto against a fake
voice server; DAVE session wiring (fake server replays recorded op 25-30 sequences); WASAPI event-driven
capture/render threads (created on join, joined on leave); UI (join, connected panel, speaking dots).

### Camera video (M6 research, 2026-12-07)

Sources: the community user-API docs (Userdoccers, "Voice Connections": Video, Simulcasting, Streams);
the official voice docs and opcode table (which say almost nothing about video); Microsoft Learn (H.264
encoder and decoder MFTs, asynchronous MFTs, MFTEnumEx, capture device enumeration and format selection,
Video Processor MFT, `CODECAPI_AVLowLatencyMode`); Slint 1.19 docs, examples and maintainer discussions on
video. Items marked *(community)* are reverse-engineered; *(verify live)* means no source states it.

**Signalling *(community)*.**
* Identify may carry `video: true` and `streams: [{type:"video", rid:"100", quality:100}, ...]`; Ready returns
  `streams` with an `ssrc` / `rtx_ssrc` per rid (inactive until used).
* Op 12 Video (client → server) `{audio_ssrc, video_ssrc, rtx_ssrc, streams:[{type, rid, ssrc, rtx_ssrc,
  active, quality, max_bitrate, max_framerate, max_resolution:{type:"fixed"|"source", width, height}}]}` must be
  sent before sending *or receiving* video, else the server disconnects with an invalid-SSRC error.
  The server sends op 12 per user with video (their ssrcs), at connect and on change.
* Select Protocol takes `codecs: [{name, type, priority (multiple of 1000), payload_type, rtx_payload_type,
  encode, decode}]` (example: opus 120; H264 103 / RTX 104; AV1 101 / 102, decode only). Session Description
  then names `video_codec` (and may set `keyframe_interval` in ms). If no client lists video codecs, H264.
* Op 15 Media Sink Wants: `{ssrc: quality 0-100, "any": default}` to request, lower or pause each incoming stream;
  the server may send op 15 to tell us what to send.
* Ops 18 (client flags) and 20 (client platform) are informational; we already ignore them.

**RTP.** H.264 over RTP per RFC 6184 (90 kHz clock, single NAL units and FU-A fragments, marker bit on a frame's
last packet). Discord "expects a playout delay RTP extension header on every video packet" (official); the
extension id is not documented *(verify live: our transport layer already decrypts incoming video, so official
clients' packets show their header extensions in the clear)*. The `rtpsize` transport encryption is the same
as for audio (*community* for video). RTCP Sender Reports every ~5 s are expected (official); PLI/FIR/NACK
behaviour is undocumented *(verify live)*. RTX and simulcast are optional: start with one stream (rid "100"),
no RTX.

**DAVE for video.** Required for every call. The spec keeps H.264 NAL headers clear and encrypts each VCL NAL
unit's payload; `davey` implements this (`encrypt(MediaType::VIDEO, Codec::H264, frame)`, start-code-safe).

**Media Foundation (no new crate: more `windows` features).**
* Camera: `MFEnumDeviceSources` (video-capture GUID) → `IMFMediaSource` → source reader; pick a native type
  at the target size and `MF_MT_FRAME_RATE` within the device's range (some devices list each type twice:
  prefer `FORMAT_VideoInfo2`); let the reader convert to NV12. Apps should handle the Windows camera privacy
  setting being off.
* Encode: `MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, HARDWARE | SORTANDFILTER, NV12 → H264)`; hardware MFTs are
  asynchronous (`MF_TRANSFORM_ASYNC_UNLOCK`, then one `ProcessInput` per `METransformNeedInput`, one
  `ProcessOutput` per `METransformHaveOutput`). Fallback: Microsoft's software H.264 encoder (sync).
  Settings: output type before input type; Baseline profile, `CODECAPI_AVLowLatencyMode` = true (one frame in,
  one out, no reordering), CBR with `CODECAPI_AVEncCommonMeanBitRate`, `CODECAPI_AVEncVideoForceKeyFrame` for
  keyframes on demand, B-frames 0.
* Decode: H.264 decoder MFT (Annex B input, NV12 output; DXVA via a D3D manager when available; renegotiate on
  `MF_E_TRANSFORM_STREAM_CHANGE`). Low-latency mode on (note: the decoder takes it as `VT_UI4`, not `VT_BOOL`).
* Scale/convert: Video Processor MFT (NV12 → RGB32 at the tile size; D3D11-accelerated).

**Live probe (2026-12-07, DM call, other side on the official client with camera on).** Voice still works with
`video: true`, streams and codecs in the handshake. After our op 12 (camera off), the server sends op 12 for the
other user (`video_ssrc` = audio + 1) and their video reaches us: payload type 103 = H.264 as offered, first packet
a STAP-A with SPS/PPS (`78 00 12 67`, clear under DAVE), RTX on its own ssrc (audio + 2) with type 104, and
padding/probe packets with type 96 on the RTX ssrc. Header extensions on every video packet (one-byte form):
id 3 len 3 (`22 9f f8`, abs-send-time-like), **id 2 len 3 (`00 16 da`, taken as the playout delay)**, id 5 len 2
(transport-wide sequence number). Our camera packets will copy this layout.

**Display: the open decision.** The software renderer cannot show GPU textures (Slint can import OpenGL or
wgpu textures only with a GPU renderer, i.e. a whole-window renderer change). Options:
1. **CPU frames (Slint examples' way):** decode → scale to the tile's on-screen size → BGRA
   `SharedPixelBuffer` built on a worker thread → `Image` property via the event loop. One copy per tile per
   frame; at a 320×180 tile that is ~230 KB × 30/s. Keeps the software renderer.
2. **Child HWND with a D3D11 swap chain per tile:** frames stay on the GPU, but Slint has no native-child
   support (z-order, layout sync, DPI, popups over video are ours to solve).
3. **Switch the window to a GPU renderer** (skia/femtovg) and import textures: affects idle cost of the whole app,
   which M2 measured as worse.
Proposal: build 1, measure CPU and memory in a call against the 150 MB budget, and only prototype 2 if it misses.

**Sending profile (proposal).** 640×360 at 30 fps, ~800 kbps CBR, keyframe every 2 s and on PLI; no simulcast;
H.264 only (advertise H264 encode+decode, opus). Receive H.264 only at first: other codecs simply are not
negotiated while we are in the call, since the server picks among all clients' codecs *(verify live)*.

### Screen sharing / Go Live (M7 research, 2026-12-07)

Sources: community user-API docs (opcodes, voice connections, voice state) and the open-source Go Live client
`dank074/Discord-video-stream` (Streamer.ts, StreamConnection.ts, BaseMediaConnection.ts, utils.ts), whose
code gives the payloads the docs page cuts off. *(community)* throughout; verify live.

**Main gateway.**
* Op 18 Stream Create `{type: "guild" | "call", guild_id (null for calls), channel_id, preferred_region: null}`,
  then op 22 Set Paused `{stream_key, paused: false}`; op 19 Stream Delete `{stream_key}` stops it; op 20 Stream
  Watch `{stream_key}` (must be in that voice channel); op 21 Stream Ping asks for another stream server.
* Stream key: `guild:{guild_id}:{channel_id}:{user_id}` or `call:{channel_id}:{user_id}`.
* `STREAM_CREATE {stream_key, rtc_server_id, …}` and `STREAM_SERVER_UPDATE {stream_key, endpoint, token}` arrive as
  a pair after op 18 or op 20; `STREAM_DELETE {stream_key, reason, …}` ends it (e.g. `stream_full`).
* A streamer shows `self_stream: true` in their voice state.

**Stream connection.** A second voice-gateway connection, protocol-identical to voice: Identify with
`server_id = rtc_server_id`, `session_id` = our *voice* session id, `token` from STREAM_SERVER_UPDATE,
`video: true`, `streams: [{type: "screen", rid: "100", quality: 100}]`, `max_dave_protocol_version`. Ready gives the
video ssrcs; op 12 announces them (`max_resolution` fixed width/height, `max_framerate`); Speaking uses flag 2
(soundshare) on the stream connection. **DAVE group id = `rtc_server_id - 1`** (not the channel id). The viewer
side is the normal receive path: op 12 from the server with the streamer's ssrcs, op 15 to pick quality.

**Header extensions (open).** The reference client runs in WebRTC mode and negotiates ids by SDP (playout delay id 5,
min 0 / max 10); official clients in our UDP mode sent ids 3 (3 bytes), 2 (3 bytes), 5 (2 bytes), none of which decodes
as a sensible playout delay. First try: copy the official client's layout; verify by watching our own stream
from another client.

**Plan (no new crates; more `windows` features).**
1. Gateway + session: ops 18/19/20/22, STREAM_* events, `self_stream` in seats; generalise the call task's Join to
   take the DAVE group id and the stream flavour (Identify streams type, speaking flag).
2. Watching: stream connection → H.264 depacketize (done) → DAVE video decrypt → Media Foundation H.264 decoder
   (software path first, DXVA later) → NV12 → BGRA scaled to the tile on the CPU → Slint image (display option 1).
3. Going live: Windows.Graphics.Capture (monitor or window; WinRT) → frames read back to the CPU (staging texture)
   and converted to NV12 at ≤ 1280×720 → hardware H.264 encoder MFT (software fallback), low latency, CBR,
   keyframe every 2 s and on request → DAVE video encrypt → FU-A packets with header extensions, marker on a
   frame's last packet, 90 kHz timestamps.
4. UI: "LIVE" badge on streamers in voice channels, Watch button, a stream tile; Go Live button with a source picker.
Size/CPU are measured after step 2 and 3 against the 150 MB call budget.

## 8. Known unverified items

Checked against a real account from a home connection on 2026-12-07 (Windows 11, 10 servers, 40 DMs).
`QUIETCORD_TRACE=<dir>` saves the first payloads of each gateway event / REST route (scrubbed) for checks
like these; `cargo run -p model --example parse_ready -- <dump>` parses a READY dump offline.

### Verified live (2026-12-07)

| Item | Finding |
|---|---|
| Remote-auth (QR) login | Works end to end from a home IP (the 403 was the cloud IP). |
| READY shape | With our capabilities (`LAZY_USER_NOTES \| DEDUPE_USER_OBJECTS`), `read_state` and `user_guild_settings` are **bare arrays** (the `{entries}` form needs the VERSIONED_* bits). This made the whole READY fail to parse; both forms are now accepted and every READY field but `user` is parsed leniently. Guilds are flat (`name`, `owner_id`, `icon` top-level, no `properties`). DMs carry `recipient_ids` + a top-level `users` list. Friends' presences are in READY's own `merged_presences.friends` (`user_id`, no top-level `presences`). `sessions[].status` as expected. |
| `ack` body `{"token":null}` | 200, echoed as `MESSAGE_ACK`. Found: `last_message_id` is not rewound when the newest message is deleted, so we ack the newer of it and the newest fetched message. |
| Op 37 and `GUILD_MEMBER_LIST_UPDATE` | SYNC and INVALIDATE seen; members carry `user`, `nick`, `roles`, nested `presence`. Member list renders and scrolls. |
| `PRESENCE_UPDATE` | `user: {id}` + `guild_id` for guild members, as parsed. DM status dots correct. |
| `GET /users/{id}/profile` | 200; `user_profile.bio` / `.pronouns` present as read. |
| Upload by direct multipart | Works for a user account (1.5 MB JPEG); no need for the cloud-upload flow yet. |
| Media proxy `width`/`height`, WebP via WIC (Windows 11) | Thumbnails load; `images-ext-*.discordapp.net` embeds return WebP and decode. |
| Message shapes, reactions | `MESSAGE_CREATE/UPDATE/DELETE`, `MESSAGE_REACTION_ADD/REMOVE` parse (`MESSAGE_UPDATE` carries the full message); reaction toggles return 204. System messages (type 1 group add, 3 call, ...) arrive with empty `content`. |
| `TYPING_START` | In DMs only `channel_id`, `user_id`, `timestamp` (no `member`, no `guild_id`); the name comes from the DM's recipients. |
| Fonts | ↩ and 🗑 rendered as nothing on a real machine (👍 renders); reply, edit and delete are now drawn as paths (`Icons` in `app.slint`). |

### Still unverified

| Item | Risk | Action |
|---|---|---|
| `NATIVE_BUILD_NUMBER`, `ELECTRON_VERSION`, `CHROME_VERSION` in `model/src/props.rs` | Old guesses; stale values are an anti-abuse signal. (`CLIENT_VERSION` 1.0.9271 and `CLIENT_BUILD_NUMBER` 686755 were refreshed 2026-12-07 from the updater manifest and the web bundles; sources in `props.rs`) | Read from an installed official desktop client before a release |
| Fixtures in `crates/gateway/tests/fixtures` | Synthetic | Real READY dumps hold private data (names, ids, DMs); the `live_ready_shape` test copies the verified structure with invented values instead |
| Permission algorithm | Found live: channels you can see under a category you cannot see were dropped with the category (20 in one server); now listed under its header, like the official client. Read-only channels now disable the composer (`Store::can_send`) | Compare visible channels with the official client per server |
| Message list scrolling on long sessions | Basic use fine on real data | Watch for drift in long scroll-back |
| WebP via WIC on Windows 10 | Only Windows 11 checked | Check on Windows 10 |
