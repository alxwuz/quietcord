# Benchmarks

Run on Windows after each milestone:

```powershell
cargo build --release
.\bench\bench.ps1 -Label "M<n> idle" -Append
```

The script waits for READY, waits 30 s to settle, then samples for 120 s.

* **WS**: working set. **Private**: private bytes. **Peak**: peak working set (includes the READY spike).
* **CPU %**: percentage of one core.
* **Ctx/s**: context switches per second, summed over threads. Heartbeat-only idle should be well under 1.

A row that is worse than the previous milestone's on the same machine blocks progress.

Static numbers (no Windows run needed):

| Date | Milestone | Release .exe size | Notes |
|---|---|---|---|
| 2026-12-04 | M1 | 3.1 MB | Cross-built with the x86_64-pc-windows-gnu target; imports only system DLLs. MSVC build not yet measured. |

Runtime (Windows, 5 servers):

| Date | Label | WS MB | Private MB | Peak MB | CPU % | Ctx/s | Threads | Account |
|---|---|---|---|---|---|---|---|---|
| 2026-12-04 | M1 idle, CI runner (GitHub windows-latest, MSVC, fake gateway, 2 synthetic servers) | 6.6 | 1.3 | 6.6 | 0.000 | 0.00 | 2 | CI |

Notes: this is the baseline. It excludes real READY payloads (5 real servers will cost more) and was measured
on a shared CI VM, not a laptop. Release `quietcord.exe` (MSVC, static CRT): 3.0 MiB. CI gate: WS <= 12 MB and ctx/s <= 5.
Earlier CI rows (2,728 / 4,892 ctx/s) were a benchmark bug (counter wildcard matched every process) and are discarded;
on Linux the client does 0 context switches in 10 s of idle.

## UI bake-off (milestone 2, CI runner, provisional)

