use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rustplay_core::Error;
use rustplay_core::identity::PairingStore;
use rustplay_core::mdns::DiscoveredDevice;
use rustplay_tx::{MirrorOptions, Session, StreamHandle};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify, oneshot};

use crate::config::{AppConfig, ModulesConfig};
use crate::fullscreen::{self, FullscreenOutcome};
use crate::office::{self, OfficeStatus};
use crate::regie::{self, RegieSnapshot};
use crate::updater;
use crate::vdd::{self, DisplayRect, VddDriverStatus, VddSession};

pub const DEFAULT_PORT: u16 = 47823;
pub const APP_NAME: &str = "edutools-assistant";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_UPLOAD_BYTES: usize = 256 * 1024 * 1024;
const UI_HTML: &str = include_str!("ui/index.html");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveDeviceDto {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceDto {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub port: u16,
    pub model: String,
    pub requires_pin: bool,
    pub airplay2: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitiesDto {
    pub airplay: bool,
    pub virtual_display: bool,
    pub beamer_regie: bool,
    pub system_audio: bool,
    pub office_helper: bool,
    pub self_update: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusResponse {
    pub ok: bool,
    pub app: &'static str,
    pub version: &'static str,
    pub state: String,
    pub mode: String,
    pub virtual_display_supported: bool,
    pub virtual_display_active: bool,
    pub virtual_display_rect: Option<DisplayRect>,
    pub active_device: Option<ActiveDeviceDto>,
    pub error: Option<String>,
    pub capabilities: CapabilitiesDto,
    pub modules: ModulesConfig,
    pub regie: RegieSnapshot,
    pub office: OfficeStatus,
}

#[derive(Debug, Serialize)]
pub struct DevicesResponse {
    pub ok: bool,
    pub devices: Vec<DeviceDto>,
}

#[derive(Debug, Deserialize)]
pub struct DevicesQuery {
    pub refresh: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectRequest {
    pub device_id: Option<String>,
    pub ip: Option<String>,
    pub port: Option<u16>,
    pub name: Option<String>,
    pub mode: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    pub monitor: Option<u32>,
    pub no_audio: Option<bool>,
    pub pin: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_display_active: Option<bool>,
    pub virtual_display_rect: Option<DisplayRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_device: Option<ActiveDeviceDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairPinRequest {
    pub device_id: Option<String>,
    pub ip: Option<String>,
    pub pin: String,
}

#[derive(Debug, Deserialize)]
pub struct SaveRoomRequest {
    pub name: String,
    pub ip: String,
    pub port: Option<u16>,
}

#[derive(Debug, Deserialize, Default)]
pub struct FullscreenRequest {
    pub title: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ModulesUpdateRequest {
    pub beamer_regie: Option<bool>,
    pub airplay: Option<bool>,
    pub office_helper: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
pub struct EnabledRequest {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Deserialize, Default)]
pub struct AudioSetRequest {
    pub volume: Option<u32>,
    pub muted: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
pub struct OverlayRequest {
    pub mode: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct SelfUpdateRequest {
    pub url: Option<String>,
}

struct ActiveStream {
    session: Session,
    stream: StreamHandle,
    _vdd: Option<VddSession>,
}

struct PendingPin {
    pin_tx: oneshot::Sender<String>,
    result_rx: oneshot::Receiver<Result<StatusResponse, String>>,
}

struct RuntimeState {
    state: String,
    mode: String,
    active_device: Option<ActiveDeviceDto>,
    error: Option<String>,
    active: Option<ActiveStream>,
    pending_pin: Option<PendingPin>,
    cached_devices: Vec<DiscoveredDevice>,
    config: AppConfig,
}

impl RuntimeState {
    fn new() -> Self {
        let config = AppConfig::load();
        let mode = config
            .last_mode
            .clone()
            .filter(|m| m == "extend" || m == "duplicate")
            .unwrap_or_else(|| String::from("extend"));
        Self {
            state: String::from("idle"),
            mode,
            active_device: None,
            error: None,
            active: None,
            pending_pin: None,
            cached_devices: Vec::new(),
            config,
        }
    }

    fn snapshot(&self) -> StatusResponse {
        let vdd_supported = matches!(
            vdd::query_status(),
            VddDriverStatus::Ready {
                accessible: true,
                ..
            }
        );
        let vdd_rect = self
            .active
            .as_ref()
            .and_then(|a| a._vdd.as_ref().map(|v| v.rect));
        let vdd_active = vdd_rect.is_some();
        let modules = self.config.modules.clone();
        let regie_snap = regie::snapshot();
        let office_snap = office::detect_office();
        StatusResponse {
            ok: true,
            app: APP_NAME,
            version: APP_VERSION,
            state: self.state.clone(),
            mode: self.mode.clone(),
            virtual_display_supported: vdd_supported,
            virtual_display_active: vdd_active,
            virtual_display_rect: vdd_rect,
            active_device: self.active_device.clone(),
            error: self.error.clone(),
            capabilities: CapabilitiesDto {
                airplay: modules.airplay,
                virtual_display: modules.airplay && vdd_supported,
                beamer_regie: modules.beamer_regie,
                system_audio: modules.beamer_regie && regie_snap.volume.is_some(),
                office_helper: modules.office_helper,
                self_update: true,
            },
            modules,
            regie: regie_snap,
            office: office_snap,
        }
    }
}

pub struct AppState {
    inner: Mutex<RuntimeState>,
    shutdown: Notify,
}

impl AppState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RuntimeState::new()),
            shutdown: Notify::new(),
        })
    }

    pub fn trigger_shutdown(&self) {
        self.shutdown.notify_waiters();
    }

    pub async fn wait_shutdown(&self) {
        self.shutdown.notified().await;
    }

    pub async fn disconnect_active(&self) -> StatusResponse {
        fullscreen::clear_protected_beamer();
        let taken = {
            let mut guard = self.inner.lock().await;
            guard.pending_pin = None;
            guard.state = String::from("idle");
            guard.active_device = None;
            guard.error = None;
            guard.active.take()
        };

        if let Some(active) = taken {
            let ActiveStream {
                session,
                stream,
                _vdd,
            } = active;
            let _ = tokio::time::timeout(Duration::from_secs(3), stream.stop()).await;
            let _ = tokio::time::timeout(Duration::from_secs(3), session.close()).await;
            // Dropping VddSession performs blocking Win32 IOCTLs + thread join;
            // run on a blocking thread so the HTTP server never stalls or crashes.
            if let Some(vdd) = _vdd {
                let _ = tokio::task::spawn_blocking(move || drop(vdd)).await;
            }
        }

        let guard = self.inner.lock().await;
        guard.snapshot()
    }
}

pub async fn run_server(port: u16, state: Arc<AppState>) -> Result<(), Error> {
    let app = Router::new()
        .route("/", get(get_ui))
        .route("/health", get(get_status))
        .route("/status", get(get_status))
        .route("/modules", post(post_modules))
        .route("/self-update", post(post_self_update))
        .route("/devices", get(get_devices))
        .route("/connect", post(post_connect))
        .route("/pair-pin", post(post_pair_pin))
        .route("/disconnect", post(post_disconnect))
        .route("/fullscreen-beamer", post(post_fullscreen_beamer))
        .route("/stealth-beamer", post(post_stealth_beamer))
        .route("/display-extend", post(post_display_extend))
        .route("/keep-awake", post(post_keep_awake))
        .route("/focus-regie", post(post_focus_regie))
        .route("/do-not-disturb", post(post_do_not_disturb))
        .route("/audio", get(get_audio).post(post_audio))
        .route("/beamer-overlay", post(post_beamer_overlay))
        .route("/word-to-pdf", post(post_word_to_pdf))
        .route("/launch", post(post_launch))
        .route("/create", post(post_create))
        .route("/open-file", post(post_open_file))
        .route("/shutdown", post(post_shutdown))
        .route("/rooms", post(post_rooms))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
        .layer(middleware::from_fn(cors_pna_middleware))
        .with_state(Arc::clone(&state));

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("EduTools AirPlay Connector helper listening on http://{addr}");
    println!("EduTools AirPlay Connector server listening on http://{addr}");

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            state.wait_shutdown().await;
            tracing::info!("HTTP server shutting down...");
        })
        .await
        .map_err(|e| Error::protocol(format!("HTTP server error: {e}")))?;

    Ok(())
}

async fn cors_pna_middleware(req: Request<axum::body::Body>, next: Next) -> Response {
    let mut response = if req.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Content-Type, X-Filename-B64, X-Deck-Id, X-Mode, X-Presenter-View, X-Use-Local",
        ),
    );
    headers.insert(
        header::HeaderName::from_static("access-control-allow-private-network"),
        HeaderValue::from_static("true"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn get_ui() -> Html<&'static str> {
    Html(UI_HTML)
}

async fn get_status(State(state): State<Arc<AppState>>) -> Json<StatusResponse> {
    let guard = state.inner.lock().await;
    Json(guard.snapshot())
}

async fn get_devices(
    State(state): State<Arc<AppState>>,
    Query(query): Query<DevicesQuery>,
) -> Json<DevicesResponse> {
    let force_refresh = query.refresh.as_deref().is_some_and(|v| v == "1" || v == "true");
    let need_scan = {
        let guard = state.inner.lock().await;
        force_refresh || guard.cached_devices.is_empty()
    };

    if need_scan {
        if let Ok(found) = rustplay_tx::discover(Duration::from_secs(3)).await {
            let mut guard = state.inner.lock().await;
            guard.cached_devices = found;
        }
    }

    let guard = state.inner.lock().await;
    let mut list: Vec<DeviceDto> = guard.cached_devices.iter().map(to_device_dto).collect();

    for room in &guard.config.rooms {
        if !list
            .iter()
            .any(|d| d.ip == room.ip && d.port == room.port)
        {
            list.push(DeviceDto {
                id: room.id.clone(),
                name: room.name.clone(),
                ip: room.ip.clone(),
                port: room.port,
                model: String::from("Gespeicherter Raum"),
                requires_pin: false,
                airplay2: true,
            });
        }
    }

    Json(DevicesResponse {
        ok: true,
        devices: list,
    })
}

async fn post_rooms(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SaveRoomRequest>,
) -> Json<serde_json::Value> {
    let mut guard = state.inner.lock().await;
    let room = guard
        .config
        .upsert_room(req.name, req.ip, req.port.unwrap_or(7000));
    Json(serde_json::json!({ "ok": true, "room": room }))
}

async fn post_connect(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ConnectRequest>,
) -> Json<ConnectResponse> {
    // Stop any previous active session cleanly before connecting.
    state.disconnect_active().await;

    let mode = match req.mode.as_deref() {
        Some("duplicate") => String::from("duplicate"),
        _ => String::from("extend"),
    };
    let width = req.width.unwrap_or(1920);
    let height = req.height.unwrap_or(1080);
    let fps = req.fps.unwrap_or(30).max(1);
    let monitor_arg = req.monitor.unwrap_or(0);
    let audio = !req.no_audio.unwrap_or(false);

    let device = match resolve_connect_target(&state, &req).await {
        Ok(d) => d,
        Err(reason) => {
            let mut guard = state.inner.lock().await;
            guard.state = String::from("error");
            guard.error = Some(reason.clone());
            return Json(ConnectResponse {
                ok: false,
                state: Some(String::from("error")),
                mode: Some(mode),
                virtual_display_active: Some(false),
                virtual_display_rect: None,
                active_device: None,
                reason: Some(reason),
            });
        }
    };

    let active_dto = ActiveDeviceDto {
        id: device_id_string(&device),
        name: req
            .name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| device.display_name().to_owned()),
        ip: pick_ip_str(&device),
        port: device.port,
    };

    {
        let mut guard = state.inner.lock().await;
        guard.state = String::from("connecting");
        guard.mode = mode.clone();
        guard.active_device = Some(active_dto.clone());
        guard.error = None;
        guard.config.last_mode = Some(mode.clone());
        guard.config.save();
    }

    let (pin_needed_tx, pin_needed_rx) = oneshot::channel::<()>();
    let (pin_value_tx, pin_value_rx) = oneshot::channel::<String>();
    let (done_tx, mut done_rx) = oneshot::channel::<Result<StatusResponse, String>>();

    let initial_pin = req.pin.clone().filter(|p| !p.trim().is_empty());
    let state_clone = Arc::clone(&state);
    let mode_clone = mode.clone();
    let active_dto_clone = active_dto.clone();

    tokio::spawn(async move {
        let outcome = run_connect_flow(
            Arc::clone(&state_clone),
            device,
            active_dto_clone,
            mode_clone,
            width,
            height,
            fps,
            monitor_arg,
            audio,
            initial_pin,
            pin_needed_tx,
            pin_value_rx,
        )
        .await;
        let _ = done_tx.send(outcome);
    });

    tokio::select! {
        res = &mut done_rx => {
            match res {
                Ok(Ok(snap)) => Json(ConnectResponse {
                    ok: true,
                    state: Some(snap.state),
                    mode: Some(snap.mode),
                    virtual_display_active: Some(snap.virtual_display_active),
                    virtual_display_rect: snap.virtual_display_rect,
                    active_device: snap.active_device,
                    reason: None,
                }),
                Ok(Err(reason)) => Json(ConnectResponse {
                    ok: false,
                    state: Some(String::from("error")),
                    mode: Some(mode),
                    virtual_display_active: Some(false),
                    virtual_display_rect: None,
                    active_device: None,
                    reason: Some(reason),
                }),
                Err(_) => Json(ConnectResponse {
                    ok: false,
                    state: Some(String::from("error")),
                    mode: Some(mode),
                    virtual_display_active: Some(false),
                    virtual_display_rect: None,
                    active_device: None,
                    reason: Some(String::from("Verbindungsvorgang unerwartet abgebrochen")),
                }),
            }
        }
        Ok(()) = pin_needed_rx => {
            let mut guard = state.inner.lock().await;
            guard.state = String::from("pin_required");
            guard.pending_pin = Some(PendingPin {
                pin_tx: pin_value_tx,
                result_rx: done_rx,
            });
            Json(ConnectResponse {
                ok: true,
                state: Some(String::from("pin_required")),
                mode: Some(mode),
                virtual_display_active: Some(false),
                virtual_display_rect: None,
                active_device: Some(active_dto),
                reason: None,
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_connect_flow(
    state: Arc<AppState>,
    device: DiscoveredDevice,
    active_dto: ActiveDeviceDto,
    mode: String,
    width: u32,
    height: u32,
    fps: u32,
    monitor_arg: u32,
    audio: bool,
    initial_pin: Option<String>,
    pin_needed_tx: oneshot::Sender<()>,
    pin_value_rx: oneshot::Receiver<String>,
) -> Result<StatusResponse, String> {
    let mut store = PairingStore::load().map_err(|e| e.to_string())?;

    let ask = move || async move {
        if let Some(pin) = initial_pin {
            return Ok(pin);
        }
        let _ = pin_needed_tx.send(());
        pin_value_rx
            .await
            .map_err(|_| Error::Pairing(String::from("PIN-Eingabe abgebrochen")))
    };

    let mut session = match Session::connect(&device, &mut store, ask).await {
        Ok(s) => s,
        Err(e) => {
            let reason = e.to_string();
            let mut guard = state.inner.lock().await;
            guard.state = String::from("error");
            guard.active_device = None;
            guard.error = Some(reason.clone());
            return Err(reason);
        }
    };

    let (vdd_guard, monitor_idx) = if mode == "extend" {
        let vdd_res = tokio::task::spawn_blocking(move || VddSession::create(width, height, 60))
            .await
            .map_err(|e| format!("VDD task failed: {e}"))?;
        match vdd_res {
            Ok(vdd_session) => {
                let idx = vdd_session.dxgi_monitor_index;
                (Some(vdd_session), idx)
            }
            Err(e) => {
                let _ = session.close().await;
                let reason = format!("Virtueller Monitor konnte nicht erstellt werden: {e}");
                let mut guard = state.inner.lock().await;
                guard.state = String::from("error");
                guard.active_device = None;
                guard.error = Some(reason.clone());
                return Err(reason);
            }
        }
    } else {
        (None, monitor_arg)
    };

    let options = MirrorOptions {
        monitor: monitor_idx,
        fps,
        bitrate: 8_000_000,
        audio,
        ..MirrorOptions::default()
    };

    let stream = match session.start_mirror(options).await {
        Ok(s) => s,
        Err(e) => {
            let _ = session.close().await;
            drop(vdd_guard);
            let reason = e.to_string();
            let mut guard = state.inner.lock().await;
            guard.state = String::from("error");
            guard.active_device = None;
            guard.error = Some(reason.clone());
            return Err(reason);
        }
    };

    let mut guard = state.inner.lock().await;
    guard.state = String::from("streaming");
    guard.mode = mode;
    guard.active_device = Some(active_dto);
    guard.error = None;
    guard.active = Some(ActiveStream {
        session,
        stream,
        _vdd: vdd_guard,
    });
    Ok(guard.snapshot())
}

async fn post_pair_pin(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PairPinRequest>,
) -> Json<ConnectResponse> {
    let pending = {
        let mut guard = state.inner.lock().await;
        guard.pending_pin.take()
    };

    let Some(pending) = pending else {
        return Json(ConnectResponse {
            ok: false,
            state: None,
            mode: None,
            virtual_display_active: None,
            virtual_display_rect: None,
            active_device: None,
            reason: Some(String::from("Keine ausstehende PIN-Anfrage aktiv")),
        });
    };

    let _ = (req.device_id, req.ip);
    if pending.pin_tx.send(req.pin.trim().to_owned()).is_err() {
        return Json(ConnectResponse {
            ok: false,
            state: Some(String::from("error")),
            mode: None,
            virtual_display_active: Some(false),
            virtual_display_rect: None,
            active_device: None,
            reason: Some(String::from("PIN-Verbindung wurde bereits beendet")),
        });
    }

    match pending.result_rx.await {
        Ok(Ok(snap)) => Json(ConnectResponse {
            ok: true,
            state: Some(snap.state),
            mode: Some(snap.mode),
            virtual_display_active: Some(snap.virtual_display_active),
            virtual_display_rect: snap.virtual_display_rect,
            active_device: snap.active_device,
            reason: None,
        }),
        Ok(Err(reason)) => Json(ConnectResponse {
            ok: false,
            state: Some(String::from("error")),
            mode: None,
            virtual_display_active: Some(false),
            virtual_display_rect: None,
            active_device: None,
            reason: Some(reason),
        }),
        Err(_) => Json(ConnectResponse {
            ok: false,
            state: Some(String::from("error")),
            mode: None,
            virtual_display_active: Some(false),
            virtual_display_rect: None,
            active_device: None,
            reason: Some(String::from("PIN-Pairing abgebrochen")),
        }),
    }
}

async fn post_disconnect(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let snap = state.disconnect_active().await;
    Json(serde_json::json!({
        "ok": true,
        "state": snap.state,
        "virtualDisplayActive": snap.virtual_display_active
    }))
}

async fn post_fullscreen_beamer(
    req: Option<Json<FullscreenRequest>>,
) -> Json<serde_json::Value> {
    let title = req.and_then(|Json(r)| r.title);
    let outcome = tokio::task::spawn_blocking(move || {
        fullscreen::trigger_beamer_fullscreen(title.as_deref())
    })
    .await
    .unwrap_or(FullscreenOutcome::NotFound);

    match outcome {
        FullscreenOutcome::AlreadyFullscreen { matched_title } => Json(serde_json::json!({
            "ok": true,
            "alreadyFullscreen": true,
            "stealthApplied": true,
            "matchedTitle": matched_title,
            "version": APP_VERSION,
            "reason": "Fenster war bereits randlos im Vollbild"
        })),
        FullscreenOutcome::Triggered {
            matched_title,
            verified,
        } => Json(serde_json::json!({
            "ok": verified,
            "alreadyFullscreen": false,
            "fullscreenTriggered": verified,
            "stealthApplied": true,
            "matchedTitle": matched_title,
            "version": APP_VERSION,
            "reason": if verified { "Vollbild aktiv" } else { "F11 gesendet, Titelleiste noch sichtbar" }
        })),
        FullscreenOutcome::NotFound => Json(serde_json::json!({
            "ok": false,
            "version": APP_VERSION,
            "reason": "Beamer-Fenster nicht gefunden"
        })),
    }
}

async fn post_modules(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ModulesUpdateRequest>,
) -> Json<serde_json::Value> {
    let mut guard = state.inner.lock().await;
    if let Some(v) = req.beamer_regie {
        guard.config.modules.beamer_regie = v;
    }
    if let Some(v) = req.airplay {
        guard.config.modules.airplay = v;
    }
    if let Some(v) = req.office_helper {
        guard.config.modules.office_helper = v;
    }
    guard.config.save();
    Json(serde_json::json!({
        "ok": true,
        "modules": guard.config.modules
    }))
}

async fn post_self_update(
    State(state): State<Arc<AppState>>,
    req: Option<Json<SelfUpdateRequest>>,
) -> Json<serde_json::Value> {
    let custom_url = req.and_then(|Json(r)| r.url);
    let res = tokio::task::spawn_blocking(move || {
        updater::download_and_launch_update(custom_url.as_deref())
    })
    .await
    .unwrap_or_else(|e| Err(format!("Update-Task abgebrochen: {e}")));

    match res {
        Ok(()) => {
            let state_clone = Arc::clone(&state);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let _ = state_clone.disconnect_active().await;
                regie::shutdown_cleanup();
                state_clone.trigger_shutdown();
            });
            Json(serde_json::json!({
                "ok": true,
                "updating": true
            }))
        }
        Err(reason) => Json(serde_json::json!({
            "ok": false,
            "updating": false,
            "reason": reason
        })),
    }
}

async fn post_stealth_beamer(
    req: Option<Json<FullscreenRequest>>,
) -> Json<serde_json::Value> {
    let title = req.and_then(|Json(r)| r.title);
    let ok = tokio::task::spawn_blocking(move || {
        fullscreen::trigger_beamer_stealth(title.as_deref())
    })
    .await
    .unwrap_or(false);
    if ok {
        Json(serde_json::json!({ "ok": true }))
    } else {
        Json(serde_json::json!({ "ok": false, "reason": "Beamer-Fenster nicht gefunden" }))
    }
}

async fn post_display_extend() -> Json<serde_json::Value> {
    let res = tokio::task::spawn_blocking(regie::display_extend)
        .await
        .unwrap_or_else(|e| Err(format!("Task-Fehler: {e}")));
    match res {
        Ok(already) => Json(serde_json::json!({ "ok": true, "alreadyExtended": already })),
        Err(reason) => Json(serde_json::json!({ "ok": false, "reason": reason })),
    }
}

async fn post_keep_awake(Json(req): Json<EnabledRequest>) -> Json<serde_json::Value> {
    let enabled = req.enabled;
    let _ = tokio::task::spawn_blocking(move || regie::set_keep_awake(enabled)).await;
    Json(serde_json::json!({ "ok": true, "enabled": enabled }))
}

async fn post_focus_regie() -> Json<serde_json::Value> {
    let ok = tokio::task::spawn_blocking(fullscreen::focus_regie_window)
        .await
        .unwrap_or(false);
    if ok {
        Json(serde_json::json!({ "ok": true }))
    } else {
        Json(serde_json::json!({ "ok": false, "reason": "EduTools-Fenster nicht gefunden" }))
    }
}

async fn post_do_not_disturb(Json(req): Json<EnabledRequest>) -> Json<serde_json::Value> {
    let enabled = req.enabled;
    let res = tokio::task::spawn_blocking(move || regie::set_do_not_disturb(enabled))
        .await
        .unwrap_or_else(|e| Err(format!("Task-Fehler: {e}")));
    match res {
        Ok(state) => Json(serde_json::json!({ "ok": true, "enabled": state })),
        Err(reason) => Json(serde_json::json!({ "ok": false, "reason": reason })),
    }
}

async fn get_audio() -> Json<serde_json::Value> {
    let res = tokio::task::spawn_blocking(regie::get_system_audio)
        .await
        .unwrap_or_else(|e| Err(format!("Task-Fehler: {e}")));
    match res {
        Ok(a) => Json(serde_json::json!({ "ok": true, "volume": a.volume, "muted": a.muted })),
        Err(reason) => Json(serde_json::json!({ "ok": false, "reason": reason })),
    }
}

async fn post_audio(Json(req): Json<AudioSetRequest>) -> Json<serde_json::Value> {
    let res = tokio::task::spawn_blocking(move || regie::set_system_audio(req.volume, req.muted))
        .await
        .unwrap_or_else(|e| Err(format!("Task-Fehler: {e}")));
    match res {
        Ok(a) => Json(serde_json::json!({ "ok": true, "volume": a.volume, "muted": a.muted })),
        Err(reason) => Json(serde_json::json!({ "ok": false, "reason": reason })),
    }
}

async fn post_beamer_overlay(
    State(state): State<Arc<AppState>>,
    Json(req): Json<OverlayRequest>,
) -> Json<serde_json::Value> {
    let preferred_rect = {
        let guard = state.inner.lock().await;
        guard
            .active
            .as_ref()
            .and_then(|a| a._vdd.as_ref().map(|v| v.rect))
    };
    let mode = req.mode.unwrap_or_else(|| String::from("off"));
    let res = tokio::task::spawn_blocking(move || regie::set_beamer_overlay(&mode, preferred_rect))
        .await
        .unwrap_or_else(|e| Err(format!("Task-Fehler: {e}")));
    match res {
        Ok(active_mode) => {
            let _ = tokio::task::spawn_blocking(fullscreen::focus_regie_window).await;
            Json(serde_json::json!({ "ok": true, "mode": active_mode }))
        }
        Err(reason) => Json(serde_json::json!({ "ok": false, "mode": "off", "reason": reason })),
    }
}

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

async fn post_word_to_pdf(headers: HeaderMap, body: Bytes) -> Response {
    let filename = office::decode_filename_b64(
        header_str(&headers, "x-filename-b64").as_deref(),
        "dokument.docx",
    );
    let data = body.to_vec();
    let res = tokio::task::spawn_blocking(move || office::word_to_pdf(&filename, &data))
        .await
        .unwrap_or_else(|e| Err(format!("Konvertierungs-Task abgebrochen: {e}")));

    match res {
        Ok(pdf_bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, HeaderValue::from_static("application/pdf"))],
            pdf_bytes,
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": error })),
        )
            .into_response(),
    }
}

async fn post_launch(headers: HeaderMap, body: Bytes) -> Json<serde_json::Value> {
    let filename = office::decode_filename_b64(
        header_str(&headers, "x-filename-b64").as_deref(),
        "praesentation.pptx",
    );
    let deck_id = header_str(&headers, "x-deck-id").unwrap_or_else(|| String::from("deck"));
    let mode = header_str(&headers, "x-mode").unwrap_or_else(|| String::from("present"));
    let presenter_view = header_str(&headers, "x-presenter-view").as_deref() != Some("0");
    let use_local = header_str(&headers, "x-use-local").as_deref() == Some("1");
    let data = body.to_vec();
    let mode_clone = mode.clone();

    let res = tokio::task::spawn_blocking(move || {
        office::launch_ppt(&deck_id, &filename, &data, &mode_clone, presenter_view, use_local)
    })
    .await
    .unwrap_or_else(|e| Err(format!("PowerPoint-Task abgebrochen: {e}")));

    match res {
        Ok(file_path) => Json(serde_json::json!({
            "ok": true,
            "filePath": file_path,
            "mode": mode
        })),
        Err(error) => Json(serde_json::json!({
            "ok": false,
            "error": error
        })),
    }
}

async fn post_create(headers: HeaderMap) -> Json<serde_json::Value> {
    let filename = office::decode_filename_b64(
        header_str(&headers, "x-filename-b64").as_deref(),
        "Neue_Praesentation.pptx",
    );
    let deck_id = header_str(&headers, "x-deck-id").unwrap_or_else(|| String::from("deck"));

    let res = tokio::task::spawn_blocking(move || office::create_ppt(&deck_id, &filename))
        .await
        .unwrap_or_else(|e| Err(format!("PowerPoint-Task abgebrochen: {e}")));

    match res {
        Ok(file_path) => Json(serde_json::json!({
            "ok": true,
            "filePath": file_path
        })),
        Err(error) => Json(serde_json::json!({
            "ok": false,
            "error": error
        })),
    }
}

async fn post_open_file(headers: HeaderMap, body: Bytes) -> Json<serde_json::Value> {
    let filename = office::decode_filename_b64(
        header_str(&headers, "x-filename-b64").as_deref(),
        "datei",
    );
    let deck_id = header_str(&headers, "x-deck-id").unwrap_or_else(|| String::from("file"));
    let use_local = header_str(&headers, "x-use-local").as_deref() == Some("1");
    let data = body.to_vec();

    let res = tokio::task::spawn_blocking(move || {
        office::open_file(&deck_id, &filename, &data, use_local)
    })
    .await
    .unwrap_or_else(|e| Err(format!("Datei-Task abgebrochen: {e}")));

    match res {
        Ok(file_path) => Json(serde_json::json!({
            "ok": true,
            "filePath": file_path
        })),
        Err(error) => Json(serde_json::json!({
            "ok": false,
            "error": error
        })),
    }
}

async fn post_shutdown(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let state_clone = Arc::clone(&state);
    tokio::spawn(async move {
        let _ = state_clone.disconnect_active().await;
        regie::shutdown_cleanup();
        tokio::time::sleep(Duration::from_millis(80)).await;
        state_clone.trigger_shutdown();
    });
    Json(serde_json::json!({ "ok": true }))
}

async fn resolve_connect_target(
    state: &Arc<AppState>,
    req: &ConnectRequest,
) -> Result<DiscoveredDevice, String> {
    let cached = {
        let guard = state.inner.lock().await;
        guard.cached_devices.clone()
    };

    let try_find = |list: &[DiscoveredDevice]| -> Option<DiscoveredDevice> {
        if let Some(id) = req.device_id.as_deref() {
            if let Some(d) = list.iter().find(|d| device_id_string(d).eq_ignore_ascii_case(id)) {
                return Some(d.clone());
            }
        }
        if let Some(ip_str) = req.ip.as_deref() {
            if let Ok(ip) = ip_str.parse::<IpAddr>() {
                if let Some(d) = list
                    .iter()
                    .find(|d| d.addrs.contains(&ip) && req.port.is_none_or(|p| d.port == p))
                {
                    return Some(d.clone());
                }
            }
        }
        if let Some(name) = req.name.as_deref() {
            let lower = name.to_lowercase();
            if let Some(d) = list.iter().find(|d| d.display_name().to_lowercase() == lower) {
                return Some(d.clone());
            }
        }
        None
    };

    if let Some(mut d) = try_find(&cached) {
        if let Some(p) = req.port {
            d.port = p;
        }
        return Ok(d);
    }

    if let Ok(fresh) = rustplay_tx::discover(Duration::from_secs(3)).await {
        {
            let mut guard = state.inner.lock().await;
            guard.cached_devices = fresh.clone();
        }
        if let Some(mut d) = try_find(&fresh) {
            if let Some(p) = req.port {
                d.port = p;
            }
            return Ok(d);
        }
    }

    if let Some(ip_str) = req.ip.as_deref() {
        if let Ok(ip) = ip_str.trim().parse::<IpAddr>() {
            let port = req.port.unwrap_or(7000);
            return Ok(DiscoveredDevice {
                instance: req
                    .name
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| ip.to_string()),
                service_type: String::from(rustplay_core::AIRPLAY_SERVICE),
                host: ip.to_string(),
                addrs: vec![ip],
                port,
                txt: HashMap::new(),
            });
        }
    }

    Err(String::from(
        "Zielgerät nicht gefunden (weder per mDNS noch gültige IP-Adresse)",
    ))
}

