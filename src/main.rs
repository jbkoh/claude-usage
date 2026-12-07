//! Ubuntu/GNOME top-bar indicator showing Claude plan usage for several accounts.
//!
//! Every account is a Claude Code config directory (~/.claude, or a directory used with
//! CLAUDE_CONFIG_DIR). The OAuth token Claude Code keeps there is read, never written, and
//! sent to the usage endpoint behind Claude Code's /usage screen.

use std::cell::RefCell;
use std::fmt::Display;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::glib::{self, DateTime};
use gtk::{gio, prelude::*};
use libappindicator::{AppIndicator, AppIndicatorStatus};
use serde::Deserialize;
use serde_json::{Map, Value};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const DEFAULT_REFRESH_SECONDS: u32 = 300;

#[derive(Clone)]
struct Account {
    name: String,
    config_dir: PathBuf,
}

#[derive(Clone)]
struct Limit {
    label: String,
    group: String, // "session" or "weekly"
    percent: i64,
    resets_at: Option<DateTime>,
}

#[derive(Clone, Default)]
struct Usage {
    name: String,
    email: String,
    plan: String,
    limits: Vec<Limit>,
    error: String,
    fetched_at: Option<DateTime>,
}

// Only the fields used are declared; serde skips the rest without storing it.
#[derive(Deserialize)]
struct Credentials {
    #[serde(rename = "claudeAiOauth")]
    oauth: OAuth,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuth {
    access_token: String,
    subscription_type: Option<String>,
}

#[derive(Deserialize)]
struct AccountFile {
    #[serde(rename = "oauthAccount")]
    oauth_account: Option<AccountInfo>,
}

#[derive(Deserialize)]
struct AccountInfo {
    #[serde(rename = "emailAddress")]
    email_address: Option<String>,
}

#[derive(Deserialize)]
struct UsageResponse {
    limits: Vec<RawLimit>,
}

#[derive(Deserialize)]
struct RawLimit {
    kind: Option<String>,
    group: Option<String>,
    percent: Option<f64>,
    resets_at: Option<String>,
    scope: Option<Map<String, Value>>,
}

fn fail(message: impl Display) -> ! {
    eprintln!("claude-usage-indicator: {message}");
    std::process::exit(1)
}

fn config_path() -> PathBuf {
    glib::user_config_dir().join("claude-usage-indicator").join("config.json")
}

fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => glib::home_dir().join(rest),
        None => PathBuf::from(path),
    }
}

/// Returns the accounts to show and the refresh interval in seconds.
fn load_config() -> (Vec<Account>, u32) {
    let path = config_path();
    let config: Value = match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| fail(format!("{}: {e}", path.display()))),
        Err(_) => Value::Null,
    };
    let accounts: Vec<Account> = config["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            Some(Account { name: a["name"].as_str()?.to_string(), config_dir: expand_home(a["config_dir"].as_str()?) })
        })
        .collect();
    let refresh_seconds = config["refresh_seconds"].as_u64().map_or(DEFAULT_REFRESH_SECONDS, |s| s as u32);
    (if accounts.is_empty() { discover_accounts() } else { accounts }, refresh_seconds)
}

/// Every ~/.claude and ~/.claude-* directory that holds Claude Code credentials.
fn discover_accounts() -> Vec<Account> {
    let home = glib::home_dir();
    let mut dirs: Vec<PathBuf> = fs::read_dir(&home)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(".claude-")))
        .collect();
    dirs.sort();
    dirs.insert(0, home.join(".claude"));
    dirs.into_iter()
        .filter(|d| d.join(".credentials.json").is_file())
        .map(|d| {
            let dir_name = d.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let name = dir_name.strip_prefix(".claude-").unwrap_or("default").to_string();
            Account { name, config_dir: d }
        })
        .collect()
}

/// Email from Claude Code's account file (~/.claude.json for the default ~/.claude).
fn account_email(config_dir: &Path) -> String {
    let home = glib::home_dir();
    let mut candidates = vec![config_dir.join(".claude.json")];
    if config_dir == home.join(".claude") {
        candidates.push(home.join(".claude.json"));
    }
    candidates
        .iter()
        .find_map(|path| serde_json::from_str::<AccountFile>(&fs::read_to_string(path).ok()?).ok())
        .and_then(|file| file.oauth_account?.email_address)
        .unwrap_or_default()
}

fn fetch_usage(account: &Account) -> Usage {
    let mut usage =
        Usage { name: account.name.clone(), email: account_email(&account.config_dir), ..Default::default() };
    if let Err(error) = fill_limits(&mut usage, &account.config_dir) {
        usage.error = error;
    }
    usage
}

