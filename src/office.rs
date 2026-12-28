use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use base64::Engine;
use serde::Serialize;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::core::PCWSTR;

use crate::config::AppConfig;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OfficeStatus {
    pub word_found: bool,
    pub powerpoint_found: bool,
    pub powerpoint_path: String,
}

pub fn detect_office() -> OfficeStatus {
    let word_path = find_office_exe("WINWORD.EXE");
    let ppt_path = find_office_exe("POWERPNT.EXE");
    OfficeStatus {
        word_found: word_path.is_some(),
        powerpoint_found: ppt_path.is_some(),
        powerpoint_path: ppt_path.unwrap_or_default(),
    }
}

fn find_office_exe(exe_name: &str) -> Option<String> {
    let reg_subkeys = [
        (
            HKEY_LOCAL_MACHINE,
            format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe_name}"),
        ),
        (
            HKEY_LOCAL_MACHINE,
            format!(r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths\{exe_name}"),
        ),
        (
            HKEY_CURRENT_USER,
            format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe_name}"),
        ),
    ];

    for (root, subkey) in &reg_subkeys {
        if let Some(val) = reg_read_default_string(*root, subkey) {
            let trimmed = val.trim().trim_matches('"');
            if !trimmed.is_empty() && Path::new(trimmed).exists() {
                return Some(trimmed.to_owned());
            }
        }
    }

    let pf = std::env::var("ProgramFiles").unwrap_or_default();
    let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_default();
    let candidates = [
        format!(r"{pf}\Microsoft Office\root\Office16\{exe_name}"),
        format!(r"{pf86}\Microsoft Office\root\Office16\{exe_name}"),
        format!(r"{pf}\Microsoft Office\Office16\{exe_name}"),
        format!(r"{pf86}\Microsoft Office\Office16\{exe_name}"),
        format!(r"{pf}\Microsoft Office\Office15\{exe_name}"),
        format!(r"{pf86}\Microsoft Office\Office15\{exe_name}"),
    ];
    for c in candidates {
        if !c.is_empty() && Path::new(&c).exists() {
            return Some(c);
        }
    }
    None
}

fn reg_read_default_string(root: HKEY, subkey: &str) -> Option<String> {
    unsafe {
        let mut hkey = HKEY::default();
        let sub_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        if RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey)
            != ERROR_SUCCESS
        {
            return None;
        }
        let mut size = 0u32;
        let ok = RegQueryValueExW(hkey, PCWSTR::null(), None, None, None, Some(&mut size))
            == ERROR_SUCCESS;
        if !ok || size < 2 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let ok2 = RegQueryValueExW(
            hkey,
            PCWSTR::null(),
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        ) == ERROR_SUCCESS;
        let _ = RegCloseKey(hkey);
        if !ok2 {
            return None;
        }
        let wide: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        Some(String::from_utf16_lossy(&wide[..end]))
    }
}

pub fn decode_filename_b64(b64: Option<&str>, fallback: &str) -> String {
    let raw = b64
        .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s.trim()).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback.to_owned());
    sanitize_filename(&raw, fallback)
}

fn sanitize_filename(name: &str, fallback: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(fallback);
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            other => other,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn decks_dir() -> Result<PathBuf, String> {
    let dir = AppConfig::data_dir().join("decks");
    fs::create_dir_all(&dir).map_err(|e| format!("Ordner decks/ konnte nicht erstellt werden: {e}"))?;
    Ok(dir)
}

fn cache_dir() -> Result<PathBuf, String> {
    let dir = AppConfig::data_dir().join("cache");
    fs::create_dir_all(&dir).map_err(|e| format!("Ordner cache/ konnte nicht erstellt werden: {e}"))?;
    Ok(dir)
}

fn deck_file_path(deck_id: &str, filename: &str) -> Result<PathBuf, String> {
    let safe_id: String = deck_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let prefix = if safe_id.is_empty() {
        String::from("file")
    } else {
        safe_id
    };
    Ok(decks_dir()?.join(format!("{prefix}_{filename}")))
}

fn ps_escape(s: &str) -> String {
    s.replace('\'', "''")
}

fn run_hidden_powershell(script: &str) -> Result<String, String> {
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("PowerShell konnte nicht gestartet werden: {e}"))?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Err(if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("PowerShell beendet mit Code {:?}", output.status.code())
        })
    }
}

