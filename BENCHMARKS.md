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
| — | M1 idle | *pending: needs a Windows run; M1 budget ≤ 12 MB WS, CPU ≈ 0* | | | | | | |
