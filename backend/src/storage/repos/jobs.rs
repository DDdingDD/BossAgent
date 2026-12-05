//! `jobs` 表（ARCH §10.2、PRD F-02-06 / AC-02-6）：按 `(project_id, boss_job_id)` upsert——刷新可变字段，
//! 保留 `first_seen_at` 与 `is_new`；描述 / 技能 / 福利取更长者；`unknown` 不覆盖已知的 `live_status`。
//! 同公司 + 同标题 + 同城市的不同 `boss_job_id` 各占一行，`similarity_key` 只作分组提示。
//! 评分列（`coarse_*` / `fit_level`）随 [`NewJob::coarse`] 每次刷新取最新，档案确认后由 [`JobRepo::update_scores`] 全库重评；
//! `agent_assessment_json` 由 [`JobRepo::update_assessments`] 单独写入，刷新与重评都不触碰。
//! 列表查询 [`JobRepo::list`] 把 [`JobFilter`] 翻成单表 `WHERE` + 游标条件（排序键 · id），REST 与 MCP 共用。

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::jobs::normalize::NewJob;
use crate::jobs::query::{degree_fragments, CursorKey, JobFilter};
use crate::scoring::coarse::{CoarseInput, CoarseScore};

/// 重评（`profile::rescore`）用的精简行：只有粗评分的输入列与当前评分结果。
#[derive(Debug, Clone, PartialEq)]
pub struct RescoreRow {
    pub id: i64,
    pub title: String,
    pub description: String,
    pub skills: Vec<String>,
    pub salary_avg: Option<f64>,
    pub experience: String,
    pub degree: String,
    pub coarse_score: Option<f64>,
    /// 当前的理由 JSON（门槛 / 理由码 / 命中词）；与 [`CoarseScore::explain_json`] 的序列化逐字比较。
    pub coarse_reasons_json: Option<String>,
    pub coarse_confidence: Option<String>,
    pub fit_level: Option<String>,
}

impl RescoreRow {
    pub fn coarse_input(&self) -> CoarseInput<'_> {
        CoarseInput {
            title: &self.title,
            description: &self.description,
            skills: &self.skills,
            salary_avg_k: self.salary_avg,
            experience: &self.experience,
            degree: &self.degree,
        }
    }

    /// 评分四列（分数 / 理由 / 置信度 / 等级）是否与另一次结果一致（重评的 `changed` 计数）：门槛与理由码
    /// 也要跟上当前画像，所以理由变了同样算变化。
    pub fn same_scores(&self, score: &CoarseScore) -> bool {
        self.coarse_score == Some(score.score)
            && self.coarse_reasons_json.as_deref() == Some(json_text(&score.explain_json()).as_str())
            && self.coarse_confidence.as_deref() == Some(score.confidence)
            && self.fit_level.as_deref() == Some(score.fit_level)
    }
}

/// 一行岗位（列表与详情共用）。可空文本列读出时已折成空串，JSON 列解析失败按空处理。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct JobRow {
    pub id: i64,
    pub project_id: i64,
    pub boss_job_id: String,
    /// V2 之前的旧行可能为空。
    pub encrypt_job_id: Option<String>,
    pub similarity_key: Option<String>,
    pub title: String,
    pub company: String,
    pub city: String,
    pub district: String,
    pub salary_text: String,
    pub salary_avg: Option<f64>,
    pub salary_tier: Option<String>,
    pub experience: String,
    pub degree: String,
    pub skills: Vec<String>,
    pub welfare: Vec<String>,
    pub brand: Value,
    pub hr: Value,
    pub description: String,
    pub url: String,
    pub security_id: String,
    pub coarse_score: Option<f64>,
    pub coarse_reasons: Value,
    pub coarse_confidence: Option<String>,
    pub fit_level: Option<String>,
    pub agent_assessment: Option<Value>,
    /// `open` / `closed` / `unknown`。
    pub live_status: String,
    pub is_new: bool,
    pub first_seen_at: Option<String>,
    pub last_seen_at: Option<String>,
    pub crawled_at: Option<String>,
    pub raw_json: Value,
}

/// 一批 upsert 的计数；同批内重复的 `boss_job_id` 只取第一条，不计入任一数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UpsertStats {
    pub inserted: u32,
    pub updated: u32,
}

/// `IN (…)` 列表的分块大小，远低于 SQLite 绑定参数上限。
const IN_CHUNK: usize = 500;

/// 下发给 sidecar 的 `existing_job_ids` 上限：最近见过的前 5000 条（ARCH §8.3；命中的岗位只刷新列表字段、不抓详情）。
pub const EXISTING_CAP: usize = 5000;

const COLS: &str = "id, project_id, boss_job_id, encrypt_job_id, similarity_key, COALESCE(title, ''), COALESCE(company, ''), \
     COALESCE(city, ''), COALESCE(district, ''), COALESCE(salary_text, ''), salary_avg, salary_tier, \
     COALESCE(experience, ''), COALESCE(degree, ''), skills_json, welfare_json, brand_json, hr_json, \
     COALESCE(description, ''), COALESCE(url, ''), COALESCE(security_id, ''), coarse_score, coarse_reasons_json, \
     coarse_confidence, fit_level, agent_assessment_json, live_status, is_new, first_seen_at, last_seen_at, crawled_at, raw_json";

