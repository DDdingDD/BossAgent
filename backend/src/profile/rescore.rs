//! 岗位重评分（ADR-013 方案 b；ARCH §7.8、§13）：档案项发生变化（确认 / 拒绝 / 编辑 / 合并 / 拆分）后，按方向去抖
//! 500 ms，用「已确认画像 + 采集配置」对全库岗位重做粗评分。分块 500 行 / 次 `with_conn`：幂等，可与采集入库等其他
//! 写入交错。只有评分四列（分数 / 理由 / 置信度 / 等级）有变化的行才计入 `changed`；`changed == 0` 时不审计、不发事件。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::Connection;
use serde_json::json;

use crate::bus::{KIND_JOBS_UPDATED, KIND_PROFILE_UPDATED};
use crate::error::AppError;
use crate::jobs::config;
use crate::profile::summary;
use crate::scoring::coarse::{CoarseScore, CoarseScorer, ProfileSummary};
use crate::state::AppState;
use crate::storage::repos::jobs::JobRepo;
use crate::storage::repos::profile::ProfileItemRepo;

/// 审计动作：一次重评改变了 `n` 条岗位的评分。
pub const AUDIT_RESCORE: &str = "profile.rescore";
/// 去抖窗口：窗口内的多次档案变更合并为一次全库重评。
pub const DEBOUNCE: Duration = Duration::from_millis(500);
/// 每个 `with_conn` 分块处理的行数。
pub const CHUNK: usize = 500;

/// 一次重评的结果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RescoreOutcome {
    /// 重新打分的行数（跳过时为 0）。
    pub scored: usize,
    /// 评分四列（分数 / 理由 / 置信度 / 等级）发生变化的行数。
    pub changed: usize,
    /// 是否带已确认画像。
    pub with_profile: bool,
}

/// 重评的输入：采集配置 + 已确认画像。输入相同则结果必然相同，调度器据此跳过。
#[derive(Debug, Clone, PartialEq)]
struct ScoringInputs {
    profile: Option<ProfileSummary>,
    keywords: Vec<String>,
    min_salary: Option<f64>,
}

impl ScoringInputs {
    async fn load(state: &AppState, project_id: i64) -> Result<Self, AppError> {
        let project = state.require_project(project_id).await?;
        let cfg = config::parse_lenient_json(&project.config_json);
        let profile = state.db.with_conn(move |c| summary::confirmed_summary(c, project_id)).await?;
        Ok(Self { profile, keywords: cfg.keywords, min_salary: cfg.min_salary })
    }

    fn scorer(&self) -> CoarseScorer<'_> {
        CoarseScorer::new(&self.keywords, self.min_salary, self.profile.as_ref())
    }
}

/// 立即重评一个方向的全库岗位（不经调度器；基准与测试用）。
pub async fn run_now(state: &AppState, project_id: i64) -> Result<RescoreOutcome, AppError> {
    let inputs = ScoringInputs::load(state, project_id).await?;
    score_all(state, project_id, &inputs).await
}

/// 全库重评：按 [`CHUNK`] 分块读 → 打分 → 只写回有变化的行；有变化才审计并发事件。
async fn score_all(state: &AppState, project_id: i64, inputs: &ScoringInputs) -> Result<RescoreOutcome, AppError> {
    let mut outcome = RescoreOutcome { with_profile: inputs.profile.is_some(), ..Default::default() };
    let mut after_id = 0;
    loop {
        // 连接在阻塞线程上使用：输入按值搬入，评分器在其上借用
        let chunk = inputs.clone();
        let (scored, changed, last_id) = state
            .db
            .with_conn(move |c| {
                let scorer = chunk.scorer();
                rescore_chunk(c, project_id, after_id, &scorer)
            })
            .await?;
        outcome.scored += scored;
        outcome.changed += changed;
        match last_id {
            Some(last) if scored == CHUNK => after_id = last,
            _ => break,
        }
    }
    if outcome.changed > 0 {
        publish(state, project_id, &outcome).await?;
    }
    Ok(outcome)
}

