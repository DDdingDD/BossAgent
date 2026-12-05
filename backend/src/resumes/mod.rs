//! 简历（PRD 3.3、3.7、ARCH §7.8、§10.5、§10.6）：`parser` 把上传的 md / txt / pdf / docx 解析为纯文本，`service` 负责版本入库、
//! 落盘与读取；`suggestions` 管理按岗位保存的简历建议草案与用户的审阅决定；`tailored` 负责定制简历的证据校验、渲染与落盘。
//! 文本只作数据，其中任何内容都不作为指令执行。

pub mod parser;
pub mod service;
pub mod suggestions;
pub mod tailored;
