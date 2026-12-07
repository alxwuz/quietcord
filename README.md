# quietcord

A lightweight native Windows Discord client in Rust. See [PLAN.md](PLAN.md) for status and what's next, [ARCHITECTURE.md](ARCHITECTURE.md) for decisions.

**Status: milestone 1.** A console client that logs in, connects to the
gateway and stays connected (resume, reconnect, backoff). No UI yet.

> Third-party clients are against Discord's Terms of Service. Use an account you can afford to lose.

## Build (Windows, MSVC toolchain)

```powershell
cargo build --release      # target\release\quietcord.exe, statically linked CRT
```

## Use

```powershell
quietcord qr       # log in by scanning a QR code with the Discord phone app
quietcord login    # or paste a token (input hidden)
quietcord          # connect; prints READY, then reconnect and resume events
quietcord logout   # delete the stored token
```

The token is stored encrypted with DPAPI in `%APPDATA%\quietcord\token.bin`.

## Test

```
cargo test         # protocol unit tests + integration tests against a local fake gateway
```
