//! RPC 分帧（ARCH §6.5、验证项 #1）：严格按字节 LF 切分、剥离 CR、忽略空行；U+2028 / U+2029 不切断 JSON；
//! 多字节字符跨 chunk 边界不损坏；响应按 id 关联且可乱序；非法 JSON 计入 `protocol_errors`；EOF 唤醒等待者。
//!
//! 用 `tokio::io::simplex` 模拟两条管道：Rust→Pi 命令、Pi→Rust 响应；写端释放即对端 EOF（与 ChildStdin 一致）。

use std::time::Duration;

use bossagent_backend::agent::rpc_client::{PiRpcClient, RpcError};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, SimplexStream, WriteHalf};

/// 返回 (客户端, Pi 侧命令读端, Pi 侧响应写端)。`simplex` 返回 (读端, 写端)。
fn pair() -> (PiRpcClient, BufReader<ReadHalf<SimplexStream>>, WriteHalf<SimplexStream>) {
    let (cmd_rx, cmd_tx) = tokio::io::simplex(64);
    let (resp_rx, resp_tx) = tokio::io::simplex(64);
    (PiRpcClient::start(resp_rx, cmd_tx), BufReader::new(cmd_rx), resp_tx)
}

/// 读取 Pi 侧收到的一条命令（按 LF 切分）。
async fn read_cmd(pi_in: &mut BufReader<ReadHalf<SimplexStream>>) -> Value {
    let mut buf = Vec::new();
    pi_in.read_until(b'\n', &mut buf).await.expect("read command");
    assert_eq!(buf.last(), Some(&b'\n'), "命令必须以 LF 结尾");
    serde_json::from_slice(&buf).expect("command is json")
}

async fn write(pi_out: &mut WriteHalf<SimplexStream>, bytes: &[u8]) {
    pi_out.write_all(bytes).await.expect("write");
    pi_out.flush().await.expect("flush");
}

#[tokio::test]
async fn frames_split_only_on_lf_and_keep_unicode_separators() {
    let (client, mut pi_in, mut pi_out) = pair();
    let mut events = client.events();

    let req = tokio::spawn({
        let client = client.clone();
        async move { client.get_state().await }
    });
    let cmd = read_cmd(&mut pi_in).await;
    assert_eq!(cmd["type"], "get_state");
    assert!(cmd["id"].as_str().is_some_and(|s| !s.is_empty()), "命令带 id：{cmd}");
    let id = cmd["id"].as_str().unwrap().to_owned();

    // 响应带 CR + 空行；事件字符串内含真实的 U+2028 / U+2029；多字节字符在 chunk 边界被切开
    let response = format!(
        "{{\"id\":\"{id}\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{{\"sessionName\":\"a\u{2028}b\u{2029}c 中\"}}}}\r\n\n"
    );
    let event = "{\"type\":\"message_update\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"含 U+2028 与 U+2029 的文本\"}]}}\n";
    let bytes = format!("{response}{event}").into_bytes();
    let cut = bytes.windows(3).position(|w| w == "中".as_bytes()).expect("find multibyte char") + 1;
    write(&mut pi_out, &bytes[..cut]).await;
    tokio::task::yield_now().await;
    write(&mut pi_out, &bytes[cut..]).await;

    let state = tokio::time::timeout(Duration::from_secs(2), req)
        .await
        .expect("response within timeout")
        .expect("task join")
        .expect("get_state ok");
    assert_eq!(state["sessionName"], "a\u{2028}b\u{2029}c 中");
    let ev = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("event within timeout")
        .expect("channel open");
    assert_eq!(ev["message"]["content"][0]["text"], "含 U+2028 与 U+2029 的文本");
    assert_eq!(client.protocol_errors(), 0, "空行与 CR 不算协议错误");
}

#[tokio::test]
async fn responses_correlate_by_id_out_of_order_and_errors_are_counted() {
    let (client, mut pi_in, mut pi_out) = pair();

    let a = tokio::spawn({ let c = client.clone(); async move { c.get_commands().await } });
    let b = tokio::spawn({ let c = client.clone(); async move { c.get_available_models().await } });
    let cmd_a = read_cmd(&mut pi_in).await;
    let cmd_b = read_cmd(&mut pi_in).await;
    assert_ne!(cmd_a["id"], cmd_b["id"], "每个命令独立 id");

    // 未知 id 的响应被忽略；无 id 的解析错误记录只记日志；非法 JSON 计入 protocol_errors
    let unknown = json!({"id":"nope","type":"response","command":"x","success":true,"data":{}});
    let parse_error = json!({"type":"response","command":"parse","success":false,"error":"Unexpected token"});
    write(&mut pi_out, format!("{unknown}\n{parse_error}\nnot json\n").as_bytes()).await;

    // 先回 b（models），再回 a（commands：success:false）
    let models = json!({"id": cmd_b["id"], "type":"response", "command":"get_available_models", "success":true, "data":{"models":[{"id":"m1","provider":"p"}]}});
    let cmds = json!({"id": cmd_a["id"], "type":"response", "command":"get_commands", "success":false, "error":{"message":"nope"}});
    write(&mut pi_out, format!("{models}\n{cmds}\n").as_bytes()).await;

    let list = tokio::time::timeout(Duration::from_secs(2), b)
        .await
        .expect("models within timeout")
        .expect("join")
        .expect("models ok");
    assert_eq!(list[0]["id"], "m1");
    let err = tokio::time::timeout(Duration::from_secs(2), a)
        .await
        .expect("commands within timeout")
        .expect("join")
        .expect_err("commands should fail");
    assert!(matches!(err, RpcError::Remote { ref command, .. } if command == "get_commands"));
    assert!(format!("{err}").contains("nope"), "对象形式的 error.message 被提取：{err}");

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(client.protocol_errors(), 1);
}

#[tokio::test]
async fn timeout_and_eof_fail_pending_requests() {
    let (client, mut pi_in, mut pi_out) = pair();

    // 无响应 → Timeout；迟到的响应被忽略（id 已移除）
    let slow = tokio::spawn({
        let client = client.clone();
        async move { client.request("get_state", json!({}), Duration::from_millis(100)).await }
    });
    let cmd = read_cmd(&mut pi_in).await;
    assert!(matches!(slow.await.unwrap().unwrap_err(), RpcError::Timeout(ref c) if c == "get_state"));
    let late = json!({"id": cmd["id"], "type":"response", "command":"get_state", "success":true, "data":{"late":true}});
    write(&mut pi_out, format!("{late}\n").as_bytes()).await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Pi 关闭 stdout：等待中的命令被唤醒；之后的命令立即失败
    let pending = tokio::spawn({ let c = client.clone(); async move { c.get_state().await } });
    read_cmd(&mut pi_in).await;
    pi_out.shutdown().await.expect("pi closes stdout");
    assert!(matches!(pending.await.unwrap().unwrap_err(), RpcError::Closed(_)));
    assert!(client.is_closed());
    assert!(matches!(client.get_state().await, Err(RpcError::Closed(_))));
}

#[tokio::test]
async fn close_drops_stdin_so_pi_sees_eof() {
    let (client, mut pi_in, pi_out) = pair();
    client.close();
    // 写任务结束并释放 stdin → Pi 侧读到 EOF（真实管道中 ChildStdin 一经 drop 即向子进程发送 EOF）
    let mut buf = Vec::new();
    let n = tokio::time::timeout(Duration::from_secs(2), pi_in.read_until(b'\n', &mut buf))
        .await
        .expect("eof within timeout")
        .expect("read");
    assert_eq!(n, 0, "关闭后 Pi 侧应收到 EOF");
    drop(pi_out);
}
