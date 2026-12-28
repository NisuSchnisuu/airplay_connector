#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod fullscreen;
mod monitors;
mod office;
mod regie;
mod server;
mod test_receiver;
mod tray;
mod updater;
mod vdd;

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::IpAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use rustplay_core::Error;
use rustplay_core::identity::PairingStore;
use rustplay_core::mdns::DiscoveredDevice;
use rustplay_tx::{MirrorOptions, Session};

#[derive(Parser)]
#[command(
    name = "airplay-connector",
    version,
    about = "AirPlay 2 Screen-Mirroring CLI for Windows"
)]
struct Cli {
    /// Enable verbose debug logging
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Start minimized in the system tray without opening the standalone UI window
    #[arg(long, alias = "tray")]
    minimized: bool,

    /// Local helper HTTP server port (127.0.0.1 only)
    #[arg(long, default_value_t = server::DEFAULT_PORT)]
    port: u16,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum MirrorMode {
    /// Mirror an existing physical monitor directly
    Duplicate,
    /// Create a temporary virtual 2nd monitor (Parsec VDD) and mirror it
    Extend,
}

#[derive(Subcommand)]
enum VddCommand {
    /// Show whether the Parsec Virtual Display Driver (Root\Parsec\VDA) is installed and accessible
    Status,
}

#[derive(Subcommand)]
enum Command {
    /// Start local helper HTTP server (127.0.0.1:47823) + system tray + 1-click UI
    #[command(alias = "gui")]
    Serve {
        /// Start silently in the system tray without opening the UI window
        #[arg(long, alias = "tray")]
        minimized: bool,

        /// Local helper HTTP server port (127.0.0.1 only)
        #[arg(long, default_value_t = server::DEFAULT_PORT)]
        port: u16,
    },

    /// Discover AirPlay targets on the local network via mDNS (_airplay._tcp.local.)
    List {
        /// Discovery timeout in seconds
        #[arg(long, default_value_t = 3)]
        timeout: u64,
    },

    /// List available Windows monitors with index, name, resolution, and primary status
    Monitors,

    /// Parsec Virtual Display Driver (VDD) utilities
    Vdd {
        #[command(subcommand)]
        action: VddCommand,
    },

    /// Start AirPlay 2 screen mirroring to a target device
    Send {
        /// Target device name, ID, or IP address
        #[arg(long)]
        target: String,

        /// Mirroring mode: `duplicate` (existing monitor) or `extend` (virtual 2nd monitor via Parsec VDD)
        #[arg(long, value_enum, default_value_t = MirrorMode::Duplicate)]
        mode: MirrorMode,

        /// Override target TCP port (defaults to discovered port or 7000 for direct IP)
        #[arg(long)]
        port: Option<u16>,

        /// Optional 4-digit PIN code if the receiver requires pairing
        #[arg(long)]
        pin: Option<String>,

        /// Monitor index to mirror in `duplicate` mode (from `monitors`)
        #[arg(long, default_value_t = 0)]
        monitor: u32,

        /// Virtual monitor width in `extend` mode
        #[arg(long, default_value_t = 1920)]
        width: u32,

        /// Virtual monitor height in `extend` mode
        #[arg(long, default_value_t = 1080)]
        height: u32,

        /// Frames per second
        #[arg(long, default_value_t = 30)]
        fps: u32,

        /// Video bitrate in bits per second
        #[arg(long, default_value_t = 8_000_000)]
        bitrate: u32,

        /// Disable system audio streaming (video only)
        #[arg(long)]
        no_audio: bool,

        /// Discovery timeout in seconds when resolving target
        #[arg(long, default_value_t = 3)]
        timeout: u64,

        /// Optional duration in seconds after which streaming stops automatically
        #[arg(long)]
        duration: Option<u64>,
    },

