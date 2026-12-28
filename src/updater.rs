use std::fs;
use std::os::windows::process::CommandExt;
use std::process::Command;

use sha2::{Digest, Sha256};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const DEFAULT_SETUP_URL: &str = "https://github.com/NisuSchnisuu/airplay_connector/releases/latest/download/EduTools-Assistent-Setup.exe";
pub const DEFAULT_CHECKSUMS_URL: &str = "https://github.com/NisuSchnisuu/airplay_connector/releases/latest/download/SHA256SUMS.txt";

pub fn download_and_launch_update(custom_url: Option<&str>) -> Result<(), String> {
    let setup_url = custom_url
        .filter(|u| u.starts_with("https://"))
        .unwrap_or(DEFAULT_SETUP_URL);

    let temp_dir = std::env::temp_dir();
    let setup_path = temp_dir.join("EduTools-Assistent-Setup.exe");
    let sums_path = temp_dir.join("EduTools-Assistent-SHA256SUMS.txt");

    // 1. Download Setup.exe via built-in curl.exe (silent, follows GitHub redirects)
    let dl_status = Command::new("curl.exe")
        .args([
            "-fSL",
            "--connect-timeout",
            "10",
            "--max-time",
            "90",
            "-o",
            &setup_path.to_string_lossy(),
            setup_url,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("curl.exe konnte nicht gestartet werden: {e}"))?;

    if !dl_status.success() {
        return Err(String::from(
            "Update-Download (EduTools-Assistent-Setup.exe) fehlgeschlagen.",
        ));
    }

    // 2. Basic integrity check: size > 500 KB and valid PE ("MZ") header
    let bytes =
        fs::read(&setup_path).map_err(|e| format!("Setup-Datei nicht lesbar: {e}"))?;
    if bytes.len() < 500_000 || !bytes.starts_with(b"MZ") {
        return Err(String::from(
            "Heruntergeladene Setup-Datei ist ungültig oder beschädigt.",
        ));
    }

    // 3. Optional SHA-256 verification against SHA256SUMS.txt if published alongside release
    let sums_ok = Command::new("curl.exe")
        .args([
            "-fSL",
            "--connect-timeout",
            "5",
            "--max-time",
            "15",
            "-o",
            &sums_path.to_string_lossy(),
            DEFAULT_CHECKSUMS_URL,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success());

    if sums_ok {
        if let Ok(sums_text) = fs::read_to_string(&sums_path) {
            if let Some(expected_hash) = find_expected_sha256(&sums_text, "EduTools-Assistent-Setup.exe") {
                let actual = sha256_hex(&bytes);
                if !actual.eq_ignore_ascii_case(&expected_hash) {
                    return Err(format!(
                        "SHA-256-Prüfsumme stimmt nicht überein (erwartet {expected_hash}, erhalten {actual})."
                    ));
                }
            }
        }
    }

    // 4. Launch Inno Setup completely silently (0 terminal, 0 prompts, auto-restarts app in tray)
    Command::new(&setup_path)
        .args([
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/CLOSEAPPLICATIONS",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Silent-Installer konnte nicht gestartet werden: {e}"))?;

    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn find_expected_sha256(content: &str, filename: &str) -> Option<String> {
    let target = filename.to_lowercase();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 2 && parts[1].trim_start_matches('*').to_lowercase().ends_with(&target) {
            let hash = parts[0].trim();
            if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(hash.to_owned());
            }
        }
    }
    None
}
