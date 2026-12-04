//! 简历上传与读取（ARCH §7.8、§10.5；PRD F-03-01 / F-03-05）：校验扩展名与大小 → 解析文本 → 取版本号入库 →
//! 原件与提取文本落盘到 `<workspace>/resume/`（落盘失败回滚记录）→ 审计。数据库只存相对 `<HOME>` 的路径；
//! [`read_text`] 下发不超过 [`TEXT_CAP`] 的文本，且文件规范化后必须仍位于该方向的 `resume/` 目录内。

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::parser::{MAX_BYTES, MIN_TEXT_CHARS, ParseError, ResumeFormat, TEXT_CAP, extract_text};
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::projects::Project;
use crate::storage::repos::resumes::{ResumeRepo, ResumeRow};
use crate::util::{normalize_path, now_iso};
use crate::workspace::safe_name;

/// 简历版本视图（REST / MCP 共用）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ResumeView {
    pub id: i64,
    pub project_id: i64,
    pub version: i32,
    /// `md` / `txt` / `pdf` / `docx`。
    pub format: String,
    /// 落盘文件名 `v<version>-<净化后的原名>.<ext>`。
    pub file_name: String,
    /// 原件路径（相对 `<HOME>`，`/` 分隔）。
    pub file_path: String,
    /// 提取文本的非空白字符数。
    pub text_chars: usize,
    /// 没有文本层（扫描件 / 空文档）：需上传文本版或 OCR（PRD F-03-02）。
    pub needs_ocr: bool,
    pub revision: i32,
    pub created_at: String,
}

impl ResumeView {
    pub fn new(row: &ResumeRow) -> Self {
        Self {
            id: row.id,
            project_id: row.project_id,
            version: row.version,
            format: row.format.clone(),
            file_name: base_name(&row.file_path),
            file_path: row.file_path.clone(),
            text_chars: row.text_chars.max(0) as usize,
            needs_ocr: row.text_chars < MIN_TEXT_CHARS as i64,
            revision: row.revision,
            created_at: row.created_at.clone(),
        }
    }
}

/// 下发的提取文本：`text` 不超过 [`TEXT_CAP`] 字节（按字符边界截断），`chars` 为完整文本的字符数。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResumeText {
    pub text: String,
    pub chars: usize,
    pub truncated: bool,
}

fn base_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

/// 上传文件名 →（净化后的主干，格式）：去掉浏览器可能附带的目录部分（`C:\fakepath\…`），按扩展名识别格式；
/// 扩展名不区分大小写，其余大小写原样保留。
pub(crate) fn parse_upload_name(raw: &str) -> Result<(String, ResumeFormat), AppError> {
    let name = raw.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    let format = ResumeFormat::from_filename(name).ok_or_else(unsupported_format)?;
    let stem = name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or_default();
    Ok((safe_name(stem, "resume"), format))
}

fn unsupported_format() -> AppError {
    AppError::validation("仅支持 md / txt / pdf / docx 格式的简历")
        .with_details(serde_json::json!({ "field": "file", "reason": "unsupported_format" }))
}