fn fill_limits(usage: &mut Usage, config_dir: &Path) -> Result<(), String> {
    let text = fs::read_to_string(config_dir.join(".credentials.json")).map_err(|e| match e.kind() {
        ErrorKind::NotFound => "not logged in (no .credentials.json)".to_string(),
        _ => format!(".credentials.json: {e}"),
    })?;
    let oauth = serde_json::from_str::<Credentials>(&text).map_err(|e| format!(".credentials.json: {e}"))?.oauth;
    usage.plan = capitalize(oauth.subscription_type.as_deref().unwrap_or(""));
    let response = ureq::get(USAGE_URL)
        .set("Authorization", &format!("Bearer {}", oauth.access_token))
        .set("anthropic-beta", "oauth-2025-04-20")
        .set("User-Agent", "claude-usage-indicator")
        .timeout(Duration::from_secs(20))
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(401, _) => "token expired: run claude with this account to renew it".to_string(),
            ureq::Error::Status(429, _) => "rate limited by the server, will retry".to_string(),
            ureq::Error::Status(code, _) => format!("HTTP {code}"),
            ureq::Error::Transport(t) => format!("network error: {t}"),
        })?;
    let body: UsageResponse = response.into_json().map_err(|e| format!("unexpected response: {e}"))?;
    usage.limits = body.limits.into_iter().map(parse_limit).collect();
    usage.fetched_at = DateTime::now_utc().ok();
    Ok(())
}

fn parse_limit(raw: RawLimit) -> Limit {
    let RawLimit { kind, group, percent, resets_at, scope } = raw;
    let group = group.unwrap_or_default();
    let scope_names: Vec<&str> =
        scope.iter().flat_map(|s| s.values()).filter_map(|v| v["display_name"].as_str()).collect();
    let label = if !scope_names.is_empty() {
        format!("{} ({})", capitalize(&group), scope_names.join(", "))
    } else {
        match kind.as_deref().unwrap_or("?") {
            "session" => "Session (5h)".to_string(),
            "weekly_all" => "Weekly (all models)".to_string(),
            other => other.to_string(),
        }
    };
    let resets_at = resets_at.and_then(|s| DateTime::from_iso8601(&s, None).ok());
    Limit { label, group, percent: percent.unwrap_or(0.0).round() as i64, resets_at }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars.flat_map(char::to_lowercase)).collect()).unwrap_or_default()
}

fn fmt_reset(ts: &DateTime) -> Option<String> {
    let minutes = ts.difference(&DateTime::now_utc().ok()?).as_minutes().max(0);
    let (days, hours, minutes) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    let left = if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else {
        format!("{minutes}m")
    };
    let (local, today) = (ts.to_local().ok()?, DateTime::now_local().ok()?);
    let same_day = (local.year(), local.day_of_year()) == (today.year(), today.day_of_year());
    Some(format!("resets {} (in {left})", local.format(if same_day { "%H:%M" } else { "%a %H:%M" }).ok()?))
}

/// Top-bar text for one account: session % / highest weekly %.
fn summary(usage: &Usage) -> String {
    if usage.limits.is_empty() {
        return format!("{} –", usage.name);
    }
    let highest = |group: &str| {
        let percent = usage.limits.iter().filter(|l| l.group == group).map(|l| l.percent).max();
        percent.map_or("–".to_string(), |p| format!("{p}%"))
    };
    let stale = if usage.error.is_empty() { "" } else { " ?" };
    format!("{} {}/{}{stale}", usage.name, highest("session"), highest("weekly"))
}

fn top_label(usages: &[Usage]) -> String {
    if usages.is_empty() {
        return "Claude: no accounts".to_string();
    }
    usages.iter().map(summary).collect::<Vec<_>>().join("  ·  ")
}

/// Menu lines for one account: a header, then one line per limit.
fn detail_lines(usage: &Usage) -> Vec<String> {
    let mut header = usage.name.clone();
    if !usage.email.is_empty() {
        header += &format!(" — {}", usage.email);
    }
    if !usage.plan.is_empty() {
        header += &format!(" ({})", usage.plan);
    }
    let mut lines = vec![header];
    for limit in &usage.limits {
        let mut line = format!("    {}: {}%", limit.label, limit.percent);
        if let Some(reset) = limit.resets_at.as_ref().and_then(fmt_reset) {
            line += &format!("  ·  {reset}");
        }
        lines.push(line);
    }
    if !usage.error.is_empty() {
        let stale = match &usage.fetched_at {
            Some(t) if !usage.limits.is_empty() => t
                .to_local()
                .and_then(|t| t.format("%H:%M"))
                .map(|t| format!(" (showing data from {t})"))
                .unwrap_or_default(),
            _ => String::new(),
        };
        lines.push(format!("    ⚠ {}{stale}", usage.error));
    }
    lines
}