const UPSERT: &str = "INSERT INTO jobs (project_id, boss_job_id, encrypt_job_id, similarity_key, title, company, city, district, \
     salary_text, salary_avg, salary_tier, experience, degree, skills_json, welfare_json, brand_json, hr_json, description, \
     url, security_id, live_status, is_new, first_seen_at, last_seen_at, crawled_at, raw_json, \
     coarse_score, coarse_reasons_json, coarse_confidence, fit_level) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, 1, ?22, ?22, ?22, ?23, \
     ?24, ?25, ?26, ?27) \
     ON CONFLICT(project_id, boss_job_id) DO UPDATE SET \
     encrypt_job_id = excluded.encrypt_job_id, \
     similarity_key = excluded.similarity_key, \
     title = excluded.title, \
     company = excluded.company, \
     city = excluded.city, \
     district = excluded.district, \
     salary_text = excluded.salary_text, \
     salary_avg = excluded.salary_avg, \
     salary_tier = excluded.salary_tier, \
     experience = excluded.experience, \
     degree = excluded.degree, \
     url = excluded.url, \
     security_id = excluded.security_id, \
     live_status = CASE WHEN excluded.live_status = 'unknown' THEN jobs.live_status ELSE excluded.live_status END, \
     coarse_score = excluded.coarse_score, \
     coarse_reasons_json = excluded.coarse_reasons_json, \
     coarse_confidence = excluded.coarse_confidence, \
     fit_level = excluded.fit_level, \
     last_seen_at = excluded.last_seen_at, \
     crawled_at = excluded.crawled_at, \
     raw_json = excluded.raw_json, \
     description = CASE WHEN length(excluded.description) > length(jobs.description) THEN excluded.description ELSE jobs.description END, \
     skills_json = CASE WHEN length(excluded.skills_json) > length(jobs.skills_json) THEN excluded.skills_json ELSE jobs.skills_json END, \
     welfare_json = CASE WHEN length(excluded.welfare_json) > length(jobs.welfare_json) THEN excluded.welfare_json ELSE jobs.welfare_json END";

pub struct JobRepo;

impl JobRepo {
    /// 批量 upsert（单事务）：新行 `is_new = 1`、`first_seen_at = last_seen_at = crawled_at = now`；已有行刷新可变字段、
    /// 评分列与 `last_seen_at` / `crawled_at`，不动 `first_seen_at` / `is_new`（已读过的岗位不会重新标新）。
    pub fn upsert_batch(conn: &Connection, project_id: i64, jobs: &[NewJob], now: &str) -> rusqlite::Result<UpsertStats> {
        let tx = conn.unchecked_transaction()?;
        let mut seen = HashSet::new();
        let unique: Vec<&NewJob> = jobs.iter().filter(|j| seen.insert(j.boss_job_id.as_str())).collect();
        let ids: Vec<&str> = unique.iter().map(|j| j.boss_job_id.as_str()).collect();
        let existing = Self::existing_boss_ids(&tx, project_id, &ids)?;
        let mut stats = UpsertStats::default();
        {
            let mut stmt = tx.prepare(UPSERT)?;
            for job in &unique {
                let (skills, welfare, brand, hr, raw, coarse_reasons) = (
                    json_text(&job.skills),
                    json_text(&job.welfare),
                    json_text(&job.brand),
                    json_text(&job.hr),
                    json_text(&job.raw_json),
                    json_text(&job.coarse.explain_json()),
                );
                stmt.execute(params![
                    project_id,
                    job.boss_job_id,
                    job.encrypt_job_id,
                    job.similarity_key,
                    job.title,
                    job.company,
                    job.city,
                    job.district,
                    job.salary_text,
                    job.salary_avg,
                    job.salary_tier,
                    job.experience,
                    job.degree,
                    skills,
                    welfare,
                    brand,
                    hr,
                    job.description,
                    job.url,
                    job.security_id,
                    job.live_status.as_str(),
                    now,
                    raw,
                    job.coarse.score,
                    coarse_reasons,
                    job.coarse.confidence,
                    job.coarse.fit_level,
                ])?;
                if existing.contains(job.boss_job_id.as_str()) {
                    stats.updated += 1;
                } else {
                    stats.inserted += 1;
                }
            }
        }
        tx.commit()?;
        Ok(stats)
    }

    /// 给定 `boss_job_id` 中已在该方向入库的那些（分块 `IN` 查询）。
    pub fn existing_boss_ids(conn: &Connection, project_id: i64, ids: &[&str]) -> rusqlite::Result<HashSet<String>> {
        let mut out = HashSet::new();
        for chunk in ids.chunks(IN_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!("SELECT boss_job_id FROM jobs WHERE project_id = ? AND boss_job_id IN ({placeholders})");
            let mut stmt = conn.prepare(&sql)?;
            let mut values: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
            values.extend(chunk.iter().map(|s| s as &dyn rusqlite::ToSql));
            let rows = stmt.query_map(values.as_slice(), |r| r.get::<_, String>(0))?;
            for id in rows {
                out.insert(id?);
            }
        }
        Ok(out)
    }

