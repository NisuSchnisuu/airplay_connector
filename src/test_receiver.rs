use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::BytesMut;
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};
use plist::{Dictionary, Value};
use rand::Rng;
use rustplay_core::crypto::session::HapCodec;
use rustplay_core::crypto::srp::{self, Group, SrpServer};
use rustplay_core::crypto::stream::{control_keys_from, data_stream_key};
use rustplay_core::crypto::tlv8;
use rustplay_core::identity::Identity;
use rustplay_core::mdns::{self, ServiceSpec};
use rustplay_core::media::gpu::GpuDevice;
use rustplay_core::media::video::{H264Decoder, Presenter, PresenterOptions};
use rustplay_core::rtsp::{Request, Response, ServerCodec};
use rustplay_core::{AIRPLAY_SERVICE, Error, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio_util::codec::{Decoder, Encoder};

const BINARY_PLIST: &str = "application/x-apple-binary-plist";
const OCTET_STREAM: &str = "application/octet-stream";

// AirPlay 2 feature flags: Screen + ALAC (low) + HAP / Transient Pairing (high).
const FEATURES_LOW: u32 = 0x5A7F_FEE6;
const FEATURES_HIGH: u32 = 0x038B_CB46;
const MODEL: &str = "AppleTV6,2";
const SOURCE_VERSION: &str = "377.40.00";
const STATUS_FLAGS: u64 = 0x4;

const HEADER_LEN: usize = 128;
const TAG_LEN: usize = 16;
const KIND_VIDEO: u8 = 0x00;
const KIND_CODEC: u8 = 0x01;
const KIND_HEARTBEAT: u8 = 0x02;

#[derive(Debug, Clone)]
pub struct TestReceiverConfig {
    pub name: String,
    pub port: u16,
    pub video: bool,
    pub loopback_only: bool,
}

pub async fn run(config: TestReceiverConfig) -> Result<()> {
    let identity = Identity::load_or_create()?;
    let bind_ip = if config.loopback_only {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    };
    let listener = TcpListener::bind(SocketAddr::new(bind_ip, config.port)).await?;
    let port = listener.local_addr()?.port();

    let features_str = format!("0x{FEATURES_LOW:X},0x{FEATURES_HIGH:X}");
    // Use a distinct locally-administered MAC so mDNS discovery does not merge
    // this test receiver with other AirPlay receivers on the same host (e.g. uxplay).
    let test_device_id: [u8; 6] = [0x02, 0xED, 0x07, 0x00, 0x15, (port & 0xFF) as u8];
    let device_id_str = format_device_id(&test_device_id);
    let pk_hex = hex_lower(&identity.public_key().to_bytes());

    let _mdns_reg = if !config.loopback_only {
        let spec = ServiceSpec {
            instance: config.name.clone(),
            service_type: AIRPLAY_SERVICE,
            port,
            txt: vec![
                ("deviceid".into(), device_id_str.clone()),
                ("features".into(), features_str.clone()),
                ("flags".into(), format!("0x{STATUS_FLAGS:X}")),
                ("model".into(), MODEL.into()),
                ("pk".into(), pk_hex),
                ("pi".into(), identity.pairing_id.clone()),
                ("srcvers".into(), SOURCE_VERSION.into()),
                ("vv".into(), "2".into()),
            ],
        };
        match mdns::register(spec).await {
            Ok(reg) => {
                tracing::info!("Registered mDNS {AIRPLAY_SERVICE} \"{}\" on port {port}", config.name);
                Some(reg)
            }
            Err(e) => {
                tracing::warn!("mDNS registration failed (direct IP still works): {e}");
                None
            }
        }
    } else {
        None
    };

    println!(
        "AirPlay 2 HAP test receiver \"{}\" listening on {}:{} (video_window={}). Press Ctrl+C to stop.",
        config.name, bind_ip, port, config.video
    );

    let state = Arc::new(ServerState {
        name: config.name.clone(),
        device_id: device_id_str,
        pairing_id: identity.pairing_id.clone(),
        public_key: identity.public_key().to_bytes(),
        video: config.video,
        loopback_only: config.loopback_only,
    });

    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        tokio::select! {
            _ = &mut ctrl_c => {
                println!("Stopping test receiver \"{}\"...", config.name);
                break;
            }
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    let state = Arc::clone(&state);
                    tokio::spawn(async move {
                        println!("[rx] Connected: {peer}");
                        if let Err(e) = serve_connection(stream, peer, state).await {
                            tracing::debug!(%peer, "Connection ended: {e}");
                        }
                        println!("[rx] Disconnected: {peer}");
                    });
                }
                Err(e) => {
                    tracing::warn!("Accept error: {e}");
                }
            }
        }
    }

    Ok(())
}

