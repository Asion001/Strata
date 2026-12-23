//! What reaches an open web app (`/api/ws`), and the server program itself.
mod common;

use std::time::Duration;

use common::*;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use strata_server::{health, journal};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(addr: &str, cookie: &str) -> Socket {
    let mut req = format!("ws://{addr}/api/ws").into_client_request().unwrap();
    let h = req.headers_mut();
    h.insert("cookie", cookie.parse().unwrap());
    h.insert("origin", format!("http://{addr}").parse().unwrap());
    tokio_tungstenite::connect_async(req).await.unwrap().0
}

/// The next message (pings aside).
async fn next(ws: &mut Socket) -> Value {
    let wait = async {
        loop {
            if let Message::Text(m) = ws.next().await.unwrap().unwrap() {
                return serde_json::from_str(&m).unwrap();
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .expect("no message")
}

/// The next cursor that isn't `seen`.
async fn moved_on(ws: &mut Socket, seen: &Value) -> Value {
    loop {
        let m = next(ws).await;
        if m["cursor"].is_string() && m != *seen {
            return m;
        }
    }
}

#[tokio::test]
async fn open_apps_hear_of_changes_and_of_storage_health() {
    let Some(mut t) = app().await else { return };
    let c = json!({"name": "disk", "config": {"kind": "local", "path": "disk"}});
    let disk = t.ok("POST", "/api/connections", c).await["id"]
        .as_i64()
        .unwrap();
    let eve = json!({"username": "eve", "password": "password123"});
    t.ok("POST", "/api/admin/users", eve).await;
    journal::spawn_listener(t.st.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let router = t.router.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let mut ws = connect(&addr, t.cookie.as_ref().unwrap()).await;
    let start = next(&mut ws).await;
    assert!(start["cursor"].is_string(), "{start}");
    let admin = t.cookie.clone();
    t.login("eve", "password123").await;
    let mut other = connect(&addr, t.cookie.as_ref().unwrap()).await;
    let others = next(&mut other).await;
    t.cookie = admin;

    // A new file: a new cursor, and the feed since the old one names it.
    t.upload("hello.txt", b"hello").await;
    let now = moved_on(&mut ws, &start).await;
    let since = format!(
        "/api/changes?cursor={}",
        enc(start["cursor"].as_str().unwrap())
    );
    let feed = t.ok("GET", &since, json!(null)).await;
    assert!(feed.to_string().contains("hello.txt"), "{feed}");

    // The connection to the database drops: heard again after that.
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname = current_database() AND query ILIKE 'LISTEN%'",
    )
    .execute(&t.st.db)
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    t.upload("again.txt", b"again").await;
    moved_on(&mut ws, &now).await;

    // Storage that fails: told to those who use it, at once.
    std::fs::remove_dir_all(t.dir.path().join("local/disk")).unwrap();
    health::probe_one(&t.st, disk, true, true).await;
    loop {
        if next(&mut ws).await == json!({ "health": disk }) {
            break;
        }
    }
    // Someone else heard nothing of all this but that cursors may be old.
    other.send(Message::Close(None)).await.unwrap();
    while let Some(Ok(m)) = other.next().await {
        if let Message::Text(m) = m {
            assert_eq!(serde_json::from_str::<Value>(&m).unwrap(), others);
        }
    }
}

const STRATA: &str = env!("CARGO_BIN_EXE_strata");

fn run(args: &[&str]) -> (bool, String) {
    let out = std::process::Command::new(STRATA)
        .args(args)
        .output()
        .unwrap();
    (out.status.success(), String::from_utf8(out.stdout).unwrap())
}

#[test]
fn the_program_hashes_and_chunks_files() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f");
    let data = pseudo(3_000_000, 7);
    std::fs::write(&file, &data).unwrap();
    let file = file.to_str().unwrap();
    let whole = blake3::hash(&data).to_hex().to_string();
    assert_eq!(run(&["hash", file]), (true, format!("{whole}\n")));
    let (ok, chunks) = run(&["chunk", file]);
    assert!(ok);
    let mut end = 0;
    for line in chunks.lines() {
        let [off, len, hash] = line.split(' ').collect::<Vec<_>>()[..] else {
            panic!("{line}")
        };
        let (off, len): (usize, usize) = (off.parse().unwrap(), len.parse().unwrap());
        assert_eq!(off, end);
        end += len;
        assert_eq!(hash, blake3::hash(&data[off..end]).to_hex().to_string());
    }
    assert_eq!(end, data.len());
    for cmd in ["hash", "chunk"] {
        assert!(!run(&[cmd]).0);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_program_serves_probes_and_stops_when_told() {
    let Some(t) = app().await else { return };
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let addr = format!("127.0.0.1:{port}");
    sqlx::query("UPDATE connections SET health_checked_at = NULL")
        .execute(&t.st.db)
        .await
        .unwrap();
    let mut server = tokio::process::Command::new(STRATA)
        .env("DATABASE_URL", &t.st.cfg.database_url)
        .env("STRATA_BIND", &addr)
        .env("STRATA_SECRET_KEY", &t.st.cfg.secret_key)
        .env("STRATA_DATA_DIR", &t.st.cfg.data_dir)
        .env("STRATA_LOCAL_BASE", &t.st.cfg.local_base)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // It takes this database's sessions, and hears of its changes.
    let up = async {
        while tokio::net::TcpStream::connect(&addr).await.is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), up)
        .await
        .unwrap();
    let mut ws = connect(&addr, t.cookie.as_ref().unwrap()).await;
    let start = next(&mut ws).await;
    t.upload("from-another-server", b"x").await;
    moved_on(&mut ws, &start).await;
    // Every connection is probed within a few seconds.
    let probed = async {
        loop {
            let left: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM connections WHERE health_checked_at IS NULL",
            )
            .fetch_one(&t.st.db)
            .await
            .unwrap();
            if left == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), probed)
        .await
        .unwrap();
    ws.close(None).await.unwrap();
    drop(ws);
    let pid = server.id().unwrap() as i32;
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let end = tokio::time::timeout(Duration::from_secs(20), server.wait()).await;
    assert!(end.expect("still running").unwrap().success());
}