See "UI decision" in ARCHITECTURE.md for the table and caveats. Raw results came from
`bench/proto.ps1` on 2026-12-04 (prototypes since deleted; Slint's became `crates/ui`).

## M2 baseline (CI runner, provisional): the real app, window open

| Date | Label | WS MB | Private MB | Peak MB | CPU % | Ctx/s | Threads |
|---|---|---|---|---|---|---|---|
| 2026-12-04 | M2 idle, Slint window, fake gateway: 5 servers (~44 channels each), 30 DMs | 28.5 | 7.5 | 28.6 | 0.000 | 0.20 | 6 |

Release `quietcord.exe`: 12.2 MiB. Budget for the whole client is 60 MB idle with 5 servers; the CI gate
is set to that. Not measured here: real READY payloads (larger), tray-minimised state, a GPU.

## M3 (messaging), CI runner, provisional

Two scenarios, same fake gateway (5 servers, 30 DMs), release build, window open. The first is identical to the M2 baseline
and is the regression check; the second has a channel open with 50 messages loaded (including a 3 000-character hostile one).

| Date | Label | WS MB | Private MB | Peak MB | CPU % | Ctx/s | Threads |
|---|---|---|---|---|---|---|---|
| 2026-12-04 | M3 idle, no channel open (M2-comparable) | 28.8 | 7.7 | 29.0 | 0.000 | 0.00 | 6 |
| 2026-12-04 | M3 idle, channel open with 50 messages | 31.0 | 9.5 | 31.1 | 0.000 | 0.00 | 5 |

vs M2: 28.5 MB -> 28.8 MB (+1%) with no channel; opening a channel costs ~2.2 MB working set. Release `quietcord.exe` 13.1 MB (M2: 12.2 MiB).
New dependencies this milestone: none (only the `time` feature of tokio and two `windows-sys` features for local time and `ShellExecuteW`).

Not measured: the composer focused (the platform's caret-blink timer wakes the UI ~2x/s while it is focused in an active window;
the benchmark leaves it unfocused on purpose), a long scroll-back session, images (not implemented yet), a real GPU.

## M4 (members, presence, profiles), CI runner, provisional

Same two scenarios as M3. The channel-open run now also subscribes to and renders the member list
(fake server: 1 000 members, 40 online; the client holds only the rows Discord sends for the visible ranges).

| Date | Label | WS MB | Private MB | Peak MB | CPU % | Ctx/s | Threads |
|---|---|---|---|---|---|---|---|
| 2026-12-05 | M4 idle, no channel open (M3-comparable) | 28.9 | 7.6 | 29.0 | 0.000 | 0.00 | 6 |
| 2026-12-05 | M4 idle, channel open: 50 messages + member list | 31.9 | 10.1 | 31.9 | 0.000 | 0.00 | 7 |

vs M3: 28.8 -> 28.9 MB with no channel (noise); the member list adds ~0.9 MB to the channel-open case (31.0 -> 31.9).
Release `quietcord.exe` 13.4 MB (M3: 13.1). New dependencies: none.
The channel-open run shows 7 threads (M3: 5) with 0 context switches/s, i.e. parked OS/thread-pool workers; not investigated yet.

## Catch-up: images and uploads (2026-12-06)

Same two scenarios. The fake server now also serves generated PNGs as the CDN, so the channel-open run
downloads and WIC-decodes every visible avatar plus one 1280×720 photo shown as a 320×180 thumbnail.

| Date | Label | WS MB | Private MB | Peak MB | CPU % | Ctx/s | Threads |
|---|---|---|---|---|---|---|---|
| 2026-12-06 | M4+images idle, no channel open | 29.1 | 7.7 | 29.2 | 0.026 | 0.00 | 6 |
| 2026-12-06 | M4+images idle, channel open: 50 messages + member list + images | 34.4 | 11.7 | 34.5 | 0.000 | 0.00 | 6 |

vs M4: 28.9 -> 29.1 MB with no channel (noise; no images load there). Channel open 31.9 -> 34.4 MB (+2.5 MB, +7.8%,
within the +10% gate): ~1.6 MB more private memory (decoded images, CDN connection) plus the shared WIC codec DLLs
in the working set. Threads back to 6.
Release `quietcord.exe` 13.6 MB (M4: 13.4). New dependencies: `bytes` (already compiled via reqwest); `windows`
0.62 gains two features (already compiled for accessibility).

## First run against real Discord (2026-12-07)

A real account on a home Windows 11 PC (not CI): 10 servers (906 channels; several large community servers),
40 DMs, release build with the READY fix (`d24ffc3`), window open on a real display. Same script and scenarios as above;
the channel-open run used a busy image channel (`QUIETCORD_OPEN_CHANNEL`). No trace enabled.

| Date | Label | WS MB | Private MB | Peak MB | CPU % | Ctx/s | Threads | Account |
|---|---|---|---|---|---|---|---|---|
| 2026-12-07 | idle, no channel open | 60.8 | 18.7 | 62.4 | 1.523 | 3.76 | 9 | real, 10 servers |
| 2026-12-07 | idle, channel open: 50 messages + member list + images | 53.2 | 15.8 | 53.4 | 0.990 | 2.96 | 9 | real, 10 servers |

**Not comparable with the CI rows** (different machine, real payloads, real display), so this is the new real-world
baseline rather than a regression check. Against the targets in ARCHITECTURE.md section 1:

* **Working set 53-61 MB vs the 60 MB budget**: at the line. Private bytes (16-19 MB, CI: 8-12) are well inside;
  most of the working set is shared images (system DLLs, WIC codecs, fonts, display driver) on a real desktop.
  Only 4 MB of private memory separates this from the 5-server fake-gateway runs, so the 10 real servers' state is cheap.
* ~~Idle is not heartbeat-only~~ **Corrected below:** these two runs overlapped use of the desktop (the owner was
  chatting and a build ran mid-run), which is what showed up as 1-1.5 % CPU, 3-4 ctx/s and the larger working set.
  The guess written here first (a sidebar refresh per presence update) was wrong: see the follow-up.

Release `quietcord.exe` (MSVC, static CRT, built locally): 13.7 MiB.

### Follow-up: idle on an untouched desktop, and the sidebar-refresh change (2026-12-07)

**What a real idle account receives** (console mode, 150 s, `QUIETCORD_TRACE`): 43 dispatches, 0.3/s —
22 `PRESENCE_UPDATE`, 7 `MESSAGE_CREATE` (other channels), 4 `VOICE_STATE_UPDATE`, 3 `VOICE_CHANNEL_START_TIME_UPDATE`,
2 each `CHANNEL_UNREAD_UPDATE`, `VOICE_CHANNEL_STATUS_UPDATE`, `SESSIONS_REPLACE`, 1 `CHANNEL_DELETE`. They produced
9 store diffs (7 unread, 2 channel list); presence updates for non-listed members produce none. Console mode
(no window) idles at 0.75 ctx/s and 0.000 % CPU.

**Change tested:** `Session::refresh` sent three separate UI updates (three UI-thread wake-ups) on every sidebar
diff, even when no visible row changed (an unread in an already-unread channel). It now sends only the changed
parts, as one `Update::Batch`, and nothing when nothing changed (unit-tested).

**A/B, alternating builds, desktop untouched** (`bench.ps1`, window open, no channel open; "after" always ran second):

| Date | Label | WS MB | Private MB | Peak MB | CPU % | Ctx/s | Threads | Account |
|---|---|---|---|---|---|---|---|---|
| 2026-12-07 | before 1 | 38.7 | 11.6 | 38.9 | 0.000 | 0.20 | 6 | real, 10 servers |
| 2026-12-07 | after 1 | 34.0 | 10.1 | 35.1 | 0.091 | 0.20 | 6 | real, 10 servers |
| 2026-12-07 | before 2 | 33.6 | 10.5 | 34.6 | 0.000 | 0.59 | 6 | real, 10 servers |
| 2026-12-07 | after 2 | 33.4 | 10.4 | 33.8 | 0.065 | 0.40 | 6 | real, 10 servers |
| 2026-12-07 | before 3 | 33.6 | 10.4 | 34.6 | 0.000 | 0.40 | 6 | real, 10 servers |
| 2026-12-07 | after 3 | 33.1 | 9.7 | 34.4 | 0.052 | 0.40 | 6 | real, 10 servers |

Medians: before 33.6 MB WS / 10.5 MB private / 0.40 ctx/s; after 33.4 / 10.1 / 0.40. **No measurable difference
at idle**: idle dispatches are too rare (0.3/s, ~9 sidebar diffs per 150 s) for the saved wake-ups to show in a
120 s sample. The CPU column is at the counter's resolution for both (0.05-0.09 % is 60-110 ms over 120 s, a handful of
15.6 ms scheduler ticks; 0.000 means less than one was charged), and run order was not alternated within pairs, so
the small "after" CPU readings are not a regression signal. The change is kept for busy periods (each sidebar diff
now costs at most one UI wake-up instead of three), not for an idle gain.

