# quietcord

A lightweight native Windows Discord client in Rust. See [PLAN.md](PLAN.md) for status and what's next, [ARCHITECTURE.md](ARCHITECTURE.md) for decisions.

**Status: milestones 1-4 done and checked against a real account** (window with servers, channels,
DMs, messages, embeds, reactions, member list, presence, profiles, images, uploads). Voice is next.

> Third-party clients are against Discord's Terms of Service. Use an account you can afford to lose.

## Build (Windows, MSVC toolchain)

```powershell
cargo build --release      # target\release\quietcord.exe, statically linked CRT
```

## Use

```powershell
quietcord qr       # log in by scanning a QR code with the Discord phone app
quietcord login    # or paste a token (input hidden)
quietcord          # open the window
quietcord console  # connect without a window and print events
quietcord logout   # delete the stored token
```

The token is stored encrypted with DPAPI in `%APPDATA%\quietcord\token.bin`.

## Test

```
cargo test         # protocol unit tests + integration tests against a local fake gateway
```
