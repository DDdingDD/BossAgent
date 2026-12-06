-- 面试报告 Markdown 的落盘路径；相对 <HOME>（与 tailored_resumes.file_path 同一做法），完成面试时写入。
ALTER TABLE interview_sessions ADD COLUMN report_path TEXT;
