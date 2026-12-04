//! 简历文本解析（PRD F-03-01 / F-03-02、§6.6）：md / txt 直读（UTF-8，失败回退 GB18030），
//! docx 按文档顺序取段落与表格文本，pdf 取文本层。加密 PDF 与损坏文件分别报告；扫描件
//! （无文本层）以 `needs_ocr` 标记交由上层提示。解析在调用线程同步执行（文件 ≤ 10 MB）。

use lopdf::encryption::DecryptionError;
use serde_json::json;

use crate::error::{AppError, ErrorCode};

/// 单文件上限（PRD F-03-01）。
pub const MAX_BYTES: usize = 10 * 1024 * 1024;
/// 非空白字符数低于此值视为没有文本层（扫描件 / 空文档）。
pub const MIN_TEXT_CHARS: usize = 20;
/// 经 REST / MCP 下发给界面与 Agent 的文本上限（字节）；超出部分由调用方截断并标记。
pub const TEXT_CAP: usize = 200 * 1024;
/// `source_quote` 参与定位的最大字符数。
const QUOTE_MAX_CHARS: usize = 2000;

/// 支持的简历格式；数据库 `resumes.format` 存 [`ResumeFormat::ext`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeFormat {
    Md,
    Txt,
    Pdf,
    Docx,
}

impl ResumeFormat {
    /// 由文件名识别格式（扩展名不区分大小写）；不支持的扩展名返回 `None`。
    pub fn from_filename(name: &str) -> Option<Self> {
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        match ext.as_str() {
            "md" => Some(Self::Md),
            "txt" => Some(Self::Txt),
            "pdf" => Some(Self::Pdf),
            "docx" => Some(Self::Docx),
            _ => None,
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Md => "md",
            Self::Txt => "txt",
            Self::Pdf => "pdf",
            Self::Docx => "docx",
        }
    }
}

/// 解析结果：纯文本 + 非空白字符数 + 是否缺少文本层。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedText {
    pub text: String,
    pub chars: usize,
    pub needs_ocr: bool,
}

impl ParsedText {
    fn new(text: String) -> Self {
        let chars = text.chars().filter(|c| !c.is_whitespace()).count();
        Self {
            text,
            chars,
            needs_ocr: chars < MIN_TEXT_CHARS,
        }
    }
}

/// 解析失败的三种原因；[`From<ParseError> for AppError`] 把它们映射为 422 `PARSE_FAILED` / `VALIDATION`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// 需要口令才能打开的 PDF（仅权限保护、空口令可解的文档照常解析）。
    Encrypted,
    Corrupt(String),
    TooLarge,
}

impl From<ParseError> for AppError {
    fn from(e: ParseError) -> Self {
        match e {
            ParseError::Encrypted => {
                Self::new(ErrorCode::ParseFailed, "简历已加密，请解除保护后重新上传")
                    .with_details(json!({ "reason": "encrypted" }))
            }
            ParseError::Corrupt(reason) => {
                Self::new(ErrorCode::ParseFailed, format!("简历解析失败：{reason}"))
                    .with_details(json!({ "reason": "corrupt" }))
            }
            ParseError::TooLarge => {
                Self::validation(format!("简历超过 {} MB 上限", MAX_BYTES / 1024 / 1024))
                    .with_details(json!({ "field": "file", "reason": "too_large" }))
            }
        }
    }
}

/// 文本文件（md / txt）解码：去 UTF-8 BOM；非法 UTF-8 回退 GB18030（PRD §6.6「GBK 自动探测」）；换行统一为 `\n`。
pub fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
    let (utf8, _, had_errors) = encoding_rs::UTF_8.decode(bytes);
    let text = if had_errors {
        encoding_rs::GB18030.decode(bytes).0.into_owned()
    } else {
        utf8.into_owned()
    };
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\u{0085}' | '\u{2028}' | '\u{2029}' => out.push('\n'),
            _ => out.push(c),
        }
    }
    out
}

/// 解析任意支持格式；`bytes` 已由调用方做过大小校验，这里只兜底。
pub fn extract_text(format: ResumeFormat, bytes: &[u8]) -> Result<ParsedText, ParseError> {
    if bytes.len() > MAX_BYTES {
        return Err(ParseError::TooLarge);
    }
    let text = match format {
        ResumeFormat::Md | ResumeFormat::Txt => decode_text(bytes),
        ResumeFormat::Pdf => extract_pdf(bytes)?,
        ResumeFormat::Docx => extract_docx(bytes)?,
    };
    Ok(ParsedText::new(text))
}

