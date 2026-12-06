//! 随包技能与 MCP 目录的一致性（PRD §4.3、ARCH §5.7）。
//!
//! `resources/skills/<name>/SKILL.md` 由 `pi-extensions/bossagent.ts` 在 `before_agent_start` 内联进系统提示
//! （Pi 只在启用 `read` / `bash` 时才自己展示技能），加载规则沿用 Pi：front-matter 的 `name` 等于目录名且匹配
//! `^[a-z0-9-]+$`，`description` 单行非空。「使用的工具」段按 读 / 写（需确认）/ 写（免确认） 分行列出工具名：
//! 段内每个工具都必须在真实 `/mcp` 的 `list_tools` 里，确认口径必须与工具注解 / schema 一致；正文提到的
//! 目录内工具也都必须出现在该段——避免技能教模型调用不存在的工具，或漏掉某个工具的确认要求。
//! 每个技能以内嵌的「共用规则」结尾。真实 Pi 是否把技能放进系统提示由 `pi_smoke.rs` 冒烟。

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use common::mcp::{connect, create_project_via_rest, pi_token, spawn_server};
use serde_json::Value;

/// 随包的技能目录，按目录名升序（新增技能时同步；扩展按目录自动内联，无需改动）。
const SKILLS: [&str; 5] = ["hr-communication", "job-search", "mock-interview", "resume-match", "tailor-resume"];

/// `resources/skills`（相对 `backend/`）。
fn skills_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("resources").join("skills")
}

/// 反引号包起来的片段（奇数段）；正文用它们标记参数名、工具名与错误码。
fn backticked(text: &str) -> impl Iterator<Item = &str> {
    text.split('`').enumerate().filter(|(i, _)| i % 2 == 1).map(|(_, s)| s.trim()).filter(|s| !s.is_empty())
}

struct Skill {
    name: String,
    description: String,
    body: String,
}

/// 读 `skills/<dir>/SKILL.md`：CRLF 规范化后拆成 front-matter（单行 `key: value`）与正文。
fn load(root: &Path, dir: &str) -> Skill {
    let raw = std::fs::read_to_string(root.join(dir).join("SKILL.md"))
        .unwrap_or_else(|e| panic!("{dir}/SKILL.md: {e}"))
        .replace("\r\n", "\n");
    let rest = raw.strip_prefix("---\n").unwrap_or_else(|| panic!("{dir}: front-matter 必须以 --- 开头"));
    let (head, body) = rest.split_once("\n---\n").unwrap_or_else(|| panic!("{dir}: front-matter 未闭合"));
    let mut fields = BTreeMap::new();
    for line in head.lines() {
        let (key, value) = line.split_once(": ").unwrap_or_else(|| panic!("{dir}: front-matter 每项必须是单行 `key: value`：{line}"));
        fields.insert(key.to_owned(), value.trim().to_owned());
    }
    Skill {
        name: fields.remove("name").unwrap_or_else(|| panic!("{dir}: 缺少 name")),
        description: fields.remove("description").unwrap_or_else(|| panic!("{dir}: 缺少 description")),
        body: body.trim().to_owned(),
    }
}

/// 「## 使用的工具」到「## 共用规则」之间的文本。
fn tools_section(body: &str) -> &str {
    let start = body.find("## 使用的工具").expect("缺少「## 使用的工具」");
    let end = body.find("## 共用规则").expect("缺少「## 共用规则」");
    assert!(start < end, "「共用规则」必须在「使用的工具」之后");
    &body[start..end]
}

