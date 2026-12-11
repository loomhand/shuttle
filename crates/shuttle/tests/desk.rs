#![cfg(unix)]

use std::io::Read;
use std::os::unix::net::UnixListener;
use std::process::Command;

#[test]
fn a_desk_call_says_no_daemon_answers_only_when_none_took_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("desk.sock");
    let desk = |socket: &std::path::Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_shuttle"))
            .args(["desk", "windows"])
            .env("SHUTTLE_SOCKET", socket)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let none = desk(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    let daemon = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut len = [0u8; 4];
        conn.read_exact(&mut len).unwrap();
        let mut call = vec![0u8; u32::from_be_bytes(len) as usize];
        conn.read_exact(&mut call).unwrap();
    });
    let dropped = desk(&socket);
    daemon.join().unwrap();
    assert!(
        none.starts_with("shuttle: desk windows: no daemon answers: connect "),
        "{none}"
    );
    assert!(
        dropped.starts_with("shuttle: desk windows: no answer to desk_windows could be read")
            && !dropped.contains("no daemon answers"),
        "{dropped}"
    );
}

#[test]
fn stop_and_resume_send_the_safety_calls_they_name() {
    for cmd in ["stop", "resume"] {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("desk.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let daemon = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut len = [0u8; 4];
            conn.read_exact(&mut len).unwrap();
            let mut call = vec![0u8; u32::from_be_bytes(len) as usize];
            conn.read_exact(&mut call).unwrap();
            serde_json::from_slice::<serde_json::Value>(&call).unwrap()
        });
        Command::new(env!("CARGO_BIN_EXE_shuttle"))
            .arg(cmd)
            .env("SHUTTLE_SOCKET", &socket)
            .output()
            .unwrap();
        let call = daemon.join().unwrap();
        assert_eq!(call["tool"], format!("safety_{cmd}"), "{call}");
        assert_eq!(call["agent_id"], "user", "{call}");
    }
}
