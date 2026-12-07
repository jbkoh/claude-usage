# Claude Usage Indicator

A small top-bar indicator for Ubuntu (GNOME) that shows the current plan usage of several Claude accounts at once: the 5-hour session limit and the weekly limits, with reset times.

```
 ◔ default 0%/100%  ·  personal 42%/52%
```

Each account in the top bar shows `session % / weekly %`, where the weekly number is the highest of that account's weekly limits (all models, or a model-specific one such as Fable). A ` ?` after the numbers means the last refresh failed and the numbers shown are from an earlier one.

Clicking the indicator opens the full breakdown:

```
default — you@example.com (Team)
    Session (5h): 0%  ·  resets 14:49 (in 3h 17m)
    Weekly (all models): 73%  ·  resets 11:59 (in 27m)
    Weekly (Fable): 100%  ·  resets 11:59 (in 27m)
────────────
personal — you@example.org (Max)
    Session (5h): 42%  ·  resets 13:50 (in 2h 17m)
    Weekly (all models): 35%  ·  resets Tue 09:00 (in 21h 27m)
    Weekly (Fable): 52%  ·  resets Tue 09:00 (in 21h 27m)
────────────
Updated 11:32
Refresh now
Quit
```

## How it works

Every account is a Claude Code config directory: `~/.claude` for the default one, and any other directory you use with `CLAUDE_CONFIG_DIR`. Claude Code stores each account's OAuth login in `<dir>/.credentials.json`. Every 5 minutes the indicator reads that token and asks `https://api.anthropic.com/api/oauth/usage` (the endpoint behind Claude Code's `/usage` screen) for the account's limits.

The indicator only reads the credentials; it never writes or renews them. The token is sent to `api.anthropic.com` and nowhere else.

## Requirements

To run it:

- Ubuntu 22.04 or newer with the default GNOME desktop (X11 or Wayland).
- The "Ubuntu AppIndicators" GNOME extension, which Ubuntu enables by default.
- GTK3 and the Ayatana AppIndicator library, which come with Ubuntu Desktop.

To build it:

- Rust, installed with [rustup](https://rustup.rs).
- The GTK3 development files:

  ```bash
  sudo apt install libgtk-3-dev
  ```

## Setting up several accounts

If you have only logged in once, you have one account, in `~/.claude`. Give each extra account its own config directory and log in there once:

```bash
CLAUDE_CONFIG_DIR=~/.claude-personal claude    # then run /login inside Claude Code
```

Use the same `CLAUDE_CONFIG_DIR=...` whenever you want Claude Code to use that account (an alias such as `alias claude-personal='CLAUDE_CONFIG_DIR=~/.claude-personal claude'` helps).

## Install

```bash
cd /path/to/claude-usage
./install.sh
```

The installer builds the program (the first build takes a few minutes), then:

- copies the indicator to `~/.local/share/claude-usage-indicator/`,
- adds a `claude-usage-indicator` command in `~/.local/bin`,
- adds "Claude Usage Indicator" to Activities and to the apps started at login (`~/.config/autostart`),
- starts it, replacing a copy that is already running.

Run `./install.sh` again after changing the code to rebuild, install and restart it. Only one indicator runs at a time: starting a second one prints `already running` and exits.

To stop it, choose **Quit** in its menu. To start it again, open "Claude Usage Indicator" from Activities or run `claude-usage-indicator &`.

### Uninstall

```bash
pkill -f '(^|/)claude-usage-indicator$'
rm -r ~/.local/share/claude-usage-indicator
rm ~/.local/bin/claude-usage-indicator \
   ~/.local/share/applications/claude-usage-indicator.desktop \
   ~/.config/autostart/claude-usage-indicator.desktop
rm -r ~/.config/claude-usage-indicator    # only if you created a config file
```

## Running without installing

```bash
cd /path/to/claude-usage
cargo run --release                   # runs in the foreground; Ctrl+C or "Quit" stops it
```

To check what it sees without the top bar (handy when something looks wrong):

```bash
cargo run --release -- --once         # or, once installed: claude-usage-indicator --once
```

## Resource use

The indicator is a small Rust program (a 1.8 MB binary) using GTK3. Measured on Ubuntu 24.04 with two accounts: about 11 MB of memory (proportional set size; the 27 MB resident size is mostly GTK libraries shared with other programs), no CPU while idle, and under 0.01 s of CPU per refresh, which is two small HTTPS requests every 5 minutes. Memory stays flat over time: it was unchanged after 5,000 menu rebuilds, about 17 days of refreshes.

## Configuration (optional)

With no configuration, the indicator finds the accounts by itself: `~/.claude` (shown as `default`) and every `~/.claude-*` directory that has a `.credentials.json` (shown by its suffix, so `~/.claude-personal` is `personal`).

To choose the accounts, their names or the refresh interval, create `~/.config/claude-usage-indicator/config.json`. `config.example.json` is a starting point:

```json
{
  "refresh_seconds": 300,
  "accounts": [
    {"name": "Work", "config_dir": "~/.claude"},
    {"name": "Personal", "config_dir": "~/.claude-personal"}
  ]
}
```

Short names keep the top bar compact. Restart the indicator after editing the file (Quit, then start it again). Avoid refresh intervals much shorter than a few minutes: the usage endpoint rate-limits frequent polling.

## Troubleshooting

| What you see | What to do |
| --- | --- |
| `⚠ token expired: run claude with this account to renew it` | Access tokens last a few hours, and only Claude Code renews them. Start `claude` with that account's `CLAUDE_CONFIG_DIR` (any command will do); the next refresh picks up the new token. |
| `⚠ not logged in (no .credentials.json)` | Log in with `CLAUDE_CONFIG_DIR=<dir> claude` and `/login`, or fix `config_dir` in the config file. |
| `⚠ rate limited by the server, will retry` | The numbers from the last good refresh stay visible. Lengthen `refresh_seconds` if this keeps happening. |
| No indicator in the top bar | Check the extension: `gnome-extensions enable ubuntu-appindicators@ubuntu.com` (on Wayland, log out and back in after enabling it). |
| `claude-usage-indicator: already running` | One is already in the top bar. To replace it, quit it from its menu first, or run `./install.sh`, which restarts it. |

The usage endpoint is the one Claude Code itself uses, but it is not a documented public API, so a future change on Anthropic's side may need a small update to `parse_limit()` in `src/main.rs`.

## Files

- `src/main.rs`: the indicator (and the `--once` terminal mode)
- `Cargo.toml`, `Cargo.lock`: the Rust package and its pinned dependency versions
- `claude-usage.svg`: the top-bar icon
- `config.example.json`: example configuration
- `install.sh`: builds and installs it for the current user, starts it at login and starts it now
- `LICENSE`: the MIT license

## License

MIT. See [LICENSE](LICENSE).