/// 审计 + 事件：`profile.updated{reason:"rescore"}`（档案页刷新摘要）与 `jobs.updated{reason:"rescore"}`（岗位页刷新列表）。
async fn publish(state: &AppState, project_id: i64, outcome: &RescoreOutcome) -> Result<(), AppError> {
    let target = project_id.to_string();
    state
        .audit
        .record(
            AUDIT_RESCORE,
            Some(&target),
            Some(project_id),
            None,
            "ok",
            json!({ "scored": outcome.scored, "changed": outcome.changed, "with_profile": outcome.with_profile }),
        )
        .await?;
    let counts = state.db.with_conn(move |c| ProfileItemRepo::counts(c, project_id)).await?;
    state.bus.publish(KIND_PROFILE_UPDATED, Some(project_id), json!({ "reason": "rescore", "counts": counts }));
    state.bus.publish(
        KIND_JOBS_UPDATED,
        Some(project_id),
        json!({ "reason": "rescore", "inserted": 0, "updated": outcome.changed, "rejected": 0 }),
    );
    Ok(())
}

/// 一个分块的重评（调用方持有连接）：读 → 打分 → 只写回评分四列（分数 / 理由 / 置信度 / 等级）有变化的行。
/// 返回（读取行数，变化行数，最后一行 id）。
pub(crate) fn rescore_chunk(
    conn: &Connection,
    project_id: i64,
    after_id: i64,
    scorer: &CoarseScorer<'_>,
) -> rusqlite::Result<(usize, usize, Option<i64>)> {
    let rows = JobRepo::list_for_rescore(conn, project_id, after_id, CHUNK)?;
    let last_id = rows.last().map(|row| row.id);
    let mut changed: Vec<(i64, CoarseScore)> = Vec::new();
    for row in &rows {
        let score = scorer.score(&row.coarse_input());
        if !row.same_scores(&score) {
            changed.push((row.id, score));
        }
    }
    if !changed.is_empty() {
        JobRepo::update_scores(conn, project_id, &changed)?;
    }
    Ok((rows.len(), changed.len(), last_id))
}

/// 每方向去抖的重评调度器（`AppState.rescore`）。
#[derive(Debug, Default)]
pub struct RescoreScheduler {
    /// 待处理的方向 → 最新一代代号（`schedule` 每次递增；旧代号的任务醒来后自行退出）。
    pending: Mutex<HashMap<i64, u64>>,
    /// 上次完成重评时的输入；再次调度时输入未变则跳过（重启后缓存为空，首次变更会做一次全量兜底）。
    done: Mutex<HashMap<i64, ScoringInputs>>,
    /// 方向 → 串行化重评的异步锁。
    locks: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    generation: AtomicU64,
}