/// PDF 文本层：先用 lopdf 识别加密（空口令可解的「仅权限保护」文档照常解析），再交给 pdf-extract 按页输出。
fn extract_pdf(bytes: &[u8]) -> Result<String, ParseError> {
    let mut doc =
        lopdf::Document::load_mem(bytes).map_err(|e| ParseError::Corrupt(e.to_string()))?;
    if doc.is_encrypted() {
        match doc.decrypt("") {
            Ok(()) => {}
            Err(lopdf::Error::Decryption(DecryptionError::IncorrectPassword)) => {
                return Err(ParseError::Encrypted);
            }
            Err(e) => return Err(ParseError::Corrupt(e.to_string())),
        }
    }
    let mut raw = String::new();
    {
        let mut output = pdf_extract::PlainTextOutput::new(&mut raw);
        pdf_extract::output_doc(&doc, &mut output)
            .map_err(|e| ParseError::Corrupt(e.to_string()))?;
    }
    Ok(collapse_cjk_spaces(&raw))
}

/// DOCX：按文档顺序遍历段落与表格（行 → 单元格 → 段落），保留阅读顺序（PRD F-03-02）。
fn extract_docx(bytes: &[u8]) -> Result<String, ParseError> {
    use docx_rs::{
        DocumentChild, InsertChild, ParagraphChild, RunChild, TableCellContent, TableChild,
        TableRowChild,
    };
    let docx = docx_rs::read_docx(bytes).map_err(|e| ParseError::Corrupt(e.to_string()))?;
    let mut out = String::new();

    fn run_text(run: &docx_rs::Run, out: &mut String) {
        for child in &run.children {
            match child {
                RunChild::Text(t) => out.push_str(&t.text),
                RunChild::Tab(_) => out.push('\t'),
                RunChild::Break(_) | RunChild::CarriageReturn(_) => out.push('\n'),
                _ => {}
            }
        }
    }

    fn paragraph_text(p: &docx_rs::Paragraph, out: &mut String) {
        for child in &p.children {
            match child {
                ParagraphChild::Run(r) => run_text(r, out),
                ParagraphChild::Hyperlink(h) => {
                    for c in &h.children {
                        if let ParagraphChild::Run(r) = c {
                            run_text(r, out);
                        }
                    }
                }
                ParagraphChild::Insert(ins) => {
                    for c in &ins.children {
                        if let InsertChild::Run(r) = c {
                            run_text(r, out);
                        }
                    }
                }
                // 修订删除 / 移走的内容、书签、批注锚点等不属于正文
                _ => {}
            }
        }
    }

    fn table_text(t: &docx_rs::Table, out: &mut String) {
        for row in &t.rows {
            // `TableChild` / `TableRowChild` 目前各只有一个变体（表头行等会归入同一种）
            let TableChild::TableRow(r) = row;
            let mut cells = Vec::new();
            for cell in &r.cells {
                let TableRowChild::TableCell(c) = cell;
                let mut buf = String::new();
                for content in &c.children {
                    match content {
                        TableCellContent::Paragraph(p) => {
                            paragraph_text(p, &mut buf);
                            buf.push('\n');
                        }
                        TableCellContent::Table(inner) => table_text(inner, &mut buf),
                        _ => {}
                    }
                }
                cells.push(buf.trim_end().to_owned());
            }
            out.push_str(&cells.join("\t"));
            out.push('\n');
        }
        out.push('\n');
    }

    for child in &docx.document.children {
        match child {
            DocumentChild::Paragraph(p) => {
                paragraph_text(p, &mut out);
                out.push('\n');
            }
            DocumentChild::Table(t) => table_text(t, &mut out),
            _ => {}
        }
    }
    Ok(collapse_blank_lines(&out))
}

/// 去掉行尾空白；连续空行压成一个空行，末尾只保留一个换行。
fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank <= 1 && !out.is_empty() {
                out.push('\n');
            }
            continue;
        }
        blank = 0;
        out.push_str(line);
        out.push('\n');
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F | 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF
    )
}

/// PDF 逐字定位时每个汉字之间会插入空格；仅当空格两侧都是 CJK 字符时收起，英文词间空格保持原样。
pub fn collapse_cjk_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_cjk = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != ' ' {
            prev_cjk = is_cjk(c);
            out.push(c);
            continue;
        }
        while chars.peek() == Some(&' ') {
            chars.next();
        }
        let next_cjk = chars.peek().is_some_and(|n| is_cjk(*n));
        if !(prev_cjk && next_cjk) {
            out.push(' ');
        }
    }
    out
}

