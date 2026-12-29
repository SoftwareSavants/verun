//! Shared audio file/buffer decoding into 16 kHz mono `f32` PCM for Whisper.
//!
//! Used by both the iOS companion voice endpoint (`companion::dispatch`) and the
//! MCP `verun_transcribe_audio` tool (`mcp`).

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Max decoded samples for companion mobile voice clips (5 minutes at 16 kHz).
pub const MAX_COMPANION_DECODED_SAMPLES: usize = 16_000 * 60 * 5;

/// Max decoded samples for local audio files transcribed via MCP (60 minutes at 16 kHz).
pub const MAX_MCP_DECODED_SAMPLES: usize = 16_000 * 60 * 60;

/// Wall-clock timeout for companion `afconvert` transcoding.
#[cfg(target_os = "macos")]
const COMPANION_AFCONVERT_TIMEOUT: Duration = Duration::from_secs(15);

/// Wall-clock timeout for transcoding larger local audio files via MCP.
const MCP_DECODE_TIMEOUT: Duration = Duration::from_secs(120);

/// Parse a 16-bit PCM RIFF/WAVE buffer into 16 kHz mono `f32` samples in `[-1.0, 1.0]`,
/// enforcing `max_samples` on the decoded output length.
pub fn decode_wav_to_16k_f32_with_limit(wav: &[u8], max_samples: usize) -> Result<Vec<f32>, String> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err("invalid_wav_header".to_string());
    }
    let mut pos = 12usize;
    let mut channels: u16 = 1;
    let mut sample_rate: u32 = 16_000;
    let mut bits_per_sample: u16 = 16;
    let mut audio_format: u16 = 1;
    let mut pcm_data: Option<&[u8]> = None;

    while pos + 8 <= wav.len() {
        let id = &wav[pos..pos + 4];
        let size = u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]])
            as usize;
        pos += 8;
        let Some(end) = pos.checked_add(size) else {
            break;
        };
        if end > wav.len() {
            break;
        }
        if id == b"fmt " && size >= 16 {
            audio_format = u16::from_le_bytes([wav[pos], wav[pos + 1]]);
            channels = u16::from_le_bytes([wav[pos + 2], wav[pos + 3]]);
            sample_rate =
                u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]);
            bits_per_sample = u16::from_le_bytes([wav[pos + 14], wav[pos + 15]]);
            // macOS afconvert writes WAVE_FORMAT_EXTENSIBLE (0xFFFE / 65534)
            // with the underlying PCM format tag (0x0001) at SubFormat offset 24..26.
            if audio_format == 0xFFFE && size >= 40 {
                audio_format = u16::from_le_bytes([wav[pos + 24], wav[pos + 25]]);
            }
        } else if id == b"data" {
            pcm_data = Some(&wav[pos..end]);
            break;
        }
        // Chunks are word-aligned (padded to even byte count).
        let Some(next) = end.checked_add(size % 2) else {
            break;
        };
        pos = next;
    }

    let raw = pcm_data.ok_or_else(|| "wav_missing_data_chunk".to_string())?;
    if audio_format != 1 || bits_per_sample != 16 {
        return Err(format!(
            "unsupported_wav_format: fmt={audio_format} bits={bits_per_sample}"
        ));
    }
    if !(1..=8).contains(&channels) {
        return Err(format!("invalid_wav_channels: {channels}"));
    }
    if !(8_000..=192_000).contains(&sample_rate) {
        return Err(format!("invalid_wav_sample_rate: {sample_rate}"));
    }

    let frame_bytes = (channels as usize) * 2;
    let frame_count = raw.len() / frame_bytes;
    let ratio = (sample_rate as f64) / 16_000.0;
    let expected_out = ((frame_count as f64) / ratio).ceil() as usize;
    if expected_out > max_samples {
        return Err("audio_too_long".to_string());
    }

    let mut mono = Vec::with_capacity(frame_count);
    for f in 0..frame_count {
        let mut acc = 0.0f32;
        for c in 0..(channels as usize) {
            let off = f * frame_bytes + c * 2;
            let s = i16::from_le_bytes([raw[off], raw[off + 1]]);
            acc += (s as f32) / 32768.0;
        }
        mono.push(acc / (channels as f32));
    }

    if sample_rate == 16_000 || mono.is_empty() {
        return Ok(mono);
    }

    // Linear resample to 16 kHz for Whisper.
    let out_len = ((mono.len() as f64) / ratio)
        .round()
        .clamp(1.0, max_samples as f64) as usize;
    let mut resampled = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = (i as f64) * ratio;
        let idx = (src.floor() as usize).min(mono.len() - 1);
        let next = (idx + 1).min(mono.len() - 1);
        let frac = (src - src.floor()) as f32;
        resampled.push(mono[idx] * (1.0 - frac) + mono[next] * frac);
    }
    Ok(resampled)
}