**Against the targets on a real account with 10 servers, untouched desktop:** ~33 MB working set (target < 60),
~10 MB private, ~0 % CPU, 0.4 ctx/s (heartbeat-level). All met. Desktop activity around the window (other apps,
typing elsewhere) raises all three, as the first two rows show; that cost is the window's and is not
from gateway traffic. A channel-visibility cache (recomputing 906 channels' permissions per refresh) was considered
and **not** done: idle CPU is already at the floor, so it would add invalidation complexity for no measured gain.

## M5 (voice), real account, untouched desktop (2026-12-07)

Release build `fe74b6a` + auto-join switch (16.5 MiB `.exe`, M4+: 13.7). Same PC, account and script as the A/B above.
The in-call run used `QUIETCORD_JOIN_VOICE=<channel>`: alone in a guild voice channel, unmuted, quiet room
(voice detection sends nothing), both audio threads running, DAVE negotiated (no group while alone).

| Date | Label | WS MB | Private MB | Peak MB | CPU % | Ctx/s | Threads | Account |
|---|---|---|---|---|---|---|---|---|
| 2026-12-07 | M5 idle, no call | 44.1 | 9.5 | 44.6 | 0.039 | 0.40 | 5 | real, 10 servers |
| 2026-12-07 | M5 in a voice channel (alone, unmuted, quiet room) | 45.5 | 10.6 | 45.7 | 1.328 | 202.74 | 7 | real, 10 servers |

* **In call: 45.5 MB vs the 150 MB call budget.** Joining adds ~1 MB private memory and two threads (capture,
  render), which exist only during the call. Their wake-ups are the audio engine's 10 ms period: 100/s each
  (`/5`, `/6`); everything else stays at heartbeat level (1.6/s on the network thread). The render thread keeps
  running while nobody talks: stopping its stream during silence would remove ~100 ctx/s and part of the 1.3 % CPU.
* **Idle: wake-ups and CPU unchanged** (0.40 ctx/s, ~0 %).
* **Idle working set 44.1 MB vs the A/B median 33.6 MB (+31 %, outside the 33-39 MB spread seen so far), while
  private bytes fell (9.5 vs 10.5 MB).** The client's own memory did not grow; the difference is shared pages
  (the image is 2.8 MiB larger; Windows libraries). **Open:** a repeat idle run that samples
  `\Process(quietcord)\Working Set - Private` to separate private from shared pages, before M6.
* Call audio verified by ear in a live DM call with another person (both directions, mute, deafen); the trace
  of that session was lost with the terminal, so this is not trace-backed.

### M5 idle re-check: private vs shared memory (2026-12-07, untouched desktop)

Alternating the pre-voice build (A/B "before", `d26aee3`-era) and the M5 build, sampling
`\Process(*)\Working Set` and `\Working Set - Private` 30 s after READY:

| Build | WS MB | Private WS MB | Shared WS MB | Private bytes MB | Image MiB |
|---|---|---|---|---|---|
| pre-M5, run 1 | 41.1 | 8.4 | 32.7 | 9.5 | 13.8 |
| M5, run 1 | 44.2 | 8.7 | 35.5 | 9.8 | 16.5 |
| pre-M5, run 2 | 41.6 | 8.7 | 32.8 | 9.6 | 13.8 |
| M5, run 2 | 44.0 | 8.6 | 35.4 | 9.4 | 16.5 |

**Closed: not a regression of the client's own memory.** Private working set is unchanged (8.4-8.7 MB); the
whole +2.7 MB is shared pages, matching the image growing by 2.7 MiB (DAVE + Opus). The same pre-voice build
measures 41 MB today versus 33-39 MB earlier, so the shared part moves with the desktop's state: compare
builds on the same day. Same-day delta +7 %, inside the 10 % gate. From now on the benchmark should report
private working set next to the total.
