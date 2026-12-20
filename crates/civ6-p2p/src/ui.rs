use crate::{
    embedded_mod, lan_bridge, launcher, mods, oos_watch, p2p, patcher, prefs, reporter, tuner,
    updater, CHUNK_SIZE, PROTOCOL_VERSION,
};
use anyhow::{bail, Context, Result};
use civ6_protocol::manifest::{ModEntry, ModFileEntry, ModManifest};
use civ6_protocol::{ControlMessage, PeerRosterEntry};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, Mutex};

#[derive(Debug, Clone, Serialize)]
struct ModUiItem {
    mod_id: String,
    name: String,
    version: String,
    file_count: usize,
    size_bytes: u64,
    enabled: bool,
    /// "clean" | "auto_patched" | "risk"
    status_kind: String,
    risk_warning: Option<String>,
    patch_summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
struct SyncProgress {
    active: bool,
    files_done: usize,
    files_total: usize,
    bytes_done: u64,
    bytes_total: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
struct UiState {
    version: String,
    mode: String, // "idle" | "hosting" | "joining" | "connected"
    join_code: Option<String>,
    status: String,
    attach_status: String,
    civ6_running: bool,
    civ6_exe_detected: Option<String>,
    temp_mods_active: bool,
    host_lobby_live: bool,
    session_game_tag: Option<String>,
    prefs: prefs::UserPrefs,
    mods: Vec<ModUiItem>,
    enabled_mod_count: usize,
    enabled_mod_mb: f64,
    risky_enabled_names: Vec<String>,
    auto_patched_count: usize,
    roster: Vec<PeerRosterEntry>,
    sync_progress: SyncProgress,
    update: Option<updater::UpdateInfo>,
    logs: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct HostReq {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JoinReq {
    code: String,
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ToggleModReq {
    mod_id: String,
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct SavePrefsReq {
    display_name: Option<String>,
    civ6_exe_override: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReportReq {
    kind: Option<String>,
    summary: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenUrlReq {
    url: String,
}

#[derive(Debug, Clone)]
struct LobbySignal {
    nonce: String,
    game_tag: String,
}

struct AppCtx {
    state: Mutex<UiState>,
    next_slot: AtomicU8,
    launch_tx: broadcast::Sender<LobbySignal>,
}

impl AppCtx {
    async fn push_log(&self, msg: impl Into<String>) {
        let mut s = self.state.lock().await;
        s.logs.push(msg.into());
        if s.logs.len() > 120 {
            let drain = s.logs.len() - 120;
            s.logs.drain(0..drain);
        }
    }

    async fn recompute_mod_summary(&self) {
        let mut s = self.state.lock().await;
        let mut count = 0usize;
        let mut bytes = 0u64;
        let mut risky_names = Vec::new();
        let mut patched = 0usize;
        for m in &s.mods {
            if m.enabled {
                count += 1;
                bytes += m.size_bytes;
                if m.status_kind == "risk" {
                    risky_names.push(m.name.clone());
                } else if m.status_kind == "auto_patched" {
                    patched += 1;
                }
            }
        }
        s.enabled_mod_count = count;
        s.enabled_mod_mb = bytes as f64 / (1024.0 * 1024.0);
        s.risky_enabled_names = risky_names;
        s.auto_patched_count = patched;
    }
}

/// Runs the UI HTTP server on an explicit port (for browser preview / visual testing).
pub async fn run_headless_server(port: u16) -> Result<()> {
    let (tx, _rx) = std::sync::mpsc::channel();
    run_backend_server(port, tx).await
}

/// Starts the localhost HTTP backend on a tokio runtime thread, then opens a native
/// Windows WebView2 desktop window (`tao` + `wry`) on the main thread.
pub fn run_native_launcher() -> Result<()> {
    updater::cleanup_old_exe();
    let (url_tx, url_rx) = std::sync::mpsc::channel::<String>();

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async move {
            if let Err(e) = run_backend_server(0, url_tx).await {
                eprintln!("Backend server error: {}", e);
            }
        });
    });

    let url = url_rx
        .recv()
        .context("Failed to start local launcher server")?;

    if let Err(e) = open_native_window(&url) {
        eprintln!("WebView2 unavailable ({}), opening in default browser...", e);
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &url])
            .spawn();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
    Ok(())
}

fn make_tray_rgba_icon() -> tray_icon::Icon {
    // 32x32 deep navy shield with brushed gold "C" accent (zero external .ico dependency)
    let w = 32u32;
    let h = 32u32;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= 14.5 {
                if dist >= 11.8 {
                    // Gold rim
                    rgba[idx..idx + 4].copy_from_slice(&[242, 210, 130, 255]);
                } else if (dist >= 5.2 && dist <= 8.2) && !(dx > 2.5 && dy.abs() < 4.5) {
                    // Gold "C" emblem
                    rgba[idx..idx + 4].copy_from_slice(&[242, 210, 130, 255]);
                } else {
                    // Deep Civ navy fill
                    rgba[idx..idx + 4].copy_from_slice(&[17, 28, 46, 255]);
                }
            }
        }
    }
    tray_icon::Icon::from_rgba(rgba, w, h).expect("valid 32x32 RGBA tray icon")
}

fn open_native_window(url: &str) -> Result<()> {
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoop};
    use tao::window::WindowBuilder;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{MouseButton, TrayIconBuilder, TrayIconEvent};
    use wry::WebViewBuilder;

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title(format!("Civ 6 P2P Launcher v{}", updater::CURRENT_VERSION))
        .with_inner_size(LogicalSize::new(1080.0, 760.0))
        .with_min_inner_size(LogicalSize::new(760.0, 560.0))
        .build(&event_loop)?;

    let _webview = WebViewBuilder::new().with_url(url).build(&window)?;

    // Build Windows System Tray icon so closing the window hides to tray (keeps P2P tunnel alive!)
    let tray_menu = Menu::new();
    let item_open = MenuItem::new("Open Civ 6 P2P Launcher", true, None);
    let item_restore = MenuItem::new("Restore My Original Mods", true, None);
    let item_quit = MenuItem::new("Quit Civ 6 P2P", true, None);
    let _ = tray_menu.append(&item_open);
    let _ = tray_menu.append(&item_restore);
    let _ = tray_menu.append(&item_quit);

    let open_id = item_open.id().clone();
    let restore_id = item_restore.id().clone();
    let quit_id = item_quit.id().clone();

    let _tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_tooltip(format!("Civ 6 P2P Launcher v{} (Running)", updater::CURRENT_VERSION))
        .with_icon(make_tray_rgba_icon())
        .build()
        .ok();

    let menu_rx = MenuEvent::receiver();
    let tray_rx = TrayIconEvent::receiver();

    event_loop.run(move |event, _, control_flow| {
        *control_flow =
            ControlFlow::WaitUntil(std::time::Instant::now() + std::time::Duration::from_millis(50));

        // Handle tray left-click -> restore window
        if let Ok(TrayIconEvent::Click {
            button: MouseButton::Left,
            ..
        }) = tray_rx.try_recv()
        {
            window.set_visible(true);
            window.set_focus();
        }

        // Handle tray menu actions
        if let Ok(ev) = menu_rx.try_recv() {
            if ev.id == open_id {
                window.set_visible(true);
                window.set_focus();
            } else if ev.id == restore_id {
                if launcher::find_running_civ6_pid().ok().flatten().is_none() {
                    let _ = mods::clean_staged_mods();
                }
                window.set_visible(true);
                window.set_focus();
            } else if ev.id == quit_id {
                // Safe restore if Civ 6 is not running before quitting
                if launcher::find_running_civ6_pid().ok().flatten().is_none() {
                    let _ = mods::clean_staged_mods();
                }
                *control_flow = ControlFlow::Exit;
            }
        }

        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            // Persist in system tray on X click so players never accidentally drop their P2P match
            window.set_visible(false);
        }
    });
}

