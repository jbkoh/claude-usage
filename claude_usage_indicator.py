#!/usr/bin/python3
"""Ubuntu/GNOME top-bar indicator showing Claude plan usage for several accounts.

Every account is a Claude Code config directory (~/.claude, or a directory used
with CLAUDE_CONFIG_DIR). The OAuth token Claude Code keeps there is read, never
written, and sent to the usage endpoint behind Claude Code's /usage screen.
"""

import argparse
import fcntl
import json
import signal
import sys
import threading
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path

import gi

gi.require_version("Gtk", "3.0")
try:
    gi.require_version("AyatanaAppIndicator3", "0.1")
    from gi.repository import AyatanaAppIndicator3 as AppIndicator
except ValueError:
    gi.require_version("AppIndicator3", "0.1")
    from gi.repository import AppIndicator3 as AppIndicator
from gi.repository import GLib, Gtk

USAGE_URL = "https://api.anthropic.com/api/oauth/usage"
CONFIG_PATH = Path.home() / ".config" / "claude-usage-indicator" / "config.json"
ICON_PATH = Path(__file__).resolve().parent / "claude-usage.svg"
DEFAULT_REFRESH_SECONDS = 300
KIND_LABELS = {"session": "Session (5h)", "weekly_all": "Weekly (all models)"}


@dataclass
class Limit:
    label: str
    group: str  # "session" or "weekly"
    percent: int
    resets_at: datetime | None


@dataclass
class Usage:
    name: str
    email: str = ""
    plan: str = ""
    limits: list[Limit] = field(default_factory=list)
    error: str = ""
    fetched_at: datetime | None = None


def load_config():
    """Return ([(name, config_dir), ...], refresh_seconds)."""
    cfg = json.loads(CONFIG_PATH.read_text()) if CONFIG_PATH.exists() else {}
    accounts = [(a["name"], Path(a["config_dir"]).expanduser()) for a in cfg.get("accounts", [])]
    return accounts or discover_accounts(), int(cfg.get("refresh_seconds", DEFAULT_REFRESH_SECONDS))


def discover_accounts():
    """Every ~/.claude and ~/.claude-* directory that holds Claude Code credentials."""
    home = Path.home()
    dirs = [home / ".claude", *sorted(home.glob(".claude-*"))]
    return [("default" if d.name == ".claude" else d.name.removeprefix(".claude-"), d)
            for d in dirs if (d / ".credentials.json").is_file()]


def account_email(config_dir):
    """Email from Claude Code's account file (~/.claude.json for the default ~/.claude)."""
    candidates = [config_dir / ".claude.json"]
    if config_dir == Path.home() / ".claude":
        candidates.append(Path.home() / ".claude.json")
    for path in candidates:
        try:
            return json.loads(path.read_text()).get("oauthAccount", {}).get("emailAddress", "")
        except (OSError, ValueError):
            continue
    return ""


def fetch_usage(name, config_dir):
    usage = Usage(name=name, email=account_email(config_dir))
    try:
        oauth = json.loads((config_dir / ".credentials.json").read_text())["claudeAiOauth"]
        usage.plan = (oauth.get("subscriptionType") or "").capitalize()
        request = urllib.request.Request(USAGE_URL, headers={
            "Authorization": f"Bearer {oauth['accessToken']}",
            "anthropic-beta": "oauth-2025-04-20",
            "User-Agent": "claude-usage-indicator",
        })
        with urllib.request.urlopen(request, timeout=20) as response:
            usage.limits = [parse_limit(lim) for lim in json.load(response)["limits"]]
        usage.fetched_at = datetime.now(timezone.utc)
    except FileNotFoundError:
        usage.error = "not logged in (no .credentials.json)"
    except urllib.error.HTTPError as e:
        usage.error = {401: "token expired: run claude with this account to renew it",
                       429: "rate limited by the server, will retry"}.get(e.code, f"HTTP {e.code}")
    except (urllib.error.URLError, TimeoutError) as e:
        usage.error = f"network error: {getattr(e, 'reason', e)}"
    except Exception as e:  # keep the indicator alive whatever the response looks like
        usage.error = f"{type(e).__name__}: {e}"
    return usage


def parse_limit(lim):
    scope = lim.get("scope") or {}
    names = [v["display_name"] for v in scope.values() if isinstance(v, dict) and v.get("display_name")]
    if names:
        label = f"{lim.get('group', '').capitalize()} ({', '.join(names)})"
    else:
        kind = lim.get("kind") or "?"
        label = KIND_LABELS.get(kind, kind)
    resets_at = datetime.fromisoformat(lim["resets_at"]) if lim.get("resets_at") else None
    return Limit(label, lim.get("group", ""), round(lim.get("percent") or 0), resets_at)


def fmt_pct(percent):
    return "–" if percent is None else f"{percent}%"


