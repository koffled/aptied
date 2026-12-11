# aptied (⋈)

Tired of cumbersome to setup utilities on macOS that provide RPC support for Apple Music? Here's aptied, a lightweight, native macOS menu bar utility.
Written in Rust, it syncs Apple Music playback to Discord Rich Presence.
[Licensed](LICENSE) under MIT.

>  Parts of this codebase including Rust implementation were written with AI. Project direction as well as architecture decisions, testing, and verification were fully handled by me, koffled.
### Features
*it includes* →

- A Native AppKit UI that runs as a pure menu bar item (`⋈`).
- A collapsible preview (resembling Discord's) showing album art, circular artist badge, live elapsed/total progress bar, and Discord IPC connection status.
-  It speaks directly to Discord's local Unix domain socket and caches resolved album and arist artwork locally.
- A Launch at Login toggle.

Note 1: About performance, it has a 44 MB\~ish memory footprint, `0.1%` idle CPU, and `0` background timer wakeups/sec when the popover is dismissed.

### Usage

- Click ⋈ in the macOS menu bar to open the popover.
- Toggle checkmark "Show preview" to expand or collapse the live Discord Activity Card preview.
- Toggle checkmark "Launch in login" to register or remove ~/Library/LaunchAgents/com.aptied.app.plist.
  - Move to /Applications before enabling Launch in login.
- Press Quit (or ⌘Q while the popover is focused) to exit.

Note 2: If Apple Music was already playing before aptied launched, just pause and resume playback at least once, so macOS broadcasts a playback state notification to sync the track.

--
### Current Project Structure

| Source | Description |
| src/main.rs | AppKit status item, popover layout, timer state machine, and preferences |
| src/music.rs | Apple Music distributed notification observer and track metadata queries |
| src/discord_ipc.rs | Local Discord IPC Unix socket client and Rich Presence payload framing |
| src/artwork.rs | Asynchronous album and artist artwork resolution and disk cache |
| src/preview_ui.rs | Custom CoreGraphics/AppKit Discord Activity Card view |
| build_app.sh | Release build and .app bundle packaging script |

### Building
#### Requirements

- macOS (Apple Silicon or Intel)
- Rust toolchain (`cargo`)
- Discord desktop client (for local Rich Presence IPC)

#### Building *itself*

Just a simple command for building

```sh
./build_app.sh
open dist/aptied.app
```

**Important: Move from `dist/aptied.app` to `/Applications` before enabling Launch in login.**
--