async fn run_backend_server(port: u16, url_tx: std::sync::mpsc::Sender<String>) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let actual_port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{}", actual_port);

    let user_prefs = prefs::UserPrefs::load();
    let detected = launcher::find_civ6_executable(user_prefs.civ6_exe_override.as_deref())
        .map(|p| p.to_string_lossy().into_owned());
    let running = launcher::find_running_civ6_pid().ok().flatten().is_some();

    // Crash-recovery check: if a previous temporary mod session wasn't cleaned and Civ 6 isn't running, restore now!
    let mut startup_logs = Vec::new();
    let mut temp_mods_active = mods::ModSessionJournal::load().map(|j| j.active).unwrap_or(false);
    if temp_mods_active && !running {
        if mods::clean_staged_mods().unwrap_or(false) {
            temp_mods_active = false;
            startup_logs.push("Recovered from previous session: restored your original mods cleanly.".to_string());
        }
    }

    let (launch_tx, _) = broadcast::channel::<LobbySignal>(16);
    let ctx = Arc::new(AppCtx {
        state: Mutex::new(UiState {
            version: updater::CURRENT_VERSION.to_string(),
            mode: "idle".to_string(),
            status: "Ready. Create a room or paste a friend's Join Code.".to_string(),
            civ6_running: running,
            civ6_exe_detected: detected,
            temp_mods_active,
            prefs: user_prefs,
            logs: startup_logs,
            ..Default::default()
        }),
        next_slot: AtomicU8::new(2),
        launch_tx,
    });

    // Background 1: scan Mods.sqlite and run live Lua desync audit + auto-patch detection
    {
        let c = ctx.clone();
        tokio::spawn(async move {
            match mods::build_host_mod_catalog(true) {
                Ok(cat) => {
                    let excluded = c.state.lock().await.prefs.excluded_mod_ids.clone();
                    let mut items: Vec<ModUiItem> = cat
                        .manifest
                        .mods
                        .iter()
                        .map(|m| {
                            let size_bytes: u64 = m.files.iter().map(|f| f.size).sum();
                            let enabled = !excluded.contains(&m.mod_id);
                            let audit = cat
                                .mod_roots
                                .get(&m.mod_id)
                                .map(|dir| patcher::audit_mod_directory(dir))
                                .unwrap_or(patcher::ModAuditResult {
                                    issues: vec![],
                                    auto_patchable: false,
                                    patch_summary: None,
                                    gameplay_lua_paths: vec![],
                                });
                            let (status_kind, risk_warning) = if audit.issues.is_empty() {
                                ("clean".to_string(), None)
                            } else if audit.auto_patchable {
                                ("auto_patched".to_string(), None)
                            } else {
                                ("risk".to_string(), Some(audit.issues.join("; ")))
                            };
                            ModUiItem {
                                mod_id: m.mod_id.clone(),
                                name: clean_civ6_color_tags(&m.name),
                                version: m.version.clone(),
                                file_count: m.files.len(),
                                size_bytes,
                                enabled,
                                status_kind,
                                risk_warning,
                                patch_summary: audit.patch_summary,
                            }
                        })
                        .collect();
                    items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                    c.state.lock().await.mods = items;
                    c.recompute_mod_summary().await;
                }
                Err(e) => {
                    c.push_log(format!("Mod scan error: {}", e)).await;
                }
            }
        });
    }

    // Background 2: periodic Civ 6 process monitor + auto-restore temporary mods when Civ 6 closes
    {
        let c = ctx.clone();
        tokio::spawn(async move {
            let mut was_running = c.state.lock().await.civ6_running;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                let running = launcher::find_running_civ6_pid().ok().flatten().is_some();
                c.state.lock().await.civ6_running = running;
                if was_running && !running {
                    let active = c.state.lock().await.temp_mods_active;
                    if active {
                        c.push_log("Civ 6 closed. Waiting 15s grace before restoring original mods...").await;
                        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                        if launcher::find_running_civ6_pid().ok().flatten().is_none() {
                            if mods::clean_staged_mods().unwrap_or(false) {
                                c.state.lock().await.temp_mods_active = false;
                                c.push_log("Temporary session mods unloaded. Original mod setup restored!").await;
                            }
                        }
                    }
                }
                was_running = running;
            }
        });
    }

    // Background 3: check GitHub Releases for auto-updates
    {
        let c = ctx.clone();
        tokio::spawn(async move {
            if let Ok(info) = updater::check_for_update().await {
                if info.update_available {
                    c.push_log(format!(
                        "Update available: v{} (current v{})",
                        info.latest_version, info.current_version
                    ))
                    .await;
                }
                c.state.lock().await.update = Some(info);
            }
        });
    }

    println!("Civ 6 P2P UI server listening at {}", url);
    let _ = url_tx.send(url);

    loop {
        let (stream, _) = listener.accept().await?;
        let c = ctx.clone();
        tokio::spawn(async move {
            let _ = handle_http(stream, c).await;
        });
    }
}

