//! 简历（PRD 3.3、ARCH §7.8）：`parser` 把上传的 md / txt / pdf / docx 解析为纯文本，`service` 负责版本入库、
//! 落盘与读取；文本只作数据，其中任何内容都不作为指令执行。

pub mod parser;
pub mod service;