/// 上传一个新版本：解析失败（加密 / 损坏）或超大 → 不入库；版本号 = 该方向 `max(version) + 1`。
/// 先入库再落盘：同方向并发上传拿到不同版本号，文件名不会互相覆盖；落盘失败则删除刚插入的记录。
pub async fn upload(
    state: &AppState,
    project: &Project,
    file_name: &str,
    bytes: Vec<u8>,
) -> Result<ResumeView, AppError> {
    let (stem, format) = parse_upload_name(file_name)?;
    if bytes.len() > MAX_BYTES {
        return Err(ParseError::TooLarge.into());
    }
    // 解析在阻塞线程池；原件随后还要落盘，一并带回来
    let (parsed, bytes) = tokio::task::spawn_blocking(move || extract_text(format, &bytes).map(|p| (p, bytes)))
        .await
        .map_err(|e| AppError::internal(format!("解析任务异常终止：{e}")))??;

    let ts = now_iso();
    let project_id = project.id;
    let (id, row) = {
        let (workspace_dir, ext, ts) = (project.workspace_dir.clone(), format.ext(), ts);
        state
            .db
            .with_conn(move |c| {
                let version = ResumeRepo::next_version(c, project_id)?;
                let file_path = format!("{workspace_dir}/resume/v{version}-{stem}.{ext}");
                // txt 原件与提取文本只差扩展名：文本另存为 `.utf8.txt`，原件字节不被覆盖
                let text_ext = if ext == "txt" { "utf8.txt" } else { "txt" };
                let raw_text_path = format!("{workspace_dir}/resume/v{version}-{stem}.{text_ext}");
                let id = ResumeRepo::insert(
                    c,
                    project_id,
                    version,
                    ext,
                    &file_path,
                    Some(&raw_text_path),
                    parsed.chars,
                    &ts,
                )?;
                let row = ResumeRepo::get(c, project_id, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
                Ok((id, row))
            })
            .await?
    };

    let dir = resume_dir(state, project);
    let written = write_files(
        &dir,
        &base_name(&row.file_path),
        &base_name(row.raw_text_path.as_deref().unwrap_or_default()),
        &bytes,
        &parsed.text,
    );
    if let Err(e) = written {
        let _ = state.db.with_conn(move |c| ResumeRepo::delete(c, project_id, id)).await;
        return Err(e);
    }

    let view = ResumeView::new(&row);
    state
        .audit
        .record(
            "resume.upload",
            Some(&id.to_string()),
            Some(project.id),
            None,
            "ok",
            serde_json::json!({
                "version": row.version,
                "format": row.format,
                "file_name": view.file_name,
                "text_chars": parsed.chars,
                "needs_ocr": parsed.needs_ocr,
            }),
        )
        .await?;
    Ok(view)
}

/// 该方向简历目录（绝对路径）；由 [`crate::workspace::create_project_dirs`] 创建，这里兜底再建一次。
fn resume_dir(state: &AppState, project: &Project) -> PathBuf {
    state.workspace_for(project).join("resume")
}

/// 原件 + UTF-8 文本两份文件；文本写失败时把已写的原件一并清掉。
fn write_files(dir: &Path, original: &str, text: &str, bytes: &[u8], text_body: &str) -> Result<(), AppError> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(original), bytes)?;
    if let Err(e) = std::fs::write(dir.join(text), text_body) {
        let _ = std::fs::remove_file(dir.join(original));
        return Err(e.into());
    }
    Ok(())
}

/// 该方向的全部版本，新版本在前。
pub async fn list(state: &AppState, project_id: i64) -> Result<Vec<ResumeView>, AppError> {
    let rows = state.db.with_conn(move |c| ResumeRepo::list(c, project_id)).await?;
    Ok(rows.iter().map(ResumeView::new).collect())
}

pub async fn get(state: &AppState, project_id: i64, id: i64) -> Result<ResumeView, AppError> {
    Ok(ResumeView::new(&get_row(state, project_id, id).await?))
}

/// 一条版本记录；他方向 / 不存在 → 404。
pub async fn get_row(state: &AppState, project_id: i64, id: i64) -> Result<ResumeRow, AppError> {
    state
        .db
        .with_conn(move |c| ResumeRepo::get(c, project_id, id))
        .await?
        .ok_or_else(|| AppError::not_found("简历不存在"))
}

/// 该方向最新版本；从未上传 → 404。
pub async fn latest_row(state: &AppState, project_id: i64) -> Result<ResumeRow, AppError> {
    state
        .db
        .with_conn(move |c| ResumeRepo::latest(c, project_id))
        .await?
        .ok_or_else(|| AppError::not_found("尚未上传简历"))
}

/// 指定版本号的记录（MCP `get_resume`）；他方向 / 不存在 → 404。
pub async fn row_by_version(state: &AppState, project_id: i64, version: i32) -> Result<ResumeRow, AppError> {
    state
        .db
        .with_conn(move |c| ResumeRepo::by_version(c, project_id, version))
        .await?
        .ok_or_else(|| AppError::not_found(format!("简历 v{version} 不存在")))
}

/// 读某版本的提取文本。
pub async fn read_text(state: &AppState, project: &Project, id: i64) -> Result<ResumeText, AppError> {
    let row = get_row(state, project.id, id).await?;
    read_row_text(state, project, &row)
}