/// Companion default wrapper enforcing `MAX_COMPANION_DECODED_SAMPLES` (5 min).
pub fn decode_wav_to_16k_f32(wav: &[u8]) -> Result<Vec<f32>, String> {
    decode_wav_to_16k_f32_with_limit(wav, MAX_COMPANION_DECODED_SAMPLES)
}

fn ext_for_audio_mime(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" | "audio/aac" => "m4a",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/flac" => "flac",
        "audio/ogg" => "ogg",
        "audio/webm" => "webm",
        _ => "bin",
    }
}

/// Decode an in-memory audio buffer (companion voice upload) into 16 kHz mono f32 samples.
pub async fn decode_audio_bytes_to_16k_f32(bytes: &[u8], mime_type: &str) -> Result<Vec<f32>, String> {
    if mime_type.contains("wav") || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF") {
        let owned = bytes.to_vec();
        return tokio::task::spawn_blocking(move || decode_wav_to_16k_f32(&owned))
            .await
            .map_err(|e| format!("wav_decode_join: {e}"))?;
    }

    #[cfg(target_os = "macos")]
    {
        let ext = ext_for_audio_mime(mime_type);
        let id = uuid::Uuid::new_v4();
        let in_path = std::env::temp_dir().join(format!("verun-voice-in-{id}.{ext}"));
        let out_path = std::env::temp_dir().join(format!("verun-voice-out-{id}.wav"));
        tokio::fs::write(&in_path, bytes)
            .await
            .map_err(|e| format!("audio_tmp_write: {e}"))?;
        let res = transcode_with_afconvert(
            &in_path,
            &out_path,
            COMPANION_AFCONVERT_TIMEOUT,
            MAX_COMPANION_DECODED_SAMPLES,
        )
        .await;
        let _ = tokio::fs::remove_file(&in_path).await;
        res
    }

    #[cfg(not(target_os = "macos"))]
    {
        Err(format!("unsupported_audio_mime: {mime_type}"))
    }
}

/// Resolve a caller-provided audio file path:
/// - rejects empty/whitespace strings
/// - expands a leading `~/` using `$HOME`
/// - joins relative paths against `base_dir` (e.g. the caller task's worktree) when provided
pub fn resolve_audio_path(raw: &str, base_dir: Option<&Path>) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Audio path must not be empty.".to_string());
    }
    let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            PathBuf::from(home).join(rest)
        } else {
            PathBuf::from(trimmed)
        }
    } else {
        PathBuf::from(trimmed)
    };
    if expanded.is_relative() {
        if let Some(base) = base_dir {
            return Ok(base.join(expanded));
        }
    }
    Ok(expanded)
}

