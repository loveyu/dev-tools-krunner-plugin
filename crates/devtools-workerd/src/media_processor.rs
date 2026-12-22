use std::collections::HashSet;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use tao::event_loop::EventLoopProxy;
use wait_timeout::ChildExt;

use crate::media_parser::{parse_tesseract_tsv, parse_zbar_output, BarcodeResult, OcrResult};
use crate::platform;
use crate::UserEvent;

const PROCESS_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const TIMEOUT_READER_GRACE: Duration = Duration::from_millis(500);
const MAX_OCR_LANGUAGES: usize = 8;
const MAX_QUEUE_DEPTH: usize = 8;
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_ENCODED_IMAGE_BYTES: usize = (MAX_IMAGE_BYTES * 4 / 3) + 4;
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const ALLOWED_MIME_TYPES: [&str; 6] = [
    "image/png",
    "image/jpeg",
    "image/bmp",
    "image/tiff",
    "image/webp",
    "image/gif",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaCapabilities {
    pub ocr: OcrCapability,
    pub barcode: BarcodeCapability,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrCapability {
    pub available: bool,
    pub version: Option<String>,
    pub languages: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BarcodeCapability {
    pub available: bool,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaOperation {
    Ocr,
    Barcode,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaOptions {
    pub language: Option<String>,
    pub page_segmentation_mode: Option<u8>,
    pub minimum_confidence: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaProcessingResult {
    request_id: String,
    result: Option<serde_json::Value>,
    error: Option<String>,
}

impl MediaProcessingResult {
    pub fn error(request_id: String, error: impl Into<String>) -> Self {
        Self {
            request_id,
            result: None,
            error: Some(error.into()),
        }
    }

    fn success(request_id: String, result: impl Serialize) -> Result<Self, String> {
        Ok(Self {
            request_id,
            result: Some(
                serde_json::to_value(result)
                    .map_err(|error| format!("failed to serialize media result: {error}"))?,
            ),
            error: None,
        })
    }
}

struct MediaJob {
    request_id: String,
    operation: MediaOperation,
    image_base64: String,
    mime_type: String,
    options: MediaOptions,
}

/// 串行执行外部识别程序，避免多张大图同时抢占桌面资源。
pub struct MediaProcessor {
    capabilities: MediaCapabilities,
    sender: SyncSender<MediaJob>,
}

impl MediaProcessor {
    pub fn start(proxy: EventLoopProxy<UserEvent>) -> Self {
        let capabilities = detect_capabilities();
        let worker_capabilities = capabilities.clone();
        let (sender, receiver) = mpsc::sync_channel::<MediaJob>(MAX_QUEUE_DEPTH);
        thread::Builder::new()
            .name("media-processor".to_owned())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    let request_id = job.request_id.clone();
                    let result = process_job(job, &worker_capabilities)
                        .and_then(|value| MediaProcessingResult::success(request_id.clone(), value))
                        .unwrap_or_else(|error| MediaProcessingResult::error(request_id, error));
                    let _ = proxy.send_event(UserEvent::MediaProcessingFinished(result));
                }
            })
            .expect("media processor thread should start");

        Self {
            capabilities,
            sender,
        }
    }

    pub fn capabilities(&self) -> &MediaCapabilities {
        &self.capabilities
    }

    pub fn submit(
        &self,
        request_id: String,
        operation: MediaOperation,
        image_base64: String,
        mime_type: String,
        options: MediaOptions,
    ) -> Result<(), String> {
        if request_id.trim().is_empty() {
            return Err("media processing request id is empty".to_owned());
        }
        if !ALLOWED_MIME_TYPES.contains(&mime_type.as_str()) {
            return Err(format!("unsupported image type: {mime_type}"));
        }
        if image_base64.len() > MAX_ENCODED_IMAGE_BYTES {
            return Err(format!(
                "encoded image is too large (maximum {MAX_IMAGE_BYTES} decoded bytes)"
            ));
        }
        self.sender
            .try_send(MediaJob {
                request_id,
                operation,
                image_base64,
                mime_type,
                options,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => "media processor queue is busy".to_owned(),
                TrySendError::Disconnected(_) => "media processor is unavailable".to_owned(),
            })
    }
}

fn process_job(
    job: MediaJob,
    capabilities: &MediaCapabilities,
) -> Result<serde_json::Value, String> {
    let bytes = decode_image(&job.image_base64)?;
    match job.operation {
        MediaOperation::Ocr => {
            if !capabilities.ocr.available {
                return Err("Tesseract OCR is not available".to_owned());
            }
            let result = run_ocr(&bytes, &job.options, &capabilities.ocr.languages)?;
            serde_json::to_value(result)
                .map_err(|error| format!("failed to serialize OCR result: {error}"))
        }
        MediaOperation::Barcode => {
            if !capabilities.barcode.available {
                return Err("ZBar barcode reader is not available".to_owned());
            }
            let result = run_barcode(&bytes, &job.mime_type)?;
            serde_json::to_value(result)
                .map_err(|error| format!("failed to serialize barcode result: {error}"))
        }
    }
}

fn decode_image(encoded: &str) -> Result<Vec<u8>, String> {
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|error| format!("invalid base64 image: {error}"))?;
    if bytes.is_empty() {
        return Err("image is empty".to_owned());
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "image is too large: {} bytes (maximum {MAX_IMAGE_BYTES})",
            bytes.len()
        ));
    }
    Ok(bytes)
}