fn to_device_dto(d: &DiscoveredDevice) -> DeviceDto {
    let features = d
        .txt
        .get("features")
        .or_else(|| d.txt.get("ft"))
        .map(String::as_str)
        .unwrap_or("");
    let airplay2 = parse_features_high(features) != 0;
    let pw = d
        .txt
        .get("pw")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let flags = d
        .txt
        .get("flags")
        .or_else(|| d.txt.get("sf"))
        .and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok())
        .unwrap_or(0);
    let requires_pin = pw || (flags & 0x8) != 0 || (flags & 0x80) != 0;

    DeviceDto {
        id: device_id_string(d),
        name: d.display_name().to_owned(),
        ip: pick_ip_str(d),
        port: d.port,
        model: d
            .txt
            .get("model")
            .cloned()
            .unwrap_or_else(|| String::from("")),
        requires_pin,
        airplay2,
    }
}

fn parse_features_high(features: &str) -> u32 {
    let Some((_, high)) = features.split_once(',') else {
        return 0;
    };
    u32::from_str_radix(high.trim().trim_start_matches("0x").trim_start_matches("0X"), 16)
        .unwrap_or(0)
}

fn device_id_string(d: &DiscoveredDevice) -> String {
    if let Some(id) = d.device_id() {
        return id.to_owned();
    }
    if let Some((mac, _)) = d.instance.split_once('@') {
        return mac.to_owned();
    }
    format!("{}:{}", pick_ip_str(d), d.port)
}

fn pick_ip_str(device: &DiscoveredDevice) -> String {
    device
        .addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or(device.addrs.first())
        .map_or_else(|| String::from("-"), ToString::to_string)
}