/// Decode a local audio (or video-with-audio) file on disk into 16 kHz mono `f32`
/// samples suitable for Whisper.
///
/// Decoding order:
/// 1. Direct 16-bit PCM WAV decode when the file has a RIFF/WAVE header.
/// 2. macOS `/usr/bin/afconvert` (WAV, M4A, MP3, AAC, MP4, MOV, CAF, AIFF, FLAC, ...).
/// 3. `ffmpeg` fallback when installed (OGG, OPUS, WebM, MKV, ...).
pub async fn decode_audio_file_to_16k_f32(path: &Path) -> Result<Vec<f32>, String> {
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|e| format!("Audio file not found '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("Path '{}' is not a regular file.", path.display()));
    }
    if meta.len() == 0 {
        return Err(format!("Audio file '{}' is empty.", path.display()));
    }

    // Fast path: sniff RIFF/WAVE header and decode 16-bit PCM directly without spawning a subprocess.
    // Cap direct read to prevent OOM on huge multi-GB files.
    const MAX_DIRECT_WAV_BYTES: u64 = (MAX_MCP_DECODED_SAMPLES as u64) * 16 + 65_536;
    if meta.len() >= 44 && meta.len() <= MAX_DIRECT_WAV_BYTES {
        use tokio::io::AsyncReadExt as _;
        let mut header = [0u8; 12];
        if let Ok(mut f) = tokio::fs::File::open(path).await {
            if f.read_exact(&mut header).await.is_ok()
                && &header[0..4] == b"RIFF"
                && &header[8..12] == b"WAVE"
            {
                let bytes = tokio::fs::read(path)
                    .await
                    .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
                let direct = tokio::task::spawn_blocking(move || {
                    decode_wav_to_16k_f32_with_limit(&bytes, MAX_MCP_DECODED_SAMPLES)
                })
                .await
                .map_err(|e| format!("wav_decode_join: {e}"))?;
                match direct {
                    Ok(samples) => return Ok(samples),
                    Err(e) if e == "audio_too_long" => {
                        return Err("Audio exceeds maximum supported duration (60 minutes).".into());
                    }
                    // Other WAV encodings (e.g. 24-bit PCM, 32-bit float, mu-law): fall through to transcoder.
                    Err(_) => {}
                }
            }
        }
    }

    let id = uuid::Uuid::new_v4();
    let out_path = std::env::temp_dir().join(format!("verun-mcp-audio-{id}.wav"));

    #[cfg(target_os = "macos")]
    let afconvert_err = match transcode_with_afconvert(
        path,
        &out_path,
        MCP_DECODE_TIMEOUT,
        MAX_MCP_DECODED_SAMPLES,
    )
    .await
    {
        Ok(samples) => return Ok(samples),
        Err(e) if e == "audio_too_long" => {
            return Err("Audio exceeds maximum supported duration (60 minutes).".into());
        }
        Err(e) => Some(e),
    };

    #[cfg(not(target_os = "macos"))]
    let afconvert_err: Option<String> = None;

    // Fallback to ffmpeg (supports .ogg, .opus, .webm, .mkv, video files, etc.).
    match transcode_with_ffmpeg(path, &out_path, MCP_DECODE_TIMEOUT, MAX_MCP_DECODED_SAMPLES).await {
        Ok(samples) => Ok(samples),
        Err(e) if e == "audio_too_long" => {
            Err("Audio exceeds maximum supported duration (60 minutes).".into())
        }
        Err(ffmpeg_err) => {
            if let Some(af_err) = afconvert_err {
                Err(format!(
                    "Could not decode '{}'. afconvert failed ({af_err}); ffmpeg fallback failed ({ffmpeg_err}).",
                    path.display()
                ))
            } else {
                Err(format!(
                    "Could not decode '{}': {ffmpeg_err}",
                    path.display()
                ))
            }
        }
    }
}

