//! What `zed graph` sends to a registry on this machine must not pass through
//! a proxy, because it carries the token.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Answers every request with 404 and keeps what it was sent.
fn server() -> (SocketAddr, Arc<Mutex<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let received = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&received);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut buffer = [0_u8; 8192];
            let length = stream.read(&mut buffer).unwrap();
            sink.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&buffer[..length]));
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    (address, received)
}

#[test]
fn graph_commands_reach_a_local_registry_without_the_proxy() {
    for arguments in [
        &["graph", "package", "acme/kit@1.0.0"][..],
        &["graph", "local"][..],
    ] {
        let (proxy, at_proxy) = server();
        let (registry, at_registry) = server();
        let project = tempfile::tempdir().unwrap();
        std::fs::write(
            project.path().join(".zpkg.toml"),
            "[package]\norg = \"acme\"\nname = \"app\"\nversion = \"1.0.0\"\n\n[package.repository]\nvcs = \"git\"\nurl = \"https://github.com/acme/app\"\n\n[dependencies]\n\"acme/kit\" = \"1.0.0\"\n",
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_zed"))
            .args(arguments)
            .current_dir(project.path())
            .env("ZED_PKG_HOME", project.path().join("home"))
            .env("ZED_PKG_REGISTRY", format!("http://{registry}"))
            .env("ZED_PKG_TOKEN", "local-token")
            .env("HTTP_PROXY", format!("http://{proxy}"))
            .env("http_proxy", format!("http://{proxy}"))
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&output.stderr);
        assert_eq!(*at_proxy.lock().unwrap(), "", "{arguments:?}: {shown}");
        assert!(
            at_registry
                .lock()
                .unwrap()
                .contains("GET /v1/packages/acme/kit"),
            "{arguments:?}: {shown}"
        );
    }
}