    /// 该方向已入库岗位的 `boss_job_id`（最近见过的前 `cap` 条），作为采集命令的 `existing_job_ids`：
    /// 命中的岗位 sidecar 只发列表字段（`desc` 为空），由 Rust 用库中 JD 补齐后再判定。
    pub fn boss_ids(conn: &Connection, project_id: i64, cap: usize) -> rusqlite::Result<Vec<String>> {
        let mut stmt = conn.prepare("SELECT boss_job_id FROM jobs WHERE project_id = ?1 ORDER BY last_seen_at DESC, id DESC LIMIT ?2")?;
        let rows = stmt.query_map(params![project_id, cap as i64], |r| r.get::<_, String>(0))?;
        rows.collect()
    }

    pub fn get(conn: &Connection, id: i64) -> rusqlite::Result<Option<JobRow>> {
        conn.query_row(&format!("SELECT {COLS} FROM jobs WHERE id = ?1"), params![id], row_to_job)
            .optional()
    }

    pub fn get_by_boss_id(conn: &Connection, project_id: i64, boss_job_id: &str) -> rusqlite::Result<Option<JobRow>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM jobs WHERE project_id = ?1 AND boss_job_id = ?2"),
            params![project_id, boss_job_id],
            row_to_job,
        )
        .optional()
    }

    /// 按平台 `encrypt_job_id` 定位岗位（会话好友列表与本地岗位配对）；同值多行时取最近入库的一行。
    pub fn get_by_encrypt_job_id(conn: &Connection, project_id: i64, encrypt_job_id: &str) -> rusqlite::Result<Option<JobRow>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM jobs WHERE project_id = ?1 AND encrypt_job_id = ?2 ORDER BY id DESC LIMIT 1"),
            params![project_id, encrypt_job_id],
            row_to_job,
        )
        .optional()
    }

    /// 一批平台 `encrypt_job_id` 对应的完整行（会话全量同步配对用；分块 `IN` 查询，顺序由调用方按 `encrypt_job_id` 重排）。
    pub fn list_by_encrypt_job_ids(conn: &Connection, project_id: i64, encrypt_job_ids: &[String]) -> rusqlite::Result<Vec<JobRow>> {
        let mut out = Vec::new();
        for chunk in encrypt_job_ids.chunks(IN_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!("SELECT {COLS} FROM jobs WHERE project_id = ? AND encrypt_job_id IN ({placeholders}) ORDER BY id");
            let mut stmt = conn.prepare(&sql)?;
            let mut values: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
            values.extend(chunk.iter().map(|id| id as &dyn rusqlite::ToSql));
            for row in stmt.query_map(values.as_slice(), row_to_job)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn count(conn: &Connection, project_id: i64) -> rusqlite::Result<i64> {
        conn.query_row("SELECT COUNT(*) FROM jobs WHERE project_id = ?1", params![project_id], |r| r.get(0))
    }

    /// 清掉「新岗位」标记（查看详情后，PRD F-02-06）；返回影响行数。
    pub fn clear_is_new(conn: &Connection, id: i64) -> rusqlite::Result<usize> {
        conn.execute("UPDATE jobs SET is_new = 0 WHERE id = ?1 AND is_new = 1", params![id])
    }

    /// 列表查询（[`JobFilter`]，ARCH §9.2）：同一条 WHERE 先 `COUNT` 再取页，`(rows, total)`；
    /// 最多返回 `limit + 1` 行，多出的一行供调用方判断是否还有下一页。单表查询（索引都以 `project_id` 打头），
    /// `candidates_only` 用 `EXISTS` 子查询，不改变行数。`DESC` 排序下空键（无评分 / 面议 / 无时间）自然排在最后。
    /// `total` 只按筛选条件计数、不含游标，翻页时保持不变。
    pub fn list(conn: &Connection, filter: &JobFilter) -> rusqlite::Result<(Vec<JobRow>, i64)> {
        let (where_sql, mut binds) = list_where(filter);
        let filter_binds = binds.len();
        let cursor_sql = cursor_clause(filter, &mut binds);
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(|b| &**b).collect();
        let total: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM jobs WHERE {where_sql}"), &refs[..filter_binds], |r| r.get(0))?;
        let sql = format!("SELECT {COLS} FROM jobs WHERE {where_sql}{cursor_sql} ORDER BY {} DESC, jobs.id DESC LIMIT {}", filter.sort.key_column(), filter.limit + 1);
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(refs.as_slice(), row_to_job)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((rows, total))
    }

    /// 该岗位在本方向 `candidates` 表的记录摘要 `{status, note, created_at, updated_at}`（详情的 `related.candidate`）。
    pub fn candidate(conn: &Connection, project_id: i64, job_id: i64) -> rusqlite::Result<Option<Value>> {
        conn.query_row(
            "SELECT status, note, created_at, updated_at FROM candidates WHERE project_id = ?1 AND job_id = ?2",
            params![project_id, job_id],
            |r| {
                Ok(serde_json::json!({
                    "status": r.get::<_, String>(0)?,
                    "note": r.get::<_, Option<String>>(1)?,
                    "created_at": r.get::<_, String>(2)?,
                    "updated_at": r.get::<_, String>(3)?,
                }))
            },
        )
        .optional()
    }

    /// 一批 id 对应的完整行（候选列表配对用；分块 `IN` 查询，顺序由调用方按 id 重排）；不属于该方向的 id 直接缺席。
    pub fn list_by_ids(conn: &Connection, project_id: i64, ids: &[i64]) -> rusqlite::Result<Vec<JobRow>> {
        let mut out = Vec::new();
        for chunk in ids.chunks(IN_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!("SELECT {COLS} FROM jobs WHERE project_id = ? AND id IN ({placeholders})");
            let mut stmt = conn.prepare(&sql)?;
            let mut values: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
            values.extend(chunk.iter().map(|id| id as &dyn rusqlite::ToSql));
            for row in stmt.query_map(values.as_slice(), row_to_job)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// 重评分的分块读取：`after_id` 之后按 `id` 升序的一页精简行（ADR-013 方案 b：档案确认后的全库重评；调用方以上一页最后的 id 续读）。
    pub fn list_for_rescore(conn: &Connection, project_id: i64, after_id: i64, limit: usize) -> rusqlite::Result<Vec<RescoreRow>> {
        let mut stmt = conn.prepare(
            "SELECT id, COALESCE(title, ''), COALESCE(description, ''), skills_json, salary_avg, COALESCE(experience, ''), \
             COALESCE(degree, ''), coarse_score, coarse_reasons_json, coarse_confidence, fit_level \
             FROM jobs WHERE project_id = ?1 AND id > ?2 ORDER BY id LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![project_id, after_id, limit as i64], |r| {
            let skills_json: Option<String> = r.get(3)?;
            Ok(RescoreRow {
                id: r.get(0)?,
                title: r.get(1)?,
                description: r.get(2)?,
                skills: parse_json(&skills_json, Vec::new()),
                salary_avg: r.get(4)?,
                experience: r.get(5)?,
                degree: r.get(6)?,
                coarse_score: r.get(7)?,
                coarse_reasons_json: r.get(8)?,
                coarse_confidence: r.get(9)?,
                fit_level: r.get(10)?,
            })
        })?;
        rows.collect()
    }

    /// 写回一批重评结果（单事务；只动评分列，不动 `agent_assessment_json`）；返回影响行数。
    pub fn update_scores(conn: &Connection, project_id: i64, scores: &[(i64, CoarseScore)]) -> rusqlite::Result<usize> {
        let tx = conn.unchecked_transaction()?;
        let mut changed = 0;
        {
            let mut stmt = tx.prepare(
                "UPDATE jobs SET coarse_score = ?2, coarse_reasons_json = ?3, coarse_confidence = ?4, fit_level = ?5 \
                 WHERE project_id = ?1 AND id = ?6",
            )?;
            for (id, score) in scores {
                changed += stmt.execute(params![project_id, score.score, json_text(&score.explain_json()), score.confidence, score.fit_level, id])?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    /// 写入一批 Agent 评估（单事务；同时清除已处理岗位的 `is_new`）；返回影响行数。
    pub fn update_assessments(conn: &Connection, project_id: i64, assessments: &[(i64, Value)]) -> rusqlite::Result<usize> {
        let tx = conn.unchecked_transaction()?;
        let mut changed = 0;
        {
            let mut stmt = tx.prepare("UPDATE jobs SET agent_assessment_json = ?2, is_new = 0 WHERE project_id = ?1 AND id = ?3")?;
            for (id, assessment) in assessments {
                changed += stmt.execute(params![project_id, json_text(assessment), id])?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }
}

/// 把筛选条件拼成 `WHERE` 子句与绑定值（`?N` 显式编号）。所有文本值都是参数，SQL 文本里只有列名与静态片段。
fn list_where(f: &JobFilter) -> (String, Vec<Box<dyn rusqlite::ToSql>>) {
    let mut sql: Vec<String> = vec!["jobs.project_id = ?1".to_owned()];
    let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(f.project_id)];
    macro_rules! bind {
        ($v:expr) => {{
            binds.push(Box::new($v));
            format!("?{}", binds.len())
        }};
    }

    if let Some(kw) = &f.keyword {
        let pattern = format!("%{}%", escape_like(kw));
        let (title, company, skills) = (bind!(pattern.clone()), bind!(pattern.clone()), bind!(pattern));
        sql.push(format!("(jobs.title LIKE {title} ESCAPE '\\' OR jobs.company LIKE {company} ESCAPE '\\' OR jobs.skills_json LIKE {skills} ESCAPE '\\')"));
    }
    if let Some(city) = &f.city {
        let p = bind!(city.clone());
        sql.push(format!("jobs.city = {p}"));
    }
    if let Some(min) = f.salary_min_k {
        let p = bind!(min);
        sql.push(format!("jobs.salary_avg >= {p}"));
    }
    if let Some(max) = f.salary_max_k {
        let p = bind!(max);
        sql.push(format!("jobs.salary_avg <= {p}"));
    }
    if let Some(exp) = &f.experience {
        let p = bind!(exp.clone());
        sql.push(format!("jobs.experience = {p}"));
    }
    if let Some(level) = f.degree_min {
        // 没有学历门槛的岗位（「不限」/ 空）满足任何最低要求；片段是静态文本，直接拼进 SQL
        let likes = degree_fragments(level).iter().map(|frag| format!(" OR jobs.degree LIKE '%{frag}%'")).collect::<String>();
        sql.push(format!("(jobs.degree = '' OR jobs.degree LIKE '%不限%'{likes})"));
    }
    if let Some(min) = f.score_min {
        let p = bind!(min);
        sql.push(format!("jobs.coarse_score >= {p}"));
    }
    if f.only_new {
        sql.push("jobs.is_new = 1".to_owned());
    }
    if let Some(status) = &f.live_status {
        let p = bind!(status.clone());
        sql.push(format!("jobs.live_status = {p}"));
    }
    if let Some(after) = &f.first_seen_after {
        let p = bind!(after.clone());
        sql.push(format!("jobs.first_seen_at >= {p}"));
    }
    if let Some(before) = &f.first_seen_before {
        let p = bind!(before.clone());
        sql.push(format!("jobs.first_seen_at <= {p}"));
    }
    if f.candidates_only {
        sql.push("EXISTS (SELECT 1 FROM candidates c WHERE c.job_id = jobs.id AND c.project_id = jobs.project_id)".to_owned());
    }
    (sql.join(" AND "), binds)
}

/// 游标条件（接在 [`list_where`] 之后，绑定值继续编号）：`(排序键, id)` 之后的行；没有游标时为空串。
fn cursor_clause(f: &JobFilter, binds: &mut Vec<Box<dyn rusqlite::ToSql>>) -> String {
    let Some(cursor) = &f.cursor else { return String::new() };
    macro_rules! bind {
        ($v:expr) => {{
            binds.push(Box::new($v));
            format!("?{}", binds.len())
        }};
    }
    let col = f.sort.key_column();
    let id = bind!(cursor.id);
    let cond = match &cursor.key {
        // `DESC` 下空键排在所有有值行之后：带上 `IS NULL`，否则翻到最后一个有值行就提前结束
        Some(CursorKey::Text(k)) => {
            let (a, b) = (bind!(k.clone()), bind!(k.clone()));
            format!("({col} < {a} OR ({col} = {b} AND jobs.id < {id}) OR {col} IS NULL)")
        }
        Some(CursorKey::Num(k)) => {
            let (a, b) = (bind!(*k), bind!(*k));
            format!("({col} < {a} OR ({col} = {b} AND jobs.id < {id}) OR {col} IS NULL)")
        }
        // 已翻到排序键为空的尾段：只剩 id 倒序
        None => format!("({col} IS NULL AND jobs.id < {id})"),
    };
    format!(" AND {cond}")
}

/// `LIKE` 通配符转义（配合 `ESCAPE '\'`）：`%`、`_` 与转义符本身。
fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn json_text(v: &impl Serialize) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".to_owned())
}

fn parse_json<T: DeserializeOwned>(text: &Option<String>, default: T) -> T {
    text.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(default)
}

fn row_to_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobRow> {
    let skills_json: Option<String> = r.get(14)?;
    let welfare_json: Option<String> = r.get(15)?;
    let brand_json: Option<String> = r.get(16)?;
    let hr_json: Option<String> = r.get(17)?;
    let coarse_reasons_json: Option<String> = r.get(22)?;
    let agent_assessment_json: Option<String> = r.get(25)?;
    let agent_assessment: Option<Value> = agent_assessment_json.as_deref().and_then(|s| serde_json::from_str(s).ok());
    let raw_json: Option<String> = r.get(31)?;
    Ok(JobRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        boss_job_id: r.get(2)?,
        encrypt_job_id: r.get(3)?,
        similarity_key: r.get(4)?,
        title: r.get(5)?,
        company: r.get(6)?,
        city: r.get(7)?,
        district: r.get(8)?,
        salary_text: r.get(9)?,
        salary_avg: r.get(10)?,
        salary_tier: r.get(11)?,
        experience: r.get(12)?,
        degree: r.get(13)?,
        // JSON 列只由本进程写入；解析失败按空处理而不是让整行读取失败
        skills: parse_json(&skills_json, Vec::new()),
        welfare: parse_json(&welfare_json, Vec::new()),
        brand: parse_json(&brand_json, Value::Null),
        hr: parse_json(&hr_json, Value::Null),
        description: r.get(18)?,
        url: r.get(19)?,
        security_id: r.get(20)?,
        coarse_score: r.get(21)?,
        coarse_reasons: parse_json(&coarse_reasons_json, Value::Null),
        coarse_confidence: r.get(23)?,
        fit_level: r.get(24)?,
        agent_assessment,
        live_status: r.get(26)?,
        is_new: r.get::<_, i64>(27)? != 0,
        first_seen_at: r.get(28)?,
        last_seen_at: r.get(29)?,
        crawled_at: r.get(30)?,
        raw_json: parse_json(&raw_json, Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::config::CollectionConfig;
    use crate::jobs::normalize::normalize;
    use crate::scoring::coarse::CoarseScorer;
    use crate::storage::Db;
    use crate::storage::repos::projects::ProjectRepo;
    use crate::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
    use serde_json::json;

    /// `jobs.project_id` 有外键：先建两个方向。
    fn seed_projects(c: &Connection) -> rusqlite::Result<()> {
        ProjectRepo::insert(c, "后端", "projects/p_1", "{}", "2026-01-01T00:00:00Z")?;
        ProjectRepo::insert(c, "前端", "projects/p_2", "{}", "2026-01-01T00:00:00Z")?;
        Ok(())
    }

    /// 一条合法的 `JobItem`（`desc` 恰好 `desc_len` 个字），经 [`normalize`] 得到 [`NewJob`]。
    fn new_job(id: &str, title: &str, company: &str, desc_len: usize) -> NewJob {
        new_job_with(id, title, company, desc_len, &CollectionConfig::default())
    }

    fn new_job_with(id: &str, title: &str, company: &str, desc_len: usize, cfg: &CollectionConfig) -> NewJob {
        let item = JobItem {
            boss_job_id: id.into(),
            encrypt_job_id: format!("e-{id}"),
            title: title.into(),
            company: company.into(),
            city: "上海".into(),
            district: "浦东新区".into(),
            salary: "15-25K·14薪".into(),
            exp: "3-5年".into(),
            edu: "本科".into(),
            desc: "岗".repeat(desc_len),
            url: format!("https://www.zhipin.com/job_detail/e-{id}.html"),
            security_id: format!("s-{id}"),
            skills: vec!["Rust".into(), "Tokio".into()],
            welfare: vec!["五险一金".into()],
            brand: Brand { industry: "互联网".into(), scale: "100-499人".into(), stage: "不需要融资".into() },
            hr: Hr { name: "王女士".into(), title: "HR".into() },
            live_status: LiveStatus::Open,
            raw: json!({ "id": id }),
        };
        normalize(&item, cfg, None).unwrap()
    }

    /// 方向关键词只有 Rust：标题 / 技能命中即覆盖 1.0 → 5.0 优先查看。
    fn rust_cfg() -> CollectionConfig {
        CollectionConfig { keywords: vec!["Rust".into()], ..Default::default() }
    }

    const T1: &str = "2026-01-01T00:00:00Z";
    const T2: &str = "2026-01-02T00:00:00Z";

    #[test]
    fn upsert_inserts_then_updates_keeping_first_seen_and_is_new() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            seed_projects(c)?;
            let first = JobRepo::upsert_batch(c, 1, &[new_job("a", "Rust 开发", "某公司", 120), new_job("b", "Go 开发", "某公司", 120)], T1)?;
            assert_eq!(first, UpsertStats { inserted: 2, updated: 0 });

            let a = JobRepo::get_by_boss_id(c, 1, "a")?.unwrap();
            assert_eq!(JobRepo::get(c, a.id)?.unwrap(), a);
            assert_eq!((a.project_id, a.boss_job_id.as_str(), a.encrypt_job_id.as_deref()), (1, "a", Some("e-a")));
            assert_eq!((a.title.as_str(), a.company.as_str(), a.city.as_str()), ("Rust 开发", "某公司", "上海"));
            assert_eq!((a.salary_text.as_str(), a.salary_avg, a.salary_tier.as_deref()), ("15-25K·14薪", Some(23.3), Some("15-30K")));
            assert_eq!((a.skills.clone(), a.welfare.clone()), (vec!["Rust".to_owned(), "Tokio".to_owned()], vec!["五险一金".to_owned()]));
            assert_eq!(a.brand, json!({ "industry": "互联网", "scale": "100-499人", "stage": "不需要融资" }));
            assert_eq!(a.hr, json!({ "name": "王女士", "title": "HR" }));
            assert_eq!(a.raw_json, json!({ "id": "a" }));
            assert_eq!((a.live_status.as_str(), a.is_new), ("open", true));
            assert_eq!((a.first_seen_at.as_deref(), a.last_seen_at.as_deref(), a.crawled_at.as_deref()), (Some(T1), Some(T1), Some(T1)));
            // 粗评分随行写入：默认配置没有可比对的维度 → 1.0 低相关、low；解释 JSON 不含独立列的三项
            assert_eq!((a.coarse_score, a.coarse_confidence.as_deref(), a.fit_level.as_deref()), (Some(1.0), Some("low"), Some("低相关")));
            assert_eq!(a.coarse_reasons["version"], 2);
            assert_eq!(a.coarse_reasons["experience"], "unknown");
            assert_eq!(a.coarse_reasons["reasons"][0], "经验要求或档案经历信息不足");
            for key in ["score", "confidence", "fit_level"] {
                assert!(a.coarse_reasons.get(key).is_none(), "{key}");
            }
            assert_eq!(JobRepo::count(c, 1)?, 2);

            // 查看详情清零新标记；幂等
            assert_eq!(JobRepo::clear_is_new(c, a.id)?, 1);
            assert_eq!(JobRepo::clear_is_new(c, a.id)?, 0);

            // 第二次采集：a 涨薪 + 标题变化 + JD 更长 + live_status 未知；b 的 JD 更短 + 已下线
            let mut a2 = new_job_with("a", "资深 Rust 开发", "某公司", 150, &rust_cfg());
            a2.salary_text = "30-40K".into();
            a2.salary_avg = Some(35.0);
            a2.salary_tier = Some("30-50K");
            a2.live_status = LiveStatus::Unknown;
            let mut b2 = new_job("b", "Go 开发", "某公司", 101);
            b2.live_status = LiveStatus::Closed;
            assert_eq!(JobRepo::upsert_batch(c, 1, &[a2, b2], T2)?, UpsertStats { inserted: 0, updated: 2 });

            let a = JobRepo::get_by_boss_id(c, 1, "a")?.unwrap();
            assert_eq!((a.title.as_str(), a.salary_avg, a.salary_tier.as_deref()), ("资深 Rust 开发", Some(35.0), Some("30-50K")));
            assert_eq!(a.description.chars().count(), 150);
            assert_eq!((a.live_status.as_str(), a.is_new), ("open", false));
            assert_eq!((a.first_seen_at.as_deref(), a.last_seen_at.as_deref(), a.crawled_at.as_deref()), (Some(T1), Some(T2), Some(T2)));
            // 评分列取最新一次（a 用带关键词的配置重算 → 5.0 优先查看），未重算的 b 保持原值
            assert_eq!((a.coarse_score, a.fit_level.as_deref()), (Some(5.0), Some("优先查看")));
            assert_eq!(a.coarse_reasons["matched_terms"], json!(["Rust"]));
            let b = JobRepo::get(c, JobRepo::get_by_boss_id(c, 1, "b")?.unwrap().id)?.unwrap();
            assert_eq!(b.description.chars().count(), 120);
            assert_eq!((b.live_status.as_str(), b.is_new), ("closed", true));
            assert_eq!(b.first_seen_at.as_deref(), Some(T1));
            assert_eq!((b.coarse_score, b.fit_level.as_deref()), (Some(1.0), Some("低相关")));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn same_company_title_city_with_different_ids_stay_separate() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            seed_projects(c)?;
            let (x, y) = (new_job("x", "后端工程师", "某公司", 120), new_job("y", "后端工程师", "某公司", 120));
            assert_eq!(x.similarity_key, y.similarity_key);
            assert_eq!(JobRepo::upsert_batch(c, 1, &[x, y], T1)?, UpsertStats { inserted: 2, updated: 0 });
            // AC-02-6：同公司 + 同标题 + 同城市，不同 boss_job_id 各占一行
            assert_eq!(JobRepo::count(c, 1)?, 2);
            let keys: Vec<Option<String>> = (1..=2).map(|id| JobRepo::get(c, id).unwrap().unwrap().similarity_key).collect();
            assert_eq!(keys[0], keys[1]);
            assert!(keys[0].is_some());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn batch_duplicates_empty_batches_and_project_isolation() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            seed_projects(c)?;
            // 同批重复只取第一条，不计入任一数
            let batch = [new_job("a", "Rust", "某公司", 120), new_job("a", "Rust 二", "某公司", 130), new_job("b", "Go", "某公司", 120)];
            assert_eq!(JobRepo::upsert_batch(c, 1, &batch, T1)?, UpsertStats { inserted: 2, updated: 0 });
            assert_eq!(JobRepo::get_by_boss_id(c, 1, "a")?.unwrap().title, "Rust");
            assert_eq!(JobRepo::upsert_batch(c, 1, &[], T2)?, UpsertStats::default());

            // 已存在判定只看本方向
            let ids = vec!["a", "b", "zzz"];
            let mut found: Vec<String> = JobRepo::existing_boss_ids(c, 1, &ids)?.into_iter().collect();
            found.sort();
            assert_eq!(found, vec!["a".to_owned(), "b".to_owned()]);
            assert!(JobRepo::existing_boss_ids(c, 2, &ids)?.is_empty());
            assert!(JobRepo::existing_boss_ids(c, 1, &[])?.is_empty());

            // 方向隔离：同一 boss_job_id 在方向 2 是新行；查询互不可见
            assert_eq!(JobRepo::upsert_batch(c, 2, &[new_job("a", "Rust", "某公司", 120)], T2)?, UpsertStats { inserted: 1, updated: 0 });
            assert_eq!((JobRepo::count(c, 1)?, JobRepo::count(c, 2)?), (2, 1));
            assert_eq!(JobRepo::get_by_boss_id(c, 2, "a")?.unwrap().project_id, 2);
            assert!(JobRepo::get_by_boss_id(c, 2, "b")?.is_none());
            assert!(JobRepo::get(c, 99)?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn existing_boss_ids_chunks_long_lists() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            seed_projects(c)?;
            let jobs: Vec<NewJob> = (0..IN_CHUNK + 5).map(|i| new_job(&format!("j{i}"), "Rust", "某公司", 120)).collect();
            assert_eq!(JobRepo::upsert_batch(c, 1, &jobs, T1)?.inserted as usize, IN_CHUNK + 5);
            let ids: Vec<String> = (0..IN_CHUNK + 5).map(|i| format!("j{i}")).chain(["nope".to_owned()]).collect();
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            assert_eq!(JobRepo::existing_boss_ids(c, 1, &refs)?.len(), IN_CHUNK + 5);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn boss_ids_returns_most_recently_seen_first_and_honours_cap() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            seed_projects(c)?;
            JobRepo::upsert_batch(c, 1, &[new_job("a", "Rust", "某公司", 120), new_job("b", "Go", "某公司", 120), new_job("c", "Java", "某公司", 120)], T1)?;
            // b 在第二轮又出现 → 最近见过，排最前
            JobRepo::upsert_batch(c, 1, &[new_job("b", "Go", "某公司", 120)], T2)?;
            assert_eq!(JobRepo::boss_ids(c, 1, 10)?, vec!["b".to_owned(), "c".to_owned(), "a".to_owned()]);
            assert_eq!(JobRepo::boss_ids(c, 1, 2)?, vec!["b".to_owned(), "c".to_owned()]);
            assert!(JobRepo::boss_ids(c, 1, 0)?.is_empty());
            // 方向隔离
            assert!(JobRepo::boss_ids(c, 2, 10)?.is_empty());
            assert_eq!(EXISTING_CAP, 5000);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn rescore_round_trip_and_assessments_leave_each_other_alone() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            seed_projects(c)?;
            JobRepo::upsert_batch(c, 1, &[new_job("a", "Rust 开发", "某公司", 120), new_job("b", "Go 开发", "某公司", 120)], T1)?;
            let (a, b) = (JobRepo::get_by_boss_id(c, 1, "a")?.unwrap().id, JobRepo::get_by_boss_id(c, 1, "b")?.unwrap().id);

            // 分块读取：精简行 + 粗评分输入
            let page = JobRepo::list_for_rescore(c, 1, 0, 10)?;
            assert_eq!(page.iter().map(|r| r.id).collect::<Vec<_>>(), [a, b]);
            let first = &page[0];
            assert_eq!((first.title.as_str(), first.salary_avg, first.experience.as_str(), first.degree.as_str()), ("Rust 开发", Some(23.3), "3-5年", "本科"));
            assert_eq!(
                (first.skills.clone(), first.coarse_score, first.coarse_confidence.as_deref(), first.fit_level.as_deref()),
                (vec!["Rust".to_owned(), "Tokio".to_owned()], Some(1.0), Some("low"), Some("低相关"))
            );
            let input = first.coarse_input();
            assert_eq!((input.title, input.salary_avg_k, input.skills.len(), input.description.chars().count()), ("Rust 开发", Some(23.3), 2, 120));
            assert_eq!(JobRepo::list_for_rescore(c, 1, a, 10)?.iter().map(|r| r.id).collect::<Vec<_>>(), [b]);
            assert!(JobRepo::list_for_rescore(c, 1, b, 10)?.is_empty());
            assert!(JobRepo::list_for_rescore(c, 2, 0, 10)?.is_empty());
            assert_eq!(JobRepo::list_for_rescore(c, 1, 0, 1)?.len(), 1);

            // 用带关键词的配置重评：changed 按「评分四列（分数 / 理由 / 置信度 / 等级）是否变化」计
            let cfg = rust_cfg();
            let scorer = CoarseScorer::new(&cfg.keywords, cfg.min_salary, None);
            let rescored: Vec<(i64, CoarseScore)> = page.iter().map(|r| (r.id, scorer.score(&r.coarse_input()))).collect();
            let before: Vec<bool> = page.iter().zip(&rescored).map(|(r, (_, s))| r.same_scores(s)).collect();
            assert_eq!(before, [false, false]);
            assert_eq!(JobRepo::update_scores(c, 2, &rescored)?, 0);
            assert_eq!(JobRepo::update_scores(c, 1, &rescored)?, 2);
            let a_row = JobRepo::get(c, a)?.unwrap();
            assert_eq!((a_row.coarse_score, a_row.fit_level.as_deref()), (Some(5.0), Some("优先查看")));
            assert_eq!(a_row.coarse_reasons["matched_terms"], json!(["Rust"]));
            let page = JobRepo::list_for_rescore(c, 1, 0, 10)?;
            assert!(page.iter().zip(&rescored).all(|(r, (_, s))| r.same_scores(s)));
            assert_eq!(JobRepo::update_scores(c, 1, &[])?, 0);

            // 评估单独写入；只影响本方向存在的岗位
            assert_eq!(JobRepo::update_assessments(c, 1, &[(a, json!({ "verdict": "recommend" })), (999, json!({}))])?, 1);
            assert_eq!(JobRepo::get(c, a)?.unwrap().agent_assessment, Some(json!({ "verdict": "recommend" })));
            assert!(JobRepo::get(c, b)?.unwrap().agent_assessment.is_none());
            assert_eq!(JobRepo::update_assessments(c, 2, &[(a, json!({}))])?, 0);

            // 再刷新 / 再重评都不碰评估
            JobRepo::upsert_batch(c, 1, &[new_job("a", "Rust 开发", "某公司", 130)], T2)?;
            assert_eq!(JobRepo::get(c, a)?.unwrap().agent_assessment, Some(json!({ "verdict": "recommend" })));
            let page = JobRepo::list_for_rescore(c, 1, 0, 10)?;
            let again: Vec<(i64, CoarseScore)> = page.iter().map(|r| (r.id, scorer.score(&r.coarse_input()))).collect();
            assert_eq!(JobRepo::update_scores(c, 1, &again)?, 2);
            assert_eq!(JobRepo::get(c, a)?.unwrap().agent_assessment, Some(json!({ "verdict": "recommend" })));

            // list_by_ids：缺席的 id 不补位；方向隔离；跨分块也能取全
            let rows = JobRepo::list_by_ids(c, 1, &[b, 999, a])?;
            assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [a, b]);
            assert!(JobRepo::list_by_ids(c, 2, &[a])?.is_empty());
            assert!(JobRepo::list_by_ids(c, 1, &[])?.is_empty());
            let many: Vec<NewJob> = (0..IN_CHUNK + 5).map(|i| new_job(&format!("j{i}"), "Rust", "某公司", 120)).collect();
            JobRepo::upsert_batch(c, 1, &many, T2)?;
            let ids: Vec<i64> = JobRepo::list_for_rescore(c, 1, 0, 10_000)?.iter().map(|r| r.id).collect();
            assert!(ids.len() > IN_CHUNK);
            assert_eq!(JobRepo::list_by_ids(c, 1, &ids)?.len(), ids.len());
            Ok(())
        })
        .unwrap();
    }
}