struct App {
    accounts: Vec<Account>,
    usages: Vec<Usage>,
    updated: Option<DateTime>,
    busy: bool,
    indicator: AppIndicator,
    menu: gtk::Menu,
}

fn refresh(app: &Rc<RefCell<App>>) {
    let accounts = {
        let mut state = app.borrow_mut();
        if state.busy {
            return;
        }
        state.busy = true;
        state.accounts.clone()
    };
    let app = app.clone();
    glib::MainContext::default().spawn_local(async move {
        // The HTTP requests run on GIO's worker threads; the GTK work stays on this thread.
        let fetched = gio::spawn_blocking(move || accounts.iter().map(fetch_usage).collect::<Vec<_>>()).await;
        app.borrow_mut().busy = false;
        if let Ok(usages) = fetched {
            show(&app, usages);
        }
    });
}

fn show(app: &Rc<RefCell<App>>, mut usages: Vec<Usage>) {
    {
        let mut state = app.borrow_mut();
        for usage in &mut usages {
            let old = state.usages.iter().find(|old| old.name == usage.name);
            if let Some(old) = old.filter(|old| !usage.error.is_empty() && !old.limits.is_empty()) {
                // A failed refresh keeps the last good numbers.
                usage.limits = old.limits.clone();
                usage.fetched_at = old.fetched_at.clone();
            }
        }
        state.usages = usages;
        state.updated = DateTime::now_local().ok();
        let text = top_label(&state.usages);
        state.indicator.set_label(&text, &text);
    }
    build_menu(app);
}

fn build_menu(app: &Rc<RefCell<App>>) {
    let state = app.borrow();
    let menu = &state.menu;
    for child in menu.children() {
        // Destroy rather than just remove, so GTK frees the old items and their callbacks.
        unsafe { child.destroy() };
    }
    let add = |label: &str| {
        let item = gtk::MenuItem::with_label(label);
        menu.append(&item);
        item
    };
    for usage in &state.usages {
        for line in detail_lines(usage) {
            add(&line);
        }
        menu.append(&gtk::SeparatorMenuItem::new());
    }
    if state.accounts.is_empty() {
        add(&format!("No accounts found: list them in {}", config_path().display()));
        menu.append(&gtk::SeparatorMenuItem::new());
    }
    let updated = state.updated.as_ref().and_then(|t| t.format("Updated %H:%M").ok());
    add(updated.as_deref().unwrap_or("Loading…"));
    let app_for_refresh = app.clone();
    add("Refresh now").connect_activate(move |_| refresh(&app_for_refresh));
    add("Quit").connect_activate(|_| gtk::main_quit());
    menu.show_all();
}

/// The icon installed next to the binary, or the one in the source tree when run from target/.
fn icon_path() -> PathBuf {
    let beside_binary = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("claude-usage.svg")));
    beside_binary.filter(|p| p.exists()).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("claude-usage.svg"))
}

fn main() {
    let once = match std::env::args().nth(1).as_deref() {
        None => false,
        Some("--once") => true,
        Some(_) => {
            println!("usage: claude-usage-indicator [--once]\n\n  --once  print the usage in the terminal and exit");
            return;
        }
    };
    let (accounts, refresh_seconds) = load_config();
    if once {
        let usages: Vec<Usage> = accounts.iter().map(fetch_usage).collect();
        println!("{}", top_label(&usages));
        for usage in &usages {
            println!("{}", detail_lines(usage).join("\n"));
        }
        return;
    }

    // One indicator per session, however it was started. The lock lasts as long as `lock` is open.
    let lock = File::create(glib::user_runtime_dir().join("claude-usage-indicator.lock")).unwrap_or_else(|e| fail(e));
    if lock.try_lock().is_err() {
        fail("already running");
    }
    gtk::init().unwrap_or_else(|e| fail(e));

    let mut indicator = AppIndicator::new("claude-usage-indicator", &icon_path().to_string_lossy());
    indicator.set_status(AppIndicatorStatus::Active);
    indicator.set_label("Claude …", "");
    let mut menu = gtk::Menu::new();
    indicator.set_menu(&mut menu);

    let app = Rc::new(RefCell::new(App { accounts, usages: Vec::new(), updated: None, busy: false, indicator, menu }));
    build_menu(&app);
    refresh(&app);
    glib::timeout_add_seconds_local(refresh_seconds, move || {
        refresh(&app);
        glib::ControlFlow::Continue
    });
    gtk::main();
}
