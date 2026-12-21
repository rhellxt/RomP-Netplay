//! On-demand FFmpeg installer for Windows GPU H.264 Netplay encoding.
//!
//! Keeps the Windows `.zip` lightweight (~31 MB) while allowing Windows Hosts without FFmpeg
//! to download `ffmpeg.exe` in one click into RomP's `tools/` folder and immediately enable
//! GPU encoding (`NVENC` / `AMF` / `QSV` / `MediaFoundation`) without restarting.

use std::io::Write;
use std::path::{Path, PathBuf};

const WINDOWS_FFMPEG_ZIP_URL: &str =
    "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";

/// Registers RomP's previously downloaded `tools/ffmpeg.exe` (if present) at startup.
pub fn init_downloaded_ffmpeg() {
    let exe = crate::paths::ffmpeg_exe();
    if exe.is_file() {
        romp_netplay::set_ffmpeg_path(Some(exe));
    }
}

/// Returns `true` on Windows when FFmpeg is not available anywhere (neither in RomP's `tools/`
/// folder, beside `romp.exe`, nor on `PATH`), so the Host UI can offer a 1-click download.
pub fn can_offer_download() -> bool {
    cfg!(windows) && !romp_netplay::is_ffmpeg_available()
}

/// Downloads the official Gyan.FFmpeg essentials zip, extracts `bin/ffmpeg.exe` into RomP's
/// `tools/` directory, registers it with `romp-netplay`, and re-probes GPU encoders.
pub async fn download_windows_ffmpeg(
    http: reqwest::Client,
) -> Result<romp_netplay::EncoderInfo, String> {
    let dest = crate::paths::ffmpeg_exe();
    let dir = dest
        .parent()
        .ok_or_else(|| "Invalid tools directory".to_string())?
        .to_path_buf();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("Could not create tools folder: {e}"))?;

    let mut resp = http
        .get(WINDOWS_FFMPEG_ZIP_URL)
        .send()
        .await
        .map_err(|e| format!("Could not reach FFmpeg download server: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "FFmpeg download failed (HTTP {})",
            resp.status().as_u16()
        ));
    }

    let tmp_zip = dir.join("ffmpeg-download.zip.part");
    let mut file = std::fs::File::create(&tmp_zip)
        .map_err(|e| format!("Could not create temporary download file: {e}"))?;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Error while downloading FFmpeg: {e}"))?
    {
        file.write_all(&chunk)
            .map_err(|e| format!("Could not write FFmpeg archive: {e}"))?;
    }
    drop(file);

    let dest_clone = dest.clone();
    let tmp_clone = tmp_zip.clone();
    let extract_res =
        tokio::task::spawn_blocking(move || extract_ffmpeg_from_zip(&tmp_clone, &dest_clone))
            .await
            .map_err(|e| format!("Extraction task failed: {e}"))?;
    let _ = std::fs::remove_file(&tmp_zip);
    extract_res?;

    romp_netplay::set_ffmpeg_path(Some(dest));
    let info = tokio::task::spawn_blocking(romp_netplay::refresh_video_encoder)
        .await
        .map_err(|e| format!("Encoder probe failed: {e}"))?;
    Ok(info)
}

fn extract_ffmpeg_from_zip(zip_path: &Path, dest: &Path) -> Result<(), String> {
    let file =
        std::fs::File::open(zip_path).map_err(|e| format!("Could not open FFmpeg zip: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Invalid FFmpeg zip archive: {e}"))?;

    let mut found = false;
    let tmp_exe: PathBuf = dest.with_extension("exe.part");
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Could not read zip entry: {e}"))?;
        let Ok(raw_name) = entry.name() else {
            continue;
        };
        let name = raw_name.replace('\\', "/");
        if name.ends_with("/bin/ffmpeg.exe") || name == "ffmpeg.exe" {
            let mut out = std::fs::File::create(&tmp_exe)
                .map_err(|e| format!("Could not create ffmpeg.exe: {e}"))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|e| format!("Could not extract ffmpeg.exe: {e}"))?;
            found = true;
        } else if name.ends_with("/LICENSE") || name == "LICENSE" {
            if let Some(dir) = dest.parent() {
                if let Ok(mut out) = std::fs::File::create(dir.join("ffmpeg-LICENSE.txt")) {
                    let _ = std::io::copy(&mut entry, &mut out);
                }
            }
        }
    }

    if !found {
        let _ = std::fs::remove_file(&tmp_exe);
        return Err("ffmpeg.exe was not found inside the downloaded archive".to_string());
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&tmp_exe, dest)
        .map_err(|e| format!("Could not finalize ffmpeg.exe installation: {e}"))?;
    Ok(())
}
