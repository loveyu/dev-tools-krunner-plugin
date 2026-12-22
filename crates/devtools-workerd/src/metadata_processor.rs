use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use devtools_core::MetadataBackend;
use serde::Serialize;
use tao::event_loop::EventLoopProxy;
use wait_timeout::ChildExt;

use crate::platform;
use crate::UserEvent;

const PROCESS_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const TIMEOUT_READER_GRACE: Duration = Duration::from_millis(500);
const MAX_QUEUE_DEPTH: usize = 8;
/// 子进程输出上限，与其余处理器统一为 8 MiB。
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_ENCODED_IMAGE_BYTES: usize = (MAX_IMAGE_BYTES * 4 / 3) + 4;
/// 路径入口的文件大小上限：元数据解析只读文件头，正常媒体远小于此，
/// 仅用于拦截误选磁盘映像等极端文件拖垮进程内解析。
const MAX_PATH_FILE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataCapabilities {
    pub builtin_version: &'static str,
    pub external_available: bool,
    pub external_version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataProcessingResult {
    request_id: String,
    result: Option<MetadataDocument>,
    error: Option<String>,
    /// 用户主动取消（如关闭文件选择框）；前端据此静默收场而不是报错。
    cancelled: bool,
}

impl MetadataProcessingResult {
    pub fn error(request_id: String, error: impl Into<String>) -> Self {
        Self {
            request_id,
            result: None,
            error: Some(error.into()),
            cancelled: false,
        }
    }

    pub fn cancelled(request_id: String) -> Self {
        Self {
            request_id,
            result: None,
            error: None,
            cancelled: true,
        }
    }

    fn success(request_id: String, result: MetadataDocument) -> Self {
        Self {
            request_id,
            result: Some(result),
            error: None,
            cancelled: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataDocument {
    file_name: String,
    backend: MetadataBackend,
    fields: Vec<MetadataField>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataField {
    group: String,
    name: String,
    value: String,
}

struct MetadataJob {
    request_id: String,
    source: MetadataSource,
    backend: MetadataBackend,
}

enum MetadataSource {
    Path(PathBuf),
    Image {
        image_base64: String,
        mime_type: String,
    },
}

/// 在专用串行线程读取文件元数据，避免大媒体文件阻塞桌面事件循环。
pub struct MetadataProcessor {
    capabilities: MetadataCapabilities,
    sender: SyncSender<MetadataJob>,
}

impl MetadataProcessor {
    pub fn start(proxy: EventLoopProxy<UserEvent>) -> Self {
        let capabilities = detect_capabilities();
        let worker_capabilities = capabilities.clone();
        let (sender, receiver) = mpsc::sync_channel::<MetadataJob>(MAX_QUEUE_DEPTH);
        thread::Builder::new()
            .name("metadata-processor".to_owned())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    let request_id = job.request_id.clone();
                    // 隔离解析器（如 revelo 遇畸形文件）潜在 panic，防止线程死亡导致前端永久挂起。
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        process_job(job, &worker_capabilities)
                    }))
                    .unwrap_or_else(|_| Err("metadata parser panicked unexpectedly".to_owned()));
                    let result = outcome
                        .map(|document| {
                            MetadataProcessingResult::success(request_id.clone(), document)
                        })
                        .unwrap_or_else(|error| MetadataProcessingResult::error(request_id, error));
                    let _ = proxy.send_event(UserEvent::MetadataProcessingFinished(result));
                }
            })
            .expect("metadata processor thread should start");
        Self {
            capabilities,
            sender,
        }
    }

    pub fn capabilities(&self) -> &MetadataCapabilities {
        &self.capabilities
    }

    pub fn submit(
        &self,
        request_id: String,
        path: PathBuf,
        backend: MetadataBackend,
    ) -> Result<(), String> {
        if request_id.trim().is_empty() {
            return Err("metadata request id is empty".to_owned());
        }
        // 文件属性检查（is_file / metadata）下移到后台线程，避免慢速网络挂载阻塞主 UI 事件循环。
        self.sender
            .try_send(MetadataJob {
                request_id,
                source: MetadataSource::Path(path),
                backend,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => "metadata processor queue is busy".to_owned(),
                TrySendError::Disconnected(_) => "metadata processor is unavailable".to_owned(),
            })
    }

    pub fn submit_image(
        &self,
        request_id: String,
        image_base64: String,
        mime_type: String,
        backend: MetadataBackend,
    ) -> Result<(), String> {
        if request_id.trim().is_empty() {
            return Err("metadata request id is empty".to_owned());
        }
        if image_base64.len() > MAX_ENCODED_IMAGE_BYTES {
            return Err(format!(
                "encoded image exceeds {MAX_IMAGE_BYTES} decoded bytes"
            ));
        }
        let _ = extension_for_mime(&mime_type)?;
        // Base64 解码（最大 13.3 MiB）移入后台线程，避免阻塞主事件循环。
        self.sender
            .try_send(MetadataJob {
                request_id,
                source: MetadataSource::Image {
                    image_base64,
                    mime_type,
                },
                backend,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => "metadata processor queue is busy".to_owned(),
                TrySendError::Disconnected(_) => "metadata processor is unavailable".to_owned(),
            })
    }
}