    /// Start a local AirPlay 2 (HAP) test receiver with a live Windows video window
    TestReceiver {
        /// Advertised AirPlay receiver name
        #[arg(long, default_value = "EduTools-TestBeamer")]
        name: String,

        /// TCP port to listen on (0 = ephemeral port)
        #[arg(long, default_value_t = 7000)]
        port: u16,

        /// Disable video window (headless frame-counting mode)
        #[arg(long)]
        no_video: bool,

        /// Bind only on 127.0.0.1 (avoids firewall prompts; not advertised via mDNS)
        #[arg(long)]
        loopback_only: bool,
    },
}

fn attach_parent_console_if_cli() {
    #[cfg(target_os = "windows")]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let is_tray_only = !args.is_empty()
            && args
                .iter()
                .all(|a| matches!(a.as_str(), "--tray" | "--minimized" | "serve" | "gui"));
        if !args.is_empty() && !is_tray_only {
            unsafe {
                let _ = windows::Win32::System::Console::AttachConsole(
                    windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
                );
            }
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    attach_parent_console_if_cli();
    let cli = Cli::parse();
    let filter = if cli.verbose { "debug" } else { "info" };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let result = match cli.command {
        None => cmd_serve(cli.port, cli.minimized).await,
        Some(Command::Serve { minimized, port }) => {
            cmd_serve(port, minimized || cli.minimized).await
        }
        Some(Command::List { timeout }) => cmd_list(timeout).await,
        Some(Command::Monitors) => cmd_monitors(),
        Some(Command::Vdd { action }) => match action {
            VddCommand::Status => cmd_vdd_status(),
        },
        Some(Command::Send {
            target,
            mode,
            port,
            pin,
            monitor,
            width,
            height,
            fps,
            bitrate,
            no_audio,
            timeout,
            duration,
        }) => {
            let options = MirrorOptions {
                monitor,
                fps: fps.max(1),
                bitrate,
                audio: !no_audio,
                ..MirrorOptions::default()
            };
            cmd_send(&target, mode, port, pin, options, width, height, timeout, duration).await
        }
        Some(Command::TestReceiver {
            name,
            port,
            no_video,
            loopback_only,
        }) => {
            test_receiver::run(test_receiver::TestReceiverConfig {
                name,
                port,
                video: !no_video,
                loopback_only,
            })
            .await
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn cmd_serve(port: u16, minimized: bool) -> Result<(), Error> {
    let state = server::AppState::new();
    let url = format!("http://127.0.0.1:{port}");
    let (mut tray_handle, mut tray_rx) = tray::spawn_tray();

    if !minimized {
        tray::open_ui_window(&url);
    }

    let state_tray = Arc::clone(&state);
    let url_tray = url.clone();
    let tray_task = tokio::spawn(async move {
        while let Some(action) = tray_rx.recv().await {
            match action {
                tray::TrayAction::OpenUi => tray::open_ui_window(&url_tray),
                tray::TrayAction::Disconnect => {
                    let _ = state_tray.disconnect_active().await;
                }
                tray::TrayAction::Quit => {
                    let _ = state_tray.disconnect_active().await;
                    state_tray.trigger_shutdown();
                    break;
                }
            }
        }
    });

    let state_sig = Arc::clone(&state);
    let sig_task = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = state_sig.disconnect_active().await;
            state_sig.trigger_shutdown();
        }
    });

    let res = server::run_server(port, Arc::clone(&state)).await;
    let _ = state.disconnect_active().await;
    regie::shutdown_cleanup();
    tray_task.abort();
    sig_task.abort();
    tray_handle.shutdown();
    res
}

async fn cmd_list(timeout: u64) -> Result<(), Error> {
    let devices = rustplay_tx::discover(Duration::from_secs(timeout.max(1))).await?;
    if devices.is_empty() {
        println!("No AirPlay devices found.");
        return Ok(());
    }

    let rows: Vec<[String; 5]> = devices
        .iter()
        .map(|d| {
            let ip = pick_ip_str(d);
            let port = d.port.to_string();
            let features = d
                .txt
                .get("features")
                .or_else(|| d.txt.get("ft"))
                .cloned()
                .unwrap_or_else(|| String::from("-"));
            let model = d
                .txt
                .get("model")
                .cloned()
                .unwrap_or_else(|| String::from("-"));
            [d.display_name().to_owned(), ip, port, features, model]
        })
        .collect();

    print_table(["Name", "IP", "Port", "Features", "Model"], &rows);
    Ok(())
}

fn cmd_monitors() -> Result<(), Error> {
    let list = monitors::list_detailed_monitors()?;
    if list.is_empty() {
        println!("No monitors found.");
        return Ok(());
    }

    let rows: Vec<[String; 5]> = list
        .iter()
        .map(|m| {
            let name = match &m.friendly_name {
                Some(friendly) => format!("{friendly} ({})", m.device_name),
                None => m.device_name.clone(),
            };
            [
                m.index.to_string(),
                name,
                format!("{}x{}", m.width, m.height),
                if m.is_primary {
                    String::from("yes")
                } else {
                    String::from("no")
                },
                m.adapter.clone(),
            ]
        })
        .collect();

    print_table(["Index", "Name", "Resolution", "Primary", "Adapter"], &rows);
    Ok(())
}

fn cmd_vdd_status() -> Result<(), Error> {
    match vdd::query_status() {
        vdd::VddDriverStatus::Ready {
            version_minor,
            accessible,
            open_error,
        } => {
            println!("Parsec VDD ({}) status: INSTALLED & RUNNING", vdd::VDD_HARDWARE_ID);
            if let Some(v) = version_minor {
                println!("  Driver minor version : 0.{v}");
            }
            println!("  Handle accessible    : {}", if accessible { "yes (current user)" } else { "no" });
            if let Some(err) = open_error {
                println!("  Open handle error    : {err}");
            }
        }
        vdd::VddDriverStatus::NotInstalled => {
            println!("Parsec VDD ({}) status: NOT INSTALLED", vdd::VDD_HARDWARE_ID);
            println!("  Install driver from drivers\\parsec-vdd\\parsec-vdd-0.45.0.0.exe (requires Administrator).");
        }
        vdd::VddDriverStatus::Disabled => {
            println!("Parsec VDD ({}) status: DISABLED", vdd::VDD_HARDWARE_ID);
        }
        vdd::VddDriverStatus::RestartRequired => {
            println!("Parsec VDD ({}) status: RESTART REQUIRED", vdd::VDD_HARDWARE_ID);
        }
        vdd::VddDriverStatus::DriverError(code) => {
            println!("Parsec VDD ({}) status: DRIVER ERROR (problem code {code})", vdd::VDD_HARDWARE_ID);
        }
        vdd::VddDriverStatus::Unknown(msg) => {
            println!("Parsec VDD ({}) status: UNKNOWN ({msg})", vdd::VDD_HARDWARE_ID);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_send(
    target: &str,
    mode: MirrorMode,
    port_override: Option<u16>,
    pin_arg: Option<String>,
    mut options: MirrorOptions,
    vdd_width: u32,
    vdd_height: u32,
    timeout: u64,
    duration: Option<u64>,
) -> Result<(), Error> {
    let device = resolve_target(target, port_override, timeout).await?;

    // Drop guard ensures the virtual display is always removed when cmd_send exits.
    let _vdd_guard = match mode {
        MirrorMode::Duplicate => None,
        MirrorMode::Extend => {
            println!("Creating virtual 2nd monitor via Parsec VDD ({vdd_width}x{vdd_height}@60Hz)...");
            let session = vdd::VddSession::create(vdd_width, vdd_height, 60)?;
            println!(
                "Virtual monitor ready: {} (DXGI index {}, VDD index {})",
                session.device_name,
                session.dxgi_monitor_index,
                session.vdd_index()
            );
            options.monitor = session.dxgi_monitor_index;
            Some(session)
        }
    };

    let name = device.display_name().to_owned();
    let ip = pick_ip_str(&device);
    println!("Connecting to \"{name}\" ({ip}:{})...", device.port);

    let mut store = PairingStore::load()?;
    let ask = move || async move {
        if let Some(pin) = pin_arg {
            return Ok(pin);
        }
        tokio::task::spawn_blocking(ask_pin_interactive)
            .await
            .map_err(|e| Error::protocol(e.to_string()))?
    };

    let mut session = Session::connect(&device, &mut store, ask).await?;
    let stream = match session.start_mirror(options).await {
        Ok(stream) => stream,
        Err(e) => {
            let _ = session.close().await;
            return Err(e);
        }
    };

    let (width, height) = stream.video_size().unwrap_or((0, 0));
    println!(
        "Mirroring monitor {} to \"{name}\" ({width}x{height} @ {} fps, audio={}). Press Ctrl+C to stop.",
        options.monitor, options.fps, options.audio
    );

    if let Some(secs) = duration {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => println!("Stopping mirror (Ctrl+C)..."),
            _ = tokio::time::sleep(Duration::from_secs(secs)) => println!("Stopping mirror after {secs}s..."),
            () = stream.closed() => report_stream_closed(&name, stream.failure()),
        }
    } else {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => println!("Stopping mirror (Ctrl+C)..."),
            () = stream.closed() => report_stream_closed(&name, stream.failure()),
        }
    }

    let stopped = stream.stop().await;
    let closed = session.close().await;
    stopped.and(closed)
}

fn report_stream_closed(name: &str, failure: Option<String>) {
    match failure {
        Some(reason) => eprintln!("Mirroring stopped: {reason}"),
        None => eprintln!("\"{name}\" stopped responding; mirroring stopped."),
    }
}

async fn resolve_target(
    query: &str,
    port_override: Option<u16>,
    timeout: u64,
) -> Result<DiscoveredDevice, Error> {
    let devices = rustplay_tx::discover(Duration::from_secs(timeout.max(1))).await?;
    match find_device(&devices, query) {
        Lookup::Found(found) => {
            let mut device = found.clone();
            if let Some(p) = port_override {
                device.port = p;
            }
            Ok(device)
        }
        Lookup::Ambiguous(matches) => {
            eprintln!("Multiple AirPlay devices match \"{query}\":");
            for d in matches {
                eprintln!("  - {} ({}:{})", d.display_name(), pick_ip_str(d), d.port);
            }
            Err(Error::protocol("ambiguous target device"))
        }
        Lookup::Missing => {
            if let Ok(ip) = query.trim().parse::<IpAddr>() {
                let port = port_override.unwrap_or(7000);
                tracing::info!(
                    "Target {ip} not found via mDNS; connecting directly to {ip}:{port}"
                );
                return Ok(DiscoveredDevice {
                    instance: ip.to_string(),
                    service_type: String::from(rustplay_core::AIRPLAY_SERVICE),
                    host: ip.to_string(),
                    addrs: vec![ip],
                    port,
                    txt: HashMap::new(),
                });
            }
            if devices.is_empty() {
                eprintln!("No AirPlay devices found on the local network.");
            } else {
                eprintln!("Target \"{query}\" not found. Available devices:");
                for d in &devices {
                    eprintln!("  - {} ({}:{})", d.display_name(), pick_ip_str(d), d.port);
                }
            }
            Err(Error::protocol(format!("target device \"{query}\" not found")))
        }
    }
}

fn pick_ip_str(device: &DiscoveredDevice) -> String {
    device
        .addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or(device.addrs.first())
        .map_or_else(|| String::from("-"), ToString::to_string)
}

fn hex_digits(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_hexdigit)
        .collect::<String>()
        .to_ascii_uppercase()
}

fn device_hex_id(device: &DiscoveredDevice) -> String {
    let raw = device
        .device_id()
        .or_else(|| device.instance.split_once('@').map(|(mac, _)| mac))
        .unwrap_or_default();
    hex_digits(raw)
}

enum Lookup<'a> {
    Found(&'a DiscoveredDevice),
    Ambiguous(Vec<&'a DiscoveredDevice>),
    Missing,
}

type Matcher<'a> = Box<dyn Fn(&DiscoveredDevice) -> bool + 'a>;

fn find_device<'a>(devices: &'a [DiscoveredDevice], query: &str) -> Lookup<'a> {
    let query = query.trim();
    let mut stages: Vec<Matcher<'_>> = Vec::new();
    if let Ok(ip) = query.parse::<IpAddr>() {
        stages.push(Box::new(move |d| d.addrs.contains(&ip)));
    }
    let id = hex_digits(query);
    let looks_like_id =
        id.len() == 12 && query.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '-');
    if looks_like_id {
        stages.push(Box::new(move |d| device_hex_id(d) == id));
    }
    let lower = query.to_lowercase();
    stages.push(Box::new({
        let lower = lower.clone();
        move |d| d.display_name().to_lowercase() == lower
    }));
    stages.push(Box::new(move |d| {
        !lower.is_empty() && d.display_name().to_lowercase().contains(&lower)
    }));

    for stage in stages {
        let mut hits: Vec<&DiscoveredDevice> = devices.iter().filter(|d| stage(d)).collect();
        match hits.len() {
            0 => {}
            1 => return Lookup::Found(hits.remove(0)),
            _ => return Lookup::Ambiguous(hits),
        }
    }
    Lookup::Missing
}

fn ask_pin_interactive() -> Result<String, Error> {
    print!("Enter PIN shown on receiver: ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let pin = line.trim().to_owned();
    if pin.is_empty() {
        return Err(Error::Pairing(String::from("no PIN entered")));
    }
    Ok(pin)
}

fn print_table<const N: usize>(headers: [&str; N], rows: &[[String; N]]) {
    let mut widths = headers.map(|h| h.chars().count());
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let print_row = |cells: [&str; N]| {
        let line: Vec<String> = cells
            .iter()
            .zip(widths)
            .map(|(c, w)| format!("{c:<w$}"))
            .collect();
        println!("{}", line.join("  ").trim_end());
    };
    print_row(headers);
    let sep: [String; N] = widths.map(|w| "-".repeat(w));
    print_row(std::array::from_fn(|i| sep[i].as_str()));
    for row in rows {
        print_row(std::array::from_fn(|i| row[i].as_str()));
    }
}