fn detect_capabilities() -> MediaCapabilities {
    let tesseract_version = command_version("tesseract", &["--version"]);
    let languages = if tesseract_version.is_some() {
        detect_tesseract_languages()
    } else {
        Vec::new()
    };
    let zbar_version = command_version("zbarimg", &["--version"]);
    MediaCapabilities {
        ocr: OcrCapability {
            available: tesseract_version.is_some() && !languages.is_empty(),
            version: tesseract_version,
            languages,
        },
        barcode: BarcodeCapability {
            available: zbar_version.is_some(),
            version: zbar_version,
        },
    }
}

fn run_probe_command(program: &str, arguments: &[&str]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    platform::configure_isolated_command(&mut command);
    let mut child = command.spawn().ok()?;
    // 先起 reader 线程并发排水，再 wait_timeout，避免 Windows 4 KiB 管道写满引发假超时死锁。
    let stdout_rx = child.stdout.take().map(|pipe| {
        let (tx, rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.take(64 * 1024).read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
        rx
    });
    let stderr_rx = child.stderr.take().map(|pipe| {
        let (tx, rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.take(64 * 1024).read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
        rx
    });
    let status = match child.wait_timeout(PROBE_TIMEOUT).ok()? {
        Some(status) => status,
        None => {
            platform::terminate_child_process(&mut child);
            return None;
        }
    };
    if !status.success() {
        return None;
    }
    let stdout = stdout_rx
        .and_then(|rx| rx.recv_timeout(TIMEOUT_READER_GRACE).ok())
        .unwrap_or_default();
    let stderr = stderr_rx
        .and_then(|rx| rx.recv_timeout(TIMEOUT_READER_GRACE).ok())
        .unwrap_or_default();
    Some((stdout, stderr))
}

fn command_version(program: &str, arguments: &[&str]) -> Option<String> {
    let (stdout, stderr) = run_probe_command(program, arguments)?;
    let text = if stdout.is_empty() {
        String::from_utf8(stderr).ok()?
    } else {
        String::from_utf8(stdout).ok()?
    };
    text.lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

fn detect_tesseract_languages() -> Vec<String> {
    let mut languages: Vec<String> = run_probe_command("tesseract", &["--list-langs"])
        .and_then(|(stdout, _)| String::from_utf8(stdout).ok())
        .map(|text| {
            text.lines()
                .skip(1)
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    languages.sort_unstable();
    languages
}

fn run_ocr(
    image: &[u8],
    options: &MediaOptions,
    available_languages: &[String],
) -> Result<OcrResult, String> {
    let language = validate_languages(
        options.language.as_deref().unwrap_or("eng"),
        available_languages,
    )?;
    let page_segmentation_mode = options.page_segmentation_mode.unwrap_or(3);
    if ![3, 4, 6, 11, 12, 13].contains(&page_segmentation_mode) {
        return Err(format!(
            "unsupported Tesseract page segmentation mode: {page_segmentation_mode}"
        ));
    }
    let minimum_confidence = options.minimum_confidence.unwrap_or(0.0);
    if !(0.0..=100.0).contains(&minimum_confidence) {
        return Err("minimum OCR confidence must be between 0 and 100".to_owned());
    }
    let psm = page_segmentation_mode.to_string();
    let output = run_with_stdin(
        "tesseract",
        &["stdin", "stdout", "-l", &language, "--psm", &psm, "tsv"],
        image,
    )?;
    parse_tesseract_tsv(&output, minimum_confidence)
}

fn validate_languages(language: &str, available_languages: &[String]) -> Result<String, String> {
    let available: HashSet<&str> = available_languages.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for item in language.split('+') {
        if item.is_empty() || !available.contains(item) {
            return Err(format!(
                "unsupported Tesseract language selection: {language}"
            ));
        }
        if seen.insert(item) {
            normalized.push(item);
        }
    }
    if normalized.is_empty() || normalized.len() > MAX_OCR_LANGUAGES {
        return Err(format!(
            "unsupported Tesseract language selection: {language}"
        ));
    }
    Ok(normalized.join("+"))
}

fn extension_for_barcode_mime(mime_type: &str) -> &'static str {
    match mime_type {
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/webp" => ".webp",
        "image/bmp" => ".bmp",
        "image/tiff" => ".tiff",
        "image/gif" => ".gif",
        _ => ".img",
    }
}

fn run_barcode(image: &[u8], mime_type: &str) -> Result<BarcodeResult, String> {
    let mut file = tempfile::Builder::new()
        .suffix(extension_for_barcode_mime(mime_type))
        .tempfile()
        .map_err(|error| format!("failed to create temporary image: {error}"))?;
    file.write_all(image)
        .map_err(|error| format!("failed to write temporary image: {error}"))?;
    // 写入完成后立刻关闭父进程写句柄，防止 Windows 共享锁冲突并保留自动清理路径。
    let temp_path = file.into_temp_path();
    let mut command = Command::new("zbarimg");
    command
        .args(["--quiet", "--xml", "--"])
        .arg(temp_path.as_os_str())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    platform::configure_isolated_command(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to start ZBar: {error}"))?;
    let (status, stdout, stderr) = collect_child_output(&mut child, PROCESS_TIMEOUT)?;
    if !status.success() && status.code() != Some(4) {
        return Err(format!(
            "ZBar failed: {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    parse_zbar_output(&stdout)
}

fn run_with_stdin(program: &str, arguments: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    platform::configure_isolated_command(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to start {program}: {error}"))?;
    let mut stdin = child.stdin.take().ok_or("failed to open process stdin")?;
    let input = input.to_vec();
    let writer = thread::spawn(move || stdin.write_all(&input));
    let collected = collect_child_output(&mut child, PROCESS_TIMEOUT);
    let write_outcome = writer.join();
    let (status, stdout, stderr) = collected?;
    // 先报告子进程自身的失败原因：子进程因坏图/坏参数提前退出时，stdin 写入端
    // 必然收到 Broken pipe——那是症状不是病因，真实原因在 stderr 里。
    if !status.success() {
        return Err(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    write_outcome
        .map_err(|_| "media process stdin writer panicked".to_owned())?
        .map_err(|error| format!("failed to write media process stdin: {error}"))?;
    Ok(stdout)
}

fn collect_child_output(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>), String> {
    let stdout = child.stdout.take().ok_or("failed to open process stdout")?;
    let stderr = child.stderr.take().ok_or("failed to open process stderr")?;
    let stdout_rx = spawn_limited_reader(stdout);
    let stderr_rx = spawn_limited_reader(stderr);
    let status = match child
        .wait_timeout(timeout)
        .map_err(|error| format!("failed to wait for media process: {error}"))?
    {
        Some(status) => status,
        None => {
            platform::terminate_child_process(child);
            // 仅做有界等待，防止孤儿孙进程持管道写端拖死串行媒体处理线程。
            for receiver in [stdout_rx, stderr_rx] {
                if let Ok(Err(error)) = receiver.recv_timeout(TIMEOUT_READER_GRACE) {
                    return Err(error);
                }
            }
            return Err("media processing timed out after 30 seconds".to_owned());
        }
    };
    let stdout = stdout_rx
        .recv()
        .map_err(|_| "media process stdout reader stopped".to_owned())??;
    let stderr = stderr_rx
        .recv()
        .map_err(|_| "media process stderr reader stopped".to_owned())??;
    Ok((status, stdout, stderr))
}

fn spawn_limited_reader(
    reader: impl Read + Send + 'static,
) -> mpsc::Receiver<Result<Vec<u8>, String>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = sender.send(read_limited(reader));
    });
    receiver
}

fn read_limited(mut reader: impl Read) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    reader
        .by_ref()
        .take((MAX_OUTPUT_BYTES + 1) as u64)
        .read_to_end(&mut output)
        .map_err(|error| format!("failed to read media process output: {error}"))?;
    if output.len() > MAX_OUTPUT_BYTES {
        return Err(format!(
            "media process output exceeds {MAX_OUTPUT_BYTES} bytes"
        ));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_parser::DetectedCode;

    #[test]
    fn rejects_unavailable_language_combinations() {
        let available = vec!["chi_sim".to_owned(), "eng".to_owned()];
        assert_eq!(
            validate_languages("eng+chi_sim+eng", &available).expect("重复语言应去重"),
            "eng+chi_sim"
        );
        assert!(validate_languages("eng+deu", &available).is_err());
        assert!(validate_languages("eng+", &available).is_err());
    }

    #[test]
    fn rejects_oversized_or_empty_images() {
        assert!(decode_image("").is_err());
        let oversized = vec![0_u8; MAX_IMAGE_BYTES + 1];
        assert!(decode_image(&STANDARD.encode(oversized)).is_err());
    }

    #[test]
    fn recognizes_generated_ocr_image_when_system_tools_are_available() {
        if command_version("tesseract", &["--version"]).is_none() {
            return;
        }
        let Some(image) = render_test_label() else {
            return;
        };
        let languages = detect_tesseract_languages();
        if !languages.iter().any(|language| language == "eng") {
            return;
        }
        let result = run_ocr(
            &image,
            &MediaOptions {
                language: Some("eng".to_owned()),
                page_segmentation_mode: Some(6),
                minimum_confidence: Some(0.0),
            },
            &languages,
        )
        .expect("生成的测试图片应可识别");

        assert!(result.full_text.contains("DEVTOOLS"));
        assert!(result.full_text.contains("2026"));
    }

    #[test]
    fn recognizes_generated_qr_code_when_system_tools_are_available() {
        if command_version("zbarimg", &["--version"]).is_none()
            || command_version("qrencode", &["--version"]).is_none()
        {
            return;
        }
        let output = Command::new("qrencode")
            .args(["-o", "-", "https://example.com/devtools"])
            .output()
            .expect("应可启动 qrencode");
        assert!(output.status.success());
        let result = run_barcode(&output.stdout, "image/png").expect("生成的二维码应可识别");

        assert_eq!(
            result.codes,
            vec![DetectedCode {
                code_type: "QR-Code".to_owned(),
                data: "https://example.com/devtools".to_owned(),
            }]
        );
    }

    fn render_test_label() -> Option<Vec<u8>> {
        let program = ["magick", "convert"]
            .into_iter()
            .find(|candidate| command_version(candidate, &["-version"]).is_some())?;
        let output = Command::new(program)
            .args([
                "-size",
                "900x160",
                "xc:white",
                "-font",
                "DejaVu-Sans",
                "-pointsize",
                "64",
                "-fill",
                "black",
                "-gravity",
                "center",
                "-annotate",
                "+0+0",
                "DEVTOOLS 2026",
                "png:-",
            ])
            .output()
            .ok()?;
        output.status.success().then_some(output.stdout)
    }
}
