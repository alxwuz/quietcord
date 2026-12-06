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