/// 在简历原文中定位 `source_quote`：忽略空白差异（PDF 换行 / 模型转述时的空格变化），
/// 返回原文中的字节区间 `[start, end)`（首尾为非空白字符，多次命中取第一处）；找不到或引文全为空白返回 `None`。
pub fn locate_quote(text: &str, quote: &str) -> Option<(usize, usize)> {
    if quote.chars().count() > QUOTE_MAX_CHARS {
        return None;
    }
    let needle: String = quote.chars().filter(|c| !c.is_whitespace()).collect();
    if needle.is_empty() {
        return None;
    }
    // 去掉空白后的原文，以及其中每个字符在原文中的起始字节偏移
    let mut haystack = String::with_capacity(text.len());
    let mut offsets = Vec::new();
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            continue;
        }
        offsets.push(i);
        haystack.push(c);
    }
    let idx = haystack.find(&needle)?;
    let first = offsets[haystack[..idx].chars().count()];
    let last = offsets[haystack[..idx + needle.len()].chars().count() - 1];
    let end = last + text[last..].chars().next().map_or(1, char::len_utf8);
    Some((first, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use docx_rs::{BreakType, Docx, Paragraph, Run, Table, TableCell, TableRow};
    use lopdf::content::{Content, Operation};
    use lopdf::{
        Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream, dictionary,
    };

    /// 单页 Courier 文本 PDF；`encrypt` 时以非空用户口令加密。
    fn pdf_fixture(lines: &[&str], encrypt: bool) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier" },
        );
        let resources_id =
            doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font_id } });
        let mut operations = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 18.into()]),
        ];
        for (i, line) in lines.iter().enumerate() {
            operations.push(Operation::new(
                "Td",
                vec![72.into(), (700 - i as i64 * 24).into()],
            ));
            operations.push(Operation::new("Tj", vec![Object::string_literal(*line)]));
        }
        operations.push(Operation::new("ET", vec![]));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations }.encode().unwrap(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1, "Resources" => resources_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        if encrypt {
            // RC4 口令派生要混入文件 ID（trailer `/ID`），先补上再加密
            doc.trailer.set(
                "ID",
                vec![
                    Object::string_literal("0123456789abcdef0123456789abcdef"),
                    Object::string_literal("fedcba9876543210fedcba9876543210"),
                ],
            );
            let state = EncryptionState::try_from(EncryptionVersion::V1 {
                document: &doc,
                owner_password: "owner",
                user_password: "secret",
                permissions: Permissions::PRINTABLE,
            })
            .unwrap();
            doc.encrypt(&state).unwrap();
        }
        let mut buf = Vec::new();
        doc.save_to(&mut buf).unwrap();
        buf
    }

    /// 两段 + 一张两行两列表格 + 含软换行的段落。
    fn docx_fixture() -> Vec<u8> {
        let para = |text: &str| Paragraph::new().add_run(Run::new().add_text(text));
        let cell = |text: &str| TableCell::new().add_paragraph(para(text));
        let table = Table::new(vec![
            TableRow::new(vec![cell("公司"), cell("职位")]),
            TableRow::new(vec![cell("某科技"), cell("后端开发")]),
        ]);
        let doc = Docx::new()
            .add_paragraph(para("张三"))
            .add_paragraph(para(""))
            .add_table(table)
            .add_paragraph(
                Paragraph::new().add_run(
                    Run::new()
                        .add_text("技能：")
                        .add_break(BreakType::TextWrapping)
                        .add_text("Rust"),
                ),
            )
            .page_size(11906, 16838);
        let mut buf = std::io::Cursor::new(Vec::new());
        doc.build().pack(&mut buf).unwrap();
        buf.into_inner()
    }

    #[test]
    fn format_comes_from_extension_case_insensitively() {
        assert_eq!(
            ResumeFormat::from_filename("简历.PDF"),
            Some(ResumeFormat::Pdf)
        );
        assert_eq!(
            ResumeFormat::from_filename("a.docx"),
            Some(ResumeFormat::Docx)
        );
        assert_eq!(ResumeFormat::from_filename("a.MD"), Some(ResumeFormat::Md));
        assert_eq!(
            ResumeFormat::from_filename("a.txt"),
            Some(ResumeFormat::Txt)
        );
        assert_eq!(ResumeFormat::from_filename("a.exe"), None);
        assert_eq!(ResumeFormat::from_filename("noext"), None);
        assert_eq!(ResumeFormat::Pdf.ext(), "pdf");
    }

    #[test]
    fn decode_handles_bom_gb18030_and_newlines() {
        assert_eq!(decode_text("\u{feff}张三\r\n后端".as_bytes()), "张三\n后端");
        let (gb, _, _) = encoding_rs::GB18030.encode("李四：熟悉 Rust 与分布式系统");
        assert_eq!(decode_text(&gb), "李四：熟悉 Rust 与分布式系统");
        assert_eq!(decode_text(b"a\rb"), "a\nb");
    }

    #[test]
    fn text_files_count_non_whitespace_and_flag_scans() {
        let parsed = extract_text(
            ResumeFormat::Md,
            "# 张三\n\n5 年后端经验，熟悉 Rust 与分布式系统".as_bytes(),
        )
        .unwrap();
        assert_eq!((parsed.chars, parsed.needs_ocr), (22, false));
        // 有字但不足 MIN_TEXT_CHARS 的文本同样标记为缺少文本层
        let tiny = extract_text(ResumeFormat::Txt, "张三\n5 年后端经验".as_bytes()).unwrap();
        assert_eq!((tiny.chars, tiny.needs_ocr), (8, true));
        let scanned = extract_text(ResumeFormat::Txt, " \n\t".as_bytes()).unwrap();
        assert_eq!((scanned.chars, scanned.needs_ocr), (0, true));
        assert!(extract_text(ResumeFormat::Txt, b"").unwrap().needs_ocr);
    }

    #[test]
    fn oversized_input_is_rejected_before_parsing() {
        let bytes = vec![b'a'; MAX_BYTES + 1];
        assert_eq!(
            extract_text(ResumeFormat::Txt, &bytes),
            Err(ParseError::TooLarge)
        );
    }

    #[test]
    fn pdf_text_layer_is_extracted_and_corrupt_files_reported() {
        let bytes = pdf_fixture(&["Hello World!", "Second line"], false);
        let parsed = extract_text(ResumeFormat::Pdf, &bytes).unwrap();
        assert!(parsed.text.contains("Hello World!"), "{:?}", parsed.text);
        assert!(parsed.text.contains("Second line"), "{:?}", parsed.text);
        assert!(!parsed.needs_ocr);
        let err = extract_text(ResumeFormat::Pdf, b"%PDF-1.4 not really a pdf").unwrap_err();
        assert!(matches!(err, ParseError::Corrupt(_)));
    }

    #[test]
    fn password_protected_pdf_is_reported_as_encrypted() {
        let bytes = pdf_fixture(&["Secret"], true);
        assert_eq!(
            extract_text(ResumeFormat::Pdf, &bytes),
            Err(ParseError::Encrypted)
        );
        let err = AppError::from(ParseError::Encrypted);
        assert_eq!(
            (err.code, err.details["reason"].clone()),
            (ErrorCode::ParseFailed, json!("encrypted"))
        );
        let corrupt = AppError::from(ParseError::Corrupt("bad".into()));
        assert_eq!(
            (corrupt.code, corrupt.details["reason"].clone()),
            (ErrorCode::ParseFailed, json!("corrupt"))
        );
        assert_eq!(
            AppError::from(ParseError::TooLarge).code,
            ErrorCode::Validation
        );
    }

    #[test]
    fn docx_paragraphs_and_tables_keep_reading_order() {
        let parsed = extract_text(ResumeFormat::Docx, &docx_fixture()).unwrap();
        assert_eq!(
            parsed.text,
            "张三\n\n公司\t职位\n某科技\t后端开发\n\n技能：\nRust\n"
        );
        let err = extract_text(ResumeFormat::Docx, b"PK\x03\x04 broken").unwrap_err();
        assert!(matches!(err, ParseError::Corrupt(_)));
    }

    #[test]
    fn cjk_spaces_are_collapsed_only_between_cjk_chars() {
        assert_eq!(
            collapse_cjk_spaces("张 三 高级 后端 工程师 5 年"),
            "张三高级后端工程师 5 年"
        );
        assert_eq!(
            collapse_cjk_spaces("熟悉 Java  和 MySQL"),
            "熟悉 Java 和 MySQL"
        );
        assert_eq!(collapse_cjk_spaces("A B"), "A B");
    }

    #[test]
    fn quotes_are_located_ignoring_whitespace_and_first_match_wins() {
        let text = "负责\n后端开发 与 系统 设计，另负责\n后端开发 与 系统 设计。";
        let (start, end) = locate_quote(text, "后端开发与系统设计").unwrap();
        assert_eq!(&text[start..end], "后端开发 与 系统 设计");
        let (start, end) = locate_quote(text, "负责后端").unwrap();
        assert_eq!(&text[start..end], "负责\n后端");
        assert_eq!(locate_quote(text, "不存在的引文"), None);
        assert_eq!(locate_quote(text, "   "), None);
        assert_eq!(locate_quote("", "任意"), None);
        assert_eq!(locate_quote(text, &"长".repeat(QUOTE_MAX_CHARS + 1)), None);
    }
}
