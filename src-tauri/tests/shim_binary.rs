//! Integration test spawning the actual `verun-shim` binary as a detached OS
//! process to verify end-to-end survival across client disconnect/reattach.

#![cfg(unix)]

use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use verun_lib::shim::{
    attach_pipe_shim, socket_path_for, spawn_pipe_shim, ShimSpawnKind, ShimSpec,
};

#[tokio::test]
async fn real_verun_shim_binary_survives_detach_and_reattaches_without_loss() {
    let bin = Path::new(env!("CARGO_BIN_EXE_verun-shim"));
    let dir = tempfile::tempdir().unwrap();
    let sock = socket_path_for(dir.path(), "real-bin-test");

    let spec = ShimSpec {
        socket_path: sock.clone(),
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            "echo before_update; read a; echo \"ack:$a\"; sleep 0.2; echo during_update; read b; echo \"done:$b\"".into(),
        ],
        cwd: dir.path().to_string_lossy().into_owned(),
        env: vec![],
        env_remove: vec![],
        kind: ShimSpawnKind::Pipe { close_stdin: false },
    };

    // Spawn the real detached sidecar binary
    let b1 = spawn_pipe_shim(bin, dir.path(), "real-bin-test", &spec, true)
        .await
        .expect("spawn_pipe_shim failed");
    let pid = b1.process.id().expect("child pid");
    assert!(pid > 0);

    let mut stdin1 = b1.stdin.unwrap();
    let ack1 = b1.stdout.ack_handle();
    let mut r1 = BufReader::new(b1.stdout);

    let mut buf = Vec::new();
    let n1 = r1.read_until(b'\n', &mut buf).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&buf), "before_update\n");

    stdin1.write_all(b"hello\n").await.unwrap();
    stdin1.flush().await.unwrap();
    buf.clear();
    let n2 = r1.read_until(b'\n', &mut buf).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&buf), "ack:hello\n");

    // Simulate Verun update restart: detach at exact byte offset and drop all handles.
    let ack_pos = (n1 + n2) as u64;
    stdin1.mark_detached();
    assert!(ack1.detach_at(ack_pos).await);
    drop(stdin1);
    drop(r1);
    drop(b1.process);

    // Wait while detached so the child emits "during_update" with zero clients attached
    tokio::time::sleep(Duration::from_millis(350)).await;

    // Simulate newly launched Verun reattaching from None (= shim's ack_offset)
    let b2 = attach_pipe_shim(&sock, None, true)
        .await
        .expect("reattach failed");
    assert_eq!(b2.process.id(), Some(pid), "must reattach to the exact same child PID");
    let mut stdin2 = b2.stdin.unwrap();
    let mut r2 = BufReader::new(b2.stdout);

    buf.clear();
    r2.read_until(b'\n', &mut buf).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&buf), "during_update\n");

    stdin2.write_all(b"world\n").await.unwrap();
    stdin2.flush().await.unwrap();
    buf.clear();
    r2.read_until(b'\n', &mut buf).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&buf), "done:world\n");

    assert_eq!(b2.process.wait().await, Some(0));
}
