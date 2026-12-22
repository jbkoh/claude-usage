//! Ubuntu/GNOME top-bar indicator showing Claude, Codex and Antigravity plan usage for several accounts.
//!
//! Every account is a Claude Code config directory (~/.claude, or a directory used with
//! CLAUDE_CONFIG_DIR) or a Codex CLI one (~/.codex, or a directory used with CODEX_HOME). The
//! OAuth token the CLI keeps there is read, never written, and sent to the usage endpoint
//! behind Claude Code's /usage screen or Codex's /status screen.
//!
//! Antigravity is different: its usage comes from running `agy usage --json`, and only when the
//! user asks, because Google does not support automated polling on consumer plans.

use std::cell::RefCell;
use std::fmt::Display;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

use gtk::glib::{self, DateTime};
use gtk::{gio, prelude::*};
use libappindicator::{AppIndicator, AppIndicatorStatus};
use serde::Deserialize;
use serde_json::{Map, Value};

const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const DEFAULT_REFRESH_SECONDS: u32 = 300;

#[derive(Clone, Copy, PartialEq)]
enum Provider {
    Claude,
    Codex,
    Antigravity,
}

#[derive(Clone)]
struct Account {
    name: String,
    provider: Provider,
    config_dir: PathBuf, // empty for Antigravity, which has one login per user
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
    on_demand: bool, // refreshed only when the user asks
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

/// Codex's auth.json. `tokens` is missing or null when Codex is logged in with an API key.
#[derive(Deserialize)]
struct CodexAuth {
    tokens: Option<CodexTokens>,
}

#[derive(Deserialize)]
struct CodexTokens {
    access_token: String,
    account_id: Option<String>,
}

#[derive(Deserialize)]
struct CodexUsageResponse {
    email: Option<String>,
    plan_type: Option<String>,
    rate_limit: Option<CodexRateLimit>,
    additional_rate_limits: Option<Vec<CodexExtraLimit>>,
}

#[derive(Deserialize)]
struct CodexExtraLimit {
    limit_name: Option<String>,
    rate_limit: Option<CodexRateLimit>,
}

#[derive(Deserialize)]
struct CodexRateLimit {
    primary_window: Option<CodexWindow>,
    secondary_window: Option<CodexWindow>,
}

#[derive(Deserialize)]
struct CodexWindow {
    used_percent: f64,
    limit_window_seconds: i64,
    reset_at: Option<i64>,
}

/// The output of `agy usage --json`.
#[derive(Deserialize)]
struct AgyOutput {
    command: AgyCommand,
}

#[derive(Deserialize)]
struct AgyCommand {
    data: AgyData,
}

#[derive(Deserialize)]
struct AgyData {
    groups: Vec<AgyGroup>,
}

#[derive(Deserialize)]
struct AgyGroup {
    name: String,
    #[serde(default)]
    buckets: Vec<AgyBucket>,
}

#[derive(Deserialize)]
struct AgyBucket {
    window: String, // "5h" or "weekly"
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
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
            let provider = match &a["provider"] {
                Value::Null => Provider::Claude,
                Value::String(s) if s == "claude" => Provider::Claude,
                Value::String(s) if s == "codex" => Provider::Codex,
                Value::String(s) if s == "antigravity" => Provider::Antigravity,
                other => fail(format!(
                    "{}: provider must be \"claude\", \"codex\" or \"antigravity\", not {other}",
                    path.display()
                )),
            };
            let config_dir = match provider {
                Provider::Antigravity => PathBuf::new(),
                _ => expand_home(a["config_dir"].as_str()?),
            };
            Some(Account {
                name: a["name"].as_str()?.to_string(),
                provider,
                config_dir,
            })
        })
        .collect();
    let refresh_seconds = config["refresh_seconds"].as_u64().map_or(DEFAULT_REFRESH_SECONDS, |s| s as u32);
    (if accounts.is_empty() { discover_accounts() } else { accounts }, refresh_seconds)
}

/// Every Claude Code account (~/.claude, ~/.claude-*), then every Codex one (~/.codex, ~/.codex-*),
/// then Antigravity if its CLI is installed and has been used.
fn discover_accounts() -> Vec<Account> {
    let claude = config_dirs(".claude").into_iter().filter(|d| d.join(".credentials.json").is_file()).map(|d| {
        let dir_name = d.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let name = dir_name.strip_prefix(".claude-").unwrap_or("default").to_string();
        Account { name, provider: Provider::Claude, config_dir: d }
    });
    // Skips API-key logins, which have no plan usage to show.
    let codex = config_dirs(".codex").into_iter().filter(|d| read_codex_tokens(d).is_ok()).map(|d| {
        let name = d.file_name().unwrap_or_default().to_string_lossy().trim_start_matches('.').to_string();
        Account { name, provider: Provider::Codex, config_dir: d }
    });
    let used = glib::home_dir().join(".gemini/antigravity-cli").is_dir();
    let antigravity = (used && agy_path().is_some()).then(|| Account {
        name: "antigravity".to_string(),
        provider: Provider::Antigravity,
        config_dir: PathBuf::new(),
    });
    claude.chain(codex).chain(antigravity).collect()
}

