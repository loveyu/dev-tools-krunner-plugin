use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::platform;

const HISTORY_FILE: &str = "quick-input-history.jsonl";
pub const MAX_LOADED_HISTORY: usize = 500;
/// 追加后超过该行数就把文件重写为最近 MAX_LOADED_HISTORY 条，防止无限增长。
const COMPACTION_THRESHOLD: usize = MAX_LOADED_HISTORY * 4;
/// 单条历史记录最大字节数，避免误粘巨型正文撑爆历史文件。
const MAX_RECORD_BYTES: usize = 64 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryRecord {
    timestamp_ms: u128,
    text: String,
}

/// 快速输入历史以一条记录一行的 JSONL 文件保存。
pub struct HistoryStore {
    path: PathBuf,
}

impl HistoryStore {
    pub fn from_environment() -> io::Result<Self> {
        Ok(Self {
            path: platform::data_root_from_environment()?
                .join("devtools")
                .join(HISTORY_FILE),
        })
    }

    #[cfg(test)]
    fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn append(&self, text: &str) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let stored_text = truncate_utf8(text, MAX_RECORD_BYTES);
        let record = HistoryRecord {
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            text: stored_text.to_owned(),
        };
        let mut file = open_private_append(&self.path)?;
        serde_json::to_writer(&mut file, &record)?;
        writeln!(file)?;
        drop(file);
        self.compact_if_needed()
    }

    /// 追加后超过阈值时把文件重写为最近 MAX_LOADED_HISTORY 条。
    /// 先以零解析开销统计行数，仅达到阈值时才按字节容错解码并压实；
    /// 两次只读扫描均置于独立作用域，确保在 `fs::rename` 覆盖前彻底关闭所有文件句柄（Windows 必需）。
    fn compact_if_needed(&self) -> io::Result<()> {
        let total_lines = {
            let Ok(file) = File::open(&self.path) else {
                return Ok(());
            };
            let mut reader = BufReader::new(file);
            let mut raw_line = Vec::new();
            let mut count = 0usize;
            loop {
                raw_line.clear();
                let bytes = reader.read_until(b'\n', &mut raw_line)?;
                if bytes == 0 {
                    break;
                }
                count += 1;
                if count >= COMPACTION_THRESHOLD {
                    break;
                }
            }
            count
        };
        if total_lines < COMPACTION_THRESHOLD {
            return Ok(());
        }

        let valid_lines = {
            let file = File::open(&self.path)?;
            let mut reader = BufReader::new(file);
            let mut raw_line = Vec::new();
            let mut lines = Vec::new();
            loop {
                raw_line.clear();
                let bytes = reader.read_until(b'\n', &mut raw_line)?;
                if bytes == 0 {
                    break;
                }
                if let Ok(text) = std::str::from_utf8(&raw_line) {
                    let trimmed = text.trim_end_matches(&['\r', '\n'][..]);
                    if serde_json::from_str::<HistoryRecord>(trimmed).is_ok() {
                        lines.push(trimmed.to_owned());
                    }
                }
            }
            lines
        };
        let start = valid_lines.len().saturating_sub(MAX_LOADED_HISTORY);
        let retained = &valid_lines[start..];
        let temp_path = self.path.with_extension("tmp");
        let write_result = (|| -> io::Result<()> {
            let file = create_private_file(&temp_path)?;
            let mut writer = io::BufWriter::new(file);
            for line in retained {
                writeln!(writer, "{line}")?;
            }
            writer.flush()?;
            let inner = writer.into_inner()?;
            inner.sync_all()?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(error);
        }
        if let Err(error) = fs::rename(&temp_path, &self.path) {
            let _ = fs::remove_file(&temp_path);
            return Err(error);
        }
        Ok(())
    }

    pub fn load(&self) -> Vec<String> {
        let Ok(file) = File::open(&self.path) else {
            return Vec::new();
        };
        let mut reader = BufReader::new(file);
        let mut raw_line = Vec::new();
        let mut values = Vec::new();
        loop {
            raw_line.clear();
            match reader.read_until(b'\n', &mut raw_line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    // 跳过非 UTF-8 损坏行继续向后读取，不截断后续有效历史记录。
                    if let Ok(line) = std::str::from_utf8(&raw_line) {
                        if let Ok(record) = serde_json::from_str::<HistoryRecord>(line.trim()) {
                            values.push(record.text);
                        }
                    }
                }
            }
        }
        if values.len() > MAX_LOADED_HISTORY {
            values.drain(..values.len() - MAX_LOADED_HISTORY);
        }
        values
    }

    #[cfg(test)]
    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn open_private_append(path: &std::path::Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn create_private_file(path: &std::path::Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn appends_and_loads_jsonl_history_while_ignoring_invalid_and_non_utf8_lines() {
        let directory = tempdir().expect("应创建临时目录");
        let store = HistoryStore::new(directory.path().join(HISTORY_FILE));
        store.append("hello").expect("应写入第一条记录");
        let mut file = OpenOptions::new()
            .append(true)
            .open(store.path())
            .expect("应打开历史文件");
        writeln!(file, "not-json").expect("应写入无效测试行");
        file.write_all(&[0xff, 0xfe, b'\n'])
            .expect("应写入非 UTF-8 损坏行");
        drop(file);
        store.append("世界\n第二行").expect("应写入多行记录");

        assert_eq!(store.load(), vec!["hello", "世界\n第二行"]);
        let contents = fs::read(store.path()).expect("应读取历史文件");
        assert!(String::from_utf8_lossy(&contents).contains("timestampMs"));
    }

    #[test]
    fn missing_history_is_empty() {
        let directory = tempdir().expect("应创建临时目录");
        assert!(HistoryStore::new(directory.path().join("missing.jsonl"))
            .load()
            .is_empty());
    }

    #[test]
    fn history_loader_keeps_the_most_recent_records() {
        let directory = tempdir().expect("应创建临时目录");
        let store = HistoryStore::new(directory.path().join(HISTORY_FILE));
        for index in 0..=MAX_LOADED_HISTORY {
            store.append(&index.to_string()).expect("应写入历史记录");
        }
        let values = store.load();
        assert_eq!(values.len(), MAX_LOADED_HISTORY);
        assert_eq!(values.first().map(String::as_str), Some("1"));
    }

    #[test]
    fn history_is_compacted_even_with_corrupted_bytes() {
        let directory = tempdir().expect("应创建临时目录");
        let store = HistoryStore::new(directory.path().join(HISTORY_FILE));
        for index in 0..COMPACTION_THRESHOLD - 2 {
            store.append(&index.to_string()).expect("应写入历史记录");
        }
        let mut file = OpenOptions::new()
            .append(true)
            .open(store.path())
            .expect("应打开历史文件");
        file.write_all(&[0xff, 0xfe, b'\n'])
            .expect("应写入非 UTF-8 损坏行");
        drop(file);
        store.append("latest").expect("应容错写入并压实自愈");

        let values = store.load();
        assert_eq!(values.len(), MAX_LOADED_HISTORY);
        assert_eq!(values.last().map(String::as_str), Some("latest"));
        // 压实后文件应恢复为合法 UTF-8。
        assert!(fs::read_to_string(store.path()).is_ok());
    }
}