#[cfg(target_os = "macos")]
async fn transcode_with_afconvert(
    in_path: &Path,
    out_path: &Path,
    timeout: Duration,
    max_samples: usize,
) -> Result<Vec<f32>, String> {
    let mut cmd = tokio::process::Command::new("/usr/bin/afconvert");
    cmd.arg("-f")
        .arg("WAVE")
        .arg("-d")
        .arg("LEI16@16000")
        .arg("-c")
        .arg("1")
        .arg(in_path)
        .arg(out_path)
        .kill_on_drop(true);
    let status_res = tokio::time::timeout(timeout, cmd.output()).await;
    let status = match status_res {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            let _ = tokio::fs::remove_file(out_path).await;
            return Err(format!("afconvert_spawn: {e}"));
        }
        Err(_) => {
            let _ = tokio::fs::remove_file(out_path).await;
            return Err("afconvert_timeout".to_string());
        }
    };
    if !status.status.success() {
        let _ = tokio::fs::remove_file(out_path).await;
        return Err(format!(
            "afconvert_failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    read_and_decode_temp_wav(out_path, max_samples).await
}

fn find_ffmpeg_binary() -> Option<PathBuf> {
    for candidate in [
        "/opt/homebrew/bin/ffmpeg",
        "/usr/local/bin/ffmpeg",
        "/usr/bin/ffmpeg",
    ] {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    // Fall back to PATH lookup.
    Some(PathBuf::from("ffmpeg"))
}

async fn transcode_with_ffmpeg(
    in_path: &Path,
    out_path: &Path,
    timeout: Duration,
    max_samples: usize,
) -> Result<Vec<f32>, String> {
    let Some(ffmpeg) = find_ffmpeg_binary() else {
        return Err("ffmpeg_not_found".to_string());
    };
    let mut cmd = tokio::process::Command::new(&ffmpeg);
    cmd.arg("-v")
        .arg("error")
        .arg("-y")
        .arg("-i")
        .arg(in_path)
        .arg("-vn")
        .arg("-ac")
        .arg("1")
        .arg("-ar")
        .arg("16000")
        .arg("-f")
        .arg("wav")
        .arg("-acodec")
        .arg("pcm_s16le")
        .arg(out_path)
        .kill_on_drop(true);
    let status_res = tokio::time::timeout(timeout, cmd.output()).await;
    let status = match status_res {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            let _ = tokio::fs::remove_file(out_path).await;
            return Err(format!("ffmpeg_unavailable: {e}"));
        }
        Err(_) => {
            let _ = tokio::fs::remove_file(out_path).await;
            return Err("ffmpeg_timeout".to_string());
        }
    };
    if !status.status.success() {
        let _ = tokio::fs::remove_file(out_path).await;
        return Err(format!(
            "ffmpeg_failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    read_and_decode_temp_wav(out_path, max_samples).await
}

async fn read_and_decode_temp_wav(out_path: &Path, max_samples: usize) -> Result<Vec<f32>, String> {
    let max_wav_bytes = (max_samples * 2 + 4096) as u64;
    let out_len = tokio::fs::metadata(out_path)
        .await
        .map(|m| m.len())
        .unwrap_or(u64::MAX);
    if out_len > max_wav_bytes {
        let _ = tokio::fs::remove_file(out_path).await;
        return Err("audio_too_long".to_string());
    }
    let wav_bytes = tokio::fs::read(out_path)
        .await
        .map_err(|e| format!("temp_wav_read: {e}"))?;
    let _ = tokio::fs::remove_file(out_path).await;
    tokio::task::spawn_blocking(move || decode_wav_to_16k_f32_with_limit(&wav_bytes, max_samples))
        .await
        .map_err(|e| format!("wav_decode_join: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pcm16_wav(sample_rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
        let data_bytes = (samples.len() * 2) as u32;
        let byte_rate = sample_rate * (channels as u32) * 2;
        let block_align = channels * 2;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for s in samples {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        buf
    }

    #[test]
    fn resolve_audio_path_handles_relative_absolute_and_blank() {
        assert!(resolve_audio_path("   ", None).is_err());

        let base = Path::new("/tmp/worktree");
        assert_eq!(
            resolve_audio_path("clips/note.m4a", Some(base)).unwrap(),
            PathBuf::from("/tmp/worktree/clips/note.m4a")
        );
        assert_eq!(
            resolve_audio_path("/abs/audio.wav", Some(base)).unwrap(),
            PathBuf::from("/abs/audio.wav")
        );
    }

    #[tokio::test]
    async fn decode_audio_file_decodes_pcm16_wav_and_rejects_missing() {
        let dir = tempfile::tempdir().unwrap();
        let wav_path = dir.path().join("clip.wav");
        let wav = make_pcm16_wav(16_000, 1, &[0, 16384, -16384, 0]);
        std::fs::write(&wav_path, wav).unwrap();

        let samples = decode_audio_file_to_16k_f32(&wav_path).await.unwrap();
        assert_eq!(samples.len(), 4);
        assert!((samples[1] - 0.5).abs() < 0.001);
        assert!((samples[2] + 0.5).abs() < 0.001);

        let err = decode_audio_file_to_16k_f32(&dir.path().join("nope.wav"))
            .await
            .unwrap_err();
        assert!(err.contains("not found"), "got: {err}");

        let dir_err = decode_audio_file_to_16k_f32(dir.path()).await.unwrap_err();
        assert!(dir_err.contains("not a regular file"), "got: {dir_err}");
    }
}
