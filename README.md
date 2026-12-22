# Linefeed IRC Client

A lightweight, cross-platform IRC client written in Rust with a native GUI.

See the [Nefarious IRCv3 compatibility matrix](docs/nefarious-compatibility.md)
for the supported `ircv3.2-upgrade` protocol surface and the
[general IRCd compatibility matrix](docs/ircd-compatibility.md) for common
InspIRCd, UnrealIRCd, Solanum, Ergo, Bahamut, ircu, Hybrid, and Plexus features.

## Features

### Core
- **Cross-platform**: Windows (ARM64, x64, x86), Linux (ARM64, x64), and macOS (universal)
- **TLS encryption**: Native TLS via SChannel (Windows) or OpenSSL (Linux)
- **SASL authentication**: SCRAM-SHA-256, EXTERNAL, and PLAIN with optional required-auth policy
- **Modern UI**: Clean interface built with egui/eframe

### Several Servers and Windows
- Several networks at once, each with its own status window, channels and queries
- mIRC-style windows: one maximized window at a time, or floating windows you can tile, cascade, move and resize
- Windows 11 style snap layouts inside the main window: rest the pointer on a window's maximize button, or drag a window to the top, a side or a corner, and the other windows are offered for the space left (Snap Assist)
- A sidebar lists every window, grouped by network, with unread counts and a marker for mentions; in a narrow window it becomes one button on the top bar
- Any window can be detached into its own OS window and reattached; detached windows keep working while the main window is minimized
- Closing a window parts its channel or closes its query; closing a status window disconnects that server (after asking)
- Server favorites are network profiles that can connect automatically at startup
- Window placement is remembered between runs
- Normal restarts restore the previous workspace: channels, queries, drafts, reply context and reading position; previously connected sessions reconnect automatically

### Connection
- IRCv3 CAP negotiation with timeout fallback
- Auto-reconnect with exponential backoff
- Safe reconnect and server switching without racing the old connection
- One Settings window includes connection profiles, SASL/certificates, bouncer routing, upload providers and on-connect automation
- Server favorites with quick-connect
- soju network discovery/binding and ZNC routing, with independent histories for upstream networks sharing a bouncer address
- Server-confirmed account status and actual TLS/certificate-verification indicators
- Server password support
- Accept invalid TLS certificates (optional)
- IRCv3 STS plaintext upgrade and persistent per-host strict-TLS policy
- TLS client certificates for SASL EXTERNAL

### Channels
- Multiple channels per network, each in its own window
- Channel modes display (+nt, +k, etc.)
- Server-aware channel/user prefix handling via ISUPPORT
- Topic viewing and editing
- Ban, exception, invite-exception, quiet, and server-defined mode-list management
- Channel info dialog with creation date
- User list with mode indicators (@, +, and server-provided prefixes)

### Messaging
- Private messages (queries)
- IRCv3 multiline send/replay, echo reconciliation, replies, reactions, and typing tags
- Message redaction, read markers, and stable message IDs
- Message Reply/React actions, quoted previews, original-message navigation and grouped reactions
- Compact message input that grows to four lines, with formatting in a menu: Enter sends; Shift+Enter inserts a newline
- Incoming typing indicators enabled by default; sending typing indicators is opt-in
- Optional Window → File sharing window, plus clipboard images/files and drag-and-drop HTTPS uploads with progress and cancellation; completed links are added to the originating draft
- CTCP support (VERSION, TIME, PING, FINGER, CLIENTINFO)
- IRC formatting rendering, including mIRC colors and reverse video
- Outbound message splitting at IRC line-length limits
- Nick highlighting with customizable words
- Action messages (/me)
- Notices

### User Experience
- Comfortable and Compact spacing, adjustable text size, proportional or monospace messages, and light, dark or system themes under **Settings → Display**
- A resizable People panel that makes room for messages in smaller windows
- Automatic GitHub Release updates, installed on exit, with checks and restart controls in About
- Search saved history across networks and conversations, with sender/date filters and clickable historical context
- Activity center for mentions and private messages, next-unread navigation and last-read dividers
- Per-conversation mute/highlight/sound rules
- Searchable window switcher and configurable keyboard shortcuts
- Tab completion for nicks and commands
- Command history (up/down arrows)
- Configurable timestamps
- Hide join/part/quit messages (optional)
- Scrollback limit to manage memory
- Desktop notifications on supported platforms
- Lag meter

### Privacy & Security
- Ignore list with wildcard mask support
- CTCP reply toggle
- Server-side silence support
- MONITOR with legacy WATCH fallback

### Automation
- Auto-join channels on connect
- Auto-perform commands after connect
- Auto-away on idle with configurable timeout
- NickServ auto-identify via auto-perform
- User-defined global/network aliases and bounded command macros; expanded login aliases preserve authentication-before-history ordering