struct ServerState {
    name: String,
    device_id: String,
    pairing_id: String,
    public_key: [u8; 32],
    video: bool,
    loopback_only: bool,
}

struct SrpPending {
    salt: [u8; 16],
    private_b: [u8; 32],
}

async fn serve_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    state: Arc<ServerState>,
) -> Result<()> {
    let _ = stream.set_nodelay(true);
    let mut codec = HapCodec::new(ServerCodec);
    let mut inbound = BytesMut::with_capacity(8 * 1024);
    let mut outbound = BytesMut::with_capacity(8 * 1024);

    let mut srp_pending: Option<SrpPending> = None;
    let mut shared_secret: Option<Vec<u8>> = None;
    let mut video_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let mut _audio_sockets: Vec<UdpSocket> = Vec::new();
    let stop_flag = Arc::new(AtomicBool::new(false));

    loop {
        while let Some(request) = codec.decode(&mut inbound)? {
            let cseq = request.cseq().unwrap_or("0").to_owned();
            tracing::debug!(%peer, method = %request.method, uri = %request.uri, cseq = %cseq, "RTSP request");

            let mut enable_keys: Option<([u8; 32], [u8; 32])> = None;
            let mut response = match (request.method.as_str(), request.uri.as_str()) {
                ("GET", "/info") => handle_info(&state, &request)?,
                ("POST", "/pair-setup") => {
                    let (resp, keys, secret) = handle_pair_setup(&request, &mut srp_pending)?;
                    if let Some(s) = secret {
                        shared_secret = Some(s);
                        println!("[rx] HAP transient pairing succeeded with {peer}");
                    }
                    enable_keys = keys;
                    resp
                }
                ("SETUP", _) => {
                    handle_setup(
                        &state,
                        &request,
                        peer,
                        shared_secret.as_deref(),
                        &mut video_tasks,
                        &mut _audio_sockets,
                        Arc::clone(&stop_flag),
                    )
                    .await?
                }
                ("RECORD", _)
                | ("GET_PARAMETER", _)
                | ("SET_PARAMETER", _)
                | ("FLUSH", _)
                | ("OPTIONS", _)
                | ("POST", "/feedback") => Response::ok(request.protocol),
                ("TEARDOWN", _) => {
                    println!("[rx] TEARDOWN from {peer}");
                    stop_flag.store(true, Ordering::Relaxed);
                    Response::ok(request.protocol)
                }
                _ => Response::ok(request.protocol),
            };

            response.headers.set("CSeq", cseq);
            outbound.clear();
            codec.encode(response, &mut outbound)?;
            stream.write_all(&outbound).await?;

            if let Some((read_key, write_key)) = enable_keys {
                codec.enable(read_key, write_key);
                tracing::debug!(%peer, "HAP RTSP control encryption enabled");
            }
        }

        if stream.read_buf(&mut inbound).await? == 0 {
            break;
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    for handle in video_tasks {
        handle.abort();
    }
    Ok(())
}

fn handle_info(state: &ServerState, request: &Request) -> Result<Response> {
    let mut root = Dictionary::new();
    root.insert("deviceID".into(), Value::String(state.device_id.clone()));
    root.insert("macAddress".into(), Value::String(state.device_id.clone()));
    root.insert("name".into(), Value::String(state.name.clone()));
    root.insert("model".into(), Value::String(MODEL.into()));
    root.insert("sourceVersion".into(), Value::String(SOURCE_VERSION.into()));
    root.insert("pi".into(), Value::String(state.pairing_id.clone()));
    root.insert("pk".into(), Value::Data(state.public_key.to_vec()));
    root.insert("vv".into(), Value::Integer(2u64.into()));
    root.insert("statusFlags".into(), Value::Integer(STATUS_FLAGS.into()));
    let features = (u64::from(FEATURES_HIGH) << 32) | u64::from(FEATURES_LOW);
    root.insert("features".into(), Value::Integer(features.into()));

    let mut display = Dictionary::new();
    display.insert("widthPixels".into(), Value::Integer(1920u64.into()));
    display.insert("heightPixels".into(), Value::Integer(1080u64.into()));
    display.insert("refreshRate".into(), Value::Real(60.0));
    display.insert("maxFPS".into(), Value::Integer(60u64.into()));
    root.insert(
        "displays".into(),
        Value::Array(vec![Value::Dictionary(display)]),
    );

    Ok(Response::ok(request.protocol).with_body(BINARY_PLIST, to_bplist(root)?.into()))
}

fn handle_pair_setup(
    request: &Request,
    pending: &mut Option<SrpPending>,
) -> Result<(Response, Option<([u8; 32], [u8; 32])>, Option<Vec<u8>>)> {
    let items = tlv8::decode(&request.body)?;
    let state = tlv8::find(&items, tlv8::STATE)
        .and_then(|b| b.first().copied())
        .ok_or_else(|| Error::Pairing("missing TLV8 state".into()))?;

    let group = Group::rfc5054_3072();
    match state {
        1 => {
            let mut salt = [0u8; 16];
            let mut private_b = [0u8; 32];
            rand::rng().fill_bytes(&mut salt);
            rand::rng().fill_bytes(&mut private_b);
            let srp = SrpServer::new(
                &group,
                srp::sha512,
                b"Pair-Setup",
                b"3939",
                &salt,
                &private_b,
                &[1],
            )?;
            let pub_b = srp.public_b(&group);
            *pending = Some(SrpPending { salt, private_b });

            let mut out = Vec::new();
            tlv8::encode(
                &[
                    (tlv8::STATE, &[2]),
                    (tlv8::SALT, &salt),
                    (tlv8::PUBLIC_KEY, &pub_b),
                ],
                &mut out,
            );
            Ok((
                Response::ok(request.protocol).with_body(OCTET_STREAM, out.into()),
                None,
                None,
            ))
        }
        3 => {
            let p = pending
                .take()
                .ok_or_else(|| Error::Pairing("unexpected pair-setup M3".into()))?;
            let client_a = tlv8::find(&items, tlv8::PUBLIC_KEY)
                .ok_or_else(|| Error::Pairing("missing client SRP public key".into()))?;
            let client_proof = tlv8::find(&items, tlv8::PROOF)
                .ok_or_else(|| Error::Pairing("missing client SRP proof".into()))?;

            let srp = SrpServer::new(
                &group,
                srp::sha512,
                b"Pair-Setup",
                b"3939",
                &p.salt,
                &p.private_b,
                client_a,
            )?;
            if !srp.verify_client_proof(client_proof) {
                return Err(Error::Pairing("SRP client proof mismatch".into()));
            }
            let secret = srp.session_key().to_vec();
            let (server_read, server_write) = control_keys_from(&secret)?;

            let mut out = Vec::new();
            tlv8::encode(
                &[(tlv8::STATE, &[4]), (tlv8::PROOF, srp.server_proof())],
                &mut out,
            );
            Ok((
                Response::ok(request.protocol).with_body(OCTET_STREAM, out.into()),
                Some((server_read, server_write)),
                Some(secret),
            ))
        }
        other => Err(Error::Pairing(format!(
            "unsupported pair-setup state {other}"
        ))),
    }
}

async fn handle_setup(
    state: &Arc<ServerState>,
    request: &Request,
    peer: SocketAddr,
    shared_secret: Option<&[u8]>,
    video_tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    audio_sockets: &mut Vec<UdpSocket>,
    stop_flag: Arc<AtomicBool>,
) -> Result<Response> {
    let dict = if !request.body.is_empty() {
        Value::from_reader(std::io::Cursor::new(&request.body[..]))
            .ok()
            .and_then(|v| v.into_dictionary())
    } else {
        None
    };

    let streams = dict
        .as_ref()
        .and_then(|d| d.get("streams"))
        .and_then(|v| v.as_array());

    let bind_ip = if state.loopback_only {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    };

    if let Some(streams) = streams {
        let mut reply_streams = Vec::new();
        for item in streams {
            let Some(sd) = item.as_dictionary() else {
                continue;
            };
            let kind = sd.get("type").and_then(|v| v.as_unsigned_integer()).unwrap_or(0);
            if kind == 110 {
                let conn_id = sd
                    .get("streamConnectionID")
                    .and_then(|v| v.as_unsigned_integer())
                    .unwrap_or(0);
                let data_listener = TcpListener::bind(SocketAddr::new(bind_ip, 0)).await?;
                let data_port = data_listener.local_addr()?.port();

                let data_key = match shared_secret {
                    Some(secret) => Some(data_stream_key(secret, conn_id, true)?),
                    None => None,
                };
                let title = format!("{} — AirPlay 2 Test", state.name);
                let show_video = state.video;
                let stop = Arc::clone(&stop_flag);
                video_tasks.push(tokio::spawn(async move {
                    if let Err(e) =
                        run_video_receiver(data_listener, peer, data_key, title, show_video, stop)
                            .await
                    {
                        tracing::warn!(%peer, "Video receiver ended: {e}");
                    }
                }));

                let mut out = Dictionary::new();
                out.insert("type".into(), Value::Integer(110u64.into()));
                out.insert("dataPort".into(), Value::Integer(u64::from(data_port).into()));
                reply_streams.push(Value::Dictionary(out));
                println!(
                    "[rx] Video mirror stream (type 110) ready on port {data_port} (streamConnectionID={conn_id})"
                );
            } else if kind == 96 {
                let data_sock = UdpSocket::bind(SocketAddr::new(bind_ip, 0)).await?;
                let ctrl_sock = UdpSocket::bind(SocketAddr::new(bind_ip, 0)).await?;
                let data_port = data_sock.local_addr()?.port();
                let ctrl_port = ctrl_sock.local_addr()?.port();
                audio_sockets.push(data_sock);
                audio_sockets.push(ctrl_sock);

                let mut out = Dictionary::new();
                out.insert("type".into(), Value::Integer(96u64.into()));
                out.insert("dataPort".into(), Value::Integer(u64::from(data_port).into()));
                out.insert(
                    "controlPort".into(),
                    Value::Integer(u64::from(ctrl_port).into()),
                );
                reply_streams.push(Value::Dictionary(out));
                println!("[rx] Audio stream (type 96) sink ready on UDP {data_port}/{ctrl_port}");
            }
        }
        let mut root = Dictionary::new();
        root.insert("streams".into(), Value::Array(reply_streams));
        return Ok(Response::ok(request.protocol).with_body(BINARY_PLIST, to_bplist(root)?.into()));
    }

    // Initial session SETUP
    let mut display = Dictionary::new();
    display.insert("widthPixels".into(), Value::Integer(1920u64.into()));
    display.insert("heightPixels".into(), Value::Integer(1080u64.into()));
    let mut info = Dictionary::new();
    info.insert(
        "displays".into(),
        Value::Array(vec![Value::Dictionary(display)]),
    );
    let mut root = Dictionary::new();
    root.insert("eventPort".into(), Value::Integer(0u64.into()));
    root.insert("timingPort".into(), Value::Integer(0u64.into()));
    root.insert("info".into(), Value::Dictionary(info));
    Ok(Response::ok(request.protocol).with_body(BINARY_PLIST, to_bplist(root)?.into()))
}

async fn run_video_receiver(
    listener: TcpListener,
    peer: SocketAddr,
    data_key: Option<[u8; 32]>,
    window_title: String,
    show_video: bool,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let (mut socket, _) = listener.accept().await?;
    println!("[rx] H.264 mirror data connection accepted from {peer}");

    let cipher = data_key.map(|k| ChaCha20Poly1305::new((&k).into()));
    let mut counter: u64 = 0;
    let mut sps_pps_annexb: Vec<u8> = Vec::new();
    let mut frames_received: u64 = 0;
    let mut total_bytes: u64 = 0;

    let video_tx = if show_video {
        let (tx, mut rx) = mpsc::channel::<(Vec<u8>, i64)>(8);
        let stop_video = Arc::clone(&stop);
        std::thread::spawn(move || {
            let gpu = match GpuDevice::create() {
                Ok(g) => g,
                Err(e) => {
                    tracing::warn!("GPU init failed for test window: {e}");
                    return;
                }
            };
            let mut decoder = match H264Decoder::new(gpu.clone()) {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("H264Decoder init failed: {e}");
                    return;
                }
            };
            let mut presenter = match Presenter::new(gpu, &window_title, PresenterOptions::default())
            {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("Presenter window init failed: {e}");
                    return;
                }
            };
            let mut decoded_count: u64 = 0;
            while !stop_video.load(Ordering::Relaxed) {
                match rx.blocking_recv() {
                    Some((annexb, pts)) => match decoder.decode(&annexb, pts) {
                        Ok(Some(frame)) => {
                            decoded_count += 1;
                            if decoded_count == 1 {
                                println!(
                                    "[rx] First H.264 frame decoded & displayed ({}x{}, hw={})",
                                    frame.width,
                                    frame.height,
                                    decoder.is_hardware()
                                );
                            }
                            let _ = presenter.present(&frame);
                        }
                        Ok(None) => {}
                        Err(e) => tracing::debug!("Decode error: {e}"),
                    },
                    None => break,
                }
            }
            println!("[rx] Video presenter closed (decoded {decoded_count} frames)");
        });
        Some(tx)
    } else {
        None
    };

    let mut header = [0u8; HEADER_LEN];
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if socket.read_exact(&mut header).await.is_err() {
            break;
        }
        let payload_len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let kind = header[4];
        let timestamp = u64::from_le_bytes([
            header[8], header[9], header[10], header[11], header[12], header[13], header[14],
            header[15],
        ]);

        if payload_len == 0 {
            continue;
        }
        let mut payload = vec![0u8; payload_len];
        if socket.read_exact(&mut payload).await.is_err() {
            break;
        }

        match kind {
            KIND_CODEC => {
                sps_pps_annexb = avcc_config_to_annexb(&payload);
                println!(
                    "[rx] Received H.264 codec config (SPS/PPS, {} bytes Annex-B)",
                    sps_pps_annexb.len()
                );
            }
            KIND_VIDEO => {
                let plain = if let Some(ref aead) = cipher {
                    if payload.len() < TAG_LEN {
                        continue;
                    }
                    let ct_len = payload.len() - TAG_LEN;
                    let mut nonce = [0u8; 12];
                    nonce[4..].copy_from_slice(&counter.to_le_bytes());
                    counter += 1;
                    let mut tag = Tag::default();
                    tag.copy_from_slice(&payload[ct_len..]);
                    aead.decrypt_inout_detached(
                        &Nonce::from(nonce),
                        &header,
                        (&mut payload[..ct_len]).into(),
                        &tag,
                    )
                    .map_err(|_| Error::Crypto("H.264 frame ChaCha20-Poly1305 auth failed".into()))?;
                    &payload[..ct_len]
                } else {
                    &payload[..]
                };

                frames_received += 1;
                total_bytes += plain.len() as u64;
                if frames_received == 1 || frames_received.is_multiple_of(30) {
                    println!(
                        "[rx] H.264 frames received: {frames_received} ({} KB total)",
                        total_bytes / 1024
                    );
                }

                if let Some(ref tx) = video_tx {
                    let annexb = avcc_frame_to_annexb(plain, &sps_pps_annexb);
                    let _ = tx.try_send((annexb, timestamp as i64));
                }
            }
            KIND_HEARTBEAT => {}
            _ => {}
        }
    }

    println!(
        "[rx] Mirror stream finished: {frames_received} H.264 frames received ({} KB)",
        total_bytes / 1024
    );
    Ok(())
}

