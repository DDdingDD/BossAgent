-- 岗位的平台加密 ID；由 sidecar jobs_batch 提供。
ALTER TABLE jobs ADD COLUMN encrypt_job_id TEXT;
