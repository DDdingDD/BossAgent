//! 仅存储（不压缩）的 ZIP 写入器（M6 诊断包，ARCH §12.2）。诊断包主要是日志与 JSON，手写 store 格式
//! 零依赖、字节确定；不支持 Zip64、数据描述符与目录条目，单个文件与整体都限制在 4 GiB 内。
//!
//! 回读校验由单测用 dev-dependency `zip` 完成（解压方式必须是 Stored）。

use time::{OffsetDateTime, UtcOffset};

use crate::error::AppError;

const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
/// 版本 2.0：目录条目与长文件名；store 不需要 deflate。
const VERSION: u16 = 20;
/// 通用位标记 bit 11：文件名按 UTF-8 解释。
const UTF8_FLAG: u16 = 0x0800;
const MAX_BYTES: usize = u32::MAX as usize - 1024;

/// 每个条目的中央目录记录所需的中央目录字节数上限（文件名之外固定 46 字节）。
const CENTRAL_FIXED: usize = 46;

pub struct ZipWriter {
    out: Vec<u8>,
    central: Vec<u8>,
    entries: Vec<Entry>,
    dos_time: u16,
    dos_date: u16,
}

struct Entry {
    name: String,
    crc: u32,
    size: u32,
    offset: u32,
}

impl ZipWriter {
    /// `modified` 为全部条目的修改时间（DOS 时间精确到 2 秒，年份不早于 1980）。
    pub fn new(modified: OffsetDateTime) -> Self {
        let (dos_time, dos_date) = dos_datetime(modified);
        Self {
            out: Vec::new(),
            central: Vec::new(),
            entries: Vec::new(),
            dos_time,
            dos_date,
        }
    }

    /// 追加一个以 store 方式保存的文件。`name` 必须是相对路径（`/` 分隔，不含 `..`、盘符与控制字符）。
    pub fn add(&mut self, name: &str, data: &[u8]) -> Result<(), AppError> {
        validate_name(name)?;
        if data.len() > MAX_BYTES || self.out.len() + data.len() + CENTRAL_FIXED > MAX_BYTES {
            return Err(AppError::internal("诊断包超过 4 GiB 上限"));
        }
        if self.entries.len() >= u16::MAX as usize {
            return Err(AppError::internal("诊断包文件数超过 65535"));
        }
        let crc = crc32(data);
        let size = u32::try_from(data.len()).map_err(|_| AppError::internal("文件超过 4 GiB"))?;
        let offset = u32::try_from(self.out.len()).map_err(|_| AppError::internal("诊断包超过 4 GiB"))?;
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| AppError::internal("文件名过长"))?;

        // 本地文件头（30 字节 + 文件名）+ 数据
        push_u32(&mut self.out, LOCAL_HEADER_SIG);
        push_u16(&mut self.out, VERSION);
        push_u16(&mut self.out, UTF8_FLAG);
        push_u16(&mut self.out, 0); // 方法 0 = store
        push_u16(&mut self.out, self.dos_time);
        push_u16(&mut self.out, self.dos_date);
        push_u32(&mut self.out, crc);
        push_u32(&mut self.out, size);
        push_u32(&mut self.out, size);
        push_u16(&mut self.out, name_len);
        push_u16(&mut self.out, 0); // extra
        self.out.extend_from_slice(name_bytes);
        self.out.extend_from_slice(data);

        self.entries.push(Entry {
            name: name.to_owned(),
            crc,
            size,
            offset,
        });
        Ok(())
    }

    /// 写出中央目录与 EOCD，返回完整 ZIP 字节。
    pub fn finish(mut self) -> Vec<u8> {
        let central_offset = u32::try_from(self.out.len()).unwrap_or(u32::MAX);
        for entry in &self.entries {
            let name_len = u16::try_from(entry.name.len()).unwrap_or(u16::MAX);
            push_u32(&mut self.central, CENTRAL_DIR_SIG);
            push_u16(&mut self.central, VERSION); // version made by
            push_u16(&mut self.central, VERSION); // version needed
            push_u16(&mut self.central, UTF8_FLAG);
            push_u16(&mut self.central, 0);
            push_u16(&mut self.central, self.dos_time);
            push_u16(&mut self.central, self.dos_date);
            push_u32(&mut self.central, entry.crc);
            push_u32(&mut self.central, entry.size);
            push_u32(&mut self.central, entry.size);
            push_u16(&mut self.central, name_len);
            push_u16(&mut self.central, 0); // extra
            push_u16(&mut self.central, 0); // comment
            push_u16(&mut self.central, 0); // disk number start
            push_u16(&mut self.central, 0); // internal attributes
            push_u32(&mut self.central, 0); // external attributes
            push_u32(&mut self.central, entry.offset);
            self.central.extend_from_slice(entry.name.as_bytes());
        }
        let count = u16::try_from(self.entries.len()).unwrap_or(u16::MAX);
        let central_size = u32::try_from(self.central.len()).unwrap_or(u32::MAX);
        self.out.extend_from_slice(&self.central);
        // EOCD（22 字节，无注释）
        push_u32(&mut self.out, EOCD_SIG);
        push_u16(&mut self.out, 0);
        push_u16(&mut self.out, 0);
        push_u16(&mut self.out, count);
        push_u16(&mut self.out, count);
        push_u32(&mut self.out, central_size);
        push_u32(&mut self.out, central_offset);
        push_u16(&mut self.out, 0);
        self.out
    }
}