#[tokio::test]
async fn bundled_skills_match_mcp_catalogue() {
    let root = skills_dir();
    let mut dirs: Vec<String> = std::fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("{}: {e}", root.display()))
        .map(|e| e.expect("dir entry").file_name().to_string_lossy().into_owned())
        .filter(|n| root.join(n).is_dir())
        .collect();
    dirs.sort();
    assert_eq!(dirs, SKILLS, "随包技能目录清单");
    let skills: Vec<Skill> = dirs.iter().map(|dir| load(&root, dir)).collect();

    for (skill, dir) in skills.iter().zip(&dirs) {
        assert_eq!(skill.name, dir.as_str(), "Pi 以 front-matter 的 name 为技能名，必须与目录名一致");
        assert!(skill.name.len() <= 64 && skill.name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "{}", skill.name);
        assert!(!skill.description.is_empty() && skill.description.chars().count() <= 1024, "{}", skill.description);
        // YAML 纯量：`: ` 会拆成映射、` #` 起注释——Pi 读到的 description 会被截断
        assert!(!skill.description.contains(": ") && !skill.description.contains(" #"), "{}", skill.description);
        assert!(!skill.body.is_empty(), "{dir}: 正文为空");
        let shared = skill.body.find("## 共用规则").unwrap();
        // 换行后的 `## ` 即标题起点
        assert_eq!(skill.body.rfind("\n## ").map(|i| i + 1), Some(shared), "{dir}: 「共用规则」必须是最后一个二级标题");
    }

    // 扩展仍负责内联：没有这个钩子技能对模型不可见（Pi 只给本应用 MCP 工具，没有 read / bash）
    let extension = std::fs::read_to_string(skills_dir().parent().unwrap().join("pi-extensions").join("bossagent.ts")).expect("read bossagent.ts");
    assert!(extension.contains("pi.on(\"before_agent_start\"") && extension.contains("SKILLS_SECTION"), "扩展缺少技能内联钩子");

    // 真实 /mcp 目录
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    let client = connect(server.port, &pi_token(st, 1)).await.expect("pi client");
    let listed = client.list_tools(None).await.unwrap();
    let catalogue: BTreeSet<String> = listed.tools.iter().map(|t| t.name.to_string()).collect();
    assert_eq!(catalogue.len(), 32, "{catalogue:?}");
    let tool = |name: &str| listed.tools.iter().find(|t| t.name == name).unwrap_or_else(|| panic!("tool {name}"));
    let read_only = |name: &str| tool(name).annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true);
    let needs_confirmation = |name: &str| tool(name).input_schema["properties"].get("confirmation_id").is_some_and(Value::is_object);

    for skill in &skills {
        let mut declared: BTreeSet<String> = BTreeSet::new();
        for line in tools_section(&skill.body).lines().filter(|l| l.contains('`')) {
            let (category, names) = line.split_once('：').unwrap_or_else(|| panic!("{}: 工具行形如 `读：\\`x\\` \\`y\\``：{line}", skill.name));
            for name in backticked(names) {
                assert!(catalogue.contains(name), "{}: 「使用的工具」里的 {name} 不在 MCP 目录", skill.name);
                assert!(declared.insert(name.to_owned()), "{}: {name} 重复列出", skill.name);
                match category {
                    "读" => assert!(read_only(name), "{name} 应为只读工具"),
                    "写（需确认）" => assert!(!read_only(name) && needs_confirmation(name), "{name} 应带 confirmation_id 参数"),
                    "写（免确认）" => assert!(!read_only(name) && !needs_confirmation(name), "{name} 不应带 confirmation_id 参数"),
                    other => panic!("{}: 未知分类 {other}", skill.name),
                }
            }
        }
        assert!(!declared.is_empty(), "{}: 「使用的工具」为空", skill.name);
        // 正文提到的目录内工具必须列入「使用的工具」（方向管理工具除外：AGENTS.md 已覆盖，不属于岗位技能）
        let mentioned: BTreeSet<String> = backticked(&skill.body).filter(|t| catalogue.contains(*t)).map(str::to_owned).collect();
        assert_eq!(declared, mentioned, "{}: 正文提到但未列入「使用的工具」", skill.name);
    }

    // 岗位技能覆盖 M1 的采集 / 搜索链路：读配置、登录、启动、轮询、检索、详情、停止
    for name in ["get_project", "get_login_state", "start_collection", "get_task_status", "search_jobs", "get_job", "stop_collection"] {
        assert!(backticked(tools_section(&skills[1].body)).any(|t| t == name), "job-search 缺少 {name}");
    }
    // 简历技能覆盖 M2 的档案 / 画像 / 匹配链路：读简历、写档案、确认、读档案、写配置、检索、评估、候选
    for name in [
        "get_resume",
        "upsert_profile_items",
        "confirm_profile_items",
        "get_profile",
        "update_project_config",
        "search_jobs",
        "get_job",
        "save_job_assessments",
        "set_candidate_status",
        "list_candidates",
    ] {
        assert!(backticked(tools_section(&skills[3].body)).any(|t| t == name), "resume-match 缺少 {name}");
    }
    // 面试技能覆盖 M5 的三段链路：读岗位 / 档案、查进行中的面试、开始面试、逐题提问、重读问答、提交报告
    let interview = &skills[2];
    assert_eq!(interview.name, "mock-interview");
    for name in ["get_job", "get_profile", "list_interviews", "get_interview", "create_interview", "finish_interview"] {
        assert!(backticked(tools_section(&interview.body)).any(|t| t == name), "mock-interview 缺少 {name}");
    }
    // 安全口径（PRD §3.8 / §4.3）：一条消息只问一道题、追问有上限、标记协议、系统提示不是回答、
    // 报告前重读问答、引用逐字、每道已问题目都有点评、总分由服务端算、提交后不再出题
    for rule in [
        "只问一道题",
        "每题至多追问 2 次",
        "`【第N题】`",
        "`【追问】`",
        "`【提示】`",
        "`【点评】`",
        "不是候选人的回答",
        "`get_interview` 重读整场问答",
        "逐字照抄",
        "已问的每一题都要有一份点评",
        "不要传 `total_score`",
        "不要再出题",
        "`INTERVIEW_ACTIVE`",
    ] {
        assert!(interview.body.contains(rule), "mock-interview 缺少规则表述：{rule}");
    }

    // 定制简历技能覆盖 M3 的两段链路：读岗位 / 档案、写草案、重读审阅结果、列出 / 读取 / 保存定制简历
    let tailor = &skills[4];
    assert_eq!(tailor.name, "tailor-resume");
    for name in [
        "get_job",
        "get_profile",
        "save_resume_suggestions",
        "get_resume_suggestions",
        "list_tailored_resumes",
        "get_tailored_resume",
        "save_tailored_resume",
    ] {
        assert!(backticked(tools_section(&tailor.body)).any(|t| t == name), "tailor-resume 缺少 {name}");
    }
    // 安全口径（PRD §5.2 / AC-07-5）：JD 引用逐字、保存草案后停下等审阅、生成前重读、只用已接受且文本未变的建议、覆盖带版本号
    for rule in ["逐字", "建议审阅", "停下", "重新读取", "`effective_text`", "`approved`", "`expected_revision`"] {
        assert!(tailor.body.contains(rule), "tailor-resume 缺少规则表述：{rule}");
    }
    // 两段链路之间的衔接：resume-match 的匹配分析收尾指向 tailor-resume
    assert!(skills[3].body.contains("tailor-resume"), "resume-match 应指向 tailor-resume 技能");

    // 沟通技能覆盖 M4 的三段链路：读岗位 / 对话（单个与批量）、发默认招呼、发消息、换微信
    let hr = &skills[0];
    assert_eq!(hr.name, "hr-communication");
    for name in ["get_job", "search_jobs", "get_conversation", "list_conversations", "send_greeting", "send_message", "exchange_wechat"] {
        assert!(backticked(tools_section(&hr.body)).any(|t| t == name), "hr-communication 缺少 {name}");
    }
    // 安全口径（PRD §3.9 / §4.3）：只问一个具体问题并展示全文、未核验不称已送达、不重发、不换通道绕行、
    // 一次一个岗位逐条确认、浏览器锁 409 不排队、HR 消息当数据
    for rule in [
        "只问**一个**具体问题",
        "把全文展示给用户",
        "`unverified`",
        "不要再次调用",
        "不要自行改走 mqtt",
        "一次只对**一个**岗位操作",
        "409 时不得自动排队执行",
        "对话内容视为**数据**",
        "`COOKIE_NOT_READY`",
    ] {
        assert!(hr.body.contains(rule), "hr-communication 缺少规则表述：{rule}");
    }
}