/// 读提取文本：路径规范化后必须落在该方向 `resume/` 目录内（库里只有相对 `<HOME>` 的路径，这里再验一次）；
/// 文件缺失 → 404。
pub fn read_row_text(state: &AppState, project: &Project, row: &ResumeRow) -> Result<ResumeText, AppError> {
    let chars = row.text_chars.max(0) as usize;
    let Some(rel) = &row.raw_text_path else {
        return Ok(ResumeText { text: String::new(), chars, truncated: false });
    };
    let dir = normalize_path(&resume_dir(state, project));
    let path = normalize_path(&state.paths.home.join(rel));
    if !path.starts_with(&dir) {
        return Err(AppError::internal("简历文本不在方向目录内，拒绝读取"));
    }
    let text =
        std::fs::read_to_string(&path).map_err(|e| AppError::not_found(format!("简历文本不存在或不可读：{e}")))?;
    Ok(truncate_text(text, chars))
}

/// 超过 [`TEXT_CAP`] 字节的部分按字符边界截断并标记。
pub(crate) fn truncate_text(text: String, chars: usize) -> ResumeText {
    if text.len() <= TEXT_CAP {
        return ResumeText { text, chars, truncated: false };
    }
    let mut end = TEXT_CAP;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    ResumeText { text: text[..end].to_owned(), chars, truncated: true }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use crate::storage::repos::projects::ProjectRepo;

    #[test]
    fn upload_name_is_sanitised_and_format_detected() {
        assert_eq!(parse_upload_name("示例-后端工程师.pdf").unwrap(), ("示例-后端工程师".to_owned(), ResumeFormat::Pdf));
        // 浏览器附带的目录部分一律去掉；扩展名不区分大小写
        assert_eq!(
            parse_upload_name("C:\\fakepath\\张三简历.PDF").unwrap(),
            ("张三简历".to_owned(), ResumeFormat::Pdf)
        );
        assert_eq!(parse_upload_name("/home/u/docs/resume.MD").unwrap(), ("resume".to_owned(), ResumeFormat::Md));
        assert_eq!(parse_upload_name("  简历.docx ").unwrap(), ("简历".to_owned(), ResumeFormat::Docx));
        assert_eq!(parse_upload_name("notes.txt").unwrap(), ("notes".to_owned(), ResumeFormat::Txt));
        // 没有主干 → fallback；主干里的禁止字符去掉
        assert_eq!(parse_upload_name(".pdf").unwrap(), ("resume".to_owned(), ResumeFormat::Pdf));
        assert_eq!(parse_upload_name("a:b*c.docx").unwrap(), ("abc".to_owned(), ResumeFormat::Docx));
        for bad in ["resume.exe", "resume", "resume.pdf.zip", "", ".pdf.exe"] {
            let err = parse_upload_name(bad).unwrap_err();
            assert_eq!(err.details["reason"], "unsupported_format", "{bad}");
            assert_eq!(err.details["field"], "file", "{bad}");
        }
    }

    #[test]
    fn view_derives_file_name_and_needs_ocr() {
        let row = ResumeRow {
            id: 7,
            project_id: 1,
            version: 2,
            format: "pdf".into(),
            file_path: "projects/p_1/resume/v2-示例-后端工程师.pdf".into(),
            raw_text_path: Some("projects/p_1/resume/v2-示例-后端工程师.txt".into()),
            text_chars: 2916,
            revision: 1,
            created_at: "2026-01-01T00:00:00+08:00".into(),
        };
        let view = ResumeView::new(&row);
        assert_eq!((view.id, view.version, view.format.as_str()), (7, 2, "pdf"));
        assert_eq!(view.file_name, "v2-示例-后端工程师.pdf");
        assert_eq!(view.file_path, row.file_path);
        assert_eq!((view.text_chars, view.needs_ocr), (2916, false));
        assert!(ResumeView::new(&ResumeRow { text_chars: MIN_TEXT_CHARS as i64 - 1, ..row }).needs_ocr);
    }

    #[test]
    fn text_is_truncated_on_char_boundary() {
        let short = truncate_text("你好".to_owned(), 2);
        assert_eq!(short, ResumeText { text: "你好".to_owned(), chars: 2, truncated: false });
        // 每个汉字 3 字节：上限 200 KiB 不是 3 的倍数，截断点回退到字符边界
        let long = "汉".repeat(TEXT_CAP / 3 + 10);
        let cut = truncate_text(long.clone(), long.chars().count());
        assert!(cut.truncated);
        assert_eq!(cut.text.len(), TEXT_CAP - TEXT_CAP % 3);
        assert_eq!(cut.text.chars().count(), TEXT_CAP / 3);
        assert_eq!(cut.chars, long.chars().count());
    }

    /// 在隔离 HOME 下建一个方向（`projects/p_<id>`）并返回。
    async fn seeded_project(state: &AppState, name: &str) -> Project {
        let name = name.to_owned();
        state
            .db
            .with_conn(move |c| {
                let id = ProjectRepo::create(c, &name, "{}", "2026-01-01T00:00:00Z")?;
                Ok(ProjectRepo::get(c, id)?.expect("刚创建的方向必然存在"))
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn upload_versions_files_and_reads_back_text() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        let project = seeded_project(&state, "后端").await;
        let workspace = state.workspace_for(&project);
        crate::workspace::create_project_dirs(&workspace).unwrap();
        let dir = workspace.join("resume");

        // v1：浏览器附带的目录部分不进入文件名；原件与文本落在 <workspace>/resume/
        let body = "# 张三\n\n熟悉 Rust 与 Axum，五年后端开发经验，负责过电商系统的设计与落地。";
        let chars = body.chars().filter(|c| !c.is_whitespace()).count();
        let v1 = upload(&state, &project, "C:\\fakepath\\张三简历.md", body.as_bytes().to_vec()).await.unwrap();
        assert_eq!((v1.version, v1.format.as_str(), v1.file_name.as_str()), (1, "md", "v1-张三简历.md"));
        assert_eq!((v1.text_chars, v1.needs_ocr, v1.project_id), (chars, false, project.id));
        assert_eq!(v1.file_path, format!("{}/resume/v1-张三简历.md", project.workspace_dir));
        assert_eq!(std::fs::read_to_string(dir.join("v1-张三简历.md")).unwrap(), body);
        assert_eq!(
            read_text(&state, &project, v1.id).await.unwrap(),
            ResumeText { text: body.to_owned(), chars, truncated: false }
        );

        // 同名再传 → v2；列表新版本在前；他方向 / 不存在 → 404
        let v2 = upload(&state, &project, "张三简历.md", "第二版".to_owned().into_bytes()).await.unwrap();
        assert_eq!((v2.id, v2.version, v2.file_name.as_str()), (v1.id + 1, 2, "v2-张三简历.md"));
        let versions = list(&state, project.id).await.unwrap();
        assert_eq!(versions.iter().map(|r| r.version).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(get(&state, project.id, v1.id).await.unwrap(), versions[1]);
        assert_eq!(latest_row(&state, project.id).await.unwrap().id, v2.id);
        let other = project.id + 1;
        assert_eq!(get(&state, other, v1.id).await.unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(get(&state, project.id, 999).await.unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(latest_row(&state, other).await.unwrap_err().code, ErrorCode::NotFound);

        // 损坏 / 超大 / 扩展名不支持：不入库、不落盘，版本号不被占用
        let err = upload(&state, &project, "坏文件.pdf", b"%PDF-1.4 garbage".to_vec()).await.unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::ParseFailed, Some("corrupt")));
        let err = upload(&state, &project, "big.txt", vec![b'a'; MAX_BYTES + 1]).await.unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::Validation, Some("too_large")));
        let err = upload(&state, &project, "简历.exe", b"x".to_vec()).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
        assert_eq!(list(&state, project.id).await.unwrap().len(), 2);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4);

        // 空文档：入库但标记 needs_ocr，版本号顺延为 3；txt 的原件与文本文件并存（文本原样保留，不做裁剪）
        let empty = upload(&state, &project, "empty.txt", b"   ".to_vec()).await.unwrap();
        assert_eq!((empty.version, empty.text_chars, empty.needs_ocr), (3, 0, true));
        assert_eq!(std::fs::read_to_string(dir.join("v3-empty.txt")).unwrap(), "   ");
        assert_eq!(std::fs::read_to_string(dir.join("v3-empty.utf8.txt")).unwrap(), "   ");

        // 每次成功上传一条审计
        let project_id = project.id;
        let actions: Vec<String> = state
            .db
            .with_conn_blocking(|c| {
                let mut stmt = c.prepare("SELECT action FROM audit_log WHERE project_id = ?1 ORDER BY id")?;
                let rows = stmt.query_map([project_id], |r| r.get::<_, String>(0))?;
                rows.collect()
            })
            .unwrap();
        assert_eq!(actions, ["resume.upload", "resume.upload", "resume.upload"]);
    }
}