### Logging
- Persistent chat history in irssi-compatible format
- Paged IRCv3 server-backed history, including reconnect catch-up and public Nefarious `+H` channels
- Historical JOIN/PART/QUIT/KICK/MODE/TOPIC/NICK/REDACT and multiline playback
- Configurable history line count
- Automatic log loading on channel join

### Windows-Specific
- System tray with minimize-to-tray
- Taskbar flash on notifications
- Single instance enforcement: a second launch brings the running window forward
  (on Linux and macOS a second launch exits with "Linefeed is already running")
- Efficiency Mode (EcoQoS) for reduced power usage

## Installation

Release binaries support automatic updates. See [automatic updates and release
publication](docs/auto-updates.md) for behavior, recovery, and publishing steps.

### Pre-built Binaries

Download from the [Releases](https://github.com/faratech/linefeed/releases) page:
- `linefeed_arm64.exe` - Windows ARM64
- `linefeed_x64.exe` - Windows x64
- `linefeed_x86.exe` - Windows x86 (32-bit)
- `linefeed_linux_arm64` - Linux ARM64
- `linefeed_linux_x64` - Linux x86_64
- `linefeed_macos` - macOS universal (Apple Silicon + Intel)

macOS binaries are unsigned; on first run either right-click > Open, or run
`xattr -d com.apple.quarantine linefeed_macos`.

### Building from Source

**Requirements:**
- Rust 1.100.1+
- Python 3.10+ (for build script)
- llvm-mingw on `PATH` or `LLVM_MINGW_HOME` set when building Windows targets from Linux

**Quick build:**
```bash
# Clone the repository
git clone https://github.com/faratech/linefeed.git
cd linefeed

# Build for your platform
cargo build --release

# Or use the build script for optimized binaries
python3 build.py            # Windows ARM64 default
python3 build.py --linux    # Linux
python3 build.py --arm64    # Windows ARM64
python3 build.py --x64      # Windows x64
python3 build.py --x86      # Windows x86
python3 build.py --arm64 --x64
python3 build.py --all      # All platforms
```

Windows cross-builds look for `aarch64-w64-mingw32-*` and
`i686-w64-mingw32-*` tools on `PATH`. If they are not already on `PATH`, set
`LLVM_MINGW_HOME` to the llvm-mingw installation directory.

The build script runs `tools/update-deps.py --check` before building, uses
`cargo build --locked --profile dist`, and optionally compresses supported
outputs with UPX. Use `python3 build.py --update-deps` only when intentionally
updating dependency pins.

Output binaries are in `./dist/` when using `build.py`. Direct Cargo outputs
are in `./target/<profile>/` for native builds and
`./target/<target>/<profile>/` for cross-builds.

**Verification:**
```bash
cargo check --locked
cargo test --locked
cargo clippy --all-targets -- -D warnings
python3 tools/update-deps.py --check
python3 -m py_compile build.py tools/update-deps.py
```

## Commands

### Connection
| Command | Description |
|---------|-------------|
| `/server <host[:port]>` | Switch this window's connection to another server |
| `/server -m <host[:port]>` | Connect to another server in a new status window |
| `/disconnect` | Disconnect from server |
| `/reconnect` | Reconnect to server |
| `/quit [message]` | Disconnect with optional message |

### Channels
| Command | Description |
|---------|-------------|
| `/join <channel> [key]` | Join a channel (alias: `/j`) |
| `/part [#channel] [message]` | Leave channel (alias: `/leave`) |
| `/cycle` | Part and rejoin current channel (alias: `/hop`, `/rejoin`) |
| `/topic [text]` | View or set channel topic |
| `/names [#channel]` | List users in channel |
| `/list [pattern]` | List channels matching pattern |
| `/invite <nick>` | Invite user to current channel |
| `/knock <channel>` | Request invite to channel |
| `/history [#channel] [limit]` | Load paged IRCv3 server history; public `+H` channels do not require joining |
| `/history before\|after\|around <target> <ref> [limit]` | Query history relative to a timestamp or msgid |
| `/history between <target> <ref1> <ref2> [limit]` | Query history between two references |
| `/history targets <ref1> <ref2> [limit]` | List targets with history in a time range |
| `/markread [target] [timestamp=<time>\|*]` | Get or update an IRCv3 read marker |
| `/redact [target] <msgid> [reason]` | Redact a message by IRCv3 message ID |
| `/rename <#new-channel> [reason]` | Rename the current channel |
| `/relocate <#new-channel> [reason]` | Relocate the current channel |

### Messaging
| Command | Description |
|---------|-------------|
| `/msg <nick> <text>` | Send private message (alias: `/query`) |
| `/notice <target> <text>` | Send notice (alias: `/n`) |
| `/me <action>` | Send action message |
| `/say <text>` | Send text as message (even if starts with /) |
| `/amsg <text>` | Message all joined channels |
| `/ame <action>` | Action to all joined channels |
| `/onotice <text>` | Notice to channel operators |
| `/reply <msgid> <text>` | Reply to a message using its IRCv3 ID |
| `/react <msgid> <reaction>` | React to a message |
| `/typing active\|paused\|done` | Send an IRCv3 typing state |
| `/label <label> <IRC command>` | Send a command using IRCv3 labeled-response |
| `/cprivmsg <nick> <channel> <text>` | Send a channel-context private message |
| `/cnotice <nick> <channel> <text>` | Send a channel-context notice |
| `/wallchops <channel> <text>` | Message channel operators |
| `/wallvoices <channel> <text>` | Message voiced channel members |

### User Management
| Command | Description |
|---------|-------------|
| `/nick <newnick>` | Change your nickname |
| `/setname <real name>` | Change your IRCv3 real name |
| `/whois <nick>` | Get user information |
| `/whowas <nick>` | Get info on offline user |
| `/who <mask>` | Query matching users |
| `/userhost <nick>` | Get user@host |
| `/ison <nicks>` | Check if users are online |

### Channel Moderation
| Command | Description |
|---------|-------------|
| `/kick <nick> [reason]` | Kick user (alias: `/k`) |
| `/ban <mask>` | Ban user (+b) |
| `/unban <mask>` | Remove ban (-b) |
| `/kickban <nick> [reason]` | Ban and kick (alias: `/kb`) |
| `/op <nick>` | Give operator status (+o) |
| `/deop <nick>` | Remove operator status (-o) |
| `/voice <nick>` | Give voice (+v) |
| `/devoice <nick>` | Remove voice (-v) |
| `/mode <+/-modes>` | Set channel/user modes |

### Services
| Command | Description |
|---------|-------------|
| `/ns <command>` | Send to NickServ |
| `/cs <command>` | Send to ChanServ |
| `/ms <command>` | Send to MemoServ |
| `/hs <command>` | Send to HostServ |
| `/os <command>` | Send to OperServ |
| `/bs <command>` | Send to BotServ |

### CTCP
| Command | Description |
|---------|-------------|
| `/ctcp <nick> <command>` | Send CTCP request |
| `/version <nick>` | Query client version |
| `/ping <nick>` | Measure round-trip latency |

### Status
| Command | Description |
|---------|-------------|
| `/away [message]` | Set away status |
| `/back` | Clear away status |
| `/umode [modes]` | Set/view user modes |

### Privacy
| Command | Description |
|---------|-------------|
| `/ignore [mask]` | List or add to ignore list |
| `/unignore <mask>` | Remove from ignore list |
| `/silence [+/-mask]` | Server-side ignore |
| `/accept [nick]` | Manage callerid accept list |

### Monitoring
| Command | Description |
|---------|-------------|
| `/monitor + <nicks>` | Add nicks to monitor list |
| `/monitor - <nicks>` | Remove from monitor list |
| `/monitor l` | List monitored nicks |
| `/monitor c` | Clear monitor list |
| `/monitor s` | Show online monitored nicks |

If a slash command is not built in, Linefeed forwards a syntactically valid
alphabetic command to the server. This keeps vendor commands usable without a
client release; `/raw` remains available when exact wire syntax is needed.

### Nefarious IRCv3 Extensions
| Command | Description |
|---------|-------------|
| `/bouncer <subcommand> ...` | Manage Nefarious bouncer sessions and settings |
| `/persistence <subcommand> ...` | Manage persistence, replay, and profiles |
| `/metadata <subcommand> ...` | Query, set, clear, and subscribe to metadata |
| `/webpush <subcommand> ...` | Register or remove a web push endpoint |
| `/register <account> <email\|*> <password>` | Register an account |
| `/verify <account> <code>` | Verify an account when supported by server policy |
| `/token servicelist\|generate\|validate ...` | Use Nefarious external-service auth tokens |

The Connection tab includes pre-connect away status and a
Nefarious persistence profile. These are sent during registration, before
`CAP END`, as required by the corresponding drafts.

### Utility
| Command | Description |
|---------|-------------|
| `/clear` | Clear current window |
| `/lastlog <pattern>` | Search the latest loaded messages in the current window |
| `/search [text]` | Open saved-history search for the current conversation |
| `/settings` | Open settings dialog |
| `/shelp [topic]` | Request the server's HELP command |
| `/perform [command]` | View/add auto-perform commands |
| `/raw <command>` | Send raw IRC command |
| `/window tile\|cascade\|max\|restore` | Arrange the windows |
| `/window detach\|attach\|close\|new` | Detach, reattach or close this window, or open a new status window |
| `/echo <text>` | Echo text to current window |
| `/slap <nick>` | Slap someone with a trout |

## Keyboard Shortcuts

| Shortcut | Action |
|----------|--------|
| `Tab` | Complete a nickname or command. Press again to cycle through matches. |
| `Up/Down` | Command history |
| `Ctrl+F` | Search saved history in this conversation |
| `Ctrl+Shift+F` | Search saved history across networks |
| `Ctrl+P` | Open the searchable window switcher |
| `Alt+A` | Jump to the next unread conversation |
| `Shift+Enter` | Insert a newline in the composer |
| `Ctrl+W` | Close the active window |
| `Ctrl+Tab` | Next window (across networks) |
| `Ctrl+Shift+Tab` | Previous window |
| `Alt+1`-`Alt+9` | Go to a window by its position in the sidebar |
| `Ctrl+M` | Maximize / restore the windows |
| `Page Up/Down` | Scroll the active conversation by almost a page while keeping your draft in focus |

## Configuration

Settings are stored in:
- **Linux**: `~/.config/linefeed/settings.json`
- **Windows**: `%APPDATA%\linefeed\settings.json`

Window placement is stored next to it in `layout.json`, apart from
`settings.json` so moving a window never rewrites the file that holds
credentials.

Chat logs are stored in:
- **Linux**: `~/.config/linefeed/logs/<network>/<channel>.log`
- **Windows**: `%APPDATA%\linefeed\logs\<network>\<channel>.log`

Additional private state is stored alongside settings:

- `workspace.json`: the committed connection/workspace snapshot, drafts and reading anchors.
- `automation.json`: aliases, macros and keyboard bindings.
- `archive/`: structured message journals and a rebuildable SQLite search index. Existing text logs remain compatible and searchable; older entries without a reliable date are labeled accordingly.

Open Window → File sharing to choose files or use copied files. The destination is shown before uploading, and the resulting link is added to that conversation's draft for you to send. File sharing uses the standard FILEHOST protocol. In Connection settings, select the network-advertised service or configure a custom HTTPS endpoint and its separate credentials. Custom endpoints must support OPTIONS and raw POST with a 201 response and Location header. Typing, notification, workspace and automation controls are in Behavior; connection/account-specific choices remain in Connection.

## Architecture

```
src/
├── main.rs              # Entry point, frame loop, system tray integration
├── icon_data.rs         # Embedded application icon
├── systray.rs           # Windows system tray (Win32 API)
├── opener.rs            # Opening links in the browser
├── updater/             # Automatic updates (check, download, install on exit)
├── gui/
│   ├── app.rs           # App: sessions, settings, notifications, windows
│   ├── mod.rs           # Session: one connection's state and message handling
│   ├── connection.rs    # Per-session connection worker lifecycle
│   ├── windows.rs       # Window placement, tile/cascade, layout.json
│   ├── view.rs          # Drawing one window's contents
│   ├── types.rs         # Data structures, settings
│   ├── commands.rs      # Slash command processing
│   ├── queries.rs       # Replies to typed WHO, NAMES, TOPIC and MODE queries
│   ├── dialogs.rs       # Settings, connect, channel list dialogs
│   ├── formatting.rs    # IRC color parsing, text rendering
│   ├── scrollback.rs   # In-memory message indexes and reply previews
│   ├── helpers.rs       # Utility functions
│   └── logging.rs       # Chat history management
└── irc/
    ├── mod.rs           # Module exports
    ├── client.rs        # Async IRC connection, TLS, SASL
    ├── message.rs       # IRC protocol parsing
    └── numerics.rs      # IRC numeric constants
```

## Performance

Linefeed is designed for low resource usage:

- **Adaptive refresh rate**: Reduces from 100ms to 500ms when idle, and stops while disconnected with nothing to do
- **Minimized optimization**: Nothing is drawn while minimized; connections are still serviced 4 times a second
- **System tray mode**: Near-zero CPU when hidden to tray (Windows)
- **Batch message processing**: Handles high-traffic events smoothly
- Message IDs and replies are indexed within each conversation's retained history. New messages update only the affected quotes.
- **Efficiency Mode**: Uses Windows EcoQoS for power efficiency

To compare message processing with and without IRCv3 message IDs, run
`cargo test --locked timed_irc_bursts -- --ignored --nocapture`. It reports the
median duration of three 200-message batches after filling a 1,000-row buffer.
The test uses synthetic messages and requires no IRC connection.

## License

Creative Commons Attribution 4.0 International (CC BY 4.0) - See [LICENSE](LICENSE) for details.

You are free to share and adapt this work for any purpose, including
commercially, provided you give appropriate credit to the Linefeed project
(https://github.com/faratech/linefeed), link to the license, and indicate
if changes were made.

## Contributing

Contributions are welcome! Please feel free to submit issues and pull requests.

## Acknowledgments

- Built with [egui](https://github.com/emilk/egui) - Immediate mode GUI library
- IRC protocol implementation inspired by various open-source clients
