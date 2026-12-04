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
| UI | **Decided in milestone 2** | Milestone 1 is a console app (nothing to show beyond login). The candidates are Slint (software or femtovg renderer; fast to build; > 500 KB, so it needs approval) and raw Win32 + Direct2D/DirectWrite (smallest and lowest-idle, but far more code: text input, IME and accessibility by hand). Recommendation: prototype the message list in both and compare idle working set and repaint counts. Hard rules either way: virtualized lists, no animation timers unless visible and focused, and the renderer torn down when minimized to tray. |

### Dependency policy (standing decision)

The original rule was "ask before adding anything over ~500 KB". The owner has
since delegated this: add dependencies up to ~1 MB compiled on judgment, and
list each one (with its size) in that milestone's report. Anything larger needs
asking. QR login's RSA libraries (~600 KB) are approved and stay.

## 3. Crates

| Crate | Status | Responsibility |
|---|---|---|
| `model` | milestone 1 | Wire types: envelope, opcodes, close-code policy, client properties. No I/O. |
| `gateway` | milestone 1 | Main gateway (connect, IDENTIFY/RESUME, heartbeat, zombie detection, backoff), zlib-stream, QR remote auth. |
| `rest` | milestone 1 | HTTP client with client headers and 429 handling. Per-route buckets in milestone 3. |
| `app` | milestone 1 | Binary: CLI, token store, wiring. Becomes the state-store owner in milestone 2. |
| `cache` | milestone 2 | SQLite (rusqlite) for messages and guild metadata, plus a capped in-memory LRU. |
| `ui` | milestone 2 | Renderer and virtualized views; receives diffs only. |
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
  60 s) and retry up to 3 times. Milestone 3 adds per-route buckets
  (`X-RateLimit-Bucket`, `-Remaining`, `-Reset-After`) and a global limiter
  shared by all requests.
* A captcha response (`captcha_key` in the body) surfaces as `Error::Captcha`;
  we never try to solve one.

### Voice and DAVE (research before milestone 5)

Discord rolled out DAVE (end-to-end encryption for audio and video, built on
MLS) and has reportedly made it mandatory for non-stage voice. Before writing
voice code:

* Confirm the current requirement and protocol version.
* Confirm the required transport encryption (AEAD AES-256-GCM / XChaCha20-Poly1305 RTP-size modes).
* Evaluate `libdave` (Discord's open-source C++ library) against a Rust MLS implementation (`openmls`), by size and by maintenance.

Expect milestone 5 to be the largest milestone.

## 8. Known unverified items

| Item | Risk | Action |
|---|---|---|
| `CLIENT_BUILD_NUMBER` and versions in `model/src/props.rs` | Stale values are an anti-abuse signal | Refresh from the current official client before each release |
| `capabilities` bit meanings | READY shape differs from what milestone 2 parses | Verify against a real READY when milestone 2 starts |
| Remote-auth protocol | Unofficial; could change | Integration test covers our side; the live server returned 403 from a cloud IP, so it must be tested from a home connection |
| Fixtures in `crates/gateway/tests/fixtures` | Synthetic | Replace with scrubbed real recordings |