impl RescoreScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// 安排一次去抖重评：[`DEBOUNCE`] 内的多次变更合并为一次全库重评。失败只记日志（重评是尽力而为的派生工作）。
    pub fn schedule(self: &Arc<Self>, state: &AppState, project_id: i64) {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.pending.lock().expect("rescore pending lock").insert(project_id, generation);
        let (scheduler, state) = (Arc::clone(self), state.clone());
        tokio::spawn(async move {
            tokio::time::sleep(DEBOUNCE).await;
            if !scheduler.take_pending(project_id, generation) {
                return;
            }
            if let Err(e) = scheduler.execute(&state, project_id).await {
                tracing::warn!("岗位重评失败（方向 {project_id}）：{e}");
            }
        });
    }

    /// 立即执行所有待处理方向的重评（关闭前落盘与测试用）；休眠中的去抖任务醒来后会发现无事可做。
    /// 逐个方向执行，首个失败的错误在其余方向执行完后返回。
    pub async fn flush(self: &Arc<Self>, state: &AppState) -> Result<Vec<(i64, RescoreOutcome)>, AppError> {
        let project_ids: Vec<i64> = {
            let mut pending = self.pending.lock().expect("rescore pending lock");
            let ids = pending.keys().copied().collect();
            pending.clear();
            ids
        };
        let (mut out, mut first_err) = (Vec::new(), None);
        for project_id in project_ids {
            match self.execute(state, project_id).await {
                Ok(outcome) => out.push((project_id, outcome)),
                Err(e) if first_err.is_none() => first_err = Some(e),
                Err(_) => {}
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// 该代号是否仍是方向的最新待处理代号；是则取走（同代号的休眠任务与 [`Self::flush`] 只有一方执行）。
    fn take_pending(&self, project_id: i64, generation: u64) -> bool {
        let mut pending = self.pending.lock().expect("rescore pending lock");
        if pending.get(&project_id) == Some(&generation) {
            pending.remove(&project_id);
            true
        } else {
            false
        }
    }

    /// 同一方向的重评串行执行（长跑未结束时到来的下一次调度排队在后）；输入与上次完成时相同则跳过。
    async fn execute(self: &Arc<Self>, state: &AppState, project_id: i64) -> Result<RescoreOutcome, AppError> {
        let lock = self.lock_for(project_id);
        let _guard = lock.lock().await;
        let inputs = ScoringInputs::load(state, project_id).await?;
        if self.done.lock().expect("rescore done lock").get(&project_id) == Some(&inputs) {
            return Ok(RescoreOutcome { with_profile: inputs.profile.is_some(), ..Default::default() });
        }
        let outcome = score_all(state, project_id, &inputs).await?;
        self.done.lock().expect("rescore done lock").insert(project_id, inputs);
        Ok(outcome)
    }

    fn lock_for(self: &Arc<Self>, project_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.lock().expect("rescore locks").entry(project_id).or_default().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::config::CollectionConfig;
    use crate::scoring::coarse::{CONFIDENCE_LOW, CONFIDENCE_MEDIUM};
    use crate::storage::Db;
    use crate::storage::repos::projects::ProjectRepo;
    use crate::tasks::collection::prepare;
    use serde_json::Value;

    const T: &str = "2026-01-01T00:00:00Z";
    const KEYWORDS: [&str; 1] = ["Rust"];

    /// 经真实的校验 / 规范化入库（无画像）。
    fn seed(db: &Db, items: &[Value]) -> i64 {
        db.with_conn_blocking(move |c| {
            let project_id = ProjectRepo::create(c, "后端", "{}", T)?;
            let cfg =
                CollectionConfig { keywords: KEYWORDS.iter().map(|k| (*k).to_owned()).collect(), ..Default::default() };
            let prepared = prepare(items, &cfg, &HashMap::new(), None);
            assert_eq!(prepared.jobs.len(), items.len(), "夹具条目应全部合法");
            JobRepo::upsert_batch(c, project_id, &prepared.jobs, T)?;
            Ok(project_id)
        })
        .unwrap()
    }

    /// 对 `after_id` 之后的一页重评，返回（读取行数，变化行数，最后一行 id）。
    fn score(db: &Db, project_id: i64, profile: Option<ProfileSummary>, after_id: i64) -> (usize, usize, Option<i64>) {
        db.with_conn_blocking(move |c| {
            let inputs = ScoringInputs {
                profile,
                keywords: KEYWORDS.iter().map(|k| (*k).to_owned()).collect(),
                min_salary: None,
            };
            rescore_chunk(c, project_id, after_id, &inputs.scorer())
        })
        .unwrap()
    }

    /// `boss_job_id → （分数，置信度）`。
    fn scores(db: &Db, project_id: i64) -> Vec<(String, Option<f64>, Option<String>)> {
        db.with_conn_blocking(move |c| {
            Ok(JobRepo::list_for_rescore(c, project_id, 0, 10)?
                .into_iter()
                .map(|r| (r.title, r.coarse_score, r.coarse_confidence))
                .collect())
        })
        .unwrap()
    }

    fn item(id: &str, title: &str, skills: &[&str]) -> Value {
        json!({
            "boss_job_id": id, "encrypt_job_id": id, "title": title, "company": "某公司", "city": "上海", "district": "浦东新区",
            "salary": "15-25K", "exp": "3-5年", "edu": "本科", "desc": "岗".repeat(120),
            "url": format!("https://www.zhipin.com/job_detail/{id}.html"), "security_id": format!("s-{id}"),
            "skills": skills, "welfare": ["五险一金"],
            "brand": { "industry": "互联网", "scale": "100-499人", "stage": "不需要融资" },
            "hr": { "name": "王女士", "title": "HR" }, "live_status": "open", "raw": {}
        })
    }

    fn profile() -> ProfileSummary {
        ProfileSummary { skills: vec!["Rust".into()], years: Some(5.0), education: Some(4) }
    }

    #[test]
    fn rescore_chunk_only_writes_rows_whose_scoring_columns_changed_and_pages_by_id() {
        let db = Db::open_in_memory().unwrap();
        let items = [
            item("a", "Rust 开发工程师", &["Rust"]),
            item("b", "Go 开发", &["Go"]),
            item("c", "Rust 实习生", &["Rust"]),
        ];
        let project_id = seed(&db, &items);

        // 无画像：与入库评分逐列相同 → 不写回
        assert_eq!(score(&db, project_id, None, 0), (3, 0, Some(3)));

        // 有画像：置信度 low → medium，三行都变化；再评一次 → 0（幂等）
        assert_eq!(score(&db, project_id, Some(profile()), 0), (3, 3, Some(3)));
        assert_eq!(score(&db, project_id, Some(profile()), 0), (3, 0, Some(3)));
        // 续读：最后一行之后为空
        assert_eq!(score(&db, project_id, Some(profile()), 3), (0, 0, None));

        // Rust 岗位技能覆盖 1.0、Go 岗位 0；年限 / 学历门槛均匹配 → 5.0 / 3.0，置信度 medium
        let rows = scores(&db, project_id);
        assert_eq!(
            rows.iter().map(|r| (r.1, r.2.as_deref())).collect::<Vec<_>>(),
            [
                (Some(5.0), Some(CONFIDENCE_MEDIUM)),
                (Some(3.0), Some(CONFIDENCE_MEDIUM)),
                (Some(5.0), Some(CONFIDENCE_MEDIUM))
            ]
        );

        // 去掉学历：Rust 岗位的分数 / 置信度 / 等级都不变，但门槛与理由码要跟上画像 → 仍算变化并写回
        let no_degree = ProfileSummary { skills: vec!["Rust".into()], years: Some(5.0), education: None };
        assert_eq!(score(&db, project_id, Some(no_degree), 0), (3, 3, Some(3)));
        let a = reasons(&db, "a");
        assert_eq!((a["education"].as_str(), scores(&db, project_id)[0].1), (Some("unknown"), Some(5.0)));
        assert!(a["reason_codes"].as_array().unwrap().contains(&json!("education_unknown")), "{a}");

        // 去掉画像 → 回到入库时的 low 置信度
        assert_eq!(score(&db, project_id, None, 0).1, 3);
        assert!(scores(&db, project_id).iter().all(|r| r.2.as_deref() == Some(CONFIDENCE_LOW)));
    }

    /// `boss_job_id` 对应岗位当前的 `coarse_reasons`。
    fn reasons(db: &Db, boss_job_id: &str) -> Value {
        db.with_conn_blocking(move |c| Ok(JobRepo::get_by_boss_id(c, 1, boss_job_id)?.unwrap().coarse_reasons)).unwrap()
    }
}