/// ~/<base>, then every ~/<base>-* in order, whether or not they are logged in.
fn config_dirs(base: &str) -> Vec<PathBuf> {
    let home = glib::home_dir();
    let mut dirs: Vec<PathBuf> = fs::read_dir(&home)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&format!("{base}-"))))
        .collect();
    dirs.sort();
    dirs.insert(0, home.join(base));
    dirs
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

fn empty_usage(account: &Account) -> Usage {
    let on_demand = account.provider == Provider::Antigravity;
    Usage { name: account.name.clone(), on_demand, ..Default::default() }
}

fn fetch_usage(account: &Account) -> Usage {
    let mut usage = empty_usage(account);
    let result = match account.provider {
        Provider::Claude => fill_claude(&mut usage, &account.config_dir),
        Provider::Codex => fill_codex(&mut usage, &account.config_dir),
        Provider::Antigravity => fill_antigravity(&mut usage),
    };
    if let Err(error) = result {
        usage.error = error;
    }
    usage
}

/// The text of the file a CLI keeps its login in.
fn read_login(config_dir: &Path, file: &str) -> Result<String, String> {
    fs::read_to_string(config_dir.join(file)).map_err(|e| match e.kind() {
        ErrorKind::NotFound => format!("not logged in (no {file})"),
        _ => format!("{file}: {e}"),
    })
}

/// Sends a usage request; `cli` is the command that renews this account's token.
fn get_usage(request: ureq::Request, token: &str, cli: &str) -> Result<ureq::Response, String> {
    request
        .set("Authorization", &format!("Bearer {token}"))
        .set("User-Agent", "claude-usage-indicator")
        .timeout(Duration::from_secs(20))
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(401, _) => format!("token expired: run {cli} with this account to renew it"),
            ureq::Error::Status(429, _) => "rate limited by the server, will retry".to_string(),
            ureq::Error::Status(code, _) => format!("HTTP {code}"),
            ureq::Error::Transport(t) => format!("network error: {t}"),
        })
}

fn fill_claude(usage: &mut Usage, config_dir: &Path) -> Result<(), String> {
    usage.email = account_email(config_dir);
    let text = read_login(config_dir, ".credentials.json")?;
    let oauth = serde_json::from_str::<Credentials>(&text).map_err(|e| format!(".credentials.json: {e}"))?.oauth;
    usage.plan = capitalize(oauth.subscription_type.as_deref().unwrap_or(""));
    let request = ureq::get(CLAUDE_USAGE_URL).set("anthropic-beta", "oauth-2025-04-20");
    let response = get_usage(request, &oauth.access_token, "claude")?;
    let body: UsageResponse = response.into_json().map_err(|e| format!("unexpected response: {e}"))?;
    usage.limits = body.limits.into_iter().map(parse_limit).collect();
    usage.fetched_at = DateTime::now_utc().ok();
    Ok(())
}

fn read_codex_tokens(config_dir: &Path) -> Result<CodexTokens, String> {
    let text = read_login(config_dir, "auth.json")?;
    let auth: CodexAuth = serde_json::from_str(&text).map_err(|e| format!("auth.json: {e}"))?;
    auth.tokens.ok_or_else(|| "not logged in with ChatGPT (API keys have no plan usage)".to_string())
}

fn fill_codex(usage: &mut Usage, config_dir: &Path) -> Result<(), String> {
    let tokens = read_codex_tokens(config_dir)?;
    let mut request = ureq::get(CODEX_USAGE_URL);
    if let Some(id) = &tokens.account_id {
        request = request.set("ChatGPT-Account-Id", id);
    }
    let response = get_usage(request, &tokens.access_token, "codex")?;
    let body: CodexUsageResponse = response.into_json().map_err(|e| format!("unexpected response: {e}"))?;
    usage.email = body.email.unwrap_or_default();
    usage.plan = capitalize(body.plan_type.as_deref().unwrap_or(""));
    usage.limits = body.rate_limit.map(|r| codex_limits(r, None)).unwrap_or_default();
    for extra in body.additional_rate_limits.into_iter().flatten() {
        if let Some(rate_limit) = extra.rate_limit {
            usage.limits.extend(codex_limits(rate_limit, Some(extra.limit_name.as_deref().unwrap_or("other"))));
        }
    }
    usage.fetched_at = DateTime::now_utc().ok();
    Ok(())
}