fn clean_civ6_color_tags(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '[' {
            let mut tag = String::new();
            for c2 in chars.by_ref() {
                if c2 == ']' {
                    break;
                }
                tag.push(c2);
            }
            if !tag.starts_with("COLOR") && tag != "ENDCOLOR" {
                out.push('[');
                out.push_str(&tag);
                out.push(']');
            }
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim();
    match trimmed {
        "LOC_YNAMP_TITLE" => "Yet (not) Another Maps Pack".to_string(),
        "LOC_MOD_QUEUE_NAME" => "Production Queue".to_string(),
        _ => trimmed.to_string(),
    }
}

async fn handle_http(mut stream: TcpStream, ctx: Arc<AppCtx>) -> Result<()> {
    let mut buf = vec![0u8; 65536];
    let n = stream.read(&mut buf).await?;
    if n == 0 {
        return Ok(());
    }
    let req_str = String::from_utf8_lossy(&buf[..n]);
    let first_line = req_str.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let path = parts.next().unwrap_or("/");
    let body = req_str
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.trim())
        .unwrap_or("");

    match (method, path) {
        ("GET", "/") => {
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", INDEX_HTML).await?;
        }
        ("GET", "/api/state") => {
            let snap = ctx.state.lock().await.clone();
            let json = serde_json::to_string(&snap)?;
            respond(&mut stream, "200 OK", "application/json", &json).await?;
        }
        ("POST", "/api/toggle-mod") => {
            if let Ok(req) = serde_json::from_str::<ToggleModReq>(body) {
                let mut s = ctx.state.lock().await;
                if let Some(m) = s.mods.iter_mut().find(|m| m.mod_id == req.mod_id) {
                    m.enabled = req.enabled;
                }
                if req.enabled {
                    s.prefs.excluded_mod_ids.remove(&req.mod_id);
                } else {
                    s.prefs.excluded_mod_ids.insert(req.mod_id);
                }
                let _ = s.prefs.save();
                drop(s);
                ctx.recompute_mod_summary().await;
            }
            respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
        }
        ("POST", "/api/disable-risky") => {
            {
                let mut s = ctx.state.lock().await;
                let risky_ids: Vec<String> = s
                    .mods
                    .iter()
                    .filter(|m| m.status_kind == "risk")
                    .map(|m| m.mod_id.clone())
                    .collect();
                for m in &mut s.mods {
                    if risky_ids.contains(&m.mod_id) {
                        m.enabled = false;
                    }
                }
                for id in risky_ids {
                    s.prefs.excluded_mod_ids.insert(id);
                }
                let _ = s.prefs.save();
            }
            ctx.recompute_mod_summary().await;
            ctx.push_log("Disabled all unpatchable desync-risk mods for hosted sessions.").await;
            respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
        }
        ("POST", "/api/enable-all-mods") => {
            {
                let mut s = ctx.state.lock().await;
                for m in &mut s.mods {
                    m.enabled = true;
                }
                s.prefs.excluded_mod_ids.clear();
                let _ = s.prefs.save();
            }
            ctx.recompute_mod_summary().await;
            respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
        }
        ("POST", "/api/save-prefs") => {
            if let Ok(req) = serde_json::from_str::<SavePrefsReq>(body) {
                let mut s = ctx.state.lock().await;
                if let Some(name) = req.display_name {
                    if !name.trim().is_empty() {
                        s.prefs.display_name = name.trim().to_string();
                    }
                }
                if let Some(p) = req.civ6_exe_override {
                    let trimmed = p.trim().to_string();
                    s.prefs.civ6_exe_override = if trimmed.is_empty() { None } else { Some(trimmed) };
                }
                s.civ6_exe_detected =
                    launcher::find_civ6_executable(s.prefs.civ6_exe_override.as_deref())
                        .map(|p| p.to_string_lossy().into_owned());
                let _ = s.prefs.save();
            }
            ctx.push_log("Preferences saved.").await;
            respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
        }
        ("POST", "/api/host") => {
            let req: HostReq = serde_json::from_str(body).unwrap_or(HostReq { name: None });
            let c = ctx.clone();
            tokio::spawn(async move {
                if let Err(e) = start_host_session(c.clone(), req).await {
                    c.push_log(format!("Host error: {}", e)).await;
                    c.state.lock().await.status = format!("Error: {}", e);
                }
            });
            respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
        }
        ("POST", "/api/join") => {
            let req: JoinReq = match serde_json::from_str(body) {
                Ok(r) => r,
                Err(e) => {
                    respond(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        &format!(r#"{{"error":{:?}}}"#, e.to_string()),
                    )
                    .await?;
                    return Ok(());
                }
            };
            let c = ctx.clone();
            tokio::spawn(async move {
                if let Err(e) = start_join_session(c.clone(), req).await {
                    c.push_log(format!("Join error: {}", e)).await;
                    let mut s = c.state.lock().await;
                    s.status = format!("Error: {}", e);
                    s.mode = "idle".to_string();
                    s.sync_progress.active = false;
                }
            });
            respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
        }
        ("POST", "/api/host-open-lobby") => {
            // Stage 1: Enable FireTuner (4318), launch/attach Civ 6, then drive MultiplayerSelect -> LAN Host Game over TCP!
            let nonce = format!(
                "{:x}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
            );
            let short = &nonce[nonce.len().saturating_sub(6)..];
            let game_tag = format!("C6P2P-{}", short);
            let enabled_now = tuner::ensure_tuner_enabled().unwrap_or(false);
            let _ = embedded_mod::ensure_net_logging_enabled();
            let override_path = ctx.state.lock().await.prefs.civ6_exe_override.clone();
            {
                let mut s = ctx.state.lock().await;
                s.session_game_tag = Some(game_tag.clone());
                s.host_lobby_live = false;
                s.status = format!("Opening Civ 6 LAN Host screen ({}) via FireTuner TCP...", game_tag);
            }
            let c2 = ctx.clone();
            tokio::spawn(async move {
                if enabled_now {
                    c2.push_log("Enabled EnableTuner 1 in AppOptions.txt (restart Civ 6 once if already open).").await;
                }
                c2.push_log(format!("Stage 1: Launching/attaching Civ 6 & driving LAN Host screen ({})...", game_tag)).await;
                match launcher::ensure_civ6_attached("host", override_path.as_deref()).await {
                    Ok(msg) => {
                        c2.state.lock().await.attach_status = msg.clone();
                        c2.push_log(msg).await;
                    }
                    Err(e) => c2.push_log(format!("Host attach error: {}", e)).await,
                }
                match tuner::open_lan_host_screen(&game_tag).await {
                    Ok(msg) => {
                        let mut s = c2.state.lock().await;
                        s.host_lobby_live = true;
                        s.status = format!("LAN Host screen open ({})! Configure game -> click 'Bring Friends In'.", game_tag);
                        drop(s);
                        c2.push_log(msg).await;
                    }
                    Err(e) => {
                        c2.push_log(format!("FireTuner TCP bridge: {}", e)).await;
                    }
                }
            });
            respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
        }
        ("POST", "/api/launch-all") => {
            // Stage 2: Bring Friends In — broadcast LobbyReady with exact game_tag so friends auto-launch & auto-join
            let (nonce, game_tag, override_path) = {
                let s = ctx.state.lock().await;
                let tag = s
                    .session_game_tag
                    .clone()
                    .unwrap_or_else(|| "C6P2P-LIVE".to_string());
                let n = format!(
                    "{:x}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis()
                );
                (n, tag, s.prefs.civ6_exe_override.clone())
            };
            let _ = ctx.launch_tx.send(LobbySignal {
                nonce: nonce.clone(),
                game_tag: game_tag.clone(),
            });
            let _ = embedded_mod::ensure_autolobby_mod_staged();
            let _ = embedded_mod::ensure_net_logging_enabled();
            let c = ctx.clone();
            tokio::spawn(async move {
                c.push_log(format!(
                    "Stage 2: Signaled all friends to auto-launch & join lobby '{}'!",
                    game_tag
                ))
                .await;
                if launcher::find_running_civ6_pid().ok().flatten().is_none() {
                    let _ = embedded_mod::write_autolobby_config("HOST", &nonce, &game_tag);
                    if let Ok(msg) = launcher::ensure_civ6_attached("host", override_path.as_deref()).await {
                        c.state.lock().await.attach_status = msg.clone();
                        c.push_log(msg).await;
                    }
                }
                c.state.lock().await.status =
                    format!("Friends joining '{}' automatically via P2P LAN!", game_tag);
            });
            respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
        }
        ("POST", "/api/build-report") => {
            let req: ReportReq = serde_json::from_str(body).unwrap_or(ReportReq {
                kind: Some("oos".into()),
                summary: None,
            });
            let mod_lines: Vec<String> = ctx
                .state
                .lock()
                .await
                .mods
                .iter()
                .filter(|m| m.enabled)
                .map(|m| format!("- {} (v{}, {})", m.name, m.version, m.status_kind))
                .collect();
            let rep = reporter::build_github_report(
                req.kind.as_deref().unwrap_or("oos"),
                req.summary.as_deref().unwrap_or(""),
                &mod_lines,
            );
            let json = serde_json::to_string(&rep)?;
            respond(&mut stream, "200 OK", "application/json", &json).await?;
        }
        ("POST", "/api/open-url") => {
            if let Ok(req) = serde_json::from_str::<OpenUrlReq>(body) {
                if req.url.starts_with("https://github.com/Incogneat01234/") {
                    let _ = std::process::Command::new("cmd")
                        .args(["/C", "start", "", &req.url])
                        .spawn();
                }
            }
            respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
        }
        ("POST", "/api/attach") => {
            let (role, override_path) = {
                let s = ctx.state.lock().await;
                let r = if s.mode == "hosting" { "host" } else { "client" }.to_string();
                (r, s.prefs.civ6_exe_override.clone())
            };
            match launcher::ensure_civ6_attached(&role, override_path.as_deref()).await {
                Ok(msg) => {
                    ctx.state.lock().await.attach_status = msg.clone();
                    ctx.push_log(msg).await;
                    respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
                }
                Err(e) => {
                    ctx.push_log(format!("Attach failed: {}", e)).await;
                    respond(
                        &mut stream,
                        "500 Internal Server Error",
                        "application/json",
                        &format!(r#"{{"error":{:?}}}"#, e.to_string()),
                    )
                    .await?;
                }
            }
        }
        ("POST", "/api/check-update") => {
            match updater::check_for_update().await {
                Ok(info) => {
                    ctx.push_log(format!(
                        "Update check ({}): current v{}, latest v{}",
                        info.repo, info.current_version, info.latest_version
                    ))
                    .await;
                    ctx.state.lock().await.update = Some(info);
                }
                Err(e) => {
                    ctx.push_log(format!("Update check: {}", e)).await;
                }
            }
            respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
        }
        ("POST", "/api/apply-update") => {
            let url = ctx
                .state
                .lock()
                .await
                .update
                .as_ref()
                .and_then(|u| u.download_url.clone());
            if let Some(dl) = url {
                ctx.push_log("Downloading update from GitHub Releases...").await;
                match updater::download_and_apply_update(&dl).await {
                    Ok(_) => {
                        respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
                        std::process::exit(0);
                    }
                    Err(e) => {
                        ctx.push_log(format!("Update failed: {}", e)).await;
                        respond(
                            &mut stream,
                            "500 Internal Server Error",
                            "application/json",
                            &format!(r#"{{"error":{:?}}}"#, e.to_string()),
                        )
                        .await?;
                    }
                }
            } else {
                respond(&mut stream, "404 Not Found", "application/json", r#"{"error":"No update"}"#).await?;
            }
        }
        ("POST", "/api/clean-staged") => {
            if launcher::find_running_civ6_pid().ok().flatten().is_some() {
                ctx.push_log("Close Civ 6 first before restoring original mods.").await;
                respond(
                    &mut stream,
                    "409 Conflict",
                    "application/json",
                    r#"{"error":"Close Civ 6 first before restoring original mods."}"#,
                )
                .await?;
            } else {
                let removed = mods::clean_staged_mods().unwrap_or(false);
                ctx.state.lock().await.temp_mods_active = false;
                ctx.push_log(if removed {
                    "Unloaded temporary P2P mods. Your original mod setup is restored!".to_string()
                } else {
                    "Original mod setup is already active (no temporary mods staged).".to_string()
                })
                .await;
                respond(&mut stream, "200 OK", "application/json", r#"{"ok":true}"#).await?;
            }
        }
        _ => {
            respond(&mut stream, "404 Not Found", "text/plain", "Not Found").await?;
        }
    }
    Ok(())
}

async fn respond(stream: &mut TcpStream, status: &str, ctype: &str, body: &str) -> Result<()> {
    let header = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status,
        ctype,
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

async fn start_host_session(ctx: Arc<AppCtx>, req: HostReq) -> Result<()> {
    let (host_name, excluded) = {
        let mut s = ctx.state.lock().await;
        let name = req
            .name
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| s.prefs.display_name.clone());
        s.prefs.display_name = name.clone();
        let _ = s.prefs.save();
        s.mode = "hosting".to_string();
        s.status = "Applying MP-safety patches & building BLAKE3 manifest...".to_string();
        s.roster = vec![PeerRosterEntry {
            name: name.clone(),
            virtual_ip: "127.0.0.1".to_string(),
            synced: true,
            is_host: true,
        }];
        (name, s.prefs.excluded_mod_ids.clone())
    };

    let full_catalog = mods::build_host_mod_catalog(true)?;
    let mut patched_file_count = 0usize;
    let mut filtered_entries = Vec::new();
    for m in full_catalog.manifest.mods {
        if excluded.contains(&m.mod_id) {
            continue;
        }
        let Some(root) = full_catalog.mod_roots.get(&m.mod_id) else {
            continue;
        };
        let gameplay_scripts = patcher::find_gameplay_lua_scripts(root);
        let mut new_files = Vec::with_capacity(m.files.len());
        for f in m.files {
            let full = root.join(&f.rel_path);
            let (bytes, hash, patched) =
                patcher::read_file_with_mp_patch(&full, &f.rel_path, &gameplay_scripts)?;
            if patched {
                patched_file_count += 1;
            }
            new_files.push(ModFileEntry {
                rel_path: f.rel_path,
                size: bytes.len() as u64,
                blake3_hash: hash,
            });
        }
        filtered_entries.push(ModEntry {
            mod_id: m.mod_id,
            name: m.name,
            version: m.version,
            folder_name: m.folder_name,
            files: new_files,
        });
    }

    let filtered_manifest = ModManifest::from_entries(filtered_entries);
    let catalog = Arc::new(mods::HostModCatalog {
        manifest: filtered_manifest,
        mod_roots: full_catalog.mod_roots,
    });

    tokio::spawn(oos_watch::watch_oos_logs());
    let endpoint = p2p::create_p2p_endpoint().await?;
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let node_addr = endpoint.node_addr().await?;
    let join_code = p2p::encode_join_code(&node_addr)?;
    {
        let mut s = ctx.state.lock().await;
        s.join_code = Some(join_code);
        s.status = format!(
            "Room open ({} mods, {} Lua auto-patched). Share Join Code, then click Launch Match.",
            catalog.manifest.mods.len(),
            patched_file_count
        );
    }
    ctx.push_log(format!(
        "Group room open: {} mods ({:.2} MB, {} Lua files MP auto-patched).",
        catalog.manifest.mods.len(),
        catalog.manifest.total_bytes as f64 / (1024.0 * 1024.0),
        patched_file_count
    ))
    .await;

    while let Some(incoming) = endpoint.accept().await {
        let cat = catalog.clone();
        let hname = host_name.clone();
        let c = ctx.clone();
        let slot = ctx.next_slot.fetch_add(1, Ordering::Relaxed);
        let launch_rx = ctx.launch_tx.subscribe();
        tokio::spawn(async move {
            if let Ok(conn) = incoming.await {
                if let Err(e) = serve_peer(conn, cat, hname, c.clone(), slot, launch_rx).await {
                    c.push_log(format!("Peer 127.0.0.{} disconnected: {}", slot, e)).await;
                }
                let vip = format!("127.0.0.{}", slot);
                c.state.lock().await.roster.retain(|p| p.virtual_ip != vip);
            }
        });
    }
    Ok(())
}

async fn serve_peer(
    conn: iroh::endpoint::Connection,
    catalog: Arc<mods::HostModCatalog>,
    host_name: String,
    ctx: Arc<AppCtx>,
    slot: u8,
    mut launch_rx: broadcast::Receiver<LobbySignal>,
) -> Result<()> {
    let vip = format!("127.0.0.{}", slot);
    let (mut send, mut recv) = conn.accept_bi().await?;
    let peer_name = match p2p::recv_control(&mut recv).await? {
        Some(ControlMessage::Hello { client_name, .. }) => {
            ctx.push_log(format!("'{}' joined room (LAN slot {})", client_name, vip)).await;
            ctx.state.lock().await.roster.push(PeerRosterEntry {
                name: client_name.clone(),
                virtual_ip: vip.clone(),
                synced: false,
                is_host: false,
            });
            p2p::send_control(
                &mut send,
                &ControlMessage::Welcome {
                    host_name,
                    protocol_version: PROTOCOL_VERSION,
                    game_build_hash: None,
                    manifest: catalog.manifest.clone(),
                },
            )
            .await?;
            client_name
        }
        _ => bail!("Expected Hello"),
    };

    if let Some(ControlMessage::RequestFiles { files }) = p2p::recv_control(&mut recv).await? {
        if !files.is_empty() {
            ctx.push_log(format!("Sending {} mod files to '{}'...", files.len(), peer_name)).await;
        }
        for req in files {
            let Some(root) = catalog.mod_roots.get(&req.mod_id) else { continue; };
            let gameplay_scripts = patcher::find_gameplay_lua_scripts(root);
            let safe_rel = civ6_protocol::manifest::validate_safe_rel_path(&req.rel_path)?;
            let full_path = root.join(safe_rel);
            let (bytes, hash, _) =
                patcher::read_file_with_mp_patch(&full_path, &req.rel_path, &gameplay_scripts)?;
            let total_size = bytes.len() as u64;
            let mut offset = 0usize;
            loop {
                let end = (offset + CHUNK_SIZE).min(bytes.len());
                p2p::send_control(
                    &mut send,
                    &ControlMessage::FileChunk {
                        mod_id: req.mod_id.clone(),
                        rel_path: req.rel_path.clone(),
                        offset: offset as u64,
                        total_size,
                        blake3_hash: hash.clone(),
                        data: bytes[offset..end].to_vec(),
                    },
                )
                .await?;
                offset = end;
                if offset >= bytes.len() {
                    break;
                }
            }
        }
        p2p::send_control(&mut send, &ControlMessage::SyncComplete).await?;
        let roster_snap = {
            let mut s = ctx.state.lock().await;
            if let Some(p) = s.roster.iter_mut().find(|p| p.virtual_ip == vip) {
                p.synced = true;
            }
            s.roster.clone()
        };
        let _ = p2p::send_control(&mut send, &ControlMessage::RosterUpdate { peers: roster_snap }).await;
        ctx.push_log(format!("'{}' is 100% mod-synced and ready!", peer_name)).await;
    }

    tokio::spawn(async move {
        if let Ok(sig) = launch_rx.recv().await {
            let _ = p2p::send_control(
                &mut send,
                &ControlMessage::LobbyReady {
                    nonce: sig.nonce,
                    game_tag: sig.game_tag,
                },
            )
            .await;
        }
    });

    lan_bridge::run_host_lan_bridge(conn, slot).await
}

async fn start_join_session(ctx: Arc<AppCtx>, req: JoinReq) -> Result<()> {
    let client_name = {
        let mut s = ctx.state.lock().await;
        let name = req
            .name
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| s.prefs.display_name.clone());
        s.prefs.display_name = name.clone();
        let _ = s.prefs.save();
        s.mode = "joining".to_string();
        s.status = "Connecting P2P to Host...".to_string();
        name
    };

    let host_addr = p2p::decode_join_code(&req.code)?;
    let endpoint = p2p::create_p2p_endpoint().await?;
    let conn = endpoint
        .connect(host_addr, civ6_protocol::CIV6_P2P_ALPN)
        .await
        .context("Failed to connect P2P to host")?;

    let (mut send, mut recv) = conn.open_bi().await?;
    p2p::send_control(
        &mut send,
        &ControlMessage::Hello {
            client_name,
            protocol_version: PROTOCOL_VERSION,
            game_build_hash: None,
        },
    )
    .await?;

    let manifest = match p2p::recv_control(&mut recv).await? {
        Some(ControlMessage::Welcome { host_name, manifest, .. }) => {
            ctx.push_log(format!(
                "Connected to '{}' ({} mods, {:.2} MB)",
                host_name,
                manifest.mods.len(),
                manifest.total_bytes as f64 / (1024.0 * 1024.0)
            ))
            .await;
            manifest
        }
        other => bail!("Unexpected welcome: {:?}", other),
    };

    let sync_dir = mods::client_sync_mods_dir();
    std::fs::create_dir_all(&sync_dir)?;
    let (missing, missing_bytes) = mods::compute_missing_files(&manifest, &sync_dir)?;
    let total_files = missing.len();
    {
        let mut s = ctx.state.lock().await;
        s.sync_progress = SyncProgress {
            active: total_files > 0,
            files_done: 0,
            files_total: total_files,
            bytes_done: 0,
            bytes_total: missing_bytes,
        };
        s.status = if total_files > 0 {
            format!(
                "Syncing {} files ({:.2} MB) from Host...",
                total_files,
                missing_bytes as f64 / (1024.0 * 1024.0)
            )
        } else {
            "All host mods already hash-verified!".to_string()
        };
    }

    p2p::send_control(&mut send, &ControlMessage::RequestFiles { files: missing }).await?;

    while let Some(msg) = p2p::recv_control(&mut recv).await? {
        match msg {
            ControlMessage::FileChunk {
                mod_id,
                rel_path,
                offset,
                total_size,
                data,
                ..
            } => {
                let chunk_len = data.len() as u64;
                mods::write_synced_chunk(&sync_dir, &mod_id, &rel_path, offset, &data)?;
                let mut s = ctx.state.lock().await;
                s.sync_progress.bytes_done = s.sync_progress.bytes_done.saturating_add(chunk_len);
                if offset + chunk_len >= total_size {
                    s.sync_progress.files_done = s.sync_progress.files_done.saturating_add(1);
                }
            }
            ControlMessage::SyncComplete => {
                if !manifest.mods.is_empty() {
                    let staged = mods::stage_synced_mods_for_civ6(&manifest, &sync_dir)?;
                    ctx.state.lock().await.temp_mods_active = true;
                    ctx.push_log(format!(
                        "Temporarily staged {} host mods to {} (auto-restores when Civ 6 closes).",
                        manifest.mods.len(),
                        staged.display()
                    ))
                    .await;
                }
                let _ = embedded_mod::ensure_autolobby_mod_staged();
                let _ = embedded_mod::ensure_net_logging_enabled();
                ctx.state.lock().await.sync_progress.active = false;
                break;
            }
            ControlMessage::Error(e) => bail!(e),
            _ => {}
        }
    }

    {
        let mut s = ctx.state.lock().await;
        s.mode = "connected".to_string();
        s.status = "Mods synced! Waiting for Host to click Launch Match (or click Attach Civ 6).".to_string();
    }

    let c_ctrl = ctx.clone();
    tokio::spawn(async move {
        while let Ok(Some(msg)) = p2p::recv_control(&mut recv).await {
            match msg {
                ControlMessage::RosterUpdate { peers } => {
                    c_ctrl.state.lock().await.roster = peers;
                }
                ControlMessage::LobbyReady { nonce: _, game_tag }
                | ControlMessage::LaunchGame { game_tag, .. } => {
                    let override_path = c_ctrl.state.lock().await.prefs.civ6_exe_override.clone();
                    let _ = tuner::ensure_tuner_enabled();
                    let _ = embedded_mod::ensure_net_logging_enabled();
                    c_ctrl
                        .push_log(format!(
                            "Host lobby '{}' is live! Launching Civ 6 & auto-joining via FireTuner TCP...",
                            game_tag
                        ))
                        .await;
                    match launcher::ensure_civ6_attached("client", override_path.as_deref()).await {
                        Ok(msg) => {
                            c_ctrl.state.lock().await.attach_status = msg.clone();
                            c_ctrl.push_log(msg).await;
                        }
                        Err(e) => c_ctrl.push_log(format!("Auto-launch error: {}", e)).await,
                    }
                    match tuner::auto_join_lan_lobby(&game_tag).await {
                        Ok(msg) => {
                            let mut s = c_ctrl.state.lock().await;
                            s.status = msg.clone();
                            drop(s);
                            c_ctrl.push_log(msg).await;
                        }
                        Err(e) => {
                            c_ctrl.push_log(format!("FireTuner auto-join: {}", e)).await;
                        }
                    }
                }
                _ => {}
            }
        }
    });

    tokio::spawn(oos_watch::watch_oos_logs());
    lan_bridge::run_client_lan_bridge(conn, 62910, 62057).await
}

/// Tails Civ 6's `Lua.log` for `[C6P2P]` FrontEnd markers (`CONSUMED`, `HOST_READY`, `CLIENT_JOINED`).
/// Resets `Civ6P2P_Config.lua` to `NONE` immediately on `CONSUMED` so returning to Main Menu never re-triggers.
async fn watch_lua_markers(ctx: Arc<AppCtx>, expected_nonce: String) {
    let mut offset = embedded_mod::find_lua_log()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);

    for _ in 0..240 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let Some(path) = embedded_mod::find_lua_log() else {
            continue;
        };
        let Ok(content) = std::fs::read(&path) else {
            continue;
        };
        let len = content.len() as u64;
        if len < offset {
            offset = 0;
        }
        if len == offset {
            continue;
        }
        let slice = String::from_utf8_lossy(&content[offset as usize..]);
        offset = len;
        for line in slice.lines() {
            if !line.contains("[C6P2P]") || !line.contains(&expected_nonce) {
                continue;
            }
            if line.contains("CONSUMED") {
                embedded_mod::reset_autolobby_config();
                ctx.push_log("AutoLobby one-shot config consumed and reset cleanly.").await;
            } else if line.contains("HOST_READY") {
                let mut s = ctx.state.lock().await;
                s.host_lobby_live = true;
                s.status = "Host Civ 6 Staging Room is LIVE! Click 'Bring Friends In' when settings are ready.".to_string();
                drop(s);
                ctx.push_log("Detected Host Civ 6 Staging Room LIVE!").await;
            } else if line.contains("CLIENT_JOINED") {
                ctx.push_log("Auto-joined Host Staging Room successfully!").await;
                return;
            } else if line.contains("JOIN_FAILED") || line.contains("JOIN_TIMEOUT") {
                ctx.push_log(format!("AutoLobby notice: {}", line.trim())).await;
            }
        }
    }
}

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>Civ 6 P2P Launcher</title>
<style>
  :root {
    color-scheme: dark;
    --bg: #0b111c;
    --sidebar: #090e18;
    --card: #131c2e;
    --card2: #182338;
    --border: #25344f;
    --gold: #cfa349;
    --gold-hi: #f2d282;
    --gold-dim: rgba(207,163,73,0.16);
    --text: #eef3fb;
    --muted: #93a7c4;
    --ok: #46c959;
    --ok-bg: rgba(70,201,89,0.16);
    --warn: #e9b146;
    --warn-bg: rgba(233,177,70,0.15);
    --blue: #6bb2ff;
    --blue-bg: rgba(107,178,255,0.15);
  }
  * { box-sizing: border-box; font-family: 'Segoe UI', system-ui, -apple-system, sans-serif; }
  ::-webkit-scrollbar { width: 8px; height: 8px; }
  ::-webkit-scrollbar-track { background: #0c1320; border-radius: 8px; }
  ::-webkit-scrollbar-thumb { background: #2a3b58; border-radius: 8px; }
  ::-webkit-scrollbar-thumb:hover { background: #3b5278; }

  body {
    margin: 0;
    background:
      radial-gradient(900px 500px at 80% -10%, rgba(207,163,73,0.11), transparent 60%),
      radial-gradient(700px 500px at 15% 110%, rgba(45,92,168,0.18), transparent 60%),
      var(--bg);
    color: var(--text);
    height: 100vh;
    overflow: hidden;
    display: flex;
  }
  aside {
    width: 224px;
    background: var(--sidebar);
    border-right: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    padding: 20px 14px;
    flex-shrink: 0;
  }
  .brand {
    padding: 4px 8px 16px 8px;
    border-bottom: 1px solid var(--border);
    margin-bottom: 14px;
  }
  .brand-title {
    font-family: Georgia, 'Times New Roman', serif;
    font-size: 19px;
    font-weight: 700;
    letter-spacing: 1.2px;
    color: var(--gold-hi);
  }
  .brand-sub { font-size: 11px; color: var(--muted); margin-top: 3px; }
  .nav-btn {
    display: flex;
    align-items: center;
    justify-content: space-between;
    width: 100%;
    text-align: left;
    background: transparent;
    color: var(--muted);
    border: 1px solid transparent;
    border-radius: 9px;
    padding: 10px 12px;
    margin-bottom: 6px;
    font-size: 13.5px;
    font-weight: 600;
    cursor: pointer;
    transition: all 0.14s ease;
  }
  .nav-btn:hover { background: rgba(255,255,255,0.04); color: var(--text); }
  .nav-btn.active {
    background: var(--gold-dim);
    color: var(--gold-hi);
    border-color: rgba(207,163,73,0.4);
  }
  .badge {
    font-size: 11px;
    padding: 2px 7px;
    border-radius: 999px;
    background: #1d2a42;
    color: var(--gold-hi);
  }
  .badge.warn { background: var(--warn-bg); color: var(--warn); }
  .sidebar-profile {
    margin-top: auto;
    padding-top: 14px;
    border-top: 1px solid var(--border);
  }
  .sidebar-footer {
    margin-top: 10px;
    font-size: 11.5px;
    color: var(--muted);
  }
  .civ-dot {
    display: inline-block;
    width: 8px; height: 8px;
    border-radius: 50%;
    margin-right: 6px;
    background: #64748b;
  }
  .civ-dot.live { background: var(--ok); box-shadow: 0 0 8px var(--ok); }

  main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .topbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 14px 24px;
    border-bottom: 1px solid var(--border);
    background: rgba(11,17,28,0.8);
    backdrop-filter: blur(8px);
  }
  .status-line { font-size: 13.5px; font-weight: 600; color: var(--text); }
  .attach-line { font-size: 11.5px; color: var(--ok); margin-top: 2px; }
  .content {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    padding: 20px 24px;
  }
  .view { display: none; }
  .view.active { display: flex; flex-direction: column; flex: 1; min-height: 0; }

  .banner {
    display: none;
    background: var(--blue-bg);
    border: 1px solid rgba(107,178,255,0.45);
    border-radius: 10px;
    padding: 10px 14px;
    margin-bottom: 14px;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    font-size: 12.5px;
    flex-shrink: 0;
  }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 16px; margin-bottom: 16px; }
  @media (max-width: 820px) {
    .grid2 { grid-template-columns: 1fr; }
    aside { width: 190px; }
  }
  .card {
    background: linear-gradient(180deg, var(--card2), var(--card));
    border: 1px solid var(--border);
    border-radius: 13px;
    padding: 18px;
    display: flex;
    flex-direction: column;
  }
  .card h2 {
    margin: 0 0 6px 0;
    font-family: Georgia, serif;
    font-size: 17px;
    color: var(--gold-hi);
    letter-spacing: 0.3px;
  }
  .card p { margin: 0 0 14px 0; font-size: 12.5px; color: var(--muted); line-height: 1.45; }
  .card-cta { margin-top: auto; }

  label { display: block; font-size: 11.5px; color: var(--muted); margin-bottom: 5px; font-weight: 600; }
  input[type=text], input:not([type]) {
    width: 100%;
    padding: 9px 12px;
    border-radius: 8px;
    border: 1px solid var(--border);
    background: #0a101b;
    color: var(--text);
    font-size: 13px;
    margin-bottom: 10px;
    outline: none;
  }
  input::placeholder { color: #6c82a3; }
  input:focus { border-color: var(--gold); }

  .btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    border: none;
    border-radius: 8px;
    padding: 10px 14px;
    font-size: 13px;
    font-weight: 700;
    cursor: pointer;
    transition: filter 0.12s ease, transform 0.08s ease;
    white-space: nowrap;
  }
  .btn:hover { filter: brightness(1.08); }
  .btn:active { transform: translateY(1px); }
  .btn-gold {
    width: 100%;
    background: linear-gradient(180deg, var(--gold-hi), var(--gold));
    color: #11161f;
  }
  .btn-green {
    width: 100%;
    background: linear-gradient(180deg, #56d364, #2ea043);
    color: #061409;
    margin-top: 10px;
    padding: 11px 14px;
    font-size: 13.5px;
  }
  .btn-sec {
    background: #1a253a;
    color: var(--text);
    border: 1px solid var(--border);
    font-weight: 600;
    padding: 7px 12px;
    font-size: 12px;
  }
  .btn-sec.active-chip {
    background: var(--gold-dim);
    border-color: var(--gold);
    color: var(--gold-hi);
  }
  .btn-warn {
    background: var(--warn-bg);
    color: var(--warn);
    border: 1px solid rgba(233,177,70,0.45);
    font-weight: 600;
    padding: 7px 12px;
    font-size: 12px;
  }

  .codebox {
    display: none;
    margin-top: 12px;
    background: #080d16;
    border: 1px solid rgba(207,163,73,0.65);
    border-radius: 10px;
    padding: 12px;
  }
  .codebox code {
    display: block;
    word-break: break-all;
    font-family: ui-monospace, Consolas, monospace;
    font-size: 11px;
    color: var(--gold-hi);
    margin-bottom: 10px;
    max-height: 62px;
    overflow: auto;
  }

  .progress-wrap {
    display: none;
    margin-top: 12px;
    background: #0a101b;
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 12px;
  }
  .progress-bar {
    height: 8px;
    border-radius: 999px;
    background: #1b273d;
    overflow: hidden;
    margin-top: 8px;
  }
  .progress-fill {
    height: 100%;
    width: 0%;
    background: linear-gradient(90deg, var(--gold), var(--gold-hi));
    transition: width 0.2s ease;
  }

  .roster-row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 9px 10px;
    border-bottom: 1px solid rgba(37,52,79,0.6);
    font-size: 13px;
  }
  .roster-row:last-child { border-bottom: none; }
  .pill-ok { background: var(--ok-bg); color: var(--ok); padding: 3px 9px; border-radius: 999px; font-size: 11.5px; font-weight: 600; flex-shrink: 0; }
  .pill-blue { background: var(--blue-bg); color: var(--blue); padding: 3px 9px; border-radius: 999px; font-size: 11.5px; font-weight: 600; flex-shrink: 0; }
  .pill-warn { background: var(--warn-bg); color: var(--warn); padding: 3px 9px; border-radius: 999px; font-size: 11.5px; font-weight: 600; flex-shrink: 0; }

  .mod-toolbar { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; margin-bottom: 10px; flex-shrink: 0; }
  .mod-toolbar input { margin-bottom: 0; flex: 1; min-width: 180px; }
  .mod-list {
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: 12px;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
  }
  .mod-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 14px;
    border-bottom: 1px solid rgba(37,52,79,0.55);
  }
  .mod-item:last-child { border-bottom: none; }
  .mod-left { display: flex; align-items: flex-start; gap: 10px; min-width: 0; }
  .mod-left input[type=checkbox] { width: 16px; height: 16px; accent-color: var(--gold); margin-top: 2px; cursor: pointer; flex-shrink: 0; }
  .mod-name { font-size: 13px; font-weight: 600; color: var(--text); }
  .mod-meta { font-size: 11.5px; color: var(--muted); margin-top: 2px; }
  .mod-risk { font-size: 11px; color: var(--warn); margin-top: 3px; }
  .mod-patch { font-size: 11px; color: var(--blue); margin-top: 3px; }

  .logbox {
    background: #070b12;
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 12px;
    flex: 1;
    min-height: 180px;
    overflow-y: auto;
    font-family: ui-monospace, Consolas, monospace;
    font-size: 11.5px;
    color: #9cb3cf;
    white-space: pre-wrap;
  }
  .logbox.empty { color: #5f7391; font-style: italic; }
  .toast {
    position: fixed;
    bottom: 20px;
    right: 24px;
    background: #1b2840;
    border: 1px solid var(--gold);
    color: var(--gold-hi);
    padding: 10px 16px;
    border-radius: 9px;
    font-size: 12.5px;
    font-weight: 600;
    opacity: 0;
    pointer-events: none;
    transition: opacity 0.2s ease;
  }
  .toast.show { opacity: 1; }
  .row { display: flex; gap: 8px; align-items: center; }
</style>
</head>
<body>
  <aside>
    <div class="brand">
      <div class="brand-title">CIV 6 P2P</div>
      <div class="brand-sub" id="verLabel">Standalone Launcher v0.3.0</div>
    </div>
    <button class="nav-btn active" id="nav-play" onclick="switchTab('play')">
      <span>Play</span>
      <span class="badge" id="navPeers" style="display:none">0</span>
    </button>
    <button class="nav-btn" id="nav-mods" onclick="switchTab('mods')">
      <span>Mods &amp; Audit</span>
      <span class="badge" id="navMods">...</span>
    </button>
    <button class="nav-btn" id="nav-diag" onclick="switchTab('diag')">
      <span>Settings &amp; Logs</span>
    </button>

    <div class="sidebar-profile">
      <label style="margin-bottom:4px">Player Name</label>
      <input id="globalName" placeholder="Player" style="margin-bottom:4px;padding:7px 10px;font-size:12.5px;" onchange="saveNameQuick()" />
    </div>
    <div class="sidebar-footer">
      <div><span id="civDot" class="civ-dot"></span><span id="civRunLabel">Civ 6 Not Running</span></div>
      <div style="margin-top:6px;font-size:11px;opacity:0.8">QUIC P2P · LAN 127.0.0.x</div>
    </div>
  </aside>

  <main>
    <div class="topbar">
      <div>
        <div class="status-line" id="statusText">Ready.</div>
        <div class="attach-line" id="attachText"></div>
      </div>
      <div class="row">
        <button class="btn btn-sec" onclick="attachNow()">Attach Civ 6</button>
        <button class="btn btn-sec" onclick="openReportModal()">Report Issue / Mod</button>
        <button class="btn btn-sec" onclick="checkUpdate()">Check Updates</button>
      </div>
    </div>

    <div class="content">
      <div id="updateBanner" class="banner">
        <span id="updateText"></span>
        <button class="btn btn-sec" onclick="applyUpdate()">Update &amp; Restart</button>
      </div>

      <!-- PLAY VIEW -->
      <section id="view-play" class="view active">
        <div id="tempModsBanner" class="banner" style="background:var(--blue-bg);border-color:rgba(107,178,255,0.45);color:var(--text);">
          <span>Temporary session mods are active (auto-restores when Civ 6 closes).</span>
          <button class="btn btn-sec" onclick="cleanStaged()">Restore My Original Mods</button>
        </div>

        <div id="coachCard" class="card" style="display:none;margin-bottom:14px;border-color:rgba(207,163,73,0.5);">
          <h2 style="margin-bottom:8px;">Guided Launch Checklist</h2>
          <div id="coachStep1" style="font-size:12.5px;margin-bottom:4px;"></div>
          <div id="coachStep2" style="font-size:12.5px;margin-bottom:4px;"></div>
          <div id="coachStep3" style="font-size:12.5px;"></div>
        </div>

        <div id="riskNotice" class="banner" style="background:var(--warn-bg);border-color:rgba(233,177,70,0.5);color:#f7d58b;">
          <span id="riskNoticeText"></span>
          <button class="btn btn-warn" onclick="disableRisky()">Disable Flagged</button>
        </div>

        <div class="grid2">
          <div class="card">
            <h2>Host Group Match</h2>
            <p>Creates a 2-8+ player P2P room with unique virtual LAN IPs, auto-patches deterministic Lua bugs, syncs your checked mods to friends, and launches everyone together.</p>
            <div id="hostModPill" style="font-size:12px;color:var(--blue);margin-bottom:14px;"></div>
            <div class="card-cta">
              <button class="btn btn-gold" onclick="startHost()">Create Room &amp; Generate Join Code</button>
              <div id="codeBox" class="codebox">
                <label style="color:var(--gold-hi)">SHARE THIS JOIN CODE WITH FRIENDS</label>
                <code id="joinCodeText"></code>
                <div class="row">
                  <button class="btn btn-sec" onclick="copyCode()">Copy Join Code</button>
                </div>
                <button class="btn btn-sec" style="width:100%;margin-top:8px;" onclick="hostOpenLobby()">1. Launch Civ 6 &amp; Open LAN Lobby</button>
                <button class="btn btn-green" id="bringFriendsBtn" onclick="launchAll()">2. Bring Friends In (Auto-Join Lobby)</button>
              </div>
            </div>
          </div>

          <div class="card">
            <h2>Join a Friend</h2>
            <p>Paste the Host's Join Code. Auto-syncs missing host mods byte-for-byte into an isolated folder and launches Civ 6 when Host starts.</p>
            <label>Host Join Code</label>
            <input id="codeInput" placeholder="Paste CIV6-... code here" />
            <div class="card-cta">
              <button class="btn btn-gold" onclick="startJoin()">Connect &amp; Sync Mods</button>
              <div id="progressWrap" class="progress-wrap">
                <div style="display:flex;justify-content:space-between;font-size:12px;">
                  <span id="progressLabel">Syncing mods...</span>
                  <span id="progressPct" style="color:var(--gold-hi);font-weight:700">0%</span>
                </div>
                <div class="progress-bar"><div id="progressFill" class="progress-fill"></div></div>
              </div>
            </div>
          </div>
        </div>

        <div class="card" id="rosterCard" style="display:none;margin-bottom:16px;">
          <h2>Group Lobby Roster</h2>
          <div id="rosterList"></div>
        </div>
      </section>

      <!-- MODS & AUDIT VIEW -->
      <section id="view-mods" class="view">
        <div class="mod-toolbar">
          <input id="modSearch" placeholder="Filter mods by name..." oninput="renderMods()" />
          <button class="btn btn-sec" id="chipFlagged" onclick="toggleFlaggedFilter()">Flagged / Patched Only</button>
          <button class="btn btn-warn" onclick="disableRisky()">Disable Unpatchable</button>
          <button class="btn btn-sec" onclick="enableAllMods()">Enable All</button>
        </div>
        <div id="modSummary" style="font-size:12px;color:var(--muted);margin-bottom:10px;flex-shrink:0;"></div>
        <div id="modList" class="mod-list"></div>
      </section>

      <!-- DIAGNOSTICS & SETTINGS VIEW -->
      <section id="view-diag" class="view">
        <div class="card" style="margin-bottom:14px;flex-shrink:0;">
          <h2>Launcher Settings</h2>
          <p>Stored in <code>%LOCALAPPDATA%\Civ6P2P\prefs.json</code> when you click Save Settings.</p>
          <label>Civilization VI DX11 Executable (leave blank to auto-detect Steam install)</label>
          <input id="prefExe" placeholder="Auto-detect Steam install..." />
          <div id="detectedPath" style="font-size:11.5px;color:var(--ok);margin-bottom:12px;overflow-wrap:anywhere;"></div>
          <div class="row">
            <button class="btn btn-gold" style="width:auto" onclick="savePrefs()">Save Settings</button>
            <button class="btn btn-sec" onclick="cleanStaged()">Clean Staged Client Mods</button>
          </div>
        </div>

        <div class="card" style="flex:1;min-height:0;">
          <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:10px;">
            <h2 style="margin:0">Live Activity &amp; OOS Log</h2>
            <button class="btn btn-sec" onclick="copyLogs()">Copy Log</button>
          </div>
          <div id="logBox" class="logbox empty">No activity or OOS events recorded yet. Host or join a room to begin.</div>
        </div>
      </section>
    </div>
  </main>

  <div id="reportModal" style="display:none;position:fixed;inset:0;background:rgba(5,8,15,0.82);align-items:center;justify-content:center;z-index:50;padding:24px;">
    <div class="card" style="width:100%;max-width:680px;max-height:85vh;">
      <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:8px;">
        <h2 style="margin:0">Report Issue or Mod to GitHub</h2>
        <button class="btn btn-sec" onclick="closeReportModal()">Close</button>
      </div>
      <p style="margin-bottom:10px;">PII (username, SteamID, non-loopback IPs, emails) is scrubbed automatically before opening GitHub.</p>
      <label>Short Summary (optional)</label>
      <input id="repSummary" placeholder="e.g., Turn 42 desync or mod needing patch..." onchange="refreshReport()" />
      <label>Sanitized Report Preview</label>
      <textarea id="repPreview" readonly style="width:100%;height:240px;background:#070b12;color:#9cb3cf;border:1px solid var(--border);border-radius:8px;padding:10px;font-family:ui-monospace,Consolas,monospace;font-size:11px;margin-bottom:12px;resize:none;"></textarea>
      <div class="row" style="justify-content:flex-end;">
        <button class="btn btn-sec" onclick="copyReport()">Copy Full Report</button>
        <button class="btn btn-gold" style="width:auto;" onclick="submitReportGitHub()">Open Pre-Filled GitHub Issue</button>
      </div>
    </div>
  </div>

  <div id="toast" class="toast"></div>

<script>
let lastState = null;
let prefsHydrated = false;
let flaggedOnly = false;

function toast(msg) {
  const t = document.getElementById('toast');
  t.innerText = msg;
  t.classList.add('show');
  setTimeout(() => t.classList.remove('show'), 2200);
}

function switchTab(id) {
  ['play','mods','diag'].forEach(k => {
    document.getElementById('view-' + k).classList.toggle('active', k === id);
    document.getElementById('nav-' + k).classList.toggle('active', k === id);
  });
}

function toggleFlaggedFilter() {
  flaggedOnly = !flaggedOnly;
  document.getElementById('chipFlagged').classList.toggle('active-chip', flaggedOnly);
  renderMods();
}

async function post(url, body) {
  const r = await fetch(url, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body || {})
  });
  return r.json();
}

async function saveNameQuick() {
  const name = document.getElementById('globalName').value.trim();
  if (name) {
    await post('/api/save-prefs', { display_name: name });
    toast('Display name saved.');
  }
}

async function startHost() {
  const name = document.getElementById('globalName').value.trim();
  await post('/api/host', { name });
  toast('Opening P2P group room...');
}

async function startJoin() {
  const code = document.getElementById('codeInput').value.trim();
  const name = document.getElementById('globalName').value.trim();
  if (!code) return toast('Paste a CIV6-... Join Code first.');
  await post('/api/join', { code, name });
  toast('Connecting P2P to host...');
}

async function hostOpenLobby() {
  await post('/api/host-open-lobby');
  toast('Launching Host Civ 6 into LAN Staging Room...');
}

async function launchAll() {
  await post('/api/launch-all');
  toast('Signaling all friends to auto-launch & join your lobby!');
}

let lastReport = null;
async function openReportModal() {
  document.getElementById('reportModal').style.display = 'flex';
  await refreshReport();
}
function closeReportModal() {
  document.getElementById('reportModal').style.display = 'none';
}
async function refreshReport() {
  const summary = document.getElementById('repSummary').value.trim();
  lastReport = await post('/api/build-report', { kind: 'oos', summary });
  document.getElementById('repPreview').value = lastReport.scrubbed_markdown || '';
}
function copyReport() {
  if (!lastReport) return;
  navigator.clipboard.writeText(lastReport.scrubbed_markdown);
  toast('Full sanitized report copied to clipboard!');
}
async function submitReportGitHub() {
  if (!lastReport) await refreshReport();
  if (lastReport && lastReport.was_truncated_for_url) {
    navigator.clipboard.writeText(lastReport.scrubbed_markdown);
    toast('Full report copied to clipboard; opening GitHub...');
  }
  await post('/api/open-url', { url: lastReport.github_issue_url });
}

async function attachNow() {
  const r = await post('/api/attach');
  toast(r.error ? ('Attach failed: ' + r.error) : 'Attached civ6_hook.dll to Civ 6!');
}

async function cleanStaged() {
  const r = await post('/api/clean-staged');
  toast(r.error ? r.error : 'Restored your original mod setup!');
  poll();
}

async function checkUpdate() {
  await post('/api/check-update');
  toast('Checked GitHub Releases.');
}

async function applyUpdate() {
  toast('Downloading update...');
  await post('/api/apply-update');
}

async function toggleMod(mod_id, enabled) {
  await post('/api/toggle-mod', { mod_id, enabled });
  poll();
}

async function disableRisky() {
  await post('/api/disable-risky');
  toast('Unpatchable desync-risk mods disabled.');
  poll();
}

async function enableAllMods() {
  await post('/api/enable-all-mods');
  toast('All active mods enabled.');
  poll();
}

async function savePrefs() {
  await post('/api/save-prefs', {
    display_name: document.getElementById('globalName').value.trim(),
    civ6_exe_override: document.getElementById('prefExe').value.trim()
  });
  toast('Settings saved.');
  poll();
}

function copyCode() {
  navigator.clipboard.writeText(document.getElementById('joinCodeText').innerText);
  toast('Join Code copied to clipboard!');
}

function copyLogs() {
  navigator.clipboard.writeText(document.getElementById('logBox').innerText);
  toast('Logs copied to clipboard.');
}

function renderMods() {
  if (!lastState) return;
  const q = (document.getElementById('modSearch').value || '').toLowerCase();
  const list = lastState.mods || [];
  const filtered = list.filter(m => {
    if (flaggedOnly && m.status_kind === 'clean') return false;
    return m.name.toLowerCase().includes(q);
  });
  document.getElementById('modSummary').innerText =
    lastState.enabled_mod_count + ' of ' + list.length + ' mods selected (' +
    lastState.enabled_mod_mb.toFixed(2) + ' MB) · ' +
    lastState.auto_patched_count + ' auto-patched MP-safe · ' +
    (lastState.risky_enabled_names || []).length + ' unpatchable warning(s)';

  if (filtered.length === 0) {
    document.getElementById('modList').innerHTML =
      '<div style="padding:36px 20px;text-align:center;color:var(--muted);font-size:13px;font-style:italic;">' +
      (list.length === 0 ? 'No active non-DLC mods found in Mods.sqlite.' : 'No mods match the current filter.') +
      '</div>';
    return;
  }

  document.getElementById('modList').innerHTML = filtered.map(m => {
    const kb = (m.size_bytes / 1024).toFixed(1);
    const sizeStr = m.size_bytes > 1048576 ? (m.size_bytes / 1048576).toFixed(2) + ' MB' : kb + ' KB';
    let pill = '<span class="pill-ok">Clean</span>';
    if (m.status_kind === 'auto_patched') pill = '<span class="pill-blue">Auto-Patched</span>';
    if (m.status_kind === 'risk') pill = '<span class="pill-warn">Desync Risk</span>';
    return '<div class="mod-item">' +
      '<div class="mod-left">' +
        '<input type="checkbox" ' + (m.enabled ? 'checked' : '') +
        ' onchange="toggleMod(\'' + m.mod_id + '\', this.checked)" />' +
        '<div>' +
          '<div class="mod-name">' + m.name + '</div>' +
          '<div class="mod-meta">v' + m.version + ' · ' + m.file_count + ' files · ' + sizeStr + '</div>' +
          (m.patch_summary ? '<div class="mod-patch">✓ ' + m.patch_summary + '</div>' : '') +
          (m.risk_warning ? '<div class="mod-risk">⚠ ' + m.risk_warning + '</div>' : '') +
        '</div>' +
      '</div>' +
      pill +
    '</div>';
  }).join('');
}

async function poll() {
  try {
    const s = await (await fetch('/api/state')).json();
    const modsChanged = !lastState || JSON.stringify(lastState.mods) !== JSON.stringify(s.mods);
    lastState = s;

    if (!prefsHydrated && s.prefs) {
      document.getElementById('globalName').value = s.prefs.display_name || '';
      document.getElementById('prefExe').value = s.prefs.civ6_exe_override || '';
      prefsHydrated = true;
    }

    document.getElementById('verLabel').innerText = 'Standalone Launcher v' + (s.version || '0.3.0');
    document.getElementById('statusText').innerText = s.status || 'Ready.';
    document.getElementById('attachText').innerText = s.attach_status || '';

    const np = document.getElementById('navPeers');
    const peerCount = (s.roster || []).length;
    if (peerCount > 0) {
      np.style.display = 'inline-block';
      np.innerText = peerCount;
    } else {
      np.style.display = 'none';
    }

    const riskyList = s.risky_enabled_names || [];
    const nm = document.getElementById('navMods');
    nm.innerText = s.enabled_mod_count;
    nm.className = riskyList.length > 0 ? 'badge warn' : 'badge';

    document.getElementById('hostModPill').innerText =
      s.enabled_mod_count + ' mods ready (' + s.enabled_mod_mb.toFixed(1) + ' MB)' +
      (s.auto_patched_count > 0 ? ' · ' + s.auto_patched_count + ' auto-patched MP-safe' : '');

    const dot = document.getElementById('civDot');
    dot.className = s.civ6_running ? 'civ-dot live' : 'civ-dot';
    document.getElementById('civRunLabel').innerText = s.civ6_running ? 'Civ 6 Running' : 'Civ 6 Not Running';
    document.getElementById('detectedPath').innerText = s.civ6_exe_detected
      ? 'Detected: ' + s.civ6_exe_detected
      : 'Not auto-detected yet — paste path to CivilizationVI.exe above.';

    if (s.join_code) {
      document.getElementById('codeBox').style.display = 'block';
      document.getElementById('joinCodeText').innerText = s.join_code;
    }

    document.getElementById('tempModsBanner').style.display = s.temp_mods_active ? 'flex' : 'none';

    const cc = document.getElementById('coachCard');
    if (s.mode === 'hosting' || s.mode === 'connected') {
      cc.style.display = 'flex';
      const hooked = !!(s.civ6_running && s.attach_status);
      document.getElementById('coachStep1').innerHTML = '<span style="color:var(--ok)">✓</span> 1. P2P Tunnel &amp; Mods Synced';
      document.getElementById('coachStep2').innerHTML = hooked
        ? '<span style="color:var(--ok)">✓</span> 2. Civ 6 Running &amp; Hooked (' + s.attach_status + ')'
        : '<span style="color:var(--warn)">○</span> 2. Launch Match (or click Attach Civ 6 once game opens)';
      document.getElementById('coachStep3').innerHTML = s.mode === 'hosting'
        ? '<span style="color:var(--gold-hi)">→</span> 3. In Civ 6: <b>Multiplayer → Local Network → Create Game</b>'
        : '<span style="color:var(--gold-hi)">→</span> 3. In Civ 6: <b>Multiplayer → Local Network → Join Host</b>';
    } else {
      cc.style.display = 'none';
    }

    const rn = document.getElementById('riskNotice');
    if (riskyList.length > 0) {
      rn.style.display = 'flex';
      document.getElementById('riskNoticeText').innerText =
        'Unpatchable desync risk enabled: ' + riskyList.join(', ');
    } else {
      rn.style.display = 'none';
    }

    if (s.update && s.update.update_available) {
      const ub = document.getElementById('updateBanner');
      ub.style.display = 'flex';
      document.getElementById('updateText').innerText =
        'Update available: v' + s.update.latest_version + ' from ' + s.update.repo;
    }

    const pw = document.getElementById('progressWrap');
    if (s.sync_progress && s.sync_progress.active && s.sync_progress.bytes_total > 0) {
      pw.style.display = 'block';
      const pct = Math.min(100, Math.round((s.sync_progress.bytes_done / s.sync_progress.bytes_total) * 100));
      document.getElementById('progressLabel').innerText =
        'Syncing ' + s.sync_progress.files_done + ' / ' + s.sync_progress.files_total + ' files';
      document.getElementById('progressPct').innerText = pct + '%';
      document.getElementById('progressFill').style.width = pct + '%';
    } else {
      pw.style.display = 'none';
    }

    const rc = document.getElementById('rosterCard');
    if (s.roster && s.roster.length) {
      rc.style.display = 'block';
      document.getElementById('rosterList').innerHTML = s.roster.map(p =>
        '<div class="roster-row"><span><b>' + p.name + '</b>' +
        (p.is_host ? ' <span style="color:var(--gold-hi)">(Host)</span>' : '') +
        ' <span style="color:var(--muted);font-size:12px">[' + p.virtual_ip + ']</span></span>' +
        '<span class="' + (p.synced ? 'pill-ok' : 'pill-warn') + '">' +
        (p.synced ? '100% Synced' : 'Syncing Mods...') + '</span></div>'
      ).join('');
    } else {
      rc.style.display = 'none';
    }

    if (modsChanged) renderMods();

    const lb = document.getElementById('logBox');
    if (s.logs && s.logs.length) {
      lb.classList.remove('empty');
      lb.innerText = s.logs.join('\n');
      lb.scrollTop = lb.scrollHeight;
    } else {
      lb.classList.add('empty');
      lb.innerText = 'No activity or OOS events recorded yet. Host or join a room to begin.';
    }
  } catch (e) {}
}

setInterval(poll, 1000);
poll();
</script>
</body>
</html>
"#;