fn validate_name(name: &str) -> Result<(), AppError> {
    let invalid = || AppError::internal(format!("诊断包文件名非法：{name:?}"));
    if name.is_empty() || name.len() > 1024 || name.starts_with('/') || name.contains('\\') || name.contains(':') {
        return Err(invalid());
    }
    if name.chars().any(char::is_control) || name.split('/').any(|seg| seg.is_empty() || seg == ".." || seg == ".") {
        return Err(invalid());
    }
    Ok(())
}

/// DOS 日期时间：`((year-1980)<<9)|(month<<5)|day` 与 `(hour<<11)|(minute<<5)|(second/2)`。
fn dos_datetime(t: OffsetDateTime) -> (u16, u16) {
    let local = match UtcOffset::current_local_offset() {
        Ok(offset) => t.to_offset(offset),
        Err(_) => t,
    };
    let year = local.year().clamp(1980, 2107) - 1980;
    let date = ((year as u16) << 9) | ((local.month() as u16) << 5) | local.day() as u16;
    let time = ((local.hour() as u16) << 11) | ((local.minute() as u16) << 5) | (local.second() / 2) as u16;
    (time, date)
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// CRC-32（IEEE 802.3，反射多项式 `0xEDB88320`），查表实现。
fn crc32(data: &[u8]) -> u32 {
    static TABLE: [u32; 256] = build_table();
    let mut crc = u32::MAX;
    for &byte in data {
        crc = TABLE[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

const fn build_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 { (value >> 1) ^ 0xEDB8_8320 } else { value >> 1 };
            bit += 1;
        }
        table[i] = value;
        i += 1;
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read};

    fn modified() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_765_100_000).unwrap() // 2025-12-07T09:20:00Z
    }

    #[test]
    fn crc32_matches_reference() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"The quick brown fox jumps over the lazy dog"), 0x414F_A339);
    }

    #[test]
    fn round_trips_through_the_zip_reader() {
        let mut writer = ZipWriter::new(modified());
        writer.add("manifest.json", b"{\"files\":[]}").unwrap();
        writer.add("logs/app.2026-12-07.log", "第一行\nsecond line\n".as_bytes()).unwrap();
        writer.add("projects/p_1/logs/tasks/1.log", b"").unwrap();
        let bytes = writer.finish();

        let mut archive = zip::ZipArchive::new(Cursor::new(bytes.as_slice())).unwrap();
        assert_eq!(archive.len(), 3);
        let mut names = Vec::new();
        for index in 0..archive.len() {
            let mut file = archive.by_index(index).unwrap();
            assert_eq!(file.compression(), zip::CompressionMethod::Stored);
            names.push(file.name().to_owned());
            let mut content = String::new();
            file.read_to_string(&mut content).unwrap();
            match file.name() {
                "manifest.json" => assert_eq!(content, "{\"files\":[]}"),
                "logs/app.2026-12-07.log" => assert_eq!(content, "第一行\nsecond line\n"),
                "projects/p_1/logs/tasks/1.log" => assert_eq!(content, ""),
                other => panic!("unexpected entry {other}"),
            }
        }
        assert_eq!(names, ["manifest.json", "logs/app.2026-12-07.log", "projects/p_1/logs/tasks/1.log"]);
    }

    #[test]
    fn is_deterministic_for_the_same_input() {
        let build = || {
            let mut writer = ZipWriter::new(modified());
            writer.add("a.json", b"{\"a\":1}").unwrap();
            writer.add("b.json", b"{\"b\":2}").unwrap();
            writer.finish()
        };
        assert_eq!(build(), build());
    }

    #[test]
    fn rejects_unsafe_names() {
        let mut writer = ZipWriter::new(modified());
        for name in ["", "/abs.json", "a\\b.log", "C:/x.log", "../x.log", "a/../b.log", "a/./b.log", "a//b.log", "a\nb"] {
            assert!(writer.add(name, b"").is_err(), "{name:?}");
        }
        assert_eq!(writer.finish().len(), 22); // 只剩 EOCD
    }
}