fn detect_capabilities() -> MetadataCapabilities {
    let external_version = probe_exiftool_version();
    MetadataCapabilities {
        builtin_version: "revelo 0.5.5",
        external_available: external_version.is_some(),
        external_version,
    }
}

fn probe_exiftool_version() -> Option<String> {
    let mut command = Command::new("exiftool");
    command
        .arg("-ver")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    platform::configure_isolated_command(&mut command);
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(256).read_to_end(&mut buf);
        let _ = tx.send(buf);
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
    let stdout = rx.recv_timeout(TIMEOUT_READER_GRACE).ok()?;
    let version = String::from_utf8(stdout).ok()?;
    let version = version.trim();
    (!version.is_empty()).then(|| version.to_owned())
}

fn process_job(
    job: MetadataJob,
    capabilities: &MetadataCapabilities,
) -> Result<MetadataDocument, String> {
    let (file_name, fields) = match (&job.source, job.backend) {
        (MetadataSource::Path(path), MetadataBackend::Builtin) => {
            validate_regular_file(path)?;
            (display_name(path), read_builtin(path)?)
        }
        (
            MetadataSource::Image {
                image_base64,
                mime_type,
            },
            MetadataBackend::Builtin,
        ) => {
            let bytes = decode_clipboard_image(image_base64)?;
            (
                format!("clipboard.{}", extension_for_mime(mime_type)?),
                read_builtin_bytes(&bytes)?,
            )
        }
        (_, MetadataBackend::External) => {
            if !capabilities.external_available {
                return Err("ExifTool is not available; choose the built-in backend".to_owned());
            }
            match &job.source {
                MetadataSource::Path(path) => {
                    validate_regular_file(path)?;
                    (display_name(path), read_external(path, false)?)
                }
                MetadataSource::Image {
                    image_base64,
                    mime_type,
                } => {
                    let bytes = decode_clipboard_image(image_base64)?;
                    let suffix = format!(".{}", extension_for_mime(mime_type)?);
                    let mut file = tempfile::Builder::new()
                        .suffix(&suffix)
                        .tempfile()
                        .map_err(|error| format!("failed to create temporary image: {error}"))?;
                    std::io::Write::write_all(&mut file, &bytes)
                        .map_err(|error| format!("failed to write temporary image: {error}"))?;
                    let temp_path = file.into_temp_path();
                    (
                        format!("clipboard{}", suffix),
                        read_external(temp_path.as_ref(), true)?,
                    )
                }
            }
        }
    };
    if fields.is_empty() {
        return Err("no readable metadata was found in this file".to_owned());
    }
    Ok(MetadataDocument {
        file_name,
        backend: job.backend,
        fields,
    })
}

fn validate_regular_file(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err("selected metadata path is not a regular file".to_owned());
    }
    let file_size = path
        .metadata()
        .map_err(|error| format!("failed to read selected file metadata: {error}"))?
        .len();
    if file_size > MAX_PATH_FILE_BYTES {
        return Err(format!(
            "selected file is too large ({file_size} bytes; limit {MAX_PATH_FILE_BYTES})"
        ));
    }
    Ok(())
}

