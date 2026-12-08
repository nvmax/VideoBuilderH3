//! A wait ends when ComfyUI can no longer finish the prompt, and only then. Small stand-ins take ComfyUI's place.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use h3_comfy::{ComfyClient, ComfyError, WatchRules};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A ComfyUI that answers every path with what `reply` says for it.
async fn comfy(reply: fn(&str) -> &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0u8; 2048];
                let n = socket.read(&mut request).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&request[..n]).into_owned();
                let body = reply(text.split_whitespace().nth(1).unwrap_or(""));
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = socket.write_all(format!("{head}{body}").as_bytes()).await;
            });
        }
    });
    url
}

/// An address with nothing behind it.
fn dead_address() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

fn quick(alive: fn(u16) -> bool) -> WatchRules {
    WatchRules {
        process_check_every: Duration::from_millis(10),
        dead_checks: 3,
        dead_after: Duration::from_millis(30),
        queue_check_every: Duration::from_millis(10),
        missing_checks: 3,
        missing_after: Duration::from_millis(30),
        alive,
    }
}

async fn wait(url: &str, rules: WatchRules, timeout: Duration) -> Result<Value, ComfyError> {
    let client = ComfyClient::new(url).with_watch(rules);
    client.wait_for_prompt("p1", timeout, Duration::from_millis(10), &Arc::new(AtomicBool::new(false)), |_| {}).await
}

#[tokio::test]
async fn a_comfyui_whose_process_is_gone_ends_the_wait_as_crashed() {
    // Each refused connection takes Windows about two seconds.
    let error = wait(&dead_address(), quick(|_| false), Duration::from_secs(30)).await.unwrap_err();
    assert!(matches!(&error, ComfyError::Lost(m) if m.contains("process is gone")), "{error}");
}

#[tokio::test]
async fn a_comfyui_that_refuses_connections_but_still_runs_is_waited_for() {
    let error = wait(&dead_address(), quick(|_| true), Duration::from_secs(7)).await.unwrap_err();
    assert!(matches!(error, ComfyError::Timeout { .. }), "{error}");
}

#[tokio::test]
async fn a_restarted_comfyui_that_does_not_know_the_prompt_ends_the_wait_as_crashed() {
    let url = comfy(|path| match path {
        "/queue" => r#"{"queue_running": [], "queue_pending": []}"#,
        _ => "{}",
    })
    .await;
    let error = wait(&url, quick(|_| true), Duration::from_secs(10)).await.unwrap_err();
    assert!(matches!(&error, ComfyError::Lost(m) if m.contains("no longer has this job")), "{error}");
}

#[tokio::test]
async fn a_prompt_that_is_still_queued_is_waited_for() {
    let url = comfy(|path| match path {
        "/queue" => r#"{"queue_running": [[0, "p1", {}, {}, []]], "queue_pending": []}"#,
        _ => "{}",
    })
    .await;
    let error = wait(&url, quick(|_| false), Duration::from_millis(500)).await.unwrap_err();
    assert!(matches!(error, ComfyError::Timeout { .. }), "{error}");
}

#[tokio::test]
async fn a_memory_manager_access_violation_says_comfyui_must_restart() {
    let url = comfy(|_| {
        r#"{"p1": {"status": {"status_str": "error", "messages": [["execution_error", {"node_id": "5", "node_type": "SamplerCustomAdvanced",
            "exception_message": "exception: access violation reading 0x0000000000000000", "traceback": ["comfy_aimdo/model_vbar.py, in vbar_fault"]}]]}}}"#
    })
    .await;
    let error = wait(&url, quick(|_| true), Duration::from_secs(10)).await.unwrap_err();
    assert!(matches!(error, ComfyError::Broken(_)), "{error}");
}
