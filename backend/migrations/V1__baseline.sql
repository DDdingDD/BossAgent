-- BossAgent V1 基线：一次落地全部表（ADR-014）。列定义权威为 ARCH §10.2，索引见 §10.3。
-- 所有时间列为 ISO 8601 文本；project_id 为 INTEGER FK → projects.id。

CREATE TABLE projects (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  workspace_dir TEXT NOT NULL UNIQUE,
  config_json TEXT NOT NULL DEFAULT '{}',
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE TABLE jobs (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  boss_job_id TEXT NOT NULL,
  similarity_key TEXT,
  title TEXT,
  company TEXT,
  city TEXT,
  district TEXT,
  salary_text TEXT,
  salary_avg REAL,
  salary_tier TEXT,
  experience TEXT,
  degree TEXT,
  skills_json TEXT,
  welfare_json TEXT,
  brand_json TEXT,
  hr_json TEXT,
  description TEXT,
  url TEXT,
  security_id TEXT,
  coarse_score REAL,
  coarse_reasons_json TEXT,
  coarse_confidence TEXT,
  fit_level TEXT,
  agent_assessment_json TEXT,
  live_status TEXT NOT NULL DEFAULT 'unknown',
  is_new INTEGER NOT NULL DEFAULT 0,
  first_seen_at TEXT,
  last_seen_at TEXT,
  crawled_at TEXT,
  raw_json TEXT
);
CREATE UNIQUE INDEX jobs_project_boss ON jobs(project_id, boss_job_id);
CREATE INDEX jobs_project_first_seen ON jobs(project_id, first_seen_at DESC);
CREATE INDEX jobs_project_score ON jobs(project_id, coarse_score DESC);
CREATE INDEX jobs_project_is_new ON jobs(project_id, is_new);
CREATE INDEX jobs_project_live ON jobs(project_id, live_status);
CREATE INDEX jobs_project_salary ON jobs(project_id, salary_avg);
CREATE INDEX jobs_similarity ON jobs(similarity_key);

CREATE TABLE candidates (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  job_id INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  status TEXT NOT NULL DEFAULT 'new',
  note TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX candidates_project_job ON candidates(project_id, job_id);
CREATE INDEX candidates_project_status ON candidates(project_id, status);

CREATE TABLE resumes (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  version INTEGER NOT NULL,
  format TEXT NOT NULL,
  file_path TEXT NOT NULL,
  raw_text_path TEXT,
  text_chars INTEGER NOT NULL DEFAULT 0,
  revision INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL
);
CREATE UNIQUE INDEX resumes_project_version ON resumes(project_id, version);

CREATE TABLE profile_items (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  resume_id INTEGER REFERENCES resumes(id) ON DELETE SET NULL,
  kind TEXT NOT NULL,
  label TEXT NOT NULL,
  detail_json TEXT NOT NULL DEFAULT '{}',
  proficiency TEXT,
  source TEXT NOT NULL,
  source_quote TEXT,
  source_ref_json TEXT NOT NULL DEFAULT '{}',
  status TEXT NOT NULL DEFAULT 'pending',
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  CHECK (source <> 'resume' OR source_quote IS NOT NULL)
);
CREATE INDEX profile_items_project_status_kind ON profile_items(project_id, status, kind);
CREATE INDEX profile_items_resume ON profile_items(resume_id);

CREATE TABLE resume_suggestions (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  job_id INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  jd_requirements_json TEXT NOT NULL DEFAULT '{}',
  revision INTEGER NOT NULL DEFAULT 1,
  items_json TEXT NOT NULL DEFAULT '[]',
  decisions_json TEXT,
  status TEXT NOT NULL DEFAULT 'draft',
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX resume_suggestions_project_job ON resume_suggestions(project_id, job_id);

CREATE TABLE tailored_resumes (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  job_id INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  suggestion_id INTEGER NOT NULL REFERENCES resume_suggestions(id) ON DELETE CASCADE,
  suggestion_revision INTEGER NOT NULL,
  content_blocks_json TEXT NOT NULL DEFAULT '[]',
  content_md TEXT NOT NULL DEFAULT '',
  file_path TEXT,
  evidence_snapshot_json TEXT NOT NULL DEFAULT '{}',
  revision INTEGER NOT NULL DEFAULT 1,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX tailored_resumes_project_job ON tailored_resumes(project_id, job_id);
CREATE INDEX tailored_resumes_suggestion ON tailored_resumes(suggestion_id);

CREATE TABLE interview_sessions (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  job_id INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  mode TEXT NOT NULL,
  difficulty TEXT,
  question_target INTEGER,
  status TEXT NOT NULL DEFAULT 'active',
  plan_json TEXT NOT NULL DEFAULT '{}',
  report_json TEXT,
  pi_session_id TEXT NOT NULL,
  started_at TEXT NOT NULL,
  ended_at TEXT
);
CREATE INDEX interview_sessions_project_job_status ON interview_sessions(project_id, job_id, status);
CREATE UNIQUE INDEX interview_sessions_active_pi ON interview_sessions(project_id, pi_session_id) WHERE status = 'active';

CREATE TABLE interview_messages (
  id INTEGER PRIMARY KEY,
  session_id INTEGER NOT NULL REFERENCES interview_sessions(id) ON DELETE CASCADE,
  role TEXT NOT NULL,
  kind TEXT NOT NULL,
  question_no INTEGER NOT NULL,
  content TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE INDEX interview_messages_session_qno ON interview_messages(session_id, question_no);

CREATE TABLE tasks (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'queued',
  params_json TEXT NOT NULL DEFAULT '{}',
  stats_json TEXT,
  log_path TEXT,
  error_code TEXT,
  error_message TEXT,
  started_at TEXT,
  finished_at TEXT
);
CREATE INDEX tasks_project_started ON tasks(project_id, started_at DESC);
CREATE INDEX tasks_status ON tasks(status);

CREATE TABLE conversations (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  job_id INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  boss_remote_id TEXT,
  hr_name TEXT,
  hr_title TEXT,
  greeting_sent_at TEXT,
  last_direction TEXT,
  last_message_at TEXT,
  last_synced_at TEXT,
  unread_count INTEGER NOT NULL DEFAULT 0,
  wechat_exchange_state TEXT NOT NULL DEFAULT 'none',
  wechat_exchanged_at TEXT
);
CREATE UNIQUE INDEX conversations_project_job ON conversations(project_id, job_id);
CREATE INDEX conversations_project_last ON conversations(project_id, last_message_at DESC);

CREATE TABLE chat_messages (
  id INTEGER PRIMARY KEY,
  conversation_id INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
  direction TEXT NOT NULL,
  source TEXT NOT NULL,
  content TEXT NOT NULL,
  delivery_state TEXT NOT NULL,
  confirmation_id TEXT,
  text_sha256 TEXT,
  sent_at TEXT
);
CREATE INDEX chat_messages_conv_sent ON chat_messages(conversation_id, sent_at);

CREATE TABLE platform_write_attempts (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  job_id INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  confirmation_id TEXT NOT NULL UNIQUE,
  action TEXT NOT NULL,
  channel TEXT NOT NULL,
  account_id TEXT,
  status TEXT NOT NULL DEFAULT 'reserved',
  result TEXT,
  quota_date TEXT,
  reservation_json TEXT NOT NULL DEFAULT '{}',
  attempt_point TEXT,
  text_hash TEXT,
  reserved_at TEXT NOT NULL,
  attempted_at TEXT,
  finished_at TEXT,
  error_code TEXT,
  detail_json TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX pwa_status_attempted ON platform_write_attempts(status, attempted_at);
CREATE INDEX pwa_project_job_created ON platform_write_attempts(project_id, job_id, created_at);
CREATE INDEX pwa_quota_action ON platform_write_attempts(quota_date, action);

CREATE TABLE agent_sessions (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  pi_session_id TEXT NOT NULL UNIQUE,
  file_path TEXT NOT NULL,
  title TEXT,
  created_at TEXT NOT NULL,
  last_active_at TEXT NOT NULL
);
CREATE INDEX agent_sessions_project_active ON agent_sessions(project_id, last_active_at DESC);

CREATE TABLE settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE TABLE audit_log (
  id INTEGER PRIMARY KEY,
  ts TEXT NOT NULL,
  project_id INTEGER REFERENCES projects(id) ON DELETE SET NULL,
  action TEXT NOT NULL,
  target TEXT,
  params_hash TEXT,
  result TEXT NOT NULL,
  detail_json TEXT
);
CREATE INDEX audit_log_ts ON audit_log(ts);
CREATE INDEX audit_log_project_ts ON audit_log(project_id, ts);