fn decode_clipboard_image(image_base64: &str) -> Result<Vec<u8>, String> {
    let bytes = STANDARD
        .decode(image_base64)
        .map_err(|error| format!("invalid base64 image: {error}"))?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!("image must contain 1 to {MAX_IMAGE_BYTES} bytes"));
    }
    Ok(bytes)
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn read_builtin(path: &Path) -> Result<Vec<MetadataField>, String> {
    let path = path
        .to_str()
        .ok_or("the built-in metadata backend requires a UTF-8 path")?;
    let metadata = revelo::Metadata::from_file(path)
        .ok_or("the built-in metadata backend does not recognize this file")?;
    Ok(fields_from_builtin(&metadata))
}

fn read_builtin_bytes(bytes: &[u8]) -> Result<Vec<MetadataField>, String> {
    let metadata = revelo::Metadata::from_bytes(bytes)
        .ok_or("the built-in metadata backend does not recognize this image")?;
    Ok(fields_from_builtin(&metadata))
}

fn fields_from_builtin(metadata: &revelo::Metadata) -> Vec<MetadataField> {
    let mut fields = Vec::new();
    append_fields(&mut fields, "General", metadata.general());
    append_fields(&mut fields, "Video", metadata.video());
    append_fields(&mut fields, "Audio", metadata.audio());
    append_fields(&mut fields, "Text", metadata.text());
    append_fields(&mut fields, "Image", metadata.image());
    append_fields(&mut fields, "EXIF", metadata.exif());
    append_fields(&mut fields, "IPTC", metadata.iptc());
    append_fields(&mut fields, "XMP", metadata.xmp());
    fields
}

fn extension_for_mime(mime_type: &str) -> Result<&'static str, String> {
    match mime_type {
        "image/png" => Ok("png"),
        "image/jpeg" => Ok("jpg"),
        "image/bmp" => Ok("bmp"),
        "image/tiff" => Ok("tiff"),
        "image/webp" => Ok("webp"),
        "image/gif" => Ok("gif"),
        _ => Err(format!("unsupported clipboard image type: {mime_type}")),
    }
}

fn append_fields<'a>(
    fields: &mut Vec<MetadataField>,
    group: &str,
    values: impl Iterator<Item = (&'a str, &'a str)>,
) {
    fields.extend(values.map(|(name, value)| MetadataField {
        group: group.to_owned(),
        name: name.to_owned(),
        value: value.to_owned(),
    }));
}