fn avcc_config_to_annexb(avcc: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if avcc.len() < 7 {
        return out;
    }
    let mut pos = 5;
    let num_sps = (avcc[pos] & 0x1F) as usize;
    pos += 1;
    for _ in 0..num_sps {
        if pos + 2 > avcc.len() {
            return out;
        }
        let len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        if pos + len > avcc.len() {
            return out;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&avcc[pos..pos + len]);
        pos += len;
    }
    if pos >= avcc.len() {
        return out;
    }
    let num_pps = avcc[pos] as usize;
    pos += 1;
    for _ in 0..num_pps {
        if pos + 2 > avcc.len() {
            return out;
        }
        let len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        if pos + len > avcc.len() {
            return out;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&avcc[pos..pos + len]);
        pos += len;
    }
    out
}

fn avcc_frame_to_annexb(avcc: &[u8], sps_pps: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(avcc.len() + sps_pps.len() + 16);
    let mut pos = 0;
    let mut prepended = false;
    while pos + 4 <= avcc.len() {
        let len = u32::from_be_bytes([avcc[pos], avcc[pos + 1], avcc[pos + 2], avcc[pos + 3]])
            as usize;
        pos += 4;
        if len == 0 || pos + len > avcc.len() {
            break;
        }
        let nal = &avcc[pos..pos + len];
        pos += len;
        if !prepended && !sps_pps.is_empty() && (nal[0] & 0x1F) == 5 {
            out.extend_from_slice(sps_pps);
            prepended = true;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

fn to_bplist(dict: Dictionary) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(dict))?;
    Ok(out)
}

fn format_device_id(id: &[u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        id[0], id[1], id[2], id[3], id[4], id[5]
    )
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
