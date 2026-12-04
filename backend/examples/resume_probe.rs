//! 简历解析探针（M2 S1 技术验证，不入产品）：对本地样本跑一遍 `resumes::parser`，
//! 只在终端打印格式、字节 / 字符数、CJK 占比、乱码（U+FFFD）数量与开头 / 中段节选，不写任何文件。
//!
//! ```text
//! cargo run --manifest-path backend/Cargo.toml --example resume_probe -- resume/丁先生-架构师.pdf resume/resume.md
//! ```

use std::path::Path;
use std::time::Instant;

use bossagent_backend::resumes::parser::{self, ResumeFormat};

fn main() {
    let paths: Vec<String> = std::env::args().skip(1).collect();
    if paths.is_empty() {
        eprintln!("用法: resume_probe <简历文件>...");
        std::process::exit(2);
    }
    for path in &paths {
        probe(Path::new(path));
    }
}

fn probe(path: &Path) {
    println!("==== {} ====", path.display());
    let Some(format) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(ResumeFormat::from_filename)
    else {
        println!("不支持的扩展名，跳过");
        return;
    };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            println!("读取失败: {e}");
            return;
        }
    };
    let started = Instant::now();
    match parser::extract_text(format, &bytes) {
        Ok(parsed) => {
            let total = parsed.text.chars().count();
            let cjk = parsed.text.chars().filter(|c| is_cjk(*c)).count();
            let bad = parsed.text.chars().filter(|c| *c == '\u{FFFD}').count();
            let lines = parsed.text.lines().count();
            println!(
                "格式 {:?} | 字节 {} | 非空白字符 {} | needs_ocr {} | 耗时 {:?}",
                format,
                bytes.len(),
                parsed.chars,
                parsed.needs_ocr,
                started.elapsed()
            );
            println!(
                "总字符 {total} | CJK {cjk} ({:.1}%) | U+FFFD {bad} | 行数 {lines}",
                pct(cjk, total)
            );
            println!("--- 开头 300 字 ---");
            println!("{}", excerpt(&parsed.text, 0, 300));
            println!("--- 中段 200 字 ---");
            let mid = total.saturating_sub(200) / 2;
            println!("{}", excerpt(&parsed.text, mid, 200));
        }
        Err(e) => println!("解析失败: {e:?}"),
    }
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x3040..=0x30FF | 0xAC00..=0xD7AF)
}

fn pct(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 * 100.0 / total as f64
    }
}

/// 按字符数截取节选；中段节选向后对齐到下一个换行，避免从半个字开始。
fn excerpt(text: &str, skip: usize, len: usize) -> String {
    let mut chars = text.chars().skip(skip);
    let mut out = String::new();
    if skip > 0 {
        for c in chars.by_ref() {
            if c == '\n' {
                break;
            }
        }
    }
    for c in chars.take(len) {
        out.push(c);
    }
    out
}