fn read_external(path: &Path, hide_source_file: bool) -> Result<Vec<MetadataField>, String> {
    let mut command = Command::new("exiftool");
    command
        .args(platform::exiftool_extra_args())
        .args(["-json", "-G1", "-s", "-api", "StructFormat=JSONQ", "--"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    platform::configure_isolated_command(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to start ExifTool: {error}"))?;
    let (status, stdout, stderr) = collect_output(&mut child)?;
    if !status.success() {
        return Err(format!(
            "ExifTool failed: {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    let mut fields = normalize_external_json(&stdout)?;
    if hide_source_file {
        // 剪贴板图片走临时文件时隐藏系统临时路径，避免泄露 /tmp 临时文件名。
        fields.retain(|field| {
            !(field.name == "SourceFile" || field.name == "Directory" || field.name == "FileName")
        });
    }
    Ok(fields)
}

fn collect_output(
    child: &mut std::process::Child,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>), String> {
    let stdout = child
        .stdout
        .take()
        .ok_or("failed to open ExifTool stdout")?;
    let stderr = child
        .stderr
        .take()
        .ok_or("failed to open ExifTool stderr")?;
    let stdout_rx = spawn_limited_reader(stdout);
    let stderr_rx = spawn_limited_reader(stderr);
    let status = match child
        .wait_timeout(PROCESS_TIMEOUT)
        .map_err(|error| format!("failed to wait for ExifTool: {error}"))?
    {
        Some(status) => status,
        None => {
            platform::terminate_child_process(child);
            // 仅做有界等待，防止 Windows exiftool.exe 派生 perl.exe 孙进程永久锁死工作线程。
            for receiver in [stdout_rx, stderr_rx] {
                if let Ok(Err(error)) = receiver.recv_timeout(TIMEOUT_READER_GRACE) {
                    return Err(error);
                }
            }
            return Err("ExifTool timed out after 30 seconds".to_owned());
        }
    };
    let stdout = stdout_rx
        .recv()
        .map_err(|_| "ExifTool stdout reader stopped".to_owned())??;
    let stderr = stderr_rx
        .recv()
        .map_err(|_| "ExifTool stderr reader stopped".to_owned())??;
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
        .map_err(|error| format!("failed to read ExifTool output: {error}"))?;
    if output.len() > MAX_OUTPUT_BYTES {
        return Err(format!("ExifTool output exceeds {MAX_OUTPUT_BYTES} bytes"));
    }
    Ok(output)
}

fn normalize_external_json(output: &[u8]) -> Result<Vec<MetadataField>, String> {
    let documents: Vec<serde_json::Map<String, serde_json::Value>> = serde_json::from_slice(output)
        .map_err(|error| format!("invalid ExifTool JSON: {error}"))?;
    let document = documents
        .into_iter()
        .next()
        .ok_or("ExifTool returned no result")?;
    let mut fields = document
        .into_iter()
        .map(|(key, value)| {
            let (group, name) = key.split_once(':').unwrap_or(("ExifTool", key.as_str()));
            MetadataField {
                group: group.to_owned(),
                name: name.to_owned(),
                value: json_value_to_string(value),
            }
        })
        .collect::<Vec<_>>();
    fields.sort_by(|left, right| {
        left.group
            .cmp(&right.group)
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(fields)
}

fn json_value_to_string(value: serde_json::Value) -> String {
    match value {
        serde_json::Value::String(value) => value,
        serde_json::Value::Null => "null".to_owned(),
        other => serde_json::to_string(&other).expect("JSON value serialization cannot fail"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_sorts_exiftool_groups() {
        let fields = normalize_external_json(
            br#"[{"File:FileName":"movie.mp4","QuickTime:Duration":1.25,"Composite:GPS":[1,2]}]"#,
        )
        .expect("ExifTool JSON 应可规范化");

        assert_eq!(
            fields,
            vec![
                MetadataField {
                    group: "Composite".to_owned(),
                    name: "GPS".to_owned(),
                    value: "[1,2]".to_owned(),
                },
                MetadataField {
                    group: "File".to_owned(),
                    name: "FileName".to_owned(),
                    value: "movie.mp4".to_owned(),
                },
                MetadataField {
                    group: "QuickTime".to_owned(),
                    name: "Duration".to_owned(),
                    value: "1.25".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn reports_builtin_and_external_capabilities() {
        let capabilities = detect_capabilities();
        assert_eq!(capabilities.builtin_version, "revelo 0.5.5");
        assert_eq!(
            capabilities.external_available,
            capabilities.external_version.is_some()
        );
    }

    #[test]
    fn validates_clipboard_image_mime_types() {
        assert_eq!(extension_for_mime("image/jpeg"), Ok("jpg"));
        assert!(extension_for_mime("video/mp4").is_err());
    }

    #[test]
    fn reads_a_video_path_with_both_backends_when_tools_are_available() {
        if Command::new("ffmpeg").arg("-version").output().is_err()
            || Command::new("exiftool").arg("-ver").output().is_err()
        {
            return;
        }
        let directory = tempfile::tempdir().expect("应可创建临时目录");
        let video = directory.path().join("sample.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=32x24:d=0.1",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ])
            .arg(&video)
            .status()
            .expect("应可启动 ffmpeg");
        assert!(status.success());

        let builtin = read_builtin(&video).expect("内置后端应读取 MP4 路径");
        assert!(builtin.iter().any(|field| field.group == "Video"));
        let external = read_external(&video, false).expect("外部 ExifTool 应读取 MP4 路径");
        assert!(external.iter().any(|field| field.group == "QuickTime"));
    }
}
