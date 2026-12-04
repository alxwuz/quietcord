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