def fmt_reset(ts):
    if ts is None:
        return ""
    minutes = max(0, int((ts - datetime.now(timezone.utc)).total_seconds() // 60))
    days, minutes = divmod(minutes, 1440)
    hours, minutes = divmod(minutes, 60)
    left = f"{days}d {hours}h" if days else f"{hours}h {minutes:02d}m" if hours else f"{minutes}m"
    local = ts.astimezone()
    when = local.strftime("%H:%M" if local.date() == datetime.now().date() else "%a %H:%M")
    return f"resets {when} (in {left})"


def summary(usage):
    """Top-bar text for one account: session % / highest weekly %."""
    if not usage.limits:
        return f"{usage.name} –"
    session = max((lim.percent for lim in usage.limits if lim.group == "session"), default=None)
    weekly = max((lim.percent for lim in usage.limits if lim.group == "weekly"), default=None)
    return f"{usage.name} {fmt_pct(session)}/{fmt_pct(weekly)}" + (" ?" if usage.error else "")


def top_label(usages):
    return "  ·  ".join(summary(u) for u in usages) or "Claude: no accounts"


def detail_lines(usage):
    """Menu lines for one account: a header, then one line per limit."""
    lines = [usage.name + (f" — {usage.email}" if usage.email else "") + (f" ({usage.plan})" if usage.plan else "")]
    for lim in usage.limits:
        lines.append("    " + "  ·  ".join(filter(None, [f"{lim.label}: {lim.percent}%", fmt_reset(lim.resets_at)])))
    if usage.error:
        stale = f" (showing data from {usage.fetched_at.astimezone():%H:%M})" if usage.limits else ""
        lines.append(f"    ⚠ {usage.error}{stale}")
    return lines


class UsageIndicator:
    def __init__(self, accounts, refresh_seconds):
        self.accounts = accounts
        self.usages = []
        self.updated = None
        self.busy = False
        self.indicator = AppIndicator.Indicator.new(
            "claude-usage-indicator", str(ICON_PATH), AppIndicator.IndicatorCategory.APPLICATION_STATUS)
        self.indicator.set_status(AppIndicator.IndicatorStatus.ACTIVE)
        self.indicator.set_label("Claude …", "")
        self.build_menu()
        self.refresh()
        GLib.timeout_add_seconds(refresh_seconds, self.refresh)

    def refresh(self, *_):
        if not self.busy:
            self.busy = True
            threading.Thread(target=self.fetch_all, daemon=True).start()
        return GLib.SOURCE_CONTINUE

    def fetch_all(self):  # runs in a worker thread: no GTK calls here
        usages = [fetch_usage(name, config_dir) for name, config_dir in self.accounts]
        GLib.idle_add(self.show, usages)

    def show(self, usages):
        previous = {u.name: u for u in self.usages}
        for u in usages:
            old = previous.get(u.name)
            if u.error and old and old.limits:  # a failed refresh keeps the last good numbers
                u.limits, u.fetched_at = old.limits, old.fetched_at
        self.usages, self.updated, self.busy = usages, datetime.now(), False
        text = top_label(usages)
        self.indicator.set_label(text, text)
        self.build_menu()
        return GLib.SOURCE_REMOVE

    def build_menu(self):
        menu = Gtk.Menu()

        def add(label, callback=None):
            item = Gtk.MenuItem(label=label)
            if callback:
                item.connect("activate", callback)
            menu.append(item)

        for usage in self.usages:
            for line in detail_lines(usage):
                add(line)
            menu.append(Gtk.SeparatorMenuItem())
        if not self.accounts:
            add(f"No accounts found: list them in {CONFIG_PATH}")
            menu.append(Gtk.SeparatorMenuItem())
        add(f"Updated {self.updated:%H:%M}" if self.updated else "Loading…")
        add("Refresh now", self.refresh)
        add("Quit", lambda _item: Gtk.main_quit())
        menu.show_all()
        self.indicator.set_menu(menu)


def main():
    parser = argparse.ArgumentParser(description="Top-bar indicator for Claude plan usage.")
    parser.add_argument("--once", action="store_true", help="print the usage in the terminal and exit")
    args = parser.parse_args()
    accounts, refresh_seconds = load_config()
    if args.once:
        usages = [fetch_usage(name, config_dir) for name, config_dir in accounts]
        print(top_label(usages))
        for usage in usages:
            print("\n".join(detail_lines(usage)))
        return
    lock = open(Path(GLib.get_user_runtime_dir()) / "claude-usage-indicator.lock", "w")
    try:  # one indicator per session, however it was started
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        sys.exit("claude-usage-indicator is already running")
    signal.signal(signal.SIGINT, signal.SIG_DFL)  # let Ctrl+C quit
    UsageIndicator(accounts, refresh_seconds)
    Gtk.main()


if __name__ == "__main__":
    main()