/// The windows are told apart by length: some plans have only a long one, sent as the primary.
fn codex_limits(rate_limit: CodexRateLimit, scope: Option<&str>) -> Vec<Limit> {
    [rate_limit.primary_window, rate_limit.secondary_window]
        .into_iter()
        .flatten()
        .map(|window| {
            let hours = window.limit_window_seconds / 3600;
            let (group, mut label) = match hours {
                168 => ("weekly", "Weekly".to_string()),
                h if h > 24 => ("weekly", format!("Long-term ({}d)", h / 24)),
                h => ("session", format!("Session ({h}h)")),
            };
            if let Some(scope) = scope {
                label += &format!(" ({scope})");
            }
            Limit {
                label,
                group: group.to_string(),
                percent: window.used_percent.round() as i64,
                resets_at: window.reset_at.and_then(|t| DateTime::from_unix_utc(t).ok()),
            }
        })
        .collect()
}

/// The Antigravity CLI. ~/.local/bin is not always in the PATH of apps started at login.
fn agy_path() -> Option<PathBuf> {
    let fallback = glib::home_dir().join(".local/bin/agy");
    glib::find_program_in_path("agy").or_else(|| fallback.is_file().then_some(fallback))
}

fn fill_antigravity(usage: &mut Usage) -> Result<(), String> {
    let agy = agy_path().ok_or("agy (the Antigravity CLI) is not installed")?;
    let output = Command::new("timeout")
        .arg("30")
        .arg(agy)
        .args(["usage", "--json"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("agy: {e}"))?;
    if output.status.code() == Some(124) {
        return Err("agy usage took too long".to_string());
    }
    let parsed: AgyOutput = serde_json::from_slice(&output.stdout)
        .map_err(|_| "agy usage failed: run it in a terminal to see why (agy login signs in)".to_string())?;
    let (limits, unknown) = agy_limits(parsed.command.data.groups);
    usage.limits = limits;
    usage.fetched_at = DateTime::now_utc().ok();
    if unknown.is_empty() { Ok(()) } else { Err(format!("no percentage reported for {}", unknown.join(", "))) }
}

/// The limits, and the labels of those sent without a percentage. agy reports what is left, not
/// what is used.
fn agy_limits(groups: Vec<AgyGroup>) -> (Vec<Limit>, Vec<String>) {
    let several = groups.iter().filter(|g| !g.buckets.is_empty()).count() > 1;
    let (mut limits, mut unknown) = (Vec::new(), Vec::new());
    for group in groups {
        for bucket in group.buckets {
            let (kind, mut label) = match bucket.window.as_str() {
                "weekly" => ("weekly", "Weekly".to_string()),
                w if w.ends_with('h') => ("session", format!("Session ({w})")),
                w => ("weekly", capitalize(w)),
            };
            if several {
                label += &format!(" ({})", group.name);
            }
            let Some(remaining) = bucket.remaining_fraction else {
                unknown.push(label);
                continue;
            };
            let resets_at = bucket.reset_time.and_then(|s| DateTime::from_iso8601(&s, None).ok());
            let percent = ((1.0 - remaining) * 100.0).round() as i64;
            limits.push(Limit { label, group: kind.to_string(), percent, resets_at });
        }
    }
    (limits, unknown)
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

/// Whether the numbers may be out of date: the last refresh failed, or nobody asked for one lately.
fn is_stale(usage: &Usage) -> bool {
    let age = usage.fetched_at.as_ref().and_then(|t| Some(DateTime::now_utc().ok()?.difference(t).as_minutes()));
    !usage.error.is_empty() || (usage.on_demand && age.is_some_and(|minutes| minutes >= 10))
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
    let stale = if is_stale(usage) { " ?" } else { "" };
    format!("{} {}/{}{stale}", usage.name, highest("session"), highest("weekly"))
}

fn top_label(usages: &[Usage]) -> String {
    if usages.is_empty() {
        return "No accounts".to_string();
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
    if usage.on_demand && usage.error.is_empty() {
        let checked = usage.fetched_at.as_ref().and_then(|t| t.to_local().ok()?.format("%H:%M").ok());
        lines.push(match checked {
            Some(time) => format!("    Checked {time}  ·  updates only with \"Refresh now\""),
            None => "    Choose \"Refresh now\" to load".to_string(),
        });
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

/// `asked` is true when the user chose "Refresh now"; on-demand accounts are left alone otherwise.
fn refresh(app: &Rc<RefCell<App>>, asked: bool) {
    let (accounts, old) = {
        let mut state = app.borrow_mut();
        if state.busy {
            return;
        }
        state.busy = true;
        (state.accounts.clone(), state.usages.clone())
    };
    let app = app.clone();
    glib::MainContext::default().spawn_local(async move {
        // The HTTP requests run on GIO's worker threads; the GTK work stays on this thread.
        let fetched = gio::spawn_blocking(move || {
            let fetch = |(i, account): (usize, &Account)| match account.provider {
                Provider::Antigravity if !asked => old.get(i).cloned().unwrap_or_else(|| empty_usage(account)),
                _ => fetch_usage(account),
            };
            accounts.iter().enumerate().map(fetch).collect::<Vec<_>>()
        })
        .await;
        app.borrow_mut().busy = false;
        if let Ok(usages) = fetched {
            show(&app, usages);
        }
    });
}

fn show(app: &Rc<RefCell<App>>, mut usages: Vec<Usage>) {
    {
        let mut state = app.borrow_mut();
        // Every refresh covers the same accounts in the same order. Names may repeat.
        for (usage, old) in usages.iter_mut().zip(&state.usages) {
            if !usage.error.is_empty() && usage.limits.is_empty() && !old.limits.is_empty() {
                // A failed refresh keeps the last good numbers.
                usage.email = old.email.clone();
                usage.plan = old.plan.clone();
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
    add("Refresh now").connect_activate(move |_| refresh(&app_for_refresh, true));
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
    indicator.set_label("Usage …", "");
    let mut menu = gtk::Menu::new();
    indicator.set_menu(&mut menu);

    let app = Rc::new(RefCell::new(App { accounts, usages: Vec::new(), updated: None, busy: false, indicator, menu }));
    build_menu(&app);
    refresh(&app, false);
    glib::timeout_add_seconds_local(refresh_seconds, move || {
        refresh(&app, false);
        glib::ControlFlow::Continue
    });
    gtk::main();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(json: &str, scope: Option<&str>) -> Vec<(String, String, i64)> {
        let parsed = codex_limits(serde_json::from_str(json).unwrap(), scope);
        parsed.into_iter().map(|l| (l.group, l.label, l.percent)).collect()
    }

    #[test]
    fn codex_session_and_weekly() {
        let json = r#"{"primary_window": {"used_percent": 6, "limit_window_seconds": 18000, "reset_at": 1797935055},
                       "secondary_window": {"used_percent": 1, "limit_window_seconds": 604800, "reset_at": null}}"#;
        let expected = [("session", "Session (5h)", 6), ("weekly", "Weekly", 1)];
        assert_eq!(limits(json, None), expected.map(|(g, l, p)| (g.to_string(), l.to_string(), p)));
    }

    #[test]
    fn codex_weekly_only_with_scope() {
        let json = r#"{"primary_window": {"used_percent": 40, "limit_window_seconds": 604800, "reset_at": 1797935055},
                       "secondary_window": null}"#;
        assert_eq!(limits(json, Some("Spark")), [("weekly".to_string(), "Weekly (Spark)".to_string(), 40)]);
    }

    #[test]
    fn agy_reports_used_not_remaining() {
        let json = r#"[{"name": "Gemini Models", "buckets": [
                          {"window": "weekly", "remaining_fraction": 0.98, "reset_time": "2026-12-29T19:34:09Z"},
                          {"window": "5h", "remaining_fraction": 0.25}, {"window": "monthly"}]},
                       {"name": "Third-Party Models", "buckets": []}]"#;
        let (limits, unknown) = agy_limits(serde_json::from_str(json).unwrap());
        let got: Vec<_> = limits.iter().map(|l| (l.group.as_str(), l.label.as_str(), l.percent)).collect();
        assert_eq!(got, [("weekly", "Weekly", 2), ("session", "Session (5h)", 75)]);
        assert!(limits[0].resets_at.is_some());
        assert_eq!(unknown, ["Monthly"]);
    }

    #[test]
    fn on_demand_numbers_go_stale() {
        let now = DateTime::now_utc().unwrap();
        let at = |minutes| Usage { on_demand: true, fetched_at: now.add_minutes(minutes).ok(), ..Default::default() };
        assert!(!is_stale(&at(-1)));
        assert!(is_stale(&at(-11)));
        assert!(!is_stale(&Usage { on_demand: false, ..at(-11) }));
    }

    #[test]
    fn codex_api_key_login_has_no_tokens() {
        let auth: CodexAuth = serde_json::from_str(r#"{"OPENAI_API_KEY": "x", "tokens": null}"#).unwrap();
        assert!(auth.tokens.is_none());
    }
}