pub fn word_to_pdf(filename: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    if data.is_empty() {
        return Err(String::from("Keine Word-Daten erhalten."));
    }
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("docx");
    let cache = cache_dir()?;
    // Fixed scratch filenames overwritten in place (no file deletion needed).
    let in_path = cache.join(format!("last_word_input.{ext}"));
    let out_path = cache.join("last_word_output.pdf");

    fs::write(&in_path, data).map_err(|e| format!("Word-Datei konnte nicht gespeichert werden: {e}"))?;

    let in_esc = ps_escape(&in_path.to_string_lossy());
    let out_esc = ps_escape(&out_path.to_string_lossy());
    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$word = $null
$doc = $null
try {{
    $word = New-Object -ComObject Word.Application
    $word.Visible = $false
    $word.DisplayAlerts = 0
    $doc = $word.Documents.Open('{in_esc}', $false, $true, $false)
    $doc.ExportAsFixedFormat('{out_esc}', 17)
    $doc.Close($false)
    $doc = $null
    $word.Quit()
    $word = $null
}} catch {{
    try {{ if ($doc) {{ $doc.Close($false) }} }} catch {{}}
    try {{ if ($word) {{ $word.Quit() }} }} catch {{}}
    throw
}}
"#
    );

    run_hidden_powershell(&script)?;
    fs::read(&out_path).map_err(|e| format!("Exportiertes PDF konnte nicht gelesen werden: {e}"))
}

pub fn launch_ppt(
    deck_id: &str,
    filename: &str,
    data: &[u8],
    mode: &str,
    presenter_view: bool,
    use_local: bool,
) -> Result<String, String> {
    let path = deck_file_path(deck_id, filename)?;
    if use_local {
        if !path.exists() {
            return Err(String::from("Lokale PowerPoint-Datei nicht gefunden."));
        }
    } else {
        if data.is_empty() {
            return Err(String::from("Keine PowerPoint-Daten erhalten."));
        }
        fs::write(&path, data)
            .map_err(|e| format!("PowerPoint-Datei konnte nicht gespeichert werden: {e}"))?;
    }

    let path_str = path.to_string_lossy().to_string();
    let esc = ps_escape(&path_str);

    if mode == "edit" {
        let script = format!("Start-Process -FilePath '{esc}'");
        run_hidden_powershell(&script)?;
        return Ok(path_str);
    }

    let want_presenter = if presenter_view { "$true" } else { "$false" };
    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
foreach ($v in @('16.0', '15.0')) {{
    $opt = "HKCU:\Software\Microsoft\Office\$v\PowerPoint\Options"
    if (Test-Path $opt) {{
        Set-ItemProperty -Path $opt -Name 'UseMonMgr' -Value 1 -Type DWord -ErrorAction SilentlyContinue
        Remove-ItemProperty -Path $opt -Name 'DisplayMonitor' -ErrorAction SilentlyContinue
    }}
}}
$ppt = New-Object -ComObject PowerPoint.Application
$pres = $ppt.Presentations.Open('{esc}', -1, 0, 0)
$ss = $pres.SlideShowSettings
$ss.ShowType = 1
try {{ $ss.ShowPresenterView = if ({want_presenter}) {{ -1 }} else {{ 0 }} }} catch {{}}
try {{ $pres.Saved = -1 }} catch {{}}
[void]$ss.Run()
try {{ $pres.Saved = -1 }} catch {{}}
"#
    );

    run_hidden_powershell(&script)?;
    Ok(path_str)
}

pub fn create_ppt(deck_id: &str, filename: &str) -> Result<String, String> {
    let final_name = if filename.to_lowercase().ends_with(".pptx") {
        filename.to_owned()
    } else {
        format!("{filename}.pptx")
    };
    let path = deck_file_path(deck_id, &final_name)?;
    let path_str = path.to_string_lossy().to_string();
    let esc = ps_escape(&path_str);
    let title = ps_escape(
        Path::new(&final_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Neue Praesentation"),
    );

    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$ppt = New-Object -ComObject PowerPoint.Application
$ppt.Visible = -1
$pres = $ppt.Presentations.Add(-1)
try {{
    $slide = $pres.Slides.Add(1, 1)
    if ($slide.Shapes.HasTitle) {{
        $slide.Shapes.Title.TextFrame.TextRange.Text = '{title}'
    }}
}} catch {{}}
$pres.SaveAs('{esc}')
try {{ $pres.Saved = -1 }} catch {{}}
"#
    );

    run_hidden_powershell(&script)?;
    Ok(path_str)
}

pub fn open_file(
    deck_id: &str,
    filename: &str,
    data: &[u8],
    use_local: bool,
) -> Result<String, String> {
    let path = deck_file_path(deck_id, filename)?;
    if use_local {
        if !path.exists() {
            return Err(String::from("Lokale Datei nicht gefunden."));
        }
    } else {
        if data.is_empty() {
            return Err(String::from("Keine Dateidaten erhalten."));
        }
        fs::write(&path, data)
            .map_err(|e| format!("Datei konnte nicht gespeichert werden: {e}"))?;
    }

    let path_str = path.to_string_lossy().to_string();
    let esc = ps_escape(&path_str);
    run_hidden_powershell(&format!("Start-Process -FilePath '{esc}'"))?;
    Ok(path_str)
}
